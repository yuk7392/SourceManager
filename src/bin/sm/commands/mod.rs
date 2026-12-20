mod backup;
mod branch;
mod clone;
mod commit;
mod diff;
pub mod help;
mod ignore;
mod init;
mod log;
mod merge;
mod redo;
mod resolve;
mod restore;
mod show;
mod status;
mod switch;
mod undo;
mod update;
mod verify;

use std::ffi::OsStr;

use sourcemanager::Error;
use sourcemanager::suggest::closest;

use crate::command::{Command, misused};
use crate::words::{pad, width};

pub const VERSION_NAME: &str = "--version";

pub const ALL: &[&Command] = &[
    &init::COMMAND,
    &status::COMMAND,
    &commit::COMMAND,
    &diff::COMMAND,
    &log::COMMAND,
    &show::COMMAND,
    &restore::COMMAND,
    &undo::COMMAND,
    &redo::COMMAND,
    &branch::COMMAND,
    &switch::COMMAND,
    &merge::COMMAND,
    &resolve::COMMAND,
    &ignore::COMMAND,
    &backup::COMMAND,
    &clone::COMMAND,
    &verify::COMMAND,
    &update::COMMAND,
    &help::COMMAND,
];

const NAMES_IN_GIT: &[(&str, &[&str])] = &[
    ("add", &["commit"]),
    ("checkout", &["switch", "restore"]),
    ("reset", &["undo", "restore"]),
    ("revert", &["undo", "restore"]),
    ("stash", &["switch"]),
    ("fsck", &["verify"]),
];

pub fn find(name: &OsStr) -> Option<&'static Command> {
    ALL.iter().copied().find(|command| name == command.name)
}

pub fn unknown(typed: &str) -> Error {
    const QUESTION: &str = "혹시 이것인가요?";
    if ["version", "-v", "-V"].contains(&typed) {
        return misused(format!(
            "그런 명령이 없습니다: {typed}\n버전을 보려면: sm {VERSION_NAME}"
        ));
    }

    let names = ALL.iter().map(|command| command.name);
    let in_git = NAMES_IN_GIT.iter().find(|(name, _)| *name == typed);
    let similar: Vec<&str> = match in_git {
        Some((_, names)) => names.to_vec(),
        None => closest(typed, names).into_iter().collect(),
    };
    let mut hint = String::new();
    if typed == "revert" {
        hint.push_str("\ncommit 하나만 골라 취소하는 명령은 없습니다.");
    }

    let found = similar.iter().filter_map(|name| find(OsStr::new(name)));
    for (index, command) in found.enumerate() {
        let question = if index == 0 { QUESTION } else { "" };
        hint.push_str(&format!(
            "\n{}  sm {}  ({})",
            pad(question, width(QUESTION)),
            command.name,
            command.summary
        ));
    }

    misused(format!(
        "그런 명령이 없습니다: {typed}{hint}\n명령 목록을 보려면: sm help"
    ))
}
