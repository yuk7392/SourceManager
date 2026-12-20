use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Read;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use super::content::{lock, split};
use super::files::{cut_after, flush_data_dir};
use super::head::{
    Head, Journal, align_sheets, confirm_journal, place_journal, prepare_journal, write_first_sheet,
};
use super::index::Entry;
use super::layout::{
    Layout, ProjectId, acquire_lock, at, create_dir, format_text, is_missing, read_format,
    remove_if_present, remove_tree_if_present, retry, show, write_at,
};
use super::message;
use super::object::{Id, Kind, Object, Op, Ref};
use super::record::{Packed, Position, file_header};
use super::{Attempt, JournalState, Location, Store, failpoint};
use crate::{Error, ErrorKind, Result, win};

pub struct Writer {
    store: Store,
    session_start: Position,
    interrupted: Option<Journal>,
    unsettled: Option<Error>,
    known_intact: Mutex<HashSet<Id>>,
    read_failure: OnceLock<Error>,
    tmp_prefix: u32,
    tmp_count: AtomicU64,
    _lock: File,
}

impl Deref for Writer {
    type Target = Store;

    fn deref(&self) -> &Store {
        &self.store
    }
}

pub struct Locked {
    location: Location,
    lock: File,
}

impl Locked {
    pub fn location(&self) -> &Location {
        &self.location
    }

    pub fn open(self) -> Result<Writer> {
        let Location { layout, project } = self.location;
        let store = Store::load(layout.clone(), project, true)?;
        if store.journal == JournalState::Damaged {
            return Err(message::damaged_journal(&layout));
        }

        prepare_for_writing(&store)?;
        create_dir(&layout.tmp_dir())?;
        empty_dir(&layout.tmp_dir());
        Writer::around(store, self.lock)
    }
}

impl Writer {
    pub fn create(root: &Path, first_op: impl FnOnce(&Writer) -> Result<Id>) -> Result<Self> {
        let layout = Layout::new(root)?;
        let mut project = ProjectId::default();
        win::fill_random(&mut project)?;
        let lock = begin_new(&layout, &project)?;
        let store =
            Store::load_unpublished(layout.clone(), project, Head::UNPUBLISHED, Position::START)?;
        let mut writer = Self::around(store, lock)?;
        let op = first_op(&writer)?;
        writer.publish(&op)?;
        finish_new(&layout)?;
        Ok(writer)
    }

    pub fn lock(root: &Path) -> Result<Locked> {
        let layout = Layout::new(root)?;
        read_format(&layout)?;
        let lock = acquire_lock(&layout)?;
        let project = read_format(&layout)?;
        Ok(Locked {
            location: Location { layout, project },
            lock,
        })
    }

    pub fn open(root: &Path) -> Result<Self> {
        Self::lock(root)?.open()
    }

    pub(super) fn around(store: Store, lock: File) -> Result<Self> {
        let mut prefix = [0; 4];
        win::fill_random(&mut prefix)?;
        Ok(Self {
            session_start: appender_end(&store),
            interrupted: match store.journal {
                JournalState::Interrupted(journal) => Some(journal),
                _ => None,
            },
            unsettled: None,
            store,
            known_intact: Mutex::default(),
            read_failure: OnceLock::new(),
            tmp_prefix: u32::from_le_bytes(prefix),
            tmp_count: AtomicU64::new(0),
            _lock: lock,
        })
    }

    pub fn tmp_dir(&self) -> PathBuf {
        self.store.layout.tmp_dir()
    }

    pub fn new_tmp_path(&self) -> PathBuf {
        let number = self.tmp_count.fetch_add(1, Ordering::Relaxed);
        self.tmp_dir()
            .join(format!("{:08x}-{number}", self.tmp_prefix))
    }

    pub fn put<T: Object>(&self, object: &T) -> Result<Id> {
        let payload = object.encode()?;
        if !self.holds_all(&object.references())? {
            let what = format!("저장하지 않은 내용을 가리키는 {}", T::NAME);
            return Err(message::internal(&what));
        }

        self.put_payload(T::KIND, &payload)
    }

    fn holds_all(&self, references: &[(Id, Kind)]) -> Result<bool> {
        if references.iter().any(|(id, _)| id.is_none()) {
            return Ok(false);
        }

        loop {
            let was_rebuilt = self.store.is_rebuilt.load(Ordering::Acquire);
            if let Ok(true) = self.store.index.holds_all(references) {
                return Ok(true);
            }

            if was_rebuilt {
                return Ok(false);
            }

            self.store.rebuild_index()?;
        }
    }

    pub fn put_file(&self, reader: &mut dyn Read) -> Result<Ref> {
        split(reader, &|kind, payload| self.put_payload(kind, payload))
    }

    fn put_payload(&self, kind: Kind, payload: &[u8]) -> Result<Id> {
        let id = Id::of(kind, payload);
        if let Some(error) = self.read_failure.get() {
            return Err(error.clone());
        }

        let is_intact = self
            .is_stored_intact(&id)
            .map_err(|error| self.read_failure.get_or_init(|| error).clone())?;
        if is_intact {
            return Ok(id);
        }

        let packed = Packed::new(kind, id, payload).ok_or_else(message::too_many_files)?;
        let mut appender = lock(&self.store.appender);
        if !self.is_stored_in_this_session(&id) {
            let position = appender.append(&packed)?;
            self.store.index.insert(Entry::of(&packed.header, position));
        }

        Ok(id)
    }

    fn is_stored_in_this_session(&self, id: &Id) -> bool {
        self.store
            .index
            .find_recent(id)
            .is_some_and(|entry| entry.position >= self.session_start)
    }

    fn is_stored_intact(&self, id: &Id) -> Result<bool> {
        if self.is_stored_in_this_session(id) || lock(&self.known_intact).contains(id) {
            return Ok(true);
        }

        loop {
            let was_rebuilt = self.store.is_rebuilt.load(Ordering::Acquire);
            match self.store.try_read(id)? {
                Attempt::Read(..) => {
                    lock(&self.known_intact).insert(*id);
                    return Ok(true);
                }
                Attempt::IndexWrong if !was_rebuilt => self.store.rebuild_index()?,
                _ => return Ok(false),
            }
        }
    }

    pub fn flush(&self) -> Result<()> {
        lock(&self.store.appender).flush()
    }

    fn flushed_end(&self) -> Result<Position> {
        let mut appender = lock(&self.store.appender);
        appender.flush()?;
        Ok(appender.end())
    }

    fn check_settled(&self) -> Result<()> {
        match &self.unsettled {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }

    fn check_follows(&self, op: &Id, previous: &Id) -> Result<()> {
        let is_op = matches!(self.store.index.find(op), Ok(Some(entry)) if entry.kind == Kind::Op);
        if !is_op {
            return Err(message::internal("저장하지 않은 작업 기록"));
        }

        if self.store.read::<Op>(op)?.previous != *previous {
            return Err(message::internal("순서에 맞지 않는 작업 기록"));
        }

        Ok(())
    }

    fn pending(&self) -> Option<Journal> {
        match self.store.journal {
            JournalState::Running(journal) if !journal.is_finished(&self.store.head) => {
                Some(journal)
            }
            _ => None,
        }
    }

    pub fn write_journal(&mut self, op: &Id) -> Result<()> {
        self.check_settled()?;
        if self.pending().is_some() {
            return Err(message::internal("이미 진행 중인 작업 기록"));
        }

        let previous = self.interrupted.map_or(self.store.head.op, |cut| cut.op);
        self.check_follows(op, &previous)?;
        let journal = Journal {
            op: *op,
            end: self.flushed_end()?,
        };
        let placed = self.replace_journal(journal, JournalState::Running(journal));
        if placed.is_err() && self.pending().is_some() {
            let _ = self.clear_journal();
        }

        placed
    }

    fn replace_journal(&mut self, journal: Journal, state: JournalState) -> Result<()> {
        let prepared = prepare_journal(&self.new_tmp_path(), &self.store.project, journal)?;
        place_journal(&self.store.layout, &prepared)?;
        self.store.journal = state;
        confirm_journal(&self.store.layout, &prepared)
    }

    pub fn publish(&mut self, op: &Id) -> Result<()> {
        self.publish_during(op, |_| ())
    }

    pub fn publish_during<T>(&mut self, op: &Id, work: impl FnOnce(&Self) -> T) -> Result<T> {
        self.check_settled()?;
        match self.pending() {
            Some(journal) if journal.op == *op => {}
            None if self.interrupted.is_none() => self.check_follows(op, &self.store.head.op)?,
            _ => return Err(message::internal("순서에 맞지 않는 공개")),
        }

        let head = Head {
            sequence: self.store.head.sequence + 1,
            end: self.flushed_end()?,
            op: *op,
        };
        let written = write_first_sheet(&self.store.layout, &self.store.project, head);
        let second_sheet = match written {
            Ok(second_sheet) => second_sheet,
            Err(error) => {
                if error.kind == ErrorKind::Unsettled {
                    self.unsettled = Some(error.clone());
                }

                return Err(error);
            }
        };

        self.store.head = head;
        self.interrupted = None;
        let this = &*self;
        Ok(std::thread::scope(|scope| {
            let write = || second_sheet.write();
            let started = failpoint::error_at(failpoint::HEAD_THREAD)
                .and_then(|()| std::thread::Builder::new().spawn_scoped(scope, write));
            let done = work(this);
            if started.is_err() {
                second_sheet.write();
            }

            done
        }))
    }

    pub fn clear_journal(&mut self) -> Result<()> {
        self.check_settled()?;
        if !matches!(self.store.journal, JournalState::Running(_)) {
            return Ok(());
        }

        let is_rollback = self.pending().is_some();
        if let Some(interrupted) = self.interrupted.filter(|_| is_rollback) {
            return self.replace_journal(interrupted, JournalState::Interrupted(interrupted));
        }

        failpoint::hit(failpoint::JOURNAL_BEFORE_DELETE);
        let path = self.store.layout.journal();
        failpoint::error_at(failpoint::JOURNAL_DELETE)
            .and_then(|()| remove_if_present(&path))
            .map_err(at(&path))?;
        if is_rollback {
            let _ = win::flush_dir(self.store.layout.root());
        }

        failpoint::hit(failpoint::JOURNAL_AFTER_DELETE);
        self.store.journal = JournalState::Clean;
        Ok(())
    }

    pub fn save_index(&self) {
        self.store.index.save(self.store.head.end);
    }

    pub fn save_cache(&self, bytes: &[u8]) {
        replace_cache(&self.store.layout, bytes);
    }

    pub fn forget_cache(&self) {
        let _ = remove_if_present(&self.store.layout.cache());
    }

    pub fn finish(mut self) {
        if self.pending().is_none() {
            let _ = self.clear_journal();
        }

        self.save_index();
    }
}

pub fn replace_cache(layout: &Layout, bytes: &[u8]) -> bool {
    let create_temporary = || {
        let mut nonce = [0; 8];
        win::fill_random(&mut nonce).ok()?;
        create_dir(&layout.tmp_dir()).ok()?;
        let name = format!("cache-{:016x}", u64::from_le_bytes(nonce));
        win::create_for_move(&layout.tmp_dir().join(name)).ok()
    };
    let Some(file) = create_temporary() else {
        return false;
    };
    let placed = write_at(&file, 0, bytes)
        .and_then(|()| retry(|| win::rename_open_file(&file, &layout.cache(), true)));
    if placed.is_err() {
        let _ = win::delete_open_file(&file);
    }

    placed.is_ok()
}

pub fn prepare_for_writing(store: &Store) -> Result<()> {
    let layout = &store.layout;
    align_sheets(layout, &store.project, store.head)?;
    if store.journal == JournalState::Clean {
        let path = layout.journal();
        remove_if_present(&path).map_err(at(&path))?;
    }

    create_dir(&layout.index_dir())?;
    store
        .index
        .delete_unused_files(&store.files, store.head.end);
    cut_after(layout, appender_end(store))
}

fn appender_end(store: &Store) -> Position {
    lock(&store.appender).end()
}

fn empty_dir(dir: &Path) {
    for item in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = item.path();
        let _ = match item.file_type() {
            Ok(kind) if kind.is_dir() => fs::remove_dir_all(&path),
            _ => win::delete_path(&path),
        };
    }
}

fn check_place_is_free(layout: &Layout) -> Result<()> {
    const UNFINISHED: &[&str] = &[
        "lock", "tmp", "head.a", "head.b", "data", "index", "journal", "cache",
    ];
    let place = show(layout.root());
    let names = names_in(layout.root())?;
    let holds = |wanted: &str| names.iter().any(|name| name == wanted);
    if holds("format") {
        return Err(Error::stopped(format!(
            "이미 SourceManager 기록이 있습니다: {place}"
        )));
    }

    let temporary_names = names_in(&layout.tmp_dir())?;
    let is_unfinished = temporary_names.iter().any(|name| name == "format");
    if !is_unfinished && ["head.a", "head.b", "data"].into_iter().any(holds) {
        return Err(Error::damaged(format!(
            "손상된 기록이 이미 있어 새로 만들지 않았습니다: {place}"
        )));
    }

    let ours = match (is_unfinished, temporary_names.is_empty()) {
        (true, _) => UNFINISHED,
        (false, true) => &["lock", "tmp"],
        (false, false) => &["lock"],
    };
    let is_foreign = |name: &OsString| ours.iter().all(|our| name != our);
    if names.iter().any(is_foreign) {
        return Err(Error::stopped(format!(
            "다른 파일이 들어 있는 폴더라 기록을 만들지 않았습니다. 이 폴더를 옮긴 뒤 다시 실행하세요: {place}"
        )));
    }

    Ok(())
}

fn names_in(dir: &Path) -> Result<Vec<OsString>> {
    let items = match fs::read_dir(dir) {
        Err(error) if is_missing(&error) => return Ok(Vec::new()),
        items => items.map_err(at(dir))?,
    };
    items
        .map(|item| item.map(|item| item.file_name()).map_err(at(dir)))
        .collect()
}

pub fn begin_new(layout: &Layout, project: &ProjectId) -> Result<File> {
    check_place_is_free(layout)?;
    create_dir(layout.root())?;
    win::set_attributes(layout.root(), win::ATTRIBUTE_HIDDEN).map_err(at(layout.root()))?;
    let lock = acquire_lock(layout)?;
    check_place_is_free(layout)?;
    let [first_head, second_head] = layout.heads();
    for path in [first_head, second_head, layout.journal(), layout.cache()] {
        remove_if_present(&path).map_err(at(&path))?;
    }

    for path in [layout.data_dir(), layout.index_dir()] {
        remove_tree_if_present(&path).map_err(at(&path))?;
    }

    create_dir(&layout.tmp_dir())?;
    write_new(&layout.unfinished_format(), format_text(project).as_bytes())?;
    create_dir(&layout.data_dir())?;
    create_dir(&layout.index_dir())?;
    write_new(&layout.data_file(0), &file_header(0, 0, project))?;
    flush_data_dir(layout).map_err(at(&layout.data_dir()))?;
    Ok(lock)
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    remove_if_present(path).map_err(at(path))?;
    let file = win::create_for_move(path).map_err(at(path))?;
    write_at(&file, 0, bytes).map_err(at(path))?;
    win::flush_file(&file).map_err(at(path))
}

pub fn finish_new(layout: &Layout) -> Result<()> {
    let target = layout.format();
    let source = layout.unfinished_format();
    let file = retry(|| win::open_for_move(&source)).map_err(at(&source))?;
    retry(|| win::rename_open_file(&file, &target, false)).map_err(at(&target))?;
    let _ = win::flush_dir(layout.root());
    Ok(())
}
