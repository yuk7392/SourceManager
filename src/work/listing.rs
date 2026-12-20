use std::collections::BTreeMap;

use super::trees::{diff_trees, list_files};
use crate::Result;
use crate::store::{Id, Ref, Store};
use crate::wpath::WPath;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    pub size: u64,
    pub write_time: i64,
    pub change_time: i64,
    pub file_id: u64,
}

impl Stat {
    pub fn last_change(&self) -> i64 {
        self.write_time.max(self.change_time)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkFile {
    pub stat: Stat,
    pub attributes: u32,
    pub content: Option<Ref>,
    pub is_settled: bool,
    pub is_linked: bool,
    pub is_remembered: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: WPath,
    pub head: Option<Ref>,
    pub file: Option<WorkFile>,
}

impl Entry {
    pub fn content(&self) -> Option<Ref> {
        self.file.and_then(|file| file.content)
    }

    pub fn is_same_as_head(&self) -> bool {
        match (&self.head, &self.file) {
            (None, None) => true,
            (Some(head), Some(file)) => file.content == Some(*head),
            _ => false,
        }
    }

    pub fn needs_comparison(&self) -> bool {
        matches!(
            (&self.head, &self.file),
            (Some(head), Some(file)) if file.content.is_none() && file.stat.size == head.size
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    pub tree: Id,
    pub entries: Vec<Entry>,
}

#[derive(Default)]
struct Patch {
    head: Option<Option<Ref>>,
    file: Option<Option<WorkFile>>,
}

impl Listing {
    pub fn empty() -> Self {
        Self {
            tree: Id::NONE,
            entries: Vec::new(),
        }
    }

    pub fn find(&self, path: &WPath) -> Option<&Entry> {
        self.entries
            .binary_search_by(|entry| entry.path.cmp(path))
            .ok()
            .map(|index| &self.entries[index])
    }

    pub fn move_to(&mut self, store: &Store, tree: Id) -> Result<()> {
        if self.tree == tree {
            return Ok(());
        }

        if self.entries.is_empty() {
            self.entries = list_files(store, tree)?
                .into_iter()
                .map(|(path, head)| Entry {
                    path,
                    head: Some(head),
                    file: None,
                })
                .collect();
            self.tree = tree;
            return Ok(());
        }

        let changes = match diff_trees(store, self.tree, tree) {
            Ok(changes) => changes
                .into_iter()
                .map(|change| (change.path, change.after))
                .collect(),
            Err(_) => {
                let mut heads: BTreeMap<WPath, Option<Ref>> = self
                    .entries
                    .iter()
                    .map(|entry| (entry.path.clone(), None))
                    .collect();
                for (path, head) in list_files(store, tree)? {
                    heads.insert(path, Some(head));
                }

                heads.into_iter().collect()
            }
        };
        self.patch(changes, Vec::new());
        self.tree = tree;
        Ok(())
    }

    pub fn patch(
        &mut self,
        heads: Vec<(WPath, Option<Ref>)>,
        files: Vec<(WPath, Option<WorkFile>)>,
    ) {
        if heads.is_empty() && files.is_empty() {
            return;
        }

        let mut patches: BTreeMap<WPath, Patch> = BTreeMap::new();
        for (path, head) in heads {
            patches.entry(path).or_default().head = Some(head);
        }

        for (path, file) in files {
            patches.entry(path).or_default().file = Some(file);
        }

        for entry in &mut self.entries {
            if patches.is_empty() {
                break;
            }

            if let Some(patch) = patches.remove(&entry.path) {
                entry.head = patch.head.unwrap_or(entry.head);
                entry.file = patch.file.unwrap_or(entry.file);
            }
        }

        let added = patches.into_iter().map(|(path, patch)| Entry {
            path,
            head: patch.head.flatten(),
            file: patch.file.flatten(),
        });
        self.entries.extend(added);
        self.entries
            .retain(|entry| entry.head.is_some() || entry.file.is_some());
        self.entries
            .sort_by(|left, right| left.path.cmp(&right.path));
    }
}
