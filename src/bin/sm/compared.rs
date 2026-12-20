use sourcemanager::repo::{
    Body, ChangeKind, ComparedFile, DiffHunk, DiffLine, LARGEST_TEXT, MEGABYTE, Repo, Side,
};
use sourcemanager::text::decode::Encoding;
use sourcemanager::text::diff::LineKind;
use sourcemanager::text::json::Json;

use crate::fields;
use crate::screen::{Screen, Style};
use crate::words;

#[derive(Clone, Copy, PartialEq, Eq)]
enum LineEnding {
    Crlf,
    Lf,
    Both,
}

impl LineEnding {
    fn of<'a>(lines: impl Iterator<Item = &'a DiffLine>) -> Option<Self> {
        let mut found = None;
        for line in lines.filter(|line| line.has_newline) {
            let ending = if line.has_crlf { Self::Crlf } else { Self::Lf };
            found = match found {
                None => Some(ending),
                Some(same) if same == ending => Some(same),
                Some(_) => return Some(Self::Both),
            };
        }

        found
    }

    fn name(self) -> &'static str {
        match self {
            Self::Crlf => "CRLF",
            Self::Lf => "LF",
            Self::Both => "CRLF와 LF 섞임",
        }
    }
}

pub fn show(screen: &mut Screen, repo: &Repo, file: &ComparedFile) {
    let kind = words::kind(screen, file.kind);
    let path = repo.show_path(&file.path);
    let path = screen.paint(Style::Strong, &path);
    screen.line(format!("{kind}  {path}"));
    match &file.body {
        Body::Binary if file.kind == ChangeKind::Modified => {
            say_sizes(screen, "이진 파일이 다릅니다", file)
        }
        Body::Binary => say_sizes(screen, "이진 파일입니다", file),
        Body::TooLarge => {
            let limit = LARGEST_TEXT / MEGABYTE;
            let what = format!("{limit}MB보다 큰 파일이라 줄 단위로 비교하지 않았습니다");
            say_sizes(screen, &what, file);
        }
        Body::Unreadable(reason) => {
            let reason = screen.paint(Style::Bad, &format!("읽을 수 없습니다: {reason}"));
            screen.line(format!("  {reason}"));
        }
        Body::Text(hunks) => show_text(screen, file, hunks),
    }
}

fn say_sizes(screen: &mut Screen, what: &str, file: &ComparedFile) {
    let size = |side: &Side| words::size(side.size);
    let sizes = match (&file.before, &file.after) {
        (Some(before), Some(after)) => format!("{} → {}", size(before), size(after)),
        (Some(only), None) | (None, Some(only)) => size(only),
        (None, None) => return screen.line(format!("  {what}")),
    };
    screen.line(format!("  {what} ({sizes})"));
}

fn show_text(screen: &mut Screen, file: &ComparedFile, hunks: &[DiffHunk]) {
    for note in notes(file, hunks) {
        let note = screen.paint(Style::Faint, &note);
        screen.line(format!("  {note}"));
    }

    let last_number = hunks
        .last()
        .map_or(0, |hunk| {
            (hunk.old_start + hunk.old_count).max(hunk.new_start + hunk.new_count)
        })
        .to_string()
        .len()
        .max(4);
    for hunk in hunks {
        let place = format!(
            "@@ -{},{} +{},{} @@",
            hunk.old_start, hunk.old_count, hunk.new_start, hunk.new_count
        );
        screen.line(screen.paint(Style::Place, &place));
        for line in &hunk.lines {
            show_line(screen, line, last_number);
        }
    }
}

fn show_line(screen: &mut Screen, line: &DiffLine, number_width: usize) {
    let number = |number: Option<usize>| {
        let digits = number.map(|number| number.to_string()).unwrap_or_default();
        format!("{digits:>number_width$}")
    };
    let numbers = format!("{} {}", number(line.old_number), number(line.new_number));
    let numbers = screen.paint(Style::Faint, &numbers);
    let text = &line.text;
    let text = match line.kind {
        LineKind::Context => format!(" {text}"),
        LineKind::Removed => screen.paint(Style::Bad, &format!("-{text}")),
        LineKind::Added => screen.paint(Style::Good, &format!("+{text}")),
    };
    screen.line(format!("{numbers} {text}"));
    if !line.has_newline {
        let blank = " ".repeat(number_width * 2 + 2);
        let note = screen.paint(Style::Faint, "(파일 끝에 줄바꿈 없음)");
        screen.line(format!("{blank}{note}"));
    }
}

fn notes(file: &ComparedFile, hunks: &[DiffHunk]) -> Vec<String> {
    let mut notes = Vec::new();
    if let (Some(before), Some(after)) = (&file.before, &file.after)
        && let (Some(old), Some(new)) = (before.encoding, after.encoding)
        && old != new
        && !fits_into(before, new)
        && !fits_into(after, old)
    {
        let (old, new) = (encoding_name(old), encoding_name(new));
        notes.push(format!("글자 인코딩이 바뀌었습니다: {old} → {new}"));
    }

    let ending_of = |kind: LineKind| {
        let lines = hunks.iter().flat_map(|hunk| &hunk.lines);
        LineEnding::of(lines.filter(move |line| line.kind == kind))
    };
    if let (Some(before), Some(after)) = (ending_of(LineKind::Removed), ending_of(LineKind::Added))
        && before != after
    {
        let (before, after) = (before.name(), after.name());
        notes.push(format!("줄바꿈이 바뀌었습니다: {before} → {after}"));
    }

    let is_empty = |side: &Option<Side>| side.as_ref().is_none_or(|side| side.size == 0);
    if is_empty(&file.before) && is_empty(&file.after) {
        notes.push("빈 파일입니다".to_owned());
    }

    notes
}

fn fits_into(side: &Side, encoding: Encoding) -> bool {
    let keeps_ascii = matches!(
        encoding,
        Encoding::Utf8 | Encoding::Cp949 | Encoding::Unknown
    );
    side.size == 0 || side.is_ascii && keeps_ascii
}

fn encoding_name(encoding: Encoding) -> &'static str {
    match encoding {
        Encoding::Utf8 => "UTF-8",
        Encoding::Utf8Bom => "UTF-8 (BOM 있음)",
        Encoding::Utf16Le => "UTF-16 LE",
        Encoding::Utf16Be => "UTF-16 BE",
        Encoding::Cp949 => "CP949",
        Encoding::Unknown => "알 수 없음",
        Encoding::Binary => "이진",
    }
}

pub fn fields(file: &ComparedFile) -> Json {
    let (body, reason, hunks) = match &file.body {
        Body::Text(hunks) => ("text", None, hunks.as_slice()),
        Body::Binary => ("binary", None, [].as_slice()),
        Body::TooLarge => ("too_large", None, [].as_slice()),
        Body::Unreadable(reason) => ("unreadable", Some(reason), [].as_slice()),
    };
    Json::Object(vec![
        ("path", fields::path(&file.path)),
        ("kind", fields::kind(file.kind)),
        ("before", fields::optional(file.before.as_ref(), side)),
        ("after", fields::optional(file.after.as_ref(), side)),
        ("body", fields::text(body)),
        ("reason", fields::optional(reason, fields::text)),
        ("hunks", fields::list(hunks, hunk)),
    ])
}

fn side(side: &Side) -> Json {
    let encoding = side.encoding.map(|encoding| match encoding {
        Encoding::Utf8 => "utf-8",
        Encoding::Utf8Bom => "utf-8-bom",
        Encoding::Utf16Le => "utf-16-le",
        Encoding::Utf16Be => "utf-16-be",
        Encoding::Cp949 => "cp949",
        Encoding::Unknown => "unknown",
        Encoding::Binary => "binary",
    });
    Json::Object(vec![
        ("size", fields::count(side.size)),
        ("encoding", fields::optional(encoding, fields::text)),
    ])
}

fn hunk(hunk: &DiffHunk) -> Json {
    Json::Object(vec![
        ("old_start", fields::count(hunk.old_start)),
        ("old_count", fields::count(hunk.old_count)),
        ("new_start", fields::count(hunk.new_start)),
        ("new_count", fields::count(hunk.new_count)),
        ("lines", fields::list(&hunk.lines, line)),
    ])
}

fn line(line: &DiffLine) -> Json {
    let kind = match line.kind {
        LineKind::Context => "context",
        LineKind::Removed => "removed",
        LineKind::Added => "added",
    };
    Json::Object(vec![
        ("kind", fields::text(kind)),
        (
            "old_number",
            fields::optional(line.old_number, fields::count),
        ),
        (
            "new_number",
            fields::optional(line.new_number, fields::count),
        ),
        ("text", fields::text(&line.text)),
        ("has_newline", Json::Bool(line.has_newline)),
        ("has_crlf", Json::Bool(line.has_crlf)),
    ])
}
