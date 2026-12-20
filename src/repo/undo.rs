use std::collections::{HashMap, HashSet};

use super::transaction::{Folders, Tops, Transaction};
use super::{Reading, Repo, timestamp};
use crate::store::{
    FileChange, FileValue, Id, JournalState, Op, OpKind, Ref, Store, Timestamp, Writer,
};
use crate::work::{FolderGoals, Step, WorkFile};
use crate::wpath::WPath;
use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoEntry {
    pub id: Id,
    pub command: String,
    pub message: String,
    pub time: Timestamp,
    pub files: usize,
    pub is_redo: bool,
    pub is_interrupted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoOutcome {
    pub entry: UndoEntry,
    pub files: usize,
    pub was_interrupted: bool,
}

struct Reversal {
    target_id: Id,
    target: Op,
    kind: OpKind,
    redo_below: Id,
    later: Vec<Op>,
}

impl Repo {
    pub fn undo(&self, force: bool) -> Result<UndoOutcome> {
        let transaction = self.begin_anyway()?;
        if let Some(op) = transaction.interrupted() {
            let reversal = find_interrupted(&transaction, op)?;
            return reverse(transaction, op, &reversal, force);
        }

        let (head_id, head) = transaction.head_op();
        let tops = Tops::after(head_id, head);
        let nothing = || Error::stopped("취소할 명령이 없습니다.");
        if tops.undo.is_none() {
            return Err(nothing());
        }

        let target: Op = transaction.writer().read(&tops.undo)?;
        if target.state_before.is_none() {
            return Err(nothing());
        }

        let reversal = Reversal {
            target_id: tops.undo,
            target,
            kind: OpKind::Undo,
            redo_below: tops.redo,
            later: Vec::new(),
        };
        reverse(transaction, head_id, &reversal, force)
    }

    pub fn redo(&self, force: bool) -> Result<UndoOutcome> {
        let transaction = self.begin()?;
        let (head_id, head) = transaction.head_op();
        let tops = Tops::after(head_id, head);
        if tops.redo.is_none() {
            return Err(Error::stopped("되살릴 명령이 없습니다."));
        }

        let target: Op = transaction.writer().read(&tops.redo)?;
        let reversal = Reversal {
            target_id: tops.redo,
            redo_below: target.redo_below,
            target,
            kind: OpKind::Redo,
            later: Vec::new(),
        };
        reverse(transaction, head_id, &reversal, force)
    }

    pub fn undo_list(&self, limit: usize) -> Result<Vec<UndoEntry>> {
        let reading = self.read()?;
        let mut next = Tops::after(reading.op_id, &reading.op).undo;
        let mut entries = Vec::new();
        if limit > 0
            && let JournalState::Interrupted(journal) = reading.store.journal()
            && let Ok((id, op, _)) = first_interrupted(&reading.store, journal.op)
        {
            entries.push(UndoEntry {
                is_interrupted: true,
                ..entry_of(&reading.store, id, &op)?
            });
        }

        while entries.len() < limit && !next.is_none() {
            let op: Op = reading.store.read(&next)?;
            if op.state_before.is_none() {
                break;
            }

            entries.push(entry_of(&reading.store, next, &op)?);
            next = op.below;
        }

        Ok(entries)
    }

    pub fn redo_list(&self, limit: usize) -> Result<Vec<UndoEntry>> {
        let Reading {
            store, op_id, op, ..
        } = self.read()?;
        let mut next = Tops::after(op_id, &op).redo;
        let mut entries = Vec::new();
        while entries.len() < limit && !next.is_none() {
            let undo: Op = store.read(&next)?;
            let undone: Op = store.read(&undo.target)?;
            entries.push(entry_of(&store, undo.target, &undone)?);
            next = undo.redo_below;
        }

        Ok(entries)
    }

    fn begin_anyway(&self) -> Result<Transaction> {
        Transaction::begin_anyway(self.folder()?, Writer::open(&self.store_root())?)
    }
}

pub fn entry_of(store: &Store, id: Id, op: &Op) -> Result<UndoEntry> {
    let mut original = op.clone();
    while original.kind != OpKind::Normal {
        original = store.read(&original.target)?;
    }

    Ok(UndoEntry {
        id,
        command: original.command,
        message: original.message,
        time: op.time,
        files: op.file_changes().count(),
        is_redo: op.kind == OpKind::Redo,
        is_interrupted: false,
    })
}

pub fn first_interrupted(store: &Store, last: Id) -> Result<(Id, Op, Vec<Op>)> {
    let mut later = Vec::new();
    let mut id = last;
    let mut op: Op = store.read(&id)?;
    while op.previous != store.head().op {
        if op.previous.is_none() {
            return Err(Error::damaged(
                "끊긴 명령이 지금 기록에 이어지지 않아 되돌릴 수 없습니다.",
            ));
        }

        id = op.previous;
        let earlier = store.read(&id)?;
        later.push(std::mem::replace(&mut op, earlier));
    }

    Ok((id, op, later))
}

fn find_interrupted(transaction: &Transaction, last: Id) -> Result<Reversal> {
    let (target_id, target, later) = first_interrupted(transaction.writer(), last)?;
    let kind = match target.kind {
        OpKind::Normal | OpKind::Redo => OpKind::Undo,
        OpKind::Undo => OpKind::Redo,
    };
    Ok(Reversal {
        redo_below: target.redo_below,
        target_id,
        target,
        kind,
        later,
    })
}

fn dirs_around<'a>(changes: impl Iterator<Item = &'a FileChange>) -> HashMap<Vec<u16>, WPath> {
    let mut dirs = HashMap::new();
    for change in changes {
        let mut dir = change.path.parent().filter(|dir| !dir.is_root());
        while let Some(inside) = dir {
            dir = inside.parent().filter(|dir| !dir.is_root());
            if dirs.insert(inside.fold(), inside).is_some() {
                break;
            }
        }
    }

    dirs
}

fn folders_before(
    store: &Store,
    target: &Op,
    was_interrupted: bool,
) -> Result<(Folders, Vec<WPath>)> {
    let undone: Option<Op> = match target.kind {
        OpKind::Normal => None,
        _ => Some(store.read(&target.target)?),
    };
    let ensured: Vec<&WPath> = undone.iter().flat_map(Op::folder_names).collect();
    let present: Vec<WPath> = target.folder_names().cloned().collect();
    let mut settled: HashSet<Vec<u16>> = present.iter().map(WPath::fold).collect();
    let mut absent: Vec<WPath> = ensured
        .iter()
        .filter(|name| !settled.contains(&name.fold()))
        .map(|&name| name.clone())
        .collect();
    let mut after = Vec::new();
    if was_interrupted {
        let mut filled = dirs_around(
            target
                .file_changes()
                .filter(|change| change.after.is_some()),
        );
        let added = target
            .file_changes()
            .filter(|change| change.before.is_none());
        absent.extend(dirs_around(added).into_values());
        let mut names: HashMap<Vec<u16>, WPath> = ensured
            .iter()
            .map(|name| (name.fold(), (*name).clone()))
            .collect();
        for name in settled.iter().chain(names.clone().keys()) {
            if let Some(path) = filled.remove(name) {
                names.insert(name.clone(), path);
            }
        }

        after = names.into_values().collect();
        settled.extend(ensured.iter().map(|name| name.fold()));
        settled.extend(dirs_around(target.file_changes()).into_keys());
    } else {
        settled.clear();
    }

    let goals = FolderGoals { present, absent };
    Ok((Folders { goals, settled }, after))
}

struct Reversed {
    path: WPath,
    goal: Option<FileValue>,
    left: Option<FileValue>,
}

impl Reversed {
    fn extra(path: &WPath) -> Self {
        Self {
            path: path.clone(),
            goal: None,
            left: None,
        }
    }
}

fn is_same_content(file: Option<&WorkFile>, value: Option<&FileValue>) -> bool {
    file.and_then(|file| file.content) == value.map(|value| value.content)
}

fn value_of(file: &WorkFile) -> Option<FileValue> {
    Some(FileValue {
        content: file.content?,
        attributes: file.attributes,
    })
}

fn reverse(
    transaction: Transaction,
    previous: Id,
    reversal: &Reversal,
    force: bool,
) -> Result<UndoOutcome> {
    let target = &reversal.target;
    let was_interrupted = transaction.interrupted().is_some();
    let later: Vec<HashMap<&WPath, Option<FileValue>>> = reversal
        .later
        .iter()
        .map(|op| {
            let befores = op.file_changes();
            befores
                .map(|change| (&change.path, change.before))
                .collect()
        })
        .collect();
    let stored: HashSet<Ref> = std::iter::once(target)
        .chain(&reversal.later)
        .flat_map(Op::file_changes)
        .flat_map(|change| [change.before, change.after])
        .flatten()
        .map(|value| value.content)
        .collect();
    let mut items: Vec<Reversed> = target
        .file_changes()
        .map(|change| Reversed {
            path: change.path.clone(),
            goal: change.before,
            left: change.after,
        })
        .collect();
    let mut known: HashSet<WPath> = items.iter().map(|item| item.path.clone()).collect();
    for change in reversal.later.iter().flat_map(Op::file_changes) {
        if known.insert(change.path.clone()) {
            items.push(Reversed::extra(&change.path));
        }
    }

    let paths: Vec<WPath> = items.iter().map(|item| item.path.clone()).collect();
    let listing = transaction.cached_listing();
    let mut files = transaction.files_at(&paths, &stored, listing.as_ref())?;
    let missing = items
        .iter()
        .zip(&files)
        .filter(|(item, file)| item.goal.is_some() && file.is_none())
        .map(|(item, _)| &item.path);
    let mut renamed = HashSet::new();
    let mut extra = Vec::new();
    for (path, actual) in transaction.files_in_other_case(missing)? {
        if !known.contains(&actual) {
            renamed.insert(path.clone());
            extra.push(actual);
        }
    }

    files.extend(transaction.files_at(&extra, &stored, listing.as_ref())?);
    items.extend(extra.iter().map(Reversed::extra));

    let mut steps = Vec::new();
    let mut changes = Vec::new();
    let mut edited = Vec::new();
    for (item, file) in items.iter().zip(files) {
        let goal = item.goal;
        let is_at_goal = is_same_content(file.as_ref(), goal.as_ref());
        let earlier_befores = || later.iter().filter_map(|befores| befores.get(&item.path));
        let is_expected = is_same_content(file.as_ref(), item.left.as_ref());
        let is_left_by_interruption = was_interrupted
            && (is_at_goal
                || file.is_none() && goal.is_some() && item.left.is_some()
                || earlier_befores().any(|value| is_same_content(file.as_ref(), value.as_ref())));
        if !is_at_goal && !is_expected && !is_left_by_interruption {
            edited.extend((!renamed.contains(&item.path)).then_some(&item.path));
        }

        let actual = file.as_ref().and_then(value_of);
        if actual != goal {
            steps.push(Step {
                path: item.path.clone(),
                before: file,
                after: goal,
            });
        }

        let before = if was_interrupted && (is_expected || is_left_by_interruption) {
            earlier_befores().next().copied().unwrap_or(item.left)
        } else {
            actual
        };
        if before != goal {
            changes.push(FileChange {
                path: item.path.clone(),
                before,
                after: goal,
            });
        }
    }

    if !edited.is_empty() && !force {
        let (doing, command) = match reversal.kind {
            OpKind::Redo if !was_interrupted => ("되살리면", "sm redo --force"),
            _ => ("취소하면", "sm undo --force"),
        };
        let way_back = match reversal.kind {
            OpKind::Redo => "sm undo",
            _ => "sm redo",
        };
        return Err(Error::stopped(format!(
            "그 명령이 바꾼 파일을 그 뒤에 또 고쳐서 멈췄습니다. {doing} 아래 파일의 지금 내용이 \
             밀려납니다.{}\n그래도 진행하려면 `{command}`를 실행하세요. 밀려난 내용은 다른 명령으로 \
             무언가를 바꾸기 전까지만 `{way_back}`로 되찾을 수 있습니다.",
            transaction.folder().list(edited)
        )));
    }

    let (folders, names) = folders_before(transaction.writer(), target, was_interrupted)?;
    changes.extend(names.into_iter().map(FileChange::of_folder_name));
    let entry = entry_of(transaction.writer(), reversal.target_id, target)?;
    let command = match reversal.kind {
        OpKind::Redo => "redo",
        _ => "undo",
    };
    let op = Op {
        previous,
        kind: reversal.kind,
        time: timestamp()?,
        command: command.to_owned(),
        message: entry.message.clone(),
        state_before: target.state_after,
        state_after: target.state_before,
        target: reversal.target_id,
        below: target.below,
        redo_below: reversal.redo_below,
        changes,
    };
    let files = steps.len();
    transaction.carry_out(op, steps, &folders, listing)?;
    Ok(UndoOutcome {
        entry,
        files,
        was_interrupted,
    })
}
