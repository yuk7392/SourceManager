use std::collections::HashSet;
use std::sync::{Mutex, PoisonError};

use super::{head_commit, timestamp, tree_of};
use crate::store::{
    FileChange, FileValue, Id, JournalState, Op, OpKind, Ref, State, Store, Writer, parallel_map,
};
use crate::work::{
    Folder, FolderGoals, Held, Listing, Opened, Place, Step, Surroundings, Survey, Surveying,
    Unreadable, WorkFile, load_cache, pack_cache, read_stable,
};
use crate::wpath::WPath;
use crate::{Error, ErrorKind, Result};

pub struct Plan {
    pub command: String,
    pub message: String,
    pub state: State,
    pub steps: Vec<Step>,
    pub listing: Option<Listing>,
}

#[derive(Default)]
pub struct Folders {
    pub goals: FolderGoals,
    pub settled: HashSet<Vec<u16>>,
}

pub struct Transaction {
    folder: Folder,
    writer: Writer,
    op_id: Id,
    op: Op,
    state: State,
    surveying: Mutex<Option<Surveying>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tops {
    pub undo: Id,
    pub redo: Id,
}

impl Tops {
    pub fn after(id: Id, op: &Op) -> Self {
        match op.kind {
            OpKind::Normal => Self {
                undo: id,
                redo: Id::NONE,
            },
            OpKind::Undo => Self {
                undo: op.below,
                redo: id,
            },
            OpKind::Redo => Self {
                undo: id,
                redo: op.redo_below,
            },
        }
    }
}

impl Transaction {
    pub fn begin(folder: Folder, writer: Writer) -> Result<Self> {
        let transaction = Self::begin_anyway(folder, writer)?;
        if transaction.interrupted().is_some() {
            return Err(Error::stopped(
                "지난 명령이 도중에 끊겨서 멈췄습니다.\n\
                 `sm undo`로 그 명령을 실행하기 전으로 되돌린 뒤 다시 실행하세요.",
            ));
        }

        Ok(transaction)
    }

    pub(super) fn begin_anyway(folder: Folder, writer: Writer) -> Result<Self> {
        let op_id = writer.head().op;
        let op: Op = writer.read(&op_id)?;
        let state = writer.read(&op.state_after)?;
        Ok(Self {
            folder,
            writer,
            op_id,
            op,
            state,
            surveying: Mutex::new(None),
        })
    }

    pub(super) fn surveying(self, surveying: Surveying) -> Self {
        Self {
            surveying: Mutex::new(Some(surveying)),
            ..self
        }
    }

    pub fn interrupted(&self) -> Option<Id> {
        match self.writer.journal() {
            JournalState::Interrupted(journal) => Some(journal.op),
            _ => None,
        }
    }

    pub fn folder(&self) -> &Folder {
        &self.folder
    }

    pub fn writer(&self) -> &Writer {
        &self.writer
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub(super) fn head_op(&self) -> (Id, &Op) {
        (self.op_id, &self.op)
    }

    pub fn head_commit(&self) -> Result<Id> {
        head_commit(&self.state)
    }

    pub fn head_tree(&self) -> Result<Id> {
        tree_of(&self.writer, self.head_commit()?)
    }

    pub fn survey(&self, also_tracked: &[Id]) -> Result<Survey> {
        let under_way = self
            .surveying
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let tree = self.head_tree()?;
        match under_way {
            Some(surveying) => surveying.finish(&self.writer, tree, also_tracked),
            None => Survey::take(&self.folder, &self.writer, tree, also_tracked),
        }
    }

    pub fn store_changed(
        &self,
        survey: &mut Survey,
        is_wanted: impl Fn(&WPath) -> bool,
    ) -> Result<()> {
        survey.compare_with_head(&self.folder)?;
        survey.read_where(
            &self.folder,
            &|reader| self.writer.put_file(reader),
            |entry| !entry.is_same_as_head() && is_wanted(&entry.path),
        )?;
        let unreadable = survey
            .unreadable
            .iter()
            .filter(|unreadable| is_wanted(&unreadable.path));
        refuse_unreadable(&self.folder, unreadable)
    }

    pub fn cached_listing(&self) -> Option<Listing> {
        load_cache(
            &self.folder,
            self.writer.project(),
            &self.writer.cache_path(),
        )
    }

    pub fn files_at(
        &self,
        paths: &[WPath],
        stored: &HashSet<Ref>,
        listing: Option<&Listing>,
    ) -> Result<Vec<Option<WorkFile>>> {
        let mut surroundings = Surroundings::around(&self.folder, paths.iter())?;
        let mut files = Vec::with_capacity(paths.len());
        let mut unknown = Vec::new();
        for (index, path) in paths.iter().enumerate() {
            let seen = surroundings.file(path)?;
            files.push(seen.and_then(|(stat, attributes)| {
                let cached = listing?.find(path)?.file?;
                let is_trusted = self.folder.tracks_change_time()
                    && cached.is_settled
                    && !cached.is_linked
                    && cached.stat == stat
                    && cached
                        .content
                        .is_some_and(|content| stored.contains(&content));
                is_trusted.then_some(WorkFile {
                    attributes,
                    ..cached
                })
            }));
            if seen.is_some() && files[index].is_none() {
                unknown.push(index);
            }
        }

        let read = parallel_map(&unknown, |&index| {
            read_stable(&self.folder, &paths[index], &|reader| {
                self.writer.put_file(reader)
            })
        });
        let mut unreadable = Vec::new();
        for (index, opened) in unknown.into_iter().zip(read) {
            match opened? {
                Ok(Opened::File(file)) => files[index] = Some(file),
                Ok(Opened::Gone) => {}
                Err(closed) => unreadable.push(closed),
            }
        }

        refuse_unreadable(&self.folder, &unreadable)?;
        Ok(files)
    }

    pub(super) fn files_in_other_case<'p>(
        &self,
        paths: impl Iterator<Item = &'p WPath> + Clone,
    ) -> Result<Vec<(&'p WPath, WPath)>> {
        let mut surroundings = Surroundings::around(&self.folder, paths.clone())?;
        let mut found = Vec::new();
        for path in paths {
            if let Place::File(actual) = surroundings.look(path)?
                && actual != *path
            {
                found.push((path, actual));
            }
        }

        Ok(found)
    }

    pub fn commit(self, plan: Plan) -> Result<Id> {
        let state_after = self.writer.put(&plan.state)?;
        let op = Op {
            previous: self.op_id,
            kind: OpKind::Normal,
            time: timestamp()?,
            command: plan.command,
            message: plan.message,
            state_before: self.op.state_after,
            state_after,
            target: Id::NONE,
            below: Tops::after(self.op_id, &self.op).undo,
            redo_below: Id::NONE,
            changes: changes_of(&plan.steps),
        };
        self.carry_out(op, plan.steps, &Folders::default(), plan.listing)
    }

    pub(super) fn carry_out(
        mut self,
        mut op: Op,
        mut steps: Vec<Step>,
        folders: &Folders,
        listing: Option<Listing>,
    ) -> Result<Id> {
        steps.sort_by(|left, right| left.path.cmp(&right.path));
        let folder = &self.folder;
        let changes_folder = !steps.is_empty() || !folders.goals.is_empty();
        let (op_id, cache) = if !changes_folder && self.interrupted().is_none() {
            let op_id = self.writer.put(&op)?;
            let published = self.writer.publish_during(&op_id, |writer| {
                cache_after(folder, writer, &op, listing, Vec::new())
            });
            (op_id, published.map_err(explain_unsettled)?)
        } else {
            let mut held = Held::hold(folder, steps, &folders.goals).map_err(|refused| {
                if refused.is_cache_wrong {
                    self.writer.forget_cache();
                }

                refused.error
            })?;
            note_folder_names(&mut op, held.dirs_before(), &folders.settled);
            let op_id = self.writer.put(&op)?;
            self.writer.write_journal(&op_id)?;
            let prepared = held.prepare(&self.writer, &|| self.writer.new_tmp_path());
            if let Err(error) = prepared {
                self.writer.clear_journal()?;
                return Err(error);
            }

            let applied = held.apply(&self.writer, &|| self.writer.new_tmp_path());
            if let Err(failure) = applied {
                return Err(give_up(
                    &mut self.writer,
                    failure.error,
                    failure.is_restored,
                ));
            }

            let published = self.writer.publish_during(&op_id, |writer| {
                cache_after(folder, writer, &op, listing, held.results())
            });
            let cache = match published {
                Ok(cache) => cache,
                Err(error) if error.kind == ErrorKind::Unsettled => {
                    return Err(explain_unsettled(error));
                }
                Err(error) => {
                    let restored = held.restore(&self.writer, &|| self.writer.new_tmp_path());
                    return Err(give_up(&mut self.writer, error, restored.is_ok()));
                }
            };
            let _ = self.writer.clear_journal();
            (op_id, cache)
        };

        if let Some(bytes) = cache {
            self.writer.save_cache(&bytes);
        }

        self.writer.finish();
        Ok(op_id)
    }
}

fn cache_after(
    folder: &Folder,
    writer: &Writer,
    op: &Op,
    listing: Option<Listing>,
    placed: Vec<(WPath, Option<WorkFile>)>,
) -> Option<Vec<u8>> {
    let load = || load_cache(folder, writer.project(), &writer.cache_path());
    let mut listing = listing.or_else(load)?;
    let state: State = writer.read(&op.state_after).ok()?;
    let tree = tree_of(writer, head_commit(&state).ok()?).ok()?;
    listing.patch(Vec::new(), placed);
    listing.move_to(writer, tree).ok()?;
    Some(pack_cache(folder, writer.project(), &listing))
}

fn note_folder_names<'a>(
    op: &mut Op,
    names: impl Iterator<Item = &'a WPath>,
    settled: &HashSet<Vec<u16>>,
) {
    let mut known: HashSet<Vec<u16>> = op.folder_names().map(WPath::fold).collect();
    let new = names.filter(|name| {
        let folded = name.fold();
        !settled.contains(&folded) && known.insert(folded)
    });
    op.changes
        .extend(new.cloned().map(FileChange::of_folder_name));
    op.changes
        .sort_by(|left, right| left.place_in_op().cmp(&right.place_in_op()));
}

fn give_up(writer: &mut Writer, error: Error, is_restored: bool) -> Error {
    if is_restored && writer.clear_journal().is_ok() {
        return Error::new(
            error.kind,
            format!("{error}\n폴더는 명령을 실행하기 전으로 되돌렸습니다."),
        );
    }

    Error::new(
        error.kind,
        format!(
            "{error}\n폴더를 되돌리지 못한 채 멈췄습니다. 까닭을 해결한 뒤 `sm undo`를 실행하면 \
             명령을 실행하기 전으로 돌아갑니다."
        ),
    )
}

fn explain_unsettled(error: Error) -> Error {
    if error.kind != ErrorKind::Unsettled {
        return error;
    }

    Error::new(
        error.kind,
        "명령이 끝났는지 확인하지 못했습니다.\n\
         `sm status`로 확인하고 필요하면 `sm undo`를 실행하세요.",
    )
}

pub fn changes_of(steps: &[Step]) -> Vec<FileChange> {
    let mut changes: Vec<FileChange> = steps
        .iter()
        .map(|step| FileChange {
            path: step.path.clone(),
            before: step.before_value(),
            after: step.after,
        })
        .collect();
    changes.sort_by(|left, right| left.path.cmp(&right.path));
    changes
}

pub fn steps_to(
    listing: &Listing,
    wanted: impl IntoIterator<Item = (WPath, Option<Ref>)>,
) -> Vec<Step> {
    wanted
        .into_iter()
        .filter_map(|(path, content)| {
            let before = listing.find(&path).and_then(|entry| entry.file);
            if before.and_then(|file| file.content) == content
                && before.is_some() == content.is_some()
            {
                return None;
            }

            let attributes = before.map_or(0, |file| file.attributes);
            Some(Step {
                path,
                before,
                after: content.map(|content| FileValue {
                    content,
                    attributes,
                }),
            })
        })
        .collect()
}

pub fn refuse_unreadable<'a>(
    folder: &Folder,
    unreadable: impl IntoIterator<Item = &'a Unreadable>,
) -> Result<()> {
    let list: String = unreadable
        .into_iter()
        .map(|unreadable| {
            format!(
                "\n  {}: {}",
                folder.show(&unreadable.path),
                unreadable.reason
            )
        })
        .collect();
    if list.is_empty() {
        return Ok(());
    }

    Err(Error::new(
        ErrorKind::Io,
        format!("읽을 수 없는 파일이 있어 멈췄습니다. 바뀐 것은 없습니다.{list}"),
    ))
}

pub fn save_news(folder: &Folder, store: &Store, survey: &Survey) {
    if survey.has_news() {
        let bytes = pack_cache(folder, store.project(), &survey.listing);
        store.try_save_cache(&bytes);
    }
}
