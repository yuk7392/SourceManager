mod store_support;

use std::fs::{self, OpenOptions};
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use sourcemanager::store::{
    Branch, Cause, ChunkList, Commit, Conflict, FileChange, FileValue, Id, JournalState, Kind,
    Merge, Op, OpKind, Ref, RefKind, State, Store, Timestamp, Tree, TreeEntry, Writer, compute_ref,
    parallel_map,
};
use sourcemanager::wpath::WPath;
use sourcemanager::{ErrorKind, win};
use store_support::*;

fn varied_files() -> Files {
    let mut noise = Noise::new(1);
    vec![
        ("가나다/빈 파일".into(), Vec::new()),
        ("가나다/한 글자".into(), vec![b'x']),
        ("crlf.txt".into(), b"a\r\nb\r\n".repeat(500)),
        ("zeros".into(), vec![0; 3_000_000]),
        ("noise-64k".into(), noise.bytes(65_536)),
        ("noise-64k-1".into(), noise.bytes(65_537)),
        ("noise-5m".into(), noise.bytes(5_000_000)),
        ("noise-11m".into(), noise.bytes(11_000_000)),
    ]
}

#[test]
fn contents_survive_reopening() {
    let temp = TempDir::new("round-trip");
    let files = varied_files();
    let first = create(&temp.root(), "init", &files);
    let more = small_files("more", 300);
    let second = append(&temp.root(), "more", &more);

    let store = Store::open(&temp.root()).unwrap();
    assert_eq!(store.head().op, second);
    assert_eq!(*store.journal(), JournalState::Clean);
    assert_holds(&store, &first, &files);
    assert_holds(&store, &second, &more);
    assert_eq!(history(&store), ["init", "more"]);
    assert!(store.contains(&first).unwrap());
    assert!(!store.contains(&Id([9; 32])).unwrap());
    assert_intact(&store);

    let attributes = win::attributes(&temp.root()).unwrap();
    assert_ne!(attributes & win::ATTRIBUTE_HIDDEN, 0);
    let format = fs::read_to_string(temp.root().join("format")).unwrap();
    assert!(format.starts_with("sourcemanager\nformat 1\nproject "));
}

#[test]
fn references_can_be_computed_without_a_store() {
    let temp = TempDir::new("compute");
    create(&temp.root(), "init", &Vec::new());
    let writer = Writer::open(&temp.root()).unwrap();
    for (path, bytes) in varied_files() {
        let stored = writer.put_file(&mut bytes.as_slice()).unwrap();
        assert_eq!(
            compute_ref(&mut bytes.as_slice()).unwrap(),
            stored,
            "{path}"
        );
        assert!(
            stored.kind == RefKind::Blob || bytes.len() > 65_536,
            "{path}"
        );
        assert!(writer.read_file_to_vec(&stored).unwrap() == bytes, "{path}");
    }
}

#[test]
fn known_content_is_not_stored_again() {
    let temp = TempDir::new("dedupe");
    let files = varied_files();
    create(&temp.root(), "init", &files);
    let before = data_bytes(&temp.root());
    append(&temp.root(), "same", &files);
    assert!(data_bytes(&temp.root()) - before < 4096);

    let mut edited = files[7].1.clone();
    edited.splice(5_000_000..5_000_000, *b"inserted");
    let before = data_bytes(&temp.root());
    append(&temp.root(), "edited", &vec![("noise-11m".into(), edited)]);
    let grown = data_bytes(&temp.root()) - before;
    assert!(grown < 3 * 1024 * 1024, "{grown}");
}

#[test]
fn many_threads_store_and_read_together() {
    let temp = TempDir::new("threads");
    create(&temp.root(), "init", &Vec::new());
    let mut files = small_files("many", 2000);
    files.extend(small_files("many", 2000));
    files.extend(varied_files());
    let writer = Writer::open(&temp.root()).unwrap();
    let stored = parallel_map(&files, |(_, bytes)| {
        let reference = writer.put_file(&mut bytes.as_slice()).unwrap();
        assert!(writer.read_file_to_vec(&reference).unwrap() == *bytes);
        reference
    });
    assert_eq!(stored[..2000], stored[2000..4000]);
    let again = parallel_map(&files, |(_, bytes)| {
        compute_ref(&mut bytes.as_slice()).unwrap()
    });
    assert_eq!(stored, again);
    drop(writer);

    append(&temp.root(), "real", &files[..2000].to_vec());
    let store = Store::open(&temp.root()).unwrap();
    let report = store.check(&mut |_, _| {}).unwrap();
    assert!(report.is_intact());
    assert!(report.records < 2010, "{}", report.records);
}

#[test]
fn leftovers_after_the_end_are_ignored_and_cut() {
    let temp = TempDir::new("leftovers");
    let files = small_files("a", 10);
    create(&temp.root(), "init", &files);
    let clean = data_bytes(&temp.root());

    let writer = Writer::open(&temp.root()).unwrap();
    record(&writer, "lost", &small_files("lost", 50)).unwrap();
    writer.flush().unwrap();
    drop(writer);
    assert!(data_bytes(&temp.root()) > clean);
    fs::write(temp.root().join("data/000001.dat"), b"SMDATA1\0garbage").unwrap();
    fs::write(temp.root().join("tmp/leftover"), b"x").unwrap();
    win::set_attributes(&temp.root().join("tmp/leftover"), win::ATTRIBUTE_READONLY).unwrap();
    fs::create_dir_all(temp.root().join("tmp/dir/deep")).unwrap();

    let store = Store::open(&temp.root()).unwrap();
    assert_eq!(history(&store), ["init"]);
    assert_intact(&store);

    drop(Writer::open(&temp.root()).unwrap());
    assert_eq!(data_bytes(&temp.root()), clean);
    assert_eq!(fs::read_dir(temp.root().join("tmp")).unwrap().count(), 0);
    let op = append(&temp.root(), "next", &files);
    let store = Store::open(&temp.root()).unwrap();
    assert_eq!(history(&store), ["init", "next"]);
    assert_holds(&store, &op, &files);
    assert_intact(&store);
}

#[test]
fn shortened_data_stops_writing_but_not_reading() {
    let temp = TempDir::new("short");
    let first = create(&temp.root(), "init", &small_files("a", 5));
    append(&temp.root(), "next", &small_files("b", 5));
    let path = temp.root().join("data/000000.dat");
    let length = fs::metadata(&path).unwrap().len();
    let file = OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(length - 10).unwrap();
    drop(file);

    let store = Store::open(&temp.root()).unwrap();
    assert_holds(&store, &first, &small_files("a", 5));
    let error = store.read::<Op>(&store.head().op).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Damaged);
    let report = store.check(&mut |_, _| {}).unwrap();
    assert_eq!(report.damages.len(), 1, "{report:?}");
    assert_eq!(report.damages[0].id, Some(store.head().op));
    let refused = Writer::open(&temp.root()).err().unwrap();
    assert_eq!(refused.kind, ErrorKind::Damaged);
}

#[test]
fn one_damaged_head_is_survived_and_repaired() {
    for name in ["head.a", "head.b"] {
        let temp = TempDir::new(name);
        create(&temp.root(), "init", &small_files("a", 5));
        append(&temp.root(), "next", &small_files("b", 5));
        let path = temp.root().join(name);
        for damage in [
            Vec::new(),
            vec![0; 108],
            fs::read(&path).unwrap()[..54].to_vec(),
        ] {
            fs::write(&path, &damage).unwrap();
            let store = Store::open(&temp.root()).unwrap();
            assert_eq!(history(&store)[..2], ["init", "next"]);
            let report = store.check(&mut |_, _| {}).unwrap();
            assert_eq!(report.damaged_heads, [name]);
            assert!(!report.is_intact());
            append(&temp.root(), "repair", &Vec::new());
            assert_intact(&Store::open(&temp.root()).unwrap());
        }
        fs::remove_file(&path).unwrap();
        assert!(Store::open(&temp.root()).is_ok());
    }
}

#[test]
fn a_reader_waits_for_a_head_that_is_being_written() {
    let temp = TempDir::new("torn-heads");
    create(&temp.root(), "init", &Vec::new());
    let paths = ["head.a", "head.b"].map(|name| temp.root().join(name));
    let whole = fs::read(&paths[0]).unwrap();
    for path in &paths {
        let mut torn = whole.clone();
        torn[8] ^= 2;
        fs::write(path, torn).unwrap();
    }

    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(40));
            fs::write(&paths[0], &whole).unwrap();
        });
        assert_eq!(history(&Store::open(&temp.root()).unwrap()), ["init"]);
    });
}

#[test]
fn two_damaged_heads_stop_everything() {
    let temp = TempDir::new("both-heads");
    create(&temp.root(), "init", &small_files("a", 5));
    for name in ["head.a", "head.b"] {
        let mut bytes = fs::read(temp.root().join(name)).unwrap();
        bytes[20] ^= 1;
        fs::write(temp.root().join(name), bytes).unwrap();
    }

    let before = data_bytes(&temp.root());
    let reading = Store::open(&temp.root()).err().unwrap();
    assert_eq!(reading.kind, ErrorKind::Damaged);
    let writing = Writer::open(&temp.root()).err().unwrap();
    assert_eq!(writing.kind, ErrorKind::Damaged);
    assert_eq!(data_bytes(&temp.root()), before);
}

#[test]
fn a_lost_or_damaged_index_is_rebuilt_silently() {
    let temp = TempDir::new("index");
    let files = small_files("a", 400);
    let op = create(&temp.root(), "init", &files);
    append(&temp.root(), "next", &small_files("b", 400));
    let holds = || {
        let store = Store::open(&temp.root()).unwrap();
        assert_holds(&store, &op, &files);
        assert_eq!(history(&store)[..2], ["init", "next"]);
        assert!(!store.contains(&Id([7; 32])).unwrap());
    };
    holds();
    assert!(!index_files(&temp.root()).is_empty());

    let pristine: Vec<_> = index_files(&temp.root())
        .into_iter()
        .map(|path| (path.clone(), fs::read(path).unwrap()))
        .collect();
    let restore = || {
        for path in index_files(&temp.root()) {
            fs::remove_file(path).unwrap();
        }

        for (path, bytes) in &pristine {
            fs::write(path, bytes).unwrap();
        }
    };
    let (target, bytes) = &pristine[0];
    for position in (0..bytes.len()).step_by(511) {
        let mut broken = bytes.clone();
        broken[position] ^= 0xFF;
        restore();
        fs::write(target, &broken).unwrap();
        holds();
    }

    for length in [0, 100, 4096, bytes.len() - 1] {
        restore();
        fs::write(target, &bytes[..length]).unwrap();
        holds();
    }

    fs::remove_dir_all(temp.root().join("index")).unwrap();
    holds();
    append(&temp.root(), "after", &small_files("c", 200));
    holds();
    assert!(!index_files(&temp.root()).is_empty());
    assert_intact(&Store::open(&temp.root()).unwrap());
}

#[test]
fn an_index_from_another_history_is_not_believed() {
    let temp = TempDir::new("foreign-index");
    create(&temp.root(), "init", &small_files("a", 10));
    let saved = temp.join("saved");
    fs::create_dir(&saved).unwrap();
    for part in ["head.a", "head.b"] {
        fs::copy(temp.root().join(part), saved.join(part)).unwrap();
    }

    append(&temp.root(), "one", &small_files("one", 300));
    let stale: Vec<_> = index_files(&temp.root())
        .into_iter()
        .map(|path| (path.clone(), fs::read(path).unwrap()))
        .collect();
    assert!(!stale.is_empty());
    for part in ["head.a", "head.b"] {
        fs::copy(saved.join(part), temp.root().join(part)).unwrap();
    }

    assert_eq!(history(&Store::open(&temp.root()).unwrap()), ["init"]);

    let files = small_files("two", 500);
    let op = append(&temp.root(), "two", &files);
    for (path, bytes) in stale {
        fs::write(path, bytes).unwrap();
    }

    let store = Store::open(&temp.root()).unwrap();
    assert_eq!(history(&store), ["init", "two"]);
    assert_holds(&store, &op, &files);
}

#[test]
fn many_small_commits_keep_few_index_files() {
    let temp = TempDir::new("small-commits");
    create(&temp.root(), "init", &small_files("base", 3000));
    let mut expected = vec!["init".to_owned()];
    for round in 0..60 {
        let label = format!("r{round}");
        append(&temp.root(), &label, &small_files(&label, 20));
        expected.push(label);
        assert!(index_files(&temp.root()).len() <= 6);
    }

    let store = Store::open(&temp.root()).unwrap();
    assert_eq!(history(&store), expected);
}

#[test]
fn only_one_writer_at_a_time() {
    let temp = TempDir::new("writers");
    create(&temp.root(), "init", &small_files("a", 5));
    let writer = Writer::open(&temp.root()).unwrap();
    let started = Instant::now();
    let refused = Writer::open(&temp.root()).err().unwrap();
    assert_eq!(refused.kind, ErrorKind::Stopped);
    assert!(refused.message.starts_with("다른 sm 명령이 실행 중입니다"));
    assert!(started.elapsed() < Duration::from_millis(1000));
    assert_eq!(history(&Store::open(&temp.root()).unwrap()), ["init"]);
    drop(writer);
    assert!(Writer::open(&temp.root()).is_ok());
}

#[test]
fn readers_always_see_one_whole_state() {
    let temp = TempDir::new("readers");
    create(&temp.root(), "init", &small_files("a", 50));
    let is_done = AtomicBool::new(false);
    let opened = AtomicU64::new(0);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let mut last = 0;
                while !is_done.load(Ordering::Relaxed) {
                    let store = Store::open(&temp.root()).unwrap();
                    let sequence = store.head().sequence;
                    assert!(sequence >= last, "{sequence} < {last}");
                    last = sequence;
                    assert_eq!(history(&store).len() as u64, sequence);
                    assert_intact(&store);
                    assert!(!matches!(
                        store.journal(),
                        JournalState::Interrupted(_) | JournalState::Damaged
                    ));
                    opened.fetch_add(1, Ordering::Relaxed);
                }
            });
        }

        for round in 0..80 {
            let mut writer = Writer::open(&temp.root()).unwrap();
            let label = format!("r{round}");
            let op = record(&writer, &label, &small_files(&label, 40)).unwrap();
            writer.write_journal(&op).unwrap();
            writer.publish(&op).unwrap();
            writer.finish();
        }

        is_done.store(true, Ordering::Relaxed);
    });
    assert!(opened.load(Ordering::Relaxed) > 20);
    assert_intact(&Store::open(&temp.root()).unwrap());
}

#[test]
fn an_interrupted_command_stays_readable_until_it_is_settled() {
    let temp = TempDir::new("journal");
    create(&temp.root(), "init", &small_files("a", 5));
    let files = small_files("cut", 200);
    let mut writer = Writer::open(&temp.root()).unwrap();
    let cut = record(&writer, "cut", &files).unwrap();
    writer.write_journal(&cut).unwrap();
    let running = Store::open(&temp.root()).unwrap();
    assert!(matches!(running.journal(), JournalState::Running(journal) if journal.op == cut));
    drop(writer);

    let store = Store::open(&temp.root()).unwrap();
    assert!(matches!(store.journal(), JournalState::Interrupted(journal) if journal.op == cut));
    assert_eq!(history(&store), ["init"]);
    assert_holds(&store, &cut, &files);
    assert_intact(&store);

    let mut writer = Writer::open(&temp.root()).unwrap();
    assert!(matches!(writer.journal(), JournalState::Interrupted(journal) if journal.op == cut));
    assert_holds(&writer, &cut, &files);
    let undo = record(&writer, "undo", &small_files("u", 3)).unwrap();
    writer.write_journal(&undo).unwrap();
    writer.publish(&undo).unwrap();
    writer.finish();
    assert!(!temp.root().join("journal").exists());
    let store = Store::open(&temp.root()).unwrap();
    assert_eq!(*store.journal(), JournalState::Clean);
    assert_eq!(history(&store), ["init", "cut", "undo"]);
    assert_holds(&store, &cut, &files);
    assert_intact(&store);
}

#[test]
fn a_rolled_back_command_leaves_nothing() {
    let temp = TempDir::new("rollback");
    create(&temp.root(), "init", &Vec::new());
    let clean = data_bytes(&temp.root());
    let mut writer = Writer::open(&temp.root()).unwrap();
    let op = record(&writer, "cut", &small_files("cut", 5)).unwrap();
    writer.write_journal(&op).unwrap();
    writer.clear_journal().unwrap();
    drop(writer);
    let store = Store::open(&temp.root()).unwrap();
    assert_eq!(*store.journal(), JournalState::Clean);
    assert_eq!(history(&store), ["init"]);
    drop(Writer::open(&temp.root()).unwrap());
    assert_eq!(data_bytes(&temp.root()), clean);
}

#[test]
fn a_damaged_journal_stops_writing_and_is_kept() {
    let temp = TempDir::new("bad-journal");
    create(&temp.root(), "init", &Vec::new());
    let mut writer = Writer::open(&temp.root()).unwrap();
    let op = record(&writer, "cut", &small_files("cut", 5)).unwrap();
    writer.write_journal(&op).unwrap();
    drop(writer);
    let path = temp.root().join("journal");
    let mut bytes = fs::read(&path).unwrap();
    bytes[40] ^= 1;
    fs::write(&path, &bytes).unwrap();
    let before = data_bytes(&temp.root());

    let store = Store::open(&temp.root()).unwrap();
    assert_eq!(*store.journal(), JournalState::Damaged);
    let report = store.check(&mut |_, _| {}).unwrap();
    assert!(report.is_journal_damaged && report.has_losses());
    let refused = Writer::open(&temp.root()).err().unwrap();
    assert_eq!(refused.kind, ErrorKind::Damaged);
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(data_bytes(&temp.root()), before);
}

#[test]
fn a_finished_journal_that_comes_back_is_not_an_interruption() {
    let temp = TempDir::new("old-journal");
    create(&temp.root(), "init", &Vec::new());
    let mut writer = Writer::open(&temp.root()).unwrap();
    let op = record(&writer, "one", &small_files("one", 5)).unwrap();
    writer.write_journal(&op).unwrap();
    let old = fs::read(temp.root().join("journal")).unwrap();
    writer.publish(&op).unwrap();
    drop(writer);
    let store = Store::open(&temp.root()).unwrap();
    assert_eq!(*store.journal(), JournalState::Clean);

    append(&temp.root(), "two", &small_files("two", 5));
    assert!(!temp.root().join("journal").exists());
    fs::write(temp.root().join("journal"), old).unwrap();
    let store = Store::open(&temp.root()).unwrap();
    assert_eq!(*store.journal(), JournalState::Clean);
    append(&temp.root(), "three", &Vec::new());
    assert!(!temp.root().join("journal").exists());
    let store = Store::open(&temp.root()).unwrap();
    assert_eq!(history(&store), ["init", "one", "two", "three"]);
}

#[test]
fn checking_names_the_object_behind_any_flipped_byte() {
    let temp = TempDir::new("flip");
    let texts = small_files("a", 4);
    let first = create(&temp.root(), "init", &texts);
    let noise_file = vec![("n".into(), Noise::new(3).bytes(300))];
    let second = append(&temp.root(), "next", &noise_file);
    let path = temp.root().join("data/000000.dat");
    let pristine = fs::read(&path).unwrap();

    let mut records = Vec::new();
    let mut offset = 32;
    while offset < pristine.len() {
        let stored = u32::from_le_bytes(pristine[offset + 8..offset + 12].try_into().unwrap());
        let length = 56 + stored as usize;
        let id = Id(pristine[offset + 16..offset + 48].try_into().unwrap());
        records.push((offset, length, id));
        offset += length;
    }

    assert!(records.len() >= 8);

    let mut noise = Noise::new(5);
    for position in 0..pristine.len() {
        let mut broken = pristine.clone();
        broken[position] ^= (noise.next() as u8).max(1);
        fs::write(&path, &broken).unwrap();
        let store = Store::open(&temp.root()).unwrap();
        let report = store.check(&mut |_, _| {}).unwrap();
        if !report.has_losses() {
            assert!(report.has_only_traces(), "{position}");
            assert_holds(&store, &first, &texts);
            assert_holds(&store, &second, &noise_file);
        }

        assert_eq!(report.damages.len(), 1, "{position}: {report:?}");
        let damage = &report.damages[0];
        if position < 32 {
            assert_eq!(damage.cause, Cause::FileHeader);
            continue;
        }

        let (offset, length, id) = *records
            .iter()
            .rfind(|(offset, ..)| *offset <= position)
            .unwrap();
        assert_eq!(damage.id, Some(id), "{position}");
        assert_eq!(damage.position.offset, offset as u64);
        assert_eq!(damage.length, length as u64);
        let is_header = position < offset + 56;
        let expected = if is_header {
            Cause::RecordHeader
        } else if damage.is_lost {
            Cause::Content
        } else {
            assert_eq!(pristine[offset + 5], 1);
            Cause::Checksum
        };
        assert_eq!(damage.cause, expected);
        assert!(!(is_header && damage.is_lost));
    }
}

#[test]
fn wider_damage_is_skipped_and_reported() {
    let temp = TempDir::new("wide");
    let files = small_files("a", 300);
    create(&temp.root(), "init", &files);
    append(&temp.root(), "next", &small_files("b", 300));
    let path = temp.root().join("data/000000.dat");
    let pristine = fs::read(&path).unwrap();
    let mut broken = pristine.clone();
    broken[5000..9000].fill(0);
    fs::write(&path, &broken).unwrap();

    let known = Store::open(&temp.root()).unwrap();
    let report = known.check(&mut |_, _| {}).unwrap();
    assert!(report.damages.len() > 10);
    assert!(report.damages.iter().all(|damage| damage.id.is_some()));
    assert!(report.damages.iter().all(|damage| damage.is_lost));

    fs::remove_dir_all(temp.root().join("index")).unwrap();
    let store = Store::open(&temp.root()).unwrap();
    let blind = store.check(&mut |_, _| {}).unwrap();
    assert!(!blind.damages.is_empty() && blind.damages.len() <= 3);
    assert_eq!(history(&store), ["init", "next"]);

    fs::write(&path, &pristine).unwrap();
    assert_intact(&Store::open(&temp.root()).unwrap());
    fs::remove_file(&path).unwrap();
    let store = Store::open(&temp.root()).unwrap();
    let report = store.check(&mut |_, _| {}).unwrap();
    assert!(
        report
            .damages
            .iter()
            .any(|damage| damage.cause == Cause::FileMissing)
    );
}

#[test]
fn storing_the_same_content_again_heals_it() {
    let temp = TempDir::new("heal");
    let files = vec![("n".into(), Noise::new(3).bytes(30_000))];
    let op = create(&temp.root(), "init", &files);
    let path = temp.root().join("data/000000.dat");
    let mut bytes = fs::read(&path).unwrap();
    bytes[20_000] ^= 1;
    fs::write(&path, &bytes).unwrap();
    let store = Store::open(&temp.root()).unwrap();
    let report = store.check(&mut |_, _| {}).unwrap();
    assert!(report.damages[0].is_lost);

    append(&temp.root(), "again", &files);
    let store = Store::open(&temp.root()).unwrap();
    assert_holds(&store, &op, &files);
    let report = store.check(&mut |_, _| {}).unwrap();
    assert_eq!(report.damages.len(), 1);
    assert!(!report.damages[0].is_lost);
    assert!(report.has_only_traces() && !report.has_losses());
}

#[test]
fn unknown_places_are_refused() {
    let temp = TempDir::new("format");
    let missing = Store::open(&temp.root()).err().unwrap();
    assert_eq!(missing.kind, ErrorKind::Stopped);

    create(&temp.root(), "init", &Vec::new());
    let twice = Writer::create(&temp.root(), |writer| record(writer, "x", &Vec::new()));
    assert_eq!(twice.err().unwrap().kind, ErrorKind::Stopped);
    let path = temp.root().join("format");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replace("format 1", "format 2")).unwrap();
    let newer = Store::open(&temp.root()).err().unwrap();
    assert_eq!(newer.kind, ErrorKind::Stopped);
    assert!(Writer::open(&temp.root()).is_err());

    fs::remove_file(&path).unwrap();
    let lost = Store::open(&temp.root()).err().unwrap();
    assert_eq!(lost.kind, ErrorKind::Damaged);
    let before = data_bytes(&temp.root());
    let refused = Writer::create(&temp.root(), |writer| record(writer, "x", &Vec::new()));
    assert_eq!(refused.err().unwrap().kind, ErrorKind::Damaged);
    assert_eq!(data_bytes(&temp.root()), before);
}

#[test]
fn an_unfinished_creation_can_be_started_again() {
    let temp = TempDir::new("unfinished");
    let failed = Writer::create(&temp.root(), |writer| {
        record(writer, "never", &small_files("a", 5))?;
        Err(sourcemanager::Error::stopped("no"))
    });
    assert!(failed.is_err());
    let unfinished = Store::open(&temp.root()).err().unwrap();
    assert_eq!(unfinished.kind, ErrorKind::Stopped);
    create(&temp.root(), "init", &Vec::new());
    let store = Store::open(&temp.root()).unwrap();
    assert_eq!(history(&store), ["init"]);
    assert_intact(&store);
}

#[test]
fn unsaved_ops_cannot_be_published() {
    let temp = TempDir::new("unsaved");
    create(&temp.root(), "init", &Vec::new());
    let mut writer = Writer::open(&temp.root()).unwrap();
    assert!(writer.publish(&Id([1; 32])).is_err());
    assert!(writer.write_journal(&Id([1; 32])).is_err());
    let published = writer.head().op;
    assert!(writer.write_journal(&published).is_err());
    assert!(!temp.root().join("journal").exists());
}

#[test]
fn mirrors_copy_only_what_is_new() {
    let temp = TempDir::new("mirror");
    let files = varied_files();
    let first = create(&temp.root(), "init", &files);
    let target = temp.join("backup/.sm");

    let source = Store::open(&temp.root()).unwrap();
    let mut mirror = source.mirror_to(&target).unwrap();
    assert!(mirror.previous().is_none());
    let mut seen = 0;
    let copied = mirror
        .copy(&mut |done, total| {
            assert!(done > seen && done <= total);
            seen = done;
        })
        .unwrap();
    assert_eq!(copied + 32, data_bytes(&temp.root()));
    assert!(Store::open(&target).is_err());
    assert!(mirror.check(&mut |_, _| {}).unwrap().is_intact());
    mirror.publish().unwrap();
    let copy = Store::open(&target).unwrap();
    assert_holds(&copy, &first, &files);
    assert_eq!(copy.project(), source.project());

    let more = small_files("more", 300);
    let before = data_bytes(&temp.root());
    let second = append(&temp.root(), "more", &more);
    let grown = data_bytes(&temp.root()) - before;
    let source = Store::open(&temp.root()).unwrap();
    let mut mirror = source.mirror_to(&target).unwrap();
    assert_eq!(mirror.previous().unwrap().op, first);
    assert_eq!(mirror.copy(&mut |_, _| {}).unwrap(), grown);
    drop(mirror);
    assert_eq!(history(&Store::open(&target).unwrap()), ["init"]);

    let mut mirror = source.mirror_to(&target).unwrap();
    assert!(source.mirror_to(&target).is_err());
    assert_eq!(mirror.copy(&mut |_, _| {}).unwrap(), grown);
    assert!(mirror.check(&mut |_, _| {}).unwrap().is_intact());
    mirror.publish().unwrap();
    let copy = Store::open(&target).unwrap();
    assert_holds(&copy, &second, &more);
    assert_eq!(history(&copy), ["init", "more"]);
    assert_intact(&copy);
    let data = "data/000000.dat";
    assert!(fs::read(temp.root().join(data)).unwrap() == fs::read(target.join(data)).unwrap());

    let mut mirror = source.mirror_to(&target).unwrap();
    assert_eq!(mirror.copy(&mut |_, _| {}).unwrap(), 0);
    mirror.publish().unwrap();
    append(&target, "continued", &small_files("c", 3));
    assert_eq!(
        history(&Store::open(&target).unwrap()),
        ["init", "more", "continued"]
    );
}

#[test]
fn mirrors_never_overwrite_another_history() {
    let temp = TempDir::new("mirror-refuse");
    create(&temp.root(), "init", &small_files("a", 5));
    let target = temp.join("backup/.sm");
    let source = Store::open(&temp.root()).unwrap();
    let mut mirror = source.mirror_to(&target).unwrap();
    mirror.copy(&mut |_, _| {}).unwrap();
    mirror.publish().unwrap();

    append(&target, "elsewhere", &small_files("b", 5));
    append(&temp.root(), "here", &small_files("c", 50));
    let before = data_bytes(&target);
    let source = Store::open(&temp.root()).unwrap();
    let diverged = source.mirror_to(&target).err().unwrap();
    assert_eq!(diverged.kind, ErrorKind::Stopped);
    assert_eq!(data_bytes(&target), before);
    assert_eq!(
        history(&Store::open(&target).unwrap()),
        ["init", "elsewhere"]
    );

    let other = temp.join("other/.sm");
    create(&other, "init", &small_files("a", 5));
    let foreign = source.mirror_to(&other).err().unwrap();
    assert_eq!(foreign.kind, ErrorKind::Stopped);

    let fresh = temp.join("fresh/.sm");
    let mirror = source.mirror_to(&fresh).unwrap();
    assert!(mirror.publish().is_err());
    assert!(Store::open(&fresh).is_err());
}

struct Stream {
    position: u64,
    left: u64,
}

impl Stream {
    fn new(length: u64) -> Self {
        Self {
            position: 0,
            left: length,
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = buffer.len().min(self.left as usize);
        let mut filled = 0;
        while filled < count {
            let word = Noise::new(self.position / 8 + 1).next().to_le_bytes();
            let rest = &word[self.position as usize % 8..];
            let length = rest.len().min(count - filled);
            buffer[filled..filled + length].copy_from_slice(&rest[..length]);
            filled += length;
            self.position += length as u64;
        }

        self.left -= count as u64;
        Ok(count)
    }
}

#[test]
#[ignore = "started by memory_does_not_follow_the_file_size"]
fn memory_child() {
    let root = child_root();
    let size = std::env::var("SM_TEST_SIZE").unwrap().parse().unwrap();
    create(&root, "init", &Vec::new());
    let writer = Writer::open(&root).unwrap();
    let mut stream = Stream::new(size);
    let stored = writer.put_file(&mut stream).unwrap();
    writer.flush().unwrap();
    println!("\nwrite={}", peak_memory());
    let mut expected = Stream::new(size);
    let mut scratch = Vec::new();
    writer
        .read_file(&stored, &mut |part| {
            scratch.resize(part.len(), 0);
            expected.read_exact(&mut scratch)?;
            assert!(scratch == part);
            Ok(())
        })
        .unwrap();
    assert_eq!(expected.left, 0);
    println!("\nread={}", peak_memory());
    assert!(writer.check(&mut |_, _| {}).unwrap().is_intact());
    println!("\ncheck={}", peak_memory());
}

#[test]
fn memory_does_not_follow_the_file_size() {
    const FILE: u64 = 360 << 20;
    const MOST: u64 = FILE / 3;
    let temp = TempDir::new("memory");
    let output = child("memory_child", &temp.root())
        .env("SM_TEST_SIZE", FILE.to_string())
        .output()
        .unwrap();
    let peaks = ["write=", "read=", "check="].map(|label| printed_number(&output, label));
    println!("{peaks:?}");
    assert!(peaks.iter().all(|peak| *peak < MOST), "{peaks:?}");
}

#[test]
#[ignore = "started by killing_at_random_moments_loses_nothing"]
fn endless_writer_child() {
    let root = child_root();
    for round in 0..u32::MAX {
        let mut writer = Writer::open(&root).unwrap();
        let label = format!("r{}-{round}", std::process::id());
        let op = record(&writer, &label, &small_files(&label, 30)).unwrap();
        writer.write_journal(&op).unwrap();
        writer.publish(&op).unwrap();
        writer.finish();
        println!("\npublished={}", writer_sequence(&root));
    }
}

fn writer_sequence(root: &std::path::Path) -> u64 {
    Store::open(root).unwrap().head().sequence
}

#[test]
fn killing_at_random_moments_loses_nothing() {
    let temp = TempDir::new("kill");
    create(&temp.root(), "init", &small_files("a", 200));
    let mut noise = Noise::new(11);
    let mut total = 0;
    let mut settled = 0;
    for _ in 0..25 {
        let mut child = child("endless_writer_child", &temp.root()).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(60 + noise.next() % 150));
        child.kill().unwrap();
        let output = child.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let promised = text
            .lines()
            .filter_map(|line| line.strip_prefix("published=")?.parse::<u64>().ok())
            .max();

        let store = Store::open(&temp.root()).unwrap();
        assert!(store.head().sequence >= promised.unwrap_or(total));
        assert_eq!(
            history(&store).len() as u64,
            store.head().sequence + settled
        );
        let report = store.check(&mut |_, _| {}).unwrap();
        assert!(report.damages.is_empty(), "{report:?}");
        if let JournalState::Interrupted(journal) = *store.journal() {
            assert!(!history_from(&store, journal.op).is_empty());
        }

        settled += settle(&temp.root()) as u64;
        total = writer_sequence(&temp.root());
    }

    assert!(total > 25, "{total}");
}

#[test]
fn a_failed_undo_of_an_interrupted_command_keeps_it_interrupted() {
    let temp = TempDir::new("undo-fails");
    create(&temp.root(), "init", &small_files("a", 5));
    let files = small_files("cut", 200);
    let mut writer = Writer::open(&temp.root()).unwrap();
    let cut = record(&writer, "cut", &files).unwrap();
    writer.write_journal(&cut).unwrap();
    drop(writer);

    for round in 0..2 {
        let mut writer = Writer::open(&temp.root()).unwrap();
        let undo = record(&writer, &format!("undo{round}"), &small_files("u", 3)).unwrap();
        writer.write_journal(&undo).unwrap();
        writer.clear_journal().unwrap();
        assert!(
            matches!(writer.journal(), JournalState::Interrupted(journal) if journal.op == cut)
        );
        writer.clear_journal().unwrap();
        drop(writer);

        drop(Writer::open(&temp.root()).unwrap());
        let store = Store::open(&temp.root()).unwrap();
        assert!(matches!(store.journal(), JournalState::Interrupted(journal) if journal.op == cut));
        assert_holds(&store, &cut, &files);
        assert_intact(&store);
    }

    assert!(settle(&temp.root()));
    let store = Store::open(&temp.root()).unwrap();
    assert_eq!(*store.journal(), JournalState::Clean);
    assert_eq!(history(&store), ["init", "cut", "undo"]);
}

#[test]
fn only_the_next_op_in_line_is_accepted() {
    let temp = TempDir::new("order");
    let first = create(&temp.root(), "init", &Vec::new());
    let second = append(&temp.root(), "second", &Vec::new());
    let mut writer = Writer::open(&temp.root()).unwrap();
    let late = record_after(&writer, first, "late", &Vec::new()).unwrap();
    assert!(writer.publish(&late).is_err());
    assert!(writer.write_journal(&late).is_err());
    assert!(!temp.root().join("journal").exists());

    let cut = record(&writer, "cut", &Vec::new()).unwrap();
    let other = record(&writer, "other", &Vec::new()).unwrap();
    writer.write_journal(&cut).unwrap();
    assert!(writer.publish(&other).is_err());
    assert!(writer.write_journal(&other).is_err());
    drop(writer);

    let mut writer = Writer::open(&temp.root()).unwrap();
    assert!(writer.publish(&cut).is_err());
    let beside = record_after(&writer, second, "beside", &Vec::new()).unwrap();
    assert!(writer.write_journal(&beside).is_err());
    let undo = record_after(&writer, cut, "undo", &Vec::new()).unwrap();
    assert!(writer.publish(&undo).is_err());
    writer.write_journal(&undo).unwrap();
    writer.publish(&undo).unwrap();
    let next = record(&writer, "next", &Vec::new()).unwrap();
    writer.write_journal(&next).unwrap();
    writer.publish(&next).unwrap();
    writer.finish();
    assert_eq!(
        history(&Store::open(&temp.root()).unwrap()),
        ["init", "second", "cut", "undo", "next"]
    );
}

#[test]
fn a_head_that_lags_behind_is_brought_up_before_writing() {
    let temp = TempDir::new("stale-head");
    create(&temp.root(), "init", &small_files("a", 5));
    let paths = ["head.a", "head.b"].map(|name| temp.root().join(name));
    let old = fs::read(&paths[0]).unwrap();
    append(&temp.root(), "next", &small_files("b", 5));
    let new = fs::read(&paths[0]).unwrap();
    for path in &paths {
        for damage in [old.clone(), vec![0; 108], Vec::new()] {
            fs::write(path, damage).unwrap();
            assert!(Store::open(&temp.root()).is_ok());
            drop(Writer::open(&temp.root()).unwrap());
            assert!(fs::read(&paths[0]).unwrap() == new);
            assert!(fs::read(&paths[1]).unwrap() == new);
        }
    }
}

fn some_op(state: Id) -> Op {
    Op {
        previous: Id::NONE,
        kind: OpKind::Normal,
        time: Timestamp {
            unix_ms: 0,
            offset_minutes: 0,
        },
        command: "x".into(),
        message: String::new(),
        state_before: Id::NONE,
        state_after: state,
        target: Id::NONE,
        below: Id::NONE,
        redo_below: Id::NONE,
        changes: Vec::new(),
    }
}

fn change(content: Ref, attributes: u32) -> Vec<FileChange> {
    vec![FileChange {
        path: WPath::from_bytes(b"a".to_vec()).unwrap(),
        before: None,
        after: Some(FileValue {
            content,
            attributes,
        }),
    }]
}

#[test]
fn objects_that_point_at_nothing_are_refused() {
    let temp = TempDir::new("dangling");
    create(&temp.root(), "init", &Vec::new());
    let writer = Writer::open(&temp.root()).unwrap();
    let blob = writer.put_file(&mut &b"x"[..]).unwrap();
    let tree_of = |target: Ref| Tree {
        entries: vec![TreeEntry {
            target,
            name: b"a".to_vec(),
        }],
    };
    let tree = writer.put(&tree_of(blob)).unwrap();
    let time = some_op(Id::NONE).time;
    let commit_of = |tree: Id, parents: Vec<Id>| Commit {
        tree,
        parents,
        time,
        message: String::new(),
    };
    let commit = writer.put(&commit_of(tree, Vec::new())).unwrap();
    let state_of = |commit: Id, shelf: Id, merge: Option<Merge>| State {
        current: "main".into(),
        branches: vec![Branch {
            name: "main".into(),
            commit,
            shelf,
        }],
        merge,
    };
    let merge_of = |commit: Id, base: Option<Ref>| {
        Some(Merge {
            branch: "other".into(),
            commit,
            conflicts: vec![Conflict {
                path: WPath::from_bytes(b"a".to_vec()).unwrap(),
                base,
                ours: None,
                theirs: None,
                is_resolved: false,
            }],
        })
    };
    let state = writer
        .put(&state_of(commit, tree, merge_of(commit, Some(blob))))
        .unwrap();
    let op = writer
        .put(&Op {
            changes: change(blob, 7),
            ..some_op(state)
        })
        .unwrap();

    for lost in [Id([9; 32]), Id::NONE] {
        let lost_blob = Ref { id: lost, ..blob };
        assert!(writer.put(&tree_of(lost_blob)).is_err());
        assert!(writer.put(&tree_of(Ref::tree(lost))).is_err());
        assert!(writer.put(&commit_of(lost, Vec::new())).is_err());
        assert!(writer.put(&commit_of(tree, vec![commit, lost])).is_err());
        assert!(
            writer
                .put(&state_of(commit, tree, merge_of(lost, None)))
                .is_err()
        );
        let conflicted = merge_of(commit, Some(lost_blob));
        assert!(writer.put(&state_of(commit, tree, conflicted)).is_err());
        assert!(writer.put(&some_op(lost)).is_err());
        let changed = Op {
            changes: change(lost_blob, 0),
            ..some_op(state)
        };
        assert!(writer.put(&changed).is_err());
        let chunks = ChunkList {
            size: 2,
            chunks: vec![(blob.id, 1), (lost, 1)],
        };
        assert!(writer.put(&chunks).is_err());
        let aimless = Op {
            kind: OpKind::Undo,
            target: lost,
            ..some_op(state)
        };
        assert!(writer.put(&aimless).is_err());
    }

    let lost = Id([9; 32]);
    assert!(writer.put(&state_of(lost, Id::NONE, None)).is_err());
    assert!(writer.put(&state_of(Id::NONE, lost, None)).is_err());
    writer.put(&state_of(Id::NONE, Id::NONE, None)).unwrap();
    let base = some_op(state);
    for wrong in [
        Op {
            previous: lost,
            ..base.clone()
        },
        Op {
            state_before: lost,
            ..base.clone()
        },
        Op {
            below: lost,
            ..base.clone()
        },
        Op {
            redo_below: lost,
            ..base.clone()
        },
    ] {
        assert!(writer.put(&wrong).is_err());
    }

    let undo = Op {
        kind: OpKind::Undo,
        previous: op,
        target: op,
        below: op,
        redo_below: op,
        state_before: state,
        ..base
    };
    writer.put(&undo).unwrap();
}

#[test]
fn objects_that_could_not_be_read_back_are_refused() {
    let temp = TempDir::new("unreadable-objects");
    create(&temp.root(), "init", &Vec::new());
    let writer = Writer::open(&temp.root()).unwrap();
    let blob = writer.put_file(&mut &b"x"[..]).unwrap();
    let tree = writer.put(&Tree::default()).unwrap();
    let state = writer
        .put(&State {
            current: "main".into(),
            branches: Vec::new(),
            merge: None,
        })
        .unwrap();
    for attributes in [8, 0x20, 0x8000_0000] {
        let op = Op {
            changes: change(blob, attributes),
            ..some_op(state)
        };
        assert!(writer.put(&op).is_err(), "{attributes}");
    }

    let sized_tree = Ref {
        size: 1,
        ..Ref::tree(tree)
    };
    let holder = Tree {
        entries: vec![TreeEntry {
            target: sized_tree,
            name: b"a".to_vec(),
        }],
    };
    assert!(writer.put(&holder).is_err());
    for (size, chunks) in [
        (1, vec![(blob.id, 1)]),
        (3, vec![(blob.id, 1), (blob.id, 1)]),
        (1, vec![(blob.id, 1), (blob.id, 0)]),
        (1 + (1 << 21), vec![(blob.id, 1), (blob.id, 1 << 21)]),
    ] {
        assert!(writer.put(&ChunkList { size, chunks }).is_err());
    }

    let rootless = Op {
        changes: vec![FileChange {
            path: WPath::root(),
            before: None,
            after: None,
        }],
        ..some_op(state)
    };
    assert!(writer.put(&rootless).is_err());
}

#[test]
fn a_damaged_index_does_not_store_known_content_twice() {
    let temp = TempDir::new("index-twice");
    let files = small_files("a", 400);
    create(&temp.root(), "init", &files);
    break_index_pages(&temp.root());
    let before = data_bytes(&temp.root());
    let writer = Writer::open(&temp.root()).unwrap();
    for (_, text) in &files {
        writer.put_file(&mut text.as_slice()).unwrap();
    }

    writer.flush().unwrap();
    assert_eq!(data_bytes(&temp.root()), before);
}

#[test]
fn the_format_is_read_again_once_the_lock_is_held() {
    let temp = TempDir::new("late-format");
    create(&temp.root(), "init", &Vec::new());
    let path = temp.root().join("format");
    let text = fs::read_to_string(&path).unwrap();
    for _ in 0..10 {
        let writer = Writer::open(&temp.root()).unwrap();
        std::thread::scope(|scope| {
            let late = scope.spawn(|| Writer::open(&temp.root()).err());
            std::thread::sleep(Duration::from_millis(8));
            fs::write(&path, text.replace("format 1", "format 2")).unwrap();
            drop(writer);
            assert!(late.join().unwrap().is_some());
        });
        fs::write(&path, &text).unwrap();
    }
}

fn mirrored(temp: &TempDir) -> std::path::PathBuf {
    create(&temp.root(), "init", &small_files("a", 400));
    let target = temp.join("backup/.sm");
    let source = Store::open(&temp.root()).unwrap();
    let mut mirror = source.mirror_to(&target).unwrap();
    mirror.copy(&mut |_, _| {}).unwrap();
    mirror.publish().unwrap();
    append(&temp.root(), "here", &small_files("c", 50));
    target
}

#[test]
fn refused_mirrors_name_the_real_reason() {
    let temp = TempDir::new("mirror-reasons");
    let target = mirrored(&temp);
    let source = Store::open(&temp.root()).unwrap();
    let refusal = || source.mirror_to(&target).err().expect("refused");

    let data = target.join("data/000000.dat");
    let pristine = fs::read(&data).unwrap();
    let mut broken = pristine.clone();
    *broken.last_mut().unwrap() ^= 0x55;
    fs::write(&data, &broken).unwrap();
    let damaged = refusal();
    assert_eq!(damaged.kind, ErrorKind::Damaged);
    assert!(damaged.message.contains("사본이 손상"), "{damaged}");
    fs::write(&data, &pristine[..pristine.len() - 1]).unwrap();
    assert!(refusal().message.contains("사본이 손상"));
    fs::write(&data, &pristine).unwrap();

    let mut writer = Writer::open(&target).unwrap();
    let cut = record(&writer, "cut", &Vec::new()).unwrap();
    writer.write_journal(&cut).unwrap();
    drop(writer);
    let interrupted = refusal();
    assert_eq!(interrupted.kind, ErrorKind::Stopped);
    assert!(
        interrupted.message.contains("끝나지 않은 명령"),
        "{interrupted}"
    );
    let journal = target.join("journal");
    let mut bytes = fs::read(&journal).unwrap();
    bytes[40] ^= 1;
    fs::write(&journal, bytes).unwrap();
    assert!(refusal().message.contains("사본이 손상"));
    fs::remove_file(&journal).unwrap();

    append(&target, "elsewhere", &Vec::new());
    let diverged = refusal();
    assert_eq!(diverged.kind, ErrorKind::Stopped);
    assert!(diverged.message.contains("원본에 없는 기록"), "{diverged}");
}

#[test]
fn a_damaged_index_of_the_source_does_not_stop_a_mirror() {
    let temp = TempDir::new("mirror-index");
    let target = mirrored(&temp);
    break_index_pages(&temp.root());
    let source = Store::open(&temp.root()).unwrap();
    let mut mirror = source.mirror_to(&target).unwrap();
    mirror.copy(&mut |_, _| {}).unwrap();
    mirror.publish().unwrap();
    assert_eq!(history(&Store::open(&target).unwrap()), ["init", "here"]);
}

#[test]
fn folders_made_by_others_are_left_alone() {
    let temp = TempDir::new("foreign-folder");
    let root = temp.root();
    let notes = ["cache", "index/notes.txt", "tmp/draft.txt", "readme.txt"];
    for name in notes {
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
        fs::write(root.join(name), b"mine").unwrap();
        let refused = Writer::create(&root, |writer| record(writer, "x", &Vec::new()));
        assert_eq!(refused.err().unwrap().kind, ErrorKind::Stopped, "{name}");
        assert_eq!(fs::read(root.join(name)).unwrap(), b"mine");
        assert!(!root.join("lock").exists());
        assert_eq!(win::attributes(&root).unwrap() & win::ATTRIBUTE_HIDDEN, 0);
    }

    fs::remove_dir_all(&root).unwrap();
    fs::create_dir_all(root.join("tmp")).unwrap();
    fs::write(root.join("lock"), b"").unwrap();
    create(&root, "init", &Vec::new());
}

#[test]
fn files_held_for_a_moment_are_waited_for() {
    let temp = TempDir::new("held");
    let files = small_files("a", 5);
    let op = create(&temp.root(), "init", &files);
    let time = Duration::from_millis(150);
    hold_for(&temp.root().join("format"), time, || {
        Store::open(&temp.root()).unwrap();
    });
    hold_for(&temp.root().join("data/000000.dat"), time, || {
        assert_holds(&Store::open(&temp.root()).unwrap(), &op, &files);
    });
}

#[test]
fn content_that_cannot_be_read_now_is_not_stored_again() {
    let temp = TempDir::new("held-long");
    let root = temp.root();
    let files = small_files("a", 400);
    create(&root, "init", &files);
    let data = root.join("data/000000.dat");
    let before = data_bytes(&root);
    let put_all = |writer: &Writer| {
        let started = Instant::now();
        let stored = parallel_map(&files, |(_, text)| writer.put_file(&mut text.as_slice()));
        assert!(started.elapsed() < Duration::from_secs(5));
        let failed: Vec<_> = stored.into_iter().filter_map(Result::err).collect();
        writer.flush().unwrap();
        failed
    };

    let file = fs::File::open(&data).unwrap();
    lock_range(&file, 0, before as u32);
    let refused = Writer::open(&root).err().map(|error| error.kind);
    assert!(refused.is_none_or(|kind| kind == ErrorKind::Io));
    drop(file);

    let writer = Writer::open(&root).unwrap();
    let file = fs::File::open(&data).unwrap();
    lock_range(&file, 0, before as u32);
    let failed = put_all(&writer);
    assert_eq!(failed.len(), files.len());
    assert!(failed.iter().all(|error| error.kind == ErrorKind::Io));
    drop(file);
    drop(writer);
    assert_eq!(data_bytes(&root), before);

    let writer = Writer::open(&root).unwrap();
    let file = fs::File::open(&data).unwrap();
    lock_range(&file, 0, before as u32);
    std::thread::scope(|scope| {
        scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            drop(file);
        });
        assert!(put_all(&writer).is_empty());
    });
    drop(writer);
    assert_eq!(data_bytes(&root), before);
}

#[test]
fn new_content_does_not_rebuild_a_healthy_index() {
    let temp = TempDir::new("no-rebuild");
    let root = temp.root();
    create(&root, "init", &small_files("a", 400));
    let before = index_files(&root);
    let writer = Writer::open(&root).unwrap();
    for (_, text) in small_files("new", 50) {
        writer.put_file(&mut text.as_slice()).unwrap();
    }

    assert_eq!(index_files(&root), before);
}

#[test]
fn a_locked_part_of_a_file_is_not_counted_as_damage() {
    let temp = TempDir::new("locked-part");
    let root = temp.root();
    create(&root, "init", &varied_files());
    let store = Store::open(&root).unwrap();
    let file = fs::File::open(root.join("data/000000.dat")).unwrap();
    lock_range(&file, 100_000, 4096);
    let error = store.check(&mut |_, _| {}).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Io);
    std::thread::scope(|scope| {
        scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            drop(file);
        });
        assert_intact(&store);
    });
}

#[test]
fn info_reads_only_the_record_header() {
    let temp = TempDir::new("info");
    let root = temp.root();
    let text = b"repeat ".repeat(1000);
    let op = create(&root, "init", &vec![("a.txt".into(), text.clone())]);
    let content = compute_ref(&mut text.as_slice()).unwrap();
    let store = Store::open(&root).unwrap();
    let info = store.info(&content.id).unwrap().unwrap();
    assert_eq!((info.kind, info.size), (Kind::Blob, 7000));
    assert!(info.stored_size < 7000);
    assert_eq!(store.info(&op).unwrap().unwrap().kind, Kind::Op);
    assert_eq!(store.info(&Id([7; 32])).unwrap(), None);
    assert_eq!(store.info(&Id::NONE).unwrap(), None);

    let data = root.join("data/000000.dat");
    let mut bytes = fs::read(&data).unwrap();
    let id_at = bytes
        .windows(32)
        .position(|window| window == content.id.0)
        .unwrap();
    bytes[id_at - 16 + 56 + 3] ^= 0x55;
    fs::write(&data, bytes).unwrap();
    let store = Store::open(&root).unwrap();
    assert!(store.read_file_to_vec(&content).is_err());
    assert_eq!(store.info(&content.id).unwrap(), Some(info));
}

#[test]
fn ids_are_found_by_their_first_digits() {
    let temp = TempDir::new("prefix");
    let root = temp.root();
    let files = small_files("a", 3000);
    create(&root, "init", &files);
    append(&root, "more", &small_files("b", 100));
    let mut expected: Vec<Id> = [files, small_files("b", 100)]
        .concat()
        .iter()
        .map(|(_, text)| compute_ref(&mut text.as_slice()).unwrap().id)
        .collect();
    expected.sort_unstable();
    expected.dedup();

    let check = |store: &Store| {
        let found = |prefix: &str| store.ids_with_prefix(Kind::Blob, prefix).unwrap();
        assert_eq!(found(""), expected);
        for id in expected.iter().step_by(97) {
            let text = id.to_string();
            for length in [1, 2, 3, 7, 16, 17, 63, 64] {
                let prefix = &text[..length];
                let wanted: Vec<Id> = expected
                    .iter()
                    .filter(|id| id.to_string().starts_with(prefix))
                    .copied()
                    .collect();
                assert_eq!(found(prefix), wanted, "{prefix}");
                assert_eq!(found(&prefix.to_uppercase()), wanted, "{prefix}");
            }

            assert!(store.ids_with_prefix(Kind::Tree, &text).unwrap().is_empty());
            assert!(found(&format!("{text}0")).is_empty());
        }

        assert!(found("xyz").is_empty());
        let ops = store.ids_with_prefix(Kind::Op, "").unwrap();
        assert_eq!(ops.len(), 2);
        assert!(ops.contains(&store.head().op));
    };
    check(&Store::open(&root).unwrap());
    break_index_pages(&root);
    check(&Store::open(&root).unwrap());

    let mut writer = Writer::open(&root).unwrap();
    let cut = record(&writer, "cut", &Vec::new()).unwrap();
    writer.write_journal(&cut).unwrap();
    assert!(!writer.ids_with_prefix(Kind::Op, "").unwrap().contains(&cut));
    drop(writer);
    let store = Store::open(&root).unwrap();
    assert!(store.info(&cut).unwrap().is_some());
    assert!(!store.ids_with_prefix(Kind::Op, "").unwrap().contains(&cut));
}

#[test]
fn the_cache_is_replaced_only_when_nothing_else_changed() {
    let temp = TempDir::new("cache");
    let root = temp.root();
    create(&root, "init", &Vec::new());
    let store = Store::open(&root).unwrap();
    let cached = || fs::read(store.cache_path()).ok();
    assert!(store.try_save_cache(b"one"));
    assert_eq!(cached().unwrap(), b"one");
    assert!(store.try_save_cache(b"two"));
    assert_eq!(cached().unwrap(), b"two");

    let mut writer = Writer::open(&root).unwrap();
    assert!(!store.try_save_cache(b"while locked"));
    writer.save_cache(b"three");
    assert_eq!(cached().unwrap(), b"three");
    let cut = record(&writer, "cut", &Vec::new()).unwrap();
    writer.write_journal(&cut).unwrap();
    drop(writer);
    assert!(!store.try_save_cache(b"with a journal"));
    let interrupted = Store::open(&root).unwrap();
    assert!(!interrupted.try_save_cache(b"with a journal"));
    settle(&root);
    assert!(!store.try_save_cache(b"after another op"));
    assert_eq!(cached().unwrap(), b"three");

    let draft = root.join("tmp/draft");
    fs::write(&draft, b"kept").unwrap();
    assert!(Store::open(&root).unwrap().try_save_cache(b"four"));
    assert_eq!(cached().unwrap(), b"four");
    assert_eq!(fs::read(&draft).unwrap(), b"kept");
    assert_eq!(fs::read_dir(root.join("tmp")).unwrap().count(), 1);

    fs::remove_file(root.join("cache")).unwrap();
    fs::create_dir(root.join("cache")).unwrap();
    let writer = Writer::open(&root).unwrap();
    writer.save_cache(b"cannot be placed");
    assert_eq!(fs::read_dir(root.join("tmp")).unwrap().count(), 0);
}

#[test]
fn every_start_of_a_creation_can_be_gone_on_with() {
    let temp = TempDir::new("begun");
    let root = temp.root();
    let begun: [&[&str]; 7] = [
        &[],
        &["lock"],
        &["tmp/"],
        &["lock", "tmp/"],
        &["lock", "tmp/format"],
        &["lock", "tmp/format", "data/"],
        &["lock", "tmp/format", "data/000000.dat", "index/"],
    ];
    for names in begun {
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        for name in names {
            let path = root.join(name);
            if name.ends_with('/') {
                fs::create_dir_all(path).unwrap();
            } else {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, b"").unwrap();
            }
        }

        let refused = Store::open(&root).err().unwrap();
        assert_eq!(refused.kind, ErrorKind::Stopped, "{names:?}");
        let is_told = refused.message.contains("만들기가 끝나지 않은");
        assert_eq!(is_told, names.contains(&"tmp/format"), "{refused}");
        create(&root, "init", &Vec::new());
        assert_eq!(history(&Store::open(&root).unwrap()), ["init"]);
    }
}
