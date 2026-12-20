use super::branch::refuse_to_leave_merge;
use super::history::ancestors;
use super::merge_trees::{Labels, base_tree, merge_trees};
use super::names::find_commit;
use super::restore::changes_made;
use super::status::unsaved_changes;
use super::transaction::{Plan, refuse_unreadable, steps_to};
use super::{Change, Repo, branch_mut, find_branch, timestamp, tree_of};
use crate::store::{Commit, Id, Merge, Ref};
use crate::work::{diff_trees, write_tree};
use crate::wpath::WPath;
use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    AlreadyMerged,
    FastForward {
        from: Id,
        to: Id,
        changes: Vec<Change>,
    },
    Merged {
        commit: Id,
        changes: Vec<Change>,
    },
    Conflicted {
        conflicts: Vec<WPath>,
        changes: Vec<Change>,
    },
}

impl Repo {
    pub fn merge(&self, name: &str, message: Option<&str>) -> Result<MergeOutcome> {
        let transaction = self.begin_and_survey()?;
        let store = transaction.writer();
        let mut state = transaction.state().clone();
        refuse_to_leave_merge(&transaction, "다른 병합을 시작할")?;
        let theirs = find_commit(store, &state, name)?;
        let their_name =
            find_branch(&state, name).map_or_else(|| name.to_owned(), |branch| branch.name.clone());
        let ours = transaction.head_commit()?;
        let our_ancestors = ancestors(store, [ours])?;
        if our_ancestors.contains_key(&theirs) {
            return Ok(MergeOutcome::AlreadyMerged);
        }

        let mut survey = transaction.survey(&[])?;
        survey.compare_with_head(transaction.folder())?;
        refuse_unreadable(transaction.folder(), &survey.unreadable)?;
        let unsaved = unsaved_changes(&survey.listing);
        if !unsaved.is_empty() {
            return Err(Error::stopped(format!(
                "저장하지 않은 변경이 있어 병합을 시작하지 않았습니다.{}\n\
                 먼저 `sm commit -m \"설명\"`으로 저장하세요.",
                transaction
                    .folder()
                    .list(unsaved.iter().map(|change| &change.path))
            )));
        }

        let our_name = state.current.clone();
        let our_tree = transaction.head_tree()?;
        let their_tree = tree_of(store, theirs)?;
        let their_ancestors = ancestors(store, [theirs])?;
        let is_fast_forward = ours.is_none() || their_ancestors.contains_key(&ours);
        if is_fast_forward {
            let wanted = diff_trees(store, our_tree, their_tree)?
                .into_iter()
                .map(|change| (change.path, change.after));
            let steps = steps_to(&survey.listing, wanted);
            let changes = changes_made(&steps);
            branch_mut(&mut state, &our_name)?.commit = theirs;
            transaction.commit(Plan {
                command: "merge".to_owned(),
                message: format!("{their_name} → {our_name}"),
                state,
                steps,
                listing: Some(survey.listing),
            })?;
            return Ok(MergeOutcome::FastForward {
                from: ours,
                to: theirs,
                changes,
            });
        }

        let labels = Labels {
            ours: &our_name,
            theirs: &their_name,
        };
        let base = base_tree(
            transaction.folder(),
            store,
            &our_ancestors,
            &their_ancestors,
        )?;
        let merged = merge_trees(
            transaction.folder(),
            store,
            base,
            our_tree,
            their_tree,
            labels,
        )?;
        let mut wanted: Vec<(WPath, Option<Ref>)> = Vec::new();
        let mut conflicts = Vec::new();
        for file in merged {
            wanted.push((file.path, file.content));
            conflicts.extend(file.conflict);
        }

        let mut commit = None;
        if conflicts.is_empty() {
            let default_message = format!("{their_name} 브랜치를 {our_name}에 병합");
            let id = store.put(&Commit {
                tree: write_tree(store, our_tree, &wanted)?,
                parents: vec![ours, theirs],
                time: timestamp()?,
                message: message.map_or(default_message, str::to_owned),
            })?;
            branch_mut(&mut state, &our_name)?.commit = id;
            commit = Some(id);
        } else {
            state.merge = Some(Merge {
                branch: their_name.clone(),
                commit: theirs,
                conflicts: conflicts.clone(),
            });
        }

        let steps = steps_to(&survey.listing, wanted);
        let changes = changes_made(&steps);
        transaction.commit(Plan {
            command: "merge".to_owned(),
            message: format!("{their_name} → {our_name}"),
            state,
            steps,
            listing: Some(survey.listing),
        })?;
        Ok(match commit {
            Some(commit) => MergeOutcome::Merged { commit, changes },
            None => MergeOutcome::Conflicted {
                conflicts: conflicts.into_iter().map(|found| found.path).collect(),
                changes,
            },
        })
    }
}
