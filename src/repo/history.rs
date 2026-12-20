use std::collections::{BinaryHeap, HashMap, HashSet};

use super::names::find_commit;
use super::{Repo, head_commit};
use crate::Result;
use crate::store::{Commit, Id, Ref, State, Store};
use crate::work::find_matching;
use crate::wpath::WPath;

#[derive(Debug, Clone, Default)]
pub struct LogOptions {
    pub from: Option<String>,
    pub paths: Vec<WPath>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    pub id: Id,
    pub commit: Commit,
    pub branches: Vec<String>,
    pub is_head: bool,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Waiting {
    unix_ms: i64,
    found_before: std::cmp::Reverse<usize>,
    id: Id,
}

struct Walk<'a> {
    store: &'a Store,
    waiting: BinaryHeap<Waiting>,
    found: HashMap<Id, Option<Commit>>,
}

impl Walk<'_> {
    fn add(&mut self, id: Id) -> Result<()> {
        if self.found.contains_key(&id) {
            return Ok(());
        }

        let commit: Commit = self.store.read(&id)?;
        self.waiting.push(Waiting {
            unix_ms: commit.time.unix_ms,
            found_before: std::cmp::Reverse(self.found.len()),
            id,
        });
        self.found.insert(id, Some(commit));
        Ok(())
    }

    fn next(&mut self) -> Option<(Id, Commit)> {
        let id = self.waiting.pop()?.id;
        let commit = self.found.get_mut(&id)?.take()?;
        Some((id, commit))
    }
}

type Targets = Vec<Vec<(Vec<u16>, Ref)>>;

struct PathHistory<'a> {
    store: &'a Store,
    paths: &'a [WPath],
    known: HashMap<Id, Targets>,
}

impl PathHistory<'_> {
    fn targets(&mut self, tree: Id) -> Result<&Targets> {
        if !self.known.contains_key(&tree) {
            let find = |path| {
                let found = find_matching(self.store, tree, path)?.into_iter();
                Ok(found.map(|(path, target)| (path.fold(), target)).collect())
            };
            let targets = self.paths.iter().map(find).collect::<Result<_>>()?;
            self.known.insert(tree, targets);
        }

        Ok(&self.known[&tree])
    }

    fn is_changed_by(&mut self, commit: &Commit) -> Result<bool> {
        let targets = self.targets(commit.tree)?.clone();
        if commit.parents.is_empty() {
            return Ok(targets.iter().any(|found| !found.is_empty()));
        }

        for parent in &commit.parents {
            let parent_tree = self.store.read::<Commit>(parent)?.tree;
            if *self.targets(parent_tree)? == targets {
                return Ok(false);
            }
        }

        Ok(true)
    }
}

impl Repo {
    pub fn log(
        &self,
        options: &LogOptions,
        show: &mut dyn FnMut(LogEntry) -> Result<bool>,
    ) -> Result<()> {
        let reading = self.read()?;
        let head = head_commit(&reading.state)?;
        let start = match &options.from {
            Some(name) => find_commit(&reading.store, &reading.state, name)?,
            None if head.is_none() => return Ok(()),
            None => head,
        };
        let names = branch_names(&reading.state);
        let mut history = PathHistory {
            store: &reading.store,
            paths: &options.paths,
            known: HashMap::new(),
        };
        let mut walk = Walk {
            store: &reading.store,
            waiting: BinaryHeap::new(),
            found: HashMap::new(),
        };
        let mut left = options.limit.unwrap_or(usize::MAX);
        walk.add(start)?;
        while left > 0
            && let Some((id, commit)) = walk.next()
        {
            let is_shown = options.paths.is_empty() || history.is_changed_by(&commit)?;
            let parents = commit.parents.clone();
            if is_shown {
                left -= 1;
                let wants_more = show(LogEntry {
                    id,
                    commit,
                    branches: names.get(&id).cloned().unwrap_or_default(),
                    is_head: id == head,
                })?;
                if !wants_more {
                    return Ok(());
                }
            }

            if left > 0 {
                for parent in parents {
                    walk.add(parent)?;
                }
            }
        }

        Ok(())
    }
}

pub fn branch_names(state: &State) -> HashMap<Id, Vec<String>> {
    let mut names: HashMap<Id, Vec<String>> = HashMap::new();
    for branch in &state.branches {
        names
            .entry(branch.commit)
            .or_default()
            .push(branch.name.clone());
    }

    names
}

pub fn ancestors(
    store: &Store,
    starts: impl IntoIterator<Item = Id>,
) -> Result<HashMap<Id, Vec<Id>>> {
    let mut found = HashMap::new();
    let mut waiting: Vec<Id> = starts.into_iter().collect();
    while let Some(id) = waiting.pop() {
        if id.is_none() || found.contains_key(&id) {
            continue;
        }

        let parents = store.read::<Commit>(&id)?.parents;
        waiting.extend(&parents);
        found.insert(id, parents);
    }

    Ok(found)
}

pub fn merge_bases(store: &Store, ours: Id, theirs: Id) -> Result<Vec<Id>> {
    let our_ancestors = ancestors(store, [ours])?;
    let their_ancestors = ancestors(store, [theirs])?;
    let common = || {
        our_ancestors
            .iter()
            .filter(|(id, _)| their_ancestors.contains_key(id))
    };
    let passed: HashSet<&Id> = common().flat_map(|(_, parents)| parents).collect();
    let mut bases: Vec<Id> = common()
        .map(|(id, _)| *id)
        .filter(|id| !passed.contains(id))
        .collect();
    bases.sort();
    Ok(bases)
}
