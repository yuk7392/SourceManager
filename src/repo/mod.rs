mod backup;
mod branch;
mod commit;
mod compare;
mod history;
mod ignore;
mod merge;
mod merge_trees;
mod names;
mod paths;
mod resolve;
mod restore;
mod selection;
mod status;
mod switch;
mod transaction;
mod undo;
mod verify;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::{fs, io};

pub use backup::{BackupOutcome, CloneOutcome, CopyProgress, CopyStep};
pub use branch::BranchInfo;
pub use commit::{CommitOptions, CommitOutcome};
pub use compare::{
    Body, ComparedFile, DiffHunk, DiffLine, DiffOptions, LARGEST_TEXT, ShowFile, Side,
};
pub use history::{LogEntry, LogOptions};
pub use ignore::IgnoreOutcome;
pub use merge::MergeOutcome;
pub use resolve::{Resolution, ResolveOutcome};
pub use restore::RestoreOutcome;
pub use selection::Selection;
pub use status::{ConflictStatus, Interrupted, MergeStatus, Status};
pub use switch::SwitchOutcome;
pub use transaction::{Plan, Transaction, steps_to};
pub use undo::{UndoEntry, UndoOutcome};
pub use verify::{Affected, Owner, VerifyReport};

use crate::store::{Branch, Commit, Id, Op, OpKind, State, Store, Timestamp, Writer};
use crate::suggest::closest;
use crate::work::Surveying;
use crate::wpath::WPath;
use crate::{Error, Result, win, work};

pub const MEGABYTE: u64 = 1024 * 1024;
pub const LARGE_FILE: u64 = 100 * MEGABYTE;
pub const FIRST_BRANCH: &str = "main";

const STORE_DIR: &str = ".sm";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub path: WPath,
    pub kind: ChangeKind,
}

impl Change {
    pub fn of_presence(path: &WPath, was_present: bool, is_present: bool) -> Self {
        let kind = match (was_present, is_present) {
            (false, _) => ChangeKind::Added,
            (true, false) => ChangeKind::Deleted,
            (true, true) => ChangeKind::Modified,
        };
        Self {
            path: path.clone(),
            kind,
        }
    }
}

pub struct Repo {
    root: PathBuf,
    typed_root: PathBuf,
    start: PathBuf,
    here: WPath,
}

pub struct Reading {
    pub store: Store,
    pub op_id: Id,
    pub op: Op,
    pub state: State,
}

impl Repo {
    pub fn init(dir: &Path) -> Result<Self> {
        let root = real_path(dir)?;
        let writer = Writer::create(&root.join(STORE_DIR), |writer| {
            let state = writer.put(&State {
                current: FIRST_BRANCH.to_owned(),
                branches: vec![Branch {
                    name: FIRST_BRANCH.to_owned(),
                    commit: Id::NONE,
                    shelf: Id::NONE,
                }],
                merge: None,
            })?;
            writer.put(&Op {
                previous: Id::NONE,
                kind: OpKind::Normal,
                time: timestamp()?,
                command: "init".to_owned(),
                message: "버전 관리를 시작".to_owned(),
                state_before: Id::NONE,
                state_after: state,
                target: Id::NONE,
                below: Id::NONE,
                redo_below: Id::NONE,
                changes: Vec::new(),
            })
        })?;
        writer.finish();
        Self::open(dir)
    }

    pub fn open(start: &Path) -> Result<Self> {
        let start = if start.is_absolute() {
            start.to_path_buf()
        } else {
            std::path::absolute(start).map_err(|error| Error::at_path(start, &error))?
        };
        let typed_root = find_root(&start)?
            .ok_or_else(|| {
                Error::stopped(format!(
                    "SourceManager 프로젝트가 아닙니다: {}\n\
                     이 폴더에서 시작하려면 `sm init`을 실행하세요.",
                    win::show_path(&start)
                ))
            })?
            .to_path_buf();
        let root = real_path(&typed_root)?;
        let here = start
            .strip_prefix(&typed_root)
            .ok()
            .and_then(WPath::from_relative)
            .unwrap_or_default();
        Ok(Self {
            here: paths::with_long_names(&root, here),
            root,
            typed_root,
            start,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn here(&self) -> &WPath {
        &self.here
    }

    pub fn show_path(&self, path: &WPath) -> String {
        path.shown_from(&self.here)
    }

    pub fn path(&self, typed: &Path) -> Result<WPath> {
        let path = paths::inside(&[&self.typed_root, &self.root], &self.start, typed)?;
        Ok(paths::with_long_names(&self.root, path))
    }

    pub fn paths<P: AsRef<Path>>(&self, typed: &[P]) -> Result<Vec<WPath>> {
        typed.iter().map(|path| self.path(path.as_ref())).collect()
    }

    fn store_root(&self) -> PathBuf {
        self.root.join(STORE_DIR)
    }

    fn folder(&self) -> Result<work::Folder> {
        Ok(work::Folder::open(&self.root)?.seen_from(&self.here))
    }

    fn read_store(&self) -> Result<Store> {
        Store::open(&self.store_root())
    }

    pub fn read(&self) -> Result<Reading> {
        Reading::of(self.read_store()?)
    }

    pub fn begin(&self) -> Result<Transaction> {
        Transaction::begin(self.folder()?, Writer::open(&self.store_root())?)
    }

    fn begin_and_survey(&self) -> Result<Transaction> {
        let folder = self.folder()?;
        let locked = Writer::lock(&self.store_root())?;
        let surveying = Surveying::start(&folder, locked.location());
        Ok(Transaction::begin(folder, locked.open()?)?.surveying(surveying))
    }
}

impl Reading {
    fn of(store: Store) -> Result<Self> {
        let op_id = store.head().op;
        let op: Op = store.read(&op_id)?;
        let state = store.read(&op.state_after)?;
        Ok(Self {
            store,
            op_id,
            op,
            state,
        })
    }
}

fn find_root(start: &Path) -> Result<Option<&Path>> {
    for dir in start.ancestors() {
        let place = dir.join(STORE_DIR);
        let unreadable = |error: io::Error| Error::at_path(&place, &error);
        match fs::symlink_metadata(&place) {
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) => {}
            Err(error) => return Err(unreadable(error)),
            Ok(_) if fs::metadata(&place).map_err(unreadable)?.is_dir() => return Ok(Some(dir)),
            Ok(_) => {}
        }
    }

    Ok(None)
}

fn real_path(path: &Path) -> Result<PathBuf> {
    win::resolve_root(path).map_err(|error| Error::at_path(path, &error))
}

fn timestamp() -> Result<Timestamp> {
    let file_time = work::now();
    Ok(Timestamp {
        unix_ms: work::unix_ms(file_time),
        offset_minutes: win::local_offset_minutes(file_time)?,
    })
}

fn find_branch<'a>(state: &'a State, name: &str) -> Option<&'a Branch> {
    let exact = state.branches.iter().find(|branch| branch.name == name);
    exact.or_else(|| {
        state
            .branches
            .iter()
            .find(|branch| names::is_same(&branch.name, name))
    })
}

fn dirs_above<'a>(paths: impl Iterator<Item = &'a WPath>) -> HashSet<WPath> {
    let mut dirs = HashSet::new();
    for path in paths {
        let mut dir = path.parent();
        while let Some(inside) = dir {
            dir = inside.parent();
            if !dirs.insert(inside) {
                break;
            }
        }
    }

    dirs
}

fn branch_mut<'a>(state: &'a mut State, name: &str) -> Result<&'a mut Branch> {
    state
        .branches
        .iter_mut()
        .find(|branch| branch.name == name)
        .ok_or_else(|| Error::damaged(format!("기록에 브랜치가 없습니다: {name}")))
}

fn no_such_branch(state: &State, name: &str) -> Error {
    let names = state.branches.iter().map(|branch| branch.name.as_str());
    let hint = match closest(name, names) {
        Some(similar) => format!("혹시 이것인가요?  {similar}"),
        None => "`sm branch`로 이름을 확인하세요.".to_owned(),
    };
    Error::stopped(format!("그런 브랜치가 없습니다: {name}\n{hint}"))
}

fn head_commit(state: &State) -> Result<Id> {
    state
        .branches
        .iter()
        .find(|branch| branch.name == state.current)
        .map(|branch| branch.commit)
        .ok_or_else(|| Error::damaged("기록에 지금 브랜치가 없습니다."))
}

fn tree_of(store: &Store, commit: Id) -> Result<Id> {
    if commit.is_none() {
        return Ok(Id::NONE);
    }

    Ok(store.read::<Commit>(&commit)?.tree)
}

fn theirs_tree(store: &Store, state: &State) -> Result<Id> {
    match &state.merge {
        Some(merge) => tree_of(store, merge.commit),
        None => Ok(Id::NONE),
    }
}
