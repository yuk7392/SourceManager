mod cli_support;

use std::fs;

use cli_support::repo_support::{Dice, assert_same};
use cli_support::{Project, has};

#[test]
fn without_a_project_only_general_commands_work() {
    let project = Project::empty("cli-none");
    assert_eq!(project.ok(&["--version"]).lines().next(), Some("sm 0.1.0"));
    let help = project.ok(&["help"]);
    assert_eq!(help, project.ok::<&str>(&[]));
    assert_eq!(help, project.ok(&["--help"]));
    has(&help, &["status", "commit", "sm init", "sm help commit"]);
    for command in ["status", "log", "diff", "branch", "verify", "undo"] {
        let said = project.stopped(&[command]);
        has(&said, &["프로젝트가 아닙니다", "`sm init`"]);
    }

    assert!(!project.root.join(".sm").exists());
}

#[test]
fn every_command_has_help() {
    let project = Project::empty("cli-help");
    let names = [
        "init", "status", "commit", "diff", "undo", "redo", "log", "show", "restore", "branch",
        "switch", "merge", "resolve", "ignore", "backup", "clone", "verify", "update", "help",
    ];
    let help = project.ok(&["help"]);
    for name in names {
        assert!(
            help.lines()
                .any(|line| line.starts_with(&format!("  {name} "))),
            "{name}"
        );
        let said = project.ok(&["help", name]);
        has(&said, &["쓰는 법", &format!("  sm {name}")]);
        assert_eq!(said, project.ok(&[name, "--help"]));
        assert_eq!(said, project.ok(&[name, "-h"]));
    }

    has(&project.misused(&["help", "comit"]), &["sm commit"]);
}

#[test]
fn mistakes_end_with_two_and_a_suggestion() {
    let project = Project::new("cli-mistakes");
    let cases: &[(&[&str], &[&str])] = &[
        (&["comit"], &["comit", "sm commit", "sm help"]),
        (&["add", "."], &["sm commit"]),
        (&["checkout", "main"], &["sm switch"]),
        (&["없는명령"], &["없는명령", "sm help"]),
        (
            &["status", "--jsno"],
            &["--json", "쓰는 법: sm status [--json]"],
        ),
        (&["status", "x"], &["너무 많이", "x"]),
        (&["commit"], &["설명이 빠졌습니다", "쓰는 법: sm commit -m"]),
        (&["commit", "-m"], &["빠졌습니다"]),
        (&["commit", "-m", " "], &["비어"]),
        (&["commit", "-m", "a", "-m", "b"], &["두 번"]),
        (&["log", "-20"], &["-n 20"]),
        (&["log", "-n", "x"], &["sm log -n 20"]),
        (&["log", "-n", "0"], &["1 이상"]),
        (&["log", "a", "b"], &["-- 뒤에"]),
        (&["restore"], &["sm restore ."]),
        (
            &["branch", "나쁜 이름"],
            &["브랜치 이름으로 쓸 수 없습니다"],
        ),
        (&["branch", "-d", "a", "-D", "b"], &["-d와 -D"]),
        (&["switch"], &["브랜치를 적으세요"]),
        (&["merge"], &["브랜치를 적으세요"]),
        (&["resolve"], &["파일을 적으세요"]),
        (&["resolve", "a", "--ours", "--theirs"], &["함께"]),
        (&["ignore"], &["적으세요"]),
        (&["backup"], &["sm backup E:\\backup"]),
        (&["clone", "a"], &["차례로"]),
    ];
    for (typed, wanted) in cases {
        has(&project.misused(typed), wanted);
    }

    assert!(project.status().is_empty());
    has(
        &project.ok(&["undo", "--list"]),
        &["취소할 수 있는 명령이 없습니다"],
    );
}

#[test]
fn init_starts_once_and_says_where() {
    let project = Project::empty("cli-init");
    let said = project.ok(&["init"]);
    has(
        &said,
        &[&project.root_text().to_string_lossy(), "sm commit"],
    );
    has(&project.stopped(&["init"]), &["이미", "`sm status`"]);
    let inner = project.root.join("inner");
    fs::create_dir(&inner).unwrap();
    let said = project.run_in(&inner, &["init"]);
    assert_eq!(said.code, 0);
    has(&said.out, &["다른 프로젝트의 안"]);
    assert!(inner.join(".sm").is_dir());
}

#[test]
fn status_lists_what_would_be_saved() {
    let project = Project::new("cli-status");
    has(
        &project.ok(&["status"]),
        &["main", "아직 commit이 없습니다"],
    );
    project.write("a.txt", "1\n");
    project.write("지울 것.txt", "2\n");
    has(
        &project.ok(&["status"]),
        &["2개", "  새 파일  a.txt", "  새 파일  \"지울 것.txt\""],
    );
    project.ok(&["commit", "-m", "first"]);
    has(
        &project.ok(&["status"]),
        &["저장하지 않은 변경이 없습니다."],
    );
    project.write("a.txt", "1 and more\n");
    project.delete("지울 것.txt");
    has(
        &project.ok(&["status"]),
        &["  고침     a.txt", "  지움     \"지울 것.txt\""],
    );
}

#[test]
fn commit_saves_everything_or_only_the_named() {
    let project = Project::new("cli-commit");
    project.write("a.txt", "1\n");
    project.write("b.txt", "1\n");
    let (before, said) = project.undoes_and_redoes(&["commit", "-m", "첫 저장"]);
    has(
        &said,
        &["저장했습니다: ", "main", "파일 2개 (새 파일 2)", "sm undo"],
    );
    assert_same(
        &cli_support::repo_support::Picture {
            files: before.files.clone(),
            state: project.state(),
        },
        &project.picture(),
        "files stay as they are",
    );
    has(
        &project.stopped(&["commit", "-m", "x"]),
        &["바뀐 것이 없어"],
    );

    project.write("a.txt", "2\n");
    project.write("b.txt", "2\n");
    project.undoes_and_redoes(&["commit", "-m", "only a", "a.txt"]);
    assert_eq!(project.status(), ["*b.txt"]);
    let said = project.stopped(&["commit", "-m", "두", "낱말"]);
    has(&said, &["낱말", "-m \"첫 저장\""]);
    project.ok(&["undo"]);
    assert_eq!(project.status(), ["*a.txt", "*b.txt"]);
}

#[test]
fn large_files_are_saved_only_on_request() {
    let project = Project::new("cli-large");
    let large = fs::File::create(project.path("내 model.bin")).unwrap();
    large.set_len(100 * 1024 * 1024).unwrap();
    drop(large);
    project.write("a.txt", "1\n");
    let said = project.stopped(&["commit", "-m", "x"]);
    has(
        &said,
        &[
            "\"내 model.bin\"",
            "sm ignore \"/내 model.bin\"",
            "sm commit -m \"설명\" --include-large",
        ],
    );
    assert_eq!(project.status().len(), 2);
    project.ok(&["ignore", "/내 model.bin"]);
    project.ok(&["commit", "-m", "x"]);
    project.ok(&["undo"]);
    project.ok(&["undo"]);
    project.ok(&["commit", "-m", "x", "--include-large"]);
    assert!(project.status().is_empty());
}

#[test]
fn a_large_file_that_cannot_be_read_counts_as_new() {
    use std::os::windows::fs::OpenOptionsExt;

    let project = Project::with_commit("cli-large-locked");
    let mut options = fs::OpenOptions::new();
    options
        .create(true)
        .truncate(true)
        .write(true)
        .share_mode(0);
    let held = options.open(project.path("model.bin")).unwrap();
    held.set_len(100 * 1024 * 1024).unwrap();
    for typed in [
        &["commit", "-m", "x"][..],
        &["commit", "-m", "x", "model.bin"],
    ] {
        has(
            &project.stopped(typed),
            &["100MB 이상인 새 파일", "model.bin", "--include-large"],
        );
    }

    drop(held);
    assert_eq!(project.status(), ["+model.bin"]);
}

#[test]
fn diff_and_show_tell_lines_sizes_and_encodings() {
    let project = Project::with_commit("cli-diff");
    has(&project.ok(&["diff"]), &["저장하지 않은 변경이 없습니다."]);
    project.write("a.txt", "one\n2nd\nthree");
    project.write("b.bin", [0u8; 2048]);
    project.write("cp949.txt", [0xB0, 0xA1, 0xB3, 0xAA, b'\n']);
    let said = project.ok(&["diff"]);
    has(
        &said,
        &[
            "고침     a.txt\n@@ -1,3 +1,3 @@\n",
            "   2      -two\n",
            "        2 +2nd\n",
            "(파일 끝에 줄바꿈 없음)",
            "이진 파일입니다 (2.0KB)",
            "+가나\n",
        ],
    );
    project.ok(&["commit", "-m", "second\n\nmore"]);
    project.write("b.bin", [0u8; 1024]);
    project.write("cp949.txt", "가나\n");
    let said = project.ok(&["diff"]);
    has(
        &said,
        &[
            "이진 파일이 다릅니다 (2.0KB → 1.0KB)",
            "글자 인코딩이 바뀌었습니다: CP949 → UTF-8",
        ],
    );
    let said = project.ok(&["diff", "HEAD~1", "HEAD", "--", "a.txt"]);
    has(&said, &["+2nd"]);
    assert!(!said.contains("b.bin"), "{said}");
    has(
        &project.ok(&["show"]),
        &["second\n    \n    more\n", "+2nd", "b.bin"],
    );
    has(&project.ok(&["show", "HEAD~1"]), &["first", "+one"]);
    has(&project.stopped(&["show", "HEAD~5"]), &["HEAD~5"]);
    has(&project.stopped(&["diff", "a.txt"]), &["sm diff -- a.txt"]);
    has(&project.stopped(&["diff", "--", "none"]), &["  none"]);
}

#[test]
fn files_over_the_limit_are_compared_by_size() {
    let project = Project::new("cli-diff-large");
    let mut content = vec![b'a'; 16 * 1024 * 1024 + 1];
    project.write("big.txt", &content);
    project.ok(&["commit", "-m", "big"]);
    content.push(b'b');
    project.write("big.txt", &content);
    has(&project.ok(&["diff"]), &["16MB보다 큰 파일", "16.0MB"]);
}

#[test]
fn log_follows_commits_and_files() {
    let project = Project::new("cli-log");
    has(&project.ok(&["log"]), &["아직 commit이 없습니다."]);
    project.write("a.txt", "1\n");
    project.ok(&["commit", "-m", "하나"]);
    project.write("b.txt", "1\n");
    project.ok(&["commit", "-m", "둘\n\n자세히"]);
    let said = project.ok(&["log"]);
    let lines: Vec<&str> = said.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].ends_with("  (HEAD, main)  둘"), "{said}");
    assert!(lines[1].ends_with("  하나"), "{said}");
    for typed in [["log", "-n", "1"], ["log", "--", "b.txt"]] {
        assert_eq!(project.ok(&typed).lines().collect::<Vec<_>>(), lines[..1]);
    }

    let number = &lines[1][..8];
    for typed in [["log", "HEAD~1"], ["log", number], ["log", "-n9"]] {
        assert!(project.ok(&typed).contains("하나"));
    }

    assert_eq!(project.ok(&["log", number]).lines().count(), 1);
    has(
        &project.ok(&["log", "--", "none"]),
        &["바꾼 commit이 없습니다"],
    );
    has(&project.stopped(&["log", "none"]), &["none", "`sm branch`"]);
    has(&project.stopped(&["log", "a.txt"]), &["sm log -- a.txt"]);
}

#[test]
fn files_ignored_on_the_other_branch_stay() {
    let project = Project::with_commit("cli-switch-rules");
    project.ok(&["switch", "-c", "other"]);
    project.write("sub/deep/data.saved", "saved\n");
    project.ok(&["commit", "-m", "saved"]);
    project.write(".gitignore", "*.log\n/build/\n");
    project.write("sub/.GITIGNORE", "*.tmp\n!keep.log\n");
    project.write("sub/.smignore", "!keep.tmp\n");
    project.write("sub/deep/.smignore", "data*\n");
    project.write("away/.gitignore", "*\n");
    project.ok(&["commit", "-m", "rules"]);
    project.ok(&["switch", "main"]);
    let left = [
        "a.log",
        "build/x/out.txt",
        "new/b.log",
        "sub/c.tmp",
        "sub/deep/data.new",
        "sub/deep/more/data",
    ];
    let taken = [
        "a.tmp",
        "deep/data",
        "sub/data",
        "sub/deep/data.saved",
        "sub/deep/keep.log",
        "sub/keep.log",
        "sub/keep.tmp",
    ];
    for path in left.iter().chain(&taken) {
        project.write(path, "mine\n");
    }

    project.ok(&["switch", "other"]);
    for path in left {
        assert_eq!(project.read(path), "mine\n", "{path}");
    }

    for path in taken {
        let is_saved = path == "sub/deep/data.saved";
        assert_eq!(project.path(path).exists(), is_saved, "{path}");
    }

    assert_eq!(project.read("sub/deep/data.saved"), "saved\n");
    project.ok(&["switch", "main"]);
    for path in left.iter().chain(&taken) {
        assert_eq!(project.read(path), "mine\n", "{path}");
    }
}

#[test]
fn restore_brings_back_and_can_be_undone() {
    let project = Project::with_commit("cli-restore");
    project.write("a.txt", "second\n");
    project.ok(&["commit", "-m", "second"]);
    project.write("a.txt", "not saved\n");
    let (_, said) = project.undoes_and_redoes(&["restore", "a.txt"]);
    has(&said, &["파일 1개", "a.txt", "sm undo"]);
    assert_eq!(project.read("a.txt"), "second\n");
    project.undoes_and_redoes(&["restore", "a.txt", "--from", "HEAD~1"]);
    assert_eq!(project.read("a.txt"), "one\ntwo\nthree\n");
    project.delete("a.txt");
    project.undoes_and_redoes(&["restore", "."]);
    assert_eq!(project.read("a.txt"), "second\n");
    has(
        &project.ok(&["restore", "a.txt"]),
        &["바뀐 파일이 없습니다"],
    );
    project.write("new.txt", "new\n");
    has(
        &project.stopped(&["restore", "new.txt"]),
        &["new.txt", "되돌릴 내용이 없습니다"],
    );
    has(
        &project.stopped(&["restore", "a.txt", "--from", "none"]),
        &["none"],
    );
}

#[test]
fn branches_are_made_listed_and_deleted() {
    let project = Project::new("cli-branch");
    has(
        &project.stopped(&["branch", "early"]),
        &["아직 commit이 없습니다"],
    );
    project.write("a.txt", "1\n");
    project.ok(&["commit", "-m", "first"]);
    let (_, said) = project.undoes_and_redoes(&["branch", "작업"]);
    has(&said, &["작업", "sm switch 작업"]);
    has(&project.stopped(&["branch", "작업"]), &["이미 있는"]);
    let said = project.ok(&["branch"]);
    has(&said, &["* main", "  작업", "first"]);
    project.undoes_and_redoes(&["branch", "-d", "작업"]);

    project.ok(&["switch", "-c", "other"]);
    project.write("a.txt", "2\n");
    project.ok(&["commit", "-m", "second"]);
    project.write("a.txt", "not saved\n");
    project.ok(&["switch", "main"]);
    has(&project.ok(&["branch"]), &["[보관된 변경 1개]"]);
    has(
        &project.stopped(&["branch", "-d", "main"]),
        &["`sm switch <브랜치>`"],
    );
    let said = project.stopped(&["branch", "-d", "other"]);
    has(
        &said,
        &["commit 1개", "보관된 변경 1개", "sm branch -D other"],
    );
    project.undoes_and_redoes(&["branch", "-D", "other"]);
    project.ok(&["undo"]);
    project.ok(&["switch", "other"]);
    assert_eq!(project.read("a.txt"), "not saved\n");
}

#[test]
fn switching_shelves_and_brings_back() {
    let project = Project::with_commit("cli-switch");
    project.ok(&["branch", "other"]);
    project.write("a.txt", "not saved\n");
    project.write("new.txt", "new\n");
    let (before, said) = project.undoes_and_redoes(&["switch", "other"]);
    has(
        &said,
        &[
            "저장하지 않은 변경 2개를 main 브랜치에 보관",
            "지금 폴더에는 없는 새 파일 1개\n  new.txt\n",
        ],
    );
    assert_eq!(project.read("a.txt"), "one\ntwo\nthree\n");
    assert!(!project.exists("new.txt"));
    has(
        &project.ok(&["switch", "main"]),
        &["보관했던 변경 2개를 되살렸습니다"],
    );
    assert_same(&project.picture(), &before, "back again");
    has(&project.stopped(&["switch", "main"]), &["이미 main"]);
    has(
        &project.stopped(&["switch", "none"]),
        &["none", "sm switch -c none"],
    );

    let (_, said) = project.undoes_and_redoes(&["switch", "-c", "fresh"]);
    has(&said, &["fresh", "따라왔습니다"]);
    assert_eq!(project.read("new.txt"), "new\n");
    has(&project.stopped(&["switch", "-c", "main"]), &["이미 있는"]);
}

#[test]
fn merges_finish_alone_when_nothing_conflicts() {
    let project = Project::with_commit("cli-merge");
    project.ok(&["switch", "-c", "side"]);
    project.write("b.txt", "side\n");
    project.ok(&["commit", "-m", "side"]);
    project.ok(&["switch", "main"]);
    let (_, said) = project.undoes_and_redoes(&["merge", "side"]);
    has(&said, &["side의 내용을 합쳤습니다", "b.txt", "sm undo"]);
    has(&project.ok(&["merge", "side"]), &["이미 모두"]);
    project.ok(&["undo"]);
    project.write("c.txt", "main\n");
    has(
        &project.stopped(&["merge", "side"]),
        &["c.txt", "sm commit"],
    );
    project.ok(&["commit", "-m", "main"]);
    let (_, said) = project.undoes_and_redoes(&["merge", "side"]);
    has(&said, &["합치고 저장했습니다"]);
    has(&project.ok(&["show"]), &["병합한 commit: "]);
    has(&project.stopped(&["merge", "none"]), &["none"]);
}

fn conflicted(name: &str) -> Project {
    let project = Project::with_commit(name);
    project.ok(&["switch", "-c", "side"]);
    project.write("a.txt", "one\nside\nthree\n");
    project.write("b.txt", "side\n");
    project.ok(&["commit", "-m", "side"]);
    project.ok(&["switch", "main"]);
    project.write("a.txt", "one\nmain\nthree\n");
    project.ok(&["commit", "-m", "main"]);
    project
}

#[test]
fn conflicts_are_explained_until_the_merge_ends() {
    let project = conflicted("cli-conflict");
    let (_, said) = project.undoes_and_redoes(&["merge", "side"]);
    has(
        &said,
        &[
            "  충돌     a.txt",
            "sm resolve a.txt\n",
            "sm resolve a.txt --ours",
            "sm resolve a.txt --theirs",
            "sm commit -m \"설명\"",
            "병합을 그만두려면:  sm undo",
        ],
    );
    assert_eq!(
        project.ok(&["status"]).matches("sm resolve a.txt").count(),
        3
    );
    has(&project.read("a.txt"), &["<<<<<<< main", ">>>>>>> side"]);
    has(
        &project.stopped(&["commit", "-m", "x"]),
        &["a.txt", "sm resolve"],
    );
    has(
        &project.stopped(&["resolve", "a.txt"]),
        &["충돌 표시가 남아"],
    );
    has(&project.stopped(&["resolve", "b.txt"]), &["b.txt"]);
    has(&project.stopped(&["switch", "side"]), &["병합하는 중"]);
    let (_, said) = project.undoes_and_redoes(&["resolve", "a.txt", "--theirs"]);
    has(&said, &["모두 해결했습니다", "sm commit"]);
    assert_eq!(project.read("a.txt"), "one\nside\nthree\n");
    has(
        &project.ok(&["status"]),
        &["  해결됨   a.txt", "(2번 실행):  sm undo"],
    );
    let (_, said) = project.undoes_and_redoes(&["commit", "-m", "합침"]);
    has(&said, &["병합을 끝내고 저장했습니다"]);
    has(&project.stopped(&["resolve", "a.txt"]), &["병합하는 중이"]);
}

#[test]
fn conflicts_can_be_resolved_by_hand_or_with_ours() {
    let project = conflicted("cli-resolve");
    assert_eq!(project.run(&["merge", "side"]).code, 1);
    project.write("a.txt", "one\nboth\nthree\n");
    project.undoes_and_redoes(&["resolve", "a.txt"]);
    assert_eq!(project.read("a.txt"), "one\nboth\nthree\n");
    project.ok(&["undo"]);
    project.undoes_and_redoes(&["resolve", ".", "--ours"]);
    assert_eq!(project.read("a.txt"), "one\nmain\nthree\n");
    project.ok(&["commit", "-m", "합침"]);
    assert!(project.status().is_empty());
}

#[test]
fn ignore_adds_rules_and_tells_what_stays() {
    let project = Project::with_commit("cli-ignore");
    project.write("run.log", "1\n");
    let (_, said) = project.undoes_and_redoes(&["ignore", "*.log", "a.txt"]);
    has(&said, &["  *.log", "계속 저장되는 파일 1개\n  a.txt"]);
    assert_eq!(project.read(".smignore"), "*.log\na.txt\n");
    assert_eq!(project.status(), ["+.smignore"]);
    has(&project.ok(&["ignore", "*.log"]), &["이미 있는 규칙"]);
    let inside = project.root.join("inside");
    fs::create_dir(&inside).unwrap();
    let said = project.run_in(&inside, &["ignore", "data/x.bin"]);
    has(&said.out, &["프로젝트 폴더를 기준으로"]);
}

#[test]
fn undo_goes_back_step_by_step_and_stops_at_edits() {
    let project = Project::new("cli-undo");
    has(&project.stopped(&["undo"]), &["취소할 명령이 없습니다"]);
    has(&project.stopped(&["redo"]), &["되살릴 명령이 없습니다"]);
    project.write("a.txt", "1\n");
    project.ok(&["commit", "-m", "하나"]);
    project.write("a.txt", "2\n");
    project.ok(&["restore", "a.txt"]);
    let said = project.ok(&["undo", "--list"]);
    let commands: Vec<&str> = said
        .lines()
        .filter_map(|line| line.split_once("  sm "))
        .map(|(_, command)| command)
        .collect();
    assert_eq!(commands, ["restore (a.txt)", "commit (하나)"]);

    project.write("a.txt", "3\n");
    let said = project.stopped(&["undo"]);
    has(&said, &["  a.txt\n", "`sm undo --force`"]);
    assert_eq!(project.read("a.txt"), "3\n");
    has(&project.ok(&["undo", "--force"]), &["sm restore (a.txt)"]);
    assert_eq!(project.read("a.txt"), "2\n");
    has(&project.ok(&["undo", "--list"]), &["sm redo로 되살릴"]);
    project.ok(&["redo"]);
    assert_eq!(project.read("a.txt"), "3\n");
}

#[test]
fn backup_and_clone_carry_everything_saved() {
    let project = Project::with_commit("cli-backup");
    project.write("한글 이름.txt", "둘\n");
    project.ok(&["commit", "-m", "second"]);
    let usb = project.beside_text("내 usb");
    let said = project.ok(&["backup", &usb]);
    has(
        &said,
        &[
            "백업했습니다",
            "모두 복사",
            &format!("sm clone \"{usb}\\project\" <새 폴더>"),
        ],
    );
    has(&project.ok(&["backup", &usb]), &["새로 늘어난 기록은 없"]);
    project.write("a.txt", "not saved\n");
    has(
        &project.ok(&["backup", &usb]),
        &["변경 1개는 사본에 없습니다"],
    );
    has(
        &project.stopped(&["backup", "inside"]),
        &["프로젝트 폴더 안에는"],
    );

    let copy = format!("{usb}\\project");
    let target = project.beside_text("되살림");
    has(
        &project.ok(&["clone", &copy, &target]),
        &["파일 2개", "main"],
    );
    let cloned = project.beside("되살림");
    let status = project.run_in(&cloned, &["status"]);
    has(&status.out, &["저장하지 않은 변경이 없습니다."]);
    let log = project.run_in(&cloned, &["log"]);
    assert_eq!(log.out, project.ok(&["log"]));
    has(
        &project.stopped(&["clone", &copy, &target]),
        &["비어 있어야"],
    );
    let nowhere = project.beside_text("nowhere");
    project.stopped(&["clone", &nowhere, &project.beside_text("x")]);
    assert!(!project.beside("x").exists());
}

#[test]
fn verify_names_the_damaged_commit() {
    let project = Project::new("cli-verify");
    let mut dice = Dice::new(7);
    let noise: Vec<u8> = (0..5000).map(|_| dice.next() as u8).collect();
    project.write("a.bin", noise);
    project.ok(&["commit", "-m", "다칠 것"]);
    has(&project.ok(&["verify"]), &["온전합니다", "commit 1개"]);
    let data = project.root.join(".sm").join("data");
    let file = fs::read_dir(&data).unwrap().next().unwrap().unwrap().path();
    let mut bytes = fs::read(&file).unwrap();
    for at in (1500..bytes.len() / 2).step_by(5) {
        bytes[at] ^= 0x55;
    }

    fs::write(&file, bytes).unwrap();
    let said = project.run(&["verify"]);
    assert_eq!((said.code, said.err.as_str()), (1, ""), "{}", said.out);
    has(
        &said.out,
        &[
            "손상되었습니다",
            "영향받은 commit과 파일",
            "다칠 것\n    a.bin",
        ],
    );
}

#[test]
fn update_reports_a_failed_connection() {
    let project = Project::empty("cli-update-offline");
    if cfg!(feature = "failpoints") {
        let said = project.stopped(&["update", "--check"]);
        has(&said, &["쓰던 프로그램은 그대로입니다"]);
    }
}

#[test]
fn a_merge_tells_what_stays_on_the_other_branch() {
    let project = Project::with_commit("cli-merge-kept");
    project.ok(&["switch", "-c", "other"]);
    project.write("b.txt", "saved\n");
    project.ok(&["commit", "-m", "second"]);
    project.write("b.txt", "not saved\n");
    project.ok(&["switch", "main"]);
    let kept = "other 브랜치에 보관된, 저장하지 않은 변경 1개는 합치지 않았습니다.";
    has(&project.ok(&["merge", "other"]), &[kept, "sm switch other"]);
    has(&project.ok(&["merge", "other"]), &["이미 모두", kept]);
    project.ok(&["switch", "other"]);
    project.ok(&["switch", "main"]);
    project.ok(&["branch", "quiet"]);
    let said = project.ok(&["merge", "quiet"]);
    assert!(!said.contains("보관된"), "{said}");
}

#[test]
fn the_status_warns_while_another_command_runs() {
    let project = Project::with_commit("cli-running");
    let warning = "다른 sm 명령이 실행 중입니다";
    let field = |is_running| format!("\"is_another_command_running\":{is_running}}}\n");
    let repo = project.repo();
    let running = repo.begin().unwrap();
    has(&project.ok(&["status"]), &[warning]);
    has(&project.ok(&["status", "--json"]), &[&field(true)]);
    drop(running);
    assert!(!project.ok(&["status"]).contains(warning));
    has(&project.ok(&["status", "--json"]), &[&field(false)]);
}

#[test]
fn the_list_of_commands_is_in_the_order_of_use() {
    let project = Project::empty("cli-help-order");
    let said = project.ok(&["help"]);
    let history = said.split("기록을 보고 되돌리기").nth(1).unwrap();
    let history = history.split("브랜치\n").next().unwrap();
    for name in ["log", "show", "restore", "undo", "redo"] {
        has(history, &[&format!("\n  {name} ")]);
    }

    has(&said, &["sm --version"]);
    for name in ["log", "diff", "show"] {
        let said = project.ok(&["help", name]);
        has(said.split("옵션").next().unwrap(), &["[--json]"]);
    }
}

#[test]
fn forced_undo_tells_how_to_get_the_content_back() {
    let project = Project::with_commit("cli-forced");
    project.write("a.txt", "2\n");
    project.ok(&["restore", "a.txt"]);
    project.write("a.txt", "3\n");
    project.stopped(&["undo"]);
    let said = project.ok(&["undo", "--force"]);
    has(
        &said,
        &["다른 명령으로 무언가를 바꾸기 전까지 sm redo로 되찾을 수 있습니다"],
    );
    has(
        &project.ok(&["help", "undo"]),
        &["다른 명령으로 무언가를 바꾸기 전까지"],
    );
}

#[test]
fn an_encoding_change_is_told_only_when_there_is_one() {
    let project = Project::new("cli-encoding-note");
    project.write("cp949.txt", "plain\n");
    project.write("empty.txt", "");
    project.write("bom.txt", "plain\n");
    project.ok(&["commit", "-m", "first"]);
    project.write("cp949.txt", b"plain\n\xB0\xA1\n");
    project.write("empty.txt", b"\xB0\xA1\n");
    let said = project.ok(&["diff"]);
    assert!(!said.contains("인코딩이 바뀌었습니다"), "{said}");
    project.write("bom.txt", "\u{FEFF}plain\n");
    has(
        &project.ok(&["diff", "--", "bom.txt"]),
        &["UTF-8 → UTF-8 (BOM 있음)"],
    );
}

#[test]
fn a_backup_tells_which_files_it_could_not_read() {
    use std::os::windows::fs::OpenOptionsExt;

    let project = Project::with_commit("cli-locked-backup");
    let copies = Project::empty("cli-locked-backup-copies");
    let copies = copies.root.to_str().unwrap();
    project.write("a.txt", "one\ntwo\nTHREE\n");
    let mut options = fs::OpenOptions::new();
    let held = options.read(true).share_mode(0).open(project.path("a.txt"));
    let said = project.ok(&["backup", copies]);
    has(&said, &["읽을 수 없는 파일 1개", "  a.txt: "]);
    drop(held);
    let said = project.ok(&["backup", copies]);
    has(&said, &["저장하지 않은 변경 1개는 사본에 없습니다."]);
    assert!(!said.contains("읽을 수 없는"), "{said}");
}

#[test]
fn a_locked_file_is_named_once() {
    use std::os::windows::fs::OpenOptionsExt;

    let project = Project::with_commit("cli-locked-diff");
    project.write("b.txt", "new\n");
    let mut options = fs::OpenOptions::new();
    let _held = options.read(true).share_mode(0).open(project.path("b.txt"));
    let said = project.ok(&["diff"]);
    has(
        &said,
        &["새 파일  b.txt\n  읽을 수 없습니다: 다른 프로그램"],
    );
    assert!(!said.contains(":\\"), "{said}");
}
