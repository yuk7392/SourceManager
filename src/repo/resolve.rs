use std::collections::{HashMap, HashSet};

use super::Repo;
use super::restore::summarize;
use super::selection::Selection;
use super::transaction::{Plan, Tops, Transaction, refuse_unreadable};
use crate::store::{Conflict, FileValue, Id, Merge, Op, OpKind, Ref, Store, compute_ref};
use crate::text::decode::{Encoding, detect};
use crate::text::merge::conflict_marker_lines;
use crate::work::{Step, WorkFile, read_whole};
use crate::wpath::WPath;
use crate::{Error, ErrorKind, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    AsIs,
    Ours,
    Theirs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolveOutcome {
    pub resolved: Vec<WPath>,
    pub unresolved: Vec<WPath>,
}

pub struct StartedMerge {
    pub undo_count: usize,
    placed: HashMap<WPath, Option<Ref>>,
}

impl StartedMerge {
    pub fn find(store: &Store, head_id: Id, head: &Op) -> Result<Self> {
        let mut next = Tops::after(head_id, head).undo;
        let mut undo_count = 0;
        while !next.is_none() {
            let mut op: Op = store.read(&next)?;
            undo_count += 1;
            next = op.below;
            while op.kind != OpKind::Normal {
                op = store.read(&op.target)?;
            }

            if op.command != "merge" {
                continue;
            }

            let content = |value: FileValue| value.content;
            return Ok(Self {
                undo_count,
                placed: op
                    .file_changes()
                    .map(|change| (change.path.clone(), change.after.map(content)))
                    .collect(),
            });
        }

        Err(Error::damaged(
            "기록에서 병합을 시작한 명령을 찾을 수 없습니다.",
        ))
    }

    fn placed(&self, conflict: &Conflict) -> Option<Ref> {
        let placed = self.placed.get(&conflict.path);
        placed.copied().unwrap_or(conflict.ours)
    }

    pub fn has_marks(&self, conflict: &Conflict) -> bool {
        self.placed(conflict) != conflict.ours.or(conflict.theirs)
    }
}

impl Repo {
    pub fn resolve(&self, paths: &[WPath], resolution: Resolution) -> Result<ResolveOutcome> {
        if paths.is_empty() {
            return Err(Error::new(
                ErrorKind::Usage,
                "해결한 파일을 적으세요. 모두 해결했으면 `sm resolve .`을 실행하세요.",
            ));
        }

        let transaction = self.begin()?;
        let store = transaction.writer();
        let mut state = transaction.state().clone();
        let merge = state
            .merge
            .as_mut()
            .ok_or_else(|| Error::stopped("병합하는 중이 아니라서 해결할 충돌이 없습니다."))?;
        let selection = Selection::new(paths);
        let chosen: Vec<usize> = (0..merge.conflicts.len())
            .filter(|&index| selection.contains(&merge.conflicts[index].path))
            .collect();
        let unmatched = selection.unmatched();
        if !unmatched.is_empty() {
            return Err(Error::stopped(format!(
                "충돌한 파일이 아니라서 멈췄습니다. 바뀐 것은 없습니다.{}",
                transaction.folder().list(&unmatched)
            )));
        }

        let chosen_paths: Vec<WPath> = chosen
            .iter()
            .map(|&index| merge.conflicts[index].path.clone())
            .collect();
        let files = match resolution {
            Resolution::AsIs => Vec::new(),
            _ => transaction.files_at(&chosen_paths, &HashSet::new(), None)?,
        };
        let is_any_marked = chosen
            .iter()
            .any(|&index| !merge.conflicts[index].is_resolved);
        let mut steps = Vec::new();
        match resolution {
            Resolution::AsIs => {
                refuse_unsettled(&transaction, merge, &chosen)?;
            }
            Resolution::Ours | Resolution::Theirs => {
                for (&index, file) in chosen.iter().zip(files) {
                    let conflict = &merge.conflicts[index];
                    let wanted = if resolution == Resolution::Ours {
                        conflict.ours
                    } else {
                        conflict.theirs
                    };
                    steps.extend(step_to(&conflict.path, file, wanted));
                }
            }
        }

        for index in chosen {
            merge.conflicts[index].is_resolved = true;
        }

        let unresolved = merge
            .conflicts
            .iter()
            .filter(|conflict| !conflict.is_resolved)
            .map(|conflict| conflict.path.clone())
            .collect();
        let outcome = ResolveOutcome {
            resolved: chosen_paths,
            unresolved,
        };
        if !is_any_marked && steps.is_empty() {
            return Ok(outcome);
        }

        let listing = transaction.cached_listing();
        debug_assert!(steps.iter().all(|step| {
            step.after
                .is_none_or(|value| store.contains(&value.content.id).unwrap_or(false))
        }));
        transaction.commit(Plan {
            command: "resolve".to_owned(),
            message: summarize(&outcome.resolved),
            state,
            steps,
            listing,
        })?;
        Ok(outcome)
    }
}

fn step_to(path: &WPath, before: Option<WorkFile>, wanted: Option<Ref>) -> Option<Step> {
    if before.and_then(|file| file.content) == wanted {
        return None;
    }

    Some(Step {
        path: path.clone(),
        before,
        after: wanted.map(|content| FileValue {
            content,
            attributes: before.map_or(0, |file| file.attributes),
        }),
    })
}

fn refuse_unsettled(transaction: &Transaction, merge: &Merge, chosen: &[usize]) -> Result<()> {
    let folder = transaction.folder();
    let (head_id, head) = transaction.head_op();
    let started = StartedMerge::find(transaction.writer(), head_id, head)?;
    let mut marked = String::new();
    let mut untouched = Vec::new();
    let mut unreadable = Vec::new();
    for &index in chosen {
        let conflict = &merge.conflicts[index];
        let path = &conflict.path;
        let content = match read_whole(folder, path) {
            Ok(Some(content)) => content,
            Ok(None) => continue,
            Err(closed) => {
                unreadable.push(closed);
                continue;
            }
        };
        let needs_choice = !conflict.is_resolved && !started.has_marks(conflict);
        if needs_choice && started.placed(conflict) == Some(compute_ref(&mut content.as_slice())?) {
            untouched.push(path);
            continue;
        }

        if detect(&content) == Encoding::Binary {
            continue;
        }

        let lines: Vec<String> = conflict_marker_lines(&content)
            .iter()
            .map(usize::to_string)
            .collect();
        if !lines.is_empty() {
            marked.push_str(&format!(
                "\n  {}: {}번째 줄",
                folder.show(path),
                lines.join(", ")
            ));
        }
    }

    refuse_unreadable(folder, &unreadable)?;
    if !marked.is_empty() {
        return Err(Error::stopped(format!(
            "충돌 표시가 남아 있어 해결됨으로 표시하지 않았습니다.{marked}\n\
             표시 줄을 지우고 내용을 정한 뒤 다시 실행하세요."
        )));
    }

    if untouched.is_empty() {
        return Ok(());
    }

    let file = match untouched.as_slice() {
        [only] => folder.show(only),
        _ => "<파일>".to_owned(),
    };
    Err(Error::stopped(format!(
        "어느 쪽 내용을 쓸지 정하지 않은 파일이 있어 멈췄습니다. 바뀐 것은 없습니다.{}\n\
         지금 브랜치의 내용을 쓰려면: sm resolve {file} --ours\n\
         {}의 내용을 쓰려면: sm resolve {file} --theirs\n\
         직접 고치거나 지운 뒤에 알리려면: sm resolve {file}",
        folder.list(untouched),
        merge.branch
    )))
}
