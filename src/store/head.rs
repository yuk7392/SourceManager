use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::failpoint;
use super::layout::{Layout, ProjectId, at, is_missing, retry, write_at};
use super::message;
use super::object::Id;
use super::record::Position;
use crate::codec::sha256::sha256;
use crate::{Result, win};

const HEAD_MAGIC: &[u8; 8] = b"SMHEAD1\0";
const HEAD_LENGTH: usize = 108;
const JOURNAL_MAGIC: &[u8; 8] = b"SMJRNL1\0";
const JOURNAL_LENGTH: usize = 100;
const DIGEST_LENGTH: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Head {
    pub sequence: u64,
    pub end: Position,
    pub op: Id,
}

impl Head {
    pub const UNPUBLISHED: Head = Head {
        sequence: 0,
        end: Position::START,
        op: Id::NONE,
    };

    fn to_bytes(self, project: &ProjectId) -> Vec<u8> {
        sealed(&[
            HEAD_MAGIC,
            &self.sequence.to_le_bytes(),
            project,
            &self.end.to_bytes(),
            &self.op.0,
        ])
    }

    fn from_bytes(bytes: &[u8], project: &ProjectId) -> Option<Self> {
        let body = unsealed(bytes.get(..HEAD_LENGTH)?)?;
        if &body[..8] != HEAD_MAGIC || &body[16..32] != project {
            return None;
        }

        Some(Self {
            sequence: u64::from_le_bytes(body[8..16].try_into().ok()?),
            end: Position::from_bytes(body[32..44].try_into().ok()?),
            op: Id(body[44..76].try_into().ok()?),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Journal {
    pub op: Id,
    pub end: Position,
}

impl Journal {
    fn to_bytes(self, project: &ProjectId) -> Vec<u8> {
        sealed(&[JOURNAL_MAGIC, project, &self.op.0, &self.end.to_bytes()])
    }

    fn from_bytes(bytes: &[u8], project: &ProjectId) -> Option<Self> {
        if bytes.len() != JOURNAL_LENGTH {
            return None;
        }

        let body = unsealed(bytes)?;
        if &body[..8] != JOURNAL_MAGIC || &body[8..24] != project {
            return None;
        }

        Some(Self {
            op: Id(body[24..56].try_into().ok()?),
            end: Position::from_bytes(body[56..68].try_into().ok()?),
        })
    }

    pub fn is_finished(&self, head: &Head) -> bool {
        self.op == head.op || self.end <= head.end
    }
}

fn sealed(parts: &[&[u8]]) -> Vec<u8> {
    let mut bytes = parts.concat();
    let digest = sha256(&[&bytes]);
    bytes.extend_from_slice(&digest);
    bytes
}

fn unsealed(bytes: &[u8]) -> Option<&[u8]> {
    let (body, digest) = bytes.split_at_checked(bytes.len().checked_sub(DIGEST_LENGTH)?)?;
    (sha256(&[body]) == digest).then_some(body)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalFile {
    Absent,
    Present(Journal),
    Damaged,
}

pub fn read_sheets(layout: &Layout, project: &ProjectId) -> Result<[Option<Head>; 2]> {
    let mut sheets = [None; 2];
    for (sheet, path) in sheets.iter_mut().zip(layout.heads()) {
        *sheet = match retry(|| fs::read(&path)) {
            Ok(bytes) => Head::from_bytes(&bytes, project),
            Err(error) if is_missing(&error) => None,
            Err(error) => return Err(at(&path)(error)),
        };
    }

    Ok(sheets)
}

pub fn damaged_sheets(layout: &Layout, project: &ProjectId) -> Result<Vec<&'static str>> {
    const ATTEMPTS: usize = 10;
    let mut damaged = Vec::new();
    for _ in 0..ATTEMPTS {
        let sheets = read_sheets(layout, project)?;
        damaged = sheets
            .iter()
            .zip(["head.a", "head.b"])
            .filter(|(sheet, _)| sheet.is_none())
            .map(|(_, name)| name)
            .collect();
        if damaged.is_empty() {
            break;
        }

        std::thread::sleep(Duration::from_millis(5));
    }

    Ok(damaged)
}

fn newest(sheets: &[Option<Head>; 2]) -> Option<(usize, Head)> {
    let sequence = |index: usize| sheets[index].map(|head| head.sequence);
    let index = (sequence(1) > sequence(0)) as usize;
    sheets[index].map(|head| (index, head))
}

pub fn newest_sheet(layout: &Layout, project: &ProjectId) -> Result<Option<Head>> {
    let sheets = read_sheets(layout, project)?;
    Ok(newest(&sheets).map(|(_, head)| head))
}

pub fn read_head(layout: &Layout, project: &ProjectId) -> Result<Head> {
    const ATTEMPTS: usize = 40;
    for attempt in 0..ATTEMPTS {
        if let Some(head) = newest_sheet(layout, project)? {
            return Ok(head);
        }

        if attempt + 1 < ATTEMPTS {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    Err(message::damaged_store(layout))
}

pub fn write_head(layout: &Layout, project: &ProjectId, head: Head) -> Result<()> {
    write_first_sheet(layout, project, head)?.write();
    Ok(())
}

pub struct SecondSheet {
    path: PathBuf,
    bytes: Vec<u8>,
}

impl SecondSheet {
    pub fn write(&self) {
        let written = open_sheet(&self.path).and_then(|file| write_sheet(&file, &self.bytes));
        if written.is_ok() {
            failpoint::hit(failpoint::HEAD_SECOND);
        }
    }
}

pub fn write_first_sheet(layout: &Layout, project: &ProjectId, head: Head) -> Result<SecondSheet> {
    let mut paths = layout.heads();
    let sheets = read_sheets(layout, project)?;
    let newest = newest(&sheets);
    let (first, second) = match newest {
        Some((0, _)) if sheets[1] != sheets[0] => (1, 0),
        _ => (0, 1),
    };

    let bytes = head.to_bytes(project);
    let file = open_sheet(&paths[first]).map_err(at(&paths[first]))?;
    if let Err(error) = publish_sheet(&file, &bytes) {
        let is_settled = newest
            .is_none_or(|(_, previous)| revert_sheet(&file, &previous.to_bytes(project)).is_ok());
        return Err(if is_settled {
            at(&paths[first])(error)
        } else {
            message::unsettled(&error)
        });
    }

    failpoint::hit(failpoint::HEAD_FIRST);
    Ok(SecondSheet {
        path: std::mem::take(&mut paths[second]),
        bytes,
    })
}

pub fn align_sheets(layout: &Layout, project: &ProjectId, head: Head) -> Result<()> {
    let sheets = read_sheets(layout, project)?;
    if sheets == [Some(head); 2] {
        return Ok(());
    }

    let paths = layout.heads();
    let is_newest = |index: &usize| sheets[*index] == Some(head);
    for path in (0..2).filter(is_newest).map(|index| &paths[index]) {
        failpoint::error_at(failpoint::HEAD_SETTLE)
            .and_then(|()| open_sheet(path))
            .and_then(|file| win::flush_file(&file))
            .map_err(at(path))?;
    }

    for path in (0..2)
        .filter(|index| !is_newest(index))
        .map(|index| &paths[index])
    {
        open_sheet(path)
            .and_then(|file| write_sheet(&file, &head.to_bytes(project)))
            .map_err(at(path))?;
    }

    Ok(())
}

fn open_sheet(path: &Path) -> io::Result<File> {
    failpoint::error_at(failpoint::HEAD_OPEN)?;
    retry(|| {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
    })
}

fn publish_sheet(file: &File, bytes: &[u8]) -> io::Result<()> {
    if failpoint::is_due(failpoint::HEAD_FIRST_HALF) {
        write_at(file, 0, &bytes[..bytes.len() / 2])?;
        failpoint::die();
    }

    write_sheet(file, bytes)?;
    failpoint::error_at(failpoint::HEAD_CONFIRM)
}

fn revert_sheet(file: &File, bytes: &[u8]) -> io::Result<()> {
    failpoint::error_at(failpoint::HEAD_REVERT)?;
    write_sheet(file, bytes)
}

fn write_sheet(file: &File, bytes: &[u8]) -> io::Result<()> {
    write_at(file, 0, bytes)?;
    win::flush_file(file)
}

pub fn read_journal(layout: &Layout, project: &ProjectId) -> Result<JournalFile> {
    let path = layout.journal();
    match retry(|| fs::read(&path)) {
        Ok(bytes) => {
            Ok(Journal::from_bytes(&bytes, project)
                .map_or(JournalFile::Damaged, JournalFile::Present))
        }
        Err(error) if is_missing(&error) => Ok(JournalFile::Absent),
        Err(error) => Err(at(&path)(error)),
    }
}

pub fn prepare_journal(temporary: &Path, project: &ProjectId, journal: Journal) -> Result<File> {
    let written = win::create_for_move(temporary).and_then(|file| {
        failpoint::error_at(failpoint::JOURNAL_WRITE)?;
        write_at(&file, 0, &journal.to_bytes(project))?;
        win::flush_file(&file)?;
        Ok(file)
    });
    let file = written.map_err(at(temporary))?;
    failpoint::hit(failpoint::JOURNAL_TEMPORARY);
    Ok(file)
}

pub fn place_journal(layout: &Layout, prepared: &File) -> Result<()> {
    let target = layout.journal();
    failpoint::error_at(failpoint::JOURNAL_PLACE)
        .and_then(|()| retry(|| win::rename_open_file(prepared, &target, true)))
        .map_err(at(&target))
}

pub fn confirm_journal(layout: &Layout, placed: &File) -> Result<()> {
    failpoint::error_at(failpoint::JOURNAL_CONFIRM)
        .and_then(|()| win::flush_file(placed))
        .and_then(|()| win::flush_dir(layout.root()))
        .map_err(at(&layout.journal()))?;
    failpoint::hit(failpoint::JOURNAL_PLACED);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT: ProjectId = [3; 16];

    fn head(sequence: u64) -> Head {
        Head {
            sequence,
            end: Position {
                file: 1,
                offset: 77,
            },
            op: Id([5; 32]),
        }
    }

    #[test]
    fn head_layout_matches_the_format_document() {
        let bytes = head(2).to_bytes(&PROJECT);
        assert_eq!(bytes.len(), HEAD_LENGTH);
        assert_eq!(&bytes[..16], b"SMHEAD1\0\x02\0\0\0\0\0\0\0");
        assert_eq!(bytes[16..32], PROJECT);
        assert_eq!(bytes[32..44], [1, 0, 0, 0, 77, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(bytes[44..76], [5; 32]);
        assert_eq!(bytes[76..], sha256(&[&bytes[..76]]));
        assert_eq!(Head::from_bytes(&bytes, &PROJECT), Some(head(2)));
        assert_eq!(Head::from_bytes(&bytes, &[4; 16]), None);
        for position in 0..bytes.len() {
            let mut broken = bytes.clone();
            broken[position] ^= 1;
            assert_eq!(Head::from_bytes(&broken, &PROJECT), None);
            assert_eq!(Head::from_bytes(&bytes[..position], &PROJECT), None);
        }
    }

    #[test]
    fn journal_layout_matches_the_format_document() {
        let journal = Journal {
            op: Id([5; 32]),
            end: Position {
                file: 1,
                offset: 77,
            },
        };
        let bytes = journal.to_bytes(&PROJECT);
        assert_eq!(bytes.len(), JOURNAL_LENGTH);
        assert_eq!(&bytes[..8], b"SMJRNL1\0");
        assert_eq!(bytes[8..24], PROJECT);
        assert_eq!(bytes[24..56], [5; 32]);
        assert_eq!(bytes[56..68], [1, 0, 0, 0, 77, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(bytes[68..], sha256(&[&bytes[..68]]));
        assert_eq!(Journal::from_bytes(&bytes, &PROJECT), Some(journal));
        for position in 0..bytes.len() {
            let mut broken = bytes.clone();
            broken[position] ^= 1;
            assert_eq!(Journal::from_bytes(&broken, &PROJECT), None);
        }
    }

    #[test]
    fn the_newest_readable_sheet_wins() {
        assert_eq!(newest(&[None, None]), None);
        assert_eq!(newest(&[Some(head(1)), None]), Some((0, head(1))));
        assert_eq!(newest(&[None, Some(head(1))]), Some((1, head(1))));
        assert_eq!(newest(&[Some(head(2)), Some(head(1))]), Some((0, head(2))));
        assert_eq!(newest(&[Some(head(1)), Some(head(2))]), Some((1, head(2))));
        assert_eq!(newest(&[Some(head(2)), Some(head(2))]), Some((0, head(2))));
    }
}
