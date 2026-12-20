use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::sync::Mutex;
use std::sync::mpsc::{SyncSender, sync_channel};

use super::content::{lock, thread_count};
use super::head::damaged_sheets;
use super::index::Entry;
use super::object::{Id, Kind};
use super::record::{
    FILE_HEADER_LENGTH, Found, HEADER_LENGTH, Position, RecordHeader, Scanner, Window, file_header,
};
use super::{JournalState, Store};
use crate::{Result, win};

const BLOCK: usize = 4 * 1024 * 1024;
const SECTOR: u64 = 4096;
const BATCH_BYTES: usize = 1024 * 1024;
const BATCH_RECORDS: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    FileMissing,
    FileHeader,
    RecordHeader,
    Content,
    Unreadable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Damage {
    pub position: Position,
    pub length: u64,
    pub id: Option<Id>,
    pub kind: Option<Kind>,
    pub cause: Cause,
    pub is_lost: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckReport {
    pub records: u64,
    pub bytes: u64,
    pub damages: Vec<Damage>,
    pub damaged_heads: Vec<&'static str>,
    pub is_journal_damaged: bool,
}

impl CheckReport {
    pub fn is_intact(&self) -> bool {
        self.damages.is_empty() && self.damaged_heads.is_empty() && !self.is_journal_damaged
    }
}

struct Job {
    position: Position,
    header: RecordHeader,
    is_header_damaged: bool,
    stored: Vec<u8>,
}

struct Batch {
    jobs: Vec<Job>,
    bytes: usize,
}

impl Batch {
    fn new() -> Self {
        Self {
            jobs: Vec::new(),
            bytes: 0,
        }
    }
}

struct Scan<'a> {
    store: &'a Store,
    sender: SyncSender<Vec<Job>>,
    batch: Batch,
    report: CheckReport,
    total: u64,
    progress: &'a mut dyn FnMut(u64, u64),
}

impl Store {
    pub fn check(&self, progress: &mut dyn FnMut(u64, u64)) -> Result<CheckReport> {
        let end = {
            let mut appender = lock(&self.appender);
            appender.write_out()?;
            appender.end()
        };
        let mut total = 0;
        for number in 0..=end.file {
            total += self.data_length(number, end)?;
        }

        let threads = thread_count();
        let (sender, receiver) = sync_channel::<Vec<Job>>(threads);
        let receiver = Mutex::new(receiver);
        let found = Mutex::new(Vec::new());
        let work = || {
            loop {
                let received = lock(&receiver).recv();
                let Ok(jobs) = received else { return };
                for damage in jobs.iter().filter_map(check_job) {
                    lock(&found).push(damage);
                }
            }
        };
        let scanned: Result<CheckReport> = std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(work);
            }

            let mut scan = Scan {
                store: self,
                sender,
                batch: Batch::new(),
                report: CheckReport::default(),
                total,
                progress,
            };
            for number in 0..=end.file {
                scan.file(number, end)?;
            }

            scan.send_batch();
            Ok(scan.report)
        });

        let mut report = scanned?;
        report.damages.append(&mut lock(&found));
        report
            .damages
            .sort_by_key(|damage| (damage.position, damage.length));
        self.find_surviving_copies(&mut report.damages);
        report.is_journal_damaged = self.journal == JournalState::Damaged;
        if self.head.sequence > 0 {
            report.damaged_heads = damaged_sheets(&self.layout, &self.project)?;
        }

        Ok(report)
    }

    pub(super) fn data_length(&self, number: u32, end: Position) -> Result<u64> {
        if number == end.file {
            return Ok(end.offset);
        }

        match std::fs::metadata(self.layout.data_file(number)) {
            Ok(metadata) => Ok(metadata.len()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
            Err(error) => Err(self.files.error(number, error)),
        }
    }

    fn find_surviving_copies(&self, damages: &mut [Damage]) {
        let broken: HashSet<Position> = damages
            .iter()
            .filter(|damage| damage.is_lost)
            .map(|damage| damage.position)
            .collect();
        for damage in damages.iter_mut().filter(|damage| damage.is_lost) {
            let Some(id) = damage.id else { continue };
            if let Ok(Some(entry)) = self.index.find(&id) {
                damage.is_lost = broken.contains(&entry.position);
            }
        }
    }
}

fn check_job(job: &Job) -> Option<Damage> {
    let is_content_damaged = job.header.unpack(&job.stored).is_none();
    let cause = if job.is_header_damaged {
        Cause::RecordHeader
    } else {
        Cause::Content
    };
    (is_content_damaged || job.is_header_damaged).then(|| Damage {
        position: job.position,
        length: job.header.length(),
        id: Some(job.header.id),
        kind: Some(job.header.kind),
        cause,
        is_lost: is_content_damaged,
    })
}

fn open_unbuffered(path: &std::path::Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(win::FLAG_NO_BUFFERING)
        .open(path)
}

impl Scan<'_> {
    fn file(&mut self, number: u32, end: Position) -> Result<()> {
        let length = self.store.data_length(number, end)?;
        let file = match open_unbuffered(&self.store.layout.data_file(number)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.lose_range(number, 0, length, None, Cause::FileMissing);
                return Ok(());
            }
            Err(error) => return Err(self.store.files.error(number, error)),
        };

        let io_error = |error| self.store.files.error(number, error);
        let mut window = Window::tolerating_bad_sectors(file, BLOCK);
        let expected = file_header(number, &self.store.project);
        if window.bytes(0, FILE_HEADER_LENGTH).map_err(io_error)? != expected {
            self.report.damages.push(Damage {
                position: Position {
                    file: number,
                    offset: 0,
                },
                length: FILE_HEADER_LENGTH as u64,
                id: None,
                kind: None,
                cause: Cause::FileHeader,
                is_lost: false,
            });
        }

        let mut scanner = Scanner::new(window, FILE_HEADER_LENGTH as u64, length);
        while let Some(found) = scanner.next().map_err(io_error)? {
            match found {
                Found::Record {
                    offset,
                    header,
                    is_header_damaged,
                } => {
                    let stored = scanner
                        .window()
                        .bytes(offset + HEADER_LENGTH as u64, header.stored_length as usize)
                        .map_err(io_error)?
                        .to_vec();
                    self.add_job(Job {
                        position: Position {
                            file: number,
                            offset,
                        },
                        header,
                        is_header_damaged,
                        stored,
                    });
                }
                Found::Gap { offset, length, id } => {
                    self.report.bytes += length;
                    self.lose_range(number, offset, length, id, Cause::RecordHeader);
                }
            }
        }

        self.report.bytes += FILE_HEADER_LENGTH as u64;
        for offset in scanner.window().take_unreadable() {
            if offset < length {
                self.report.damages.push(Damage {
                    position: Position {
                        file: number,
                        offset,
                    },
                    length: SECTOR,
                    id: None,
                    kind: None,
                    cause: Cause::Unreadable,
                    is_lost: false,
                });
            }
        }

        Ok(())
    }

    fn add_job(&mut self, job: Job) {
        self.report.records += 1;
        self.report.bytes += job.header.length();
        self.batch.bytes += job.stored.len();
        self.batch.jobs.push(job);
        if self.batch.bytes >= BATCH_BYTES || self.batch.jobs.len() >= BATCH_RECORDS {
            self.send_batch();
        }
    }

    fn send_batch(&mut self) {
        let batch = std::mem::replace(&mut self.batch, Batch::new());
        let _ = self.sender.send(batch.jobs);
        (self.progress)(self.report.bytes.min(self.total), self.total);
    }

    fn lose_range(&mut self, file: u32, offset: u64, length: u64, id: Option<Id>, cause: Cause) {
        let end = match cause {
            Cause::FileMissing => u64::MAX,
            _ => offset + length,
        };
        let entries = self.store.index.entries_between(file, offset, end);
        let explained: u64 = entries.iter().map(Entry::length).sum();
        let lost = entries.iter().map(|entry| Damage {
            position: entry.position,
            length: entry.length(),
            id: Some(entry.id),
            kind: Some(entry.kind),
            cause,
            is_lost: true,
        });
        self.report.damages.extend(lost);
        if cause == Cause::FileMissing || explained != length {
            self.report.damages.push(Damage {
                position: Position { file, offset },
                length,
                id: id.filter(|id| entries.iter().all(|entry| entry.id != *id)),
                kind: None,
                cause,
                is_lost: true,
            });
        }
    }
}
