#![cfg(feature = "failpoints")]

mod store_support;

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use sourcemanager::store::{JournalState, Store, Writer, failpoint};
use store_support::*;

fn new_files() -> Files {
    let mut files = small_files("new", 300);
    files.push(("big".into(), Noise::new(21).bytes(9_000_000)));
    files
}

fn die_in(test: &str, root: &Path, failpoint: &str) -> bool {
    let output = child(test, root)
        .env("SM_FAILPOINT", failpoint)
        .output()
        .unwrap();
    let has_died = output.status.code() == Some(failpoint::EXIT_CODE as i32);
    assert!(
        has_died || output.status.success(),
        "{failpoint}: {output:?}"
    );
    has_died
}

#[test]
#[ignore = "started by other tests"]
fn change_child() {
    let mut writer = Writer::open(&child_root()).unwrap();
    let op = record(&writer, "new", &new_files()).unwrap();
    writer.write_journal(&op).unwrap();
    writer.publish(&op).unwrap();
    writer.clear_journal().unwrap();
    writer.save_index();
}

fn is_published_after(name: &str) -> bool {
    matches!(
        name,
        failpoint::HEAD_FIRST
            | failpoint::HEAD_SECOND
            | failpoint::JOURNAL_BEFORE_DELETE
            | failpoint::JOURNAL_AFTER_DELETE
            | failpoint::INDEX_PARTIAL
    )
}

fn is_interrupted_after(name: &str) -> bool {
    matches!(name, failpoint::JOURNAL_PLACED | failpoint::HEAD_FIRST_HALF)
}

fn verify_after(root: &Path, name: &str) {
    let old = small_files("old", 200);
    let store = Store::open(root).unwrap();
    let is_published = is_published_after(name);
    let expected: &[&str] = if is_published {
        &["old", "new"]
    } else {
        &["old"]
    };
    assert_eq!(history(&store), expected, "{name}");
    if is_published {
        assert_holds(&store, &store.head().op, &new_files());
    } else {
        assert_holds(&store, &store.head().op, &old);
    }

    let report = store.check(&mut |_, _| {}).unwrap();
    assert!(report.damages.is_empty(), "{name}: {report:?}");
    let torn_heads = (name == failpoint::HEAD_FIRST_HALF) as usize;
    assert_eq!(report.damaged_heads.len(), torn_heads, "{name}");
    match *store.journal() {
        JournalState::Interrupted(journal) => {
            assert!(is_interrupted_after(name), "{name}");
            assert_eq!(history_from(&store, journal.op), ["old", "new"]);
            assert_holds(&store, &journal.op, &new_files());
        }
        JournalState::Clean => assert!(!is_interrupted_after(name), "{name}"),
        state => panic!("{name}: {state:?}"),
    }

    let mut labels = expected.to_vec();
    if settle(root) {
        labels.extend(["new", "undo"]);
    }

    let op = append(root, "after", &new_files());
    labels.push("after");
    let store = Store::open(root).unwrap();
    assert_eq!(history(&store), labels, "{name}");
    assert_holds(&store, &op, &new_files());
    assert_intact(&store);
}

#[test]
fn every_failpoint_leaves_a_whole_store() {
    let mut reached = HashSet::new();
    for name in failpoint::names() {
        for count in 1..20 {
            let temp = TempDir::new(&format!("fail-{name}-{count}"));
            create(&temp.root(), "old", &small_files("old", 200));
            if !die_in("change_child", &temp.root(), &format!("{name}:{count}")) {
                break;
            }

            reached.insert(*name);
            verify_after(&temp.root(), name);
        }
    }

    assert_eq!(reached.len(), failpoint::names().len(), "{reached:?}");
}

#[test]
fn a_torn_head_never_destroys_the_newest_one() {
    for published in 1..=3 {
        let temp = TempDir::new(&format!("torn-{published}"));
        create(&temp.root(), "old", &small_files("old", 200));
        for _ in 0..published {
            assert!(die_in("change_child", &temp.root(), failpoint::HEAD_FIRST));
        }

        assert!(die_in(
            "change_child",
            &temp.root(),
            failpoint::HEAD_FIRST_HALF
        ));
        let store = Store::open(&temp.root()).unwrap();
        assert_eq!(history(&store).len(), 1 + published);
        assert_holds(&store, &store.head().op, &new_files());
    }
}

#[test]
#[ignore = "started by other tests"]
fn create_child() {
    create(&child_root(), "old", &small_files("old", 200));
}

#[test]
fn dying_while_creating_never_leaves_half_a_store() {
    let mut deaths = 0;
    for name in failpoint::names() {
        let temp = TempDir::new(&format!("create-{name}"));
        if !die_in("create_child", &temp.root(), name) {
            continue;
        }

        deaths += 1;
        if Store::open(&temp.root()).is_err() {
            create(&temp.root(), "old", &small_files("old", 200));
        }

        let store = Store::open(&temp.root()).unwrap();
        assert_eq!(history(&store), ["old"]);
        assert_intact(&store);
    }

    assert!(deaths >= 6, "{deaths}");
}

#[test]
#[ignore = "started by other tests"]
fn mirror_child() {
    let root = child_root();
    let source = Store::open(&root).unwrap();
    let mut mirror = source.mirror_to(&root.join("../copy/.sm")).unwrap();
    mirror.copy(&mut |_, _| {}).unwrap();
    assert!(mirror.check(&mut |_, _| {}).unwrap().is_intact());
    mirror.publish().unwrap();
}

#[test]
fn dying_while_mirroring_keeps_the_previous_copy() {
    for has_previous in [false, true] {
        let mut deaths = 0;
        for name in failpoint::names() {
            let temp = TempDir::new(&format!("mirror-{has_previous}-{name}"));
            let copy = temp.join("copy/.sm");
            create(&temp.root(), "old", &small_files("old", 200));
            if has_previous {
                let finished = child("mirror_child", &temp.root()).output().unwrap();
                assert!(finished.status.success(), "{finished:?}");
            }

            append(&temp.root(), "new", &new_files());
            if !die_in("mirror_child", &temp.root(), name) {
                continue;
            }

            deaths += 1;
            match Store::open(&copy) {
                Ok(store) => {
                    let labels = history(&store);
                    let expected: &[&str] = if is_published_after(name) {
                        &["old", "new"]
                    } else {
                        &["old"]
                    };
                    assert_eq!(labels, expected, "{name}");
                    let report = store.check(&mut |_, _| {}).unwrap();
                    assert!(report.damages.is_empty(), "{name}");
                }
                Err(error) => assert!(!has_previous, "{name}: {error}"),
            }

            let finished = child("mirror_child", &temp.root()).output().unwrap();
            assert!(finished.status.success(), "{name}: {finished:?}");
            let store = Store::open(&copy).unwrap();
            assert_eq!(history(&store), ["old", "new"]);
            assert_holds(&store, &store.head().op, &new_files());
            assert_intact(&store);
        }

        assert!(deaths >= 6, "{deaths}");
    }
}

#[test]
#[ignore = "started by other tests"]
fn failing_child() {
    let mut writer = Writer::open(&child_root()).unwrap();
    let is_undo = matches!(writer.journal(), JournalState::Interrupted(_));
    let label = if is_undo { "undo" } else { "new" };
    let op = record(&writer, label, &small_files(label, 20)).unwrap();
    let describe = |result: sourcemanager::Result<()>| match result {
        Ok(()) => "ok".to_owned(),
        Err(error) => format!("{:?}", error.kind),
    };
    let state = |writer: &Writer| match writer.journal() {
        JournalState::Clean => "clean",
        JournalState::Running(_) => "running",
        JournalState::Interrupted(_) => "interrupted",
        JournalState::Damaged => "damaged",
    };
    let written = describe(writer.write_journal(&op));
    println!("outcome=journal {written} {}", state(&writer));
    if written == "ok" {
        let published = describe(writer.publish(&op));
        println!("outcome=publish {published} {}", state(&writer));
        let cleared = describe(writer.clear_journal());
        println!("outcome=clear {cleared} {}", state(&writer));
    }

    writer.finish();
}

fn outcomes(root: &Path, errors: &str) -> Vec<String> {
    let output = child("failing_child", root)
        .env("SM_IO_ERROR", errors)
        .output()
        .unwrap();
    assert!(output.status.success(), "{errors}: {output:?}");
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| line.split_once("outcome=").map(|(_, told)| told.to_owned()))
        .collect()
}

fn interrupt(root: &Path) {
    let mut writer = Writer::open(root).unwrap();
    let cut = record(&writer, "cut", &new_files()).unwrap();
    writer.write_journal(&cut).unwrap();
}

#[test]
fn write_errors_never_pass_for_success_or_lose_the_interrupted_command() {
    let cases: [(&str, &[&str], &[&str]); 9] = [
        (
            "head-open",
            &["journal ok running", "publish Io running", "clear ok clean"],
            &[
                "journal ok running",
                "publish Io running",
                "clear ok interrupted",
            ],
        ),
        (
            "data-confirm",
            &["journal Io clean"],
            &["journal Io interrupted"],
        ),
        (
            "journal-write",
            &["journal Io clean"],
            &["journal Io interrupted"],
        ),
        (
            "journal-place",
            &["journal Io clean"],
            &["journal Io interrupted"],
        ),
        (
            "journal-confirm",
            &["journal Io clean"],
            &["journal Io interrupted"],
        ),
        (
            "journal-confirm,journal-delete",
            &["journal Io running"],
            &["journal Io interrupted"],
        ),
        (
            "head-confirm",
            &["journal ok running", "publish Io running", "clear ok clean"],
            &[
                "journal ok running",
                "publish Io running",
                "clear ok interrupted",
            ],
        ),
        (
            "head-confirm,head-revert",
            &[
                "journal ok running",
                "publish Unsettled running",
                "clear Unsettled running",
            ],
            &[
                "journal ok running",
                "publish Unsettled running",
                "clear Unsettled running",
            ],
        ),
        (
            "data-write",
            &["journal Io clean"],
            &["journal Io interrupted"],
        ),
    ];
    for (errors, expected, expected_undo) in cases {
        let temp = TempDir::new(&format!("errors-{}", errors.replace(',', "-")));
        create(&temp.root(), "old", &small_files("old", 200));
        assert_eq!(outcomes(&temp.root(), errors), expected, "{errors}");
        let store = Store::open(&temp.root()).unwrap();
        let is_unknown = errors.ends_with("revert");
        let is_left = errors.ends_with("journal-delete");
        assert_eq!(temp.root().join("journal").exists(), is_unknown || is_left);
        assert!(history(&store) == ["old"] || is_unknown && history(&store) == ["old", "new"]);
        assert_intact(&store);
        assert_eq!(settle(&temp.root()), is_left);

        interrupt(&temp.root());
        let before = history(&Store::open(&temp.root()).unwrap());
        assert_eq!(outcomes(&temp.root(), errors), expected_undo, "{errors}");
        let store = Store::open(&temp.root()).unwrap();
        assert!(store.check(&mut |_, _| {}).unwrap().damages.is_empty());
        match *store.journal() {
            JournalState::Interrupted(journal) => {
                assert_eq!(history(&store), before);
                let op: sourcemanager::store::Op = store.read(&journal.op).unwrap();
                assert_eq!(op.command, "cut", "{errors}");
                assert_holds(&store, &journal.op, &new_files());
            }
            JournalState::Clean => assert!(is_unknown),
            state => panic!("{errors}: {state:?}"),
        }

        settle(&temp.root());
        assert_intact(&Store::open(&temp.root()).unwrap());
    }
}

#[test]
#[ignore = "started by other tests"]
fn opening_child() {
    match Writer::open(&child_root()) {
        Ok(_) => println!("outcome=open"),
        Err(error) => println!("outcome={:?}", error.kind),
    }
}

#[test]
fn nothing_is_removed_before_the_newest_head_is_confirmed() {
    let temp = TempDir::new("head-settle");
    create(&temp.root(), "old", &small_files("old", 200));
    assert!(die_in("change_child", &temp.root(), failpoint::HEAD_FIRST));
    assert!(temp.root().join("journal").exists());
    let heads = ["head.a", "head.b"].map(|name| fs::read(temp.root().join(name)).unwrap());
    assert_ne!(heads[0], heads[1]);
    let data = temp.root().join("data/000000.dat");
    let file = fs::OpenOptions::new().write(true).open(&data).unwrap();
    let length = file.metadata().unwrap().len() + 100;
    file.set_len(length).unwrap();
    drop(file);

    for errors in [failpoint::HEAD_SETTLE, failpoint::HEAD_OPEN] {
        let output = child("opening_child", &temp.root())
            .env("SM_IO_ERROR", errors)
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("outcome=Io"), "{text}");
        assert!(temp.root().join("journal").exists());
        assert_eq!(fs::metadata(&data).unwrap().len(), length);
        for (name, head) in ["head.a", "head.b"].iter().zip(&heads) {
            assert!(fs::read(temp.root().join(name)).unwrap() == *head);
        }
    }

    drop(Writer::open(&temp.root()).unwrap());
    assert!(!temp.root().join("journal").exists());
    assert_eq!(fs::metadata(&data).unwrap().len(), length - 100);
    assert_intact(&Store::open(&temp.root()).unwrap());
}

#[test]
fn a_new_data_file_that_cannot_be_confirmed_stops_the_creation() {
    let temp = TempDir::new("errors-data-dir");
    let output = child("create_child", &temp.root())
        .env("SM_IO_ERROR", failpoint::DATA_DIR_CONFIRM)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(Store::open(&temp.root()).is_err());
    create(&temp.root(), "old", &small_files("old", 200));
    assert_intact(&Store::open(&temp.root()).unwrap());
}

#[test]
fn dying_while_undoing_an_interrupted_command_keeps_its_contents() {
    for name in failpoint::names() {
        let temp = TempDir::new(&format!("undo-{name}"));
        create(&temp.root(), "old", &small_files("old", 200));
        interrupt(&temp.root());
        if !die_in("failing_child", &temp.root(), name) {
            continue;
        }

        let store = Store::open(&temp.root()).unwrap();
        let newest = match *store.journal() {
            JournalState::Interrupted(journal) => journal.op,
            _ => store.head().op,
        };
        assert_eq!(history_from(&store, newest)[..2], ["old", "cut"], "{name}");
        settle(&temp.root());
        let store = Store::open(&temp.root()).unwrap();
        assert_eq!(history(&store)[..3], ["old", "cut", "undo"], "{name}");
        assert_intact(&store);
    }
}

#[test]
#[ignore = "started by other tests"]
fn restoring_child() {
    let mut writer = Writer::open(&child_root()).unwrap();
    let undo = record(&writer, "undo", &Vec::new()).unwrap();
    writer.write_journal(&undo).unwrap();
    writer.clear_journal().unwrap();
}

#[test]
fn dying_while_restoring_the_interrupted_command_keeps_its_contents() {
    for place in [failpoint::JOURNAL_TEMPORARY, failpoint::JOURNAL_PLACED] {
        for count in 1..=2 {
            let temp = TempDir::new(&format!("restore-{place}-{count}"));
            create(&temp.root(), "old", &small_files("old", 20));
            interrupt(&temp.root());
            let name = format!("{place}:{count}");
            assert!(die_in("restoring_child", &temp.root(), &name));
            assert!(settle(&temp.root()));
            let store = Store::open(&temp.root()).unwrap();
            assert_eq!(history(&store)[..3], ["old", "cut", "undo"], "{name}");
            assert_intact(&store);
        }
    }
}
