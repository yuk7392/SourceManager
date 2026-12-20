use std::fs::{File, OpenOptions};
use std::path::Path;

use super::check::CheckReport;
use super::failpoint;
use super::files::flush_data_dir;
use super::head::{Head, write_head};
use super::layout::{Layout, acquire_lock, at, read_format, retry, show, write_at};
use super::message;
use super::record::{Position, read_fully};
use super::writer::{Writer, begin_new, finish_new, prepare_for_writing};
use super::{Id, JournalState, Op, Store};
use crate::{Error, ErrorKind, Result, win};

const COPY_SIZE: usize = 4 * 1024 * 1024;

pub struct Mirror<'a> {
    source: &'a Store,
    target: Store,
    is_new: bool,
    _lock: File,
}

impl Store {
    pub fn mirror_to(&self, target_root: &Path) -> Result<Mirror<'_>> {
        self.files.whole_lengths(self.head.end)?;
        let layout = Layout::new(target_root)?;
        if layout.format().exists() {
            self.reopen_mirror(layout)
        } else {
            self.start_mirror(layout)
        }
    }

    fn start_mirror(&self, layout: Layout) -> Result<Mirror<'_>> {
        let lock = begin_new(&layout, &self.project)?;
        Ok(Mirror {
            source: self,
            target: Store::load_unpublished(
                layout,
                self.project,
                Head::UNPUBLISHED,
                Position::START,
            )?,
            is_new: true,
            _lock: lock,
        })
    }

    fn reopen_mirror(&self, layout: Layout) -> Result<Mirror<'_>> {
        let refuse = |why: &str| {
            let place = show(layout.root());
            Error::stopped(format!(
                "{why} 덮어쓰지 않았습니다. 다른 폴더에 백업하세요: {place}"
            ))
        };
        let in_copy = |error: Error| match error.kind {
            ErrorKind::Damaged => message::damaged_copy(&layout),
            _ => error,
        };
        let check_project = || {
            if read_format(&layout).map_err(in_copy)? == self.project {
                Ok(())
            } else {
                Err(refuse("다른 프로젝트의 사본이 있어"))
            }
        };
        check_project()?;
        let lock = acquire_lock(&layout)?;
        check_project()?;
        let target = Store::load(layout.clone(), self.project, true).map_err(in_copy)?;
        match target.journal {
            JournalState::Clean => {}
            JournalState::Damaged => return Err(message::damaged_copy(&layout)),
            _ => return Err(refuse("사본에 끝나지 않은 명령이 있어")),
        }

        let head = target.head;
        target.files.whole_lengths(head.end).map_err(in_copy)?;
        target.read::<Op>(&head.op).map_err(in_copy)?;
        let is_prefix = head.end <= self.head.end
            && self.find_entry(&head.op)? == target.find_entry(&head.op)?;
        if !is_prefix {
            return Err(refuse("사본에 원본에 없는 기록이 있어"));
        }

        prepare_for_writing(&target)?;
        Ok(Mirror {
            source: self,
            target,
            is_new: false,
            _lock: lock,
        })
    }
}

impl Mirror<'_> {
    pub fn previous(&self) -> Option<&Head> {
        (!self.is_new).then_some(&self.target.head)
    }

    pub fn copy(&mut self, progress: &mut dyn FnMut(u64, u64)) -> Result<u64> {
        let start = self.target.head.end;
        let end = self.source.head.end;
        let lengths = self.source.files.whole_lengths(end)?;
        let mut ranges = Vec::new();
        for number in start.file..=end.file {
            let from = if number == start.file {
                start.offset
            } else {
                0
            };
            let to = lengths[number as usize];
            if to < from {
                return Err(message::damaged_store(&self.source.layout));
            }

            ranges.push((number, from, to));
        }

        let total: u64 = ranges.iter().map(|(_, from, to)| to - from).sum();
        let mut done = 0;
        for (number, from, to) in ranges.into_iter().filter(|(_, from, to)| from < to) {
            self.copy_range(number, from, to, &mut |bytes| {
                done += bytes;
                progress(done, total);
            })?;
        }

        self.target = Store::load_unpublished(
            self.target.layout.clone(),
            self.target.project,
            self.target.head,
            end,
        )?;
        Ok(total)
    }

    fn copy_range(
        &self,
        number: u32,
        from: u64,
        to: u64,
        copied: &mut dyn FnMut(u64),
    ) -> Result<()> {
        let source = self
            .source
            .files
            .get(number)
            .map_err(|error| self.source.files.error(number, error))?;
        let path = self.target.layout.data_file(number);
        let target = retry(|| {
            OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
        })
        .map_err(at(&path))?;
        let mut buffer = vec![0; COPY_SIZE.min((to - from) as usize)];
        let mut offset = from;
        while offset < to {
            let wanted = buffer.len().min((to - offset) as usize);
            let filled = read_fully(&*source, offset, &mut buffer[..wanted])
                .map_err(|error| self.source.files.error(number, error))?;
            if filled < wanted {
                return Err(message::damaged_store(&self.source.layout));
            }

            if failpoint::is_due(failpoint::DATA_PARTIAL) {
                let _ = write_at(&target, offset, &buffer[..wanted / 2]);
                failpoint::die();
            }

            write_at(&target, offset, &buffer[..wanted]).map_err(at(&path))?;
            offset += wanted as u64;
            copied(wanted as u64);
        }

        failpoint::hit(failpoint::DATA_BEFORE_FLUSH);
        win::flush_file(&target).map_err(at(&path))?;
        if from == 0 {
            let layout = &self.target.layout;
            flush_data_dir(layout).map_err(at(&layout.data_dir()))?;
        }

        failpoint::hit(failpoint::DATA_AFTER_FLUSH);
        Ok(())
    }

    pub fn check(&self, progress: &mut dyn FnMut(u64, u64)) -> Result<CheckReport> {
        let mut report = self.target.check(progress)?;
        report.damaged_heads.clear();
        Ok(report)
    }

    pub fn publish(mut self) -> Result<()> {
        self.place_head()?;
        if self.is_new {
            finish_new(&self.target.layout)?;
        }

        self.target.index.save(self.target.head.end);
        Ok(())
    }

    pub fn publish_followed_by(
        mut self,
        next_op: impl FnOnce(&Writer) -> Result<Id>,
    ) -> Result<()> {
        if !self.is_new {
            return Err(message::internal("이미 있는 사본에 이어 쓰기"));
        }

        self.place_head()?;
        let layout = self.target.layout.clone();
        let mut writer = Writer::around(self.target, self._lock)?;
        let op = next_op(&writer)?;
        writer.publish(&op)?;
        finish_new(&layout)?;
        writer.save_index();
        Ok(())
    }

    fn place_head(&mut self) -> Result<()> {
        let head = Head {
            sequence: self.target.head.sequence + 1,
            ..self.source.head
        };
        if super::content::lock(&self.target.appender).end() != head.end {
            return Err(message::internal("복사를 마치지 않은 사본"));
        }

        write_head(&self.target.layout, &self.target.project, head)?;
        self.target.head = head;
        Ok(())
    }
}
