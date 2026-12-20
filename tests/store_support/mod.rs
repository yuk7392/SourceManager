#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use sourcemanager::Result;
use sourcemanager::store::{
    Branch, FileChange, FileValue, Id, Op, OpKind, State, Store, Timestamp, Writer,
};
use sourcemanager::wpath::WPath;

pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(name: &str) -> Self {
        let path =
            Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn root(&self) -> PathBuf {
        self.0.join(".sm")
    }

    pub fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub struct Noise(u64);

impl Noise {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn bytes(&mut self, length: usize) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(length + 8);
        while bytes.len() < length {
            bytes.extend_from_slice(&self.next().to_le_bytes());
        }

        bytes.truncate(length);
        bytes
    }
}

pub type Files = Vec<(String, Vec<u8>)>;

pub fn small_files(label: &str, count: usize) -> Files {
    (0..count)
        .map(|index| {
            let text = format!("{label} 파일 {index}\r\n").repeat(1 + index % 7);
            (format!("{label}/{index:05}.txt"), text.into_bytes())
        })
        .collect()
}

pub fn record(writer: &Writer, label: &str, files: &Files) -> Result<Id> {
    let state = writer.put(&State {
        current: "main".into(),
        branches: vec![Branch {
            name: label.into(),
            commit: Id::NONE,
            shelf: Id::NONE,
        }],
        merge: None,
    })?;
    let mut changes = Vec::new();
    for (path, bytes) in files {
        let content = writer.put_file(&mut bytes.as_slice())?;
        changes.push(FileChange {
            path: WPath::from_bytes(path.clone().into_bytes()).unwrap(),
            before: None,
            after: Some(FileValue {
                content,
                attributes: 0,
            }),
        });
    }

    changes.sort_by(|a, b| a.path.cmp(&b.path));
    writer.put(&Op {
        previous: writer.head().op,
        kind: OpKind::Normal,
        time: Timestamp {
            unix_ms: 1_800_000_000_000,
            offset_minutes: 540,
        },
        command: label.into(),
        message: format!("{label} 설명"),
        state_before: state,
        state_after: state,
        target: Id::NONE,
        below: Id::NONE,
        redo_below: Id::NONE,
        changes,
    })
}

pub fn create(root: &Path, label: &str, files: &Files) -> Id {
    let mut op = Id::NONE;
    let writer = Writer::create(root, |writer| {
        op = record(writer, label, files)?;
        Ok(op)
    })
    .unwrap();
    writer.finish();
    op
}

pub fn append(root: &Path, label: &str, files: &Files) -> Id {
    let mut writer = Writer::open(root).unwrap();
    let op = record(&writer, label, files).unwrap();
    writer.publish(&op).unwrap();
    writer.finish();
    op
}

pub fn history(store: &Store) -> Vec<String> {
    history_from(store, store.head().op)
}

pub fn history_from(store: &Store, newest: Id) -> Vec<String> {
    let mut labels = Vec::new();
    let mut next = newest;
    while !next.is_none() {
        let op: Op = store.read(&next).unwrap();
        let state: State = store.read(&op.state_after).unwrap();
        assert_eq!(state.branches[0].name, op.command);
        labels.push(op.command);
        next = op.previous;
    }

    labels.reverse();
    labels
}

pub fn assert_holds(store: &Store, op: &Id, files: &Files) {
    let op: Op = store.read(op).unwrap();
    let mut expected: Vec<_> = files.iter().collect();
    expected.sort();
    assert_eq!(op.changes.len(), expected.len());
    for (change, (path, bytes)) in op.changes.iter().zip(expected) {
        assert_eq!(change.path.as_bytes(), path.as_bytes());
        let content = change.after.unwrap().content;
        assert_eq!(content.size, bytes.len() as u64);
        assert!(store.read_file_to_vec(&content).unwrap() == *bytes);
    }
}

pub fn assert_intact(store: &Store) {
    let report = store.check(&mut |_, _| {}).unwrap();
    assert!(report.is_intact(), "{report:?}");
}

pub fn data_bytes(root: &Path) -> u64 {
    fs::read_dir(root.join("data"))
        .unwrap()
        .map(|item| item.unwrap().metadata().unwrap().len())
        .sum()
}

pub fn index_files(root: &Path) -> Vec<PathBuf> {
    fs::read_dir(root.join("index"))
        .unwrap()
        .map(|item| item.unwrap().path())
        .collect()
}

pub fn child(test: &str, root: &Path) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", test, "--ignored", "--nocapture"])
        .env("SM_TEST_ROOT", root)
        .env_remove("SM_FAILPOINT")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

pub fn child_root() -> PathBuf {
    std::env::var_os("SM_TEST_ROOT")
        .expect("started by another test")
        .into()
}

pub fn printed_number(output: &Output, label: &str) -> u64 {
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines()
        .find_map(|line| line.split_once(label)?.1.trim().parse().ok())
        .unwrap_or_else(|| panic!("{label}: {output:?}"))
}
