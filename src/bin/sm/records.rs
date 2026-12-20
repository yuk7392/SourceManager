use std::path::Path;

use sourcemanager::wpath::quote_for_shell;
use sourcemanager::{Error, ErrorKind};

pub fn explain_unknown_record(error: Error, command: &str, names: &[String]) -> Error {
    let first_line = error.message.lines().next().unwrap_or_default();
    let place = names.iter().position(|name| {
        let is_mentioned = first_line.ends_with(&format!(": {name}"));
        is_mentioned && (name.contains(['.', '\\', '/', '*']) || Path::new(name).exists())
    });
    let Some(place) = place.filter(|_| error.kind == ErrorKind::Stopped) else {
        return error;
    };
    let typed = |names: &[String]| -> String {
        names
            .iter()
            .map(|name| format!(" {}", quote_for_shell(name.clone())))
            .collect()
    };
    let (records, files) = names.split_at(place);
    Error::new(
        error.kind,
        format!(
            "{}\n파일을 적은 것이면 -- 뒤에 적으세요: sm {command}{} --{}",
            error.message,
            typed(records),
            typed(files)
        ),
    )
}
