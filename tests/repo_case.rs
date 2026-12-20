mod repo_support;

use std::fs;

use repo_support::*;
use sourcemanager::repo::{CommitOptions, Repo};
use sourcemanager::wpath::WPath;

fn rename(place: &Place, from: &str, to: &str) {
    let between = place.path("between");
    fs::rename(place.path(from), &between).unwrap();
    fs::rename(between, place.path(to)).unwrap();
}

fn restore(place: &Place, path: &str, from: Option<&str>) -> Vec<String> {
    let before = place.picture();
    let repo = place.repo();
    let outcome = repo.restore(&[wpath(path)], from).unwrap();
    if !outcome.changes.is_empty() {
        let after = place.picture();
        repo.undo(false).unwrap();
        assert_same(
            &place.picture(),
            &before,
            &format!("undo of restore {path}"),
        );
        repo.redo(false).unwrap();
        assert_same(&place.picture(), &after, &format!("redo of restore {path}"));
    }

    place.assert_sound();
    describe(&outcome.changes)
}

#[test]
fn a_file_renamed_only_in_case_is_put_back() {
    for typed in ["", "A.txt", "a.txt"] {
        for content in ["1", "edited by me"] {
            let place = Place::new("case-file");
            place.write("A.txt", "1");
            place.write("b", "1");
            place.commit("1");
            rename(&place, "A.txt", "a.txt");
            place.write("a.txt", content);
            set_attributes(&place.path("a.txt"), 1);
            assert_eq!(place.status(), ["-A.txt", "+a.txt"]);
            let done = restore(&place, typed, None);
            assert_eq!(done, ["+A.txt", "-a.txt"], "{typed} {content}");
            assert_eq!(place.status(), Vec::<String>::new());
            let files = place.picture().files;
            assert_eq!(files[&wpath("A.txt")], (b"1".to_vec(), 1));
        }
    }
}

#[test]
fn a_folder_renamed_only_in_case_is_put_back() {
    for typed in ["", "Dir", "dir"] {
        let place = Place::new("case-folder");
        place.write("Dir/a", "1");
        place.write("Dir/Sub/b", "1");
        place.commit("1");
        rename(&place, "Dir", "dir");
        rename(&place, "dir/Sub", "dir/sub");
        place.write("dir/a", "edited");
        place.write("dir/new", "never saved");
        restore(&place, typed, None);
        assert_eq!(place.status(), ["+Dir/new"], "{typed}");
        assert_eq!(place.read("Dir/a"), "1");
    }
}

#[test]
fn one_file_put_back_leaves_the_folder_name_to_the_others() {
    let place = Place::new("case-one");
    place.write("Dir/a", "1");
    place.write("Dir/b", "1");
    place.commit("1");
    rename(&place, "Dir", "dir");
    place.write("dir/a", "2");
    place.commit("2");
    assert_eq!(restore(&place, "Dir/a", Some("HEAD~1")), ["*dir/a"]);
    assert_eq!(place.status(), ["*dir/a"]);
    place.delete("dir/a");
    assert_eq!(restore(&place, "Dir/a", Some("HEAD~1")), ["+dir/a"]);
    assert_eq!(place.status(), ["*dir/a"]);
    assert_eq!(place.read("dir/a"), "1");
    assert_eq!(restore(&place, "", None), ["*dir/a"]);
    restore(&place, "", Some("HEAD~1"));
    assert_eq!(
        place.status(),
        ["+Dir/a", "+Dir/b", "-dir/a", "-dir/b"],
        "the whole folder takes its old name"
    );
}

#[test]
fn a_new_file_keeps_the_name_of_its_folder() {
    let place = Place::new("case-new");
    place.write("Dir/a", "1");
    place.write(".gitignore", "*.log\n");
    place.commit("1");
    place.delete("Dir/a");
    fs::remove_dir(place.path("Dir")).unwrap();
    place.write("dir/new", "never saved");
    assert_eq!(restore(&place, "Dir/a", None), ["+dir/a"]);
    assert_eq!(place.status(), ["-Dir/a", "+dir/a", "+dir/new"]);
    place.repo().undo(false).unwrap();
    assert_eq!(restore(&place, "", None), ["+Dir/a"]);
    assert_eq!(
        place.status(),
        ["+Dir/new"],
        "the whole folder takes its saved name"
    );
    place.repo().undo(false).unwrap();

    place.delete("dir/new");
    place.write("dir/only.log", "ignored");
    let repo = place.repo();
    repo.restore(&[wpath("")], None).unwrap();
    assert_eq!(place.status(), Vec::<String>::new());
    assert_eq!(place.read("Dir/only.log"), "ignored");
}

#[test]
fn a_folder_of_ignored_files_gets_its_name_back() {
    type Command = fn(&Repo);
    let commands: [(&str, Command); 3] = [
        ("switch", |repo| drop(repo.switch("b", false).unwrap())),
        ("merge", |repo| drop(repo.merge("b", None).unwrap())),
        ("restore", |repo| {
            drop(repo.restore(&[wpath("sub")], Some("b")).unwrap());
        }),
    ];
    for (name, command) in commands {
        let place = Place::new("case-ignored");
        place.write(".gitignore", "*.log\n");
        place.commit("1");
        place.repo().switch_to_new("b").unwrap();
        place.write("sub/deep/x", "x");
        place.commit("2");
        place.repo().switch("main", false).unwrap();
        place.write("SUB/k.log", "ignored");
        place.write("SUB/Deep/k.log", "ignored");

        let repo = place.repo();
        let before = place.picture();
        command(&repo);
        let op = repo.read().unwrap().op;
        let names: Vec<&WPath> = op.folder_names().collect();
        assert_eq!(names, [&wpath("SUB"), &wpath("SUB/Deep")], "{name}");
        assert_eq!(op.file_changes().count(), 1, "{name}");
        let after = place.picture();
        assert!(after.files.contains_key(&wpath("sub/deep/k.log")), "{name}");
        for round in 0..3 {
            assert_eq!(repo.undo_list(1).unwrap()[0].files, 1, "{name}");
            assert_eq!(repo.undo(false).unwrap().files, 1, "{name}");
            assert_same(&place.picture(), &before, &format!("{name} undo {round}"));
            assert_eq!(repo.redo_list(1).unwrap()[0].files, 1, "{name}");
            repo.redo(false).unwrap();
            assert_same(&place.picture(), &after, &format!("{name} redo {round}"));
        }

        place.write("sub/mine", "new");
        repo.undo(false).unwrap();
        assert_eq!(place.status(), ["+SUB/mine"], "{name}");
        repo.redo(false).unwrap();
        place.delete("sub/mine");
        place.delete("sub/deep/x");
        assert_eq!(repo.undo(false).unwrap().files, 0, "{name}");
        assert_same(&place.picture(), &before, &format!("{name} names only"));
        place.assert_sound();
    }
}

#[test]
fn undo_goes_on_after_a_folder_changed_only_in_case() {
    let place = Place::new("case-undo");
    place.write("dir/a", "1");
    place.write("dir/b", "1");
    place.commit("1");
    place.write("dir/a", "2");
    place.repo().restore(&[wpath("dir/a")], None).unwrap();
    rename(&place, "dir", "DIR");
    let before = place.picture();
    let refused = place.repo().undo(false).unwrap_err();
    assert!(refused.message.contains("DIR/a"), "{refused}");
    assert!(!refused.message.contains("dir/a"), "{refused}");
    assert_same(&place.picture(), &before, "refused");
    place.repo().undo(true).unwrap();
    assert_eq!(place.read("dir/a"), "2");
    assert!(place.exists("dir/a") && place.exists("dir/b") && !place.exists("DIR/a"));
    place.repo().redo(false).unwrap();
    assert_same(&place.picture(), &before, "redo");
    place.repo().undo(false).unwrap();
    assert_eq!(place.read("dir/a"), "2");
    place.assert_sound();
}

#[test]
fn undo_goes_on_after_a_file_changed_only_in_case() {
    let place = Place::new("case-undo-file");
    place.write("a.txt", "1");
    place.commit("1");
    place.write("a.txt", "2");
    place.repo().restore(&[wpath("a.txt")], None).unwrap();
    fs::rename(place.path("a.txt"), place.path("A.TXT")).unwrap();
    let before = place.picture();
    let refused = place.repo().undo(false).unwrap_err().message;
    assert!(refused.contains("\n  A.TXT\n"), "{refused}");
    place.repo().undo(true).unwrap();
    assert_eq!(place.read("a.txt"), "2");
    assert!(place.exists("a.txt") && !place.exists("A.TXT"));
    place.repo().redo(false).unwrap();
    assert_same(&place.picture(), &before, "redo");
}

#[test]
fn undo_brings_back_a_removed_file_beside_its_other_spelling() {
    let place = Place::new("case-undo-removed");
    place.write("x", "1");
    place.commit("0");
    place.repo().create_branch("b", None).unwrap();
    place.write("a", "1");
    place.commit("1");
    place.repo().switch("b", false).unwrap();
    place.write("A", "mine");
    let refused = place.repo().undo(false).unwrap_err();
    assert!(refused.message.contains("\n  A\n"), "{refused}");
    place.repo().undo(true).unwrap();
    assert!(place.exists("a") && !place.exists("A"));
    place.repo().redo(false).unwrap();
    assert!(place.exists("A") && !place.exists("a"));
    assert_eq!(place.read("A"), "mine");
}

#[test]
fn saving_one_file_of_a_renamed_folder_tells_to_save_the_folder() {
    let place = Place::new("case-partly");
    place.write("my src/a", "1");
    place.write("my src/b", "1");
    place.commit("1");
    rename(&place, "my src", "My Src");
    place.write("My Src/a", "2");
    let save = |path: &str| {
        place.repo().commit(&CommitOptions {
            message: "2".into(),
            paths: vec![wpath(path)],
            ..CommitOptions::default()
        })
    };
    let refused = save("My Src/a").unwrap_err().message;
    assert!(
        refused.contains("sm commit -m \"설명\" \"my src\""),
        "{refused}"
    );
    save("my src").unwrap();
    assert!(place.status().is_empty());
}
