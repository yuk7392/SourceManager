mod repo_support;

use std::fs;

use repo_support::*;
use sourcemanager::repo::Repo;

type Command = fn(&Repo);

const COMMANDS: [(&str, Command); 3] = [
    ("switch", |repo| drop(repo.switch("b", false).unwrap())),
    ("merge", |repo| drop(repo.merge("b", None).unwrap())),
    ("restore", |repo| {
        drop(repo.restore(&[wpath("")], Some("b")).unwrap());
    }),
];

fn set_up(name: &str) -> Place {
    let place = Place::new(name);
    place.write("full/f", "1");
    place.write("full/deep/f", "1");
    place.commit("1");
    place.repo().switch_to_new("b").unwrap();
    place.write("bare/x", "b");
    place.write("chain/of/three/x", "b");
    place.write("plate", "b");
    place.write("Name/x", "b");
    place.write("made/here/x", "b");
    place.delete("full/f");
    place.delete("full/deep/f");
    place.commit("2");
    place.repo().switch("main", false).unwrap();
    for dir in [
        "bare",
        "chain/of/three",
        "chain/side",
        "plate/in/er",
        "plate/other",
        "name",
        "full/empty",
        "full/deep/empty",
        "untouched",
    ] {
        fs::create_dir_all(place.path(dir)).unwrap();
    }

    place
}

#[test]
fn empty_folders_come_back_with_undo() {
    for (name, command) in COMMANDS {
        let place = set_up("folders-empty");
        let repo = place.repo();
        let before = place.picture();
        command(&repo);
        let after = place.picture();
        assert_eq!(place.read("plate"), "b", "{name}");
        let names: Vec<String> = repo
            .read()
            .unwrap()
            .op
            .folder_names()
            .map(ToString::to_string)
            .collect();
        let expected = [
            "bare",
            "chain",
            "chain/of",
            "chain/of/three",
            "name",
            "plate",
            "plate/in",
            "plate/in/er",
            "plate/other",
        ];
        assert_eq!(names, expected, "{name}");
        for round in 0..3 {
            repo.undo(false).unwrap();
            assert_same(&place.picture(), &before, &format!("{name} undo {round}"));
            repo.redo(false).unwrap();
            assert_same(&place.picture(), &after, &format!("{name} redo {round}"));
        }

        place.assert_sound();
    }
}

#[test]
fn folders_removed_by_hand_come_back_and_go_again() {
    let place = set_up("folders-by-hand");
    let repo = place.repo();
    fs::remove_dir(place.path("chain/side")).unwrap();
    let before = place.picture();
    repo.switch("b", false).unwrap();
    for dir in ["bare", "chain", "Name", "made"] {
        fs::remove_dir_all(place.path(dir)).unwrap();
    }

    place.delete("plate");
    let after = place.picture();
    for round in 0..3 {
        repo.undo(false).unwrap();
        assert_same(&place.picture(), &before, &format!("undo {round}"));
        repo.redo(false).unwrap();
        assert_same(&place.picture(), &after, &format!("redo {round}"));
    }

    place.assert_sound();
}

#[test]
fn what_stands_where_an_empty_folder_was_is_left_alone() {
    let place = set_up("folders-taken");
    let repo = place.repo();
    repo.switch("b", false).unwrap();
    for dir in ["bare", "chain"] {
        fs::remove_dir_all(place.path(dir)).unwrap();
        place.write(dir, "mine");
    }

    place.write("Name/mine", "mine");
    repo.undo(false).unwrap();
    for name in ["bare", "chain", "name/mine"] {
        assert_eq!(place.read(name), "mine");
    }

    assert!(place.path("plate/in/er").is_dir());
    repo.redo(false).unwrap();
    for name in ["bare", "chain", "Name/mine"] {
        assert_eq!(place.read(name), "mine");
    }

    assert_eq!(place.read("plate"), "b");
    place.assert_sound();
}

#[test]
fn an_empty_folder_comes_back_into_a_folder_emptied_since() {
    let place = Place::new("folders-emptied-since");
    place.write(".smignore", "*.log\n");
    place.commit("1");
    place.repo().switch_to_new("b").unwrap();
    place.write("p/plate", "b");
    place.commit("2");
    let repo = place.repo();
    repo.switch("main", false).unwrap();
    place.write("p/kept.log", "ignored");
    fs::create_dir_all(place.path("p/plate/in")).unwrap();
    repo.switch("b", false).unwrap();
    place.delete("p/kept.log");
    repo.undo(false).unwrap();
    assert!(place.path("p/plate/in").is_dir());
    repo.redo(false).unwrap();
    assert_eq!(place.read("p/plate"), "b");
    place.assert_sound();
}

#[test]
fn an_empty_folder_keeps_its_access_through_undo() {
    let place = set_up("folders-access");
    let repo = place.repo();
    let_others_read(&place.root);
    keep_to_oneself(&place.path("bare"));
    let access = access_of(&place.path("bare"));
    repo.switch("b", false).unwrap();
    repo.undo(false).unwrap();
    assert!(access_of(&place.path("bare")) == access);
}
