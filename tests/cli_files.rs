mod cli_support;

use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::Stdio;

use cli_support::repo_support::{odd_name, set_attributes};
use cli_support::{Project, Said, has, sm};

#[test]
fn every_kind_of_content_comes_back_byte_for_byte() {
    let project = Project::new("cli-contents");
    let long = format!("{}/{}/깊은 곳.txt", "가".repeat(80), "b".repeat(200));
    let wide = |text: &str| -> Vec<u8> {
        let units = text.encode_utf16().flat_map(u16::to_le_bytes);
        [0xFF, 0xFE].into_iter().chain(units).collect()
    };
    let contents: Vec<(&str, Vec<u8>)> = vec![
        ("crlf.txt", b"a\r\nb\r\n".to_vec()),
        ("mixed.txt", b"a\r\nb\nc".to_vec()),
        ("cp949.txt", vec![0xB0, 0xA1, 0xB3, 0xAA, 0x0D, 0x0A]),
        ("utf16.txt", wide("가나다\r\n")),
        ("binary.bin", (0..=255).cycle().take(5000).collect()),
        ("empty.txt", Vec::new()),
        ("한글 폴더/빈 칸 있는 이름.txt", "글\n".into()),
        (&long, b"deep\n".to_vec()),
        ("readonly.txt", b"locked\n".to_vec()),
    ];
    for (name, content) in &contents {
        project.write(name, content);
    }

    set_attributes(&project.path("readonly.txt"), 1);
    let saved = project.picture();
    project.ok(&["commit", "-m", "first"]);
    for (name, _) in &contents {
        set_attributes(&project.path(name), 0x80);
        project.write(name, "changed\n");
    }

    project.delete("crlf.txt");
    project.ok(&["commit", "-m", "second"]);
    has(&project.ok(&["status"]), &["변경이 없습니다"]);
    project.ok(&["restore", ".", "--from", "HEAD~1"]);
    for (name, content) in &contents {
        assert_eq!(&fs::read(project.path(name)).unwrap(), content, "{name}");
    }

    project.ok(&["undo"]);
    project.ok(&["switch", "-c", "other"]);
    project.ok(&["restore", ".", "--from", "HEAD~1"]);
    project.ok(&["commit", "-m", "back"]);
    project.ok(&["switch", "main"]);
    assert_eq!(project.read("cp949.txt"), "changed\n");
    project.ok(&["switch", "other"]);
    for (name, content) in &contents {
        assert_eq!(&fs::read(project.path(name)).unwrap(), content, "{name}");
    }

    let copy = project.beside_text("usb");
    project.ok(&["backup", &copy]);
    let target = project.beside_text("cloned");
    project.ok(&["clone", &format!("{copy}\\project"), &target]);
    for (path, (content, _)) in &saved.files {
        let cloned = path.under(&project.beside("cloned"));
        assert_eq!(&fs::read(cloned).unwrap(), content, "{path}");
    }
}

#[test]
fn a_readonly_file_is_replaced_and_undone_with_its_attribute() {
    let project = Project::new("cli-readonly");
    project.write("a.txt", "1\n");
    project.ok(&["commit", "-m", "first"]);
    project.write("a.txt", "2\n");
    set_attributes(&project.path("a.txt"), 1);
    project.undoes_and_redoes(&["restore", "a.txt"]);
    assert_eq!(project.read("a.txt"), "1\n");
}

#[test]
fn shown_paths_can_be_typed_again_from_any_folder() {
    let project = Project::new("cli-paths");
    project.write("src/내 문서.txt", "1\n");
    project.write("src/b.txt", "1\n");
    project.write("top & more.txt", "1\n");
    project.ok(&["commit", "-m", "first"]);
    for name in ["src/내 문서.txt", "src/b.txt", "top & more.txt"] {
        project.write(name, "2\n");
    }

    let src = project.root.join("src");
    let said = project.run_in(&src, &["status"]);
    let shown: Vec<String> = said
        .out
        .lines()
        .filter_map(|line| line.strip_prefix("  고침     "))
        .map(|path| path.trim_matches('"').to_owned())
        .collect();
    assert_eq!(shown, ["b.txt", "내 문서.txt", "../top & more.txt"]);
    for path in &shown {
        let said = project.run_in(&src, &["restore", path]);
        assert_eq!(said.code, 0, "{said:?}");
    }

    assert!(project.status().is_empty());
    project.write("src/b.txt", "3\n");
    for typed in [".\\b.txt", "./b.txt", "..\\src\\B.TXT", "../src/b.txt"] {
        let said = project.run_in(&src, &["diff", "--", typed]);
        has(&said.out, &["+3"]);
    }

    let whole = project.root_text().join("src").join("b.txt");
    let said = project.run_in(&src, &["restore", whole.to_str().unwrap()]);
    assert_eq!(said.code, 0, "{said:?}");
    let said = project.run_in(&src, &["restore", "..\\..\\out.txt"]);
    assert_eq!(said.code, 2, "{said:?}");
    has(&said.err, &["프로젝트 폴더 안의 경로가 아닙니다"]);
}

#[test]
fn wildcards_are_matched_by_the_program() {
    let project = Project::new("cli-wildcards");
    for name in ["a.txt", "b.txt", "c.md", "sub/d.txt"] {
        project.write(name, "1\n");
    }

    project.ok(&["commit", "-m", "top", "*.txt"]);
    assert_eq!(project.status(), ["+c.md", "+sub/d.txt"]);
    project.ok(&["commit", "-m", "rest"]);
    project.delete("a.txt");
    project.write("b.txt", "2\n");
    project.ok(&["restore", "?.txt"]);
    assert!(project.status().is_empty());
    assert_eq!(project.ok(&["log", "--", "*.md"]).lines().count(), 1);
    has(&project.stopped(&["restore", "*.none"]), &["*.none"]);
}

#[test]
fn names_that_look_like_options_and_odd_names_work() {
    let project = Project::new("cli-odd-names");
    project.write("--json", "1\n");
    project.ok(&["commit", "-m", "-n", "--", "--json"]);
    project.write("--json", "2\n");
    has(&project.ok(&["diff", "--", "--json"]), &["+2"]);
    project.ok(&["restore", "--", "--json"]);
    assert_eq!(project.read("--json"), "1\n");

    let lone = odd_name(&[0xD800, u16::from(b'x')]);
    fs::write(project.root.join(&lone), "1\n").unwrap();
    let typed = ["commit", "-m", "odd"].map(Path::new);
    let said = project.run(&[typed[0], typed[1], typed[2], &lone]);
    assert_eq!(said.code, 0, "{said:?}");
    assert!(project.status().is_empty());
    let said = project.run(&[Path::new("log"), &lone]);
    assert_eq!(said.code, 2, "{said:?}");
}

#[test]
fn a_reader_that_leaves_early_is_no_error() {
    let project = Project::new("cli-closed-pipe");
    let lines: String = (0..60_000).map(|line| format!("line {line}\n")).collect();
    project.write("many.txt", lines);
    project.ok(&["commit", "-m", "many"]);
    let mut child = sm(&project.root)
        .arg("show")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = String::new();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    reader.read_line(&mut first).unwrap();
    assert!(first.contains("many"), "{first}");
    drop(reader);
    let mut errors = String::new();
    let mut stderr = child.stderr.take().unwrap();
    stderr.read_to_string(&mut errors).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(0));
    assert_eq!(errors, "");
}

#[test]
fn piped_output_has_no_color() {
    let project = Project::with_commit("cli-no-color");
    project.write("a.txt", "2\n");
    for typed in [["status"], ["diff"], ["log"], ["branch"], ["help"]] {
        let output = sm(&project.root).args(typed).output().unwrap();
        let said = Said::of(output);
        assert!(!said.out.contains('\x1b'), "{typed:?}");
        assert!(!said.out.contains('\r'), "{typed:?}");
    }
}

#[test]
fn a_whole_folder_is_restored_in_one_go() {
    for typed in [".", "src"] {
        let project = Project::with_commit("cli-restore-case");
        project.write("src/in/a.txt", "1\n");
        project.ok(&["commit", "-m", "src"]);
        project.delete("src/in/a.txt");
        fs::remove_dir_all(project.path("src")).unwrap();
        project.write("Src/In/new.txt", "never saved\n");
        project.undoes_and_redoes(&["restore", typed]);
        assert_eq!(project.status(), ["+src/in/new.txt"], "{typed}");
        assert_eq!(project.read("src/in/new.txt"), "never saved\n");
        project.ok(&["undo"]);
        assert_eq!(project.status(), ["+Src/In/new.txt", "-src/in/a.txt"]);
        project.ok(&["restore", "src/in/a.txt"]);
        assert_eq!(
            project.status(),
            ["+Src/In/a.txt", "+Src/In/new.txt", "-src/in/a.txt"],
            "a new file that was not named keeps the name of its folder"
        );
    }
}
