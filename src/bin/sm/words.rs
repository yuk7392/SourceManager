use sourcemanager::repo::{Change, ChangeKind, LogEntry, Repo};
use sourcemanager::store::Timestamp;
use sourcemanager::work::Unreadable;
use sourcemanager::wpath::WPath;

use crate::screen::{Screen, Style};
use crate::time;

pub const FEW: usize = 10;

pub fn width(text: &str) -> usize {
    text.chars()
        .map(|letter| match letter {
            '\u{1100}'..='\u{115F}'
            | '\u{2E80}'..='\u{A4CF}'
            | '\u{AC00}'..='\u{D7A3}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FE30}'..='\u{FE6F}'
            | '\u{FF00}'..='\u{FF60}'
            | '\u{FFE0}'..='\u{FFE6}'
            | '\u{1F300}'..='\u{1FAFF}'
            | '\u{20000}'..='\u{3FFFD}' => 2,
            _ => 1,
        })
        .sum()
}

pub fn pad(text: &str, wanted: usize) -> String {
    let missing = wanted.saturating_sub(width(text));
    format!("{text}{}", " ".repeat(missing))
}

pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes}바이트");
    }

    let mut amount = bytes as f64 / 1024.0;
    let mut unit = 0;
    while amount >= 1023.95 && unit + 1 < UNITS.len() {
        amount /= 1024.0;
        unit += 1;
    }

    format!("{amount:.1}{}", UNITS[unit])
}

pub fn first_line(message: &str) -> &str {
    message.trim().lines().next().unwrap_or_default()
}

pub fn command_text(command: &str, message: &str) -> String {
    match first_line(message) {
        "" => format!("sm {command}"),
        message => format!("sm {command} ({message})"),
    }
}

fn kind_of(kind: ChangeKind) -> (&'static str, Style) {
    match kind {
        ChangeKind::Added => ("새 파일", Style::Good),
        ChangeKind::Modified => ("고침", Style::Notice),
        ChangeKind::Deleted => ("지움", Style::Bad),
    }
}

pub fn kind(screen: &Screen, kind: ChangeKind) -> String {
    let (word, style) = kind_of(kind);
    screen.paint(style, &pad(word, 7))
}

pub fn count_changes(changes: &[Change]) -> String {
    let counts: Vec<String> = [ChangeKind::Added, ChangeKind::Modified, ChangeKind::Deleted]
        .into_iter()
        .map(|kind| {
            let count = changes.iter().filter(|change| change.kind == kind).count();
            (kind_of(kind).0, count)
        })
        .filter(|(_, count)| *count > 0)
        .map(|(word, count)| format!("{word} {count}"))
        .collect();
    format!("파일 {}개 ({})", changes.len(), counts.join(", "))
}

pub fn list_changes(screen: &mut Screen, repo: &Repo, changes: &[Change], most: usize) {
    for change in changes.iter().take(most) {
        let kind = kind(screen, change.kind);
        let path = repo.show_path(&change.path);
        screen.line(format!("  {kind}  {path}"));
    }

    say_how_many_more(screen, changes.len(), most);
}

pub fn list_paths<'a>(
    screen: &mut Screen,
    repo: &Repo,
    paths: impl ExactSizeIterator<Item = &'a WPath>,
    most: usize,
) {
    let count = paths.len();
    for path in paths.take(most) {
        let path = repo.show_path(path);
        screen.line(format!("  {path}"));
    }

    say_how_many_more(screen, count, most);
}

pub fn say_how_many_more(screen: &mut Screen, count: usize, most: usize) {
    if count > most {
        screen.line(format!("  그 밖에 {}개", count - most));
    }
}

pub fn say_links(screen: &mut Screen, repo: &Repo, links: &[WPath]) {
    if links.is_empty() {
        return;
    }

    screen.blank();
    screen.line(format!(
        "저장하지 않는 항목 {}개 (다른 곳을 가리키는 링크)",
        links.len()
    ));
    list_paths(screen, repo, links.iter(), FEW);
}

pub fn say_unreadable(screen: &mut Screen, repo: &Repo, unreadable: &[Unreadable]) {
    if unreadable.is_empty() {
        return;
    }

    screen.blank();
    screen.line(format!(
        "읽을 수 없는 파일 {}개 (바뀌었는지 알 수 없습니다)",
        unreadable.len()
    ));
    for closed in unreadable {
        let path = repo.show_path(&closed.path);
        screen.line(format!("  {path}: {}", closed.reason));
    }
}

pub const ONLY_TRACES: &str = "손상되었던 흔적이 있지만 잃은 내용은 없습니다.";

pub fn say_way_without_copy(screen: &mut Screen) {
    screen.line(
        "사본이 없으면 지금 폴더의 파일을 다른 곳에 복사해 두고, \
         .sm 폴더를 프로젝트 밖으로 옮긴 뒤 sm init으로 새로 시작할 수 있습니다.",
    );
}

pub fn when(screen: &Screen, at: &Timestamp) -> String {
    screen.paint(Style::Faint, &time::to_minute(at))
}

pub fn commit_row(screen: &Screen, entry: &LogEntry) -> String {
    let head = entry.is_head.then_some("HEAD");
    let names: Vec<&str> = head
        .into_iter()
        .chain(entry.branches.iter().map(String::as_str))
        .collect();
    let place = if names.is_empty() {
        String::new()
    } else {
        format!(
            "{}  ",
            screen.paint(Style::Place, &format!("({})", names.join(", ")))
        )
    };
    format!(
        "{}  {}  {place}{}",
        screen.paint(Style::Notice, &entry.id.short()),
        when(screen, &entry.commit.time),
        first_line(&entry.commit.message)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_line_up_with_hangul() {
        assert_eq!(width("새 파일"), 7);
        assert_eq!(pad("고침", 7), "고침   ");
        assert_eq!(pad("길다", 1), "길다");
    }

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(size(0), "0바이트");
        assert_eq!(size(1023), "1023바이트");
        assert_eq!(size(1024), "1.0KB");
        assert_eq!(size(1024 * 1024 - 1), "1.0MB");
        assert_eq!(size(16 * 1024 * 1024), "16.0MB");
        assert_eq!(size(5 << 40), "5.0TB");
        assert_eq!(size(u64::MAX), "16777216.0TB");
    }
}
