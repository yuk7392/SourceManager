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
