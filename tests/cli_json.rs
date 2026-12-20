mod cli_support;

use cli_support::{Project, has};

#[test]
fn every_query_gives_one_line_of_plain_letters() {
    let project = Project::with_commit("cli-json");
    project.write("한글.txt", "둘\n");
    let cases: &[(&[&str], &str)] = &[
        (&["status", "--json"], "{\"branch\":\"main\",\"head\":\""),
        (&["log", "--json"], "{\"commits\":[{\"id\":\""),
        (&["diff", "--json"], "{\"files\":[{\"path\":\""),
        (&["show", "--json"], "{\"commit\":{\"id\":\""),
        (
            &["branch", "--json"],
            "{\"branches\":[{\"name\":\"main\",\"is_current\":true,",
        ),
        (&["undo", "--list", "--json"], "{\"undo\":[{\"id\":\""),
        (
            &["verify", "--json"],
            "{\"is_sound\":true,\"has_only_traces\":false,\"commits\":1,",
        ),
    ];
    for (typed, start) in cases {
        let said = project.ok(typed);
        assert!(said.starts_with(start), "{said}");
        assert!(said.ends_with("}\n"), "{said}");
        assert_eq!(said.lines().count(), 1, "{said}");
        assert!(said.is_ascii(), "{said}");
    }

    let inside = project.root.join("inside");
    std::fs::create_dir(&inside).unwrap();
    let said = project.run_in(&inside, &["status", "--json"]);
    has(
        &said.out,
        &["\"changes\":[{\"path\":\"\\uD55C\\uAE00.txt\",\"kind\":\"added\"}]"],
    );
}

#[test]
fn errors_are_json_too_and_keep_the_exit_code() {
    let project = Project::with_commit("cli-json-errors");
    let cases: &[(&[&str], i32, &str)] = &[
        (&["log", "--json", "none"], 1, "stopped"),
        (&["status", "--json", "x"], 2, "usage"),
        (&["diff", "--json", "--wrong"], 2, "usage"),
        (&["show", "none", "--json"], 1, "stopped"),
        (&["branch", "x", "--json"], 2, "usage"),
        (&["undo", "--json"], 2, "usage"),
        (&["update", "--json"], 2, "usage"),
    ];
    for (typed, code, kind) in cases {
        let said = project.run(typed);
        assert_eq!((said.code, said.err.as_str()), (*code, ""), "{said:?}");
        let start = format!("{{\"error\":{{\"kind\":\"{kind}\",\"message\":\"");
        assert!(said.out.starts_with(&start), "{}", said.out);
        assert!(said.out.ends_with("\"}}\n"), "{}", said.out);
    }

    let said = project.run(&["log", "--", "--json"]);
    has(&said.out, &["바꾼 commit이 없습니다"]);
}

#[test]
fn a_value_that_looks_like_an_option_is_a_value() {
    let project = Project::with_commit("cli-json-value");
    let said = project.stopped(&["commit", "-m", "--json"]);
    has(&said, &["바뀐 것이 없어"]);
    let said = project.run(&["log", "-n", "--json"]);
    assert_eq!((said.code, said.err.as_str()), (2, ""), "{said:?}");
    has(&said.out, &["{\"error\":{\"kind\":\"usage\""]);
}

#[test]
fn a_long_answer_is_written_while_it_is_made() {
    let project = Project::new("cli-json-long");
    for number in 0..200 {
        let lines: String = (0..200).map(|line| format!("{number} {line}\n")).collect();
        project.write(&format!("{number:03}.txt"), lines);
    }

    project.ok(&["commit", "-m", "many"]);
    let said = project.ok(&["show", "--json"]);
    assert_eq!(said.matches("{\"path\":\"").count(), 200);
    assert!(said.starts_with("{\"commit\":{\"id\":\""), "{said}");
    assert!(said.ends_with("\"has_crlf\":false}]}]}]}\n"), "{said}");
    assert_eq!(said.lines().count(), 1);

    let data = project.root.join(".sm").join("data");
    let file = std::fs::read_dir(&data).unwrap().next().unwrap();
    let file = file.unwrap().path();
    let mut bytes = std::fs::read(&file).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle..middle + 400].fill(0x55);
    std::fs::write(&file, bytes).unwrap();
    let said = project.run(&["show", "--json"]);
    assert_eq!((said.code, said.err.as_str()), (1, ""));
    assert_eq!(said.out.lines().count(), 1);
    has(
        &said.out,
        &["],\"error\":{\"kind\":\"damaged\",\"message\":\""],
    );
    assert!(said.out.ends_with("\"}}\n"), "{}", said.out);
}
