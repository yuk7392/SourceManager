use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::windows::fs::OpenOptionsExt;
use std::time::Duration;

use super::folder::{Folder, KEPT_ATTRIBUTES, now};
use super::listing::{Stat, WorkFile};
use crate::store::Ref;
use crate::win::{self, FileInfo};
use crate::wpath::WPath;
use crate::{Error, Result};

const ATTEMPTS: usize = 10;
pub const PATIENCE: Duration = Duration::from_millis(300);
const READ_AT_ONCE: u64 = 4 * 1024 * 1024;

pub const HELD_BY_OTHERS: [i32; 4] = [
    win::ERROR_ACCESS_DENIED,
    win::ERROR_SHARING_VIOLATION,
    win::ERROR_LOCK_VIOLATION,
    win::ERROR_DELETE_PENDING,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreadable {
    pub path: WPath,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opened {
    Gone,
    File(WorkFile),
}

pub type Digest<'a> = &'a (dyn Fn(&mut dyn Read) -> Result<Ref> + Sync);

pub fn is_gone(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(win::ERROR_FILE_NOT_FOUND | win::ERROR_PATH_NOT_FOUND | win::ERROR_DIRECTORY)
    )
}

pub fn stat_of(info: &FileInfo) -> Stat {
    Stat {
        size: info.size,
        write_time: info.write_time,
        change_time: info.change_time,
        file_id: info.file_id,
    }
}

pub fn describe(folder: &Folder, info: &FileInfo, content: Option<Ref>, seen_at: i64) -> WorkFile {
    let stat = stat_of(info);
    WorkFile {
        stat,
        attributes: info.attributes & KEPT_ATTRIBUTES,
        content,
        is_settled: folder.is_settled(stat.last_change(), seen_at),
        is_linked: info.links > 1,
        is_remembered: false,
    }
}

struct Watched<'a> {
    file: &'a File,
    failure: Option<io::Error>,
}

impl Read for Watched<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.file.read(buffer).inspect_err(|error| {
            let code = error.raw_os_error().unwrap_or_default();
            self.failure = Some(io::Error::from_raw_os_error(code));
        })
    }
}

pub enum Digested {
    Content(Ref),
    Failed(io::Error),
}

pub fn digest_file(file: &File, size: u64, digest: Digest) -> Result<Digested> {
    if size < READ_AT_ONCE {
        let mut bytes = Vec::with_capacity(size as usize + 1);
        let mut limited = file.take(READ_AT_ONCE);
        if let Err(error) = limited.read_to_end(&mut bytes) {
            return Ok(Digested::Failed(error));
        }

        if bytes.len() as u64 != READ_AT_ONCE {
            return digest(&mut bytes.as_slice()).map(Digested::Content);
        }

        let mut watched = Watched {
            file,
            failure: None,
        };
        let digested = digest(&mut bytes.as_slice().chain(&mut watched));
        return settle(digested, watched);
    }

    let mut watched = Watched {
        file,
        failure: None,
    };
    let digested = digest(&mut watched);
    settle(digested, watched)
}

fn settle(digested: Result<Ref>, watched: Watched) -> Result<Digested> {
    match watched.failure {
        Some(error) => Ok(Digested::Failed(error)),
        None => digested.map(Digested::Content),
    }
}

pub fn read_stable(
    folder: &Folder,
    path: &WPath,
    digest: Digest,
) -> Result<std::result::Result<Opened, Unreadable>> {
    read_stable_within(PATIENCE, folder, path, digest)
}

pub fn read_stable_within(
    patience: Duration,
    folder: &Folder,
    path: &WPath,
    digest: Digest,
) -> Result<std::result::Result<Opened, Unreadable>> {
    let full_path = folder.path(path);
    let unreadable = |error: &io::Error| Unreadable {
        path: path.clone(),
        reason: crate::error::describe_io(error),
    };
    for _ in 0..ATTEMPTS {
        let seen_at = now();
        let opened = win::retry_on(&HELD_BY_OTHERS, patience, || open_shared(&full_path));
        let file = match opened {
            Ok(Some(file)) => file,
            Ok(None) => return Ok(Ok(Opened::Gone)),
            Err(error) if is_gone(&error) => return Ok(Ok(Opened::Gone)),
            Err(error) if is_held_by_others(&error) => return Ok(Err(unreadable(&error))),
            Err(error) => return Err(Error::at_path(&full_path, &error)),
        };

        let info_of =
            |file| win::file_info(file).map_err(|error| Error::at_path(&full_path, &error));
        let before = info_of(&file)?;
        let content = match digest_file(&file, before.size, digest)? {
            Digested::Content(content) => content,
            Digested::Failed(error) if is_held_by_others(&error) => {
                return Ok(Err(unreadable(&error)));
            }
            Digested::Failed(error) => return Err(Error::at_path(&full_path, &error)),
        };
        let after = info_of(&file)?;
        if stat_of(&before) == stat_of(&after) && content.size == after.size {
            let described = describe(folder, &after, Some(content), seen_at);
            return Ok(Ok(Opened::File(described)));
        }
    }

    Ok(Err(Unreadable {
        path: path.clone(),
        reason: "다른 프로그램이 계속 고치고 있습니다".to_owned(),
    }))
}

pub fn read_whole(
    folder: &Folder,
    path: &WPath,
) -> std::result::Result<Option<Vec<u8>>, Unreadable> {
    let read = win::retry_on(&HELD_BY_OTHERS, PATIENCE, || {
        let Some(mut file) = open_shared(&folder.path(path))? else {
            return Ok(None);
        };
        let mut content = Vec::new();
        file.read_to_end(&mut content)?;
        Ok(Some(content))
    });
    match read {
        Err(error) if is_gone(&error) => Ok(None),
        read => read.map_err(|error| Unreadable {
            path: path.clone(),
            reason: crate::error::describe_io(&error),
        }),
    }
}

pub fn is_held_by_others(error: &io::Error) -> bool {
    error
        .raw_os_error()
        .is_some_and(|code| HELD_BY_OTHERS.contains(&code))
}

pub fn open_shared(path: &std::path::Path) -> io::Result<Option<File>> {
    let opened = OpenOptions::new()
        .read(true)
        .share_mode(win::SHARE_ALL)
        .open(path);
    match opened {
        Err(error) if error.raw_os_error() == Some(win::ERROR_ACCESS_DENIED) => {
            let is_dir = win::attributes(path)
                .is_ok_and(|attributes| attributes & win::ATTRIBUTE_DIRECTORY != 0);
            if is_dir { Ok(None) } else { Err(error) }
        }
        opened => opened.map(Some),
    }
}
