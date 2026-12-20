mod repo_support;

use std::fs;

use repo_support::*;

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
    for typed in ["Dir/a", ""] {
        assert_eq!(restore(&place, typed, None), ["+dir/a"], "{typed}");
        assert_eq!(place.status(), ["-Dir/a", "+dir/a", "+dir/new"]);
        place.repo().undo(false).unwrap();
    }

    place.delete("dir/new");
    place.write("dir/only.log", "ignored");
    let repo = place.repo();
    repo.restore(&[wpath("")], None).unwrap();
    assert_eq!(place.status(), Vec::<String>::new());
    assert_eq!(place.read("Dir/only.log"), "ignored");
}
