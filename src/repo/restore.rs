use std::collections::BTreeMap;

use super::names::find_commit;
use super::selection::Selection;
use super::transaction::{Plan, steps_to};
use super::{Change, Repo, theirs_tree, tree_of};
use crate::store::Ref;
use crate::work::{Step, list_files};
use crate::wpath::WPath;
use crate::{Error, ErrorKind, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreOutcome {
    pub changes: Vec<Change>,
}

impl Repo {
    pub fn restore(&self, paths: &[WPath], from: Option<&str>) -> Result<RestoreOutcome> {
        if paths.is_empty() {
            return Err(Error::new(
                ErrorKind::Usage,
                "되돌릴 파일을 적으세요. 전체를 되돌리려면 `sm restore .`을 실행하세요.",
            ));
        }

        let transaction = self.begin()?;
        let store = transaction.writer();
        let state = transaction.state().clone();
        let source = match from {
            Some(name) => tree_of(store, find_commit(store, &state, name)?)?,
            None => transaction.head_tree()?,
        };
        let theirs = theirs_tree(store, &state)?;
        let mut survey = transaction.survey(&[theirs])?;
        let selection = Selection::new(paths);
        let mut wanted: BTreeMap<WPath, Option<Ref>> = survey
            .listing
            .entries
            .iter()
            .filter(|entry| entry.head.is_some() && selection.contains(&entry.path))
            .map(|entry| (entry.path.clone(), None))
            .collect();
        for (path, content) in list_files(store, source)? {
            if selection.contains(&path) {
                wanted.insert(path, Some(content));
            }
        }

        let unmatched = selection.unmatched();
        if !unmatched.is_empty() {
            return Err(Error::stopped(format!(
                "저장된 적이 없는 파일이라 되돌릴 내용이 없습니다. 바뀐 것은 없습니다.{}",
                transaction.folder().list(&unmatched)
            )));
        }

        transaction.store_changed(&mut survey, |path| {
            wanted.contains_key(path) || wanted.keys().any(|inside| inside.is_inside(path))
        })?;
        let steps = steps_to(&survey.listing, wanted);
        let changes = changes_made(&steps);
        if steps.is_empty() {
            return Ok(RestoreOutcome { changes });
        }

        let from = from.map(|name| format!("{name}에서 ")).unwrap_or_default();
        transaction.commit(Plan {
            command: "restore".to_owned(),
            message: format!("{from}{}", summarize(paths)),
            state,
            steps,
            listing: Some(survey.listing),
        })?;
        Ok(RestoreOutcome { changes })
    }
}

pub fn changes_made(steps: &[Step]) -> Vec<Change> {
    steps
        .iter()
        .map(|step| Change::of_presence(&step.path, step.before.is_some(), step.after.is_some()))
        .collect()
}

pub fn summarize(paths: &[WPath]) -> String {
    let Some(first) = paths.first() else {
        return String::new();
    };
    let first = if first.is_root() {
        "전체".to_owned()
    } else {
        first.to_string()
    };
    match paths.len() {
        1 => first,
        count => format!("{first} 외 {}개", count - 1),
    }
}
