use std::path::Path;
use std::{fmt, io};

use crate::win::{self, show_path};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Stopped,
    Usage,
    Io,
    Damaged,
    Unsettled,
}

#[derive(Debug, Clone)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
}

impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn stopped(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Stopped, message)
    }

    pub fn damaged(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Damaged, message)
    }

    pub fn at_path(path: &Path, error: &io::Error) -> Self {
        Self::new(
            ErrorKind::Io,
            format!("{}: {}", describe_io(error), show_path(path)),
        )
    }
}

pub fn describe_io(error: &io::Error) -> String {
    let Some(code) = error.raw_os_error() else {
        return match error.kind() {
            io::ErrorKind::NotFound => "파일이나 폴더가 없습니다",
            io::ErrorKind::TimedOut => "정해진 시간 안에 끝나지 않았습니다",
            _ => "파일을 읽거나 쓰지 못했습니다",
        }
        .to_owned();
    };
    let known = match code {
        win::ERROR_FILE_NOT_FOUND | win::ERROR_PATH_NOT_FOUND => "파일이나 폴더가 없습니다",
        win::ERROR_ACCESS_DENIED => "읽거나 쓸 권한이 없습니다",
        win::ERROR_WRITE_PROTECT => "쓰기가 금지된 드라이브입니다",
        win::ERROR_SHARING_VIOLATION | win::ERROR_LOCK_VIOLATION | win::ERROR_DELETE_PENDING => {
            "다른 프로그램이 쓰고 있습니다. 그 프로그램을 닫고 다시 실행하세요"
        }
        win::ERROR_HANDLE_DISK_FULL | win::ERROR_DISK_FULL => "디스크 공간이 부족합니다",
        win::ERROR_NOT_READY
        | win::ERROR_DEV_NOT_EXIST
        | win::ERROR_NO_SUCH_DEVICE
        | win::ERROR_DEVICE_NOT_CONNECTED => "드라이브가 연결되어 있지 않습니다",
        code if win::is_unreadable_media(code) => {
            "디스크에서 읽지 못했습니다. 디스크가 고장 났을 수 있습니다"
        }
        win::ERROR_INVALID_NAME | win::ERROR_FILENAME_EXCED_RANGE => "쓸 수 없는 이름입니다",
        _ => return format!("파일을 읽거나 쓰지 못했습니다 (Windows 오류 {code})"),
    };
    known.to_owned()
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::new(ErrorKind::Io, describe_io(&error))
    }
}
