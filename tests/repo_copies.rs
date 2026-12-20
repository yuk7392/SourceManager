mod repo_support;

use std::fs;
use std::path::{Path, PathBuf};

use repo_support::*;
use sourcemanager::repo::{BackupOutcome, CloneOutcome, Repo};
use sourcemanager::{ErrorKind, Result};

fn backup(repo: &Repo, folder: &Path) -> Result<BackupOutcome> {
    repo.backup(folder, &mut |_, _, _| {})
}

fn clone(copy: &Path, target: &Path) -> Result<CloneOutcome> {
    Repo::clone(copy, target, &mut |_, _, _| {})
}

fn join(link: &Path, target: &Path) {
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(plain(link))
        .arg(plain(target))
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

fn names_in(dir: &Path) -> Vec<String> {
    let items = fs::read_dir(dir).unwrap();
    let mut names: Vec<String> = items
        .map(|item| item.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn a_backup_never_lands_on_its_own_project() {
    let place = Place::new("copies-own");
    place.write("src/a", "1");
    place.commit("1");
    let parent = place.root.parent().unwrap().to_path_buf();
    let link = place.beside("link");
    join(&link, &parent);
    let head = fs::read(place.root.join(".sm/head.a")).unwrap();
    let names = names_in(&parent);
    let folders: [PathBuf; 7] = [
        parent.clone(),
        plain(&parent).to_uppercase().into(),
        format!(r"{}\..", plain(&place.root)).into(),
        place.path("src"),
        place.path("src/new"),
        link.clone(),
        link.join(r"project\src\new"),
    ];
    for folder in &folders {
        let refused = backup(&place.repo(), folder).unwrap_err();
        assert_eq!(refused.kind, ErrorKind::Stopped, "{folder:?} {refused}");
        assert!(
            refused.message.contains("다른 드라이브나 폴더"),
            "{refused}"
        );
        assert_eq!(names_in(&parent), names, "{folder:?}");
        assert_eq!(names_in(&place.root), [".sm", "src"], "{folder:?}");
        assert_eq!(names_in(&place.path("src")), ["a"], "{folder:?}");
    }

    assert_eq!(fs::read(place.root.join(".sm/head.a")).unwrap(), head);
    fs::remove_dir(&link).unwrap();
    place.assert_sound();
}

#[test]
fn a_backup_never_lands_around_its_own_project() {
    let outer = Place::empty("copies-around");
    let root = outer.root.join("project");
    fs::create_dir(&root).unwrap();
    let repo = Repo::init(&root).unwrap();
    let refused = backup(&repo, outer.root.parent().unwrap()).unwrap_err();
    assert!(refused.message.contains("겹쳐"), "{refused}");
    assert_eq!(names_in(&outer.root), ["project"]);
}

#[test]
fn a_clone_never_lands_inside_the_record_it_reads() {
    let place = Place::new("copies-inside");
    place.write("a", "1");
    place.commit("1");
    let copy = backup(&place.repo(), &place.beside("copies"))
        .unwrap()
        .place;
    let record = copy.join(".sm");
    let names = names_in(&record);
    let data = names_in(&record.join("data"));
    for inside in [r".sm\new", r".sm\data\new"] {
        for source in [&copy, &record] {
            let refused = clone(source, &copy.join(inside)).unwrap_err();
            assert_eq!(refused.kind, ErrorKind::Stopped, "{refused}");
            assert_eq!(names_in(&record), names);
            assert_eq!(names_in(&record.join("data")), data);
        }
    }
}

#[test]
fn a_backup_changes_nothing_where_other_files_are() {
    let place = Place::new("copies-live");
    place.write("a", "1");
    place.commit("1");
    let first = backup(&place.repo(), &place.beside("usb")).unwrap().place;
    let live = place.beside("live").join("project");
    clone(&first, &live).unwrap();
    place.write("a", "2");
    place.write("b", "2");
    place.commit("2");

    let heads =
        |root: &Path| ["head.a", "head.b"].map(|name| fs::read(root.join(".sm").join(name)).ok());
    let before = heads(&live);
    let refused = backup(&place.repo(), &place.beside("live")).unwrap_err();
    assert_eq!(refused.kind, ErrorKind::Stopped);
    assert!(
        refused.message.contains("다른 폴더를 고르세요"),
        "{refused}"
    );
    assert!(heads(&live) == before);
    assert!(
        Repo::open(&live)
            .unwrap()
            .status()
            .unwrap()
            .changes
            .is_empty()
    );

    let unrelated = place.beside("notes").join("project");
    fs::create_dir_all(unrelated.join("empty")).unwrap();
    let refused = backup(&place.repo(), &place.beside("notes")).unwrap_err();
    assert!(refused.message.contains("empty"), "{refused}");
    assert_eq!(names_in(&unrelated), ["empty"]);

    assert!(!backup(&place.repo(), &place.beside("usb")).unwrap().is_new);
    let prepared = place.beside("prepared");
    fs::create_dir_all(prepared.join("project")).unwrap();
    assert!(backup(&place.repo(), &prepared).unwrap().is_new);
}

#[test]
fn a_clone_of_a_merge_in_progress_starts_afresh() {
    let place = Place::new("copies-merging");
    place.write("a", "1\n2\n3\n");
    place.commit("base");
    place.repo().switch_to_new("topic").unwrap();
    place.write("a", "1\ntopic\n3\n");
    place.write("only topic", "t");
    place.commit("topic");
    place.repo().switch("main", false).unwrap();
    place.write("a", "1\nmain\n3\n");
    place.commit("main");
    place.repo().merge("topic", None).unwrap();

    let copy = backup(&place.repo(), &place.beside("usb")).unwrap().place;
    let target = place.beside("cloned");
    assert!(clone(&copy, &target).unwrap().was_merging);
    let repo = Repo::open(&target).unwrap();
    let files = snapshot(&target);
    assert!(repo.undo_list(10).unwrap().is_empty());
    for refused in [repo.undo(false), repo.undo(true), repo.redo(false)] {
        assert_eq!(refused.unwrap_err().kind, ErrorKind::Stopped);
    }

    assert_same_files(&snapshot(&target), &files, "nothing to undo");
    let status = repo.status().unwrap();
    assert!(status.merge.is_none() && status.changes.is_empty());
    repo.merge("topic", None).unwrap();
    assert!(target.join("only topic").exists());
    repo.undo(false).unwrap();
    assert_same_files(&snapshot(&target), &files, "undo of the new merge");
    assert!(repo.verify(&mut |_, _| {}).unwrap().is_sound);
}

#[test]
fn commands_from_before_the_copy_are_undone_as_in_the_original() {
    let place = Place::new("copies-undo");
    place.write("a", "1\n2\n3\n");
    place.write("b", "1");
    place.commit("base");
    place.repo().switch_to_new("topic").unwrap();
    place.write("a", "1\ntopic\n3\n");
    place.write("only topic", "t");
    place.commit("topic");
    place.write("b", "shelved");
    place.repo().switch("main", false).unwrap();
    place.write("a", "1\nmain\n3\n");
    place.commit("main");
    place.repo().merge("topic", None).unwrap();
    place
        .repo()
        .resolve(&[wpath("a")], sourcemanager::repo::Resolution::Ours)
        .unwrap();
    place.commit("merged");
    place.write("b", "2");
    place.repo().restore(&[wpath("b")], None).unwrap();

    let copy = backup(&place.repo(), &place.beside("usb")).unwrap().place;
    let target = place.beside("cloned");
    assert!(!clone(&copy, &target).unwrap().was_merging);
    let repo = Repo::open(&target).unwrap();
    let mut undone = 0;
    while !repo.undo_list(1).unwrap().is_empty() {
        let outcomes = [&repo, &place.repo()].map(|repo| repo.undo(false).is_ok());
        assert_eq!(outcomes[0], outcomes[1]);
        if !outcomes[0] {
            repo.undo(true).unwrap();
            place.repo().undo(true).unwrap();
        }

        undone += 1;
        let when = format!("undo {undone}");
        assert_eq!(repo.read().unwrap().state, place.state(), "{when}");
        assert_same_files(&snapshot(&target), &snapshot(&place.root), &when);
    }

    assert!(undone > 8, "{undone}");
}

fn damage(copy: &Path) {
    let data = copy.join(".sm").join("data").join("000000.dat");
    let mut bytes = fs::read(&data).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0xFF;
    fs::write(&data, bytes).unwrap();
}

#[test]
fn a_failed_clone_leaves_what_others_put_there() {
    for is_damaged in [false, true] {
        let place = Place::new("copies-failed");
        place.write("config.json", "saved");
        place.write("src/a", "saved");
        place.commit("1");
        let copy = backup(&place.repo(), &place.beside("usb")).unwrap().place;
        if is_damaged {
            damage(&copy);
        }

        for is_present in [false, true] {
            let target = place.beside("cloned");
            if is_present {
                fs::create_dir(&target).unwrap();
            }

            let mut is_done = false;
            let refused = Repo::clone(&copy, &target, &mut |_, _, _| {
                if !is_done {
                    is_done = true;
                    fs::write(target.join("config.json"), "mine").unwrap();
                    fs::create_dir_all(target.join("src")).unwrap();
                    fs::write(target.join("src").join("notes.txt"), "mine").unwrap();
                }
            });
            assert!(refused.is_err());
            assert_eq!(names_in(&target), ["config.json", "src"]);
            assert_eq!(names_in(&target.join("src")), ["notes.txt"]);
            assert_eq!(fs::read(target.join("config.json")).unwrap(), b"mine");
            fs::remove_dir_all(&target).unwrap();
        }
    }
}

#[test]
fn a_failed_clone_takes_back_only_the_folders_it_made() {
    let place = Place::new("copies-failed-folders");
    place.write("a", "1");
    place.commit("1");
    let copy = backup(&place.repo(), &place.beside("usb")).unwrap().place;
    damage(&copy);
    let outer = place.beside("outer");
    assert!(clone(&copy, &outer.join("made").join("cloned")).is_err());
    assert!(!outer.exists());
    fs::create_dir(&outer).unwrap();
    assert!(clone(&copy, &outer.join("made").join("cloned")).is_err());
    assert_eq!(names_in(&outer), Vec::<String>::new());
    let target = outer.join("cloned");
    fs::create_dir(&target).unwrap();
    assert!(clone(&copy, &target).is_err());
    assert_eq!(names_in(&target), Vec::<String>::new());
}

#[test]
fn a_folder_that_holds_copies_is_told_from_a_copy() {
    let place = Place::new("copies-above");
    place.write("a", "1");
    place.commit("1");
    let usb = place.beside("my usb");
    let target = place.beside("cloned");
    let refused = clone(&usb, &target).unwrap_err().message;
    assert_eq!(refused, format!("폴더가 없습니다: {}", plain(&usb)));
    let copy = backup(&place.repo(), &usb).unwrap().place;
    fs::create_dir(usb.join("other")).unwrap();
    let refused = clone(&usb, &target).unwrap_err().message;
    let command = format!(
        "\n  sm clone \"{}\" {}",
        plain(&copy),
        sourcemanager::wpath::quote_for_shell(plain(&target))
    );
    assert!(refused.ends_with(&command), "{refused}");
    assert!(!target.exists());
    assert!(clone(&usb.join("other"), &target).is_err());
    clone(&copy.join(".sm"), &target).unwrap();
}

#[test]
fn a_backup_into_the_copy_itself_goes_on_there() {
    let place = Place::new("copies-itself");
    place.write("a", "1");
    place.commit("1");
    let usb = place.beside("usb");
    let copy = backup(&place.repo(), &usb).unwrap().place;
    place.write("a", "2");
    place.commit("2");
    let outcome = backup(&place.repo(), &copy).unwrap();
    assert_eq!(outcome.place, copy);
    assert!(!outcome.is_new);
    assert_eq!(names_in(&copy), [".sm"]);
    let renamed = place.beside("renamed copy");
    fs::rename(&copy, &renamed).unwrap();
    assert_eq!(backup(&place.repo(), &renamed).unwrap().place, renamed);
    fs::write(renamed.join("notes"), "mine").unwrap();
    let refused = backup(&place.repo(), &renamed).unwrap_err().message;
    assert!(refused.contains("\n  notes\n"), "{refused}");
    assert!(refused.contains("옮기고 다시 실행"), "{refused}");
    fs::remove_file(renamed.join("notes")).unwrap();
    backup(&place.repo(), &renamed).unwrap();
    let other = Place::new("copies-itself-other");
    other.write("b", "1");
    other.commit("1");
    let outcome = backup(&other.repo(), &renamed).unwrap();
    assert_eq!(outcome.place.parent(), Some(renamed.as_path()));
}

#[test]
fn an_empty_name_is_not_a_folder() {
    let place = Place::new("copies-empty-name");
    let nowhere = Path::new("");
    let refused = backup(&place.repo(), nowhere).unwrap_err();
    assert_eq!(refused.kind, ErrorKind::Usage, "{refused}");
    for (copy, target) in [(nowhere, &*place.root), (&*place.root, nowhere)] {
        let refused = clone(copy, target).unwrap_err();
        assert_eq!(refused.kind, ErrorKind::Usage, "{refused}");
    }
}
