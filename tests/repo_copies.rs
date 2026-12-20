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

fn plain(path: &Path) -> String {
    let text = path.to_str().unwrap();
    text.trim_start_matches(r"\\?\").to_owned()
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
