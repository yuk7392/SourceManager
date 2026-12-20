use std::collections::{HashMap, HashSet};

use super::{Repo, head_commit, tree_of};
use crate::store::{
    CheckReport, ChunkList, Commit, Id, JournalState, Kind, Object, Op, Ref, RefKind, State, Store,
    Tree, parallel_map,
};
use crate::wpath::WPath;
use crate::{ErrorKind, Result};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Owner {
    Commit { id: Id, message: String },
    Shelf { branch: String },
    Command { id: Id, message: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Affected {
    pub owner: Owner,
    pub path: Option<WPath>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyReport {
    pub check: CheckReport,
    pub commits: usize,
    pub commands: usize,
    pub affected: Vec<Affected>,
    pub is_sound: bool,
    pub is_present_state_lost: bool,
}

struct Links<'a> {
    store: &'a Store,
    dirs: HashMap<Id, Vec<(Vec<u8>, Ref)>>,
    bad: HashSet<Ref>,
    tainted: HashSet<Id>,
}

impl Repo {
    pub fn verify(&self, progress: &mut dyn FnMut(u64, u64)) -> Result<VerifyReport> {
        let store = self.read_store()?;
        let check = store.check(progress)?;
        let mut walk = Walk {
            store: &store,
            commits: HashMap::new(),
            shelves: HashSet::new(),
            commands: Vec::new(),
            files: Vec::new(),
            affected: Vec::new(),
        };
        walk.follow_commands()?;
        walk.follow_commits()?;

        let trees = walk
            .commits
            .values()
            .flatten()
            .map(|commit| commit.tree)
            .chain(walk.shelves.iter().map(|(_, tree)| *tree));
        let files = walk.files.iter().map(|(_, _, content)| *content);
        let lost: HashSet<Id> = check
            .damages
            .iter()
            .filter(|damage| damage.is_lost)
            .filter_map(|damage| damage.id)
            .collect();
        let present_tree = self
            .read()
            .and_then(|reading| tree_of(&reading.store, head_commit(&reading.state)?));
        let links = Links::check(&store, &lost, trees, files)?;
        walk.name_affected(&links);
        Ok(VerifyReport {
            is_sound: !check.has_losses() && walk.affected.is_empty(),
            is_present_state_lost: present_tree.is_err(),
            check,
            commits: walk.commits.len(),
            commands: walk.commands.len(),
            affected: walk.affected,
        })
    }
}

struct Walk<'a> {
    store: &'a Store,
    commits: HashMap<Id, Option<Commit>>,
    shelves: HashSet<(String, Id)>,
    commands: Vec<Id>,
    files: Vec<(Owner, WPath, Ref)>,
    affected: Vec<Affected>,
}

fn read_or_damaged<T: Object>(store: &Store, id: &Id) -> Result<Option<T>> {
    match store.read(id) {
        Ok(object) => Ok(Some(object)),
        Err(error) if error.kind == ErrorKind::Damaged => Ok(None),
        Err(error) => Err(error),
    }
}

impl Walk<'_> {
    fn follow_commands(&mut self) -> Result<()> {
        let mut seen_states = HashSet::new();
        let mut next = match self.store.journal() {
            JournalState::Interrupted(journal) => journal.op,
            _ => self.store.head().op,
        };
        while !next.is_none() {
            let id = next;
            self.commands.push(id);
            let Some(op) = read_or_damaged::<Op>(self.store, &id)? else {
                self.affected.push(Affected {
                    owner: Owner::Command {
                        id,
                        message: String::new(),
                    },
                    path: None,
                });
                return Ok(());
            };
            let owner = Owner::Command {
                id,
                message: op.message,
            };
            for change in op.changes {
                for value in [change.before, change.after].into_iter().flatten() {
                    let file = (owner.clone(), change.path.clone(), value.content);
                    self.files.push(file);
                }
            }

            for state in [op.state_before, op.state_after] {
                if !state.is_none() && seen_states.insert(state) {
                    self.follow_state(&owner, state)?;
                }
            }

            next = op.previous;
        }

        Ok(())
    }

    fn follow_state(&mut self, owner: &Owner, id: Id) -> Result<()> {
        let Some(state) = read_or_damaged::<State>(self.store, &id)? else {
            self.affected.push(Affected {
                owner: owner.clone(),
                path: None,
            });
            return Ok(());
        };
        for branch in state.branches {
            if !branch.commit.is_none() {
                self.commits.entry(branch.commit).or_default();
            }

            if !branch.shelf.is_none() {
                self.shelves.insert((branch.name, branch.shelf));
            }
        }

        let Some(merge) = state.merge else {
            return Ok(());
        };
        self.commits.entry(merge.commit).or_default();
        for conflict in merge.conflicts {
            for content in [conflict.base, conflict.ours, conflict.theirs] {
                let file = content.map(|content| (owner.clone(), conflict.path.clone(), content));
                self.files.extend(file);
            }
        }

        Ok(())
    }

    fn follow_commits(&mut self) -> Result<()> {
        let mut waiting: Vec<Id> = self.commits.keys().copied().collect();
        while let Some(id) = waiting.pop() {
            let Some(commit) = read_or_damaged::<Commit>(self.store, &id)? else {
                self.affected.push(Affected {
                    owner: Owner::Commit {
                        id,
                        message: String::new(),
                    },
                    path: None,
                });
                continue;
            };
            for parent in &commit.parents {
                if !self.commits.contains_key(parent) {
                    self.commits.insert(*parent, None);
                    waiting.push(*parent);
                }
            }

            self.commits.insert(id, Some(commit));
        }

        Ok(())
    }

    fn name_affected(&mut self, links: &Links) {
        let mut commits: Vec<(&Id, &Commit)> = self
            .commits
            .iter()
            .filter_map(|(id, commit)| Some((id, commit.as_ref()?)))
            .collect();
        commits.sort_by_key(|(id, commit)| (std::cmp::Reverse(commit.time.unix_ms), **id));
        let mut affected = Vec::new();
        for (id, commit) in commits {
            links.name_files(commit.tree, &mut |path| {
                affected.push(Affected {
                    owner: Owner::Commit {
                        id: *id,
                        message: commit.message.clone(),
                    },
                    path: Some(path),
                });
            });
        }

        for (branch, tree) in &self.shelves {
            links.name_files(*tree, &mut |path| {
                affected.push(Affected {
                    owner: Owner::Shelf {
                        branch: branch.clone(),
                    },
                    path: Some(path),
                });
            });
        }

        for (owner, path, content) in &self.files {
            if links.bad.contains(content) {
                affected.push(Affected {
                    owner: owner.clone(),
                    path: Some(path.clone()),
                });
            }
        }

        let mut seen = HashSet::new();
        affected.retain(|one| seen.insert((one.owner.clone(), one.path.clone())));
        self.affected.append(&mut affected);
    }
}

impl<'a> Links<'a> {
    fn check(
        store: &'a Store,
        lost: &HashSet<Id>,
        trees: impl Iterator<Item = Id>,
        files: impl Iterator<Item = Ref>,
    ) -> Result<Self> {
        let mut links = Self {
            store,
            dirs: HashMap::new(),
            bad: HashSet::new(),
            tainted: HashSet::new(),
        };
        let mut contents: HashSet<Ref> = files.collect();
        let mut level: Vec<Id> = trees.collect::<HashSet<_>>().into_iter().collect();
        let mut order = Vec::new();
        while !level.is_empty() {
            let read = parallel_map(&level, |id| {
                if id.is_none() {
                    return Ok(Some(Tree::default()));
                }

                read_or_damaged::<Tree>(links.store, id)
            });
            let mut next = HashSet::new();
            for (id, tree) in level.iter().zip(read) {
                order.push(*id);
                let Some(tree) = tree? else {
                    links.bad.insert(Ref::tree(*id));
                    links.tainted.insert(*id);
                    links.dirs.insert(*id, Vec::new());
                    continue;
                };
                let entries: Vec<(Vec<u8>, Ref)> = tree
                    .entries
                    .into_iter()
                    .map(|entry| (entry.name, entry.target))
                    .collect();
                for (_, target) in &entries {
                    if target.is_tree() {
                        next.insert(target.id);
                    } else {
                        contents.insert(*target);
                    }
                }

                links.dirs.insert(*id, entries);
            }

            level = next
                .into_iter()
                .filter(|id| !links.dirs.contains_key(id))
                .collect();
        }

        let contents: Vec<Ref> = contents.into_iter().collect();
        let is_good = parallel_map(&contents, |content| is_readable(links.store, lost, content));
        for (content, is_good) in contents.into_iter().zip(is_good) {
            if !is_good? {
                links.bad.insert(content);
            }
        }

        links.spread_taint(&order);
        Ok(links)
    }

    fn spread_taint(&mut self, order: &[Id]) {
        if self.bad.is_empty() {
            return;
        }

        loop {
            let known = self.tainted.len();
            for id in order.iter().rev() {
                let is_tainted = self.dirs[id].iter().any(|(_, target)| {
                    self.bad.contains(target)
                        || target.is_tree() && self.tainted.contains(&target.id)
                });
                if is_tainted {
                    self.tainted.insert(*id);
                }
            }

            if self.tainted.len() == known {
                return;
            }
        }
    }

    fn name_files(&self, root: Id, name: &mut dyn FnMut(WPath)) {
        let mut waiting = vec![(WPath::root(), root)];
        while let Some((dir, id)) = waiting.pop() {
            if !self.tainted.contains(&id) {
                continue;
            }

            if self.bad.contains(&Ref::tree(id)) {
                name(dir);
                continue;
            }

            for (entry, target) in &self.dirs[&id] {
                let Some(path) = dir.join(entry) else {
                    continue;
                };
                if target.is_tree() {
                    waiting.push((path, target.id));
                } else if self.bad.contains(target) {
                    name(path);
                }
            }
        }
    }
}

fn is_readable(store: &Store, lost: &HashSet<Id>, content: &Ref) -> Result<bool> {
    let is_blob = |id: &Id, size| {
        if lost.contains(id) {
            return Ok(false);
        }

        match store.info(id) {
            Ok(info) => Ok(info.is_some_and(|info| info.kind == Kind::Blob && info.size == size)),
            Err(error) if error.kind == ErrorKind::Damaged => Ok(false),
            Err(error) => Err(error),
        }
    };
    match content.kind {
        RefKind::Blob => is_blob(&content.id, content.size),
        RefKind::Chunks => {
            let Some(list) = read_or_damaged::<ChunkList>(store, &content.id)? else {
                return Ok(false);
            };
            for (id, length) in &list.chunks {
                if !is_blob(id, u64::from(*length))? {
                    return Ok(false);
                }
            }

            Ok(list.size == content.size)
        }
        RefKind::Tree => Ok(false),
    }
}
