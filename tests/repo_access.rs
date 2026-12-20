mod repo_support;

use std::fs;

use repo_support::*;
use sourcemanager::repo::{MergeOutcome, Repo};

fn assert_like_files_made_in_place(place: &Place, when: &str) {
    for path in snapshot(&place.root).keys() {
        let full_path = path.under(&place.root);
        let wanted = access_of_new_file(full_path.parent().unwrap());
        assert_eq!(access_of(&full_path), wanted, "{when}: {path}");
    }

    let tmp = place.root.join(".sm").join("tmp");
    assert_eq!(fs::read_dir(tmp).unwrap().count(), 0, "{when}");
}

#[test]
fn files_get_the_access_of_the_folder_they_land_in() {
    let place = Place::new("access");
    let_others_read(&place.root);
    place.write("open/x", "1");
    place.write("secret/key", "1");
    place.write("secret/inner/old", "1");
    place.commit("1");
    place.repo().switch_to_new("b").unwrap();
    place.write("open/x", "2");
    place.write("secret/key", "2");
    place.delete("secret/inner/old");
    fs::remove_dir(place.path("secret/inner")).unwrap();
    place.write("secret/new/deep/er", "2");
    place.commit("2");

    let secret = place.path("secret");
    keep_to_oneself(&secret);
    assert!(access_of_new_file(&secret) != access_of_new_file(&place.path("open")));
    type Step<'a> = (&'a str, &'a dyn Fn(&Repo));
    let steps: [Step; 7] = [
        ("switch", &|repo| drop(repo.switch("main", false).unwrap())),
        ("undo", &|repo| drop(repo.undo(false).unwrap())),
        ("redo", &|repo| drop(repo.redo(false).unwrap())),
        ("restore", &|repo| {
            drop(repo.restore(&[wpath("")], Some("b")).unwrap());
        }),
        ("undo of restore", &|repo| drop(repo.undo(false).unwrap())),
        ("merge", &|repo| {
            let outcome = repo.merge("b", None).unwrap();
            assert!(matches!(outcome, MergeOutcome::FastForward { .. }));
        }),
        ("ignore", &|repo| drop(repo.ignore(&["*.tmp"]).unwrap())),
    ];
    for (name, step) in steps {
        step(&place.repo());
        assert_like_files_made_in_place(&place, name);
    }

    let copy = place.repo().backup(&place.beside("usb"), &mut |_, _, _| {});
    let target = place.beside("cloned");
    fs::create_dir(&target).unwrap();
    keep_to_oneself(&target);
    Repo::clone(&copy.unwrap().place, &target, &mut |_, _, _| {}).unwrap();
    for name in ["open/x", "secret/new/deep/er"] {
        let path = wpath(name).under(&target);
        assert!(access_of(&path) == access_of_new_file(path.parent().unwrap()));
    }
}

#[test]
fn rights_that_reach_only_one_level_are_followed() {
    let place = Place::new("access-once");
    place.write("a/x", "1");
    place.write("a/b/c/x", "1");
    place.commit("1");
    place.repo().switch_to_new("b").unwrap();
    place.write("a/x", "2");
    fs::remove_dir_all(place.path("a/b")).unwrap();
    place.commit("2");
    icacls(&place.path("a"), &["/grant", "*S-1-1-0:(OI)(CI)(NP)RX"]);
    place.repo().switch("main", false).unwrap();
    assert_like_files_made_in_place(&place, "one level");
}

fn without_private(name: &str, files: &[&str]) -> Place {
    let place = Place::new(name);
    place.write("x", "1");
    place.commit("0");
    place.repo().create_branch("b", None).unwrap();
    for file in files {
        place.write(file, "1");
    }

    place.commit("1");
    let_others_read(&place.root);
    place
}

#[test]
fn a_folder_with_its_own_access_stays_when_it_is_emptied() {
    type Command<'a> = (&'a str, &'a dyn Fn(&Repo));
    let commands: [Command; 2] = [
        ("switch", &|repo| drop(repo.switch("b", false).unwrap())),
        ("restore", &|repo| {
            drop(repo.restore(&[wpath("")], Some("b")).unwrap());
        }),
    ];
    for (name, command) in commands {
        let place = without_private("access-own", &["private/in/a", "plain/a"]);
        let private = place.path("private");
        keep_to_oneself(&private);
        let before = [access_of(&private), access_of(&place.path("private/in"))];
        let wanted = access_of_new_file(&place.path("private/in"));
        command(&place.repo());
        assert!(!place.path("plain").exists(), "{name}");
        assert!(!place.path("private/in").exists(), "{name}");
        assert!(access_of(&private) == before[0], "{name}");
        for round in ["undo", "redo", "undo"] {
            let repo = place.repo();
            let _ = match round {
                "undo" => repo.undo(false).unwrap(),
                _ => repo.redo(false).unwrap(),
            };
            assert!(access_of(&private) == before[0], "{name} {round}");
        }

        let after = [access_of(&private), access_of(&place.path("private/in"))];
        assert!(after == before, "{name}");
        assert!(access_of(&place.path("private/in/a")) == wanted, "{name}");
    }
}

fn move_in_a_private_folder(place: &Place, name: &str) {
    let outer = place.beside("outer");
    fs::create_dir(&outer).unwrap();
    keep_to_oneself(&outer);
    fs::create_dir(outer.join("moved")).unwrap();
    fs::write(outer.join("moved").join("a"), "1").unwrap();
    fs::rename(outer.join("moved"), place.path(name)).unwrap();
}

#[test]
fn a_folder_moved_in_with_its_access_stays_when_it_is_emptied() {
    let place = without_private("access-moved", &["y"]);
    move_in_a_private_folder(&place, "priv");
    place.commit("2");
    let before = access_of(&place.path("priv"));
    place.repo().switch("b", false).unwrap();
    assert!(access_of(&place.path("priv")) == before);
    place.repo().undo(false).unwrap();
    assert!(access_of(&place.path("priv")) == before);
    assert_eq!(place.read("priv/a"), "1");
}

#[test]
fn a_folder_with_the_usual_access_goes_when_it_is_emptied() {
    let grants = [
        "*S-1-5-32-545:(OI)(CI)RX",
        "*S-1-3-0:(OI)(CI)(IO)F",
        "*S-1-1-0:(CI)RX",
        "*S-1-1-0:(OI)(CI)(NP)RX",
        "*S-1-5-11:(OI)(CI)(IO)(GR,GE)",
    ];
    for grant in grants {
        let place = without_private("access-usual", &["plain/in/a", "other/a"]);
        fs::remove_dir_all(place.path("plain")).unwrap();
        fs::remove_dir_all(place.path("other")).unwrap();
        icacls(&place.root, &["/grant", grant]);
        place.repo().restore(&[wpath("")], None).unwrap();
        place.repo().switch("b", false).unwrap();
        assert!(!place.path("plain").exists(), "{grant}");
        assert!(!place.path("other").exists(), "{grant}");
        let tmp = place.root.join(".sm").join("tmp");
        assert_eq!(fs::read_dir(tmp).unwrap().count(), 0, "{grant}");
    }
}

#[test]
fn a_file_takes_the_place_of_an_emptied_folder_with_its_own_access() {
    let place = without_private("access-replaced", &["private/a"]);
    place.repo().switch("b", false).unwrap();
    place.write("private", "a file");
    place.commit("2");
    place.repo().switch("main", false).unwrap();
    keep_to_oneself(&place.path("private"));
    let before = place.picture();
    place.repo().switch("b", false).unwrap();
    assert_eq!(place.read("private"), "a file");
    place.repo().undo(false).unwrap();
    assert_same(&place.picture(), &before, "undo");
}

#[test]
fn a_folder_that_changes_only_in_case_keeps_its_access() {
    for has_ignored_file in [false, true] {
        let place = Place::new("access-case");
        place.write(".smignore", "*.log\n");
        place.write("dir/a", "1");
        place.write("dir/sub/a", "1");
        place.commit("1");
        place.repo().switch_to_new("b").unwrap();
        for (old, new) in [("dir/sub", "dir/Sub"), ("dir", "Dir")] {
            fs::rename(place.path(old), place.path("between")).unwrap();
            fs::rename(place.path("between"), place.path(new)).unwrap();
        }

        place.write("Dir/c", "2");
        place.commit("2");
        place.repo().switch("main", false).unwrap();
        let_others_read(&place.root);
        keep_to_oneself(&place.path("dir"));
        icacls(&place.path("dir/sub"), &["/grant", "*S-1-1-0:(OI)(CI)R"]);
        if has_ignored_file {
            place.write("dir/k.log", "k");
        }

        let before = [
            access_of(&place.path("dir")),
            access_of(&place.path("dir/sub")),
        ];
        for round in ["switch", "undo", "redo"] {
            let repo = place.repo();
            match round {
                "switch" => drop(repo.switch("b", false).unwrap()),
                "undo" => drop(repo.undo(false).unwrap()),
                _ => drop(repo.redo(false).unwrap()),
            }

            let after = [
                access_of(&place.path("dir")),
                access_of(&place.path("dir/sub")),
            ];
            assert!(after == before, "{round} {has_ignored_file}");
            let is_changed = place.exists("Dir/Sub/a") && place.exists("Dir/c");
            assert_eq!(is_changed, round != "undo", "{round} {has_ignored_file}");
        }

        let placed = access_of(&place.path("Dir/c"));
        assert!(placed == access_of_new_file(&place.path("Dir")));
    }
}
