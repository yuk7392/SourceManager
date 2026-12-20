#![allow(dead_code)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use sourcemanager::Result;
use sourcemanager::repo::{Change, ChangeKind, CommitOptions, Repo};
use sourcemanager::store::{Id, State};
use sourcemanager::wpath::{self, WPath};

pub struct Place {
    dir: PathBuf,
    pub root: PathBuf,
}

impl Place {
    pub fn empty(name: &str) -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("{name}-{}-{count}", std::process::id());
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        fs::create_dir_all(dir.join("project")).unwrap();
        let dir = fs::canonicalize(dir).unwrap();
        Self {
            root: dir.join("project"),
            dir,
        }
    }

    pub fn new(name: &str) -> Self {
        let place = Self::empty(name);
        Repo::init(&place.root).unwrap();
        place
    }

    pub fn repo(&self) -> Repo {
        Repo::open(&self.root).unwrap()
    }

    pub fn beside(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    pub fn path(&self, name: &str) -> PathBuf {
        wpath(name).under(&self.root)
    }

    pub fn write(&self, name: &str, content: impl AsRef<[u8]>) {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let _ = fs::remove_file(&path);
        fs::write(path, content).unwrap();
    }

    pub fn read(&self, name: &str) -> String {
        String::from_utf8(fs::read(self.path(name)).unwrap()).unwrap()
    }

    pub fn exists(&self, name: &str) -> bool {
        snapshot(&self.root).contains_key(&wpath(name))
    }

    pub fn delete(&self, name: &str) {
        fs::remove_file(self.path(name)).unwrap();
    }

    pub fn commit(&self, message: &str) -> Id {
        self.try_commit(message).unwrap()
    }

    pub fn try_commit(&self, message: &str) -> Result<Id> {
        let options = CommitOptions {
            message: message.to_owned(),
            ..CommitOptions::default()
        };
        Ok(self.repo().commit(&options)?.id)
    }

    pub fn state(&self) -> State {
        self.repo().read().unwrap().state
    }

    pub fn head_op(&self) -> Id {
        self.repo().read().unwrap().op_id
    }

    pub fn picture(&self) -> Picture {
        Picture {
            files: snapshot(&self.root),
            state: self.state(),
        }
    }

    pub fn status(&self) -> Vec<String> {
        describe(&self.repo().status().unwrap().changes)
    }

    pub fn assert_sound(&self) {
        let report = self.repo().verify(&mut |_, _| {}).unwrap();
        assert!(report.is_sound, "{report:?}");
        assert!(report.affected.is_empty(), "{report:?}");
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            clear_readonly(&self.dir);
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

fn clear_readonly(dir: &Path) {
    for item in fs::read_dir(dir).into_iter().flatten().flatten() {
        let kind = item.file_type().unwrap();
        if kind.is_symlink() {
            continue;
        }

        if kind.is_dir() {
            clear_readonly(&item.path());
        } else if item
            .metadata()
            .is_ok_and(|data| data.file_attributes() & 1 != 0)
        {
            set_attributes(&item.path(), 0x80);
        }
    }
}

pub type Files = BTreeMap<WPath, (Vec<u8>, u32)>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub files: Files,
    pub state: State,
}

pub fn assert_same(actual: &Picture, expected: &Picture, when: &str) {
    assert_eq!(actual.state, expected.state, "{when}");
    assert_same_files(&actual.files, &expected.files, when);
}

pub fn assert_same_files(actual: &Files, expected: &Files, when: &str) {
    let names = |files: &Files| -> Vec<String> { files.keys().map(WPath::to_string).collect() };
    assert_eq!(names(actual), names(expected), "{when}");
    for (path, value) in actual {
        assert!(*value == expected[path], "{when}: {path}");
    }
}

pub fn wpath(name: &str) -> WPath {
    WPath::from_bytes(name.as_bytes().to_vec()).unwrap()
}

pub fn snapshot(root: &Path) -> Files {
    let mut files = Files::new();
    let mut waiting = vec![(WPath::root(), root.to_path_buf())];
    while let Some((dir, full_path)) = waiting.pop() {
        for item in fs::read_dir(full_path).unwrap() {
            let item = item.unwrap();
            let units: Vec<u16> = item.file_name().encode_wide().collect();
            let path = dir.join(&wpath::from_wide(&units)).unwrap();
            if path == wpath(".sm") {
                continue;
            }

            let kind = item.file_type().unwrap();
            if kind.is_dir() {
                waiting.push((path, item.path()));
            } else if kind.is_file() {
                let attributes = item.metadata().unwrap().file_attributes() & 7;
                files.insert(path, (fs::read(item.path()).unwrap(), attributes));
            }
        }
    }

    files
}

pub fn describe(changes: &[Change]) -> Vec<String> {
    changes
        .iter()
        .map(|change| {
            let mark = match change.kind {
                ChangeKind::Added => '+',
                ChangeKind::Modified => '*',
                ChangeKind::Deleted => '-',
            };
            format!("{mark}{}", change.path)
        })
        .collect()
}

pub fn set_attributes(path: &Path, attributes: u32) {
    sourcemanager::win::set_attributes(path, attributes).unwrap();
}

pub fn odd_name(units: &[u16]) -> PathBuf {
    PathBuf::from(OsString::from_wide(units))
}

pub struct Dice(u64);

impl Dice {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 >> 8
    }

    pub fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }

    pub fn text(&mut self) -> String {
        let lines = 1 + self.below(12);
        (0..lines)
            .map(|_| format!("줄 {}\n", self.below(1000)))
            .collect()
    }
}
