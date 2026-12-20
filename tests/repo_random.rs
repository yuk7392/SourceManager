mod repo_support;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, FileTimes, OpenOptions};
use std::io::{Seek, SeekFrom, Write};

use repo_support::*;
use sourcemanager::repo::Resolution;
use sourcemanager::wpath::WPath;

const NAMES: [&str; 9] = [
    "a.txt",
    "나.txt",
    "x/b.txt",
    "x/y/c.log",
    "x/y/d",
    "build/out",
    "build/in/e",
    "x z/긴 이름.txt",
    "q",
];

fn steps(default: usize) -> usize {
    let wanted = std::env::var("SM_TEST_STEPS").ok();
    wanted.and_then(|text| text.parse().ok()).unwrap_or(default)
}

fn existing(place: &Place, dice: &mut Dice, with_rules: bool) -> Option<WPath> {
    let files: Vec<WPath> = snapshot(&place.root)
        .into_keys()
        .filter(|path| with_rules || *path != wpath(".gitignore"))
        .collect();
    (!files.is_empty()).then(|| dice.pick(&files).clone())
}

fn edit_in_place(place: &Place, path: &WPath, dice: &mut Dice) {
    let path = path.under(&place.root);
    let data = fs::metadata(&path).unwrap();
    if data.len() == 0 {
        return;
    }

    let times = FileTimes::new().set_modified(data.modified().unwrap());
    let mut file = OpenOptions::new().write(true).open(&path).unwrap();
    let position = dice.next() % data.len();
    file.seek(SeekFrom::Start(position)).unwrap();
    file.write_all(&[b'a' + dice.below(26) as u8]).unwrap();
    file.set_times(times).unwrap();
}

fn change_case(place: &Place, path: &WPath, dice: &mut Dice) {
    let dir = path.parent().filter(|dir| !dir.is_root());
    let path = &dir.filter(|_| dice.below(2) == 0).unwrap_or(path.clone());
    let name = String::from_utf8(path.name().to_vec()).unwrap();
    let swapped = if name.chars().any(|letter| letter.is_ascii_lowercase()) {
        name.to_uppercase()
    } else {
        name.to_lowercase()
    };
    let old = path.under(&place.root);
    fs::rename(&old, old.with_file_name(swapped)).unwrap();
}

fn disturb(place: &Place, dice: &mut Dice, with_links: bool) {
    let name = *dice.pick(&NAMES);
    let target = place.path(name);
    if !with_links && dice.below(6) == 0 {
        let empty = empty_dirs(&place.root);
        if dice.below(3) > 0 {
            let _ = fs::create_dir_all(target.join("속"));
        } else if let Some(dir) = empty.iter().nth(dice.below(empty.len().max(1))) {
            fs::remove_dir(dir.under(&place.root)).unwrap();
        }

        return;
    }

    let is_blocked = target.is_dir() || target.ancestors().skip(1).any(|dir| dir.is_file());
    let is_free = !is_blocked && !target.exists();
    let action = dice.below(if with_links { 9 } else { 7 });
    if action < 2 {
        if !is_blocked {
            place.write(name, dice.text());
        }

        return;
    }

    let Some(path) = existing(place, dice, !with_links) else {
        return;
    };
    let source = path.under(&place.root);
    match action {
        2 => fs::remove_file(source).unwrap(),
        3 | 4 => edit_in_place(place, &path, dice),
        5 if is_free => {
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::rename(source, target).unwrap();
        }
        6 => change_case(place, &path, dice),
        7 | 8 if is_free => {
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::hard_link(source, target).unwrap();
        }
        _ => {}
    }
}

fn is_ignored(path: &WPath) -> bool {
    let text = path.to_string().to_lowercase();
    text.starts_with("build/") || text.ends_with(".log")
}

fn expected_status(files: &Files, saved: &BTreeMap<WPath, Vec<u8>>) -> Vec<String> {
    let folded: BTreeSet<Vec<u16>> = saved.keys().map(WPath::fold).collect();
    let all: BTreeSet<&WPath> = files.keys().chain(saved.keys()).collect();
    all.into_iter()
        .filter_map(|path| match (saved.get(path), files.get(path)) {
            (None, Some(_)) if is_ignored(path) && !folded.contains(&path.fold()) => None,
            (None, Some(_)) => Some(format!("+{path}")),
            (Some(_), None) => Some(format!("-{path}")),
            (Some(saved), Some((now, _))) if saved != now => Some(format!("*{path}")),
            _ => None,
        })
        .collect()
}

#[test]
fn status_equals_a_full_comparison() {
    for seed in 1..=4 {
        let place = Place::new(&format!("random-status-{seed}"));
        let mut dice = Dice::new(seed);
        place.write(".gitignore", "*.log\nbuild/\n*.LOG\nBUILD/\n");
        let mut saved = BTreeMap::new();
        for step in 0..steps(120) {
            for _ in 0..1 + dice.below(4) {
                disturb(&place, &mut dice, true);
            }

            if dice.below(4) == 0 {
                std::thread::sleep(std::time::Duration::from_millis(120));
            }

            let files = snapshot(&place.root);
            let expected = expected_status(&files, &saved);
            assert_eq!(place.status(), expected, "seed {seed} step {step}");
            assert_eq!(place.status(), expected, "seed {seed} step {step} again");
            if dice.below(6) == 0 && !expected.is_empty() {
                place.commit("저장");
                let folded: BTreeSet<Vec<u16>> = saved.keys().map(WPath::fold).collect();
                saved = files
                    .into_iter()
                    .filter(|(path, _)| !is_ignored(path) || folded.contains(&path.fold()))
                    .map(|(path, (content, _))| (path, content))
                    .collect();
                assert!(place.status().is_empty(), "seed {seed} step {step}");
            }
        }

        place.assert_sound();
    }
}

fn change_access(place: &Place, dice: &mut Dice) {
    let dir = place.path(dice.pick(&["x", "x/y", "x z"]));
    if dir.is_dir() {
        match dice.below(2) {
            0 => keep_to_oneself(&dir),
            _ => let_others_read(&dir),
        }
    }
}

fn access_of_dirs(place: &Place) -> BTreeMap<WPath, String> {
    let empty = empty_dirs(&place.root);
    let mut dirs = BTreeMap::new();
    for path in snapshot(&place.root).keys().chain(&empty) {
        let full = path.under(&place.root);
        let mut dir = if full.is_dir() {
            Some(path.clone())
        } else {
            path.parent()
        };
        while let Some(inside) = dir {
            dir = inside.parent();
            let access = access_of(&inside.under(&place.root));
            if dirs.insert(inside, access).is_some() {
                break;
            }
        }
    }

    dirs
}

#[derive(Clone, PartialEq, Eq)]
struct Scene {
    picture: Picture,
    access: BTreeMap<WPath, String>,
}

impl Scene {
    fn of(place: &Place) -> Self {
        Self {
            picture: place.picture(),
            access: access_of_dirs(place),
        }
    }

    fn assert_same(&self, expected: &Self, when: &str) {
        assert_same(&self.picture, &expected.picture, when);
        for (dir, access) in &expected.access {
            let is_same = self.access.get(dir) == Some(access);
            assert!(is_same, "{when}: access of {dir}");
        }
    }
}

fn run_something(place: &Place, dice: &mut Dice) -> Option<&'static str> {
    let repo = place.repo();
    let branch = *dice.pick(&["main", "하나", "둘"]);
    let path = wpath(dice.pick(&["", "x", "a.txt", "q", "build"]));
    let side = *dice.pick(&[Resolution::Ours, Resolution::Theirs]);
    let pattern = format!("*.{}", dice.below(9));
    let (name, is_done) = match dice.below(11) {
        0..=2 => ("commit", place.try_commit("저장").is_ok()),
        3 => ("restore", repo.restore(&[path], None).is_ok()),
        4 => (
            "restore from",
            repo.restore(&[path], Some("HEAD~1")).is_ok(),
        ),
        5 | 6 => ("switch", repo.switch(branch, false).is_ok()),
        7 => ("switch -c", repo.switch_to_new(branch).is_ok()),
        8 => ("merge", repo.merge(branch, None).is_ok()),
        9 => ("resolve", repo.resolve(&[wpath("")], side).is_ok()),
        _ => ("ignore", repo.ignore(&[pattern]).is_ok()),
    };
    is_done.then_some(name)
}

#[test]
fn random_commands_undo_to_the_byte() {
    for seed in 1..=4 {
        let place = Place::new(&format!("random-commands-{seed}"));
        let mut dice = Dice::new(seed + 100);
        place.write(".gitignore", "*.log\nbuild/\n");
        let mut scenes: Vec<(Scene, Scene)> = Vec::new();
        for step in 0..steps(150) {
            if dice.below(3) == 0 {
                for _ in 0..dice.below(4) {
                    disturb(&place, &mut dice, false);
                }
            }

            if dice.below(12) == 0 {
                change_access(&place, &mut dice);
            }

            let head = place.repo().read().unwrap().op_id;
            let before = Scene::of(&place);
            let ran = run_something(&place, &mut dice);
            let after = Scene::of(&place);
            let when = format!("seed {seed} step {step} {ran:?}");
            if place.repo().read().unwrap().op_id == head {
                after.assert_same(&before, &when);
                continue;
            }

            assert!(ran.is_some(), "{when}");
            place.repo().undo(false).unwrap();
            Scene::of(&place).assert_same(&before, &format!("{when} undo"));
            place.repo().redo(false).unwrap();
            Scene::of(&place).assert_same(&after, &format!("{when} redo"));
            scenes.push((before, after));
        }

        let before = Scene::of(&place);
        if place.try_commit("끝").is_ok() {
            scenes.push((before, Scene::of(&place)));
        }

        assert!(scenes.len() > 20, "seed {seed}: {}", scenes.len());
        let untouched = scenes
            .windows(2)
            .rev()
            .take_while(|pair| pair[0].1 == pair[1].0)
            .count();
        let (_, last) = scenes.split_at(scenes.len() - untouched - 1);
        if Scene::of(&place) != last[untouched].1 {
            continue;
        }

        for (before, _) in last.iter().rev() {
            place.repo().undo(false).unwrap();
            Scene::of(&place).assert_same(before, &format!("seed {seed} back"));
        }

        for (_, after) in last {
            place.repo().redo(false).unwrap();
            Scene::of(&place).assert_same(after, &format!("seed {seed} forth"));
        }

        place.assert_sound();
    }
}

#[test]
fn a_hard_link_made_after_the_cache_is_noticed() {
    let place = Place::new("hard-link-later");
    let wait = || std::thread::sleep(std::time::Duration::from_millis(150));
    place.write("a", "one");
    place.commit("1");
    wait();
    assert!(place.status().is_empty());
    let outside = place.beside("other name");
    fs::hard_link(place.path("a"), &outside).unwrap();
    wait();
    assert!(place.status().is_empty());
    let modified = fs::metadata(&outside).unwrap().modified().unwrap();
    let mut file = OpenOptions::new().write(true).open(&outside).unwrap();
    file.write_all(b"two").unwrap();
    file.set_times(FileTimes::new().set_modified(modified))
        .unwrap();
    drop(file);
    assert_eq!(place.status(), ["*a"]);
}
