mod arguments;
mod command;
mod commands;
mod compared;
mod conflicts;
mod fields;
mod records;
mod screen;
mod suggest;
mod time;
mod words;

use std::ffi::OsString;

use sourcemanager::text::json::Json;
use sourcemanager::{Error, ErrorKind, Result, update};

use arguments::{Arguments, HELP_NAMES, JSON, SEPARATOR};
use command::{Command, Ending};
use screen::Screen;

const FAILED: i32 = 1;
const MISUSED: i32 = 2;

fn main() {
    let typed: Vec<OsString> = std::env::args_os().skip(1).collect();
    std::process::exit(run(&typed));
}

fn run(typed: &[OsString]) -> i32 {
    let mut screen = Screen::new();
    let command = typed.first().and_then(|name| commands::find(name));
    let done = match command {
        Some(command) => carry_out(command, &typed[1..], &mut screen),
        None => without_command(typed, &mut screen),
    };
    let code = match done {
        Ok(Ending::Finished) => 0,
        Ok(Ending::NeedsAttention) => FAILED,
        Err(error) => {
            report(&error, command, typed, &mut screen);
            match error.kind {
                ErrorKind::Usage => MISUSED,
                _ => FAILED,
            }
        }
    };
    match screen.finish() {
        Ok(()) => code,
        Err(_) => code.max(FAILED),
    }
}

fn carry_out(command: &Command, typed: &[OsString], screen: &mut Screen) -> Result<Ending> {
    if Arguments::ask_for_help(command, typed) {
        commands::help::explain(command, screen);
        return Ok(Ending::Finished);
    }

    (command.run)(&Arguments::parse(command, typed)?, screen)
}

fn without_command(typed: &[OsString], screen: &mut Screen) -> Result<Ending> {
    let Some(name) = typed.first() else {
        commands::help::introduce(screen);
        return Ok(Ending::Finished);
    };
    let name = name.to_string_lossy();
    if name == "--version" {
        screen.line(format!("sm {}", update::Version::current()));
        return Ok(Ending::Finished);
    }

    if HELP_NAMES.contains(&name.as_ref()) {
        commands::help::introduce(screen);
        return Ok(Ending::Finished);
    }

    Err(commands::unknown(&name))
}

fn report(error: &Error, command: Option<&Command>, typed: &[OsString], screen: &mut Screen) {
    let wants_json = typed
        .iter()
        .take_while(|one| *one != SEPARATOR)
        .any(|one| one == JSON.name);
    if wants_json {
        screen.json(&Json::Object(vec![("error", fields::error(error))]));
        return;
    }

    let usage = command
        .filter(|_| error.kind == ErrorKind::Usage)
        .map(|command| {
            format!(
                "\n쓰는 법: {}\n자세히 보려면: sm help {}",
                command.usage[0], command.name
            )
        });
    screen.error(&error.message, &usage.unwrap_or_default());
}
