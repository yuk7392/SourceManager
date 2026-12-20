mod cli_support;

use std::fs;

use cli_support::{Project, has};

#[test]
fn shelved_changes_are_not_forgotten() {
    let project = Project::with_commit("cli-shelved-notice");
    assert!(!project.ok(&["status"]).contains("보관"));
    project.ok(&["branch", "other"]);
    project.ok(&["branch", "fix(1)"]);
    project.write("sub/new.txt", "new\n");
    project.write("a.txt", "changed\n");
    project.ok(&["switch", "other"]);
    let said = project.ok(&["status"]);
    assert!(
        said.ends_with(
            "\nmain 브랜치에 저장하지 않은 변경이 보관되어 있습니다. 그 브랜치로 옮기면 되살아납니다.\n"
        ),
        "{said}"
    );
    let found = "sub/new.txt: main 브랜치에 보관되어 있습니다. 되살리려면: sm switch main";
    has(&project.stopped(&["restore", "sub/new.txt"]), &[found]);
    has(
        &project.stopped(&["commit", "-m", "x", "sub/new.txt"]),
        &[found],
    );
    let said = project.stopped(&["restore", "none.txt"]);
    assert!(!said.contains("보관"), "{said}");

    project.write("z.txt", "1\n");
    project.ok(&["switch", "fix(1)"]);
    has(
        &project.ok(&["status"]),
        &["main, other 브랜치에 저장하지 않은 변경이 보관되어"],
    );
    project.ok(&["switch", "main"]);
    has(&project.ok(&["status"]), &["\nother 브랜치에 저장하지"]);
}

#[test]
fn a_folder_without_files_may_be_a_copy() {
    let project = Project::with_commit("cli-copy-status");
    project.write("b.txt", "1\n");
    project.ok(&["commit", "-m", "second"]);
    let copy = project.beside("usb");
    project.ok(&["backup", &project.beside_text("usb")]);
    let said = project.run_in(&copy.join("project"), &["status"]);
    has(
        &said.out,
        &["파일이 하나도 없습니다", "usb\\project <새 폴더>"],
    );
    assert!(!said.out.contains("sm commit"), "{}", said.out);
    assert!(!project.ok(&["status"]).contains("sm clone"));
}

#[test]
fn a_broken_journal_is_told_apart_from_lost_content() {
    let project = Project::with_commit("cli-journal");
    fs::write(project.root.join(".sm").join("journal"), "broken").unwrap();
    let said = project.run(&["verify"]);
    assert_eq!(said.code, 1, "{said:?}");
    has(
        &said.out,
        &[
            "도중에 끊긴 명령을 되돌리는 데 쓰는 기록이 손상되었습니다",
            "저장한 commit의 내용은 모두 온전합니다",
            "sm clone",
            "sm init",
        ],
    );
    assert!(!said.out.contains("알 수 없는 손상"), "{}", said.out);
    assert!(!said.out.contains("무관"), "{}", said.out);
    has(&project.ok(&["status"]), &["sm clone", "sm init"]);
    has(
        &project.ok(&["undo", "--list"]),
        &["어떤 명령인지 읽을 수 없습니다"],
    );
}

#[test]
fn verify_says_first_when_the_present_state_is_lost() {
    let project = Project::with_commit("cli-state-lost");
    let data = project.root.join(".sm").join("data");
    let file = fs::read_dir(&data).unwrap().next().unwrap().unwrap().path();
    let mut bytes = fs::read(&file).unwrap();
    let end = bytes.len();
    for at in (end - 60..end).step_by(3) {
        bytes[at] ^= 0x55;
    }

    fs::write(&file, bytes).unwrap();
    assert_eq!(project.run(&["log"]).code, 1);
    let said = project.run(&["verify"]);
    assert_eq!(said.code, 1, "{said:?}");
    let lines: Vec<&str> = said.out.lines().collect();
    has(lines[1], &["지금 상태를 읽을 수 없어"]);
    has(&said.out, &["sm init"]);
}
