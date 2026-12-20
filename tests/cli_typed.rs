mod cli_support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use cli_support::{Project, has};
use sourcemanager::win::show_path;

#[test]
fn an_empty_path_is_a_mistake_and_changes_nothing() {
    let project = Project::with_commit("cli-empty-path");
    project.write("a.txt", "not saved\n");
    project.write("b.txt", "new\n");
    let before = project.picture();
    for typed in [
        ["restore", ""].as_slice(),
        &["restore", "\""],
        &["restore", "a.txt", ""],
        &["commit", "-m", "x", ""],
        &["diff", "--", ""],
        &["log", "--", ""],
        &["resolve", ""],
    ] {
        has(&project.misused(typed), &["빈 경로", "."]);
        assert!(project.picture() == before, "{typed:?}");
    }

    let copy = project.beside_text("usb");
    for typed in [
        ["backup", ""].as_slice(),
        &["clone", "", &copy],
        &["clone", &copy, ""],
    ] {
        has(&project.misused(typed), &["적으세요"]);
    }

    assert!(project.picture() == before);
    assert!(!project.beside("usb").exists());
    project.ok(&["restore", "."]);
    assert_eq!(project.status(), ["+b.txt"]);
}

#[test]
fn shown_commands_name_exactly_what_was_typed() {
    let project = Project::with_commit("cli-pasted");
    let large = fs::File::create(project.path("$내 model.bin")).unwrap();
    large.set_len(100 * 1024 * 1024).unwrap();
    drop(large);
    project.write("b.txt", "1\n");
    let said = project.stopped(&["commit", "-m", "x", "$내 model.bin", "b.txt"]);
    has(
        &said,
        &[
            "sm ignore '/$내 model.bin'\n",
            "sm commit -m \"설명\" --include-large '$내 model.bin' b.txt\n",
            "취소해도 .sm 폴더의 용량은 줄지 않습니다",
        ],
    );
    has(
        &project.stopped(&["commit", "-m", "x"]),
        &["sm commit -m \"설명\" --include-large\n"],
    );
    let said = project.ok(&["branch", "수정(1)"]);
    has(&said, &["sm switch \"수정(1)\""]);
    has(
        &project.stopped(&["switch", "수정(1)"]),
        &["sm switch \"수정(1)\" --include-large\n"],
    );
    project.delete("$내 model.bin");
    project.ok(&["switch", "-c", "고침(2)"]);
    project.ok(&["commit", "-m", "second"]);
    project.ok(&["switch", "main"]);
    has(
        &project.stopped(&["branch", "-d", "고침(2)"]),
        &["sm branch -D \"고침(2)\""],
    );
    has(
        &project.stopped(&["switch", "새(2)"]),
        &["sm switch -c \"새(2)\""],
    );

    project.write("내 문서.txt", "1\n");
    has(
        &project.stopped(&["diff", "HEAD", "내 문서.txt"]),
        &["sm diff HEAD -- \"내 문서.txt\"\n"],
    );
}

#[test]
fn ignore_takes_names_as_they_are_typed() {
    let project = Project::with_commit("cli-ignore-typed");
    project.write("build dir/x.o", "1\n");
    project.write("sub/build dir.txt", "1\n");
    project.write("보고서[1].txt", "1\n");
    project.write("보고서1.txt", "1\n");
    project.write("sub/[초안].txt", "1\n");
    project.ok(&["ignore", "build dir\"", "보고서[1].txt", "sub\\[초안].txt"]);
    assert_eq!(
        project.read(".smignore"),
        "build dir/\n보고서\\[1\\].txt\nsub/\\[초안\\].txt\n"
    );
    assert_eq!(
        project.status(),
        ["+.smignore", "+sub/build dir.txt", "+보고서1.txt"]
    );
    project.ok(&["ignore", "보고서[0-9].txt"]);
    assert_eq!(project.status(), ["+.smignore", "+sub/build dir.txt"]);
}

#[test]
fn an_unfinished_start_can_be_started_again() {
    for leftovers in [
        [].as_slice(),
        &["lock"],
        &["tmp/format", "head.a", "data/0"],
    ] {
        let project = Project::empty("cli-init-again");
        let store = project.root.join(".sm");
        fs::create_dir(&store).unwrap();
        for name in leftovers {
            let path = store.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }

        let said = project.ok(&["init"]);
        assert!(!said.contains("다른 프로젝트"), "{said}");
        project.write("a.txt", "1\n");
        project.ok(&["commit", "-m", "first"]);
        project.ok(&["verify"]);
        has(&project.stopped(&["init"]), &["이미"]);
    }
}

fn link(place: &Path, target: &Path) {
    let done = Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .args([show_path(place), show_path(target)])
        .output()
        .unwrap();
    assert!(done.status.success(), "{done:?}");
}

#[test]
fn an_unreadable_record_is_not_skipped_for_an_outer_one() {
    let project = Project::with_commit("cli-unreadable-record");
    let inner = project.root.join("inner");
    let away = project.beside("away");
    fs::create_dir(&inner).unwrap();
    fs::create_dir(&away).unwrap();
    link(&inner.join(".sm"), &away);
    fs::remove_dir(&away).unwrap();
    let said = project.run_in(&inner, &["status"]);
    assert_eq!((said.code, said.out.as_str()), (1, ""), "{said:?}");
    has(&said.err, &["inner\\.sm"]);
    fs::remove_dir(inner.join(".sm")).unwrap();
    assert_eq!(project.run_in(&inner, &["status"]).code, 0);
}

fn short_name(path: &Path) -> Option<PathBuf> {
    let done = Command::new("cmd")
        .args(["/d", "/c", "for", "%I", "in", "(.)", "do", "@echo", "%~sI"])
        .current_dir(show_path(path))
        .output()
        .unwrap();
    let short = PathBuf::from(String::from_utf8(done.stdout).unwrap().trim());
    (short.is_dir() && short.file_name() != path.file_name()).then_some(short)
}

#[test]
fn short_names_mean_the_same_files() {
    let project = Project::empty("cli-short-names");
    let root = project.root.join("my long project");
    let inside = root.join("my long folder");
    let file = inside.join("a long name.txt");
    fs::create_dir_all(&inside).unwrap();
    assert_eq!(project.run_in(&root, &["init"]).code, 0);
    fs::write(&file, "1\n").unwrap();
    assert_eq!(project.run_in(&root, &["commit", "-m", "1"]).code, 0);
    let (Some(short_root), Some(short_inside)) = (short_name(&root), short_name(&inside)) else {
        return;
    };

    let name = short_inside.file_name().unwrap().to_str().unwrap();
    let whole = short_inside.join("a long name.txt");
    let cases: &[(&Path, &str)] = &[
        (&root, whole.to_str().unwrap()),
        (&root, short_root.to_str().unwrap()),
        (&root, &format!("{name}/a long name.txt")),
        (&root, &format!("{name}/*.txt")),
        (&short_inside, "a long name.txt"),
        (&short_inside, file.to_str().unwrap()),
    ];
    for (dir, typed) in cases {
        fs::write(&file, "2\n").unwrap();
        let said = project.run_in(dir, &["restore", typed]);
        assert_eq!(said.code, 0, "{dir:?} {typed} {said:?}");
        assert_eq!(fs::read(&file).unwrap(), b"1\n", "{dir:?} {typed}");
    }
}

#[test]
fn habits_from_git_are_answered() {
    let project = Project::with_commit("cli-habits");
    let cases: &[(&[&str], &[&str])] = &[
        (&["reset", "--hard"], &["sm undo  (", "sm restore  ("]),
        (&["checkout", "a.txt"], &["sm switch  (", "sm restore  ("]),
        (
            &["revert", "HEAD"],
            &[
                "commit 하나만 골라 취소하는 명령은 없습니다",
                "sm undo  (",
                "sm restore  (",
            ],
        ),
        (&["version"], &["sm --version"]),
        (&["-v"], &["sm --version"]),
        (&["commit", "-a", "-m", "x"], &["-a 없이"]),
        (&["commit", "-am", "x"], &["-am", "-a 없이"]),
        (&["commit", "--amend"], &["sm undo"]),
        (&["diff", "--staged"], &["따로 고르는 단계", "sm diff"]),
        (&["restore", "--staged", "a.txt"], &["따로 고르는 단계"]),
        (&["restore", "--source=HEAD", "a.txt"], &["  --from"]),
        (&["merge", "--abort"], &["sm undo", "sm status"]),
        (
            &["clone", "https://example.invalid/a.git", "b"],
            &["인터넷 주소", "sm backup"],
        ),
        (
            &["clone", "https://example.invalid/a.git"],
            &["인터넷 주소"],
        ),
    ];
    for (typed, wanted) in cases {
        has(&project.misused(typed), wanted);
    }

    assert!(project.status().is_empty());
}

#[test]
fn a_branch_that_is_not_there_is_answered_by_what_was_meant() {
    let project = Project::with_commit("cli-switch-hints");
    project.ok(&["branch", "Feature"]);
    let said = project.stopped(&["switch", "faeture"]);
    has(
        &said,
        &["혹시 이것인가요?  Feature", "sm switch -c faeture"],
    );
    has(
        &project.stopped(&["branch", "-d", "featur"]),
        &["혹시 이것인가요?  Feature"],
    );
    let id = project.ok(&["log"])[..8].to_owned();
    for name in [id.as_str(), "HEAD~0"] {
        let said = project.stopped(&["switch", name]);
        has(
            &said,
            &[
                &format!("sm restore . --from {name}"),
                &format!("sm branch <이름> {name}"),
            ],
        );
        assert!(!said.contains("-c"), "{said}");
    }

    let said = project.stopped(&["switch", "a b"]);
    has(&said, &["그런 브랜치가 없습니다: a b", "`sm branch`"]);
    assert!(!said.contains("-c"), "{said}");
}

#[test]
fn before_the_first_commit_the_way_to_it_is_told() {
    let project = Project::new("cli-first");
    project.write("a.txt", "1\n");
    for typed in [["show"].as_slice(), &["branch", "b"], &["log", "HEAD"]] {
        let said = project.stopped(typed);
        has(
            &said,
            &["아직 commit이 없습니다.\n", "sm commit -m \"첫 저장\""],
        );
    }
}

#[test]
fn an_option_before_the_command_is_answered() {
    let project = Project::with_commit("cli-option-first");
    let said = project.run(&["--json", "status"]);
    assert_eq!(said.code, 2, "{said:?}");
    has(&said.out, &["{\"error\":", "sm status --json"]);
    has(
        &project.misused(&["-m", "두 낱말", "commit", "a.txt"]),
        &["명령을 옵션보다 앞에 적으세요: sm commit -m \"두 낱말\" a.txt"],
    );
    has(&project.misused(&["-v", "status"]), &["sm --version"]);
    has(
        &project.misused(&["-x", "status"]),
        &["그런 명령이 없습니다: -x"],
    );
}
