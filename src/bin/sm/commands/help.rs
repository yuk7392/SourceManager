use std::ffi::OsStr;

use sourcemanager::{Result, update};

use super::{ALL, VERSION_NAME, find, unknown};
use crate::arguments::Arguments;
use crate::command::{Command, Ending, Group, Takes};
use crate::screen::{Screen, Style};
use crate::words::{pad, width};

pub const COMMAND: Command = Command {
    name: "help",
    group: Group::Program,
    summary: "쓰는 법 보기",
    usage: &["sm help [명령]"],
    takes: Takes::Words(1),
    options: &[],
    notes: "명령을 적지 않으면 명령 목록을, 적으면 그 명령의 쓰는 법을 보여 줍니다.",
    run,
};

const GROUPS: [(Group, &str); 5] = [
    (Group::Daily, "시작하고 저장하기"),
    (Group::History, "기록을 보고 되돌리기"),
    (Group::Branches, "브랜치"),
    (Group::Safety, "백업과 검사"),
    (Group::Program, "프로그램"),
];

const RECORD_NOTE: &str = "<기록>에는 commit 번호의 앞부분(예: 3fa9c1d2), 브랜치 이름, \
                           HEAD(지금 브랜치의 마지막 commit),\n\
                           HEAD~2(거기서 두 개 앞)를 적을 수 있습니다.";

fn run(arguments: &Arguments, screen: &mut Screen) -> Result<Ending> {
    match arguments.word(0)? {
        Some(name) => explain(
            find(OsStr::new(&name)).ok_or_else(|| unknown(&name))?,
            screen,
        ),
        None => introduce(screen),
    }

    Ok(Ending::Finished)
}

pub fn introduce(screen: &mut Screen) {
    screen.line(format!(
        "SourceManager {} - 파일이 바뀐 기록을 이 PC에 저장하고 되돌리는 도구",
        update::Version::current()
    ));
    screen.blank();
    screen.line("쓰는 법: sm <명령> [옵션]");
    let longest = ALL.iter().map(|command| width(command.name)).max();
    for (group, title) in GROUPS {
        screen.blank();
        screen.line(screen.paint(Style::Strong, title));
        for command in ALL.iter().filter(|command| command.group == group) {
            let name = pad(command.name, longest.unwrap_or_default());
            let name = screen.paint(Style::Place, &name);
            screen.line(format!("  {name}  {}", command.summary));
        }
    }

    screen.hints(&[
        ("처음이라면 프로젝트 폴더에서", "sm init"),
        ("명령 하나의 쓰는 법", "sm help commit"),
        ("버전 보기", &format!("sm {VERSION_NAME}")),
    ]);
}

pub fn explain(command: &Command, screen: &mut Screen) {
    screen.line(format!("sm {} - {}", command.name, command.summary));
    screen.blank();
    screen.line("쓰는 법");
    for usage in command.usage {
        screen.line(format!("  {}", screen.paint(Style::Place, usage)));
    }

    if !command.options.is_empty() {
        screen.blank();
        screen.line("옵션");
        let rows: Vec<(String, &str)> = command
            .options
            .iter()
            .map(|option| {
                let value = option.value.map(|value| format!(" {value}"));
                let name = format!("{}{}", option.name, value.unwrap_or_default());
                (name, option.summary)
            })
            .collect();
        let longest = rows.iter().map(|(name, _)| width(name)).max();
        for (name, summary) in rows {
            let name = pad(&name, longest.unwrap_or_default());
            screen.line(format!("  {name}  {summary}"));
        }
    }

    screen.blank();
    for line in command.notes.lines() {
        screen.line(line);
    }

    if command.usage.iter().any(|usage| usage.contains("<기록>")) {
        screen.blank();
        for line in RECORD_NOTE.lines() {
            screen.line(line);
        }
    }
}
