use std::path::{Component, Path, PathBuf, Prefix};

use super::status::unsaved_changes;
use super::{Reading, Repo, STORE_DIR, head_commit, real_path, timestamp, tree_of};
use crate::store::{CheckReport, FileValue, Id, Op, OpKind, Store, Writer, project_at};
use crate::work::{
    Folder, FolderGoals, Held, Listing, Step, Unreadable, WorkFile, list_files, list_lines,
    pack_cache,
};
use crate::wpath::{WPath, quote_for_shell};
use crate::{Error, ErrorKind, Result, win};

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
    pub unreadable: Vec<Unreadable>,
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
        if folder.as_os_str().is_empty() {
            return Err(Error::new(ErrorKind::Usage, "백업할 폴더를 적으세요."));
        }

        let folder = std::path::absolute(folder).map_err(|error| Error::at_path(folder, &error))?;
        if is_inside(&folder, &self.root)? {
            return Err(Error::stopped(format!(
                "프로젝트 폴더 안에는 백업할 수 없습니다: {}\n다른 드라이브나 폴더를 고르세요.",
                win::show_path(&folder)
            )));
        }

        let reading = self.read()?;
        let project = reading.store.project();
        let is_copy = project_at(&folder.join(STORE_DIR)).as_ref() == Some(project);
        let place = if is_copy {
            folder
        } else {
            folder.join(self.project_name())
        };
        if is_inside(&place.join(STORE_DIR), &self.root)? || is_inside(&self.root, &place)? {
            return Err(Error::stopped(format!(
                "사본을 넣을 폴더가 지금 프로젝트 폴더와 겹쳐서 백업하지 않았습니다: {}\n\
                 다른 드라이브나 폴더를 고르세요.",
                win::show_path(&place)
            )));
        }

        refuse_other_files(&place)?;
        let survey = self.survey_unsaved(&reading)?;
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
            unsaved_changes: unsaved_changes(&survey.listing).len(),
            unreadable: survey.unreadable,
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
        if copy.as_os_str().is_empty() || target.as_os_str().is_empty() {
            return Err(Error::new(
                ErrorKind::Usage,
                "사본이 있는 폴더와 새로 만들 폴더를 적으세요.",
            ));
        }

        let store_root = find_copy(copy, target)?;
        let reading = Reading::of(Store::open(&store_root)?)?;
        let target = std::path::absolute(target).map_err(|error| Error::at_path(target, &error))?;
        if is_inside(&target, &store_root)? {
            return Err(Error::stopped(format!(
                "사본의 기록 폴더 안에는 되살릴 수 없습니다: {}\n다른 폴더를 고르세요.",
                win::show_path(&target)
            )));
        }

        if items_in(&target)?.is_some_and(|mut items| items.next().is_some()) {
            return Err(Error::stopped(format!(
                "새 폴더는 없거나 비어 있어야 합니다: {}",
                win::show_path(&target)
            )));
        }

        let mut made = Vec::new();
        let cloned = make_dirs(&target, &mut made)
            .and_then(|()| real_path(&target))
            .and_then(|root| {
                make_dir(&root.join(STORE_DIR))?;
                let filled = fill_clone(&reading, &root, progress);
                if filled.is_err() {
                    let _ = std::fs::remove_dir_all(root.join(STORE_DIR));
                }

                filled
            });
        if cloned.is_err() {
            for dir in made.iter().rev() {
                let _ = std::fs::remove_dir(dir);
            }
        }

        Ok(CloneOutcome {
            root: target,
            ..cloned?
        })
    }
}

fn find_copy(copy: &Path, target: &Path) -> Result<PathBuf> {
    let inside = copy.join(STORE_DIR);
    if inside.is_dir() {
        return Ok(inside);
    }

    if !copy.is_dir() {
        return Err(Error::stopped(format!(
            "폴더가 없습니다: {}",
            win::show_path(copy)
        )));
    }

    let is_copy = |dir: &PathBuf| project_at(&dir.join(STORE_DIR)).is_some();
    let items = items_in(copy)?.into_iter().flatten().flatten();
    let mut found: Vec<PathBuf> = items.map(|item| item.path()).filter(is_copy).collect();
    if found.is_empty() {
        return Ok(copy.to_path_buf());
    }

    found.sort();
    let quote = |path: &Path| quote_for_shell(win::show_path(path));
    let command = |path: &PathBuf| format!("sm clone {} {}", quote(path), quote(target));
    Err(Error::stopped(format!(
        "이 폴더는 사본이 아니라 사본이 들어 있는 폴더입니다: {}\n\
         되살릴 사본을 골라 다시 실행하세요.{}",
        win::show_path(copy),
        list_lines(found.iter().map(command))
    )))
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
                 이 파일이나 폴더를 다른 곳으로 옮기고 다시 실행하거나, 백업할 다른 폴더를 고르세요.",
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

fn make_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir(dir).map_err(|error| Error::at_path(dir, &error))
}

fn make_dirs(target: &Path, made: &mut Vec<PathBuf>) -> Result<()> {
    let missing: Vec<&Path> = target.ancestors().take_while(|dir| !dir.exists()).collect();
    for dir in missing.into_iter().rev() {
        make_dir(dir)?;
        made.push(dir.to_path_buf());
    }

    Ok(())
}

fn fill_clone(reading: &Reading, root: &Path, progress: CopyProgress) -> Result<CloneOutcome> {
    let Reading { store, state, .. } = reading;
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
    let folder = Folder::open(root)?;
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
    let was_merging = state.merge.is_some();
    let finished = held
        .apply(store, &new_tmp_path)
        .map_err(|failure| failure.error)
        .and_then(|()| match was_merging {
            true => mirror.publish_followed_by(|writer| start_without_merge(writer, reading)),
            false => mirror.publish(),
        });
    if let Err(error) = finished {
        held.take_back();
        return Err(error);
    }

    let placed = held.results();
    drop(held);
    let _ = Repo::open(root).and_then(|repo| remember(&repo, tree, placed));
    Ok(CloneOutcome {
        root: root.to_path_buf(),
        branch: state.current.clone(),
        files: count,
        copied_bytes,
        was_merging,
    })
}
