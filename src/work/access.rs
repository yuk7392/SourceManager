use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::apply::NewTmpPath;
use super::folder::Folder;
use super::read::is_gone;
use crate::win;
use crate::wpath::WPath;
use crate::{Error, Result};

const REVISION: u8 = 1;
const HEADER: usize = 20;
const LIST_HEADER: usize = 8;
const ENTRY_HEADER: usize = 4;

const LIST_PRESENT: u16 = 0x4;
const KEEP_AUTO_INHERITED: u16 = 0x100;
const AUTO_INHERITED: u16 = 0x400;
const PROTECTED: u16 = 0x1000;
const SELF_RELATIVE: u16 = 0x8000;

const TO_FILES: u8 = 0x1;
const TO_FOLDERS: u8 = 0x2;
const ONCE: u8 = 0x4;
const ONLY_INSIDE: u8 = 0x8;
const INHERITED: u8 = 0x10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Access {
    control: u16,
    list: Option<AccessList>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AccessList {
    revision: u8,
    entries: Vec<Vec<u8>>,
}

impl Access {
    pub fn of(path: &Path) -> io::Result<Self> {
        Self::parse(&win::access_of(path)?).ok_or_else(|| io::ErrorKind::InvalidData.into())
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        let control = u16::from_le_bytes(*bytes.get(2..)?.first_chunk()?);
        let start = u32::from_le_bytes(*bytes.get(16..)?.first_chunk()?) as usize;
        if control & LIST_PRESENT == 0 || start == 0 {
            return Some(Self {
                control,
                list: None,
            });
        }

        let list = bytes.get(start..)?;
        let count = u16::from_le_bytes(*list.get(4..)?.first_chunk()?);
        let mut rest = list.get(LIST_HEADER..)?;
        let mut entries = Vec::new();
        for _ in 0..count {
            let length = u16::from_le_bytes(*rest.get(2..)?.first_chunk()?) as usize;
            if length < ENTRY_HEADER {
                return None;
            }

            let (entry, following) = rest.split_at_checked(length)?;
            entries.push(entry.to_vec());
            rest = following;
        }

        Some(Self {
            control,
            list: Some(AccessList {
                revision: *list.first()?,
                entries,
            }),
        })
    }

    fn pack(&self) -> Vec<u8> {
        let mut bytes = vec![REVISION, 0];
        let mut control = self.control & (AUTO_INHERITED | PROTECTED);
        if control & AUTO_INHERITED != 0 {
            control |= KEEP_AUTO_INHERITED;
        }

        bytes.extend((control | LIST_PRESENT | SELF_RELATIVE).to_le_bytes());
        bytes.extend([0; 12]);
        let Some(list) = &self.list else {
            bytes.extend([0; 4]);
            return bytes;
        };

        let entries = list.entries.concat();
        bytes.extend((HEADER as u32).to_le_bytes());
        bytes.extend([list.revision, 0]);
        bytes.extend(((LIST_HEADER + entries.len()) as u16).to_le_bytes());
        bytes.extend((list.entries.len() as u16).to_le_bytes());
        bytes.extend([0; 2]);
        bytes.extend(entries);
        bytes
    }

    fn entries(&self) -> impl Iterator<Item = &Vec<u8>> {
        self.list.iter().flat_map(|list| &list.entries)
    }

    fn passed_on(&self) -> Vec<Vec<u8>> {
        self.entries()
            .filter(|entry| entry[1] & (TO_FILES | TO_FOLDERS) != 0)
            .map(|entry| {
                let mut entry = entry.clone();
                entry[1] &= TO_FILES | TO_FOLDERS | ONCE;
                entry
            })
            .collect()
    }

    fn passes_on_once(&self) -> bool {
        self.passed_on().iter().any(|entry| entry[1] & ONCE != 0)
    }

    fn passes_on_like(&self, other: &Self) -> bool {
        self.passed_on() == other.passed_on() && !self.passes_on_once()
    }

    fn is_like(&self, other: &Self) -> bool {
        self.control & PROTECTED == other.control & PROTECTED && self.list == other.list
    }

    fn is_handed_down_from(&self, above: &Self) -> bool {
        const PASSING: u8 = TO_FILES | TO_FOLDERS | ONCE | ONLY_INSIDE;
        let (Some(own), Some(above)) = (&self.list, &above.list) else {
            return false;
        };
        let is_handed_down = |(own, above): (&Vec<u8>, &Vec<u8>)| {
            above[1] & PASSING == TO_FILES | TO_FOLDERS
                && own[1] == TO_FILES | TO_FOLDERS | INHERITED
                && own[0] == above[0]
                && own[2..] == above[2..]
        };
        self.control & PROTECTED == 0
            && !own.entries.is_empty()
            && own.entries.len() == above.entries.len()
            && own.entries.iter().zip(&above.entries).all(is_handed_down)
    }

    fn of_new_folder_under(&self, new_tmp_path: NewTmpPath) -> io::Result<Self> {
        let upper = new_tmp_path();
        let inner = upper.join("new");
        fs::create_dir(&upper)?;
        let access = self
            .keep_on(&upper)
            .and_then(|()| fs::create_dir(&inner))
            .and_then(|()| Self::of(&inner));
        let _ = fs::remove_dir(&inner);
        let _ = fs::remove_dir(&upper);
        access
    }

    fn keep_on(&self, path: &Path) -> io::Result<()> {
        let mut own = self.clone();
        own.control |= PROTECTED;
        for entry in own.list.iter_mut().flat_map(|list| &mut list.entries) {
            entry[1] &= !INHERITED;
        }

        own.put_on(path)
    }

    pub fn give_back_to(&self, path: &Path) -> io::Result<()> {
        if Self::of(path)? == *self {
            return Ok(());
        }

        self.put_on(path)
    }

    fn put_on(&self, path: &Path) -> io::Result<()> {
        win::set_access(path, &self.pack())
    }
}

pub struct FolderRights<'a> {
    folder: &'a Folder,
    new_tmp_path: NewTmpPath<'a>,
    known: HashMap<WPath, Option<Access>>,
    of_new: Vec<(Access, Access)>,
}

impl<'a> FolderRights<'a> {
    pub fn new(folder: &'a Folder, new_tmp_path: NewTmpPath<'a>) -> Self {
        Self {
            folder,
            new_tmp_path,
            known: HashMap::new(),
            of_new: Vec::new(),
        }
    }

    fn known(&mut self, dir: &WPath) -> Option<Access> {
        let read = || Access::of(&self.folder.path(dir)).ok();
        self.known.entry(dir.clone()).or_insert_with(read).clone()
    }

    pub fn of(&mut self, dir: &WPath) -> Result<Option<Access>> {
        let path = self.folder.path(dir);
        match Access::of(&path) {
            Ok(access) => Ok(Some(access)),
            Err(_) if self.known(&WPath::root()).is_none() => Ok(None),
            Err(error) => Err(Error::at_path(&path, &error)),
        }
    }

    pub fn is_own(&mut self, dir: &WPath, access: &Access) -> bool {
        let Some(above) = dir.parent().and_then(|above| self.known(&above)) else {
            return true;
        };
        if access.is_handed_down_from(&above) {
            return false;
        }

        let mut known = self.of_new.iter();
        if let Some((_, new)) = known.find(|(known, _)| *known == above) {
            return !access.is_like(new);
        }

        let Ok(new) = above.of_new_folder_under(self.new_tmp_path) else {
            return true;
        };
        let is_own = !access.is_like(&new);
        self.of_new.push((above, new));
        is_own
    }
}

#[derive(Clone)]
struct Spot {
    is_present: bool,
    shelter: Option<PathBuf>,
}

pub struct Shelters<'a> {
    folder: &'a Folder,
    spots: HashMap<WPath, Spot>,
    made: Vec<PathBuf>,
}

impl<'a> Shelters<'a> {
    pub fn make(
        folder: &'a Folder,
        dirs: impl Iterator<Item = WPath>,
        new_tmp_path: NewTmpPath,
    ) -> Result<Self> {
        let mut shelters = Self {
            folder,
            spots: HashMap::new(),
            made: Vec::new(),
        };
        let common = new_tmp_path().parent().map(Access::of);
        if let Some(Ok(common)) = common {
            for dir in dirs {
                shelters.look(&dir, &common, new_tmp_path)?;
            }
        }

        Ok(shelters)
    }

    fn look(&mut self, dir: &WPath, common: &Access, new_tmp_path: NewTmpPath) -> Result<Spot> {
        if let Some(spot) = self.spots.get(dir) {
            return Ok(spot.clone());
        }

        let above = match dir.parent() {
            Some(parent) => self.look(&parent, common, new_tmp_path)?,
            None => Spot {
                is_present: true,
                shelter: None,
            },
        };
        let path = self.folder.path(dir);
        let at = |error| Error::at_path(&path, &error);
        let is_present = above.is_present && is_dir(&path).map_err(at)?;
        let shelter = if is_present {
            let access = Access::of(&path).map_err(at)?;
            if access.passes_on_like(common) {
                None
            } else {
                let shelter = new_tmp_path();
                fs::create_dir(&shelter).map_err(at)?;
                self.made.push(shelter.clone());
                access.keep_on(&shelter).map_err(at)?;
                Some(shelter)
            }
        } else {
            match above.shelter {
                None => None,
                Some(above) => {
                    let shelter = inside(&above, &new_tmp_path());
                    fs::create_dir(&shelter).map_err(at)?;
                    self.made.push(shelter.clone());
                    Some(shelter)
                }
            }
        };
        let spot = Spot {
            is_present,
            shelter,
        };
        self.spots.insert(dir.clone(), spot.clone());
        Ok(spot)
    }

    pub fn tmp_path_for(&self, path: &WPath, tmp: PathBuf) -> PathBuf {
        let spot = path.parent().and_then(|dir| self.spots.get(&dir));
        match spot.and_then(|spot| spot.shelter.as_ref()) {
            Some(shelter) => inside(shelter, &tmp),
            None => tmp,
        }
    }
}

impl Drop for Shelters<'_> {
    fn drop(&mut self) {
        for dir in self.made.iter().rev() {
            let _ = fs::remove_dir(dir);
        }
    }
}

fn inside(dir: &Path, tmp: &Path) -> PathBuf {
    dir.join(tmp.file_name().unwrap_or_default())
}

fn is_dir(path: &Path) -> io::Result<bool> {
    match win::attributes(path) {
        Ok(attributes) => Ok(attributes & win::ATTRIBUTE_DIRECTORY != 0),
        Err(error) if is_gone(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(flags: u8, body: u8) -> Vec<u8> {
        vec![0, flags, 8, 0, body, 0, 0, 0]
    }

    fn access(control: u16, entries: &[(u8, u8)]) -> Access {
        Access {
            control,
            list: Some(AccessList {
                revision: 2,
                entries: entries
                    .iter()
                    .map(|&(flags, body)| entry(flags, body))
                    .collect(),
            }),
        }
    }

    #[test]
    fn access_lists_are_read_and_written() {
        let control = AUTO_INHERITED | PROTECTED;
        let whole = access(control, &[(3, 1), (0x13, 2)]);
        let packed = whole.pack();
        let read = Access::parse(&packed).unwrap();
        assert_eq!(read.list, whole.list);
        assert_eq!(read.control & control, control);
        for length in 0..packed.len() {
            assert_eq!(Access::parse(&packed[..length]), None, "{length}");
        }

        let nothing = Access {
            control: 0,
            list: None,
        };
        assert_eq!(Access::parse(&nothing.pack()).unwrap().list, None);
    }

    #[test]
    fn only_what_files_inside_receive_is_compared() {
        let common = access(0, &[(0x13, 1), (0x1B, 2), (0x10, 3)]);
        assert!(access(0, &[(3, 1), (3, 2)]).passes_on_like(&common));
        assert!(!access(0, &[(3, 1)]).passes_on_like(&common));
        assert!(!access(0, &[(3, 2), (3, 1)]).passes_on_like(&common));
        assert!(!access(0, &[(1, 1), (3, 2)]).passes_on_like(&common));
        let once = access(0, &[(7, 1)]);
        assert!(!once.passes_on_like(&once));
    }

    #[test]
    fn plainly_inherited_access_is_told_from_the_rest() {
        let above = access(0, &[(3, 1), (0x13, 2)]);
        let is_plain = |child: Access| child.is_handed_down_from(&above);
        assert!(is_plain(access(0, &[(0x13, 1), (0x13, 2)])));
        assert!(!is_plain(access(PROTECTED, &[(0x13, 1), (0x13, 2)])));
        assert!(!is_plain(access(0, &[(0x13, 1), (3, 2)])));
        assert!(!is_plain(access(0, &[(0x13, 1), (0x13, 3)])));
        assert!(!is_plain(access(0, &[(0x13, 1)])));
        assert!(!is_plain(access(0, &[])));
        for flags in [0, 1, 2, 7, 0xB] {
            let above = access(0, &[(flags, 1)]);
            assert!(!access(0, &[(0x13, 1)]).is_handed_down_from(&above));
        }

        let nothing = access(0, &[]);
        assert!(!nothing.is_handed_down_from(&nothing));
        assert!(!nothing.is_like(&access(0, &[(0x13, 1)])));
    }
}
