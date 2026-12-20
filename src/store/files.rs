use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use super::failpoint;
use super::layout::{Layout, ProjectId, at, remove_if_present, retry, show, write_at};
use super::record::{FILE_HEADER_LENGTH, FILE_LIMIT, Packed, Position, file_header};
use crate::{Error, Result, win};

const LANES: usize = 8;
const BUFFER_LIMIT: usize = 4 * 1024 * 1024;

pub struct DataFiles {
    layout: Layout,
    opened: RwLock<HashMap<(u32, usize), Arc<File>>>,
}

impl DataFiles {
    pub fn new(layout: &Layout) -> Self {
        Self {
            layout: layout.clone(),
            opened: RwLock::default(),
        }
    }

    pub fn get(&self, number: u32) -> io::Result<Arc<File>> {
        static NEXT_LANE: AtomicUsize = AtomicUsize::new(0);
        thread_local! {
            static LANE: usize = NEXT_LANE.fetch_add(1, Ordering::Relaxed) % LANES;
        }

        let key = (number, LANE.with(|lane| *lane));
        let opened = self.opened.read().unwrap_or_else(PoisonError::into_inner);
        if let Some(file) = opened.get(&key) {
            return Ok(file.clone());
        }

        drop(opened);
        let file = Arc::new(File::open(self.layout.data_file(number))?);
        let mut opened = self.opened.write().unwrap_or_else(PoisonError::into_inner);
        Ok(opened.entry(key).or_insert(file).clone())
    }

    pub fn error(&self, number: u32, error: io::Error) -> Error {
        at(&self.layout.data_file(number))(error)
    }
}

pub struct Appender {
    layout: Layout,
    project: ProjectId,
    end: Position,
    file_limit: u64,
    written: u64,
    buffer: Vec<u8>,
    unflushed: Vec<(u32, File)>,
    is_failed: bool,
}

impl Appender {
    pub fn new(layout: &Layout, project: &ProjectId, end: Position) -> Self {
        Self {
            layout: layout.clone(),
            project: *project,
            end,
            file_limit: FILE_LIMIT,
            written: end.offset,
            buffer: Vec::new(),
            unflushed: Vec::new(),
            is_failed: false,
        }
    }

    pub fn end(&self) -> Position {
        self.end
    }

    #[cfg(test)]
    pub fn set_file_limit(&mut self, limit: u64) {
        self.file_limit = limit;
    }

    pub fn append(&mut self, packed: &Packed) -> Result<Position> {
        self.check_usable()?;
        let length = packed.header.length();
        let is_first = self.end.offset == FILE_HEADER_LENGTH as u64;
        if self.end.offset + length > self.file_limit && !is_first {
            self.start_next_file()?;
        }

        if self.buffer.len() as u64 + length > BUFFER_LIMIT as u64 {
            self.write_out()?;
        }

        let position = self.end;
        self.buffer.extend_from_slice(&packed.header.to_bytes());
        self.buffer.extend_from_slice(packed.stored());
        self.end.offset += length;
        Ok(position)
    }

    fn check_usable(&self) -> Result<()> {
        if self.is_failed {
            Err(Error::new(
                crate::ErrorKind::Io,
                "앞에서 기록을 쓰지 못해 이어 쓸 수 없습니다.",
            ))
        } else {
            Ok(())
        }
    }

    fn start_next_file(&mut self) -> Result<()> {
        self.write_out()?;
        let number = self.end.file + 1;
        self.buffer
            .extend_from_slice(&file_header(number, &self.project));
        self.end = Position {
            file: number,
            ..Position::START
        };
        self.written = 0;
        Ok(())
    }

    pub fn write_out_before(&mut self, position: Position) -> Result<()> {
        let is_on_disk = position.file < self.end.file || position.offset < self.written;
        if is_on_disk { Ok(()) } else { self.write_out() }
    }

    pub fn write_out(&mut self) -> Result<()> {
        self.check_usable()?;
        if self.buffer.is_empty() {
            return Ok(());
        }

        let path = self.layout.data_file(self.end.file);
        let written = self.write_buffer();
        self.is_failed = written.is_err();
        written.map_err(at(&path))?;
        self.written += self.buffer.len() as u64;
        if self.buffer.capacity() > 2 * BUFFER_LIMIT {
            self.buffer = Vec::new();
        }

        self.buffer.clear();
        Ok(())
    }

    fn write_buffer(&mut self) -> io::Result<()> {
        let number = self.end.file;
        let is_open = matches!(self.unflushed.last(), Some((last, _)) if *last == number);
        if !is_open {
            let path = self.layout.data_file(number);
            let file = retry(|| {
                OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(&path)
            })?;
            self.unflushed.push((number, file));
        }

        let Some((_, file)) = self.unflushed.last() else {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        };
        if failpoint::is_due(failpoint::DATA_PARTIAL) {
            write_at(file, self.written, &self.buffer[..self.buffer.len() / 2])?;
            failpoint::die();
        }

        write_at(file, self.written, &self.buffer)
    }

    pub fn flush(&mut self) -> Result<()> {
        self.write_out()?;
        if self.unflushed.is_empty() {
            return Ok(());
        }

        failpoint::hit(failpoint::DATA_BEFORE_FLUSH);
        for (number, file) in &self.unflushed {
            if let Err(error) = win::flush_file(file) {
                self.is_failed = true;
                return Err(at(&self.layout.data_file(*number))(error));
            }
        }

        self.unflushed.clear();
        failpoint::hit(failpoint::DATA_AFTER_FLUSH);
        Ok(())
    }
}

pub fn cut_after(layout: &Layout, end: Position) -> Result<()> {
    for number in layout.data_numbers()? {
        if number > end.file {
            let path = layout.data_file(number);
            remove_if_present(&path).map_err(at(&path))?;
        }
    }

    let path = layout.data_file(end.file);
    let opened = retry(|| OpenOptions::new().write(true).open(&path));
    let length = opened
        .as_ref()
        .ok()
        .and_then(|file| file.metadata().ok())
        .map_or(0, |metadata| metadata.len());
    if length < end.offset {
        return match opened {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(at(&path)(error)),
            _ => Err(Error::damaged(format!(
                "기록 파일이 있어야 할 길이보다 짧습니다: {}",
                show(&path)
            ))),
        };
    }

    if length > end.offset {
        opened
            .and_then(|file| file.set_len(end.offset))
            .map_err(at(&path))?;
    }

    Ok(())
}
