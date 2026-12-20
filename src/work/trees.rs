use std::collections::{BTreeMap, HashMap, HashSet};

use super::folder::is_reserved_name;
use crate::store::{Id, Ref, Store, Tree, TreeEntry, Writer, parallel_map};
use crate::text::wildcard;
use crate::wpath::{self, WPath};
use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeChange {
    pub path: WPath,
    pub before: Option<Ref>,
    pub after: Option<Ref>,
}

pub fn read_tree(store: &Store, id: Id) -> Result<Tree> {
    if id.is_none() {
        return Ok(Tree::default());
    }

    let mut tree: Tree = store.read(&id)?;
    tree.entries.retain(|entry| !is_reserved_name(&entry.name));
    Ok(tree)
}

pub fn list_files(store: &Store, id: Id) -> Result<Vec<(WPath, Ref)>> {
    let changes = diff_trees(store, Id::NONE, id)?;
    Ok(changes
        .into_iter()
        .filter_map(|change| Some((change.path, change.after?)))
        .collect())
}

struct DirPair {
    path: WPath,
    before: Id,
    after: Id,
}

pub fn diff_trees(store: &Store, before: Id, after: Id) -> Result<Vec<TreeChange>> {
    let mut changes = Vec::new();
    let mut level = Vec::new();
    if before != after {
        level.push(DirPair {
            path: WPath::root(),
            before,
            after,
        });
    }

    while !level.is_empty() {
        let mut next = Vec::new();
        for compared in parallel_map(&level, |pair| compare_dirs(store, pair)) {
            let (mut found, mut inner) = compared?;
            changes.append(&mut found);
            next.append(&mut inner);
        }

        level = next;
    }

    changes.sort_unstable_by(|left: &TreeChange, right| left.path.cmp(&right.path));
    Ok(changes)
}

fn compare_dirs(store: &Store, pair: &DirPair) -> Result<(Vec<TreeChange>, Vec<DirPair>)> {
    let before = read_tree(store, pair.before)?.entries;
    let after = read_tree(store, pair.after)?.entries;
    let mut changes = Vec::new();
    let mut inner = Vec::new();
    let mut compare = |name: &[u8], before: Option<Ref>, after: Option<Ref>| {
        if before == after {
            return Ok(());
        }

        let path = join(&pair.path, name)?;
        let [old_dir, new_dir] = [before, after].map(|side| side.filter(Ref::is_tree));
        let [old_file, new_file] = [before, after].map(|side| side.filter(|side| !side.is_tree()));
        if old_dir.is_some() || new_dir.is_some() {
            inner.push(DirPair {
                path: path.clone(),
                before: old_dir.map_or(Id::NONE, |dir| dir.id),
                after: new_dir.map_or(Id::NONE, |dir| dir.id),
            });
        }

        if old_file.is_some() || new_file.is_some() {
            changes.push(TreeChange {
                path,
                before: old_file,
                after: new_file,
            });
        }

        Ok::<(), Error>(())
    };

    let mut old_entries = before.iter().peekable();
    let mut new_entries = after.iter().peekable();
    loop {
        match (old_entries.peek(), new_entries.peek()) {
            (None, None) => break,
            (Some(old), Some(new)) if old.name == new.name => {
                compare(&old.name, Some(old.target), Some(new.target))?;
                old_entries.next();
                new_entries.next();
            }
            (Some(old), new) if new.is_none_or(|new| old.name < new.name) => {
                compare(&old.name, Some(old.target), None)?;
                old_entries.next();
            }
            (_, Some(new)) => {
                compare(&new.name, None, Some(new.target))?;
                new_entries.next();
            }
            (Some(_), None) => {
                old_entries.next();
            }
        }
    }

    Ok((changes, inner))
}

fn join(dir: &WPath, name: &[u8]) -> Result<WPath> {
    dir.join(name).ok_or_else(|| {
        Error::damaged(format!(
            "기록에 쓸 수 없는 이름이 있습니다: {}",
            wpath::to_display(name)
        ))
    })
}

pub fn find_in_tree(store: &Store, tree: Id, path: &WPath) -> Result<Option<Ref>> {
    let mut found = Ref::tree(tree);
    for name in path.components() {
        if !found.is_tree() {
            return Ok(None);
        }

        let dir = read_tree(store, found.id)?;
        let Some(entry) = dir.entries.iter().find(|entry| entry.name == name) else {
            return Ok(None);
        };
        found = entry.target;
    }

    Ok(Some(found))
}

pub fn find_matching(store: &Store, tree: Id, typed: &WPath) -> Result<Vec<(WPath, Ref)>> {
    let mut found = vec![(WPath::root(), Ref::tree(tree))];
    for name in typed.components() {
        let wanted = wpath::fold(name);
        let mut inside = Vec::new();
        for (dir, target) in found {
            if !target.is_tree() {
                continue;
            }

            for entry in read_tree(store, target.id)?.entries {
                if entry.name == name || wildcard::matches(&wanted, &wpath::fold(&entry.name)) {
                    inside.push((join(&dir, &entry.name)?, entry.target));
                }
            }
        }

        found = inside;
    }

    Ok(found)
}

type DirEdits = HashMap<WPath, BTreeMap<Vec<u8>, Option<Ref>>>;

pub fn write_tree(writer: &Writer, base: Id, changes: &[(WPath, Option<Ref>)]) -> Result<Id> {
    let mut edits: DirEdits = HashMap::new();
    edits.entry(WPath::root()).or_default();
    for (path, content) in changes {
        let parent = path.parent().unwrap_or_default();
        let mut dir = parent.clone();
        while let Some(upper) = dir.parent() {
            let is_known = edits.contains_key(&dir);
            edits.entry(dir).or_default();
            if is_known {
                break;
            }

            dir = upper;
        }

        edits
            .entry(parent)
            .or_default()
            .insert(path.name().to_vec(), *content);
    }

    let mut levels: BTreeMap<usize, Vec<WPath>> = BTreeMap::new();
    for dir in edits.keys() {
        levels
            .entry(dir.components().count())
            .or_default()
            .push(dir.clone());
    }

    let mut base_ids: HashMap<WPath, Id> = HashMap::from([(WPath::root(), base)]);
    let mut base_trees: HashMap<WPath, Tree> = HashMap::new();
    for dirs in levels.values() {
        let trees = parallel_map(dirs, |dir| {
            read_tree(writer, base_ids.get(dir).copied().unwrap_or(Id::NONE))
        });
        for (dir, tree) in dirs.iter().zip(trees) {
            let tree = tree?;
            for entry in tree.entries.iter().filter(|entry| entry.target.is_tree()) {
                base_ids.insert(join(dir, &entry.name)?, entry.target.id);
            }

            base_trees.insert(dir.clone(), tree);
        }
    }

    let mut root = base;
    for dirs in levels.values().rev() {
        let written = parallel_map(dirs, |dir| {
            let base_id = base_ids.get(dir).copied().unwrap_or(Id::NONE);
            write_dir(writer, dir, base_id, &base_trees[dir], &edits[dir])
        });
        for (dir, id) in dirs.iter().zip(written) {
            let id = id?;
            let Some(parent) = dir.parent() else {
                root = match id {
                    Some(id) => id,
                    None => writer.put(&Tree::default())?,
                };
                continue;
            };
            let siblings = edits.entry(parent).or_default();
            match id {
                Some(id) => {
                    siblings.insert(dir.name().to_vec(), Some(Ref::tree(id)));
                }
                None if base_ids.contains_key(dir) => {
                    siblings.entry(dir.name().to_vec()).or_insert(None);
                }
                None => {}
            }
        }
    }

    Ok(root)
}

fn write_dir(
    writer: &Writer,
    dir: &WPath,
    base_id: Id,
    base: &Tree,
    edits: &BTreeMap<Vec<u8>, Option<Ref>>,
) -> Result<Option<Id>> {
    let mut entries: BTreeMap<&[u8], Ref> = base
        .entries
        .iter()
        .map(|entry| (entry.name.as_slice(), entry.target))
        .collect();
    let mut has_new_name = false;
    for (name, content) in edits {
        match content {
            Some(content) => has_new_name |= entries.insert(name, *content).is_none(),
            None => {
                entries.remove(name.as_slice());
            }
        }
    }

    if entries.is_empty() {
        return Ok(None);
    }

    if has_new_name {
        refuse_names_differing_in_case(dir, entries.keys().copied())?;
    }

    let entries: Vec<TreeEntry> = entries
        .into_iter()
        .map(|(name, target)| TreeEntry {
            target,
            name: name.to_vec(),
        })
        .collect();
    if entries == base.entries && !base_id.is_none() {
        return Ok(Some(base_id));
    }

    writer.put(&Tree { entries }).map(Some)
}

fn refuse_names_differing_in_case<'a>(
    dir: &WPath,
    names: impl Iterator<Item = &'a [u8]>,
) -> Result<()> {
    let mut seen = HashSet::new();
    for name in names {
        if !seen.insert(wpath::fold(name)) {
            let path = join(dir, name)?;
            return Err(Error::stopped(format!(
                "대소문자만 다른 이름이 함께 있어 저장할 수 없습니다: {path}\n\
                 폴더 이름의 대소문자만 바꿨으면 그 폴더째로 저장하세요.\n  \
                 sm commit -m \"설명\" {}",
                path.shown_from(&WPath::root())
            )));
        }
    }

    Ok(())
}
