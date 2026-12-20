mod repo_support;

use std::fs;

use repo_support::*;
use sourcemanager::Result;
use sourcemanager::repo::{
    Body, CommitOptions, DiffOptions, LogOptions, MergeOutcome, Repo, Resolution,
};
use sourcemanager::store::Id;
use sourcemanager::text::diff::LineKind;

fn round_trip(place: &Place, name: &str, command: impl FnOnce(&Repo)) {
    let before = place.picture();
    command(&place.repo());
    let after = place.picture();
    assert_ne!(before, after, "{name}");
    place.repo().undo(false).unwrap();
    assert_same(&place.picture(), &before, &format!("{name} undo"));
    place.repo().redo(false).unwrap();
    assert_same(&place.picture(), &after, &format!("{name} redo"));
    place.repo().undo(false).unwrap();
    assert_same(&place.picture(), &before, &format!("{name} undo again"));
    place.repo().redo(false).unwrap();
    assert_same(&place.picture(), &after, &format!("{name} redo again"));
    place.assert_sound();
}

fn log(repo: &Repo, options: &LogOptions) -> Vec<String> {
    let mut messages = Vec::new();
    repo.log(options, &mut |entry| {
        messages.push(entry.commit.message);
        Ok(true)
    })
    .unwrap();
    messages
}

fn message_of<T>(result: sourcemanager::Result<T>) -> String {
    match result {
        Ok(_) => panic!("should have stopped"),
        Err(error) => error.message,
    }
}

#[test]
fn every_command_can_be_undone_and_redone() {
    let place = Place::new("repo-round-trip");
    place.write(".gitignore", "*.log\r\n/build/\r\n");
    place.write("a.txt", "하나\n둘\n셋\n");
    place.write("폴더/b c.txt", "b\r\n");
    place.write("remove/me.txt", "gone soon");
    place.write("run.log", "ignored");
    place.write("build/out.bin", [0u8, 1, 2]);
    round_trip(&place, "commit", |_| {
        place.commit("처음");
    });

    place.write("a.txt", "하나\n둘 고침\n셋\n");
    place.write("new.txt", "새 파일");
    place.delete("remove/me.txt");
    fs::remove_dir(place.path("remove")).unwrap();
    round_trip(&place, "commit of one path", |repo| {
        repo.commit(&CommitOptions {
            message: "하나만".into(),
            paths: vec![wpath("remove")],
            ..CommitOptions::default()
        })
        .unwrap();
    });
    assert_eq!(place.status(), ["*a.txt", "+new.txt"]);

    round_trip(&place, "restore", |repo| {
        repo.restore(&[wpath("a.txt")], None).unwrap();
    });
    assert_eq!(place.read("a.txt"), "하나\n둘\n셋\n");
    round_trip(&place, "restore from", |repo| {
        repo.restore(&[wpath("remove")], Some("HEAD~1")).unwrap();
    });
    assert_eq!(place.read("remove/me.txt"), "gone soon");

    round_trip(&place, "branch", |repo| {
        repo.create_branch("기능", None).unwrap();
    });
    round_trip(&place, "switch", |repo| {
        let outcome = repo.switch("기능", false).unwrap();
        assert_eq!(outcome.shelved_changes, 2);
    });
    assert!(!place.exists("new.txt"));
    assert!(place.exists("run.log") && place.exists("build/out.bin"));
    round_trip(&place, "ignore", |repo| {
        let outcome = repo.ignore(&["*.tmp"]).unwrap();
        assert!(outcome.still_saved.is_empty());
    });
    round_trip(&place, "switch to new", |repo| {
        repo.switch_to_new("따라감").unwrap();
    });
    assert_eq!(place.status(), ["+.smignore"]);
    place.write("a.txt", "하나\n둘 기능\n셋\n");
    place.commit("기능 쪽");
    round_trip(&place, "switch back", |repo| {
        let outcome = repo.switch("main", false).unwrap();
        assert_eq!(outcome.restored_changes, 2);
    });
    assert_eq!(place.status(), ["+new.txt", "+remove/me.txt"]);
    place.write("a.txt", "하나\n둘 메인\n셋\n");
    place.commit("메인 쪽");

    round_trip(&place, "merge with a conflict", |repo| {
        let outcome = repo.merge("따라감", None).unwrap();
        let MergeOutcome::Conflicted { conflicts, .. } = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(conflicts, [wpath("a.txt")]);
    });
    assert!(
        place
            .read("a.txt")
            .contains("<<<<<<< main\n둘 메인\n=======\n둘 기능\n>>>>>>> 따라감\n")
    );
    let refused = message_of(place.repo().resolve(&[wpath("a.txt")], Resolution::AsIs));
    assert!(refused.contains("a.txt: 2, 4, 6번째 줄"), "{refused}");
    assert!(message_of(place.try_commit("안 됨")).contains("a.txt"));
    assert!(message_of(place.repo().switch("기능", false)).contains("병합"));
    round_trip(&place, "resolve theirs", |repo| {
        repo.resolve(&[wpath("a.txt")], Resolution::Theirs).unwrap();
    });
    assert_eq!(place.read("a.txt"), "하나\n둘 기능\n셋\n");
    round_trip(&place, "commit of a merge", |_| {
        place.commit("합침");
    });
    let entry = place.repo().find(None).unwrap();
    assert_eq!(entry.commit.parents.len(), 2);

    place.repo().switch_to_new("앞선 것").unwrap_err();
    place.repo().switch_to_new("앞선").unwrap();
    place.write("more/one.txt", "1");
    place.commit("앞섬");
    place.repo().switch("main", false).unwrap();
    round_trip(&place, "fast forward", |repo| {
        let outcome = repo.merge("앞선", None).unwrap();
        assert!(matches!(outcome, MergeOutcome::FastForward { .. }));
    });
    let again = place.repo().merge("앞선", None).unwrap();
    assert_eq!(again, MergeOutcome::AlreadyMerged);
    round_trip(&place, "branch delete", |repo| {
        repo.delete_branch("앞선", false).unwrap();
    });
    assert_eq!(
        log(&place.repo(), &LogOptions::default())[0..2],
        ["앞섬", "합침"]
    );
    let only = LogOptions {
        paths: vec![wpath("more")],
        ..LogOptions::default()
    };
    assert_eq!(log(&place.repo(), &only), ["앞섬"]);
}

#[test]
fn undoing_everything_leads_back_to_the_start() {
    let place = Place::new("repo-undo-all");
    place.write("a.txt", "1");
    let start = place.picture();
    place.commit("하나");
    place.write("a.txt", "2");
    place.repo().switch_to_new("b").unwrap();
    place.repo().restore(&[wpath("")], None).unwrap();
    assert_eq!(place.read("a.txt"), "1");
    let commands: Vec<String> = place
        .repo()
        .undo_list(9)
        .unwrap()
        .into_iter()
        .map(|entry| entry.command)
        .collect();
    assert_eq!(commands, ["restore", "switch", "commit"]);
    for _ in 0..3 {
        place.repo().undo(false).unwrap();
    }

    assert_eq!(place.state(), start.state);
    assert_eq!(place.read("a.txt"), "2");
    assert!(message_of(place.repo().undo(false)).contains("취소할 명령이 없습니다"));
    assert_eq!(place.repo().redo_list(9).unwrap().len(), 3);
    for _ in 0..3 {
        place.repo().redo(false).unwrap();
    }

    assert!(message_of(place.repo().redo(false)).contains("되살릴 명령이 없습니다"));
    assert_eq!(place.read("a.txt"), "1");
    place.repo().undo(false).unwrap();
    place.repo().create_branch("c", None).unwrap();
    assert!(place.repo().redo_list(9).unwrap().is_empty());
    let commands: Vec<String> = place
        .repo()
        .undo_list(9)
        .unwrap()
        .into_iter()
        .map(|entry| entry.command)
        .collect();
    assert_eq!(commands, ["branch", "switch", "commit"]);
}

#[test]
fn forced_undo_and_redo_keep_what_they_push_out() {
    let place = Place::new("repo-forced");
    place.write("f", "A");
    place.commit("A");
    place.write("f", "B");
    place.repo().restore(&[wpath("f")], None).unwrap();
    assert_eq!(place.read("f"), "A");
    place.repo().undo(false).unwrap();
    assert_eq!(place.read("f"), "B");
    place.write("f", "D");
    assert!(message_of(place.repo().redo(false)).contains("sm redo --force"));
    place.repo().redo(true).unwrap();
    assert_eq!(place.read("f"), "A");
    place.repo().undo(false).unwrap();
    assert_eq!(place.read("f"), "D");
}

#[test]
fn undo_after_redo_of_a_forced_undo_does_not_stop() {
    let place = Place::new("repo-forced-again");
    place.write("f", "A");
    place.commit("A");
    place.write("f", "B");
    place.repo().restore(&[wpath("f")], None).unwrap();
    place.write("f", "C");
    assert!(message_of(place.repo().undo(false)).contains("sm undo --force"));
    place.repo().undo(true).unwrap();
    assert_eq!(place.read("f"), "B");
    place.repo().redo(false).unwrap();
    assert_eq!(place.read("f"), "C");
    place.repo().undo(false).unwrap();
    assert_eq!(place.read("f"), "B");
}

#[test]
fn undo_leaves_other_files_alone() {
    let place = Place::new("repo-undo-others");
    place.write("a", "1");
    place.write("b", "1");
    place.commit("1");
    place.write("a", "2");
    place.repo().restore(&[wpath("a")], None).unwrap();
    place.write("b", "mine");
    place.write("c", "mine too");
    place.repo().undo(false).unwrap();
    assert_eq!(place.read("a"), "2");
    assert_eq!(place.read("b"), "mine");
    assert_eq!(place.read("c"), "mine too");
}

#[test]
fn attributes_are_kept_and_undone() {
    let place = Place::new("repo-attributes");
    place.write("keep", "1");
    place.write("gone", "1");
    place.commit("1");
    place.repo().create_branch("b", None).unwrap();
    place.write("keep", "2");
    place.delete("gone");
    place.commit("2");
    place.write("gone", "back");
    place.repo().restore(&[wpath("")], Some("b")).unwrap();
    place.commit("3");
    place.write("keep", "3");
    set_attributes(&place.path("keep"), 3);
    set_attributes(&place.path("gone"), 1);
    round_trip(&place, "restore of read-only files", |repo| {
        repo.restore(&[wpath("")], Some("HEAD~1")).unwrap();
    });
    let files = snapshot(&place.root);
    assert_eq!(files[&wpath("keep")], (b"2".to_vec(), 3));
    assert!(!files.contains_key(&wpath("gone")));
}

#[test]
fn files_and_folders_can_change_places() {
    let place = Place::new("repo-kinds");
    place.write("thing", "파일");
    place.write("Case/Name.txt", "1");
    place.write("other/deep/x", "x");
    place.commit("파일");
    place.repo().create_branch("files", None).unwrap();
    place.delete("thing");
    place.write("thing/inside", "폴더");
    fs::rename(place.path("Case"), place.path("case-")).unwrap();
    fs::rename(place.path("case-"), place.path("CASE")).unwrap();
    fs::rename(place.path("CASE/Name.txt"), place.path("CASE/name.TXT")).unwrap();
    fs::remove_dir_all(place.path("other")).unwrap();
    place.write("other", "now a file");
    place.commit("폴더");
    round_trip(&place, "switch to files", |repo| {
        repo.switch("files", false).unwrap();
    });
    assert_eq!(place.read("thing"), "파일");
    assert!(place.exists("Case/Name.txt") && place.exists("other/deep/x"));
    place.repo().switch("main", false).unwrap();
    place.write("only/here/x", "1");
    place.commit("폴더 안에만");
    place.repo().switch("files", false).unwrap();
    assert!(!place.path("only").exists());
    place.repo().undo(false).unwrap();
    assert!(place.exists("only/here/x"));
    place.repo().redo(false).unwrap();
    assert!(!place.path("only").exists());
    round_trip(&place, "switch to folders", |repo| {
        repo.switch("main", false).unwrap();
    });
    assert!(place.exists("CASE/name.TXT") && place.exists("thing/inside"));
    assert_eq!(place.status(), Vec::<String>::new());
}

#[test]
fn ignored_files_are_never_overwritten() {
    let place = Place::new("repo-ignored");
    place.write("a", "1");
    place.commit("1");
    place.repo().switch_to_new("b").unwrap();
    place.write("secret.key", "from b");
    place.commit("b");
    place.repo().switch("main", false).unwrap();
    place.repo().ignore(&["*.key"]).unwrap();
    place.commit("ignore");
    place.write("secret.key", "mine");
    let before = place.picture();
    for refused in [
        message_of(place.repo().switch("b", false)),
        message_of(place.repo().merge("b", None)),
        message_of(place.repo().restore(&[wpath("secret.key")], Some("b"))),
    ] {
        assert!(refused.contains("secret.key"), "{refused}");
    }

    assert_same(&place.picture(), &before, "refused commands");
    place.assert_sound();
}

#[test]
fn recorded_files_in_an_ignored_folder_are_still_compared() {
    let place = Place::new("repo-ignored-folder");
    place.write("out/kept", "1");
    place.write("out/deep/kept", "1");
    place.write("out/deep/gone", "1");
    place.commit("1");
    place.write(".gitignore", "out/\n");
    place.commit("ignore");
    place.write("out/new", "1");
    place.write("out/deep/new", "1");
    place.write("out/other/new", "1");
    assert_eq!(place.status(), Vec::<String>::new());
    place.write("out/kept", "2");
    place.write("out/deep/kept", "2");
    place.delete("out/deep/gone");
    assert_eq!(
        place.status(),
        ["-out/deep/gone", "*out/deep/kept", "*out/kept"]
    );
    place.assert_sound();
}

#[test]
fn files_ignored_by_the_other_branch_stay_in_the_folder() {
    let place = Place::new("repo-left");
    place.write("a", "1");
    place.commit("1");
    place.repo().switch_to_new("b").unwrap();
    place.write(".gitignore", "out/\n");
    place.commit("b");
    place.repo().switch("main", false).unwrap();
    place.write("out/big.bin", "build result");
    place.write("note", "shelved");
    round_trip(&place, "switch", |repo| {
        let outcome = repo.switch("b", false).unwrap();
        assert_eq!(outcome.left_files, [wpath("out/big.bin")]);
        assert_eq!(outcome.shelved_changes, 1);
    });
    assert!(place.exists("out/big.bin") && !place.exists("note"));
    place.repo().switch("main", false).unwrap();
    assert_eq!(place.status(), ["+note", "+out/big.bin"]);
}

#[test]
fn large_new_files_stop_commit_and_switch() {
    let place = Place::new("repo-large");
    place.write("a", "1");
    place.commit("1");
    place.repo().create_branch("b", None).unwrap();
    let file = fs::File::create(place.path("큰 파일.bin")).unwrap();
    file.set_len(100 * 1024 * 1024).unwrap();
    drop(file);
    let refused = message_of(place.try_commit("안 됨"));
    assert!(refused.contains("100MB 이상인 새 파일이 있어"), "{refused}");
    assert!(refused.contains("sm ignore \"/큰 파일.bin\""), "{refused}");
    assert!(message_of(place.repo().switch("b", false)).contains("sm switch b --include-large"));
    place
        .repo()
        .commit(&CommitOptions {
            message: "넣음".into(),
            include_large: true,
            ..CommitOptions::default()
        })
        .unwrap();
    place.write("a", "2");
    place.commit("다시 묻지 않음");
}

#[test]
fn names_lead_to_commits() {
    let place = Place::new("repo-names");
    place.write("a", "1");
    assert!(message_of(place.repo().find(None)).contains("아직 commit이 없습니다"));
    let first = place.commit("1");
    place.write("a", "2");
    let second = place.commit("2");
    let repo = place.repo();
    let id = |name: &str| repo.find(Some(name)).map(|entry| entry.id);
    assert_eq!(id("HEAD").unwrap(), second);
    assert_eq!(id("main~").unwrap(), first);
    assert_eq!(id("HEAD~1").unwrap(), first);
    assert_eq!(id(&first.to_string()[..8].to_uppercase()).unwrap(), first);
    assert_eq!(id(&format!("{}~0", first.short())).unwrap(), first);
    for wrong in ["HEAD~2", "abc", "nowhere", "ffffffff", ""] {
        assert!(id(wrong).is_err(), "{wrong}");
    }

    for wrong in ["", "a b", "x~3", "head", "-x", "MAIN", "a\tb", "x~"] {
        assert!(repo.create_branch(wrong, None).is_err(), "{wrong}");
    }

    repo.create_branch("old", Some("HEAD~1")).unwrap();
    assert!(message_of(repo.delete_branch("main", true)).contains("지금 쓰고 있는"));
    place.repo().switch("old", false).unwrap();
    assert!(message_of(repo.delete_branch("main", false)).contains("commit 1개"));
    repo.delete_branch("main", true).unwrap();
    assert_eq!(id(second.short().as_str()).unwrap(), second);
}

#[test]
fn differences_are_readable() {
    let place = Place::new("repo-diff");
    let utf16 = |text: &str| -> Vec<u8> {
        [0xFEFFu16]
            .into_iter()
            .chain(text.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect()
    };
    place.write("cp949.txt", b"\xB0\xA1\n\xB3\xAA\n");
    place.write("wide.txt", utf16("가\n나\n"));
    place.write("to-utf8.txt", b"\xB0\xA1\n");
    place.write("image", [0u8, 1, 2]);
    let first = place.commit("1");
    place.write("cp949.txt", b"\xB0\xA1\n\xB4\xD9\n");
    place.write("wide.txt", utf16("가\n다\n"));
    place.write("to-utf8.txt", "가\n");
    place.write("image", [0u8, 1, 3]);
    place.write("new", "새것");
    let show = |options: &DiffOptions| {
        let mut shown = Vec::new();
        place
            .repo()
            .diff(options, &mut |file| {
                let body = match file.body {
                    Body::Text(hunks) => hunks
                        .iter()
                        .flat_map(|hunk| &hunk.lines)
                        .map(|line| match line.kind {
                            LineKind::Context => format!(" {}", line.text),
                            LineKind::Removed => format!("-{}", line.text),
                            LineKind::Added => format!("+{}", line.text),
                        })
                        .collect::<String>(),
                    body => format!("{body:?}"),
                };
                shown.push(format!("{}:{body}", file.path));
                Ok(true)
            })
            .unwrap();
        shown
    };
    let expected = [
        "cp949.txt: 가-나+다",
        "image:Binary",
        "new:+새것",
        "to-utf8.txt:",
        "wide.txt: 가-나+다",
    ];
    assert_eq!(show(&DiffOptions::default()), expected);
    place.commit("2");
    assert!(show(&DiffOptions::default()).is_empty());
    let from = |from: &str, to: Option<&str>| DiffOptions {
        from: Some(from.into()),
        to: to.map(str::to_owned),
        ..DiffOptions::default()
    };
    assert_eq!(show(&from(&first.to_string(), None)), expected);
    assert_eq!(show(&from("HEAD~1", Some("HEAD"))), expected);
    let one = DiffOptions {
        paths: vec![wpath("NEW")],
        ..from("HEAD~1", Some("HEAD"))
    };
    assert_eq!(show(&one), ["new:+새것"]);
    let commit = place.repo().find(None).unwrap().commit;
    let mut count = 0;
    place
        .repo()
        .show(&commit, &mut |_| {
            count += 1;
            Ok(true)
        })
        .unwrap();
    assert_eq!(count, expected.len());
}

#[test]
fn ignore_rules_follow_the_file_and_name_saved_files() {
    let place = Place::new("repo-ignore");
    place.write("data/a.bin", "1");
    place.write(".smignore", "# 규칙\r\n*.tmp");
    place.commit("1");
    let outcome = place.repo().ignore(&["data/", "*.tmp"]).unwrap();
    assert_eq!(outcome.still_saved, [wpath("data/a.bin")]);
    assert_eq!(outcome.already_present, ["*.tmp"]);
    assert_eq!(place.read(".smignore"), "# 규칙\r\n*.tmp\r\ndata/\r\n");
    place.write("data/a.bin", "2");
    place.write("data/b.bin", "2");
    assert_eq!(place.status(), ["*.smignore", "*data/a.bin"]);
    place.write(".smignore", [0xFF, 0xFE, b'a', 0]);
    assert!(message_of(place.repo().ignore(&["x"])).contains("UTF-8"));
}

#[test]
fn merges_follow_the_rules() {
    let place = Place::new("repo-merge");
    let lines = |changed: &[(usize, &str)]| -> String {
        (0..30)
            .map(|index| {
                let found = changed.iter().find(|(line, _)| *line == index);
                format!("{}\n", found.map_or("same", |(_, text)| text))
            })
            .collect()
    };
    place.write("both", lines(&[]));
    place.write("edited-deleted", "1");
    place.write("deleted-edited", "1");
    place.write("binary", [0u8, 1]);
    place.write("cp949", b"\xB0\xA1\nx\ny\nz\n");
    place.write("theirs-only", "1");
    place.write("theirs-deleted", "1");
    place.commit("base");
    place.repo().switch_to_new("상대").unwrap();
    place.write("both", lines(&[(2, "theirs")]));
    place.delete("edited-deleted");
    place.write("deleted-edited", "2");
    place.write("binary", [0u8, 2]);
    place.write("cp949", b"\xB0\xA1\nx\ny\n\xB3\xAA\n");
    place.write("theirs-only", "2");
    place.write("theirs-new", "2");
    place.delete("theirs-deleted");
    place.write("added", "둘\n");
    place.commit("theirs");
    place.repo().switch("main", false).unwrap();
    place.write("both", lines(&[(25, "ours")]));
    place.write("edited-deleted", "2");
    place.delete("deleted-edited");
    place.write("binary", [0u8, 3]);
    place.write("cp949", b"\xB0\xA1\nx\ny\n\xB4\xD9\n");
    place.write("added", "하나\n");
    place.commit("ours");
    place.write("untracked", "x");
    assert!(message_of(place.repo().merge("상대", None)).contains("untracked"));
    place.delete("untracked");
    round_trip(&place, "merge", |repo| {
        let outcome = repo.merge("상대", None).unwrap();
        let MergeOutcome::Conflicted { conflicts, .. } = outcome else {
            panic!("{outcome:?}");
        };
        let conflicts: Vec<String> = conflicts.iter().map(|path| path.to_string()).collect();
        assert_eq!(
            conflicts,
            [
                "added",
                "binary",
                "cp949",
                "deleted-edited",
                "edited-deleted"
            ]
        );
    });
    assert_eq!(place.read("both"), lines(&[(2, "theirs"), (25, "ours")]));
    assert_eq!(place.read("edited-deleted"), "2");
    assert_eq!(place.read("deleted-edited"), "2");
    assert_eq!(fs::read(place.path("binary")).unwrap(), [0, 3]);
    let cp949 = fs::read(place.path("cp949")).unwrap();
    assert_eq!(
        cp949,
        b"\xB0\xA1\nx\ny\n<<<<<<< main\n\xB4\xD9\n=======\n\xB3\xAA\n>>>>>>> \xBB\xF3\xB4\xEB\n"
    );
    assert!(place.exists("theirs-new") && !place.exists("theirs-deleted"));
    round_trip(&place, "resolve", |repo| {
        repo.resolve(&[wpath("edited-deleted")], Resolution::Theirs)
            .unwrap();
    });
    assert!(!place.exists("edited-deleted"));
    let refused = message_of(
        place
            .repo()
            .resolve(&[wpath("deleted-edited")], Resolution::AsIs),
    );
    assert!(refused.contains("--ours"), "{refused}");
    place
        .repo()
        .resolve(&[wpath("deleted-edited")], Resolution::Theirs)
        .unwrap();
    assert_eq!(place.read("deleted-edited"), "2");
    place
        .repo()
        .resolve(
            &[wpath("added"), wpath("binary"), wpath("cp949")],
            Resolution::Ours,
        )
        .unwrap();
    let left = place
        .repo()
        .resolve(&[wpath("")], Resolution::AsIs)
        .unwrap();
    assert!(left.unresolved.is_empty());
    place.commit("합침");
    assert_eq!(place.read("added"), "하나\n");
    assert!(place.status().is_empty());
    place.assert_sound();
}

#[test]
fn name_clashes_stop_a_merge_before_it_starts() {
    for (ours, theirs) in [("x", "x/y"), ("x/y", "x"), ("Dir/a", "dir/b"), ("A", "a")] {
        let place = Place::new("repo-clash");
        place.write("base", "1");
        place.commit("base");
        place.repo().switch_to_new("b").unwrap();
        place.write(theirs, "1");
        place.commit("b");
        place.repo().switch("main", false).unwrap();
        place.write(ours, "2");
        place.commit("main");
        let before = place.picture();
        let refused = message_of(place.repo().merge("b", None));
        assert!(refused.contains("이름"), "{refused}");
        assert_same(&place.picture(), &before, ours);
    }
}

#[test]
fn crossing_merges_use_a_joined_ancestor() {
    let place = Place::new("repo-crossing");
    let text = |a: &str, b: &str| format!("{a}\n1\n2\n3\n4\n5\n6\n7\n{b}\n");
    place.write("f", text("a", "b"));
    place.commit("base");
    place.repo().create_branch("other", None).unwrap();
    place.write("f", text("A", "b"));
    let on_main = place.commit("main 1");
    place.repo().switch("other", false).unwrap();
    place.write("f", text("a", "B"));
    let on_other = place.commit("other 1");
    place.repo().merge(&on_main.to_string(), None).unwrap();
    place.repo().switch("main", false).unwrap();
    place.repo().merge(&on_other.to_string(), None).unwrap();
    assert_eq!(place.read("f"), text("A", "B"));
    place.write("f", text("AA", "B"));
    place.commit("main 2");
    place.repo().switch("other", false).unwrap();
    place.write("f", text("A", "BB"));
    place.commit("other 2");
    let outcome = place.repo().merge("main", None).unwrap();
    assert!(
        matches!(outcome, MergeOutcome::Merged { .. }),
        "{outcome:?}"
    );
    assert_eq!(place.read("f"), text("AA", "BB"));
}

#[test]
fn copies_hold_the_whole_record() {
    let place = Place::new("repo-backup");
    place.write("a/가.txt", "1");
    let mut dice = Dice::new(3);
    let noise: Vec<u8> = (0..300_000).map(|_| dice.next() as u8).collect();
    place.write("run.exe", noise);
    place.commit("1");
    place.repo().switch_to_new("b").unwrap();
    place.write("a/가.txt", "2");
    place.commit("2");
    place.write("later", "shelved");
    place.repo().switch("main", false).unwrap();
    let target = place.beside("copies");
    let mut steps = 0;
    let first = place
        .repo()
        .backup(&target, &mut |_, _, _| steps += 1)
        .unwrap();
    assert!(first.is_new && first.copied_bytes > 300_000 && steps > 1);
    assert_eq!(first.unsaved_changes, 0);
    place.write("a/가.txt", "3");
    assert!(message_of(place.repo().merge("b", None)).contains("가.txt"));
    place.commit("3");
    place.repo().merge("b", None).unwrap();
    let second = place.repo().backup(&target, &mut |_, _, _| {}).unwrap();
    assert!(!second.is_new && second.copied_bytes < 10_000);
    assert!(
        message_of(place.repo().backup(&place.path("a"), &mut |_, _, _| {})).contains("안에는")
    );

    let new = place.beside("새 폴더");
    let cloned = Repo::clone(&target.join("project"), &new, &mut |_, _, _| {}).unwrap();
    assert!(cloned.was_merging);
    assert_eq!(cloned.files, 2);
    let repo = Repo::open(&new).unwrap();
    let status = repo.status().unwrap();
    assert!(
        status.changes.is_empty() && status.merge.is_none(),
        "{status:?}"
    );
    assert_eq!(fs::read_to_string(new.join("a/가.txt")).unwrap(), "3");
    repo.switch("b", false).unwrap();
    assert_eq!(fs::read_to_string(new.join("later")).unwrap(), "shelved");
    assert!(repo.verify(&mut |_, _| {}).unwrap().is_sound);
    assert!(Repo::clone(&target.join("project"), &new, &mut |_, _, _| {}).is_err());
    assert!(new.join("later").exists());
    repo.ignore(&["x"]).unwrap();

    let nowhere = place.beside("nowhere");
    assert!(Repo::clone(&place.beside("absent"), &nowhere, &mut |_, _, _| {}).is_err());
    assert!(!nowhere.exists());
    let other = Place::new("repo-backup-other");
    other.write("a", "1");
    other.commit("1");
    fs::rename(&other.root, other.beside("moved")).unwrap();
    fs::create_dir(other.beside("parent")).unwrap();
    fs::rename(other.beside("moved"), other.beside("parent/project")).unwrap();
    let refused = Repo::open(&other.beside("parent/project"))
        .unwrap()
        .backup(&target, &mut |_, _, _| {});
    assert!(message_of(refused).contains("다른 프로젝트"));
}

#[test]
fn damage_is_named_by_commit_and_path() {
    let place = Place::new("repo-damage");
    place.write("폴더/a", "온전한 내용");
    place.write("폴더/b", vec![b'x'; 40]);
    place.commit("1");
    let needle = b"\xEC\x98\xA8\xEC\xA0\x84\xED\x95\x9C";
    let data = place.root.join(".sm/data/000000.dat");
    let mut bytes = fs::read(&data).unwrap();
    let position = bytes
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("short files are stored as they are");
    bytes[position] ^= 1;
    fs::write(&data, &bytes).unwrap();
    let report = place.repo().verify(&mut |_, _| {}).unwrap();
    assert!(!report.is_sound);
    let paths: Vec<String> = report
        .affected
        .iter()
        .filter_map(|affected| Some(affected.path.as_ref()?.to_string()))
        .collect();
    assert_eq!(paths, ["폴더/a"], "{report:?}");
    assert!(
        message_of(
            place
                .repo()
                .backup(&place.beside("copy"), &mut |_, _, _| {})
        )
        .contains("손상")
    );
}

#[test]
fn a_damaged_store_never_replaces_a_good_copy() {
    let place = Place::new("repo-damage-copy");
    place.write("a", "온전한 내용");
    place.commit("1");
    let files = snapshot(&place.root);
    let copy = place.beside("copy");
    place.repo().backup(&copy, &mut |_, _, _| {}).unwrap();
    place.write("b", "나중에 깨질 내용");
    place.commit("2");
    let data = place.root.join(".sm/data/000000.dat");
    let mut bytes = fs::read(&data).unwrap();
    let needle = "나중에 깨질".as_bytes();
    let position = bytes
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("short files are stored as they are");
    bytes[position] ^= 1;
    fs::write(&data, &bytes).unwrap();
    for _ in 0..2 {
        let refused = message_of(place.repo().backup(&copy, &mut |_, _, _| {}));
        assert!(refused.contains("손상"), "{refused}");
    }

    let new = place.beside("new");
    Repo::clone(&copy.join("project"), &new, &mut |_, _, _| {}).unwrap();
    assert_same_files(&snapshot(&new), &files, "the copy from before");
    let repo = Repo::open(&new).unwrap();
    assert!(repo.verify(&mut |_, _| {}).unwrap().is_sound);
}

#[test]
fn nothing_to_do_is_said_and_not_recorded() {
    let place = Place::new("repo-nothing");
    assert!(place.repo().status().unwrap().changes.is_empty());
    assert!(message_of(place.try_commit("빈 commit")).contains("바뀐 것이 없어"));
    place.write("a", "1");
    place.commit("1");
    let head = place.repo().read().unwrap().op_id;
    assert!(place.try_commit("또").is_err());
    assert!(place.try_commit("  \n").is_err());
    let restored = place.repo().restore(&[wpath("")], None).unwrap();
    assert!(restored.changes.is_empty());
    assert!(place.repo().restore(&[wpath("nothing")], None).is_err());
    assert!(place.repo().switch("main", false).is_err());
    assert!(
        place
            .repo()
            .resolve(&[wpath("a")], Resolution::Ours)
            .is_err()
    );
    assert_eq!(place.repo().read().unwrap().op_id, head);
    assert_ne!(head, Id::NONE);
}

#[test]
fn a_project_is_found_from_inside_and_through_a_junction() {
    let place = Place::new("repo-junction");
    place.write("a/b/c", "1");
    let junction = place.beside("link");
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(plain(&junction))
        .arg(plain(&place.root))
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let repo = Repo::open(&junction.join("a/b")).unwrap();
    assert_eq!(repo.path("../x".as_ref()).unwrap(), wpath("a/x"));
    assert_eq!(repo.path(&place.path("a")).unwrap(), wpath("a"));
    assert_eq!(describe(&repo.status().unwrap().changes), ["+a/b/c"]);
    repo.commit(&CommitOptions {
        message: "정션에서".into(),
        ..CommitOptions::default()
    })
    .unwrap();
    assert!(repo.status().unwrap().changes.is_empty());
    assert!(place.status().is_empty());
    fs::write(junction.join("a/b/c"), "2").unwrap();
    repo.restore(&[wpath("a")], None).unwrap();
    assert_eq!(place.read("a/b/c"), "1");

    let inner = place.path("inner");
    let outside = place.beside("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("kept"), "x").unwrap();
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(plain(&inner))
        .arg(plain(&outside))
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let status = place.repo().status().unwrap();
    assert_eq!(status.links, [wpath("inner")]);
    assert!(status.changes.is_empty());
    fs::remove_dir(&inner).unwrap();
    fs::remove_dir(&junction).unwrap();
    assert!(Repo::open(&place.beside("outside")).is_err());
}

#[test]
fn texts_in_different_encodings_are_not_joined() {
    let body = "1\n2\n3\n4\n5\n6\n7\n8\n";
    let with = |first: &[u8], last: &[u8]| [first, b"\n", body.as_bytes(), last, b"\n"].concat();
    let korean: &[u8] = b"\xB0\xA1";
    let unknown: &[u8] = b"\xFF\x20";
    let cases: [(&[u8], &[u8], bool); 5] = [
        (korean, "가".as_bytes(), false),
        (korean, korean, true),
        ("가".as_bytes(), "나".as_bytes(), true),
        (unknown, korean, true),
        (b"\x00", b"x", false),
    ];
    for (index, (ours, theirs, is_joined)) in cases.into_iter().enumerate() {
        let place = Place::new("repo-encodings");
        place.write("f", with(b"a", b"b"));
        place.commit("base");
        place.repo().switch_to_new("b").unwrap();
        place.write("f", with(b"a", theirs));
        place.commit("b");
        place.repo().switch("main", false).unwrap();
        place.write("f", with(ours, b"b"));
        place.commit("main");
        let outcome = place.repo().merge("b", None).unwrap();
        let is_merged = matches!(outcome, MergeOutcome::Merged { .. });
        assert_eq!(is_merged, is_joined, "{index}");
        let last: &[u8] = if is_joined { theirs } else { b"b" };
        assert_eq!(
            fs::read(place.path("f")).unwrap(),
            with(ours, last),
            "{index}"
        );
    }
}

fn ignore_from(place: &Place, dir: &str, typed: &str) -> sourcemanager::Result<Vec<String>> {
    let repo = Repo::open(&place.path(dir)).unwrap();
    repo.ignore(&[typed]).map(|outcome| outcome.added)
}

#[test]
fn typed_paths_are_ignored_from_where_they_are_typed() {
    let place = Place::new("repo-ignore-paths");
    for name in [
        "sub/build/o",
        "build/o",
        "sub/[x]/!a",
        "sub/x/a",
        "#b",
        "sub/c.log",
    ] {
        place.write(name, "1");
    }

    let absolute = format!(r"{}\SUB\build\", plain(&place.root));
    let cases = [
        ("sub", r".\build\", "/sub/build/"),
        ("sub", "./build", "/sub/build"),
        ("sub", r"..\build\", "/build/"),
        ("sub", r"..\sub\..\#b", "/#b"),
        ("sub", r".\[x]\!a", r"/sub/\[x\]/!a"),
        ("sub", r".\*.log", "/sub/*.log"),
        ("", r".\build\", "/build/"),
        ("sub", &absolute, "/SUB/build/"),
        ("sub", "*.log", "*.log"),
        ("sub", "/build/", "/build/"),
        ("sub", r"build\", "build/"),
    ];
    for (dir, typed, rule) in cases {
        assert_eq!(ignore_from(&place, dir, typed).unwrap(), [rule], "{typed}");
        place.repo().undo(false).unwrap();
    }

    let rules = [
        (r".\[x]\!a", "+sub/[x]/!a"),
        (r"..\#b", "+#b"),
        (r".\build\", "+sub/build/o"),
    ];
    for (typed, hidden) in rules {
        let before = place.status();
        assert!(before.contains(&hidden.to_owned()), "{before:?}");
        ignore_from(&place, "sub", typed).unwrap();
        let mut expected = before.clone();
        expected.retain(|change| change != hidden);
        expected.push("+.smignore".to_owned());
        expected.sort();
        let mut status = place.status();
        status.sort();
        assert_eq!(status, expected, "{typed}");
        place.repo().undo(false).unwrap();
    }

    let before = place.picture();
    let outside = plain(&place.beside("other"));
    for typed in [
        ".",
        r".\",
        "..",
        r"..\sub\..",
        r"..\..\other",
        "Q:\\x",
        &outside,
    ] {
        let refused = ignore_from(&place, "sub", typed);
        let is_the_folder_here = matches!(typed, "." | r".\");
        assert_eq!(refused.is_ok(), is_the_folder_here, "{typed} {refused:?}");
        if is_the_folder_here {
            assert_eq!(refused.unwrap()[0].trim_end_matches('/'), "/sub");
            place.repo().undo(false).unwrap();
        }
    }

    assert_same(&place.picture(), &before, "refused");
}

fn make_large(place: &Place, name: &str, last: u8) {
    use std::io::{Seek, SeekFrom, Write};

    let mut file = fs::File::create(place.path(name)).unwrap();
    file.seek(SeekFrom::Start(100 * 1024 * 1024)).unwrap();
    file.write_all(&[last]).unwrap();
}

#[test]
fn a_large_file_already_in_the_record_does_not_stop() {
    let place = Place::new("repo-large-again");
    place.write("a", "1");
    place.commit("1");
    place.repo().create_branch("b", None).unwrap();
    make_large(&place, "big", 1);
    let recorded = || {
        let data = fs::read_dir(place.root.join(".sm/data")).unwrap();
        let lengths = data.map(|item| item.unwrap().metadata().unwrap().len());
        lengths.sum::<u64>()
    };
    let before = recorded();
    assert!(message_of(place.repo().switch("b", false)).contains("big"));
    assert!(message_of(place.try_commit("안 됨")).contains("big"));
    assert_eq!(recorded(), before);
    place.repo().switch("b", true).unwrap();
    place.repo().switch("main", false).unwrap();
    assert!(place.exists("big"));
    place.repo().switch("b", false).unwrap();
    place.repo().switch("main", false).unwrap();
    place.commit("보관했던 파일");
    fs::create_dir(place.path("sub")).unwrap();
    fs::rename(place.path("big"), place.path("sub/big")).unwrap();
    place.commit("옮김");

    make_large(&place, "other", 2);
    let before = recorded();
    let refused = message_of(place.try_commit("안 됨"));
    assert!(
        refused.contains("other") && !refused.contains("sub/big"),
        "{refused}"
    );
    assert_eq!(recorded(), before);
}

#[test]
fn a_switch_names_the_new_files_it_takes_away() {
    let place = Place::new("repo-taken-away");
    place.write("x", "1");
    place.commit("1");
    place.repo().create_branch("old", None).unwrap();
    place.write(".gitignore", ".env\n");
    place.commit("ignore");
    place.write(".env", "SECRET");
    place.write("y", "new");
    place.write("x", "edited");
    let outcome = place.repo().switch("old", false).unwrap();
    assert_eq!(outcome.shelved_new_files, [wpath("y")]);
    assert!(place.exists(".env") && !place.exists("y"));
    place.repo().create_branch("old2", None).unwrap();
    let outcome = place.repo().switch("old2", false).unwrap();
    assert_eq!(outcome.shelved_new_files, [wpath(".env")]);
    assert!(!place.exists(".env"));
    let outcome = place.repo().switch("old", false).unwrap();
    assert!(outcome.shelved_new_files.is_empty());
}

#[test]
fn changes_kept_on_the_merged_branch_are_counted() {
    let place = Place::new("repo-merge-shelf");
    place.write("a", "1");
    place.commit("1");
    place.repo().switch_to_new("t").unwrap();
    place.write("b", "b");
    place.commit("b");
    place.write("a", "shelved");
    place.write("c", "shelved");
    let id = place.state().branches[1].commit;
    place.repo().switch("main", false).unwrap();
    let count = |name: &str| place.repo().shelved_changes_of(name).unwrap();
    assert_eq!((count("t"), count("T"), count("main")), (2, 2, 0));
    assert_eq!((count("없음"), count(&id.to_string())), (0, 0));
    place.repo().merge("t", None).unwrap();
    assert_eq!(count("t"), 2);
}

#[test]
fn a_file_replaced_by_a_folder_shows_as_deleted() {
    let place = Place::new("repo-replaced");
    place.write("a", "file");
    place.write("k", "1");
    place.commit("1");
    place.delete("a");
    place.write("a/b", "in folder");
    place.write("a/c", "not yet");
    let options = CommitOptions {
        message: "일부만".into(),
        paths: vec![wpath("a/b")],
        ..CommitOptions::default()
    };
    let outcome = place.repo().commit(&options).unwrap();
    assert_eq!(describe(&outcome.changes), ["-a", "+a/b"]);
    assert_eq!(place.status(), ["+a/c"]);
    place.repo().undo(false).unwrap();
    assert_eq!(place.status(), ["-a", "+a/b", "+a/c"]);
}

#[test]
fn a_merge_stops_at_a_damaged_ancestor() {
    let place = Place::new("repo-damaged-base");
    let text = |a: &str, b: &str| format!("{a}\n1\n2\n3\n4\n5\n6\n7\n{b}\n");
    place.write("f", text("qwe", "zxc"));
    place.commit("base");
    place.repo().create_branch("other", None).unwrap();
    place.write("f", text("A", "zxc"));
    let on_main = place.commit("main 1");
    place.repo().switch("other", false).unwrap();
    place.write("f", text("qwe", "B"));
    let on_other = place.commit("other 1");
    place.repo().merge(&on_main.to_string(), None).unwrap();
    place.repo().switch("main", false).unwrap();
    place.repo().merge(&on_other.to_string(), None).unwrap();
    place.write("f", text("AA", "B"));
    place.commit("main 2");
    place.repo().switch("other", false).unwrap();
    place.write("f", text("A", "BB"));
    place.commit("other 2");

    let needle = text("qwe", "zxc");
    let data = place.root.join(".sm/data/000000.dat");
    let mut bytes = fs::read(&data).unwrap();
    let position = bytes
        .windows(needle.len())
        .position(|window| window == needle.as_bytes())
        .expect("short files are stored as they are");
    bytes[position] ^= 1;
    fs::write(&data, &bytes).unwrap();
    let before = place.picture();
    let refused = place.repo().merge("main", None).unwrap_err();
    assert_eq!(refused.kind, sourcemanager::ErrorKind::Damaged, "{refused}");
    assert_same(&place.picture(), &before, "refused");
}

fn edited_unseen(name: &str, size: usize) -> (Place, Vec<u8>) {
    let place = Place::new(&format!("unseen-{name}"));
    place.write("a", "a".repeat(size));
    place.write("b", "1");
    place.commit("1");
    place.repo().switch_to_new("b").unwrap();
    place.write("a", "b".repeat(size));
    place.commit("2");
    place.repo().switch("main", false).unwrap();
    match name {
        "undo" => {
            place.write("a", "c".repeat(size));
            place.repo().restore(&[wpath("a")], None).unwrap();
        }
        "redo" => {
            place.repo().restore(&[wpath("a")], Some("b")).unwrap();
            place.repo().undo(false).unwrap();
        }
        _ => {}
    }

    for _ in 0..2 {
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert!(place.status().is_empty());
    }

    edit_leaving_no_trace(&place.path("a"));
    assert!(place.status().is_empty(), "the edit must go unseen");
    let edited = fs::read(place.path("a")).unwrap();
    assert!(edited != "a".repeat(size).as_bytes());
    (place, edited)
}

#[test]
fn edits_that_leave_no_trace_are_seen_before_they_are_replaced() {
    type Command<'a> = (&'a str, usize, &'a dyn Fn(&Repo, bool) -> Result<()>);
    let commands: [Command; 6] = [
        ("switch", 10, &|repo, _| repo.switch("b", false).map(drop)),
        ("switch large", 5_000_000, &|repo, _| {
            repo.switch("b", false).map(drop)
        }),
        ("restore", 10, &|repo, _| {
            repo.restore(&[wpath("a")], Some("b")).map(drop)
        }),
        ("merge", 10, &|repo, _| repo.merge("b", None).map(drop)),
        ("undo", 10, &|repo, force| repo.undo(force).map(drop)),
        ("redo", 10, &|repo, force| repo.redo(force).map(drop)),
    ];
    for (name, size, run) in commands {
        let (place, edited) = edited_unseen(name, size);
        let before = place.picture();
        let refused = run(&place.repo(), false).unwrap_err().message;
        assert!(refused.contains("\n  a\n"), "{name}: {refused}");
        assert!(refused.contains("다시 실행하면"), "{name}: {refused}");
        assert_same(&place.picture(), &before, name);
        assert!(place.repo().status().unwrap().interrupted.is_none());
        if name == "merge" {
            let refused = run(&place.repo(), false).unwrap_err().message;
            assert!(refused.contains("저장하지 않은 변경"), "{refused}");
            assert_eq!(place.status(), ["*a"]);
            continue;
        }

        if matches!(name, "undo" | "redo") {
            let refused = run(&place.repo(), false).unwrap_err().message;
            assert!(refused.contains("--force"), "{name}: {refused}");
        }

        run(&place.repo(), true).unwrap();
        assert!(fs::read(place.path("a")).unwrap() != edited, "{name}");
        match name {
            "undo" => drop(place.repo().redo(false).unwrap()),
            _ => drop(place.repo().undo(false).unwrap()),
        }

        assert!(fs::read(place.path("a")).unwrap() == edited, "{name}");
        place.assert_sound();
    }
}

#[test]
fn a_refused_undo_tells_how_to_get_the_content_back() {
    let place = Place::new("way-back");
    place.write("a", "1");
    place.commit("1");
    place.write("a", "2");
    place.repo().restore(&[wpath("a")], None).unwrap();
    place.write("a", "mine");
    let refused = place.repo().undo(false).unwrap_err().message;
    assert!(refused.contains("`sm undo --force`"), "{refused}");
    assert!(refused.contains("`sm redo`로 되찾을"), "{refused}");
    place.repo().undo(true).unwrap();
    assert_eq!(place.read("a"), "2");
    place.repo().redo(false).unwrap();
    assert_eq!(place.read("a"), "mine");
    place.repo().undo(false).unwrap();
    place.write("a", "mine too");
    let refused = place.repo().redo(false).unwrap_err().message;
    assert!(refused.contains("`sm redo --force`"), "{refused}");
    assert!(refused.contains("`sm undo`로 되찾을"), "{refused}");
    place.repo().redo(true).unwrap();
    place.repo().undo(false).unwrap();
    assert_eq!(place.read("a"), "mine too");
}
