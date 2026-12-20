use std::collections::{BTreeMap, HashMap, HashSet};

use super::branch::say_where_shelved;
use super::names::find_commit;
use super::selection::Selection;
use super::transaction::{Plan, steps_to};
use super::{Change, Repo, dirs_above, theirs_tree, tree_of};
use crate::store::Ref;
use crate::work::{Listing, Step, list_files};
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

        let transaction = self.begin_and_survey()?;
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
                "저장된 적이 없는 파일이라 되돌릴 내용이 없습니다. 바뀐 것은 없습니다.{}{}",
                transaction.folder().list(&unmatched),
                say_where_shelved(&transaction, &unmatched)?
            )));
        }

        let wanted = fit_names(&survey.listing, &selection, wanted);
        let dirs = dirs_above(wanted.keys());
        transaction.store_changed(&mut survey, |path| {
            wanted.contains_key(path) || dirs.contains(path)
        })?;
        let mut steps = steps_to(&survey.listing, wanted);
        keep_attributes_of_renamed(&mut steps);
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

fn fit_names(
    listing: &Listing,
    selection: &Selection,
    wanted: BTreeMap<WPath, Option<Ref>>,
) -> BTreeMap<WPath, Option<Ref>> {
    let is_present = |path: &WPath| listing.find(path).is_some_and(|entry| entry.file.is_some());
    if wanted
        .iter()
        .all(|(path, content)| content.is_none() || is_present(path))
    {
        return wanted;
    }

    let taken: HashSet<Vec<u16>> = wanted.keys().map(WPath::fold).collect();
    let mut files = HashMap::new();
    let mut dirs: HashMap<Vec<u16>, PresentDir> = HashMap::new();
    for entry in listing.entries.iter().filter(|entry| entry.file.is_some()) {
        let path = &entry.path;
        let folded = path.fold();
        let is_taken = taken.contains(&folded);
        files.insert(folded, path);
        let stays = !is_taken || wanted.get(path).is_some_and(Option::is_some);
        let is_untouched = stays && (is_taken || !selection.contains(path));
        let mut dir = path.parent();
        while let Some(inside) = dir.filter(|dir| !dir.is_root()) {
            dir = inside.parent();
            let present = dirs.entry(inside.fold()).or_insert_with(|| PresentDir {
                path: inside,
                has_untouched: false,
                has_staying: false,
                has_leaving: false,
            });
            present.has_untouched |= is_untouched;
            present.has_staying |= stays;
            present.has_leaving |= !stays;
        }
    }

    let mut fitted = wanted.clone();
    for (path, content) in wanted.iter().filter(|(_, content)| content.is_some()) {
        let mut place = WPath::root();
        for name in path.parent().unwrap_or_default().components() {
            let inside = place.join(name).unwrap_or_default();
            let present = dirs.get(&inside.fold()).filter(|dir| dir.keeps_its_name());
            let name = present.map_or(name, |dir| dir.path.name());
            place = place.join(name).unwrap_or_default();
        }

        let place = place.join(path.name()).unwrap_or_default();
        if place != *path && !wanted.get(&place).is_some_and(Option::is_some) {
            fitted.remove(path);
            fitted.insert(place.clone(), *content);
        }

        let present = files.get(&path.fold()).copied();
        if let Some(present) = present.filter(|present| **present != place) {
            fitted.entry(present.clone()).or_insert(None);
        }
    }

    fitted
}

struct PresentDir {
    path: WPath,
    has_untouched: bool,
    has_staying: bool,
    has_leaving: bool,
}

impl PresentDir {
    fn keeps_its_name(&self) -> bool {
        self.has_untouched || self.has_staying && !self.has_leaving
    }
}

fn keep_attributes_of_renamed(steps: &mut [Step]) {
    let leaving: HashMap<Vec<u16>, u32> = steps
        .iter()
        .filter(|step| step.after.is_none())
        .filter_map(|step| Some((step.path.fold(), step.before?.attributes)))
        .collect();
    for step in steps.iter_mut().filter(|step| step.before.is_none()) {
        if let (Some(after), Some(attributes)) = (&mut step.after, leaving.get(&step.path.fold())) {
            after.attributes = *attributes;
        }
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
