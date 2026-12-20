use std::collections::{BTreeSet, HashSet};

use super::branch::refuse_to_leave_merge;
use super::commit::refuse_large_files;
use super::names::{check_branch_name, find_commit};
use super::transaction::{Plan, steps_to};
use super::{Repo, branch_mut, find_branch, no_such_branch, tree_of};
use crate::store::{Id, Ref, State, Store};
use crate::text::ignore::IgnoreSet;
use crate::work::{IGNORE_FILES, Listing, Step, diff_trees, find_in_tree, read_tree, write_tree};
use crate::wpath::{WPath, quote_for_shell};
use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchOutcome {
    pub from: String,
    pub to: String,
    pub files: usize,
    pub shelved_changes: usize,
    pub restored_changes: usize,
    pub left_files: Vec<WPath>,
    pub shelved_new_files: Vec<WPath>,
}

impl Repo {
    pub fn switch(&self, name: &str, include_large: bool) -> Result<SwitchOutcome> {
        let transaction = self.begin_and_survey()?;
        let store = transaction.writer();
        let mut state = transaction.state().clone();
        let target = find_branch(&state, name)
            .ok_or_else(|| explain_missing(store, &state, name))?
            .clone();
        if target.name == state.current {
            return Err(Error::stopped(format!(
                "이미 {} 브랜치에 있습니다.",
                target.name
            )));
        }

        refuse_to_leave_merge(&transaction, "브랜치를 옮길")?;
        let target_commit_tree = tree_of(store, target.commit)?;
        let target_tree = if target.shelf.is_none() {
            target_commit_tree
        } else {
            target.shelf
        };
        let mut survey = transaction.survey(&[])?;
        let left = files_to_leave(store, &survey.listing, target_tree)?;
        if !include_large {
            refuse_large_files(
                &transaction,
                &survey.listing,
                |path| !left.contains(path),
                "브랜치를 옮기지 않았고 바뀐 것은 없습니다",
                &format!(
                    "sm switch {} --include-large",
                    quote_for_shell(target.name.clone())
                ),
            )?;
        }

        transaction.store_changed(&mut survey, |path| !left.contains(path))?;
        let unsaved: Vec<(WPath, Option<Ref>)> = survey
            .listing
            .entries
            .iter()
            .filter(|entry| !entry.is_same_as_head() && !left.contains(&entry.path))
            .map(|entry| (entry.path.clone(), entry.content()))
            .collect();
        let head_tree = transaction.head_tree()?;
        let folder_tree = if unsaved.is_empty() {
            head_tree
        } else {
            write_tree(store, head_tree, &unsaved)?
        };
        let wanted = diff_trees(store, folder_tree, target_tree)?
            .into_iter()
            .map(|change| (change.path, change.after));
        let steps = steps_to(&survey.listing, wanted);

        let from = std::mem::replace(&mut state.current, target.name.clone());
        let shelf = if unsaved.is_empty() {
            Id::NONE
        } else {
            folder_tree
        };
        branch_mut(&mut state, &from)?.shelf = shelf;
        branch_mut(&mut state, &target.name)?.shelf = Id::NONE;
        let outcome = SwitchOutcome {
            files: steps.len(),
            shelved_changes: unsaved.len(),
            restored_changes: diff_trees(store, target_commit_tree, target_tree)?.len(),
            left_files: left.into_iter().collect(),
            shelved_new_files: new_files_taken_away(&survey.listing, &steps),
            to: target.name,
            from,
        };
        transaction.commit(Plan {
            command: "switch".to_owned(),
            message: format!("{} → {}", outcome.from, outcome.to),
            state,
            steps,
            listing: Some(survey.listing),
        })?;
        Ok(outcome)
    }
}

fn explain_missing(store: &Store, state: &State, name: &str) -> Error {
    let typed = quote_for_shell(name.to_owned());
    if find_commit(store, state, name).is_ok() {
        return Error::stopped(format!(
            "commit으로는 옮길 수 없고 브랜치로만 옮깁니다: {name}\n\
             그때의 파일을 가져오려면: sm restore . --from {typed}\n\
             거기서 갈라지는 브랜치를 만들려면: sm branch <이름> {typed}"
        ));
    }

    let mut error = no_such_branch(state, name);
    if check_branch_name(state, name).is_ok() {
        error
            .message
            .push_str(&format!("\n새로 만들며 옮기려면: sm switch -c {typed}"));
    }

    error
}

fn new_files_taken_away(listing: &Listing, steps: &[Step]) -> Vec<WPath> {
    let is_new = |path| listing.find(path).is_some_and(|entry| entry.head.is_none());
    steps
        .iter()
        .filter(|step| step.after.is_none() && is_new(&step.path))
        .map(|step| step.path.clone())
        .collect()
}

fn files_to_leave(store: &Store, listing: &Listing, target: Id) -> Result<BTreeSet<WPath>> {
    let new_files: Vec<&WPath> = listing
        .entries
        .iter()
        .filter(|entry| entry.head.is_none() && entry.file.is_some())
        .map(|entry| &entry.path)
        .collect();
    let rules = rules_in_tree(store, target, &new_files)?;
    let mut left = BTreeSet::new();
    for path in new_files {
        if rules.is_ignored(path.as_bytes(), false) && find_in_tree(store, target, path)?.is_none()
        {
            left.insert(path.clone());
        }
    }

    Ok(left)
}

fn rules_in_tree(store: &Store, tree: Id, paths: &[&WPath]) -> Result<IgnoreSet> {
    let mut dirs = BTreeSet::new();
    for path in paths {
        let mut dir = path.parent();
        while let Some(inside) = dir {
            dir = inside.parent();
            if !dirs.insert(inside) {
                break;
            }
        }
    }

    let mut dirs: Vec<WPath> = dirs.into_iter().collect();
    dirs.sort_by_key(|dir| dir.components().count());
    let mut absent: HashSet<WPath> = HashSet::new();
    let mut rules = IgnoreSet::new();
    for dir in dirs {
        let is_below_absent = dir.parent().is_some_and(|parent| absent.contains(&parent));
        let found = if is_below_absent {
            None
        } else {
            find_in_tree(store, tree, &dir)?.filter(Ref::is_tree)
        };
        let Some(found) = found else {
            absent.insert(dir);
            continue;
        };
        let entries = read_tree(store, found.id)?.entries;
        for wanted in IGNORE_FILES {
            let file = entries
                .iter()
                .find(|entry| entry.name.eq_ignore_ascii_case(wanted) && !entry.target.is_tree());
            if let Some(file) = file {
                rules.push_file(dir.as_bytes(), &store.read_file_to_vec(&file.target)?);
            }
        }
    }

    Ok(rules)
}
