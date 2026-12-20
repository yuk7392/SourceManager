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

use crate::command::{Command, misused};
use crate::suggest::closest;

pub const ALL: &[&Command] = &[
    &init::COMMAND,
    &status::COMMAND,
    &commit::COMMAND,
    &diff::COMMAND,
    &undo::COMMAND,
    &redo::COMMAND,
    &log::COMMAND,
    &show::COMMAND,
    &restore::COMMAND,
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

const NAMES_IN_GIT: &[(&str, &str)] = &[
    ("add", "commit"),
    ("checkout", "switch"),
    ("reset", "undo"),
    ("revert", "undo"),
    ("stash", "switch"),
    ("fsck", "verify"),
];

pub fn find(name: &OsStr) -> Option<&'static Command> {
    ALL.iter().copied().find(|command| name == command.name)
}

pub fn unknown(typed: &str) -> Error {
    let names = ALL.iter().map(|command| command.name);
    let in_git = NAMES_IN_GIT.iter().find(|(name, _)| *name == typed);
    let similar = in_git
        .map(|(_, name)| *name)
        .or_else(|| closest(typed, names))
        .and_then(|name| find(OsStr::new(name)));
    let hint = similar.map_or_else(String::new, |command| {
        format!(
            "\n혹시 이것인가요?  sm {}  ({})",
            command.name, command.summary
        )
    });
    misused(format!(
        "그런 명령이 없습니다: {typed}{hint}\n명령 목록을 보려면: sm help"
    ))
}
