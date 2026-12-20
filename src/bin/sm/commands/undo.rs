use sourcemanager::Result;
use sourcemanager::repo::{Interrupted, UndoEntry};
use sourcemanager::text::json::Json;

use super::status::say_interrupted;
use crate::arguments::{Arguments, JSON, Opt};
use crate::command::{Command, Ending, Group, Takes, misused, open_repo};
use crate::screen::{Screen, Style};
use crate::{fields, words};

const LIST: &str = "--list";
pub const FORCE: Opt = Opt {
    name: "--force",
    value: None,
    summary: "그 뒤에 또 고친 파일이 있어도 진행합니다",
};

pub const COMMAND: Command = Command {
    name: "undo",
    group: Group::History,
    summary: "마지막 명령 취소",
    usage: &["sm undo [--force]", "sm undo --list [--json]"],
    takes: Takes::Words(0),
    options: &[
        Opt {
            name: LIST,
            value: None,
            summary: "취소하지 않고, 취소할 수 있는 명령의 목록을 보여 줍니다",
        },
        FORCE,
        JSON,
    ],
    notes: "저장, 되돌리기, 브랜치, 병합, 제외 규칙처럼 무언가를 바꾼 마지막 명령을 취소합니다.\n\
            이어서 실행하면 한 단계씩 더 앞으로 갑니다. 취소를 취소하려면 sm redo를 실행합니다.\n\
            그 명령이 바꾼 파일을 그 뒤에 또 고쳤으면 멈추고 알려 줍니다. --force를 붙이면 진행하고,\n\
            이때 밀려난 내용은 다른 명령으로 무언가를 바꾸기 전까지 sm redo로 되찾을 수 있습니다.",
    run,
};

fn run(arguments: &Arguments, screen: &mut Screen) -> Result<Ending> {
    if arguments.has(LIST) {
        if arguments.has(FORCE.name) {
            return Err(misused("--list와 --force는 함께 쓸 수 없습니다."));
        }

        return list(arguments.has(JSON.name), screen);
    }

    if arguments.has(JSON.name) {
        return Err(misused("--json은 --list와 함께만 쓸 수 있습니다."));
    }

    let outcome = open_repo()?.undo(arguments.has(FORCE.name))?;
    let entry = &outcome.entry;
    let command = words::command_text(&entry.command, &entry.message);
    if outcome.was_interrupted {
        screen.line(format!(
            "도중에 끊긴 명령을 실행하기 전으로 되돌렸습니다: {command}"
        ));
    } else {
        screen.line(format!("취소했습니다: {command}"));
    }

    if outcome.files > 0 {
        screen.line(format!("되돌린 파일 {}개", outcome.files));
    } else if entry.command == "commit" {
        screen.line("파일은 그대로이고, 저장했던 내용은 다시 저장하지 않은 변경이 됩니다.");
    } else {
        screen.line("내용이 바뀐 파일은 없습니다.");
    }

    if arguments.has(FORCE.name) && outcome.files > 0 {
        screen.line(
            "밀려난 내용은 다른 명령으로 무언가를 바꾸기 전까지 sm redo로 되찾을 수 있습니다.",
        );
    }

    screen.hints(&[
        ("취소한 것을 되살리려면", "sm redo"),
        ("더 취소할 수 있는 명령을 보려면", "sm undo --list"),
    ]);
    Ok(Ending::Finished)
}

fn list(wants_json: bool, screen: &mut Screen) -> Result<Ending> {
    let repo = open_repo()?;
    let undo = repo.undo_list(usize::MAX)?;
    let redo = repo.redo_list(usize::MAX)?;
    if wants_json {
        screen.json(&Json::Object(vec![
            ("undo", fields::list(&undo, describe)),
            ("redo", fields::list(&redo, describe)),
        ]));
        return Ok(Ending::Finished);
    }

    match repo.interrupted()? {
        Some(Interrupted::Command {
            command,
            message,
            time,
        }) => {
            let notice = "도중에 끊긴 명령이 있습니다. sm undo는 이 명령부터 되돌립니다.";
            screen.line(screen.paint(Style::Bad, notice));
            screen.line(format!(
                "  {}  {}",
                words::when(screen, &time),
                words::command_text(&command, &message)
            ));
            screen.blank();
        }
        Some(unknown) => {
            say_interrupted(screen, &unknown);
            return Ok(Ending::Finished);
        }
        None => {}
    }

    if undo.is_empty() {
        screen.line("취소할 수 있는 명령이 없습니다.");
    } else {
        screen.line(format!(
            "sm undo로 취소할 수 있는 명령 {}개 (맨 위부터 하나씩)",
            undo.len()
        ));
        show(screen, &undo);
    }

    if !redo.is_empty() {
        screen.blank();
        screen.line(format!(
            "sm redo로 되살릴 수 있는 명령 {}개 (맨 위부터 하나씩)",
            redo.len()
        ));
        show(screen, &redo);
    }

    Ok(Ending::Finished)
}

fn show(screen: &mut Screen, entries: &[UndoEntry]) {
    let number_width = entries.len().to_string().len();
    for (index, entry) in entries.iter().enumerate() {
        let command = words::command_text(&entry.command, &entry.message);
        let redone = if entry.is_redo {
            "  되살린 명령"
        } else {
            ""
        };
        screen.line(format!(
            "  {:>number_width$}  {}  {command}{}",
            index + 1,
            words::when(screen, &entry.time),
            screen.paint(Style::Faint, redone)
        ));
    }
}

fn describe(entry: &UndoEntry) -> Json {
    Json::Object(vec![
        ("id", fields::id(&entry.id)),
        ("command", fields::text(&entry.command)),
        ("message", fields::text(&entry.message)),
        ("time", fields::time(&entry.time)),
        ("files", fields::count(entry.files)),
        ("is_redo", Json::Bool(entry.is_redo)),
    ])
}
