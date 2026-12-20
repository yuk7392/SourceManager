use std::collections::HashSet;
use std::fs;
use std::path::Path;

use super::Repo;
use super::transaction::{Plan, steps_to};
use crate::text::decode::{Encoding, detect};
use crate::text::ignore::IgnoreSet;
use crate::work::{Entry, Listing, Place, Surroundings, list_files};
use crate::wpath::WPath;
use crate::{Error, ErrorKind, Result};

const IGNORE_FILE: &[u8] = b".smignore";
const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgnoreOutcome {
    pub added: Vec<String>,
    pub already_present: Vec<String>,
    pub still_saved: Vec<WPath>,
}

impl Repo {
    pub fn ignore<S: AsRef<str>>(&self, patterns: &[S]) -> Result<IgnoreOutcome> {
        let patterns: Vec<String> = patterns
            .iter()
            .map(|pattern| self.rule_of(pattern.as_ref()))
            .collect::<Result<_>>()?;
        if patterns.is_empty() {
            return Err(Error::new(
                ErrorKind::Usage,
                "제외할 파일이나 패턴을 적으세요.",
            ));
        }

        let transaction = self.begin()?;
        let path = WPath::root().join(IGNORE_FILE).unwrap_or_default();
        let path = match Surroundings::new(transaction.folder()).look(&path)? {
            Place::File(actual) => actual,
            _ => path,
        };
        let file = transaction
            .files_at(std::slice::from_ref(&path), &HashSet::new(), None)?
            .remove(0);
        let content = match file.and_then(|file| file.content) {
            Some(content) => transaction.writer().read_file_to_vec(&content)?,
            None => Vec::new(),
        };
        let encoding = detect(&content);
        let is_unsafe_mix =
            encoding == Encoding::Cp949 && !patterns.iter().all(|pattern| pattern.is_ascii());
        let is_text = matches!(
            encoding,
            Encoding::Utf8 | Encoding::Utf8Bom | Encoding::Cp949
        );
        if !is_text || is_unsafe_mix {
            return Err(Error::stopped(
                ".smignore가 UTF-8이 아니라서 규칙을 더하지 않았습니다.\n\
                 편집기에서 UTF-8로 저장한 뒤 다시 실행하세요.",
            ));
        }

        let present: HashSet<&[u8]> = content
            .strip_prefix(UTF8_BOM)
            .unwrap_or(&content)
            .split(|&byte| byte == b'\n')
            .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
            .collect();
        let mut added: Vec<String> = Vec::new();
        let mut already_present = Vec::new();
        for pattern in patterns {
            if present.contains(pattern.as_bytes()) {
                already_present.push(pattern);
            } else if !added.contains(&pattern) {
                added.push(pattern);
            }
        }

        let mut rules = IgnoreSet::new();
        rules.push_file(b"", added.join("\n").as_bytes());
        let still_saved = list_files(transaction.writer(), transaction.head_tree()?)?
            .into_iter()
            .map(|(path, _)| path)
            .filter(|path| rules.is_ignored(path.as_bytes(), false))
            .collect();
        let outcome = IgnoreOutcome {
            added,
            already_present,
            still_saved,
        };
        if outcome.added.is_empty() {
            return Ok(outcome);
        }

        let longer = append_lines(content, &outcome.added);
        let longer = transaction.writer().put_file(&mut longer.as_slice())?;
        let now = Listing {
            entries: vec![Entry {
                path: path.clone(),
                head: None,
                file,
            }],
            ..Listing::empty()
        };
        let steps = steps_to(&now, [(path, Some(longer))]);
        let state = transaction.state().clone();
        transaction.commit(Plan {
            command: "ignore".to_owned(),
            message: outcome.added.join(" "),
            state,
            steps,
            listing: None,
        })?;
        Ok(outcome)
    }

    fn rule_of(&self, typed: &str) -> Result<String> {
        let pattern = if self.is_name_with_brackets(typed) {
            tidy(&escape_brackets(&typed.replace('\\', "/")))?
        } else {
            tidy(typed)?
        };
        if !is_path(typed) {
            return Ok(pattern);
        }

        let path = self.path(Path::new(typed))?;
        if path.is_root() {
            return Err(Error::new(
                ErrorKind::Usage,
                format!("프로젝트 폴더 전체는 제외할 수 없습니다: {typed}"),
            ));
        }

        let end = if typed.ends_with(['/', '\\']) {
            "/"
        } else {
            ""
        };
        Ok(format!("/{}{end}", as_literal(&path)))
    }

    fn is_name_with_brackets(&self, typed: &str) -> bool {
        let is_there = |dir: &Path| {
            let place = dir.join(typed.trim_start_matches(['/', '\\']));
            fs::symlink_metadata(place).is_ok()
        };
        typed.contains(['[', ']']) && (is_there(&self.start) || is_there(&self.root))
    }
}

fn escape_brackets(text: &str) -> String {
    text.replace('[', r"\[").replace(']', r"\]")
}

fn is_path(typed: &str) -> bool {
    let first = typed.split(['/', '\\']).next().unwrap_or_default();
    let has_drive = matches!(first.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic());
    matches!(first, "." | "..") || has_drive || typed.starts_with(r"\\")
}

fn as_literal(path: &WPath) -> String {
    let text = path.to_string();
    let solid = text.trim_end_matches(' ');
    let spaces = text.len() - solid.len();
    escape_brackets(solid) + &r"\ ".repeat(spaces)
}

fn append_lines(mut content: Vec<u8>, lines: &[String]) -> Vec<u8> {
    let first_line = content.split_inclusive(|&byte| byte == b'\n').next();
    let newline: &[u8] = match first_line {
        Some(line) if line.ends_with(b"\r\n") => b"\r\n",
        _ => b"\n",
    };
    let is_bare = content.is_empty() || content == UTF8_BOM;
    if !is_bare && !content.ends_with(b"\n") {
        content.extend_from_slice(newline);
    }

    for line in lines {
        content.extend_from_slice(line.as_bytes());
        content.extend_from_slice(newline);
    }

    content
}

fn tidy(typed: &str) -> Result<String> {
    if typed.contains(['\n', '\r', '\0']) || typed.trim().is_empty() {
        return Err(Error::new(
            ErrorKind::Usage,
            format!("제외 규칙으로 쓸 수 없습니다: {typed:?}"),
        ));
    }

    let mut pattern = String::new();
    let mut letters = typed.chars().peekable();
    while let Some(letter) = letters.next() {
        let is_escape = letters
            .peek()
            .is_some_and(|next| matches!(next, '*' | '?' | '[' | ']' | '#' | '!' | ' '));
        pattern.push(if letter == '\\' && !is_escape {
            '/'
        } else {
            letter
        });
    }

    if pattern.starts_with('#') {
        pattern.insert(0, '\\');
    }

    Ok(pattern)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_windows_paths_become_patterns() {
        let tidied = |typed: &str| tidy(typed).ok();
        assert_eq!(tidied("*.log").unwrap(), "*.log");
        assert_eq!(tidied(r"build\").unwrap(), "build/");
        assert_eq!(tidied(r"a\[1\].txt").unwrap(), r"a\[1\].txt");
        assert_eq!(tidied("#1.txt").unwrap(), r"\#1.txt");
        assert_eq!(tidied(" "), None);
        assert_eq!(tidied("a\nb"), None);
    }

    #[test]
    fn typed_paths_are_told_from_patterns() {
        for path in [".", "..", r".\a", "./a", r"..\a", "c:", r"C:\a", r"\\pc\a"] {
            assert!(is_path(path), "{path}");
        }

        for pattern in [
            ".env", "..a/b", "a/./b", "/a", r"\a", "*.log", "[a]:b", "é:",
        ] {
            assert!(!is_path(pattern), "{pattern}");
        }

        let path = WPath::from_bytes("a [b]/#c  ".into()).unwrap();
        assert_eq!(as_literal(&path), r"a \[b\]/#c\ \ ");
        let mut rules = IgnoreSet::new();
        rules.push_file(b"", format!("/{}", as_literal(&path)).as_bytes());
        assert!(rules.is_ignored(path.as_bytes(), false));
        assert!(!rules.is_ignored(b"a [b]/#c", false));
    }

    #[test]
    fn added_lines_follow_the_file() {
        let added = |content: &[u8]| append_lines(content.to_vec(), &["x".to_owned()]);
        assert_eq!(added(b""), b"x\n");
        assert_eq!(added(b"a"), b"a\nx\n");
        assert_eq!(added(b"a\r\nb"), b"a\r\nb\r\nx\r\n");
        assert_eq!(added(UTF8_BOM), b"\xEF\xBB\xBFx\n");
    }
}
