mod repo_support;

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use repo_support::*;
use sourcemanager::Result;
use sourcemanager::repo::{CommitOptions, Plan, Repo, Resolution, steps_to};
use sourcemanager::store::{FileValue, Id, Writer};
use sourcemanager::work::{Folder, FolderGoals, Held, Step};
use sourcemanager::wpath::WPath;

const SHARE_READ: u32 = 1;

fn two_branches(name: &str) -> Place {
    let place = Place::new(name);
    for index in 0..30 {
        place.write(&format!("dir/{index:02}"), format!("main {index}"));
    }

    place.write("only main", "1");
    place.commit("main");
    place.repo().switch_to_new("b").unwrap();
    for index in 0..30 {
        place.write(&format!("dir/{index:02}"), format!("b {index}"));
    }

    place.delete("only main");
    place.commit("b");
    place.repo().switch("main", false).unwrap();
    place
}

fn open_sharing(place: &Place, name: &str, share: u32) -> File {
    OpenOptions::new()
        .read(true)
        .share_mode(share)
        .open(place.path(name))
        .unwrap()
}

#[test]
fn locked_files_stop_a_command_before_anything_changes() {
    let place = two_branches("locked");
    let before = place.picture();
    let locks = [
        open_sharing(&place, "dir/03", SHARE_READ),
        open_sharing(&place, "dir/17", SHARE_READ),
        open_sharing(&place, "only main", SHARE_READ),
    ];
    let refused = place.repo().switch("b", false).unwrap_err().message;
    for name in ["dir/03", "dir/17", "\"only main\""] {
        assert!(refused.contains(&format!("\n  {name}")), "{refused}");
    }

    assert_same(&place.picture(), &before, "refused");
    assert!(place.repo().status().unwrap().interrupted.is_none());
    drop(locks);
    place.repo().switch("b", false).unwrap();
    let after = place.picture();
    let lock = open_sharing(&place, "dir/03", SHARE_READ);
    let refused = place.repo().undo(false).unwrap_err().message;
    assert!(refused.contains("dir/03"), "{refused}");
    drop(lock);
    assert_same(&place.picture(), &after, "refused undo");
    place.repo().undo(false).unwrap();
    assert_same(&place.picture(), &before, "undo");
}

#[test]
fn unreadable_files_stop_a_commit_and_show_in_the_status() {
    let place = Place::new("unreadable");
    place.write("a", "1");
    place.write("b", "1");
    place.commit("1");
    place.write("a", "2");
    place.write("b", "2");
    let lock = open_sharing(&place, "b", 0);
    let status = place.repo().status().unwrap();
    assert_eq!(status.unreadable.len(), 1);
    assert_eq!(status.unreadable[0].path, wpath("b"));
    assert_eq!(describe(&status.changes), ["*a"]);
    let head = place.head_op();
    let refused = place.try_commit("안 됨").unwrap_err().message;
    assert!(refused.contains("\n  b: "), "{refused}");
    assert_eq!(place.head_op(), head);
    drop(lock);
    assert_eq!(place.status(), ["*a", "*b"]);
    place.commit("됨");
}

#[test]
fn a_running_program_stops_a_switch() {
    let place = Place::new("running");
    let system = std::env::var("SystemRoot").unwrap();
    place.write("a", "1");
    let program = fs::read(format!(r"{system}\System32\ping.exe")).unwrap();
    place.write("tool.exe", &program);
    place.commit("1");
    place.repo().switch_to_new("b").unwrap();
    place.delete("tool.exe");
    place.write("a", "2");
    place.commit("2");
    place.repo().switch("main", false).unwrap();
    let before = place.picture();
    let path = place.path("tool.exe");
    let path = path
        .to_str()
        .unwrap()
        .trim_start_matches(r"\\?\")
        .to_owned();
    let mut running = Command::new(path)
        .args(["-n", "30", "127.0.0.1"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let refused = place.repo().switch("b", false);
    let picture = place.picture();
    running.kill().unwrap();
    running.wait().unwrap();
    let refused = refused.unwrap_err().message;
    assert!(refused.contains("\n  tool.exe"), "{refused}");
    assert_same(&picture, &before, "refused");
    place.repo().switch("b", false).unwrap();
    assert!(!place.exists("tool.exe"));
}

fn change_midway(name: &str, rest: Duration, edit: impl FnOnce(&Place)) -> (Place, Result<Id>) {
    let place = Place::new(name);
    for file in ["changed", "removed", "dir/kept"] {
        place.write(file, "old");
    }

    place.commit("1");
    std::thread::sleep(rest);
    let transaction = place.repo().begin().unwrap();
    let mut survey = transaction.survey(&[]).unwrap();
    transaction.store_changed(&mut survey, |_| true).unwrap();
    let new = transaction
        .writer()
        .put_file(&mut "new".as_bytes())
        .unwrap();
    let wanted = [
        (wpath("changed"), Some(new)),
        (wpath("removed"), None),
        (wpath("added"), Some(new)),
    ];
    let plan = Plan {
        command: "test".to_owned(),
        message: "test".to_owned(),
        state: transaction.state().clone(),
        steps: steps_to(&survey.listing, wanted),
        listing: Some(survey.listing),
    };
    edit(&place);
    let result = transaction.commit(plan);
    (place, result)
}

#[test]
fn files_changed_after_the_plan_stop_the_command() {
    type Edit = fn(&Place);
    let edits: [(&str, &str, Edit); 6] = [
        ("changed", "longer", |place| {
            place.write("changed", "mine now")
        }),
        ("changed", "same-size", |place| {
            let path = place.path("changed");
            let written = fs::metadata(&path).unwrap().modified().unwrap();
            let mut file = OpenOptions::new().write(true).open(path).unwrap();
            file.write_all(b"me!").unwrap();
            file.set_modified(written).unwrap();
        }),
        ("removed", "to-remove", |place| {
            place.write("removed", "me!")
        }),
        ("removed", "gone", |place| place.delete("removed")),
        ("changed", "attributes", |place| {
            set_attributes(&place.path("changed"), 1)
        }),
        ("added", "appeared", |place| place.write("added", "mine")),
    ];
    for rest in [Duration::ZERO, Duration::from_millis(300)] {
        for (named, when, edit) in edits {
            let mut edited = None;
            let (place, result) = change_midway(&format!("midway-{when}"), rest, |place| {
                edit(place);
                edited = Some(place.picture());
            });
            let refused = result.unwrap_err().message;
            assert!(
                refused.contains(&format!("\n  {named}")),
                "{when}: {refused}"
            );
            assert_same(&place.picture(), &edited.unwrap(), when);
            assert!(place.repo().status().unwrap().interrupted.is_none());
            place.assert_sound();
        }

        let (place, result) = change_midway("midway-touched", rest, |place| {
            let file = OpenOptions::new()
                .write(true)
                .open(place.path("changed"))
                .unwrap();
            file.set_modified(SystemTime::UNIX_EPOCH).unwrap();
        });
        result.unwrap();
        assert_eq!(place.read("changed"), "new");
        assert!(place.exists("added") && !place.exists("removed"));
    }
}

#[test]
fn writes_during_a_command_are_never_lost() {
    let place = two_branches("racing");
    let is_over = AtomicBool::new(false);
    let path = place.path("dir/11");
    std::thread::scope(|scope| {
        let writer = scope.spawn(|| {
            let mut last = None;
            let mut count = 0;
            while !is_over.load(Ordering::Relaxed) {
                count += 1;
                let text = format!("mine {count}");
                if fs::write(&path, &text).is_ok() {
                    last = Some(text);
                }
            }

            last
        });
        let repo = place.repo();
        let mut done = 0;
        for round in 0..60 {
            let name = if round % 2 == 0 { "b" } else { "main" };
            done += repo.switch(name, false).is_ok() as usize;
        }

        is_over.store(true, Ordering::Relaxed);
        let last = writer.join().unwrap().expect("some writes succeed");
        let mut contents = Vec::new();
        for _ in 0..=done {
            if let Ok(text) = fs::read_to_string(&path) {
                contents.push(text);
            }

            if repo.undo(true).is_err() {
                break;
            }
        }

        assert!(contents.contains(&last), "{done} {last}: {contents:?}");
    });
    place.assert_sound();
}

#[test]
fn a_second_command_stops_at_once() {
    let place = two_branches("second");
    let transaction = place.repo().begin().unwrap();
    let refused = place.try_commit("안 됨").unwrap_err().message;
    assert!(refused.contains("실행 중"), "{refused}");
    assert!(place.status().is_empty());
    drop(transaction);
    place.repo().switch("b", false).unwrap();
}

#[test]
fn odd_names_go_through_every_command() {
    let place = Place::new("odd");
    let long = format!(
        "깊이/{}/{}/끝.txt",
        "가".repeat(120),
        "나 ".repeat(90) + "x"
    );
    let names = [
        "한글 이름.txt",
        "끝에 점.",
        "끝에 공백 ",
        "폴더./안 .txt",
        "폴더 /x",
        "con",
        "nul.txt",
        "이모지 😀",
        "é",
        "e\u{301}",
        &long,
    ];
    for name in names {
        place.write(name, name);
    }

    let lone = WPath::from_bytes(sourcemanager::wpath::from_wide(&[
        0x61, 0xD800, 0x62, 0xDC00,
    ]))
    .unwrap();
    fs::write(lone.under(&place.root), "짝 없는 글자").unwrap();
    assert_eq!(place.status().len(), names.len() + 1);
    let empty = place.picture();
    place.commit("이상한 이름");
    assert!(place.status().is_empty());
    let full = place.picture();
    place.repo().switch_to_new("b").unwrap();
    for item in fs::read_dir(&place.root).unwrap() {
        let item = item.unwrap();
        if item.file_name() == ".sm" {
            continue;
        }

        if item.file_type().unwrap().is_dir() {
            fs::remove_dir_all(item.path()).unwrap();
        } else {
            fs::remove_file(item.path()).unwrap();
        }
    }

    place.write("남은 것", "1");
    place.commit("비움");
    let outcome = place.repo().switch("main", false).unwrap();
    assert_eq!(outcome.files, names.len() + 2);
    assert_same_files(&place.picture().files, &full.files, "switch");
    place.repo().switch("b", false).unwrap();
    assert_eq!(snapshot(&place.root).len(), 1);
    place.repo().restore(&[wpath("")], Some("main")).unwrap();
    assert_same_files(&place.picture().files, &full.files, "restore");
    for _ in 0..6 {
        place.repo().undo(false).unwrap();
    }

    assert_eq!(place.state(), empty.state);
    let copy = place.beside("사본");
    place.repo().redo(false).unwrap();
    place.repo().backup(&copy, &mut |_, _, _| {}).unwrap();
    let new = place.beside("새것");
    Repo::clone(&copy.join("project"), &new, &mut |_, _, _| {}).unwrap();
    let new = fs::canonicalize(new).unwrap();
    assert_same_files(&snapshot(&new), &full.files, "clone");
    place.assert_sound();
}

#[test]
fn a_locked_file_with_conflict_marks_is_not_resolved() {
    let place = Place::new("locked-marks");
    place.write("a", "1\n2\n3\n");
    place.write("b", "1\n");
    place.commit("base");
    place.repo().switch_to_new("b").unwrap();
    place.write("a", "1\nb\n3\n");
    place.write("b", "b\n");
    place.commit("b");
    place.repo().switch("main", false).unwrap();
    place.write("a", "1\nmain\n3\n");
    place.write("b", "main\n");
    place.commit("main");
    place.repo().merge("b", None).unwrap();
    place.delete("b");

    let state = place.state();
    let lock = open_sharing(&place, "a", 0);
    let everything = [wpath("")];
    let refused = place
        .repo()
        .resolve(&everything, Resolution::AsIs)
        .unwrap_err()
        .message;
    assert!(refused.contains("\n  a: "), "{refused}");
    assert!(!refused.contains("\n  b"), "{refused}");
    assert_eq!(place.state(), state);
    drop(lock);
    let refused = place.repo().resolve(&everything, Resolution::AsIs);
    assert!(refused.unwrap_err().message.contains("충돌 표시"));
    place.write("a", "1\nboth\n3\n");
    let outcome = place.repo().resolve(&everything, Resolution::AsIs).unwrap();
    assert!(outcome.unresolved.is_empty());
}

#[test]
fn the_status_tells_when_another_command_is_running() {
    let place = two_branches("status-running");
    let is_running = || place.repo().status().unwrap().is_another_command_running;
    assert!(!is_running());
    let transaction = place.repo().begin().unwrap();
    assert!(is_running());
    drop(transaction);
    assert!(!is_running());

    let is_over = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let switching = scope.spawn(|| {
            for round in 0..40 {
                let name = if round % 2 == 0 { "b" } else { "main" };
                while place.repo().switch(name, false).is_err() {}
            }

            is_over.store(true, Ordering::Relaxed);
        });
        while !is_over.load(Ordering::Relaxed) {
            if let Ok(status) = place.repo().status() {
                let is_quiet = status.changes.is_empty() && status.unreadable.is_empty();
                assert!(is_quiet || status.is_another_command_running, "{status:?}");
            }
        }

        switching.join().unwrap();
    });
    assert!(!is_running());
}

#[test]
fn a_locked_file_is_named_once() {
    let place = two_branches("locked-once");
    place.write("only main", "2");
    place.write("dir/05", "main ?");
    let _lock = open_sharing(&place, "dir/05", 0);
    for refused in [
        place.repo().switch("b", false).unwrap_err(),
        place.try_commit("안 됨").unwrap_err(),
    ] {
        assert_eq!(refused.message.matches("dir/05").count(), 1, "{refused}");
    }

    assert_eq!(place.repo().status().unwrap().unreadable.len(), 1);
}

#[test]
fn a_file_that_appears_in_the_way_is_named() {
    for (appearing, wanted) in [("new", "new"), ("dir/new", "dir/new"), ("dir", "dir/new")] {
        let place = Place::new("locked-in-the-way");
        let folder = Folder::open(&place.root).unwrap();
        let writer = Writer::open(&place.root.join(".sm")).unwrap();
        let content = writer.put_file(&mut "theirs".as_bytes()).unwrap();
        let step = Step {
            path: wpath(wanted),
            before: None,
            after: Some(FileValue {
                content,
                attributes: 0,
            }),
        };
        let new_tmp_path = || writer.new_tmp_path();
        let mut held = Held::hold(&folder, vec![step], &FolderGoals::default()).unwrap();
        held.prepare(&writer, &new_tmp_path).unwrap();
        place.write(appearing, "mine");
        let failure = held.apply(&writer, &new_tmp_path).unwrap_err();
        let message = failure.error.message;
        assert!(message.contains(&format!("\n  {appearing}")), "{message}");
        assert!(!message.contains("183"), "{message}");
        assert!(failure.is_restored);
        assert_eq!(place.read(appearing), "mine");
    }
}

#[test]
fn taking_back_leaves_what_others_put_in_the_place() {
    let place = Place::new("locked-take-back");
    let folder = Folder::open(&place.root).unwrap();
    let writer = Writer::open(&place.root.join(".sm")).unwrap();
    let content = writer.put_file(&mut "theirs".as_bytes()).unwrap();
    let names = ["a", "dir/deep/b", "dir/deep/c", "full/d"];
    let steps = names
        .iter()
        .map(|name| Step {
            path: wpath(name),
            before: None,
            after: Some(FileValue {
                content,
                attributes: 0,
            }),
        })
        .collect();
    let new_tmp_path = || writer.new_tmp_path();
    let mut held = Held::hold(&folder, steps, &FolderGoals::default()).unwrap();
    held.prepare(&writer, &new_tmp_path).unwrap();
    held.apply(&writer, &new_tmp_path).unwrap();
    assert!(fs::write(place.path("a"), "mine").is_err());
    place.delete("a");
    place.write("a", "mine");
    place.write("full/mine", "mine");
    held.take_back();
    let left: Vec<String> = snapshot(&place.root)
        .keys()
        .map(ToString::to_string)
        .collect();
    assert_eq!(left, ["a", "full/mine"]);
    assert_eq!(place.read("a"), "mine");
    assert!(!place.path("dir").exists());
}

fn renaming(place: &Place, writer: &Writer, then: impl FnOnce(&mut Held)) {
    place.write("dir/k.log", "k");
    let folder = Folder::open(&place.root).unwrap();
    let content = writer.put_file(&mut "theirs".as_bytes()).unwrap();
    let steps = ["Dir/new", "made/new"].map(|name| Step {
        path: wpath(name),
        before: None,
        after: Some(FileValue {
            content,
            attributes: 0,
        }),
    });
    let mut held = Held::hold(&folder, steps.into(), &FolderGoals::default()).unwrap();
    held.prepare(writer, &|| writer.new_tmp_path()).unwrap();
    held.apply(writer, &|| writer.new_tmp_path()).unwrap();
    then(&mut held);
}

#[test]
fn putting_a_folder_name_back_waits_for_a_file_open_inside() {
    let place = Place::new("locked-name");
    let writer = Writer::open(&place.root.join(".sm")).unwrap();
    renaming(&place, &writer, |held| {
        let open = open_sharing(&place, "Dir/k.log", SHARE_READ);
        std::thread::scope(|scope| {
            scope.spawn(move || {
                std::thread::sleep(Duration::from_millis(250));
                drop(open);
            });
            held.restore(&writer, &|| writer.new_tmp_path()).unwrap();
        });
        assert!(place.exists("dir/k.log") && !place.path("made").exists());
    });
}

#[test]
fn a_folder_that_cannot_be_removed_is_not_called_put_back() {
    const FOLDERS_TOO: u32 = 0x0200_0000;
    let place = Place::new("locked-folder");
    let writer = Writer::open(&place.root.join(".sm")).unwrap();
    renaming(&place, &writer, |held| {
        let open = OpenOptions::new()
            .read(true)
            .share_mode(SHARE_READ)
            .custom_flags(FOLDERS_TOO)
            .open(place.path("made"))
            .unwrap();
        let refused = held.restore(&writer, &|| writer.new_tmp_path());
        assert!(refused.unwrap_err().message.contains("made"));
        drop(open);
    });

    let place = Place::new("locked-folder-filled");
    let writer = Writer::open(&place.root.join(".sm")).unwrap();
    renaming(&place, &writer, |held| {
        place.write("made/mine", "mine");
        held.restore(&writer, &|| writer.new_tmp_path()).unwrap();
        assert_eq!(place.read("made/mine"), "mine");
        assert!(place.exists("dir/k.log"));
    });
}

#[test]
fn a_backup_names_the_files_it_could_not_compare() {
    let place = Place::new("locked-backup");
    place.write("a", "1");
    place.write("b", "1");
    place.commit("1");
    place.write("a", "2");
    place.write("b", "2");
    let lock = open_sharing(&place, "b", 0);
    let backup = || {
        let usb = place.beside("usb");
        place.repo().backup(&usb, &mut |_, _, _| {}).unwrap()
    };
    let outcome = backup();
    assert_eq!(outcome.unsaved_changes, 1);
    let names: Vec<&WPath> = outcome.unreadable.iter().map(|file| &file.path).collect();
    assert_eq!(names, [&wpath("b")]);
    drop(lock);
    let outcome = backup();
    assert_eq!((outcome.unsaved_changes, outcome.unreadable.len()), (2, 0));
}

#[test]
fn a_long_list_of_files_is_cut_short() {
    let place = two_branches("locked-many");
    let names: Vec<String> = (0..12).map(|index| format!("dir/{index:02}")).collect();
    let mut locks: Vec<File> = names
        .iter()
        .map(|name| open_sharing(&place, name, SHARE_READ))
        .collect();
    let refused = |count: usize| {
        let refused = place.repo().switch("b", false).unwrap_err().message;
        assert_eq!(refused.matches("\n  dir/").count(), count, "{refused}");
        refused
    };
    assert!(refused(10).contains("dir/09\n  그 밖에 2개\n"));
    locks.truncate(10);
    assert!(!refused(10).contains("그 밖에"));
    drop(locks);
    for name in &names {
        place.write(name, "changed");
    }

    let locks: Vec<File> = names
        .iter()
        .map(|name| open_sharing(&place, name, 0))
        .collect();
    let refused = place.try_commit("안 됨").unwrap_err().message;
    assert_eq!(refused.matches("\n  dir/").count(), 10, "{refused}");
    assert!(refused.ends_with("\n  그 밖에 2개"), "{refused}");
    drop(locks);
}

#[test]
fn a_locked_file_stops_every_command_that_replaces_it() {
    type Case<'a> = (&'a str, &'a str, &'a dyn Fn(&Repo) -> Result<()>);
    let cases: [Case; 6] = [
        ("restore", "dir/03", &|repo| {
            repo.restore(&[wpath("dir")], Some("b")).map(drop)
        }),
        ("merge", "dir/03", &|repo| repo.merge("b", None).map(drop)),
        ("ignore", ".smignore", &|repo| {
            repo.ignore(&["*.tmp"]).map(drop)
        }),
        ("undo", "dir/03", &|repo| repo.undo(false).map(drop)),
        ("redo", "dir/03", &|repo| repo.redo(false).map(drop)),
        ("resolve", "dir/03", &|repo| {
            repo.resolve(&[wpath("")], Resolution::Theirs).map(drop)
        }),
    ];
    for (name, locked, run) in cases {
        let place = two_branches(&format!("locked-{name}"));
        place.write(".smignore", "*.log\n");
        if name == "resolve" {
            place.write("dir/03", "mine");
        }

        place.commit("rules");
        match name {
            "undo" => drop(place.repo().switch("b", false).unwrap()),
            "redo" => {
                place.repo().switch("b", false).unwrap();
                place.repo().undo(false).unwrap();
            }
            "resolve" => drop(place.repo().merge("b", None).unwrap()),
            _ => {}
        }

        let before = place.picture();
        let head = place.head_op();
        for share in [SHARE_READ, 0] {
            let lock = open_sharing(&place, locked, share);
            let refused = run(&place.repo()).unwrap_err().message;
            assert!(
                refused.contains(&format!("\n  {locked}")),
                "{name}: {refused}"
            );
            drop(lock);
            assert_same(&place.picture(), &before, name);
            assert_eq!(place.head_op(), head, "{name}");
            assert!(place.repo().status().unwrap().interrupted.is_none());
        }

        run(&place.repo()).unwrap();
        assert!(place.head_op() != head, "{name}");
        place.assert_sound();
    }
}

#[test]
fn no_command_runs_beside_another() {
    type Command<'a> = (&'a str, &'a dyn Fn(&Repo) -> Result<()>);
    let commands: [Command; 12] = [
        ("commit", &|repo| {
            let options = CommitOptions {
                message: "안 됨".into(),
                ..CommitOptions::default()
            };
            repo.commit(&options).map(drop)
        }),
        ("restore", &|repo| {
            repo.restore(&[wpath("")], None).map(drop)
        }),
        ("switch", &|repo| repo.switch("b", false).map(drop)),
        ("switch -c", &|repo| repo.switch_to_new("c")),
        ("branch", &|repo| repo.create_branch("c", None).map(drop)),
        ("branch -d", &|repo| {
            repo.delete_branch("b", false).map(drop)
        }),
        ("branch -D", &|repo| repo.delete_branch("b", true).map(drop)),
        ("merge", &|repo| repo.merge("b", None).map(drop)),
        ("resolve", &|repo| {
            repo.resolve(&[wpath("")], Resolution::Ours).map(drop)
        }),
        ("ignore", &|repo| repo.ignore(&["*.tmp"]).map(drop)),
        ("undo", &|repo| repo.undo(true).map(drop)),
        ("redo", &|repo| repo.redo(true).map(drop)),
    ];
    let place = two_branches("beside");
    place.write("dir/03", "unsaved");
    let before = place.picture();
    let head = place.head_op();
    let transaction = place.repo().begin().unwrap();
    for (name, run) in commands {
        let refused = run(&place.repo()).unwrap_err().message;
        assert!(refused.contains("실행 중"), "{name}: {refused}");
        assert_same(&place.picture(), &before, name);
        assert_eq!(place.head_op(), head, "{name}");
    }

    drop(transaction);
    place.assert_sound();
}
