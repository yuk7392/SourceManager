use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::access::{Access, FolderRights, Shelters};
use super::dirs::{Place, Surroundings};
use super::failpoint;
use super::folder::{Folder, KEPT_ATTRIBUTES, now};
use super::listing::WorkFile;
use super::read::{
    Digested, HELD_BY_OTHERS, describe, digest_file, is_gone, is_held_by_others, open_shared,
    stat_of,
};
use crate::store::failpoint::hit;
use crate::store::{FileValue, Store, compute_ref, parallel_map, parallel_map_within};
use crate::win;
use crate::wpath::WPath;
use crate::{Error, Result};

const PATIENCE: Duration = Duration::from_millis(700);
const MOST_PLACING_THREADS: usize = 8;
const WRITTEN_ALONE: u64 = 4 * 1024 * 1024;

const UNTOUCHED: u8 = 0;
const REMOVED: u8 = 1;
const PLACED: u8 = 2;

pub type NewTmpPath<'a> = &'a (dyn Fn() -> PathBuf + Sync);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub path: WPath,
    pub before: Option<WorkFile>,
    pub after: Option<FileValue>,
}

impl Step {
    pub fn before_value(&self) -> Option<FileValue> {
        let file = self.before?;
        Some(FileValue {
            content: file.content?,
            attributes: file.attributes,
        })
    }

    fn is_removal(&self) -> bool {
        self.before.is_some() && self.after.is_none()
    }

    fn is_addition(&self) -> bool {
        self.before.is_none() && self.after.is_some()
    }
}

struct Item {
    step: Step,
    old: Mutex<Option<File>>,
    new: Mutex<Option<File>>,
    stage: AtomicU8,
}

struct WantedDir {
    path: WPath,
    differs_in_case: Option<WPath>,
}

#[derive(Debug, Default)]
pub struct FolderGoals {
    pub present: Vec<WPath>,
    pub absent: Vec<WPath>,
}

impl FolderGoals {
    pub fn is_empty(&self) -> bool {
        self.present.is_empty() && self.absent.is_empty()
    }
}

#[derive(Default)]
struct DirLog {
    removed: Vec<(WPath, Option<Access>)>,
    renamed: Vec<(PathBuf, PathBuf)>,
    created: Vec<WPath>,
}

pub struct Held<'a> {
    folder: &'a Folder,
    items: Vec<Item>,
    wanted_dirs: Vec<WantedDir>,
    empty_dirs_in_the_way: Vec<WPath>,
    kept_dirs: HashSet<Vec<u16>>,
    unwanted_dirs: Vec<WPath>,
    dirs_before: BTreeSet<WPath>,
    log: DirLog,
    shelters: Mutex<Vec<Shelters<'a>>>,
}

#[derive(Debug)]
pub struct ApplyError {
    pub error: Error,
    pub is_restored: bool,
}

#[derive(Debug)]
pub struct HoldError {
    pub error: Error,
    pub is_cache_wrong: bool,
}

impl From<Error> for HoldError {
    fn from(error: Error) -> Self {
        Self {
            error,
            is_cache_wrong: false,
        }
    }
}

impl From<HoldError> for Error {
    fn from(refused: HoldError) -> Self {
        refused.error
    }
}

enum Hold {
    Held(File),
    Locked,
    Changed,
    Unnoticed,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<'a> Held<'a> {
    pub fn hold(
        folder: &'a Folder,
        steps: Vec<Step>,
        goals: &FolderGoals,
    ) -> std::result::Result<Self, HoldError> {
        let mut held = Self {
            folder,
            items: Vec::new(),
            wanted_dirs: Vec::new(),
            empty_dirs_in_the_way: Vec::new(),
            kept_dirs: HashSet::new(),
            unwanted_dirs: Vec::new(),
            dirs_before: BTreeSet::new(),
            log: DirLog::default(),
            shelters: Mutex::default(),
        };
        held.survey_places(&steps, goals)?;
        let files = hold_files(folder, &steps)?;
        held.items = steps
            .into_iter()
            .zip(files)
            .map(|(step, file)| Item {
                step,
                old: Mutex::new(file),
                new: Mutex::new(None),
                stage: AtomicU8::new(UNTOUCHED),
            })
            .collect();
        Ok(held)
    }

    pub fn dirs_before(&self) -> impl Iterator<Item = &WPath> {
        self.dirs_before.iter()
    }

    fn survey_places(&mut self, steps: &[Step], goals: &FolderGoals) -> Result<()> {
        let added: Vec<&WPath> = steps
            .iter()
            .filter(|step| step.is_addition())
            .map(|step| &step.path)
            .collect();
        if added.is_empty() && goals.is_empty() {
            return Ok(());
        }

        let leaving: HashSet<Vec<u16>> = steps
            .iter()
            .filter(|step| step.is_removal())
            .map(|step| step.path.fold())
            .collect();
        let is_leaving = |path: &WPath| leaving.contains(&path.fold());
        let mut surroundings = Surroundings::around(self.folder, added.iter().copied())?;
        let mut seen = HashSet::new();
        let mut wanted = BTreeMap::new();
        let mut blocked = BTreeSet::new();
        let mut present = BTreeSet::new();
        for path in added {
            let mut dir = path.parent();
            while let Some(inside) = dir.filter(|dir| !dir.is_root()) {
                if !seen.insert(inside.clone()) {
                    break;
                }

                dir = inside.parent();
                let differs_in_case = match surroundings.look(&inside)? {
                    Place::Dir(actual) if actual == inside => {
                        present.insert(actual);
                        continue;
                    }
                    Place::Dir(actual) => {
                        self.dirs_before.insert(actual.clone());
                        Some(actual)
                    }
                    Place::Free => None,
                    Place::File(actual) | Place::Behind(actual) if is_leaving(&actual) => None,
                    Place::File(actual) | Place::Behind(actual) | Place::Link(actual) => {
                        blocked.insert(actual);
                        continue;
                    }
                };
                wanted.insert(inside, differs_in_case);
            }

            match surroundings.look(path)? {
                Place::Free | Place::Behind(_) => {}
                Place::File(actual) if actual != *path && is_leaving(&actual) => {}
                Place::File(actual) | Place::Link(actual) => {
                    blocked.insert(actual);
                }
                Place::Dir(actual) => {
                    let inside = surroundings.files_inside(&actual)?;
                    let staying = inside.into_iter().filter(|file| !is_leaving(file));
                    let known = blocked.len();
                    blocked.extend(staying);
                    if blocked.len() == known {
                        present.extend(surroundings.dirs_from(&actual)?);
                        self.empty_dirs_in_the_way.push(actual);
                    }
                }
            }
        }

        if !blocked.is_empty() {
            return Err(Error::stopped(format!(
                "저장하지 않는 파일이 있는 자리에 다른 파일을 놓아야 해서 멈췄습니다. 바뀐 것은 없습니다.{}\n\
                 이 파일들을 다른 곳으로 옮긴 뒤 다시 실행하세요.",
                self.folder.list(&blocked)
            )));
        }

        self.wanted_dirs = wanted
            .into_iter()
            .map(|(path, differs_in_case)| WantedDir {
                path,
                differs_in_case,
            })
            .collect();
        if !goals.is_empty() {
            let mut known: HashSet<Vec<u16>> = seen.iter().map(WPath::fold).collect();
            for path in &goals.present {
                self.want_dir(
                    path,
                    &mut surroundings,
                    &is_leaving,
                    &mut known,
                    &mut present,
                )?;
            }

            for path in &goals.absent {
                if let Place::Dir(actual) = surroundings.look(path)? {
                    present.insert(actual.clone());
                    self.unwanted_dirs.push(actual);
                }
            }

            self.wanted_dirs
                .sort_by(|left, right| left.path.cmp(&right.path));
        }

        surroundings.keep_without_files(&mut present)?;
        self.dirs_before.append(&mut present);
        Ok(())
    }

    fn want_dir(
        &mut self,
        path: &WPath,
        surroundings: &mut Surroundings,
        is_leaving: &impl Fn(&WPath) -> bool,
        known: &mut HashSet<Vec<u16>>,
        present: &mut BTreeSet<WPath>,
    ) -> Result<()> {
        self.kept_dirs.insert(path.fold());
        let place = surroundings.look(path)?;
        if let Place::Dir(actual) = place {
            if actual.name() != path.name() && known.insert(path.fold()) {
                self.wanted_dirs.push(WantedDir {
                    path: path.clone(),
                    differs_in_case: Some(actual.clone()),
                });
            }

            self.dirs_before.insert(actual);
            return Ok(());
        }

        let mut dir = Some(path.clone());
        while let Some(inside) = dir.filter(|dir| !dir.is_root()) {
            if known.contains(&inside.fold()) {
                break;
            }

            dir = inside.parent();
            match surroundings.look(&inside)? {
                Place::Dir(actual) => {
                    self.kept_dirs.insert(actual.fold());
                    present.insert(actual);
                }
                Place::File(actual) | Place::Behind(actual) | Place::Link(actual)
                    if !is_leaving(&actual) =>
                {
                    break;
                }
                _ => {
                    known.insert(inside.fold());
                    self.wanted_dirs.push(WantedDir {
                        path: inside,
                        differs_in_case: None,
                    });
                }
            }
        }

        Ok(())
    }

    pub fn prepare(&self, source: &Store, new_tmp_path: NewTmpPath) -> Result<()> {
        let wanted: Vec<(&Item, FileValue)> = self
            .items
            .iter()
            .filter_map(|item| Some((item, item.step.after?)))
            .collect();
        self.write_new_files(&wanted, source, new_tmp_path)
    }

    fn write_new_files(
        &self,
        wanted: &[(&Item, FileValue)],
        source: &Store,
        new_tmp_path: NewTmpPath,
    ) -> Result<()> {
        let dirs = wanted
            .iter()
            .filter_map(|(item, _)| item.step.path.parent());
        let shelters = Shelters::make(self.folder, dirs, new_tmp_path)?;
        let has_failed = AtomicBool::new(false);
        let write = |&(item, value): &(&Item, FileValue)| {
            if has_failed.load(Ordering::Relaxed) {
                return Ok(());
            }

            hit(failpoint::PREPARE);
            let path = self.folder.path(&item.step.path);
            let tmp = shelters.tmp_path_for(&item.step.path, new_tmp_path());
            let written = write_new_file(source, &tmp, &path, value);
            has_failed.fetch_or(written.is_err(), Ordering::Relaxed);
            *lock(&item.new) = Some(written?);
            Ok(())
        };
        let (large, small): (Vec<_>, Vec<_>) = wanted
            .iter()
            .copied()
            .partition(|(_, value)| value.content.size >= WRITTEN_ALONE);
        let written = parallel_map(&small, write)
            .into_iter()
            .collect::<Result<()>>()
            .and_then(|()| large.iter().try_for_each(write));
        lock(&self.shelters).push(shelters);
        written
    }

    pub fn apply(
        &mut self,
        source: &Store,
        new_tmp_path: NewTmpPath,
    ) -> std::result::Result<(), ApplyError> {
        self.carry_out(new_tmp_path).map_err(|error| ApplyError {
            error,
            is_restored: self.restore(source, new_tmp_path).is_ok(),
        })
    }

    fn at(&self, path: &WPath) -> impl Fn(io::Error) -> Error {
        let full_path = self.folder.path(path);
        move |error| Error::at_path(&full_path, &error)
    }

    fn in_the_way<'p>(&'p self, path: &'p WPath) -> impl Fn(io::Error) -> Error + 'p {
        move |error| {
            if error.kind() != io::ErrorKind::AlreadyExists {
                return self.at(path)(error);
            }

            Error::stopped(format!(
                "명령이 도는 사이에 같은 이름의 파일이나 폴더가 새로 생겨서 멈췄습니다.{}\n\
                 다른 곳으로 옮긴 뒤 다시 실행하세요.",
                self.folder.list([path])
            ))
        }
    }

    fn for_each(
        &self,
        is_wanted: impl Fn(&Item) -> bool,
        work: impl Fn(&Item) -> Result<()> + Sync,
    ) -> Result<()> {
        let mut by_dir: HashMap<Option<WPath>, Vec<&Item>> = HashMap::new();
        for item in self.items.iter().filter(|item| is_wanted(item)) {
            by_dir
                .entry(item.step.path.parent())
                .or_default()
                .push(item);
        }

        let mut dirs: Vec<Vec<&Item>> = by_dir.into_values().collect();
        dirs.sort_by_key(|items| Reverse(items.len()));
        let has_failed = AtomicBool::new(false);
        parallel_map_within(MOST_PLACING_THREADS, &dirs, |items| {
            for item in items {
                if has_failed.load(Ordering::Relaxed) {
                    break;
                }

                let done = work(item);
                has_failed.fetch_or(done.is_err(), Ordering::Relaxed);
                done?;
            }

            Ok(())
        })
        .into_iter()
        .collect()
    }

    fn carry_out(&mut self, new_tmp_path: NewTmpPath) -> Result<()> {
        self.for_each(
            |item| item.step.is_removal(),
            |item| {
                self.remove_old(item)?;
                hit(failpoint::REMOVED);
                Ok(())
            },
        )?;
        let mut rights = FolderRights::new(self.folder, new_tmp_path);
        self.remove_emptied_dirs(&mut rights);
        self.remove_empty_dirs_in_the_way(&mut rights)?;
        self.make_wanted_dirs()?;
        self.for_each(
            |item| item.step.after.is_some(),
            |item| {
                self.remove_old(item)?;
                hit(failpoint::REPLACING);
                self.place_new(item)?;
                hit(failpoint::PLACED);
                Ok(())
            },
        )?;
        hit(failpoint::APPLIED);
        Ok(())
    }

    fn remove_old(&self, item: &Item) -> Result<()> {
        let mut old = lock(&item.old);
        if let Some(file) = old.as_ref() {
            win::delete_open_file(file).map_err(self.at(&item.step.path))?;
            item.stage.store(REMOVED, Ordering::Relaxed);
            *old = None;
        }

        Ok(())
    }

    fn place_new(&self, item: &Item) -> Result<()> {
        let path = self.folder.path(&item.step.path);
        let new = lock(&item.new);
        let file = new
            .as_ref()
            .ok_or_else(|| Error::stopped(format!("놓을 파일이 없습니다: {}", item.step.path)))?;
        if failpoint::place_fails() {
            return Err(Error::stopped("시험용 실패"));
        }

        win::retry_on(&HELD_BY_OTHERS, PATIENCE, || {
            win::rename_open_file(file, &path, false)
        })
        .map_err(self.in_the_way(&item.step.path))?;
        item.stage.store(PLACED, Ordering::Relaxed);
        Ok(())
    }

    fn remove_emptied_dirs(&mut self, rights: &mut FolderRights) {
        let renamed = self.wanted_dirs.iter();
        let mut needed: HashSet<WPath> = renamed
            .filter_map(|wanted| wanted.differs_in_case.clone())
            .collect();
        let mut by_depth: BTreeMap<usize, BTreeSet<WPath>> = BTreeMap::new();
        for item in &self.items {
            if item.step.after.is_some() {
                let mut dir = item.step.path.parent();
                while let Some(inside) = dir {
                    dir = inside.parent();
                    if !needed.insert(inside) {
                        break;
                    }
                }
            } else if let Some(dir) = item.step.path.parent() {
                let depth = dir.components().count();
                by_depth.entry(depth).or_default().insert(dir);
            }
        }

        for dir in &self.unwanted_dirs {
            let depth = dir.components().count();
            by_depth.entry(depth).or_default().insert(dir.clone());
        }

        let is_kept =
            |dir: &WPath| !self.kept_dirs.is_empty() && self.kept_dirs.contains(&dir.fold());
        while let Some((depth, dirs)) = by_depth.pop_last() {
            for dir in dirs.into_iter().filter(|dir| !dir.is_root()) {
                if needed.contains(&dir) || is_kept(&dir) {
                    continue;
                }

                let path = self.folder.path(&dir);
                let is_empty = fs::read_dir(&path).is_ok_and(|mut items| items.next().is_none());
                if !is_empty {
                    continue;
                }

                let Ok(access) = rights.of(&dir) else {
                    continue;
                };
                let is_own = |access| rights.is_own(&dir, access);
                if access.as_ref().is_some_and(is_own) || fs::remove_dir(&path).is_err() {
                    continue;
                }

                if let Some(upper) = dir.parent() {
                    by_depth.entry(depth - 1).or_default().insert(upper);
                }

                self.log.removed.push((dir, access));
                hit(failpoint::DIR_REMOVED);
            }
        }
    }

    fn remove_empty_dirs_in_the_way(&mut self, rights: &mut FolderRights) -> Result<()> {
        for top in std::mem::take(&mut self.empty_dirs_in_the_way) {
            let mut found = vec![top];
            let mut next = 0;
            while next < found.len() {
                let dir = found[next].clone();
                next += 1;
                let path = self.folder.path(&dir);
                let entries = match win::list_dir(&path, &mut win::DirBuffer::new()) {
                    Ok(entries) => entries,
                    Err(error) if is_gone(&error) => continue,
                    Err(error) => return Err(Error::at_path(&path, &error)),
                };
                found.extend(entries.iter().filter_map(|entry| dir.join(&entry.name)));
            }

            for dir in found.into_iter().rev() {
                let path = self.folder.path(&dir);
                if !path.is_dir() {
                    continue;
                }

                let access = rights.of(&dir)?;
                match fs::remove_dir(&path) {
                    Ok(()) => {
                        self.log.removed.push((dir, access));
                        hit(failpoint::DIR_REMOVED);
                    }
                    Err(error) if is_gone(&error) => {}
                    Err(error) => return Err(self.at(&dir)(error)),
                }
            }
        }

        Ok(())
    }

    fn make_wanted_dirs(&mut self) -> Result<()> {
        for wanted in &self.wanted_dirs {
            let path = self.folder.path(&wanted.path);
            let parent = wanted.path.parent().unwrap_or_default();
            let differing = wanted.differs_in_case.as_ref();
            if let Some(present) = differing.and_then(|actual| parent.join(actual.name())) {
                let present = self.folder.path(&present);
                let renamed = win::retry_on(&HELD_BY_OTHERS, PATIENCE, || {
                    win::rename_path(&present, &path, false)
                });
                match renamed {
                    Ok(()) => {
                        self.log.renamed.push((present, path));
                        hit(failpoint::DIR_RENAMED);
                        continue;
                    }
                    Err(error) if is_gone(&error) => {}
                    Err(error) => return Err(self.at(&wanted.path)(error)),
                }
            }

            match fs::create_dir(&path) {
                Ok(()) => {
                    self.log.created.push(wanted.path.clone());
                    hit(failpoint::DIR_CREATED);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => {}
                Err(error) => return Err(self.in_the_way(&wanted.path)(error)),
            }
        }

        Ok(())
    }

    pub fn restore(&mut self, source: &Store, new_tmp_path: NewTmpPath) -> Result<()> {
        self.for_each(
            |item| item.stage.load(Ordering::Relaxed) == PLACED,
            |item| {
                let mut new = lock(&item.new);
                if let Some(file) = new.as_ref() {
                    win::delete_open_file(file).map_err(self.at(&item.step.path))?;
                }

                *new = None;
                item.stage.store(REMOVED, Ordering::Relaxed);
                hit(failpoint::RESTORING);
                Ok(())
            },
        )?;
        while let Some(dir) = self.log.created.pop() {
            remove_made_dir(&self.folder.path(&dir)).map_err(self.at(&dir))?;
        }

        while let Some((present, wanted)) = self.log.renamed.pop() {
            win::retry_on(&HELD_BY_OTHERS, PATIENCE, || {
                win::rename_path(&wanted, &present, false)
            })
            .map_err(|error| Error::at_path(&wanted, &error))?;
            hit(failpoint::RESTORING);
        }

        self.log
            .removed
            .sort_by(|(left, _), (right, _)| left.cmp(right));
        for (dir, access) in std::mem::take(&mut self.log.removed) {
            let path = self.folder.path(&dir);
            match fs::create_dir(&path) {
                Ok(()) => access
                    .map_or(Ok(()), |access| access.give_back_to(&path))
                    .map_err(self.at(&dir))?,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(self.at(&dir)(error)),
            }
        }

        let lost: Vec<(&Item, FileValue)> = self
            .items
            .iter()
            .filter(|item| item.stage.load(Ordering::Relaxed) == REMOVED)
            .filter_map(|item| Some((item, item.step.before_value()?)))
            .collect();
        self.write_new_files(&lost, source, new_tmp_path)?;
        self.for_each(
            |item| {
                item.stage.load(Ordering::Relaxed) == REMOVED && item.step.before_value().is_some()
            },
            |item| {
                self.place_new(item)?;
                hit(failpoint::RESTORING);
                Ok(())
            },
        )
    }

    pub fn take_back(&mut self) {
        for item in &self.items {
            if item.stage.load(Ordering::Relaxed) == PLACED
                && let Some(file) = lock(&item.new).take()
            {
                let _ = win::delete_open_file(&file);
                item.stage.store(REMOVED, Ordering::Relaxed);
            }
        }

        while let Some(dir) = self.log.created.pop() {
            let _ = remove_made_dir(&self.folder.path(&dir));
        }
    }

    pub fn results(&self) -> Vec<(WPath, Option<WorkFile>)> {
        let seen_at = now();
        parallel_map(&self.items, |item| {
            let placed = item.step.after.and_then(|value| {
                let new = lock(&item.new);
                let info = win::file_info(new.as_ref()?).ok()?;
                Some(describe(self.folder, &info, Some(value.content), seen_at))
            });
            (item.step.path.clone(), placed)
        })
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        for item in &self.items {
            if item.stage.load(Ordering::Relaxed) != PLACED
                && let Some(file) = lock(&item.new).take()
            {
                let _ = win::delete_open_file(&file);
            }
        }
    }
}

fn remove_made_dir(path: &Path) -> io::Result<()> {
    match win::retry_on(&HELD_BY_OTHERS, PATIENCE, || fs::remove_dir(path)) {
        Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty || is_gone(&error) => Ok(()),
        removed => removed,
    }
}

fn write_new_file(store: &Store, tmp: &Path, path: &Path, value: FileValue) -> Result<File> {
    let at = |error| Error::at_path(path, &error);
    let mut file = win::create_held(tmp).map_err(at)?;
    let written = store
        .read_file(&value.content, &mut |part| file.write_all(part).map_err(at))
        .and_then(|()| {
            let kept = value.attributes & KEPT_ATTRIBUTES;
            if kept == 0 {
                return Ok(());
            }

            win::set_open_file_attributes(&file, kept | win::ATTRIBUTE_ARCHIVE).map_err(at)
        });
    match written {
        Ok(()) => Ok(file),
        Err(error) => {
            let _ = win::delete_open_file(&file);
            Err(error)
        }
    }
}

fn hold_files(
    folder: &Folder,
    steps: &[Step],
) -> std::result::Result<Vec<Option<File>>, HoldError> {
    let started = Instant::now();
    let mut files: Vec<Option<File>> = steps.iter().map(|_| None).collect();
    let mut waiting: Vec<usize> = (0..steps.len())
        .filter(|&index| steps[index].before.is_some())
        .collect();
    let mut changed = Vec::new();
    let mut unnoticed = Vec::new();
    loop {
        let holds = parallel_map(&waiting, |&index| hold_file(folder, &steps[index]));
        let mut locked = Vec::new();
        for (index, hold) in waiting.into_iter().zip(holds) {
            match hold? {
                Hold::Held(file) => files[index] = Some(file),
                Hold::Locked => locked.push(index),
                Hold::Changed => changed.push(&steps[index].path),
                Hold::Unnoticed => unnoticed.push(&steps[index].path),
            }
        }

        if !unnoticed.is_empty() {
            let error = Error::stopped(format!(
                "`sm status`에 나오지 않던 변경이 있어 멈췄습니다. 바뀐 것은 없습니다.{}\n\
                 다시 실행하면 이 파일을 저장하지 않은 변경으로 다룹니다.",
                folder.list(unnoticed)
            ));
            return Err(HoldError {
                error,
                is_cache_wrong: true,
            });
        }

        if !changed.is_empty() {
            return Err(Error::stopped(format!(
                "명령이 도는 사이에 바뀐 파일이 있어 멈췄습니다. 바꾼 것은 없습니다.{}\n다시 실행하세요.",
                folder.list(changed)
            ))
            .into());
        }

        if locked.is_empty() {
            return Ok(files);
        }

        if started.elapsed() >= PATIENCE {
            let names = locked.iter().map(|&index| &steps[index].path);
            return Err(Error::stopped(format!(
                "다른 프로그램이 쓰고 있는 파일이 있어 멈췄습니다. 바뀐 것은 없습니다.{}\n\
                 그 프로그램을 닫고 다시 실행하세요.",
                folder.list(names)
            ))
            .into());
        }

        std::thread::sleep(Duration::from_millis(50));
        waiting = locked;
    }
}

fn hold_file(folder: &Folder, step: &Step) -> Result<Hold> {
    let path = folder.path(&step.path);
    let Some((expected, content)) = step
        .before
        .and_then(|expected| Some((expected, expected.content?)))
    else {
        return Ok(Hold::Changed);
    };
    let opened = refuse_running_program(&path).and_then(|()| win::open_held(&path));
    let file = match opened {
        Ok(file) => file,
        Err(error) if is_gone(&error) => return Ok(Hold::Changed),
        Err(error) if is_held_by_others(&error) => return Ok(Hold::Locked),
        Err(error) => return Err(Error::at_path(&path, &error)),
    };
    let at = |error| Error::at_path(&path, &error);
    let info = win::file_info(&file).map_err(at)?;
    if info.attributes & KEPT_ATTRIBUTES != expected.attributes {
        return Ok(Hold::Changed);
    }

    let is_stat_same = stat_of(&info) == expected.stat;
    if expected.is_settled && is_stat_same && !expected.is_remembered {
        return Ok(Hold::Held(file));
    }

    let readable = match open_shared(&path) {
        Ok(Some(readable)) => readable,
        Ok(None) => return Ok(Hold::Changed),
        Err(error) if is_held_by_others(&error) => return Ok(Hold::Locked),
        Err(error) => return Err(at(error)),
    };
    if win::file_info(&readable).map_err(at)?.file_id != info.file_id {
        return Ok(Hold::Changed);
    }

    let seen = digest_file(&readable, info.size, &|reader| compute_ref(reader))?;
    Ok(match seen {
        Digested::Content(seen) if seen == content => Hold::Held(file),
        Digested::Content(_) if is_stat_same && expected.is_remembered => Hold::Unnoticed,
        Digested::Content(_) => Hold::Changed,
        Digested::Failed(error) if is_held_by_others(&error) => Hold::Locked,
        Digested::Failed(error) => return Err(at(error)),
    })
}

fn refuse_running_program(path: &Path) -> io::Result<()> {
    let opened = OpenOptions::new()
        .write(true)
        .share_mode(win::SHARE_ALL)
        .open(path);
    match opened {
        Err(error)
            if error.raw_os_error() == Some(win::ERROR_SHARING_VIOLATION) && is_program(path)? =>
        {
            Err(error)
        }
        _ => Ok(()),
    }
}

fn is_program(path: &Path) -> io::Result<bool> {
    let mut start = Vec::new();
    if let Some(file) = open_shared(path)? {
        file.take(2).read_to_end(&mut start)?;
    }

    Ok(start == b"MZ")
}
