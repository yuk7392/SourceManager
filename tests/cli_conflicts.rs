mod cli_support;

use std::fs;

use cli_support::{Project, has};

fn unmarked(name: &str) -> Project {
    let project = Project::new(name);
    project.write("ours-gone.txt", "1\n");
    project.write("picture.bin", [0, 1]);
    project.write("theirs-gone.txt", "1\n");
    project.ok(&["commit", "-m", "first"]);
    project.ok(&["switch", "-c", "side"]);
    project.write("ours-gone.txt", "side\n");
    project.write("picture.bin", [0, 2]);
    project.delete("theirs-gone.txt");
    project.ok(&["commit", "-m", "side"]);
    project.ok(&["switch", "main"]);
    project.delete("ours-gone.txt");
    project.write("picture.bin", [0, 3]);
    project.write("theirs-gone.txt", "main\n");
    project.ok(&["commit", "-m", "main"]);
    project
}

#[test]
fn both_sides_can_be_taken_again_and_again() {
    let project = unmarked("cli-both-sides");
    project.run(&["merge", "side"]);
    for (side, picture, theirs_gone) in [
        ("--ours", 3, Some("main\n")),
        ("--theirs", 2, None),
        ("--ours", 3, Some("main\n")),
    ] {
        project.undoes_and_redoes(&["resolve", ".", side]);
        assert_eq!(fs::read(project.path("picture.bin")).unwrap(), [0, picture]);
        let is_there = project.path("theirs-gone.txt").exists();
        assert_eq!(
            is_there.then(|| project.read("theirs-gone.txt")).as_deref(),
            theirs_gone
        );
        let is_ours_gone = !project.path("ours-gone.txt").exists();
        assert_eq!(is_ours_gone, side == "--ours");
        has(&project.ok(&["verify"]), &["기록이 온전합니다."]);
    }
}

#[test]
fn a_conflict_without_marks_is_not_settled_by_accident() {
    let project = unmarked("cli-unmarked");
    let said = project.run(&["merge", "side"]);
    assert_eq!((said.code, said.err.as_str()), (1, ""), "{said:?}");
    let guide = [
        "ours-gone.txt  (지금 브랜치에서는 지운 파일. side의 내용을 넣어 두었습니다)",
        "theirs-gone.txt  (side 쪽에서는 지운 파일. 지금 브랜치의 내용을 넣어 두었습니다)",
        "picture.bin  (줄 단위로 합칠 수 없는 파일. 지금 브랜치의 내용을 넣어 두었습니다)",
        "sm resolve ours-gone.txt --ours     지운 상태로 둠\n",
        "sm resolve ours-gone.txt --theirs   side의 내용\n",
    ];
    has(&said.out, &guide);
    assert!(!said.out.contains("<<<<<<<"), "{}", said.out);
    has(&project.ok(&["status"]), &guide);
    has(
        &project.ok(&["status", "--json"]),
        &["\"is_deleted_by_them\":false,\"has_marks\":false}"],
    );

    let before = project.picture();
    for typed in [
        ["resolve", "."].as_slice(),
        &["resolve", "picture.bin"],
        &["resolve", "ours-gone.txt"],
        &["resolve", "theirs-gone.txt"],
    ] {
        let said = project.stopped(typed);
        has(&said, &["바뀐 것은 없습니다", "--ours", "--theirs"]);
        assert!(project.picture() == before, "{typed:?}");
    }

    project.write("picture.bin", [0, 4]);
    project.undoes_and_redoes(&["resolve", "picture.bin"]);
    project.delete("theirs-gone.txt");
    project.undoes_and_redoes(&["resolve", "theirs-gone.txt"]);
    project.undoes_and_redoes(&["resolve", "ours-gone.txt", "--ours"]);
    assert!(!project.exists("ours-gone.txt"));
    project.ok(&["resolve", "."]);
    project.ok(&["commit", "-m", "합침"]);
    assert!(project.status().is_empty());
}

#[test]
fn the_choice_stays_open_after_undo_and_other_commands() {
    let project = unmarked("cli-unmarked-later");
    assert_eq!(project.run(&["merge", "side"]).code, 1);
    project.ok(&["undo"]);
    project.ok(&["redo"]);
    project.ok(&["branch", "other"]);
    has(
        &project.stopped(&["resolve", "picture.bin"]),
        &["picture.bin", "sm resolve picture.bin --ours"],
    );
    has(
        &project.stopped(&["switch", "other"]),
        &["병합하는 중", "`sm undo`를 2번 실행"],
    );
    has(
        &project.stopped(&["switch", "-c", "another"]),
        &["`sm undo`를 2번 실행"],
    );
    project.ok(&["undo"]);
    project.ok(&["resolve", "picture.bin", "--ours"]);
    project.ok(&["undo"]);
    has(
        &project.stopped(&["switch", "-c", "other"]),
        &["그만두려면 `sm undo`를 실행"],
    );
}

#[test]
fn marked_and_unmarked_conflicts_are_explained_together() {
    let project = unmarked("cli-mixed-conflicts");
    project.write("a.txt", "main\n");
    project.ok(&["commit", "-m", "main text"]);
    project.ok(&["switch", "side"]);
    project.write("a.txt", "side\n");
    project.ok(&["commit", "-m", "side text"]);
    project.ok(&["switch", "main"]);
    let said = project.run(&["merge", "side"]);
    has(
        &said.out,
        &[
            "  충돌     a.txt\n",
            "<<<<<<< 줄부터",
            "sm resolve a.txt\n",
            "sm resolve ours-gone.txt --theirs",
            "  4. 모두 해결하면 저장합니다.",
        ],
    );
    has(
        &project.ok(&["status", "--json"]),
        &["\"is_deleted_by_them\":false,\"has_marks\":true}"],
    );
    project.ok(&["resolve", "a.txt", "--ours"]);
    let said = project.stopped(&["resolve", "."]);
    has(&said, &["picture.bin", "sm resolve <파일> --ours"]);
    assert!(!said.contains("a.txt"), "{said}");
}

#[test]
fn the_status_of_a_merge_outlives_the_record_of_its_start() {
    let project = unmarked("cli-merge-record");
    let data = project.path(".sm/data/000000.dat");
    project.run(&["merge", "side"]);
    let end = fs::metadata(&data).unwrap().len() as usize;
    project.ok(&["resolve", "picture.bin", "--ours"]);
    let mut bytes = fs::read(&data).unwrap();
    for byte in &mut bytes[end - 40..end - 8] {
        *byte ^= 0x55;
    }

    fs::write(&data, bytes).unwrap();
    let said = project.run(&["verify"]);
    assert!(said.out.contains("손상되었습니다"), "{said:?}");
    let said = project.ok(&["status"]);
    let gone = "ours-gone.txt  (지금 브랜치에서는 지운 파일";
    has(&said, &[gone, "병합을 그만두려면"]);
    let said = project.ok(&["status", "--json"]);
    has(&said, &["\"path\":\"theirs-gone.txt\""]);
    let said = project.stopped(&["switch", "side"]);
    has(&said, &["병합하는 중에는 브랜치를 옮길 수 없습니다"]);
    project.ok(&["resolve", ".", "--theirs"]);
    project.ok(&["commit", "-m", "merged"]);
}
