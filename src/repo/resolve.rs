use std::collections::HashSet;

use super::Repo;
use super::restore::summarize;
use super::selection::Selection;
use super::transaction::{Plan, refuse_unreadable};
use crate::store::{FileValue, Ref};
use crate::text::decode::{Encoding, detect};
use crate::text::merge::conflict_marker_lines;
use crate::work::{Folder, Step, WorkFile, read_whole};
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
                refuse_marked_files(transaction.folder(), &chosen_paths)?;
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

fn refuse_marked_files(folder: &Folder, paths: &[WPath]) -> Result<()> {
    let mut list = String::new();
    let mut unreadable = Vec::new();
    for path in paths {
        let content = match read_whole(folder, path) {
            Ok(Some(content)) => content,
            Ok(None) => continue,
            Err(closed) => {
                unreadable.push(closed);
                continue;
            }
        };
        if detect(&content) == Encoding::Binary {
            continue;
        }

        let lines: Vec<String> = conflict_marker_lines(&content)
            .iter()
            .map(usize::to_string)
            .collect();
        if !lines.is_empty() {
            list.push_str(&format!(
                "\n  {}: {}번째 줄",
                folder.show(path),
                lines.join(", ")
            ));
        }
    }

    refuse_unreadable(folder, &unreadable)?;
    if list.is_empty() {
        return Ok(());
    }

    Err(Error::stopped(format!(
        "충돌 표시가 남아 있어 해결됨으로 표시하지 않았습니다.{list}\n\
         표시 줄을 지우고 내용을 정한 뒤 다시 실행하세요."
    )))
}
