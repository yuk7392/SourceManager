use std::ffi::OsString;
use std::fmt;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};

use crate::win;

pub const SEPARATOR: u8 = b'/';

pub fn from_wide(units: &[u16]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(units.len());
    let mut encoded = [0; 4];
    for decoded in char::decode_utf16(units.iter().copied()) {
        match decoded {
            Ok(character) => {
                bytes.extend_from_slice(character.encode_utf8(&mut encoded).as_bytes());
            }
            Err(lone) => {
                let unit = lone.unpaired_surrogate();
                bytes.extend_from_slice(&[
                    0xE0 | (unit >> 12) as u8,
                    0x80 | (unit >> 6 & 0x3F) as u8,
                    0x80 | (unit & 0x3F) as u8,
                ]);
            }
        }
    }

    bytes
}

pub fn to_wide(bytes: &[u8]) -> Option<Vec<u16>> {
    let mut units: Vec<u16> = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    let mut follows_high_surrogate = false;

    while let Some(&first) = rest.first() {
        let (length, initial) = match first {
            0x00..=0x7F => (1, first as u32),
            0xC2..=0xDF => (2, first as u32 & 0x1F),
            0xE0..=0xEF => (3, first as u32 & 0x0F),
            0xF0..=0xF4 => (4, first as u32 & 0x07),
            _ => return None,
        };
        let mut value = initial;
        for &byte in rest.get(1..length)? {
            if byte & 0xC0 != 0x80 {
                return None;
            }

            value = value << 6 | (byte & 0x3F) as u32;
        }

        let is_shortest = match length {
            3 => value >= 0x800,
            4 => (0x1_0000..=0x10_FFFF).contains(&value),
            _ => true,
        };
        let is_split_pair =
            follows_high_surrogate && length == 3 && (0xDC00..0xE000).contains(&value);
        if !is_shortest || is_split_pair {
            return None;
        }

        follows_high_surrogate = length == 3 && (0xD800..0xDC00).contains(&value);
        if length == 4 {
            let offset = value - 0x1_0000;
            units.push(0xD800 | (offset >> 10) as u16);
            units.push(0xDC00 | (offset & 0x3FF) as u16);
        } else {
            units.push(value as u16);
        }

        rest = &rest[length..];
    }

    Some(units)
}

pub fn is_valid_name(name: &[u8]) -> bool {
    let has_reserved_byte = name
        .iter()
        .any(|byte| matches!(byte, 0 | b'/' | b'\\' | b':'));
    !name.is_empty()
        && name != b"."
        && name != b".."
        && !has_reserved_byte
        && to_wide(name).is_some()
}

pub fn fold(bytes: &[u8]) -> Vec<u16> {
    match to_wide(bytes) {
        Some(units) => units.into_iter().map(win::upcase).collect(),
        None => bytes.iter().map(|&byte| byte as u16).collect(),
    }
}

pub fn to_display(bytes: &[u8]) -> String {
    match to_wide(bytes) {
        Some(units) => String::from_utf16_lossy(&units),
        None => String::from_utf8_lossy(bytes).into_owned(),
    }
}

pub fn quote_for_shell(text: String) -> String {
    if text.contains(['$', '`']) {
        return format!("'{}'", text.replace('\'', "''"));
    }

    let is_split_by_shells =
        |letter: char| letter.is_whitespace() || "&()',;{}@#%^=+!".contains(letter);
    if text.contains(is_split_by_shells) {
        format!("\"{text}\"")
    } else {
        text
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WPath(Vec<u8>);

impl WPath {
    pub fn root() -> Self {
        Self::default()
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Option<Self> {
        let is_valid =
            bytes.is_empty() || bytes.split(|&byte| byte == SEPARATOR).all(is_valid_name);
        is_valid.then_some(Self(bytes))
    }

    pub fn from_relative(path: &Path) -> Option<Self> {
        let mut joined = Self::root();
        for component in path.components() {
            match component {
                Component::CurDir => continue,
                Component::Normal(name) => {
                    let units: Vec<u16> = name.encode_wide().collect();
                    joined = joined.join(&from_wide(&units))?;
                }
                _ => return None,
            }
        }

        Some(joined)
    }

    pub fn is_root(&self) -> bool {
        self.0.is_empty()
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }

    pub fn join(&self, name: &[u8]) -> Option<Self> {
        if !is_valid_name(name) {
            return None;
        }

        let mut bytes = Vec::with_capacity(self.0.len() + 1 + name.len());
        if !self.is_root() {
            bytes.extend_from_slice(&self.0);
            bytes.push(SEPARATOR);
        }

        bytes.extend_from_slice(name);
        Some(Self(bytes))
    }

    pub fn components(&self) -> impl DoubleEndedIterator<Item = &[u8]> {
        self.0
            .split(|&byte| byte == SEPARATOR)
            .filter(|name| !name.is_empty())
    }

    pub fn name(&self) -> &[u8] {
        self.components().next_back().unwrap_or_default()
    }

    pub fn parent(&self) -> Option<Self> {
        if self.is_root() {
            return None;
        }

        let end = self.0.iter().rposition(|&byte| byte == SEPARATOR);
        Some(Self(self.0[..end.unwrap_or(0)].to_vec()))
    }

    pub fn is_inside(&self, dir: &WPath) -> bool {
        dir.is_root()
            || self
                .0
                .strip_prefix(dir.as_bytes())
                .is_some_and(|rest| rest.first().is_none_or(|&byte| byte == SEPARATOR))
    }

    pub fn fold(&self) -> Vec<u16> {
        fold(&self.0)
    }

    pub fn is_same_file_name(&self, other: &WPath) -> bool {
        self == other || self.fold() == other.fold()
    }

    pub fn shown_from(&self, dir: &WPath) -> String {
        let is_same = |(left, right): &(&[u8], &[u8])| left == right || fold(left) == fold(right);
        let shared = self
            .components()
            .zip(dir.components())
            .take_while(is_same)
            .count();
        let climbs = dir.components().count() - shared;
        let names: Vec<String> = std::iter::repeat_n("..".to_owned(), climbs)
            .chain(self.components().skip(shared).map(to_display))
            .collect();
        quote_for_shell(match names.first() {
            None => ".".to_owned(),
            Some(first) if first.starts_with('-') => format!("./{}", names.join("/")),
            Some(_) => names.join("/"),
        })
    }

    pub fn under(&self, root: &Path) -> PathBuf {
        let mut path = root.to_path_buf();
        for name in self.components() {
            let units = to_wide(name).unwrap_or_default();
            path.push(OsString::from_wide(&units));
        }

        path
    }
}

impl fmt::Display for WPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&to_display(&self.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_utf16_sequence_round_trips() {
        for unit in 0..=u16::MAX {
            let units = [unit];
            assert_eq!(to_wide(&from_wide(&units)).unwrap(), units);
        }

        let samples: [&[u16]; 6] = [
            &[0xD83D, 0xDE00],
            &[0xDE00, 0xD83D],
            &[0xD83D, 0xD83D, 0xDE00, 0xDE00],
            &[0x41, 0xD800, 0x42],
            &[0xDBFF, 0xDFFF, 0xDBFF],
            &[],
        ];
        for units in samples {
            assert_eq!(to_wide(&from_wide(units)).unwrap(), units);
        }

        assert_eq!(from_wide(&[0xD83D, 0xDE00]), "😀".as_bytes());
    }

    #[test]
    fn text_matches_utf8() {
        for text in ["", "abc", "한글 경로/é", "😀a"] {
            let units: Vec<u16> = text.encode_utf16().collect();
            assert_eq!(from_wide(&units), text.as_bytes());
            assert_eq!(to_wide(text.as_bytes()).unwrap(), units);
        }
    }

    #[test]
    fn malformed_bytes_are_refused() {
        let samples: [&[u8]; 9] = [
            &[0x80],
            &[0xC0, 0x80],
            &[0xC2],
            &[0xE0, 0x80, 0x80],
            &[0xE3, 0x81],
            &[0xF0, 0x80, 0x80, 0x80],
            &[0xF4, 0x90, 0x80, 0x80],
            &[0xED, 0xA0, 0xBD, 0xED, 0xB8, 0x80],
            &[0xFF],
        ];
        for bytes in samples {
            assert_eq!(to_wide(bytes), None, "{bytes:x?}");
        }
    }

    #[test]
    fn unsafe_names_are_refused() {
        let refused = [
            "..", "a/..", "/a", "a/", "a//b", ".", "a\\b", "c:", "a:b", "a\0b",
        ];
        for path in refused {
            assert_eq!(WPath::from_bytes(path.into()), None, "{path}");
        }

        assert!(WPath::from_bytes("a/b.txt/한글".into()).is_some());
        assert!(WPath::root().join(b"..").is_none());
    }

    #[test]
    fn path_parts() {
        let path = WPath::from_bytes("a/bc/d.txt".into()).unwrap();
        assert_eq!(path.name(), b"d.txt");
        let parent = path.parent().unwrap();
        assert_eq!(parent.as_bytes(), b"a/bc");
        assert!(path.is_inside(&parent));
        assert!(path.is_inside(&path));
        assert!(path.is_inside(&WPath::root()));
        assert!(!path.is_inside(&WPath::from_bytes("a/b".into()).unwrap()));
        assert_eq!(
            WPath::from_bytes("a".into()).unwrap().parent(),
            Some(WPath::root())
        );
        assert_eq!(WPath::root().parent(), None);
        assert_eq!(
            path.under(Path::new(r"\\?\C:\x")),
            Path::new(r"\\?\C:\x\a\bc\d.txt")
        );
        assert_eq!(WPath::from_relative(Path::new(r".\a\bc/d.txt")), Some(path));
        assert_eq!(WPath::from_relative(Path::new(r"..\a")), None);
        assert_eq!(WPath::from_relative(Path::new(r"C:\a")), None);
    }

    #[test]
    fn shown_paths_can_be_typed_back() {
        let shown = |path: &str, dir: &str| {
            let path = WPath::from_bytes(path.into()).unwrap();
            path.shown_from(&WPath::from_bytes(dir.into()).unwrap())
        };
        assert_eq!(shown("a/b.txt", ""), "a/b.txt");
        assert_eq!(shown("a/b.txt", "A"), "b.txt");
        assert_eq!(shown("a/b.txt", "a/c/d"), "../../b.txt");
        assert_eq!(shown("a", "a"), ".");
        assert_eq!(shown("", "a"), "..");
        assert_eq!(shown("ab", "a"), "../ab");
        assert_eq!(shown("-x", ""), "./-x");
        assert_eq!(shown("a/내 문서.txt", "a"), "\"내 문서.txt\"");
        assert_eq!(shown("a,b", ""), "\"a,b\"");
    }

    #[test]
    fn folding_agrees_with_windows_for_every_unit() {
        let mut changed = 0;
        for unit in 1..=u16::MAX {
            let upper = win::upcase(unit);
            assert!(win::equal_ignoring_case(&[unit], &[upper]), "{unit:#x}");
            assert_eq!(win::upcase(upper), upper, "{unit:#x}");
            changed += (upper != unit) as u32;
        }

        assert!(changed > 900, "{changed}");
        for (left, right) in [("ß", "SS"), ("K", "k"), ("ı", "I"), ("ſ", "s")] {
            let left_units: Vec<u16> = left.encode_utf16().collect();
            let right_units: Vec<u16> = right.encode_utf16().collect();
            assert_eq!(
                fold(left.as_bytes()) == fold(right.as_bytes()),
                win::equal_ignoring_case(&left_units, &right_units),
                "{left}"
            );
        }

        assert_eq!(fold("Straße/É가".as_bytes()), fold("STRAßE/é가".as_bytes()));
    }

    #[test]
    #[ignore = "creates one file per UTF-16 unit"]
    fn folding_agrees_with_the_file_system() {
        use std::collections::HashSet;
        use std::fs::OpenOptions;

        let root = std::env::temp_dir().join(format!("sm-fold-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let mut folded = HashSet::new();
        let mut mismatched = Vec::new();
        let mut created = 0;
        for unit in 0x20..=u16::MAX {
            if b"\"*/:<>?\\|".contains(&(unit.min(255) as u8)) && unit < 0x80 {
                continue;
            }

            let name = [b'x' as u16, unit, b'x' as u16];
            let path = win::verbatim(&root)
                .unwrap()
                .join(OsString::from_wide(&name));
            let is_new_to_disk = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
                .is_ok();
            let is_new_to_us = folded.insert(fold(&from_wide(&name)));
            created += is_new_to_disk as u32;
            if is_new_to_disk != is_new_to_us {
                mismatched.push(unit);
            }
        }

        std::fs::remove_dir_all(&root).unwrap();
        println!("created {created}, mismatched {mismatched:x?}");
        assert!(mismatched.is_empty());
    }
}
