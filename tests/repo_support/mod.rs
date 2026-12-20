#![allow(dead_code)]

#[path = "../temporary/mod.rs"]
mod temporary;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsString, c_void};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

use sourcemanager::Result;
use sourcemanager::repo::{Change, ChangeKind, CommitOptions, Repo};
use sourcemanager::store::{Id, State};
use sourcemanager::win::SHARE_ALL;
use sourcemanager::wpath::{self, WPath};
use temporary::Temporary;

pub struct Place {
    pub root: PathBuf,
    _temporary: Temporary,
}

impl Place {
    pub fn empty(name: &str) -> Self {
        let temporary = Temporary::new(name);
        fs::create_dir(temporary.dir().join("project")).unwrap();
        Self {
            root: fs::canonicalize(temporary.dir()).unwrap().join("project"),
            _temporary: temporary,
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
        self.root.with_file_name(name)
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
        let mut files = snapshot(&self.root);
        let empty = empty_dirs(&self.root).into_iter();
        files.extend(empty.map(|dir| (dir, (Vec::new(), ATTRIBUTE_DIRECTORY))));
        Picture {
            files,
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

const ATTRIBUTE_DIRECTORY: u32 = 0x10;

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

pub fn empty_dirs(root: &Path) -> BTreeSet<WPath> {
    let mut empty = BTreeSet::new();
    let mut waiting = vec![(WPath::root(), root.to_path_buf())];
    while let Some((dir, full_path)) = waiting.pop() {
        let mut is_empty = true;
        for item in fs::read_dir(full_path).unwrap() {
            let item = item.unwrap();
            is_empty = false;
            let units: Vec<u16> = item.file_name().encode_wide().collect();
            let path = dir.join(&wpath::from_wide(&units)).unwrap();
            if path != wpath(".sm") && item.file_type().unwrap().is_dir() {
                waiting.push((path, item.path()));
            }
        }

        if is_empty {
            empty.insert(dir);
        }
    }

    empty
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

#[repr(C)]
#[derive(Default)]
struct BasicInfo {
    times: [i64; 4],
    attributes: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetFileInformationByHandleEx(
        file: *mut c_void,
        class: i32,
        info: *mut BasicInfo,
        size: u32,
    ) -> i32;
    fn SetFileInformationByHandle(
        file: *mut c_void,
        class: i32,
        info: *const BasicInfo,
        size: u32,
    ) -> i32;
}

pub fn edit_leaving_no_trace(path: &Path) {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    let handle = file.as_raw_handle();
    let mut info = BasicInfo::default();
    let size = size_of::<BasicInfo>() as u32;
    let is_read = unsafe { GetFileInformationByHandleEx(handle, 0, &mut info, size) };
    assert!(is_read != 0);
    let mut first = [0];
    file.read_exact(&mut first).unwrap();
    file.seek(SeekFrom::Start(0)).unwrap();
    file.write_all(&[first[0] ^ 1]).unwrap();
    set_basic_info(&file, &info);
}

fn set_basic_info(file: &fs::File, info: &BasicInfo) {
    let size = size_of::<BasicInfo>() as u32;
    let is_set = unsafe { SetFileInformationByHandle(file.as_raw_handle(), 0, info, size) };
    assert!(is_set != 0, "{}", std::io::Error::last_os_error());
}

pub fn set_last_change(path: &Path, time: i64) {
    const READ_AND_WRITE_ATTRIBUTES: u32 = 0x180;
    let file = fs::OpenOptions::new()
        .access_mode(READ_AND_WRITE_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .open(path)
        .unwrap();
    let info = BasicInfo {
        times: [time; 4],
        attributes: 0,
    };
    set_basic_info(&file, &info);
}

pub fn plain(path: &Path) -> String {
    let text = path.to_str().unwrap();
    text.trim_start_matches(r"\\?\").to_owned()
}

pub fn icacls(path: &Path, settings: &[&str]) {
    let done = std::process::Command::new("icacls")
        .arg(plain(path))
        .args(settings)
        .output()
        .unwrap();
    assert!(done.status.success(), "{done:?}");
}

pub fn let_others_read(dir: &Path) {
    icacls(dir, &["/grant", "*S-1-5-32-545:(OI)(CI)RX"]);
}

pub fn keep_to_oneself(dir: &Path) {
    let grant = format!("{}:(OI)(CI)F", std::env::var("USERNAME").unwrap());
    icacls(dir, &["/inheritance:r", "/grant:r", &grant]);
}

pub fn access_of(path: &Path) -> String {
    let bytes = sourcemanager::win::access_of(path).unwrap();
    let digits: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    digits.trim_end_matches('0').to_owned()
}

pub fn access_of_new_file(dir: &Path) -> String {
    let path = dir.join("made in place");
    fs::write(&path, "").unwrap();
    let access = access_of(&path);
    fs::remove_file(path).unwrap();
    access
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
