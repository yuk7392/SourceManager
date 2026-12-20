use std::sync::atomic::{AtomicBool, Ordering};

use crate::text::wildcard;
use crate::wpath::{SEPARATOR, WPath};

struct Wanted {
    path: WPath,
    folded: Vec<u16>,
    has_wildcard: bool,
    is_matched: AtomicBool,
}

impl Wanted {
    fn covers(&self, folded: &[u16]) -> bool {
        const SLASH: u16 = SEPARATOR as u16;
        if !self.has_wildcard {
            return folded
                .strip_prefix(self.folded.as_slice())
                .is_some_and(|rest| rest.first().is_none_or(|&unit| unit == SLASH));
        }

        let mut names = folded.split(|&unit| unit == SLASH);
        self.folded.split(|&unit| unit == SLASH).all(|pattern| {
            names
                .next()
                .is_some_and(|name| wildcard::matches(pattern, name))
        })
    }
}

pub struct Selection {
    wanted: Vec<Wanted>,
}

impl Selection {
    pub fn new(paths: &[WPath]) -> Self {
        Self {
            wanted: paths
                .iter()
                .map(|path| {
                    let folded = path.fold();
                    Wanted {
                        path: path.clone(),
                        has_wildcard: wildcard::is_wildcard(&folded),
                        folded,
                        is_matched: AtomicBool::new(false),
                    }
                })
                .collect(),
        }
    }

    pub fn everything() -> Self {
        Self::new(&[WPath::root()])
    }

    pub fn contains(&self, path: &WPath) -> bool {
        let mut folded = None;
        let mut is_contained = false;
        for wanted in &self.wanted {
            let is_inside = path.is_inside(&wanted.path)
                || wanted.covers(folded.get_or_insert_with(|| path.fold()));
            if is_inside {
                wanted.is_matched.store(true, Ordering::Relaxed);
                is_contained = true;
            }
        }

        is_contained
    }

    pub fn unmatched(&self) -> Vec<WPath> {
        self.wanted
            .iter()
            .filter(|wanted| !wanted.is_matched.load(Ordering::Relaxed) && !wanted.path.is_root())
            .map(|wanted| wanted.path.clone())
            .collect()
    }

    pub fn roots(&self) -> impl Iterator<Item = &WPath> {
        self.wanted.iter().map(|wanted| &wanted.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards_stay_within_one_folder_and_take_whole_folders() {
        let path = |text: &str| WPath::from_bytes(text.into()).unwrap();
        let cases = [
            ("*.txt", "a.TXT", true),
            ("*.txt", "in/a.txt", false),
            ("*", "in/a.txt", true),
            ("i?/*.txt", "in/a.txt", true),
            ("i?/*.txt", "in/a.md", false),
            ("한*", "한글/안/a", true),
            ("in", "IN/a", true),
            ("in", "inside", false),
        ];
        for (typed, saved, expected) in cases {
            let selection = Selection::new(&[path(typed)]);
            assert_eq!(
                selection.contains(&path(saved)),
                expected,
                "{typed} {saved}"
            );
            assert_eq!(selection.unmatched().is_empty(), expected, "{typed}");
        }
    }
}
