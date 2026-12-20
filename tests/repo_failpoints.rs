#![cfg(feature = "failpoints")]

mod repo_support;

use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

use repo_support::*;
use sourcemanager::Result;
use sourcemanager::repo::{Repo, Resolution};
use sourcemanager::store::Id;
use sourcemanager::store::failpoint as store_points;
use sourcemanager::work::failpoint as work_points;

const COMMANDS: [&str; 12] = [
    "commit",
    "switch",
    "restore",
    "merge",
    "forward",
    "resolve",
    "ignore",
    "undo",
    "redo",
    "branch",
    "branch -D",
    "switch -c",
];

fn set_up(place: &Place, command: &str) {
    place.write(".gitignore", "*.log\n");
    place.write("a.txt", "하나\n둘\n셋\n");
    place.write("thing", "파일");
    place.write("only/on/main", "1");
    place.write("only/on/main too", "2");
    place.write("same", "same");
    place.commit("처음");
    place.repo().switch_to_new("b").unwrap();
    place.write("a.txt", "하나\n둘 b\n셋\n");
    place.delete("thing");
    place.write("thing/inside", "폴더");
    fs::remove_dir_all(place.path("only")).unwrap();
    place.write("only/b/1", "b1");
    place.write("only/b/2", "b2");
    place.write("case/inner/b", "b");
    place.write("bare/in/x", "b");
    place.write("plate", "b");
    place.write("new/from/b", "b");
    place.commit("b");
    place.repo().switch("main", false).unwrap();
    place.write("only/kept.log", "ignored");
    place.write("CASE/kept.log", "ignored");
    place.write("CASE/Inner/kept.log", "ignored");
    for dir in ["bare/in", "bare/other", "plate/a/b", "only/on/hollow"] {
        fs::create_dir_all(place.path(dir)).unwrap();
    }
    if matches!(command, "merge" | "resolve") {
        place.write("a.txt", "하나\n둘 main\n셋\n");
        place.commit("main");
    }

    if command == "resolve" {
        place.repo().merge("b", None).unwrap();
        place.write("a.txt", "반쯤 고친 내용");
        return;
    }

    if !matches!(command, "merge" | "forward") {
        place.write("a.txt", "저장하지 않은 변경");
        set_attributes(&place.path("a.txt"), 3);
        place.write("new/unsaved", "새 파일");
        place.delete("only/on/main too");
    }

    if matches!(command, "undo" | "redo") {
        place.repo().switch("b", false).unwrap();
        place.write("only/b/mine", "옮긴 뒤에 만든 파일");
    }

    if command == "redo" {
        place.repo().undo(false).unwrap();
    }
}

fn run(repo: &Repo, command: &str) -> Result<()> {
    match command {
        "commit" => repo
            .commit(&sourcemanager::repo::CommitOptions {
                message: "저장".into(),
                ..Default::default()
            })
            .map(drop),
        "switch" => repo.switch("b", false).map(drop),
        "restore" => repo.restore(&[wpath("")], Some("b")).map(drop),
        "merge" | "forward" => repo.merge("b", None).map(drop),
        "resolve" => repo.resolve(&[wpath("")], Resolution::Theirs).map(drop),
        "ignore" => repo.ignore(&["*.tmp"]).map(drop),
        "undo" => repo.undo(false).map(drop),
        "redo" => repo.redo(false).map(drop),
        "branch" => repo.create_branch("c", None).map(drop),
        "branch -D" => repo.delete_branch("b", true).map(drop),
        "switch -c" => repo.switch_to_new("c"),
        "clone" => {
            let folder = repo.root().parent().unwrap();
            let copy = folder.join("usb").join("project");
            Repo::clone(&copy, &folder.join("cloned"), &mut |_, _, _| {}).map(drop)
        }
        "undo by force" => repo.undo(true).map(drop),
        "clone beside" => {
            let folder = repo.root().parent().unwrap();
            let copy = folder.join("usb").join("project");
            let target = folder.join("cloned");
            Repo::clone(&copy, &target, &mut |_, _, _| {
                let _ = fs::create_dir_all(target.join("only"));
                fs::write(target.join("only").join("notes"), "mine").unwrap();
                fs::write(target.join("notes"), "mine").unwrap();
            })
            .map(drop)
        }
        other => panic!("{other}"),
    }
}

#[test]
#[ignore = "started by other tests"]
fn command_child() {
    let root = std::env::var_os("SM_TEST_ROOT").unwrap();
    let command = std::env::var("SM_TEST_COMMAND").unwrap();
    let done = match command.as_str() {
        "init" => Repo::init(Path::new(&root)).map(drop),
        _ => run(&Repo::open(Path::new(&root)).unwrap(), &command),
    };
    if let Err(error) = done {
        println!("refused: {error}");
        std::process::exit(7);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum End {
    Died,
    Refused(String),
    Finished,
}

fn run_child(place: &Place, command: &str, settings: &[(&str, &str)]) -> End {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "command_child", "--ignored", "--nocapture"])
        .env("SM_TEST_ROOT", &place.root)
        .env("SM_TEST_COMMAND", command)
        .env_remove("SM_FAILPOINT")
        .env_remove("SM_PLACE_FAILS")
        .env_remove("SM_IO_ERROR")
        .envs(settings.iter().copied())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    match output.status.code() {
        Some(0) => End::Finished,
        Some(7) => End::Refused(String::from_utf8_lossy(&output.stdout).into_owned()),
        Some(code) if code == store_points::EXIT_CODE as i32 => End::Died,
        _ => panic!("{output:?}"),
    }
}

fn points() -> Vec<String> {
    let store = store_points::names().iter();
    let work = work_points::names().iter();
    let once = store.clone().chain(work.clone());
    let later = work.flat_map(|name| [format!("{name}:2"), format!("{name}:4")]);
    once.map(|name| name.to_string()).chain(later).collect()
}

fn open_alone(path: &Path) -> fs::File {
    fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(path)
        .unwrap()
}

fn assert_recovers(place: &Place, head: Id, before: &Picture, after: &Picture, when: &str) {
    place.assert_sound();
    let status = place.repo().status().unwrap();
    if status.interrupted.is_some() {
        let refused = place.try_commit("안 됨").unwrap_err().message;
        assert!(refused.contains("sm undo"), "{when}: {refused}");
        let outcome = place.repo().undo(false);
        let outcome = outcome.unwrap_or_else(|error| panic!("{when}: {error}"));
        assert!(outcome.was_interrupted, "{when}");
        assert_same(&place.picture(), before, &format!("{when} undo"));
        if when.starts_with("undo") {
            place.repo().undo(false).unwrap();
            assert_same(&place.picture(), after, &format!("{when} finished"));
            place.repo().redo(false).unwrap();
        } else {
            place.repo().redo(false).unwrap();
            assert_same(&place.picture(), after, &format!("{when} finished"));
            place.repo().undo(false).unwrap();
        }

        assert_same(&place.picture(), before, &format!("{when} undo again"));
    } else {
        let now = place.picture();
        if place.head_op() == head {
            assert_same(&now, before, when);
        } else {
            assert_same(&now, after, when);
        }
    }

    assert!(place.repo().status().unwrap().interrupted.is_none());
    place.repo().create_branch("계속", None).unwrap();
    place.assert_sound();
}

fn pictures_of(command: &str) -> Picture {
    let place = Place::new(&format!("killed-model-{command}"));
    set_up(&place, command);
    run(&place.repo(), command).unwrap();
    place.picture()
}

fn same_but_for_ids(place: &Place, command: &str, model: &Picture) -> Picture {
    let copy = Place::empty(&format!("killed-copy-{command}"));
    copy_dir(&place.root, &copy.root);
    run(&copy.repo(), command).unwrap();
    let after = copy.picture();
    assert_same_files(&after.files, &model.files, command);
    after
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for item in fs::read_dir(from).unwrap() {
        let item = item.unwrap();
        let target = to.join(item.file_name());
        if item.file_type().unwrap().is_dir() {
            copy_dir(&item.path(), &target);
        } else {
            fs::copy(item.path(), target).unwrap();
        }
    }
}

fn kill_everywhere(command: &str) {
    let model = pictures_of(command);
    let mut deaths = 0;
    for point in points() {
        let place = Place::new(&format!("killed-{command}"));
        set_up(&place, command);
        let before = place.picture();
        let head = place.head_op();
        let after = same_but_for_ids(&place, command, &model);
        let when = format!("{command} at {point}");
        let end = run_child(&place, command, &[("SM_FAILPOINT", &point)]);
        deaths += (end == End::Died) as usize;
        if command == "commit" {
            let after = if place.head_op() == head {
                before.clone()
            } else {
                place.picture()
            };
            assert_same_files(&after.files, &before.files, &when);
            assert_recovers(&place, head, &before, &after, &when);
        } else {
            assert_recovers(&place, head, &before, &after, &when);
        }
    }

    let is_folder_left_alone = command == "commit" || COMMANDS[9..].contains(&command);
    let least = if is_folder_left_alone { 5 } else { 12 };
    assert!(deaths >= least, "{command}: {deaths}");
}

#[test]
fn killed_commit_recovers() {
    kill_everywhere(COMMANDS[0]);
}

#[test]
fn killed_switch_recovers() {
    kill_everywhere(COMMANDS[1]);
}

#[test]
fn killed_restore_recovers() {
    kill_everywhere(COMMANDS[2]);
}

#[test]
fn killed_merge_recovers() {
    kill_everywhere(COMMANDS[3]);
}

#[test]
fn killed_fast_forward_recovers() {
    kill_everywhere(COMMANDS[4]);
}

#[test]
fn killed_resolve_recovers() {
    kill_everywhere(COMMANDS[5]);
}

#[test]
fn killed_ignore_recovers() {
    kill_everywhere(COMMANDS[6]);
}

#[test]
fn killed_undo_recovers() {
    kill_everywhere(COMMANDS[7]);
}

#[test]
fn killed_redo_recovers() {
    kill_everywhere(COMMANDS[8]);
}

#[test]
fn killed_branch_creation_recovers() {
    kill_everywhere(COMMANDS[9]);
}

#[test]
fn killed_branch_deletion_recovers() {
    kill_everywhere(COMMANDS[10]);
}

#[test]
fn killed_switch_to_a_new_branch_recovers() {
    kill_everywhere(COMMANDS[11]);
}

#[test]
fn a_killed_undo_of_a_killed_command_recovers() {
    let mut deaths = 0;
    for command in ["switch", "undo"] {
        let model = pictures_of(command);
        for first in ["apply-removed:2", "apply-replacing", "apply-placed:2"] {
            for second in points() {
                let place = Place::new(&format!("killed-twice-{command}"));
                set_up(&place, command);
                let before = place.picture();
                let head = place.head_op();
                let after = same_but_for_ids(&place, command, &model);
                let end = run_child(&place, command, &[("SM_FAILPOINT", first)]);
                assert_eq!(end, End::Died);
                let end = run_child(&place, "undo", &[("SM_FAILPOINT", &second)]);
                deaths += (end == End::Died) as usize;
                let when = format!("{command} at {first}, undo at {second}");
                let is_undone = place.repo().status().unwrap().interrupted.is_none();
                let after = if is_undone { &before } else { &after };
                assert_recovers(&place, head, &before, after, &when);
            }
        }
    }

    assert!(deaths > 60, "{deaths}");
}

#[test]
fn a_failure_in_the_middle_is_put_back() {
    for command in &COMMANDS[1..9] {
        for count in ["1", "2", "3"] {
            let place = Place::new(&format!("failed-{command}"));
            set_up(&place, command);
            let before = place.picture();
            let head = place.head_op();
            let when = format!("{command} failing at {count}");
            match run_child(&place, command, &[("SM_PLACE_FAILS", count)]) {
                End::Refused(text) => assert!(text.contains("되돌렸습니다"), "{when}: {text}"),
                end => assert!(end == End::Finished && count != "1", "{when}: {end:?}"),
            }

            if place.head_op() == head {
                assert_same(&place.picture(), &before, &when);
            }

            let is_interrupted = place.repo().status().unwrap().interrupted.is_some();
            assert!(!is_interrupted, "{when}");
            place.assert_sound();
        }
    }
}

#[test]
fn dying_while_putting_back_recovers() {
    let mut deaths = 0;
    for command in &COMMANDS[1..9] {
        let model = pictures_of(command);
        for count in ["1", "3"] {
            for point in ["apply-restoring", "apply-restoring:2", "apply-restoring:3"] {
                let place = Place::new(&format!("dying-back-{command}"));
                set_up(&place, command);
                let before = place.picture();
                let head = place.head_op();
                let after = same_but_for_ids(&place, command, &model);
                let settings = [("SM_PLACE_FAILS", count), ("SM_FAILPOINT", point)];
                let end = run_child(&place, command, &settings);
                deaths += (end == End::Died) as usize;
                let when = format!("{command} failing at {count}, {point}");
                assert_recovers(&place, head, &before, &after, &when);
            }
        }
    }

    assert!(deaths > 15, "{deaths}");
}

#[test]
fn a_drive_that_fails_leaves_a_whole_state() {
    let errors = store_points::error_names()
        .iter()
        .map(|name| name.to_string());
    let pairs = ["head-confirm,head-revert", "head-confirm,journal-delete"];
    let errors: Vec<String> = errors.chain(pairs.map(str::to_owned)).collect();
    let mut unsettled = 0;
    let mut put_back = 0;
    for command in COMMANDS {
        let model = pictures_of(command);
        for error in &errors {
            let place = Place::new(&format!("drive-{command}"));
            set_up(&place, command);
            let before = place.picture();
            let head = place.head_op();
            let when = format!("{command} with {error}");
            let mut after = same_but_for_ids(&place, command, &model);
            if command == "commit" {
                after.state = before.state.clone();
            }

            let end = run_child(&place, command, &[("SM_IO_ERROR", error)]);
            let is_published = place.head_op() != head;
            let End::Refused(text) = end else {
                assert!(is_published, "{when}: {end:?}");
                place.assert_sound();
                continue;
            };
            if text.contains("확인하지 못했습니다") {
                unsettled += 1;
                assert!(text.contains("1167") || text.contains("연결"), "{text}");
                assert!(text.contains("`sm undo`"), "{text}");
                assert_same_files(&place.picture().files, &after.files, &when);
                if is_published {
                    after.state = place.state();
                }
            } else {
                put_back += text.contains("되돌렸습니다") as usize;
                assert!(!is_published, "{when}: {text}");
                assert_same(&place.picture(), &before, &when);
            }

            assert_recovers(&place, head, &before, &after, &when);
        }
    }

    assert!(unsettled >= COMMANDS.len(), "{unsettled}");
    assert!(put_back >= COMMANDS.len() - 1, "{put_back}");
}

#[test]
fn an_undo_that_fails_keeps_the_interrupted_command() {
    let place = Place::new("undo-fails");
    set_up(&place, "switch");
    let before = place.picture();
    let end = run_child(&place, "switch", &[("SM_FAILPOINT", "apply-placed:2")]);
    assert_eq!(end, End::Died);
    assert!(place.repo().status().unwrap().interrupted.is_some());
    let half_done = snapshot(&place.root);
    let locked = open_alone(&place.path("same"));
    let lock = open_alone(&place.path("only/b/1"));
    let refused = place.repo().undo(false).unwrap_err().message;
    assert!(refused.contains("only/b/1"), "{refused}");
    drop((locked, lock));
    assert!(place.repo().status().unwrap().interrupted.is_some());
    assert_same_files(&snapshot(&place.root), &half_done, "locked");
    for settings in [[("SM_PLACE_FAILS", "1")], [("SM_PLACE_FAILS", "3")]] {
        let end = run_child(&place, "undo", &settings);
        assert!(matches!(end, End::Refused(_)), "{end:?}");
        assert!(place.repo().status().unwrap().interrupted.is_some());
        assert_same_files(&snapshot(&place.root), &half_done, "put back");
        place.assert_sound();
    }

    place.repo().undo(false).unwrap();
    assert_same(&place.picture(), &before, "undo after failures");
    place.assert_sound();
}

#[test]
fn files_edited_after_a_kill_are_named_first() {
    let place = Place::new("killed-then-edited");
    set_up(&place, "switch");
    let before = place.picture();
    let end = run_child(&place, "switch", &[("SM_FAILPOINT", "apply-done")]);
    assert_eq!(end, End::Died);
    place.write("only/b/1", "그 사이에 고침");
    let refused = place.repo().undo(false).unwrap_err().message;
    assert!(refused.contains("only/b/1") && refused.contains("--force"));
    place.repo().undo(true).unwrap();
    assert_same(&place.picture(), &before, "forced");
    place.repo().redo(false).unwrap();
    assert_eq!(place.read("only/b/1"), "그 사이에 고침");
    assert_eq!(place.read("only/b/2"), "b2");
}

fn files_in(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for item in fs::read_dir(dir).unwrap() {
        let path = item.unwrap().path();
        if path.is_dir() {
            files.extend(files_in(&path));
        } else {
            files.push(path);
        }
    }

    files
}

#[test]
fn a_kill_leaves_no_file_that_others_can_read() {
    for is_kept_to_oneself in [true, false] {
        for point in ["apply-prepare:4", "apply-replacing", "apply-done"] {
            let place = Place::new("killed-access");
            set_up(&place, "switch");
            let_others_read(&place.root);
            let only = place.path("only");
            if is_kept_to_oneself {
                keep_to_oneself(&only);
            }

            let before = place.picture();
            let wanted = access_of_new_file(&only);
            let end = run_child(&place, "switch", &[("SM_FAILPOINT", point)]);
            assert_eq!(end, End::Died);
            let tmp = place.root.join(".sm").join("tmp");
            for path in files_in(&tmp).iter().chain(&files_in(&only)) {
                let content = fs::read(path).unwrap();
                if content == b"b1" || content == b"b2" {
                    assert!(access_of(path) == wanted, "{point} {path:?}");
                }
            }

            let mut items = fs::read_dir(&tmp).unwrap();
            let has_dirs = items.any(|item| item.unwrap().path().is_dir());
            assert_eq!(has_dirs, is_kept_to_oneself, "{point}");
            place.repo().undo(false).unwrap();
            assert_same(&place.picture(), &before, point);
            place.repo().create_branch("next", None).unwrap();
            assert_eq!(fs::read_dir(&tmp).unwrap().count(), 0, "{point}");
        }
    }
}

#[test]
fn putting_back_keeps_the_access_of_folders() {
    let place = Place::new("failed-access");
    set_up(&place, "switch");
    let_others_read(&place.root);
    let dir = place.path("only/on");
    fs::remove_dir(dir.join("hollow")).unwrap();
    keep_to_oneself(&dir);
    let access = access_of(&dir);
    let before = place.picture();
    let end = run_child(&place, "switch", &[("SM_PLACE_FAILS", "1")]);
    assert!(matches!(end, End::Refused(_)), "{end:?}");
    assert_same(&place.picture(), &before, "put back");
    assert!(access_of(&dir) == access);
    let wanted = access_of_new_file(&dir);
    assert!(access_of(&dir.join("main")) == wanted);
    assert!(wanted != access_of_new_file(&place.root));
}

#[test]
fn a_killed_clone_is_whole_or_not_a_project() {
    let place = Place::new("killed-clone");
    set_up(&place, "resolve");
    place
        .repo()
        .backup(&place.beside("usb"), &mut |_, _, _| {})
        .unwrap();
    let target = place.beside("cloned");
    let mut deaths = 0;
    let mut whole = 0;
    let points: Vec<String> = points()
        .into_iter()
        .flat_map(|name| [name.clone(), format!("{name}:2"), format!("{name}:3")])
        .filter(|name| name.matches(':').count() < 2)
        .collect();
    for point in points {
        let end = run_child(&place, "clone", &[("SM_FAILPOINT", &point)]);
        deaths += (end == End::Died) as usize;
        let opened = Repo::open(&target).and_then(|repo| Ok((repo.status()?, repo)));
        match opened {
            Ok((status, repo)) => {
                whole += 1;
                assert!(status.merge.is_none(), "{point}");
                assert_eq!(describe(&status.changes), Vec::<String>::new(), "{point}");
                assert!(repo.undo_list(1).unwrap().is_empty(), "{point}");
                assert!(repo.undo(true).is_err(), "{point}");
                assert!(repo.verify(&mut |_, _| {}).unwrap().is_sound, "{point}");
                repo.create_branch("next", None).unwrap();
            }
            Err(error) => {
                assert_eq!(end, End::Died, "{point}");
                let is_unfinished = ["만들기가 끝나지 않은", "기록이 아닙니다"]
                    .iter()
                    .any(|text| error.message.contains(text));
                assert!(is_unfinished, "{point}: {error}");
            }
        }

        fs::remove_dir_all(&target).unwrap();
    }

    assert!(deaths > 15 && whole > 5, "{deaths} {whole}");
}

#[test]
fn what_a_kill_leaves_is_closed_to_others_and_cleared() {
    const OTHERS: &str = "01020000000000052000000021020000";
    let place = Place::new("killed-shelter");
    let_others_read(&place.root);
    place.write("secret/a", "1");
    place.commit("1");
    place.repo().create_branch("b", None).unwrap();
    place.write("secret/key", "SECRET");
    place.write("secret/deep/er/key", "SECRET");
    place.commit("2");
    set_attributes(&place.path("secret/key"), 1);
    set_attributes(&place.path("secret/deep/er/key"), 3);
    keep_to_oneself(&place.path("secret"));
    assert!(access_of(&place.root).contains(OTHERS));
    let before = place.picture();
    place.repo().switch("b", false).unwrap();
    assert!(!place.exists("secret/key"));

    let end = run_child(&place, "undo", &[("SM_FAILPOINT", "apply-replacing")]);
    assert_eq!(end, End::Died);
    let tmp = place.root.join(".sm").join("tmp");
    let left = files_in(&tmp);
    let is_secret = |path: &&std::path::PathBuf| fs::read(path).unwrap() == b"SECRET";
    assert_eq!(left.iter().filter(is_secret).count(), 2, "{left:?}");
    for path in left.iter().filter(is_secret) {
        assert!(!access_of(path).contains(OTHERS), "{path:?}");
        for dir in path.ancestors().skip(1).take_while(|dir| *dir != tmp) {
            assert!(!access_of(dir).contains(OTHERS), "{dir:?}");
        }
    }

    assert!(place.try_commit("안 됨").is_err());
    assert_eq!(fs::read_dir(&tmp).unwrap().count(), 0);
    place.repo().undo(false).unwrap();
    place.repo().undo(false).unwrap();
    assert_same(&place.picture(), &before, "undone");
    assert_eq!(fs::read_dir(&tmp).unwrap().count(), 0);
}

#[test]
fn a_folder_made_after_a_kill_does_not_stop_the_undo() {
    let place = Place::new("killed-then-folder");
    place.write("sub/x", "x");
    place.commit("1");
    let before = place.picture();
    place.repo().switch_to_new("b").unwrap();
    fs::remove_dir_all(place.path("sub")).unwrap();
    place.write("SUB", "a file");
    place.commit("2");
    place.repo().switch("main", false).unwrap();
    let end = run_child(&place, "switch", &[("SM_FAILPOINT", "apply-replacing")]);
    assert_eq!(end, End::Died);
    assert!(!place.path("sub").exists());
    fs::create_dir(place.path("SUB")).unwrap();
    place.repo().undo(false).unwrap();
    assert_same_files(&place.picture().files, &before.files, "undone");
    place.repo().redo(false).unwrap();
    assert_eq!(place.read("SUB"), "a file");
    place.repo().undo(false).unwrap();
    assert_same_files(&place.picture().files, &before.files, "undone again");
    place.assert_sound();
}

#[test]
fn a_clone_that_fails_takes_back_only_its_own() {
    let place = Place::new("failed-clone");
    set_up(&place, "resolve");
    let usb = place.beside("usb");
    place.repo().backup(&usb, &mut |_, _, _| {}).unwrap();
    let target = place.beside("cloned");
    let errors = store_points::error_names().iter().copied();
    let settings = ["1", "2", "3", "5"]
        .map(|count| ("SM_PLACE_FAILS", count))
        .into_iter()
        .chain(errors.map(|name| ("SM_IO_ERROR", name)))
        .chain([("SM_IO_ERROR", "head-confirm,head-revert")]);
    let (mut refused, mut kept) = (0, 0);
    for setting in settings {
        for command in ["clone", "clone beside"] {
            let when = format!("{command} {setting:?}");
            let end = run_child(&place, command, &[setting]);
            if end == End::Finished {
                let repo = Repo::open(&target).unwrap();
                assert!(repo.verify(&mut |_, _| {}).unwrap().is_sound, "{when}");
                fs::remove_dir_all(&target).unwrap();
                continue;
            }

            refused += 1;
            assert!(matches!(end, End::Refused(_)), "{when}: {end:?}");
            let is_before_copying = setting.1 == "data-dir-confirm";
            if command == "clone" || is_before_copying {
                assert!(!target.exists(), "{when}");
                continue;
            }

            kept += 1;
            let left: Vec<String> = snapshot(&target).keys().map(ToString::to_string).collect();
            assert_eq!(left, ["notes", "only/notes"], "{when}");
            assert_eq!(empty_dirs(&target).len(), 0, "{when}");
            assert!(!target.join(".sm").exists(), "{when}");
            fs::remove_dir_all(&target).unwrap();
        }
    }

    assert!(refused >= 12 && kept >= 5, "{refused} {kept}");
}

#[test]
fn putting_back_gives_every_folder_the_access_it_had() {
    for is_replaced in [false, true] {
        for access in ["moved in", "narrowed"] {
            let place = Place::new("failed-moved");
            let_others_read(&place.root);
            let private = place.path("priv");
            place.write("x", "1");
            place.commit("0");
            place.repo().switch_to_new("b").unwrap();
            place.write("x", "2");
            if is_replaced {
                place.write("priv", "a file");
            }

            place.commit("b");
            place.repo().switch("main", false).unwrap();
            let outer = place.beside("outer");
            fs::create_dir(&outer).unwrap();
            keep_to_oneself(&outer);
            fs::create_dir(outer.join("priv")).unwrap();
            fs::write(outer.join("priv").join("a"), "1").unwrap();
            fs::rename(outer.join("priv"), &private).unwrap();
            place.commit("1");
            if access == "narrowed" {
                keep_to_oneself(&private);
            }

            let before = access_of(&private);
            let picture = place.picture();
            let end = run_child(&place, "switch", &[("SM_PLACE_FAILS", "1")]);
            assert!(matches!(end, End::Refused(_)), "{end:?}");
            assert_same(&place.picture(), &picture, "put back");
            assert!(access_of(&private) == before, "{is_replaced} {access}");
        }
    }
}

#[test]
fn an_undo_across_a_renamed_folder_survives_being_killed() {
    let mut deaths = 0;
    for point in work_points::names().iter().chain(store_points::names()) {
        let place = Place::new("killed-case");
        place.write("dir/a", "1");
        place.write("dir/b", "1");
        place.commit("1");
        place.write("dir/a", "2");
        place.repo().restore(&[wpath("dir/a")], None).unwrap();
        fs::rename(place.path("dir"), place.path("between")).unwrap();
        fs::rename(place.path("between"), place.path("DIR")).unwrap();
        let before = place.picture();
        if run_child(&place, "undo by force", &[("SM_FAILPOINT", point)]) != End::Died {
            continue;
        }

        deaths += 1;
        if place.repo().status().unwrap().interrupted.is_some() {
            place.repo().undo(false).unwrap();
            assert_same_files(&place.picture().files, &before.files, point);
        }

        if place.picture().files == before.files {
            place.repo().undo(true).unwrap();
        }

        assert_eq!(place.read("dir/a"), "2", "{point}");
        assert!(!place.exists("DIR/a"), "{point}");
        place.repo().redo(false).unwrap();
        assert_same_files(&place.picture().files, &before.files, point);
        place.assert_sound();
    }

    assert!(deaths >= 8, "{deaths}");
}

#[test]
fn the_interrupted_command_is_the_first_to_be_undone() {
    for command in ["switch", "undo", "redo"] {
        let place = Place::new(&format!("undo-list-{command}"));
        set_up(&place, command);
        let before = place.repo().undo_list(usize::MAX).unwrap();
        assert!(before.iter().all(|entry| !entry.is_interrupted));
        let end = run_child(&place, command, &[("SM_FAILPOINT", "apply-placed:2")]);
        assert_eq!(end, End::Died);
        let listed = place.repo().undo_list(usize::MAX).unwrap();
        assert!(listed[0].is_interrupted, "{command}");
        assert_eq!(listed[1..], before, "{command}");
        assert!(place.repo().undo_list(0).unwrap().is_empty());
        assert_eq!(place.repo().undo_list(1).unwrap(), listed[..1]);
        let end = run_child(&place, "undo", &[("SM_FAILPOINT", "apply-placed")]);
        assert_eq!(end, End::Died);
        assert_eq!(place.repo().undo_list(1).unwrap(), listed[..1], "{command}");
        let undone = place.repo().undo(false).unwrap();
        assert!(undone.was_interrupted);
        assert_eq!(undone.entry.id, listed[0].id, "{command}");
        assert_eq!(undone.entry.command, listed[0].command, "{command}");
        let after = place.repo().undo_list(usize::MAX).unwrap();
        assert!(after.iter().all(|entry| !entry.is_interrupted));
    }
}

#[test]
fn a_command_without_a_thread_still_writes_both_sheets() {
    let place = Place::new("no-thread");
    set_up(&place, "switch");
    let end = run_child(&place, "switch", &[("SM_IO_ERROR", "head-thread")]);
    assert_eq!(end, End::Finished);
    assert!(place.repo().status().unwrap().interrupted.is_none());
    let sheet = |name: &str| fs::read(place.root.join(".sm").join(name)).unwrap();
    assert!(sheet("head.a") == sheet("head.b"));
    place.assert_sound();
}

#[test]
fn a_killed_creation_can_be_started_again() {
    let mut deaths = 0;
    for point in store_points::names() {
        let place = Place::empty("killed-init");
        fs::write(place.root.join("mine"), "1").unwrap();
        let end = run_child(&place, "init", &[("SM_FAILPOINT", point)]);
        deaths += (end == End::Died) as usize;
        let made = Repo::open(&place.root).and_then(|repo| repo.read());
        if made.is_err() {
            Repo::init(&place.root).unwrap();
        }

        assert!(place.exists("mine"));
        place.commit("1");
        place.assert_sound();
    }

    assert!(deaths >= 4, "{deaths}");
}
