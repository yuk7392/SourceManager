use super::history::ancestors;
use super::names::{check_branch_name, find_commit, is_same};
use super::resolve::StartedMerge;
use super::transaction::{Plan, Transaction};
use super::{Repo, find_branch, head_commit, no_such_branch, tree_of};
use crate::store::{Branch, Commit, Id, State, Store};
use crate::work::{diff_trees, find_in_tree, find_matching};
use crate::wpath::{WPath, quote_for_shell};
use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchInfo {
    pub name: String,
    pub id: Id,
    pub commit: Option<Commit>,
    pub is_current: bool,
    pub shelved_changes: usize,
}

impl Repo {
    pub fn branches(&self) -> Result<Vec<BranchInfo>> {
        let reading = self.read()?;
        let store = &reading.store;
        let describe = |branch: &Branch| {
            let commit: Option<Commit> = if branch.commit.is_none() {
                None
            } else {
                Some(store.read(&branch.commit)?)
            };
            let shelved_changes = count_shelved(store, branch)?;
            Ok(BranchInfo {
                name: branch.name.clone(),
                id: branch.commit,
                commit,
                is_current: branch.name == reading.state.current,
                shelved_changes,
            })
        };
        reading.state.branches.iter().map(describe).collect()
    }

    pub fn shelved_changes_of(&self, name: &str) -> Result<usize> {
        let reading = self.read()?;
        find_branch(&reading.state, name)
            .map_or(Ok(0), |branch| count_shelved(&reading.store, branch))
    }

    pub fn create_branch(&self, name: &str, at: Option<&str>) -> Result<Id> {
        let transaction = self.begin()?;
        let mut state = transaction.state().clone();
        check_branch_name(&state, name)?;
        let commit = find_commit(transaction.writer(), &state, at.unwrap_or("HEAD"))?;
        add_branch(&mut state, name, commit);
        transaction.commit(Plan {
            command: "branch".to_owned(),
            message: format!("{name} 만들기"),
            state,
            steps: Vec::new(),
            listing: None,
        })?;
        Ok(commit)
    }

    pub fn delete_branch(&self, name: &str, force: bool) -> Result<Id> {
        let transaction = self.begin()?;
        let store = transaction.writer();
        let mut state = transaction.state().clone();
        let branch = find_branch(&state, name)
            .ok_or_else(|| no_such_branch(&state, name))?
            .clone();
        if is_same(&branch.name, &state.current) {
            return Err(Error::stopped(format!(
                "지금 쓰고 있는 브랜치는 지울 수 없습니다: {}\n\
                 `sm switch <브랜치>`로 다른 브랜치로 옮긴 뒤 지우세요.",
                branch.name
            )));
        }

        state.branches.retain(|other| other.name != branch.name);
        if !force {
            let kept = ancestors(store, state.branches.iter().map(|other| other.commit))?;
            let lost = ancestors(store, [branch.commit])?
                .keys()
                .filter(|id| !kept.contains_key(id))
                .count();
            let mut reasons = Vec::new();
            if lost > 0 {
                reasons.push(format!("다른 브랜치에 합치지 않은 commit {lost}개"));
            }

            if !branch.shelf.is_none() {
                let count = count_shelved(store, &branch)?;
                reasons.push(format!("보관된 변경 {count}개"));
            }

            if !reasons.is_empty() {
                return Err(Error::stopped(format!(
                    "{} 브랜치에 {}가 있어 지우지 않았습니다.\n\
                     그래도 지우려면: sm branch -D {}",
                    branch.name,
                    reasons.join("와 "),
                    quote_for_shell(branch.name.clone())
                )));
            }
        }

        transaction.commit(Plan {
            command: "branch".to_owned(),
            message: format!("{} 지우기", branch.name),
            state,
            steps: Vec::new(),
            listing: None,
        })?;
        Ok(branch.commit)
    }

    pub fn switch_to_new(&self, name: &str) -> Result<()> {
        let transaction = self.begin()?;
        let mut state = transaction.state().clone();
        refuse_to_leave_merge(&transaction, "브랜치를 옮길")?;
        check_branch_name(&state, name)?;
        let commit = head_commit(&state)?;
        add_branch(&mut state, name, commit);
        let message = format!("{} → {name} (새 브랜치)", state.current);
        state.current = name.to_owned();
        transaction.commit(Plan {
            command: "switch".to_owned(),
            message,
            state,
            steps: Vec::new(),
            listing: None,
        })?;
        Ok(())
    }
}

fn count_shelved(store: &Store, branch: &Branch) -> Result<usize> {
    if branch.shelf.is_none() {
        return Ok(0);
    }

    let tree = tree_of(store, branch.commit)?;
    Ok(diff_trees(store, tree, branch.shelf)?.len())
}

pub fn say_where_shelved(transaction: &Transaction, paths: &[WPath]) -> Result<String> {
    let store = transaction.writer();
    let mut text = String::new();
    let branches = transaction.state().branches.iter();
    for branch in branches.filter(|branch| !branch.shelf.is_none()) {
        let saved = tree_of(store, branch.commit)?;
        for path in paths {
            let mut is_shelved = false;
            for (found, content) in find_matching(store, branch.shelf, path)? {
                is_shelved |= find_in_tree(store, saved, &found)? != Some(content);
            }

            if is_shelved {
                text.push_str(&format!(
                    "\n{}: {} 브랜치에 보관되어 있습니다. 되살리려면: sm switch {}",
                    transaction.folder().show(path),
                    branch.name,
                    quote_for_shell(branch.name.clone())
                ));
            }
        }
    }

    Ok(text)
}

pub fn refuse_during_merge(state: &State, doing: &str) -> Result<()> {
    if state.merge.is_none() {
        return Ok(());
    }

    Err(Error::stopped(format!(
        "병합하는 중에는 {doing} 수 없습니다.\n\
         병합을 끝내거나 그만두는 방법은 `sm status`에 나옵니다."
    )))
}

pub fn refuse_to_leave_merge(transaction: &Transaction, doing: &str) -> Result<()> {
    if transaction.state().merge.is_none() {
        return Ok(());
    }

    let (head_id, head) = transaction.head_op();
    let started = StartedMerge::find(transaction.writer(), head_id, head);
    let times = match started.undo_count {
        None | Some(1) => String::new(),
        Some(count) => format!("{count}번 "),
    };
    Err(Error::stopped(format!(
        "병합하는 중에는 {doing} 수 없습니다.\n\
         병합을 끝내려면 `sm commit -m \"설명\"`, 그만두려면 `sm undo`를 {times}실행하세요."
    )))
}

fn add_branch(state: &mut State, name: &str, commit: Id) {
    state.branches.push(Branch {
        name: name.to_owned(),
        commit,
        shelf: Id::NONE,
    });
    state
        .branches
        .sort_by(|left, right| left.name.as_bytes().cmp(right.name.as_bytes()));
}
