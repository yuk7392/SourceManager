mod cli_support;

use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use cli_support::repo_support::*;
use sourcemanager::store::compute_ref;
use sourcemanager::win::{ATTRIBUTE_READONLY, SHARE_ALL};
use sourcemanager::work::{Folder, Opened, now, read_stable};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetFileInformationByHandle(
        file: *mut c_void,
        class: i32,
        info: *const c_void,
        size: u32,
    ) -> i32;
}

fn set_last_change(path: &Path, time: i64) {
    const READ_AND_WRITE_ATTRIBUTES: u32 = 0x180;
    const BASIC_INFO: i32 = 0;
    let file = OpenOptions::new()
        .access_mode(READ_AND_WRITE_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .open(path)
        .unwrap();
    let times_and_attributes = [time, time, time, time, 0];
    let size = size_of_val(&times_and_attributes) as u32;
    let info = times_and_attributes.as_ptr().cast();
    let is_set =
        unsafe { SetFileInformationByHandle(file.as_raw_handle(), BASIC_INFO, info, size) };
    assert!(is_set != 0, "{}", std::io::Error::last_os_error());
}

fn lock(place: &Place, name: &str) -> File {
    OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(place.path(name))
        .unwrap()
}

#[test]
fn a_folder_that_cannot_be_listed_is_not_taken_for_deleted() {
    let place = Place::new("closed-folder");
    place.write("a", "1");
    place.write("closed/b", "1");
    place.commit("1");
    place.write("a", "2");
    let user = std::env::var("USERNAME").unwrap();
    let closed = place.path("closed");
    icacls(&closed, &["/deny", &format!("{user}:(RD)")]);
    let status = place.repo().status();
    let refused = place.try_commit("2");
    icacls(&closed, &["/remove:d", &user]);
    let status = status.unwrap();
    assert_eq!(describe(&status.changes), ["*a"]);
    let unreadable: Vec<String> = status
        .unreadable
        .iter()
        .map(|unreadable| unreadable.path.to_string())
        .collect();
    assert_eq!(unreadable, ["closed"]);
    let refused = refused.unwrap_err().message;
    assert!(refused.contains("\n  closed: "), "{refused}");
    place.commit("2");
    assert!(place.exists("closed/b") && place.status().is_empty());
}

#[test]
fn an_edit_within_the_same_tick_of_the_clock_is_seen() {
    let place = Place::new("same-tick");
    place.write("a", "one");
    let path = place.path("a");
    let time = now() + 3600 * 10_000_000;
    set_last_change(&path, time);
    place.commit("1");
    assert!(place.status().is_empty());
    fs::write(&path, "two").unwrap();
    set_last_change(&path, time);
    assert_eq!(place.status(), ["*a"]);

    const TICK: i64 = 156_250;
    let folder = Folder::open(&place.root).unwrap();
    assert!(!folder.is_settled(time - TICK, time));
}

#[test]
fn a_file_saved_while_it_is_read_is_read_again() {
    let place = Place::new("saved-while-read");
    place.write("a", "old");
    let folder = Folder::open(&place.root).unwrap();
    let turn = AtomicUsize::new(0);
    let opened = read_stable(&folder, &wpath("a"), &|reader| {
        let seen = compute_ref(reader);
        if turn.fetch_add(1, Ordering::SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(50));
            fs::write(place.path("a"), "new").unwrap();
        }

        seen
    });
    let Ok(Opened::File(file)) = opened.unwrap() else {
        panic!("the file is there");
    };
    let new = compute_ref(&mut "new".as_bytes()).unwrap();
    assert_eq!(file.content, Some(new));
}

#[test]
fn a_locked_rule_file_does_not_let_ignored_files_in() {
    let place = Place::new("locked-rules");
    place.write(".gitignore", "secret\n");
    place.write("a", "1");
    place.commit("1");
    place.write("secret", "password");
    place.write("a", "2");
    let head = place.head_op();
    let locked = lock(&place, ".gitignore");
    for refused in [
        place.repo().status().map(drop),
        place.try_commit("2").map(drop),
    ] {
        let refused = refused.unwrap_err().message;
        assert!(refused.contains(".gitignore"), "{refused}");
    }

    drop(locked);
    assert_eq!(place.head_op(), head);
    assert_eq!(place.status(), ["*a"]);
}

#[test]
fn a_locked_file_that_may_have_changed_stops_a_merge() {
    let place = Place::new("locked-merge");
    place.write("a", "1");
    place.write("b", "1");
    place.commit("1");
    place.repo().switch_to_new("other").unwrap();
    place.write("a", "2");
    place.commit("2");
    place.repo().switch("main", false).unwrap();
    place.write("b", "3");
    let before = place.picture();
    let locked = lock(&place, "b");
    let refused = place.repo().merge("other", None).unwrap_err().message;
    drop(locked);
    assert!(refused.contains("\n  b: "), "{refused}");
    assert_same(&place.picture(), &before, "refused");
}

#[test]
fn a_forced_undo_keeps_an_edit_that_only_the_status_has_read() {
    let place = Place::new("edit-seen-by-status");
    place.write("a", "1");
    place.commit("1");
    place.write("a", "2");
    let before = place.picture();
    place.repo().restore(&[wpath("a")], None).unwrap();
    place.write("a", "3");
    let edited = place.picture();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(place.status(), ["*a"]);
    place.repo().undo(true).unwrap();
    assert_same(&place.picture(), &before, "undo");
    place.repo().redo(false).unwrap();
    assert_same(&place.picture(), &edited, "redo");
}

#[test]
fn an_undo_brings_back_the_attributes_of_a_file_put_back_by_hand() {
    let place = Place::new("put-back-by-hand");
    place.write("a", "1");
    place.commit("1");
    place.write("a", "2");
    let before = place.picture();
    place.repo().restore(&[wpath("a")], None).unwrap();
    place.write("a", "2");
    set_attributes(&place.path("a"), ATTRIBUTE_READONLY);
    let by_hand = place.picture();
    place.repo().undo(false).unwrap();
    assert_same(&place.picture(), &before, "undo");
    place.repo().redo(false).unwrap();
    assert_same(&place.picture(), &by_hand, "redo");
}

#[cfg(feature = "failpoints")]
mod failing {
    use super::cli_support::{Project, Said, has, sm};
    use super::*;
    use sourcemanager::win;

    fn run_with(project: &Project, setting: (&str, &str), typed: &[&str]) -> Said {
        let mut command = sm(&project.root);
        Said::of(
            command
                .env(setting.0, setting.1)
                .args(typed)
                .output()
                .unwrap(),
        )
    }

    fn id_of(path: &Path) -> u64 {
        let opened = win::open_for_info(path).unwrap();
        win::file_info(&opened).unwrap().file_id
    }

    #[test]
    fn a_failure_while_putting_back_leaves_the_undo() {
        let project = Project::with_commit("failed-putting-back");
        project.write("b.txt", "1\n");
        project.ok(&["commit", "-m", "2"]);
        project.ok(&["switch", "-c", "other"]);
        project.write("a.txt", "2\n");
        project.write("b.txt", "2\n");
        project.ok(&["commit", "-m", "3"]);
        project.write("a.txt", "not saved\n");
        let (before, _) = project.undoes_and_redoes(&["switch", "main"]);
        let after = project.picture();
        project.ok(&["undo"]);
        let failing = ("SM_PLACE_FAILS", "2,3");
        let said = run_with(&project, failing, &["switch", "main"]);
        assert_eq!((said.code, said.out.as_str()), (1, ""));
        has(&said.err, &["되돌리지 못한 채", "`sm undo`"]);
        assert!(project.repo().status().unwrap().interrupted.is_some());
        project.ok(&["undo"]);
        assert_same(&project.picture(), &before, "undo");
        project.ok(&["redo"]);
        assert_same(&project.picture(), &after, "redo");
    }

    #[test]
    fn an_edit_lives_through_a_forced_undo_that_was_killed() {
        let project = Project::with_commit("killed-forced-undo");
        project.write("b.txt", "1\n");
        project.ok(&["commit", "-m", "2"]);
        project.ok(&["switch", "-c", "other"]);
        project.write("a.txt", "2\n");
        project.write("b.txt", "2\n");
        project.ok(&["commit", "-m", "3"]);
        let before = project.picture();
        let killed = ("SM_FAILPOINT", "apply-done");
        let said = run_with(&project, killed, &["switch", "main"]);
        assert_eq!(said.code, 86);
        project.write("a.txt", "precious\n");
        has(&project.stopped(&["undo"]), &["a.txt", "sm undo --force"]);
        let said = run_with(&project, killed, &["undo", "--force"]);
        assert_eq!(said.code, 86);
        project.ok(&["undo"]);
        assert_same(&project.picture(), &before, "undo");
        project.ok(&["redo"]);
        assert_eq!(project.read("a.txt"), "precious\n");
        assert_eq!(project.read("b.txt"), "1\n");
    }

    #[test]
    fn a_folder_put_back_after_a_failure_keeps_its_access() {
        let project = Project::new("failed-folder-access");
        project.write("spot/secret", "1\n");
        project.ok(&["commit", "-m", "1"]);
        project.ok(&["switch", "-c", "other"]);
        fs::remove_dir_all(project.path("spot")).unwrap();
        project.write("spot", "a file\n");
        project.ok(&["commit", "-m", "2"]);
        project.ok(&["switch", "main"]);
        let_others_read(&project.root);
        let spot = project.path("spot");
        keep_to_oneself(&spot);
        let access = access_of(&spot);
        let id = id_of(&spot);
        let before = project.picture();
        let failing = ("SM_PLACE_FAILS", "1");
        let said = run_with(&project, failing, &["switch", "other"]);
        assert_eq!(said.code, 1);
        has(&said.err, &["실행하기 전으로 되돌렸습니다"]);
        assert_same(&project.picture(), &before, "put back");
        assert!(id_of(&spot) != id, "the folder was never removed");
        assert!(access_of(&spot) == access);
        assert!(access_of(&spot.join("secret")) == access_of_new_file(&spot));
    }
}
