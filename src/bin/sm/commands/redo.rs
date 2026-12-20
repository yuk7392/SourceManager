use sourcemanager::Result;

use super::undo::FORCE;
use crate::arguments::Arguments;
use crate::command::{Command, Ending, Group, Takes, open_repo};
use crate::screen::Screen;
use crate::words;

pub const COMMAND: Command = Command {
    name: "redo",
    group: Group::History,
    summary: "취소한 명령 되살리기",
    usage: &["sm redo [--force]"],
    takes: Takes::Words(0),
    options: &[FORCE],
    notes: "sm undo로 취소한 명령을 되살립니다. 이어서 실행하면 취소한 순서의 반대로 하나씩 되살립니다.\n\
            취소한 뒤에 다른 명령으로 무언가를 바꿨으면 되살릴 수 없습니다.",
    run,
};

fn run(arguments: &Arguments, screen: &mut Screen) -> Result<Ending> {
    let outcome = open_repo()?.redo(arguments.has(FORCE.name))?;
    let entry = &outcome.entry;
    screen.line(format!(
        "되살렸습니다: {}",
        words::command_text(&entry.command, &entry.message)
    ));
    if outcome.files > 0 {
        screen.line(format!("바뀐 파일 {}개", outcome.files));
    } else {
        screen.line("내용이 바뀐 파일은 없습니다.");
    }

    if arguments.has(FORCE.name) && outcome.files > 0 {
        screen.line("밀려난 내용은 sm undo로 되찾을 수 있습니다.");
    }

    screen.hints(&[("다시 취소하려면", "sm undo")]);
    Ok(Ending::Finished)
}
