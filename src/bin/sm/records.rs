use std::path::Path;

use sourcemanager::{Error, ErrorKind};

pub fn explain_unknown_record(error: Error, command: &str, names: &[String]) -> Error {
    let file = names.iter().find(|name| {
        let is_mentioned = error
            .message
            .lines()
            .next()
            .is_some_and(|line| line.ends_with(&format!(": {name}")));
        is_mentioned && (name.contains(['.', '\\', '/', '*']) || Path::new(name).exists())
    });
    match file {
        Some(file) if error.kind == ErrorKind::Stopped => Error::new(
            error.kind,
            format!(
                "{}\n파일을 적은 것이면 -- 뒤에 적으세요: sm {command} -- {file}",
                error.message
            ),
        ),
        _ => error,
    }
}
