use std::collections::{BTreeSet, HashMap};

use super::folder::{Folder, KEPT_ATTRIBUTES};
use super::listing::Stat;
use super::read::is_gone;
use super::scan::{is_link, stat_in};
use crate::store::parallel_map;
use crate::win::{self, DirBuffer, DirEntry};
use crate::wpath::{self, WPath};
use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Free,
    File(WPath),
    Dir(WPath),
    Link(WPath),
    Behind(WPath),
}

type Names = HashMap<Vec<u16>, Vec<DirEntry>>;

pub struct Surroundings<'a> {
    folder: &'a Folder,
    listed: HashMap<WPath, Names>,
}

impl<'a> Surroundings<'a> {
    pub fn new(folder: &'a Folder) -> Self {
        Self {
            folder,
            listed: HashMap::new(),
        }
    }

    pub fn around<'p>(folder: &'a Folder, paths: impl Iterator<Item = &'p WPath>) -> Result<Self> {
        let mut dirs = BTreeSet::new();
        for path in paths {
            let mut dir = path.parent();
            while let Some(inside) = dir {
                dir = inside.parent();
                if !dirs.insert(inside) {
                    break;
                }
            }
        }

        let dirs: Vec<WPath> = dirs.into_iter().collect();
        let listed = parallel_map(&dirs, |dir| list(folder, dir));
        let mut surroundings = Self::new(folder);
        for (dir, names) in dirs.into_iter().zip(listed) {
            if let Some(names) = names? {
                surroundings.listed.insert(dir, names);
            }
        }

        Ok(surroundings)
    }

    fn names(&mut self, dir: &WPath) -> Result<&Names> {
        if !self.listed.contains_key(dir) {
            let names = list(self.folder, dir)?.unwrap_or_default();
            self.listed.insert(dir.clone(), names);
        }

        Ok(&self.listed[dir])
    }

    pub fn look(&mut self, path: &WPath) -> Result<Place> {
        let mut place = Place::Dir(WPath::root());
        for name in path.components() {
            let dir = match place {
                Place::Dir(dir) => dir,
                Place::File(inside) | Place::Link(inside) => return Ok(Place::Behind(inside)),
                missing => return Ok(missing),
            };
            let candidates = self.names(&dir)?.get(&wpath::fold(name));
            let found = candidates.and_then(|entries| {
                let exact = entries.iter().find(|entry| entry.name == name);
                exact.or(entries.first())
            });
            let Some(entry) = found else {
                return Ok(Place::Free);
            };
            let actual = dir.join(&entry.name).unwrap_or_default();
            place = if is_link(entry.attributes, entry.reparse_tag) {
                Place::Link(actual)
            } else if entry.is_dir() {
                Place::Dir(actual)
            } else {
                Place::File(actual)
            };
        }

        Ok(place)
    }

    pub fn file(&mut self, path: &WPath) -> Result<Option<(Stat, u32)>> {
        if !matches!(self.look(path)?, Place::File(actual) if actual == *path) {
            return Ok(None);
        }

        let dir = path.parent().unwrap_or_default();
        let candidates = self.names(&dir)?.get(&wpath::fold(path.name()));
        let entry = candidates
            .into_iter()
            .flatten()
            .find(|entry| entry.name == path.name());
        Ok(entry.map(|entry| (stat_in(entry), entry.attributes & KEPT_ATTRIBUTES)))
    }

    pub fn files_inside(&mut self, dir: &WPath) -> Result<Vec<WPath>> {
        let mut files = Vec::new();
        let mut waiting = vec![dir.clone()];
        while let Some(dir) = waiting.pop() {
            for entry in self.names(&dir)?.values().flatten() {
                let Some(path) = dir.join(&entry.name) else {
                    continue;
                };
                if entry.is_dir() && !is_link(entry.attributes, entry.reparse_tag) {
                    waiting.push(path);
                } else {
                    files.push(path);
                }
            }
        }

        files.sort();
        Ok(files)
    }
}

fn list(folder: &Folder, dir: &WPath) -> Result<Option<Names>> {
    let path = folder.path(dir);
    let entries = match win::list_dir(&path, &mut DirBuffer::new()) {
        Ok(entries) => entries,
        Err(error) if is_gone(&error) => return Ok(None),
        Err(error) => return Err(Error::at_path(&path, &error)),
    };
    let mut names = Names::new();
    for entry in entries {
        names
            .entry(wpath::fold(&entry.name))
            .or_default()
            .push(entry);
    }

    Ok(Some(names))
}
