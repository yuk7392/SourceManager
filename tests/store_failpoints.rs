#![cfg(feature = "failpoints")]

mod store_support;

use std::collections::HashSet;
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

    let mut writer = Writer::open(root).unwrap();
    writer.clear_journal().unwrap();
    let op = record(&writer, "after", &new_files()).unwrap();
    writer.publish(&op).unwrap();
    writer.finish();
    let store = Store::open(root).unwrap();
    assert_eq!(history(&store).len(), expected.len() + 1, "{name}");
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
