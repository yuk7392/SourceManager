use std::path::{Component, Path, PathBuf, Prefix};

use super::status::unsaved_changes;
use super::{Reading, Repo, STORE_DIR, head_commit, real_path, timestamp, tree_of};
use crate::store::{CheckReport, FileValue, Id, Op, OpKind, Store, Writer};
use crate::work::{Folder, FolderGoals, Held, Listing, Step, WorkFile, list_files, pack_cache};
use crate::wpath::WPath;
use crate::{Error, Result, win};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyStep {
    Copying,
    Checking,
}

pub type CopyProgress<'a> = &'a mut dyn FnMut(CopyStep, u64, u64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupOutcome {
    pub place: PathBuf,
    pub copied_bytes: u64,
    pub is_new: bool,
    pub check: CheckReport,
    pub unsaved_changes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneOutcome {
    pub root: PathBuf,
    pub branch: String,
    pub files: usize,
    pub copied_bytes: u64,
    pub was_merging: bool,
}

impl Repo {
    pub fn backup(&self, folder: &Path, progress: CopyProgress) -> Result<BackupOutcome> {
        let folder = std::path::absolute(folder).map_err(|error| Error::at_path(folder, &error))?;
        let place = folder.join(self.project_name());
        if is_inside(&folder, &self.root)? {
            return Err(Error::stopped(format!(
                "프로젝트 폴더 안에는 백업할 수 없습니다: {}\n다른 드라이브나 폴더를 고르세요.",
                win::show_path(&folder)
            )));
        }

        if is_inside(&place.join(STORE_DIR), &self.root)? || is_inside(&self.root, &place)? {
            return Err(Error::stopped(format!(
                "사본을 넣을 폴더가 지금 프로젝트 폴더와 겹쳐서 백업하지 않았습니다: {}\n\
                 다른 드라이브나 폴더를 고르세요.",
                win::show_path(&place)
            )));
        }

        refuse_other_files(&place)?;
        let reading = self.read()?;
        let unsaved = unsaved_changes(&self.survey_unsaved(&reading)?.listing);
        let mut mirror = reading.store.mirror_to(&place.join(STORE_DIR))?;
        let is_new = mirror.previous().is_none();
        let copied_bytes = mirror.copy(&mut |done, total| {
            progress(CopyStep::Copying, done, total);
        })?;
        let check = mirror.check(&mut |done, total| progress(CopyStep::Checking, done, total))?;
        if check.has_losses() {
            return Err(Error::damaged(format!(
                "사본을 검사했더니 손상되어 있어 새 사본으로 인정하지 않았습니다: {}\n\
                 `sm verify`로 원본이 온전한지 확인하세요. 원본이 온전하면 사본이 있는 드라이브에 \
                 문제가 있을 수 있으니, 다른 드라이브에 백업하거나 이 사본 폴더를 지우고 다시 \
                 백업하세요.",
                win::show_path(&place)
            )));
        }

        mirror.publish()?;
        Ok(BackupOutcome {
            place,
            copied_bytes,
            is_new,
            check,
            unsaved_changes: unsaved.len(),
        })
    }

    fn project_name(&self) -> PathBuf {
        if let Some(name) = self.root.file_name() {
            return PathBuf::from(name);
        }

        let drive = self
            .root
            .components()
            .find_map(|component| match component {
                Component::Prefix(prefix) => match prefix.kind() {
                    Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Some(letter),
                    _ => None,
                },
                _ => None,
            });
        PathBuf::from(drive.map_or_else(
            || "project".to_owned(),
            |letter| char::from(letter).to_string(),
        ))
    }

    pub fn clone(copy: &Path, target: &Path, progress: CopyProgress) -> Result<CloneOutcome> {
        let store_root = if copy.join(STORE_DIR).is_dir() {
            copy.join(STORE_DIR)
        } else {
            copy.to_path_buf()
        };
        let reading = Reading::of(Store::open(&store_root)?)?;
        let target = std::path::absolute(target).map_err(|error| Error::at_path(target, &error))?;
        if is_inside(&target, &store_root)? {
            return Err(Error::stopped(format!(
                "사본의 기록 폴더 안에는 되살릴 수 없습니다: {}\n다른 폴더를 고르세요.",
                win::show_path(&target)
            )));
        }

        let items = items_in(&target)?;
        let was_present = items.is_some();
        if items.is_some_and(|mut items| items.next().is_some()) {
            return Err(Error::stopped(format!(
                "새 폴더는 없거나 비어 있어야 합니다: {}",
                win::show_path(&target)
            )));
        }

        std::fs::create_dir_all(&target).map_err(|error| Error::at_path(&target, &error))?;
        let cloned = fill_clone(&reading, &target, progress);
        if cloned.is_err() {
            clear_clone(&target, was_present);
        }

        cloned
    }
}

fn items_in(dir: &Path) -> Result<Option<std::fs::ReadDir>> {
    match std::fs::read_dir(dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        items => items.map(Some).map_err(|error| Error::at_path(dir, &error)),
    }
}

fn refuse_other_files(place: &Path) -> Result<()> {
    for item in items_in(place)?.into_iter().flatten() {
        let name = item
            .map_err(|error| Error::at_path(place, &error))?
            .file_name();
        if !name.eq_ignore_ascii_case(STORE_DIR) {
            return Err(Error::stopped(format!(
                "사본을 넣을 폴더에 다른 파일이나 폴더가 있어서 백업하지 않았습니다: {}\n  {}\n\
                 백업할 다른 폴더를 고르세요.",
                win::show_path(place),
                name.display()
            )));
        }
    }

    Ok(())
}

fn existing_path(path: &Path) -> Result<Option<PathBuf>> {
    match win::resolve_root(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        found => found
            .map(Some)
            .map_err(|error| Error::at_path(path, &error)),
    }
}

fn is_inside(path: &Path, dir: &Path) -> Result<bool> {
    let identity_of = |path: &Path| {
        let info = win::open_for_info(path).and_then(|file| win::file_info(&file));
        info.ok().map(|info| (info.volume_serial, info.file_id))
    };
    let Some(dir) = existing_path(dir)? else {
        return Ok(false);
    };
    let existing = path
        .ancestors()
        .find(|path| path.is_dir())
        .ok_or_else(|| Error::stopped(format!("폴더가 없습니다: {}", win::show_path(path))))?;
    let wanted = identity_of(&dir);
    Ok(real_path(existing)?
        .ancestors()
        .any(|path| path == dir || wanted.is_some() && identity_of(path) == wanted))
}

fn start_without_merge(writer: &Writer, reading: &Reading) -> Result<Id> {
    let mut state = reading.state.clone();
    state.merge = None;
    writer.put(&Op {
        previous: reading.op_id,
        kind: OpKind::Normal,
        time: timestamp()?,
        command: "clone".to_owned(),
        message: "진행 중이던 병합 그만두기".to_owned(),
        state_before: Id::NONE,
        state_after: writer.put(&state)?,
        target: Id::NONE,
        below: Id::NONE,
        redo_below: Id::NONE,
        changes: Vec::new(),
    })
}

fn remember(repo: &Repo, tree: Id, placed: Vec<(WPath, Option<WorkFile>)>) -> Result<()> {
    let writer = Writer::open(&repo.store_root())?;
    let mut listing = Listing::empty();
    listing.move_to(&writer, tree)?;
    listing.patch(Vec::new(), placed);
    let bytes = pack_cache(&repo.folder()?, writer.project(), &listing);
    writer.save_cache(&bytes);
    writer.finish();
    Ok(())
}

fn clear_clone(target: &Path, was_present: bool) {
    let Ok(root) = real_path(target) else {
        return;
    };
    for item in std::fs::read_dir(&root).into_iter().flatten().flatten() {
        let path = item.path();
        let _ = match item.file_type() {
            Ok(kind) if kind.is_dir() => std::fs::remove_dir_all(&path),
            _ => std::fs::remove_file(&path),
        };
    }

    if !was_present {
        let _ = std::fs::remove_dir(&root);
    }
}

fn fill_clone(reading: &Reading, target: &Path, progress: CopyProgress) -> Result<CloneOutcome> {
    let Reading { store, state, .. } = reading;
    let root = real_path(target)?;
    let store_root = root.join(STORE_DIR);
    let mut mirror = store.mirror_to(&store_root)?;
    let copied_bytes = mirror.copy(&mut |done, total| {
        progress(CopyStep::Copying, done, total);
    })?;
    let check = mirror.check(&mut |done, total| {
        progress(CopyStep::Checking, done, total);
    })?;
    if check.has_losses() {
        return Err(Error::damaged(format!(
            "사본이 손상되어 있어 새 폴더를 만들지 않았습니다: {}",
            win::show_path(store.root())
        )));
    }

    let tree = tree_of(store, head_commit(state)?)?;
    let folder = Folder::open(&root)?;
    let files = list_files(store, tree)?;
    let count = files.len();
    let steps = files
        .into_iter()
        .map(|(path, content)| Step {
            path,
            before: None,
            after: Some(FileValue {
                content,
                attributes: 0,
            }),
        })
        .collect();
    let tmp = store_root.join("tmp");
    let number = std::sync::atomic::AtomicU64::new(0);
    let new_tmp_path = || {
        let number = number.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        tmp.join(format!("clone-{number}"))
    };
    let mut held = Held::hold(&folder, steps, &FolderGoals::default())?;
    held.prepare(store, &new_tmp_path)?;
    held.apply(store, &new_tmp_path)
        .map_err(|failure| failure.error)?;
    let was_merging = state.merge.is_some();
    if was_merging {
        mirror.publish_followed_by(|writer| start_without_merge(writer, reading))?;
    } else {
        mirror.publish()?;
    }

    let placed = held.results();
    drop(held);
    let repo = Repo::open(&root)?;
    let _ = remember(&repo, tree, placed);
    Ok(CloneOutcome {
        root: target.to_path_buf(),
        branch: state.current.clone(),
        files: count,
        copied_bytes,
        was_merging,
    })
}
