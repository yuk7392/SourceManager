use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::win;
use crate::wpath::WPath;
use crate::{Error, Result};

pub const KEPT_ATTRIBUTES: u32 =
    win::ATTRIBUTE_READONLY | win::ATTRIBUTE_HIDDEN | win::ATTRIBUTE_SYSTEM;

const UNIX_EPOCH_FILE_TIME: i64 = 116_444_736_000_000_000;
const CLOCK_TICK_MARGIN: i64 = 1_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    root: PathBuf,
    seen_from: WPath,
    identity: (u32, u64),
    tracks_change_time: bool,
    boot_time: i64,
}

impl Folder {
    pub fn open(root: &Path) -> Result<Self> {
        let at = |error| Error::at_path(root, &error);
        let info = win::file_info(&win::open_for_info(root).map_err(at)?).map_err(at)?;
        let volume = win::volume_of(root).map_err(at)?;
        Ok(Self {
            root: root.to_path_buf(),
            seen_from: WPath::root(),
            identity: (info.volume_serial, info.file_id),
            tracks_change_time: volume.tracks_change_time(),
            boot_time: win::boot_time()?,
        })
    }

    pub fn seen_from(mut self, dir: &WPath) -> Self {
        self.seen_from = dir.clone();
        self
    }

    pub fn show(&self, path: &WPath) -> String {
        path.shown_from(&self.seen_from)
    }

    pub fn list<'a>(&self, paths: impl IntoIterator<Item = &'a WPath>) -> String {
        list_lines(paths.into_iter().map(|path| self.show(path)))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn path(&self, path: &WPath) -> PathBuf {
        path.under(&self.root)
    }

    pub fn identity(&self) -> (u32, u64) {
        self.identity
    }

    pub fn boot_time(&self) -> i64 {
        self.boot_time
    }

    pub fn tracks_change_time(&self) -> bool {
        self.tracks_change_time
    }

    pub fn is_settled(&self, last_change: i64, seen_at: i64) -> bool {
        self.tracks_change_time
            && last_change > 0
            && last_change.saturating_add(CLOCK_TICK_MARGIN) < seen_at
    }
}

pub fn now() -> i64 {
    let since_1970 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    UNIX_EPOCH_FILE_TIME + (since_1970.as_nanos() / 100) as i64
}

pub fn unix_ms(file_time: i64) -> i64 {
    (file_time - UNIX_EPOCH_FILE_TIME).div_euclid(10_000)
}

pub fn list_lines(lines: impl Iterator<Item = String>) -> String {
    const MOST_LISTED: usize = 10;

    let mut text = String::new();
    let mut unlisted = 0;
    for (index, line) in lines.enumerate() {
        if index < MOST_LISTED {
            text.push_str("\n  ");
            text.push_str(&line);
        } else {
            unlisted += 1;
        }
    }

    if unlisted > 0 {
        text.push_str(&format!("\n  그 밖에 {unlisted}개"));
    }

    text
}

pub fn is_reserved_name(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(b".sm") || name.eq_ignore_ascii_case(b".git")
}
