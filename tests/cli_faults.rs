#![cfg(feature = "failpoints")]

mod cli_support;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};

use cli_support::repo_support::assert_same;
use cli_support::{Project, Said, has, sm};
use sourcemanager::codec::sha256::sha256;

fn run_failing(project: &Project, setting: (&str, &str), typed: &[&str]) -> Said {
    let mut command = sm(&project.root);
    command.env(setting.0, setting.1).args(typed);
    Said::of(command.output().unwrap())
}

#[test]
fn a_killed_command_is_reported_and_undone() {
    let project = Project::with_commit("cli-killed");
    project.ok(&["branch", "other"]);
    project.write("a.txt", "not saved\n");
    project.write("b.txt", "new\n");
    let before = project.picture();
    let died = run_failing(
        &project,
        ("SM_FAILPOINT", "apply-placed"),
        &["switch", "other"],
    );
    assert_eq!(died.code, 86);
    let said = project.ok(&["status"]);
    has(
        &said,
        &[
            "지난 명령이 도중에 끊겼습니다: sm switch (main → other)",
            "sm undo",
        ],
    );
    let json = project.ok(&["status", "--json"]);
    has(
        &json,
        &["\"interrupted\":{\"command\":\"switch\",\"message\":"],
    );
    for typed in [
        ["commit", "-m", "x"].as_slice(),
        &["switch", "main"],
        &["redo"],
    ] {
        has(&project.stopped(typed), &["도중에 끊겨서", "`sm undo`"]);
    }

    project.ok(&["log"]);
    has(
        &project.ok(&["undo"]),
        &["도중에 끊긴 명령을 실행하기 전으로 되돌렸습니다: sm switch"],
    );
    assert_same(&project.picture(), &before, "recovered");
    project.ok(&["switch", "other"]);
    project.ok(&["verify"]);
}

#[test]
fn an_unsettled_command_is_not_called_a_failure() {
    let project = Project::with_commit("cli-unsettled");
    project.write("a.txt", "2\n");
    let failing = ("SM_IO_ERROR", "head-confirm,head-revert");
    let said = run_failing(&project, failing, &["commit", "-m", "x"]);
    assert_eq!((said.code, said.out.as_str()), (1, ""));
    has(&said.err, &["끝났는지 확인하지 못했습니다", "`sm status`"]);
    assert!(!said.err.contains("실패"), "{}", said.err);
    let said = run_failing(&project, failing, &["branch", "x", "--json"]);
    assert_eq!(said.code, 2);
}

fn compile_program(folder: &Path, version: &str) -> Vec<u8> {
    let source = folder.join("program.rs");
    let program = folder.join("program.exe");
    fs::write(
        &source,
        format!("fn main() {{ println!(\"sm {version}\"); }}"),
    )
    .unwrap();
    let status = Command::new("rustc")
        .args(["-C", "target-feature=+crt-static", "-o"])
        .args([&program, &source])
        .stdin(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    fs::read(program).unwrap()
}

fn serve(version: &str, program: Vec<u8>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let digest: String = sha256(&[&program])
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let latest = format!(
        "{{\"tag_name\":\"v{version}\",\"assets\":[{{\"name\":\"sm.exe\",\"size\":{},\
         \"digest\":\"sha256:{digest}\",\"browser_download_url\":\"{url}/file\"}}]}}",
        program.len()
    );
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let _ = answer(stream.unwrap(), latest.as_bytes(), &program);
        }
    });
    format!("{url}/latest")
}

fn answer(mut stream: TcpStream, latest: &[u8], program: &[u8]) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request = String::new();
    while !request.ends_with("\r\n\r\n") {
        if reader.read_line(&mut request)? == 0 {
            return Ok(());
        }
    }

    let body = if request.starts_with("GET /latest ") {
        latest
    } else {
        program
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)
}

#[test]
fn update_replaces_the_program_and_tells_both_versions() {
    let project = Project::empty("cli-update");
    let program = project.root.join("sm.exe");
    fs::copy(env!("CARGO_BIN_EXE_sm"), &program).unwrap();
    let address = serve("9.8.7", compile_program(&project.root, "9.8.7"));
    let run = |typed: &[&str], address: &str| {
        let mut command = Command::new(&program);
        command
            .current_dir(project.root_text())
            .env("SM_UPDATE_ADDRESS", address)
            .args(typed);
        Said::of(command.output().unwrap())
    };
    let said = run(&["update", "--check"], &address);
    assert_eq!((said.code, said.err.as_str()), (0, ""));
    has(&said.out, &["새 버전이 있습니다: 9.8.7", "sm update"]);
    let said = run(&["update", "--check", "--json"], &address);
    assert_eq!(
        said.out,
        "{\"current\":\"0.1.0\",\"latest\":\"9.8.7\",\"is_newer_available\":true}\n"
    );

    let same = serve("0.1.0", Vec::new());
    has(
        &run(&["update"], &same).out,
        &["이미 최신 버전입니다: 0.1.0"],
    );

    let said = run(&["update"], &address);
    assert_eq!((said.code, said.err.as_str()), (0, ""));
    has(&said.out, &["업데이트했습니다: 0.1.0 → 9.8.7"]);
    assert_eq!(run(&["--version"], &address).out, "sm 9.8.7\n");
}
