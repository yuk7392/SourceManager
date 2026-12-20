use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use super::failpoint;
use super::layout::{Layout, ProjectId, at, is_missing, remove_if_present, retry, write_at};
use super::message;
use super::record::{
    FILE_HEADER_LENGTH, FILE_LIMIT, Packed, Position, file_header, is_unreadable_media,
    previous_length_in, read_fully,
};
use crate::{Error, Result, win};

const LANES: usize = 8;
const BUFFER_LIMIT: usize = 4 * 1024 * 1024;

pub struct DataFiles {
    layout: Layout,
    project: ProjectId,
    opened: RwLock<HashMap<(u32, usize), Arc<File>>>,
}

impl DataFiles {
    pub fn new(layout: &Layout, project: &ProjectId) -> Self {
        Self {
            layout: layout.clone(),
            project: *project,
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
        let path = self.layout.data_file(number);
        let file = Arc::new(retry(|| File::open(&path))?);
        let mut opened = self.opened.write().unwrap_or_else(PoisonError::into_inner);
        Ok(opened.entry(key).or_insert(file).clone())
    }

    pub fn length(&self, number: u32) -> Result<Option<u64>> {
        match self.get(number).and_then(|file| file.metadata()) {
            Ok(metadata) => Ok(Some(metadata.len())),
            Err(error) if is_missing(&error) => Ok(None),
            Err(error) => Err(self.error(number, error)),
        }
    }

    pub fn previous_length(&self, number: u32) -> Result<Option<u32>> {
        let mut header = [0; FILE_HEADER_LENGTH];
        let read = self
            .get(number)
            .and_then(|file| read_fully(&*file, 0, &mut header));
        match read {
            Ok(_) => Ok(previous_length_in(&header, number, &self.project)),
            Err(error) if is_missing(&error) || is_unreadable_media(&error) => Ok(None),
            Err(error) => Err(self.error(number, error)),
        }
    }

    pub fn recorded_length(&self, number: u32) -> Result<Option<u64>> {
        Ok(self.previous_length(number + 1)?.map(u64::from))
    }

    pub fn whole_lengths(&self, end: Position) -> Result<Vec<u64>> {
        let mut lengths: Vec<u64> = Vec::new();
        for number in 0..=end.file {
            let previous = lengths.last().copied().unwrap_or(0);
            let recorded = self.previous_length(number)?.map(u64::from);
            let actual = self.length(number)?.unwrap_or(0);
            let length = if number == end.file {
                end.offset
            } else {
                actual
            };
            if recorded != Some(previous) || actual < length {
                return Err(message::damaged_store(&self.layout));
            }

            lengths.push(length);
        }

        Ok(lengths)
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
    has_new_file: bool,
    failure: Option<Error>,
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
            has_new_file: false,
            failure: None,
        }
    }

    pub fn project(&self) -> &ProjectId {
        &self.project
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
        match &self.failure {
            Some(failure) => Err(failure.clone()),
            None => Ok(()),
        }
    }

    fn start_next_file(&mut self) -> Result<()> {
        self.write_out()?;
        let number = self.end.file + 1;
        let previous_length = self.end.offset as u32;
        self.buffer
            .extend_from_slice(&file_header(number, previous_length, &self.project));
        self.end = Position {
            file: number,
            ..Position::START
        };
        self.written = 0;
        self.has_new_file = true;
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
        if let Err(error) = self.write_buffer() {
            return Err(self.fail(&path, error));
        }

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

        failpoint::error_at(failpoint::DATA_WRITE)?;
        write_at(file, self.written, &self.buffer)
    }

    fn fail(&mut self, path: &Path, error: io::Error) -> Error {
        let failure = at(path)(error);
        self.failure = Some(failure.clone());
        failure
    }

    fn confirm(&self) -> std::result::Result<(), (PathBuf, io::Error)> {
        for (number, file) in &self.unflushed {
            failpoint::error_at(failpoint::DATA_CONFIRM)
                .and_then(|()| win::flush_file(file))
                .map_err(|error| (self.layout.data_file(*number), error))?;
        }

        if self.has_new_file {
            flush_data_dir(&self.layout).map_err(|error| (self.layout.data_dir(), error))?;
        }

        Ok(())
    }

    pub fn flush(&mut self) -> Result<()> {
        self.write_out()?;
        if self.unflushed.is_empty() {
            return Ok(());
        }

        failpoint::hit(failpoint::DATA_BEFORE_FLUSH);
        if let Err((path, error)) = self.confirm() {
            return Err(self.fail(&path, error));
        }

        self.unflushed.clear();
        self.has_new_file = false;
        failpoint::hit(failpoint::DATA_AFTER_FLUSH);
        Ok(())
    }
}

pub fn flush_data_dir(layout: &Layout) -> io::Result<()> {
    failpoint::error_at(failpoint::DATA_DIR_CONFIRM)?;
    win::flush_dir(&layout.data_dir())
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
            Err(error) if !is_missing(&error) => Err(at(&path)(error)),
            _ => Err(message::damaged_store(layout)),
        };
    }

    if length > end.offset {
        opened
            .and_then(|file| file.set_len(end.offset))
            .map_err(at(&path))?;
    }

    Ok(())
}
