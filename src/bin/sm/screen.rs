use std::borrow::Cow;
use std::io::{self, ErrorKind, Write};
use std::time::{Duration, Instant};

use sourcemanager::error::describe_io;
use sourcemanager::text::json::Json;
use sourcemanager::win::{self, Stream};

use crate::words::{self, width};

const FULL: usize = 32 * 1024;
const LONGEST_WAIT: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Strong,
    Faint,
    Good,
    Bad,
    Notice,
    Place,
}

impl Style {
    fn code(self) -> &'static str {
        match self {
            Style::Strong => "1",
            Style::Faint => "90",
            Style::Good => "32",
            Style::Bad => "31",
            Style::Notice => "33",
            Style::Place => "36",
        }
    }
}

struct Progress {
    started: Instant,
    shown: Option<Instant>,
    width: usize,
}

pub struct Screen {
    waiting: String,
    written: Option<Instant>,
    is_console: bool,
    has_color: bool,
    is_closed: bool,
    failure: Option<io::Error>,
    progress: Option<Progress>,
}

impl Screen {
    pub fn new() -> Self {
        Self {
            waiting: String::new(),
            written: None,
            is_console: win::is_console(Stream::Output),
            has_color: wants_color() && win::enable_color(Stream::Output),
            is_closed: false,
            failure: None,
            progress: None,
        }
    }

    pub fn line(&mut self, text: impl AsRef<str>) {
        self.clear_progress();
        self.waiting.push_str(text.as_ref());
        self.waiting.push('\n');
        if self.waiting.len() >= FULL {
            self.flush();
        }
    }

    pub fn blank(&mut self) {
        self.line("");
    }

    pub fn json(&mut self, value: &Json) {
        self.line(value.write());
    }

    pub fn hints(&mut self, rows: &[(&str, &str)]) {
        let longest = rows.iter().map(|(label, _)| width(label)).max();
        self.blank();
        for (label, command) in rows {
            let label = words::pad(&format!("{label}:"), longest.unwrap_or_default() + 1);
            let command = self.paint(Style::Place, command);
            self.line(format!("{label}  {command}"));
        }
    }

    pub fn paint(&self, style: Style, text: &str) -> String {
        if self.has_color && !text.is_empty() {
            format!("\x1b[{}m{text}\x1b[0m", style.code())
        } else {
            text.to_owned()
        }
    }

    pub fn clean<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if self.is_console {
            without_controls(text)
        } else {
            Cow::Borrowed(text)
        }
    }

    pub fn is_closed(&self) -> bool {
        self.is_closed || self.failure.is_some()
    }

    pub fn flush_if_late(&mut self) {
        if self
            .written
            .is_none_or(|written| written.elapsed() >= LONGEST_WAIT)
        {
            self.flush();
        }
    }

    pub fn flush(&mut self) {
        let text = std::mem::take(&mut self.waiting);
        if text.is_empty() || self.is_closed() {
            return;
        }

        self.written = Some(Instant::now());
        let written = write(Stream::Output, self.is_console, &text);
        self.remember(written);
    }

    fn remember(&mut self, written: io::Result<()>) {
        match written {
            Ok(()) => {}
            Err(error) if is_closed_pipe(&error) => self.is_closed = true,
            Err(error) => self.failure = Some(error),
        }
    }

    pub fn progress(&mut self, label: &str, done: u64, total: u64) {
        const QUIET_START: Duration = Duration::from_millis(300);
        const PAUSE: Duration = Duration::from_millis(100);
        if !self.is_console || self.is_closed() {
            return;
        }

        self.flush();
        let progress = self.progress.get_or_insert_with(|| Progress {
            started: Instant::now(),
            shown: None,
            width: 0,
        });
        let is_early = match progress.shown {
            None => progress.started.elapsed() < QUIET_START,
            Some(shown) => shown.elapsed() < PAUSE,
        };
        if is_early {
            return;
        }

        progress.shown = Some(Instant::now());
        let percent = done.saturating_mul(100).checked_div(total).unwrap_or(0);
        let text = format!(
            "{label} {percent}% ({} / {})",
            words::size(done),
            words::size(total)
        );
        let padded = words::pad(&text, progress.width);
        progress.width = width(&text);
        let written = write(Stream::Output, true, &format!("\r{padded}"));
        self.remember(written);
    }

    fn clear_progress(&mut self) {
        let Some(progress) = self.progress.take() else {
            return;
        };
        if progress.shown.is_some() {
            let blank = " ".repeat(progress.width);
            let written = write(Stream::Output, true, &format!("\r{blank}\r"));
            self.remember(written);
        }
    }

    pub fn error(&mut self, message: &str, after: &str) {
        self.clear_progress();
        self.flush();
        let is_console = win::is_console(Stream::Error);
        let has_color = wants_color() && win::enable_color(Stream::Error);
        let message = if is_console {
            without_controls(message)
        } else {
            Cow::Borrowed(message)
        };
        let (first, rest) = match message.split_once('\n') {
            Some((first, rest)) => (first, format!("\n{rest}")),
            None => (message.as_ref(), String::new()),
        };
        let code = Style::Bad.code();
        let first = if has_color {
            format!("\x1b[{code}m{first}\x1b[0m")
        } else {
            first.to_owned()
        };
        let _ = write(
            Stream::Error,
            is_console,
            &format!("{first}{rest}{after}\n"),
        );
    }

    pub fn finish(mut self) -> io::Result<()> {
        self.clear_progress();
        self.flush();
        let Some(failure) = self.failure.take() else {
            return Ok(());
        };
        self.error(
            &format!(
                "결과를 끝까지 내보내지 못했습니다: {}",
                describe_io(&failure)
            ),
            "",
        );
        Err(failure)
    }
}

fn wants_color() -> bool {
    std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
}

fn is_closed_pipe(error: &io::Error) -> bool {
    const ERROR_NO_DATA: i32 = 232;
    error.kind() == ErrorKind::BrokenPipe || error.raw_os_error() == Some(ERROR_NO_DATA)
}

fn without_controls(text: &str) -> Cow<'_, str> {
    let is_hidden = |letter: char| letter.is_control() && !matches!(letter, '\t' | '\n');
    if text.contains(is_hidden) {
        Cow::Owned(text.replace(is_hidden, "\u{FFFD}"))
    } else {
        Cow::Borrowed(text)
    }
}

fn write(stream: Stream, is_console: bool, text: &str) -> io::Result<()> {
    if is_console {
        let units: Vec<u16> = text.encode_utf16().collect();
        return win::write_console(stream, &units);
    }

    match stream {
        Stream::Output => {
            let mut output = io::stdout().lock();
            output.write_all(text.as_bytes())?;
            output.flush()
        }
        Stream::Error => io::stderr().lock().write_all(text.as_bytes()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_letters_cannot_reach_the_console() {
        assert_eq!(without_controls("가\t나\n"), "가\t나\n");
        assert_eq!(without_controls("a\x1b[31m\r"), "a\u{FFFD}[31m\u{FFFD}");
    }
}
