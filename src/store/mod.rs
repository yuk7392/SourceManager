mod check;
mod content;
pub mod failpoint;
mod files;
mod head;
mod index;
mod layout;
mod message;
mod mirror;
mod object;
mod record;
mod writer;

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

pub use check::{Cause, CheckReport, Damage};
pub use content::{
    compute_ref, parallel_map, parallel_map_within, thread_count, thread_count_within,
};
pub use head::{Head, Journal};
pub use layout::ProjectId;
pub use message::internal;
pub use mirror::Mirror;
pub use object::{
    Branch, ChunkList, Commit, Conflict, FileChange, FileValue, Id, KEPT_ATTRIBUTES, Kind, Merge,
    Object, Op, OpKind, Ref, RefKind, State, Timestamp, Tree, TreeEntry,
};
pub use record::Position;
pub use writer::{Locked, Writer};

use content::lock;
use files::{Appender, DataFiles};
use head::JournalFile;
use index::{Entry, Index, load_segments};
use layout::{Layout, is_lock_held, is_missing, read_format, try_lock};
use record::{HEADER_LENGTH, RecordHeader, is_unreadable_media, read_fully};

use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalState {
    Clean,
    Running(Journal),
    Interrupted(Journal),
    Damaged,
}

pub fn project_at(root: &Path) -> Option<ProjectId> {
    read_format(&Layout::new(root).ok()?).ok()
}

pub struct Location {
    layout: Layout,
    project: ProjectId,
}

impl Location {
    pub fn project(&self) -> &ProjectId {
        &self.project
    }

    pub fn cache_path(&self) -> PathBuf {
        self.layout.cache()
    }
}

pub struct Store {
    layout: Layout,
    project: ProjectId,
    head: Head,
    journal: JournalState,
    files: DataFiles,
    index: Index,
    appender: Mutex<Appender>,
    rebuilding: Mutex<()>,
    is_rebuilt: AtomicBool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObjectInfo {
    pub kind: Kind,
    pub size: u64,
    pub stored_size: u64,
}

type Record = (RecordHeader, Vec<u8>);

enum Attempt {
    Read(Kind, Vec<u8>),
    Damaged,
    Unreadable(Error),
    Absent,
    IndexWrong,
}

impl Store {
    pub fn open(root: &Path) -> Result<Self> {
        let layout = Layout::new(root)?;
        let project = read_format(&layout)?;
        Self::load(layout, project, false)
    }

    pub fn location(&self) -> Location {
        Location {
            layout: self.layout.clone(),
            project: self.project,
        }
    }

    fn load(layout: Layout, project: ProjectId, owns_lock: bool) -> Result<Self> {
        let mut attempt = 1;
        loop {
            let segments = load_segments(&layout, &project);
            let (head, journal) = read_status(&layout, &project, owns_lock)?;
            let end = match journal {
                JournalState::Interrupted(journal) => journal.end.max(head.end),
                _ => head.end,
            };
            let files = DataFiles::new(&layout, &project);
            let (index, is_incomplete) =
                Index::assemble(&layout, &project, &files, segments, head.end, end)?;
            if is_incomplete && attempt < Index::LOAD_ATTEMPTS {
                attempt += 1;
                continue;
            }

            let appender = Appender::new(&layout, &project, end);
            return Ok(Self::around(layout, files, index, appender, head, journal));
        }
    }

    fn load_unpublished(
        layout: Layout,
        project: ProjectId,
        head: Head,
        end: Position,
    ) -> Result<Self> {
        let files = DataFiles::new(&layout, &project);
        let segments = load_segments(&layout, &project);
        let (index, _) = Index::assemble(&layout, &project, &files, segments, head.end, end)?;
        let appender = Appender::new(&layout, &project, end);
        let journal = JournalState::Clean;
        Ok(Self::around(layout, files, index, appender, head, journal))
    }

    fn around(
        layout: Layout,
        files: DataFiles,
        index: Index,
        appender: Appender,
        head: Head,
        journal: JournalState,
    ) -> Self {
        Self {
            layout,
            project: *appender.project(),
            head,
            journal,
            files,
            index,
            appender: Mutex::new(appender),
            rebuilding: Mutex::new(()),
            is_rebuilt: AtomicBool::new(false),
        }
    }

    pub fn root(&self) -> &Path {
        self.layout.root()
    }

    pub fn project(&self) -> &ProjectId {
        &self.project
    }

    pub fn head(&self) -> &Head {
        &self.head
    }

    pub fn journal(&self) -> &JournalState {
        &self.journal
    }

    pub fn is_in_use(&self) -> bool {
        is_lock_held(&self.layout)
    }

    pub fn has_moved_on(&self) -> Result<bool> {
        let (head, journal) = read_status(&self.layout, &self.project, false)?;
        Ok(head != self.head || matches!(journal, JournalState::Running(_)))
    }

    pub fn cache_path(&self) -> PathBuf {
        self.layout.cache()
    }

    pub fn read<T: Object>(&self, id: &Id) -> Result<T> {
        T::decode(&self.read_payload(id, T::KIND)?)
    }

    pub fn contains(&self, id: &Id) -> Result<bool> {
        Ok(self.find_entry(id)?.is_some())
    }

    pub fn find_file(&self, reader: &mut dyn Read) -> Result<Option<Ref>> {
        let is_absent = AtomicBool::new(false);
        let found = content::split(reader, &|kind, payload| {
            let id = Id::of(kind, payload);
            if matches!(self.index.find(&id), Ok(Some(_))) {
                return Ok(id);
            }

            is_absent.store(true, Ordering::Relaxed);
            Err(message::internal("기록에 없는 내용"))
        });
        if is_absent.load(Ordering::Relaxed) {
            return Ok(None);
        }

        found.map(Some)
    }

    fn find_entry(&self, id: &Id) -> Result<Option<Entry>> {
        loop {
            let was_rebuilt = self.is_rebuilt.load(Ordering::Acquire);
            if let Ok(Some(entry)) = self.index.find(id) {
                return Ok(Some(entry));
            }

            if was_rebuilt {
                return Ok(None);
            }

            self.rebuild_index()?;
        }
    }

    pub fn info(&self, id: &Id) -> Result<Option<ObjectInfo>> {
        loop {
            let was_rebuilt = self.is_rebuilt.load(Ordering::Acquire);
            match self.index.find(id) {
                Ok(None) => return Ok(None),
                Ok(Some(entry)) => {
                    let found = self
                        .read_record(&entry, HEADER_LENGTH)?
                        .map_err(|error| self.files.error(entry.position.file, error))?;
                    if let Some((header, _)) = found {
                        return Ok(Some(ObjectInfo {
                            kind: header.kind,
                            size: header.raw_length as u64,
                            stored_size: header.stored_length as u64,
                        }));
                    }
                }
                Err(_) => {}
            }
            if was_rebuilt {
                return Err(message::damaged_record());
            }

            self.rebuild_index()?;
        }
    }

    pub fn ids_with_prefix(&self, kind: Kind, hex_prefix: &str) -> Result<Vec<Id>> {
        let Some(range) = Id::range_of_prefix(hex_prefix) else {
            return Ok(Vec::new());
        };
        loop {
            let was_rebuilt = self.is_rebuilt.load(Ordering::Acquire);
            if let Ok(entries) = self.index.entries_in(&range) {
                let published = entries
                    .iter()
                    .filter(|entry| entry.kind == kind && entry.position < self.head.end);
                let mut ids: Vec<Id> = published.map(|entry| entry.id).collect();
                ids.sort_unstable();
                ids.dedup();
                return Ok(ids);
            }

            if was_rebuilt {
                return Err(message::damaged_record());
            }

            self.rebuild_index()?;
        }
    }

    pub fn try_save_cache(&self, bytes: &[u8]) -> bool {
        let Some(_lock) = try_lock(&self.layout) else {
            return false;
        };
        let (layout, project) = (&self.layout, &self.project);
        let is_unchanged = read_format(layout).is_ok_and(|found| found == *project)
            && head::newest_sheet(layout, project).is_ok_and(|head| head == Some(self.head))
            && head::read_journal(layout, project).is_ok_and(|file| file == JournalFile::Absent);
        is_unchanged && writer::replace_cache(layout, bytes)
    }

    pub fn read_file(
        &self,
        content: &Ref,
        sink: &mut dyn FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        match content.kind {
            RefKind::Blob => {
                let length = u32::try_from(content.size).map_err(|_| message::damaged_record())?;
                sink(&self.read_chunk(&content.id, length)?)
            }
            RefKind::Chunks => {
                let list: ChunkList = self.read(&content.id)?;
                if list.size != content.size {
                    return Err(message::damaged_record());
                }

                content::deliver_in_order(&list, |id, length| self.read_chunk(id, length), sink)
            }
            RefKind::Tree => Err(content::not_a_file()),
        }
    }

    pub fn read_file_to_vec(&self, content: &Ref) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.read_file(content, &mut |part| {
            bytes.extend_from_slice(part);
            Ok(())
        })?;
        Ok(bytes)
    }

    fn read_chunk(&self, id: &Id, length: u32) -> Result<Vec<u8>> {
        let bytes = self.read_payload(id, Kind::Blob)?;
        if bytes.len() == length as usize {
            Ok(bytes)
        } else {
            Err(message::damaged_record())
        }
    }

    fn read_payload(&self, id: &Id, kind: Kind) -> Result<Vec<u8>> {
        loop {
            let was_rebuilt = self.is_rebuilt.load(Ordering::Acquire);
            match self.try_read(id)? {
                Attempt::Read(found, payload) if found == kind => return Ok(payload),
                Attempt::Read(..) | Attempt::Damaged => return Err(message::damaged_record()),
                Attempt::Unreadable(error) => return Err(error),
                Attempt::Absent | Attempt::IndexWrong if was_rebuilt => {
                    return Err(message::damaged_record());
                }
                Attempt::Absent | Attempt::IndexWrong => self.rebuild_index()?,
            }
        }
    }

    fn try_read(&self, id: &Id) -> Result<Attempt> {
        let entry = match self.index.find(id) {
            Ok(Some(entry)) => entry,
            Ok(None) => return Ok(Attempt::Absent),
            Err(_) => return Ok(Attempt::IndexWrong),
        };
        let record = match self.read_record(&entry, entry.length() as usize)? {
            Ok(record) => record,
            Err(error) => {
                let is_damage = is_unreadable_media(&error);
                let error = self.files.error(entry.position.file, error);
                return if is_damage {
                    Ok(Attempt::Unreadable(error))
                } else {
                    Err(error)
                };
            }
        };
        let Some((header, bytes)) = record else {
            return Ok(Attempt::IndexWrong);
        };
        Ok(match header.unpack(&bytes[HEADER_LENGTH..]) {
            Some(payload) => Attempt::Read(header.kind, payload),
            None => Attempt::Damaged,
        })
    }

    fn read_record(&self, entry: &Entry, length: usize) -> Result<io::Result<Option<Record>>> {
        let position = entry.position;
        lock(&self.appender).write_out_before(position)?;
        let mut bytes = vec![0; length];
        let read = self
            .files
            .get(position.file)
            .and_then(|file| read_fully(&*file, position.offset, &mut bytes));
        let filled = match read {
            Ok(filled) => filled,
            Err(error) if is_missing(&error) => return Ok(Ok(None)),
            Err(error) => return Ok(Err(error)),
        };
        bytes.truncate(filled);
        let found = bytes.first_chunk().and_then(RecordHeader::recover);
        Ok(Ok(found
            .map(|(header, _)| header)
            .filter(|header| header.id == entry.id && header.stored_length == entry.stored_length)
            .map(|header| (header, bytes))))
    }

    fn rebuild_index(&self) -> Result<()> {
        let _one_at_a_time = lock(&self.rebuilding);
        if self.is_rebuilt.load(Ordering::Acquire) {
            return Ok(());
        }

        let mut appender = lock(&self.appender);
        appender.write_out()?;
        self.index
            .rebuild(&self.files, self.head.end, appender.end())?;
        self.is_rebuilt.store(true, Ordering::Release);
        Ok(())
    }
}

fn read_status(
    layout: &Layout,
    project: &ProjectId,
    owns_lock: bool,
) -> Result<(Head, JournalState)> {
    loop {
        let file = head::read_journal(layout, project)?;
        let head = head::read_head(layout, project)?;
        let journal = match file {
            JournalFile::Absent => return Ok((head, JournalState::Clean)),
            JournalFile::Damaged => return Ok((head, JournalState::Damaged)),
            JournalFile::Present(journal) if journal.is_finished(&head) => {
                return Ok((head, JournalState::Clean));
            }
            JournalFile::Present(journal) => journal,
        };

        if owns_lock {
            return Ok((head, JournalState::Interrupted(journal)));
        }

        if is_lock_held(layout) {
            return Ok((head, JournalState::Running(journal)));
        }

        let is_unchanged = head::read_journal(layout, project)? == file
            && head::read_head(layout, project)? == head;
        if is_unchanged {
            return Ok((head, JournalState::Interrupted(journal)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("sm-store-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn root(&self) -> PathBuf {
            self.0.join(".sm")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn put_op(writer: &Writer, command: String) -> Result<Id> {
        let state = writer.put(&State {
            current: "main".into(),
            branches: Vec::new(),
            merge: None,
        })?;
        writer.put(&Op {
            previous: writer.head().op,
            kind: OpKind::Normal,
            time: Timestamp {
                unix_ms: 0,
                offset_minutes: 0,
            },
            command,
            message: String::new(),
            state_before: Id::NONE,
            state_after: state,
            target: Id::NONE,
            below: Id::NONE,
            redo_below: Id::NONE,
            changes: Vec::new(),
        })
    }

    fn texts() -> Vec<Vec<u8>> {
        let mut seed = 1u64;
        (0..500usize)
            .map(|index| {
                (0..4 + index % 360)
                    .map(|_| {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                        (seed >> 56) as u8
                    })
                    .collect()
            })
            .collect()
    }

    fn create_with_texts(root: &Path, file_limit: u64) -> Vec<Ref> {
        let mut stored = Vec::new();
        let writer = Writer::create(root, |writer| {
            lock(&writer.appender).set_file_limit(file_limit);
            for text in texts() {
                stored.push(writer.put_file(&mut text.as_slice())?);
            }

            put_op(writer, "init".into())
        });
        writer.unwrap().finish();
        stored
    }

    fn assert_holds_texts(store: &Store, stored: &[Ref]) {
        for (reference, text) in stored.iter().zip(texts()) {
            assert_eq!(store.read_file_to_vec(reference).unwrap(), text);
        }

        let report = store.check(&mut |_, _| {}).unwrap();
        assert!(report.is_intact(), "{report:?}");
    }

    #[test]
    fn data_continues_in_the_next_file() {
        let temp = TempDir::new("roll");
        let stored = create_with_texts(&temp.root(), 8192);
        let store = Store::open(&temp.root()).unwrap();
        let file_count = store.layout.data_numbers().unwrap().len();
        assert!(file_count > 10, "{file_count}");
        assert_eq!(store.head().end.file as usize, file_count - 1);
        let mut previous = 0;
        for number in store.layout.data_numbers().unwrap() {
            let bytes = fs::read(store.layout.data_file(number)).unwrap();
            assert!(bytes.len() <= 8192);
            let header = record::file_header(number, previous, store.project());
            assert_eq!(bytes[..32], header);
            previous = bytes.len() as u32;
        }

        assert_holds_texts(&store, &stored);

        fs::remove_dir_all(temp.root().join("index")).unwrap();
        assert_holds_texts(&Store::open(&temp.root()).unwrap(), &stored);

        let copy = temp.0.join("copy");
        let mut mirror = store.mirror_to(&copy).unwrap();
        mirror.copy(&mut |_, _| {}).unwrap();
        assert!(mirror.check(&mut |_, _| {}).unwrap().is_intact());
        mirror.publish().unwrap();
        assert_holds_texts(&Store::open(&copy).unwrap(), &stored);

        Writer::open(&temp.root()).unwrap().finish();
        fs::remove_file(store.layout.data_file(3)).unwrap();
        let damaged = Store::open(&temp.root()).unwrap();
        let report = damaged.check(&mut |_, _| {}).unwrap();
        assert!(report.damages.len() > 2);
        assert!(report.damages.iter().all(|damage| {
            damage.cause == Cause::FileMissing && damage.position.file == 3 && damage.is_lost
        }));
    }

    fn entries_of_file(store: &Store, number: u32) -> Vec<Entry> {
        let places = index::Places::new(&store.index);
        places.between(number, 0, u64::MAX).to_vec()
    }

    fn lost_ids(report: &CheckReport) -> Vec<Id> {
        let lost = report.damages.iter().filter(|damage| damage.is_lost);
        let mut ids: Vec<Id> = lost.filter_map(|damage| damage.id).collect();
        ids.sort_unstable();
        ids
    }

    #[test]
    fn no_flipped_bit_goes_unnoticed() {
        let temp = TempDir::new("bits");
        let mut stored = Vec::new();
        let contents = [b"repeat ".repeat(30), b"abc".to_vec(), vec![0; 400]];
        let writer = Writer::create(&temp.root(), |writer| {
            lock(&writer.appender).set_file_limit(200);
            for bytes in &contents {
                stored.push(writer.put_file(&mut bytes.as_slice())?);
            }

            put_op(writer, "init".into())
        });
        writer.unwrap().finish();
        let store = Store::open(&temp.root()).unwrap();
        assert!(store.head().end.file > 0);
        let mut names: Vec<String> = (0..=store.head().end.file)
            .map(|number| format!("data/{number:06}.dat"))
            .collect();
        names.extend(["head.a", "head.b", "format"].map(String::from));
        let mut flips = Vec::new();
        for name in &names {
            let length = fs::read(temp.root().join(name)).unwrap().len();
            flips.extend((0..length * 8).map(|bit| (name.as_str(), bit)));
        }

        let groups: Vec<_> = flips.chunks(flips.len().div_ceil(thread_count())).collect();
        let traces: usize = parallel_map(&groups, |group| {
            let (first_name, first_bit) = group[0];
            let label = format!("bits-{}-{first_bit}", first_name.replace('/', "-"));
            let own = TempDir::new(&label);
            copy_tree(&temp.root(), &own.root());
            let mut traces = 0;
            for (name, bit) in *group {
                let path = own.root().join(name);
                let pristine = fs::read(&path).unwrap();
                let mut broken = pristine.clone();
                broken[bit / 8] ^= 1 << (bit % 8);
                fs::write(&path, broken).unwrap();
                let opened = Store::open(&own.root());
                if let Err(refused) = &opened {
                    assert_eq!(*name, "format", "{refused}");
                }

                if let Ok(store) = opened {
                    let report = store.check(&mut |_, _| {}).unwrap();
                    assert!(!report.is_intact(), "{name} {bit}");
                    assert_ne!(*name, "format");
                    if !report.has_losses() {
                        traces += 1;
                        for (reference, bytes) in stored.iter().zip(&contents) {
                            assert_eq!(store.read_file_to_vec(reference).unwrap(), *bytes);
                        }
                    }
                }

                fs::write(&path, pristine).unwrap();
            }

            traces
        })
        .into_iter()
        .sum();
        assert!(traces > 0 && traces < flips.len());
    }

    fn copy_tree(from: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        for item in fs::read_dir(from).unwrap() {
            let item = item.unwrap();
            let target = to.join(item.file_name());
            if item.file_type().unwrap().is_dir() {
                copy_tree(&item.path(), &target);
            } else {
                fs::copy(item.path(), target).unwrap();
            }
        }
    }

    #[test]
    fn a_shortened_file_in_the_middle_is_noticed_everywhere() {
        let temp = TempDir::new("short-middle");
        let stored = create_with_texts(&temp.root(), 8192);
        let store = Store::open(&temp.root()).unwrap();
        let path = store.layout.data_file(3);
        let pristine = fs::read(&path).unwrap();
        let entries = entries_of_file(&store, 3);
        let boundary = entries[2].position.offset as usize;
        let half = entries[entries.len() / 2].position.offset as usize;
        drop(store);

        let whole = pristine.len();
        for length in [whole - 1, half, boundary, boundary + 20, 32, 5, 0] {
            fs::write(&path, &pristine[..length]).unwrap();
            let mut expected: Vec<Id> = entries
                .iter()
                .filter(|entry| entry.position.offset + entry.length() > length as u64)
                .map(|entry| entry.id)
                .collect();
            expected.sort_unstable();

            let store = Store::open(&temp.root()).unwrap();
            let report = store.check(&mut |_, _| {}).unwrap();
            assert_eq!(lost_ids(&report), expected, "{length}");
            let lost = stored.iter().find(|stored| stored.id == expected[0]);
            assert!(store.read_file_to_vec(lost.unwrap()).is_err());
            let report = store.check(&mut |_, _| {}).unwrap();
            assert_eq!(lost_ids(&report), expected, "{length}");
            for (reference, text) in stored.iter().zip(texts()) {
                if expected.binary_search(&reference.id).is_err() {
                    assert_eq!(store.read_file_to_vec(reference).unwrap(), text);
                }
            }

            let copy = temp.0.join("copy");
            let refused = store.mirror_to(&copy).err().unwrap();
            assert_eq!(refused.kind, crate::ErrorKind::Damaged);
            assert!(!copy.exists());
        }

        let saved = temp.0.join("index");
        fs::rename(temp.root().join("index"), &saved).unwrap();
        fs::write(&path, &pristine[..boundary]).unwrap();
        let report = Store::open(&temp.root()).unwrap().check(&mut |_, _| {});
        assert!(report.unwrap().damages.iter().any(|damage| damage.is_lost));

        fs::write(&path, &pristine).unwrap();
        assert_holds_texts(&Store::open(&temp.root()).unwrap(), &stored);
        fs::write(&path, [&pristine[..], b"surplus"].concat()).unwrap();
        let store = Store::open(&temp.root()).unwrap();
        let report = store.check(&mut |_, _| {}).unwrap();
        assert_eq!(report.damages.len(), 1, "{report:?}");
        assert_eq!(report.damages[0].cause, Cause::FileLength);
        assert!(!report.damages[0].is_lost);
        assert!(store.mirror_to(&temp.0.join("copy")).is_err());
    }

    #[test]
    fn rebuilding_never_forgets_what_was_lost() {
        let temp = TempDir::new("names");
        create_with_texts(&temp.root(), 8192);
        let store = Store::open(&temp.root()).unwrap();
        let last = store.head().end.file;
        let by_file: Vec<Vec<Entry>> = (0..=last)
            .map(|number| entries_of_file(&store, number))
            .collect();
        drop(store);

        for (missing, short) in [
            (vec![3], None),
            (vec![3, 4], None),
            (vec![], Some(last)),
            (vec![last], None),
            (vec![0], Some(5)),
            ((0..=last).collect(), None),
        ] {
            let own = TempDir::new("names-broken");
            copy_tree(&temp.root(), &own.root());
            let path_of = |number: u32| own.root().join(format!("data/{number:06}.dat"));
            for number in &missing {
                fs::remove_file(path_of(*number)).unwrap();
            }

            if let Some(number) = short {
                fs::write(path_of(number), b"").unwrap();
            }

            let gone = missing.iter().copied().chain(short);
            let mut expected: Vec<Id> = gone
                .flat_map(|number| by_file[number as usize].iter().map(|entry| entry.id))
                .collect();
            expected.sort_unstable();
            for _ in 0..3 {
                let store = Store::open(&own.root()).unwrap();
                assert!(!store.contains(&Id([7; 32])).unwrap());
                assert!(store.is_rebuilt.load(Ordering::Acquire));
                let report = store.check(&mut |_, _| {}).unwrap();
                assert_eq!(lost_ids(&report), expected, "{missing:?} {short:?}");
                drop(store);
                drop(Writer::open(&own.root()));
            }
        }
    }

    #[test]
    fn many_damages_are_named_once_each() {
        let temp = TempDir::new("many-damages");
        create_with_texts(&temp.root(), record::FILE_LIMIT);
        let store = Store::open(&temp.root()).unwrap();
        let entries = entries_of_file(&store, 0);
        let path = store.layout.data_file(0);
        drop(store);
        let pristine = fs::read(&path).unwrap();
        for first in [0, 1] {
            let chosen = entries.iter().skip(first).step_by(2);
            let mut bytes = pristine.clone();
            for entry in chosen.clone() {
                let start = entry.position.offset as usize;
                bytes[start..start + 8].fill(0);
            }

            fs::write(&path, bytes).unwrap();
            let mut expected: Vec<Id> = chosen.map(|entry| entry.id).collect();
            expected.sort_unstable();
            for _ in 0..3 {
                let store = Store::open(&temp.root()).unwrap();
                let report = store.check(&mut |_, _| {}).unwrap();
                assert_eq!(lost_ids(&report), expected);
                assert_eq!(report.damages.len(), expected.len());
                assert!(!store.contains(&Id([7; 32])).unwrap());
                drop(store);
                Writer::open(&temp.root()).unwrap().finish();
            }
        }
    }

    #[test]
    fn a_shortened_file_in_a_mirror_is_noticed() {
        let temp = TempDir::new("short-mirror");
        create_with_texts(&temp.root(), 8192);
        let source = Store::open(&temp.root()).unwrap();
        let copy = temp.0.join("copy");
        let mut mirror = source.mirror_to(&copy).unwrap();
        mirror.copy(&mut |_, _| {}).unwrap();

        let path = copy.join("data/000002.dat");
        let entries = entries_of_file(&source, 2);
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_len(entries[1].position.offset).unwrap();
        drop(file);
        let report = mirror.check(&mut |_, _| {}).unwrap();
        assert_eq!(lost_ids(&report).len(), entries.len() - 1);
        mirror.publish().unwrap();
        let refused = source.mirror_to(&copy).err().unwrap();
        assert!(refused.message.contains("사본이 손상"), "{refused}");
    }

    #[test]
    fn every_failure_after_the_first_gives_the_same_reason() {
        let temp = TempDir::new("same-reason");
        create_with_texts(&temp.root(), record::FILE_LIMIT);
        let writer = Writer::open(&temp.root()).unwrap();
        fs::create_dir(writer.layout.data_file(1)).unwrap();
        lock(&writer.appender).set_file_limit(100);
        writer.put_file(&mut &b"fills the buffer"[..]).unwrap();
        let first = writer.flush().unwrap_err();
        let expected = writer.layout.data_file(1);
        assert!(first.message.ends_with(&layout::show(&expected)), "{first}");
        for number in 0..3u8 {
            let next = writer.put_file(&mut &[number][..]).unwrap_err();
            assert_eq!(next.message, first.message);
            assert_eq!(writer.flush().unwrap_err().message, first.message);
        }
    }

    #[test]
    fn an_index_that_wrongly_says_absent_is_rebuilt() {
        let temp = TempDir::new("liar");
        let stored = create_with_texts(&temp.root(), record::FILE_LIMIT);
        let store = Store::open(&temp.root()).unwrap();
        let mut entries = entries_of_file(&store, 0)
            .into_iter()
            .filter(|entry| entry.id != stored[40].id)
            .collect::<Vec<_>>();
        let last = entries.pop().unwrap();
        for pair in entries.as_chunks_mut::<2>().0 {
            let first = pair[0].position;
            pair[0].position = pair[1].position;
            pair[1].position = first;
        }

        entries.push(last);
        entries.sort_by_key(|entry| entry.id);
        fs::remove_dir_all(temp.root().join("index")).unwrap();
        fs::create_dir(temp.root().join("index")).unwrap();
        index::install_segment(&store.layout, store.project(), store.head().end, &entries);

        let deceived = Store::open(&temp.root()).unwrap();
        assert!(matches!(deceived.index.find(&stored[40].id), Ok(None)));
        assert!(deceived.contains(&stored[40].id).unwrap());
        assert_holds_texts(&deceived, &stored);
        assert_holds_texts(&Store::open(&temp.root()).unwrap(), &stored);

        for file in fs::read_dir(temp.root().join("index")).unwrap() {
            fs::remove_file(file.unwrap().path()).unwrap();
        }

        index::install_segment(&store.layout, store.project(), store.head().end, &entries);
        let mut writer = Writer::open(&temp.root()).unwrap();
        for (reference, text) in stored.iter().zip(texts()) {
            assert_eq!(writer.put_file(&mut text.as_slice()).unwrap(), *reference);
        }

        let op = put_op(&writer, "again".into()).unwrap();
        writer.publish(&op).unwrap();
        writer.finish();
        assert_holds_texts(&Store::open(&temp.root()).unwrap(), &stored);
    }

    #[test]
    fn many_threads_survive_a_rebuild() {
        let temp = TempDir::new("rebuild-threads");
        let stored = create_with_texts(&temp.root(), record::FILE_LIMIT);
        let path = fs::read_dir(temp.root().join("index"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let mut bytes = fs::read(&path).unwrap();
        bytes[4096 + 10] ^= 1;
        bytes[2 * 4096 + 10] ^= 1;
        fs::write(&path, bytes).unwrap();
        let writer = Writer::open(&temp.root()).unwrap();
        let items: Vec<_> = stored.iter().zip(texts()).collect();
        let outcomes = parallel_map(&items, |(reference, text)| {
            let mut fresh = text.clone();
            fresh.push(1);
            let added = writer.put_file(&mut fresh.as_slice()).unwrap();
            writer.read_file_to_vec(&added).unwrap() == fresh
                && writer.read_file_to_vec(reference).unwrap() == *text
        });
        assert!(outcomes.into_iter().all(|is_right| is_right));
    }
}
