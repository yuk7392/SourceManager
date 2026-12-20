#![allow(dead_code)]

#[path = "../repo_support/mod.rs"]
pub mod repo_support;

use std::ffi::OsStr;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use repo_support::{Picture, Place, assert_same};
use sourcemanager::win::show_path;

#[derive(Debug)]
pub struct Said {
    pub code: i32,
    pub out: String,
    pub err: String,
}

impl Said {
    pub fn of(output: Output) -> Self {
        Self {
            code: output.status.code().unwrap(),
            out: String::from_utf8(output.stdout).unwrap(),
            err: String::from_utf8(output.stderr).unwrap(),
        }
    }
}

pub fn sm(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sm"));
    command
        .current_dir(show_path(dir))
        .env_remove("SM_FAILPOINT")
        .env_remove("SM_PLACE_FAILS")
        .env_remove("SM_IO_ERROR")
        .env("SM_UPDATE_ADDRESS", "http://127.0.0.1:9/latest")
        .stdin(Stdio::null());
    command
}

pub struct Project(Place);

impl Deref for Project {
    type Target = Place;

    fn deref(&self) -> &Place {
        &self.0
    }
}

impl Project {
    pub fn empty(name: &str) -> Self {
        Self(Place::empty(name))
    }

    pub fn new(name: &str) -> Self {
        let project = Self::empty(name);
        project.ok(&["init"]);
        project
    }

    pub fn with_commit(name: &str) -> Self {
        let project = Self::new(name);
        project.write("a.txt", "one\ntwo\nthree\n");
        project.ok(&["commit", "-m", "first"]);
        project
    }

    pub fn run_in<S: AsRef<OsStr>>(&self, dir: &Path, typed: &[S]) -> Said {
        Said::of(sm(dir).args(typed).output().unwrap())
    }

    pub fn run<S: AsRef<OsStr>>(&self, typed: &[S]) -> Said {
        self.run_in(&self.root, typed)
    }

    #[track_caller]
    pub fn ok<S: AsRef<OsStr>>(&self, typed: &[S]) -> String {
        let said = self.run(typed);
        assert_eq!((said.code, said.err.as_str()), (0, ""), "{}", said.out);
        said.out
    }

    #[track_caller]
    fn refused<S: AsRef<OsStr>>(&self, typed: &[S], code: i32) -> String {
        let said = self.run(typed);
        assert_eq!((said.code, said.out.as_str()), (code, ""), "{}", said.err);
        said.err
    }

    #[track_caller]
    pub fn stopped<S: AsRef<OsStr>>(&self, typed: &[S]) -> String {
        self.refused(typed, 1)
    }

    #[track_caller]
    pub fn misused<S: AsRef<OsStr>>(&self, typed: &[S]) -> String {
        self.refused(typed, 2)
    }

    #[track_caller]
    pub fn undoes_and_redoes(&self, typed: &[&str]) -> (Picture, String) {
        let before = self.picture();
        let said = self.run(typed);
        assert!(said.err.is_empty(), "{said:?}");
        let after = self.picture();
        assert_ne!(before, after, "{typed:?}");
        self.ok(&["undo"]);
        assert_same(&self.picture(), &before, &format!("{typed:?} undo"));
        self.ok(&["redo"]);
        assert_same(&self.picture(), &after, &format!("{typed:?} redo"));
        self.ok(&["undo"]);
        assert_same(&self.picture(), &before, &format!("{typed:?} undo again"));
        self.ok(&["redo"]);
        self.ok(&["verify"]);
        (before, said.out)
    }

    pub fn beside_text(&self, name: &str) -> String {
        show_path(&self.beside(name))
    }

    pub fn root_text(&self) -> PathBuf {
        PathBuf::from(show_path(&self.root))
    }
}

#[track_caller]
pub fn has(text: &str, wanted: &[&str]) {
    for one in wanted {
        assert!(text.contains(one), "no {one:?} in:\n{text}");
    }
}
