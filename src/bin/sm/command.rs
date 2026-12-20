use std::env;

use sourcemanager::repo::Repo;
use sourcemanager::{Error, ErrorKind, Result};

use crate::arguments::{Arguments, Opt};
use crate::screen::Screen;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    Finished,
    NeedsAttention,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Daily,
    History,
    Branches,
    Safety,
    Program,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Takes {
    Words(usize),
    Files,
    RecordsThenFiles(usize),
}

pub struct Command {
    pub name: &'static str,
    pub group: Group,
    pub summary: &'static str,
    pub usage: &'static [&'static str],
    pub takes: Takes,
    pub options: &'static [Opt],
    pub notes: &'static str,
    pub run: fn(&Arguments, &mut Screen) -> Result<Ending>,
}

pub fn open_repo() -> Result<Repo> {
    Repo::open(&env::current_dir()?)
}

pub fn misused(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::Usage, message)
}
