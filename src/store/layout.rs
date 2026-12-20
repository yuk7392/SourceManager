use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::message;
pub use crate::win::show_path as show;
use crate::{Error, Result, win};

pub type ProjectId = [u8; 16];

const FORMAT_NAME: &str = "sourcemanager";
const FORMAT_VERSION: u64 = 1;

#[derive(Debug, Clone)]
pub struct Layout {
    root: PathBuf,
}

impl Layout {
    pub fn new(root: &Path) -> Result<Self> {
        let root = win::verbatim(root).map_err(at(root))?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn format(&self) -> PathBuf {
        self.root.join("format")
    }

    pub fn unfinished_format(&self) -> PathBuf {
        self.tmp_dir().join("format")
    }

    pub fn data_dir(&self) -> PathBuf {
        self.root.join("data")
    }

    pub fn data_file(&self, number: u32) -> PathBuf {
        self.data_dir().join(format!("{number:06}.dat"))
    }

    pub fn heads(&self) -> [PathBuf; 2] {
        [self.root.join("head.a"), self.root.join("head.b")]
    }

    pub fn journal(&self) -> PathBuf {
        self.root.join("journal")
    }

    pub fn index_dir(&self) -> PathBuf {
        self.root.join("index")
    }

    pub fn cache(&self) -> PathBuf {
        self.root.join("cache")
    }

    pub fn tmp_dir(&self) -> PathBuf {
        self.root.join("tmp")
    }

    pub fn lock(&self) -> PathBuf {
        self.root.join("lock")
    }

    pub fn data_numbers(&self) -> Result<Vec<u32>> {
        let dir = self.data_dir();
        let mut numbers = Vec::new();
        for item in fs::read_dir(&dir).map_err(at(&dir))? {
            let name = item.map_err(at(&dir))?.file_name();
            let digits = name.to_str().and_then(|name| name.strip_suffix(".dat"));
            let number = digits.and_then(|digits| digits.parse().ok());
            if let Some(number) = number
                && self.data_file(number).file_name() == Some(&name)
            {
                numbers.push(number);
            }
        }

        numbers.sort_unstable();
        Ok(numbers)
    }
}

pub fn at(path: &Path) -> impl Fn(io::Error) -> Error + '_ {
    move |error| Error::at_path(path, &error)
}

pub fn format_text(project: &ProjectId) -> String {
    let digits: String = project.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{FORMAT_NAME}\nformat {FORMAT_VERSION}\nproject {digits}\n")
}

pub fn read_format(layout: &Layout) -> Result<ProjectId> {
    let path = layout.format();
    let bytes = match retry(|| fs::read(&path)) {
        Err(error) if is_missing(&error) && layout.heads().iter().any(|head| head.exists()) => {
            return Err(if layout.unfinished_format().exists() {
                Error::stopped(format!(
                    "만들기가 끝나지 않은 기록입니다: {}\n\
                     만들던 명령을 다시 실행하세요. `sm clone`이었으면 다른 새 폴더를 적어 다시 실행하세요.",
                    show(layout.root())
                ))
            } else {
                message::damaged_store(layout)
            });
        }
        Err(error) if is_missing(&error) => {
            return Err(Error::stopped(format!(
                "SourceManager 기록이 아닙니다: {}",
                show(layout.root())
            )));
        }
        read => read.map_err(at(&path))?,
    };
    parse_format(&bytes).unwrap_or_else(|| Err(message::damaged_store(layout)))
}

fn parse_format(bytes: &[u8]) -> Option<Result<ProjectId>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut lines = text.lines();
    if lines.next()? != FORMAT_NAME {
        return None;
    }

    let version = lines.next()?.strip_prefix("format ")?;
    if version != FORMAT_VERSION.to_string() {
        let is_newer = version.parse::<u64>().ok()? > FORMAT_VERSION;
        if !is_newer {
            return None;
        }

        return Some(Err(Error::stopped(
            "더 새로운 sm.exe로 만든 기록이라 열 수 없습니다. `sm update`로 새 버전을 받으세요.",
        )));
    }

    let digits = lines.next()?.strip_prefix("project ")?;
    if digits.len() != 32 || !digits.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }

    let project = u128::from_str_radix(digits, 16).ok()?.to_be_bytes();
    (bytes == format_text(&project).as_bytes()).then_some(Ok(project))
}

pub fn is_missing(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound
}

pub fn retry<T>(attempt: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    const HELD_BRIEFLY: [i32; 4] = [
        win::ERROR_ACCESS_DENIED,
        win::ERROR_SHARING_VIOLATION,
        win::ERROR_LOCK_VIOLATION,
        win::ERROR_DELETE_PENDING,
    ];
    win::retry_on(&HELD_BRIEFLY, Duration::from_millis(700), attempt)
}

pub fn create_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).map_err(at(path))
}

pub fn remove_if_present(path: &Path) -> io::Result<()> {
    match retry(|| win::delete_path(path)) {
        Err(error) if is_missing(&error) => Ok(()),
        finished => finished,
    }
}

pub fn remove_tree_if_present(path: &Path) -> io::Result<()> {
    match retry(|| fs::remove_dir_all(path)) {
        Err(error) if is_missing(&error) => Ok(()),
        finished => finished,
    }
}

pub fn write_at(file: &File, offset: u64, bytes: &[u8]) -> io::Result<()> {
    use std::os::windows::fs::FileExt;

    let mut written = 0;
    while written < bytes.len() {
        let count = file.seek_write(&bytes[written..], offset + written as u64)?;
        if count == 0 {
            return Err(io::Error::from(io::ErrorKind::WriteZero));
        }

        written += count;
    }

    win::note(win::Deed::Write, file);
    Ok(())
}

const LOCK_PATIENCE_MS: [u64; 5] = [1, 4, 10, 15, 20];

fn open_lock(layout: &Layout) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(layout.lock())
}

pub fn try_lock(layout: &Layout) -> Option<File> {
    open_lock(layout).ok()
}

pub fn acquire_lock(layout: &Layout) -> Result<File> {
    let path = layout.lock();
    let open = || open_lock(layout);
    let is_held = |error: &io::Error| error.raw_os_error() == Some(win::ERROR_SHARING_VIOLATION);

    for delay_ms in LOCK_PATIENCE_MS {
        match open() {
            Err(error) if is_held(&error) => {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            finished => return finished.map_err(at(&path)),
        }
    }

    open().map_err(|error| {
        if is_held(&error) {
            Error::stopped("다른 sm 명령이 실행 중입니다. 그 명령이 끝난 뒤에 다시 실행하세요.")
        } else {
            at(&path)(error)
        }
    })
}

pub fn is_lock_held(layout: &Layout) -> bool {
    let opened = OpenOptions::new()
        .read(true)
        .share_mode(win::SHARE_ALL)
        .open(layout.lock());
    matches!(opened, Err(error) if error.raw_os_error() == Some(win::ERROR_SHARING_VIOLATION))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorKind;

    #[test]
    fn format_file_is_checked() {
        let project = [0xAB; 16];
        let text = format_text(&project);
        assert_eq!(
            text,
            format!("sourcemanager\nformat 1\nproject {}\n", "ab".repeat(16))
        );
        assert_eq!(parse_format(text.as_bytes()).unwrap().unwrap(), project);

        let newer = parse_format(b"sourcemanager\nformat 2\nsomething else\n");
        assert_eq!(newer.unwrap().unwrap_err().kind, ErrorKind::Stopped);
        for broken in [
            "",
            "x\nformat 1\n",
            "sourcemanager\nformat x\n",
            "sourcemanager\nformat 0\n",
            &text.replace('a', "A"),
            &text.replace('\n', "\r\n"),
            text.trim_end(),
        ] {
            assert!(parse_format(broken.as_bytes()).is_none(), "{broken}");
        }

        assert!(parse_format(b"sourcemanager\nformat 1\nproject 12\n").is_none());
    }
}
