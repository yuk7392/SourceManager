use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::sync::Mutex;
use std::sync::mpsc::{SyncSender, sync_channel};

use super::content::{lock, thread_count};
use super::head::damaged_sheets;
use super::index::{Entry, Places};
use super::layout::{is_missing, retry};
use super::object::{Id, Kind};
use super::record::{
    FILE_HEADER_LENGTH, Found, HEADER_LENGTH, Position, RecordHeader, SECTOR, Scanner, Window,
    previous_length_in,
};
use super::{Attempt, JournalState, Store};
use crate::codec::crc32::crc32;
use crate::{Result, win};

const BLOCK: usize = 4 * 1024 * 1024;
const BATCH_BYTES: usize = 1024 * 1024;
const BATCH_RECORDS: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    FileMissing,
    FileHeader,
    FileLength,
    RecordHeader,
    Content,
    Checksum,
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

    pub fn has_losses(&self) -> bool {
        self.is_journal_damaged || self.damages.iter().any(|damage| damage.is_lost)
    }

    pub fn has_only_traces(&self) -> bool {
        !self.is_intact() && !self.has_losses()
    }
}

struct Extent {
    number: u32,
    actual: Option<u64>,
    recorded: Option<u64>,
    length: u64,
    is_last: bool,
}

impl Extent {
    fn mismatch(&self) -> Option<(u64, u64)> {
        let (actual, recorded) = (self.actual?, self.recorded?);
        let is_wrong = !self.is_last && actual != recorded;
        is_wrong.then(|| (actual.min(recorded), actual.abs_diff(recorded)))
    }

    fn is_unknown_surplus(&self, offset: u64, places: &Places) -> bool {
        !self.is_last
            && self.recorded.is_some_and(|recorded| offset >= recorded)
            && self.actual.is_some_and(|actual| offset < actual)
            && places.between(self.number, offset, u64::MAX).is_empty()
    }
}

struct Job {
    position: Position,
    header: RecordHeader,
    is_header_damaged: bool,
    stored: Vec<u8>,
}

#[derive(Default)]
struct Batch {
    jobs: Vec<Job>,
    bytes: usize,
}

struct Scan<'a> {
    store: &'a Store,
    places: &'a Places<'a>,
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
        let places = Places::new(&self.index);
        let extents = (0..=end.file)
            .map(|number| self.extent(number, end, &places))
            .collect::<Result<Vec<_>>>()?;
        let total = extents.iter().map(|extent| extent.length).sum();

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
                places: &places,
                sender,
                batch: Batch::default(),
                report: CheckReport::default(),
                total,
                progress,
            };
            for extent in &extents {
                scan.file(extent)?;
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

    fn extent(&self, number: u32, end: Position, places: &Places) -> Result<Extent> {
        let is_last = number == end.file;
        let actual = self.files.length(number)?;
        let recorded = if is_last {
            Some(end.offset)
        } else {
            self.files.recorded_length(number)?
        };
        let present = actual.unwrap_or(0);
        let length = match recorded {
            Some(recorded) if is_last => recorded,
            Some(recorded) => recorded.max(present),
            None => places
                .between(number, present, u64::MAX)
                .last()
                .map_or(present, |entry| entry.position.offset + entry.length()),
        };
        Ok(Extent {
            number,
            actual,
            recorded,
            length,
            is_last,
        })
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
                damage.is_lost = broken.contains(&entry.position)
                    || !matches!(self.try_read(&id), Ok(Attempt::Read(..)));
            }
        }
    }
}

fn check_job(job: &Job) -> Option<Damage> {
    let is_lost = job.header.unpack(&job.stored).is_none();
    let cause = if job.is_header_damaged {
        Cause::RecordHeader
    } else if is_lost {
        Cause::Content
    } else if crc32(&job.stored) != job.header.stored_checksum {
        Cause::Checksum
    } else {
        return None;
    };
    Some(Damage {
        position: job.position,
        length: job.header.length(),
        id: Some(job.header.id),
        kind: Some(job.header.kind),
        cause,
        is_lost,
    })
}

fn open_unbuffered(path: &std::path::Path) -> io::Result<File> {
    retry(|| {
        OpenOptions::new()
            .read(true)
            .custom_flags(win::FLAG_NO_BUFFERING)
            .open(path)
    })
}

impl Scan<'_> {
    fn file(&mut self, extent: &Extent) -> Result<()> {
        let Extent { number, length, .. } = *extent;
        let file = match open_unbuffered(&self.store.layout.data_file(number)) {
            Ok(file) => file,
            Err(error) if is_missing(&error) => {
                self.lose_range(number, 0, length, None, Cause::FileMissing);
                return Ok(());
            }
            Err(error) => return Err(self.store.files.error(number, error)),
        };

        if let Some((offset, length)) = extent.mismatch() {
            self.report.damages.push(Damage {
                position: Position {
                    file: number,
                    offset,
                },
                length,
                id: None,
                kind: None,
                cause: Cause::FileLength,
                is_lost: false,
            });
        }

        let io_error = |error| self.store.files.error(number, error);
        let mut window = Window::tolerating_bad_sectors(file, BLOCK);
        let header = window.bytes(0, FILE_HEADER_LENGTH).map_err(io_error)?;
        if previous_length_in(header, number, &self.store.project).is_none() {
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
                    if extent.is_unknown_surplus(offset, self.places) {
                        continue;
                    }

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
                    length: SECTOR as u64,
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
        let batch = std::mem::take(&mut self.batch);
        let _ = self.sender.send(batch.jobs);
        (self.progress)(self.report.bytes.min(self.total), self.total);
    }

    fn lose_range(&mut self, file: u32, offset: u64, length: u64, id: Option<Id>, cause: Cause) {
        let end = match cause {
            Cause::FileMissing => u64::MAX,
            _ => offset + length,
        };
        let entries = self.places.between(file, offset, end);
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
