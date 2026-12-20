use super::resolve::StartedMerge;
use super::transaction::save_news;
use super::undo::first_interrupted;
use super::{Change, Reading, Repo, head_commit, theirs_tree, tree_of};
use crate::Result;
use crate::store::{Id, JournalState, Timestamp};
use crate::work::{Listing, Survey, Unreadable};
use crate::wpath::WPath;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictStatus {
    pub path: WPath,
    pub is_resolved: bool,
    pub is_deleted_by_us: bool,
    pub is_deleted_by_them: bool,
    pub has_marks: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeStatus {
    pub branch: String,
    pub commit: Id,
    pub conflicts: Vec<ConflictStatus>,
    pub undo_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Interrupted {
    Command {
        command: String,
        message: String,
        time: Timestamp,
    },
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub branch: String,
    pub head: Id,
    pub changes: Vec<Change>,
    pub links: Vec<WPath>,
    pub unreadable: Vec<Unreadable>,
    pub merge: Option<MergeStatus>,
    pub interrupted: Option<Interrupted>,
    pub is_another_command_running: bool,
}

impl Repo {
    pub fn status(&self) -> Result<Status> {
        let reading = self.read()?;
        let store = &reading.store;
        let was_running = matches!(store.journal(), JournalState::Running(_));
        let was_in_use = store.is_in_use();
        let survey = self.survey_unsaved(&reading)?;
        let is_another_command_running =
            was_running || store.has_moved_on()? || was_in_use && store.is_in_use();
        Ok(Status {
            branch: reading.state.current.clone(),
            head: head_commit(&reading.state)?,
            changes: unsaved_changes(&survey.listing),
            links: survey.links,
            unreadable: survey.unreadable,
            merge: describe_merge(&reading)?,
            interrupted: describe_interrupted(&reading),
            is_another_command_running,
        })
    }

    pub(super) fn survey_unsaved(&self, reading: &Reading) -> Result<Survey> {
        let folder = self.folder()?;
        let tree = tree_of(&reading.store, head_commit(&reading.state)?)?;
        let theirs = theirs_tree(&reading.store, &reading.state)?;
        let mut survey = Survey::take(&folder, &reading.store, tree, &[theirs])?;
        survey.compare_with_head(&folder)?;
        save_news(&folder, &reading.store, &survey);
        Ok(survey)
    }
}

pub fn unsaved_changes(listing: &Listing) -> Vec<Change> {
    listing
        .entries
        .iter()
        .filter(|entry| !entry.is_same_as_head() && !entry.needs_comparison())
        .map(|entry| Change::of_presence(&entry.path, entry.head.is_some(), entry.file.is_some()))
        .collect()
}

fn describe_merge(reading: &Reading) -> Result<Option<MergeStatus>> {
    let Some(merge) = &reading.state.merge else {
        return Ok(None);
    };
    let started = StartedMerge::find(&reading.store, reading.op_id, &reading.op)?;
    Ok(Some(MergeStatus {
        undo_count: started.undo_count,
        branch: merge.branch.clone(),
        commit: merge.commit,
        conflicts: merge
            .conflicts
            .iter()
            .map(|conflict| ConflictStatus {
                path: conflict.path.clone(),
                is_resolved: conflict.is_resolved,
                is_deleted_by_us: conflict.ours.is_none(),
                is_deleted_by_them: conflict.theirs.is_none(),
                has_marks: started.has_marks(conflict),
            })
            .collect(),
    }))
}

fn describe_interrupted(reading: &Reading) -> Option<Interrupted> {
    let last = match reading.store.journal() {
        JournalState::Interrupted(journal) => journal.op,
        JournalState::Damaged => return Some(Interrupted::Unknown),
        JournalState::Clean | JournalState::Running(_) => return None,
    };
    Some(match first_interrupted(&reading.store, last) {
        Ok((_, op, _)) => Interrupted::Command {
            command: op.command,
            message: op.message,
            time: op.time,
        },
        Err(_) => Interrupted::Unknown,
    })
}
