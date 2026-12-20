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
