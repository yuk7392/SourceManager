use std::sync::atomic::{AtomicBool, Ordering};

use crate::wpath::{SEPARATOR, WPath};

struct Wanted {
    path: WPath,
    folded: Vec<u16>,
    is_matched: AtomicBool,
}

pub struct Selection {
    wanted: Vec<Wanted>,
}

impl Selection {
    pub fn new(paths: &[WPath]) -> Self {
        Self {
            wanted: paths
                .iter()
                .map(|path| Wanted {
                    path: path.clone(),
                    folded: path.fold(),
                    is_matched: AtomicBool::new(false),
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
            let is_inside = path.is_inside(&wanted.path) || {
                let folded = folded.get_or_insert_with(|| path.fold());
                folded
                    .strip_prefix(wanted.folded.as_slice())
                    .is_some_and(|rest| rest.first().is_none_or(|&unit| unit == SEPARATOR as u16))
            };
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
