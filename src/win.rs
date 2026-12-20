use std::ffi::{OsString, c_void};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr;
use std::time::{Duration, Instant};

use crate::wpath;

pub mod http;
mod trace;

pub use trace::{Deed, note};

type Handle = *mut c_void;

pub const ATTRIBUTE_READONLY: u32 = 0x1;
pub const ATTRIBUTE_HIDDEN: u32 = 0x2;
pub const ATTRIBUTE_SYSTEM: u32 = 0x4;
pub const ATTRIBUTE_DIRECTORY: u32 = 0x10;
pub const ATTRIBUTE_ARCHIVE: u32 = 0x20;
pub const ATTRIBUTE_NORMAL: u32 = 0x80;
pub const ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

pub const SHARE_READ: u32 = 1;
pub const SHARE_WRITE: u32 = 2;
pub const SHARE_DELETE: u32 = 4;
pub const SHARE_ALL: u32 = SHARE_READ | SHARE_WRITE | SHARE_DELETE;

pub const FLAG_NO_BUFFERING: u32 = 0x2000_0000;
pub const FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
pub const FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
pub const FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;

pub const ERROR_FILE_NOT_FOUND: i32 = 2;
pub const ERROR_PATH_NOT_FOUND: i32 = 3;
pub const ERROR_DIRECTORY: i32 = 267;
pub const ERROR_ACCESS_DENIED: i32 = 5;
pub const ERROR_WRITE_PROTECT: i32 = 19;
pub const ERROR_NOT_READY: i32 = 21;
pub const ERROR_SHARING_VIOLATION: i32 = 32;
pub const ERROR_LOCK_VIOLATION: i32 = 33;
pub const ERROR_HANDLE_DISK_FULL: i32 = 39;
pub const ERROR_DEV_NOT_EXIST: i32 = 55;
pub const ERROR_DISK_FULL: i32 = 112;
pub const ERROR_INVALID_NAME: i32 = 123;
pub const ERROR_FILENAME_EXCED_RANGE: i32 = 206;
pub const ERROR_NO_DATA: i32 = 232;
pub const ERROR_DELETE_PENDING: i32 = 303;
pub const ERROR_NO_SUCH_DEVICE: i32 = 433;
pub const ERROR_DEVICE_NOT_CONNECTED: i32 = 1167;

const ERROR_INVALID_FUNCTION: i32 = 1;
const ERROR_NO_MORE_FILES: i32 = 18;
const ERROR_CRC: i32 = 23;
const ERROR_SECTOR_NOT_FOUND: i32 = 27;
const ERROR_READ_FAULT: i32 = 30;
const ERROR_NOT_SUPPORTED: i32 = 50;
const ERROR_INVALID_PARAMETER: i32 = 87;
const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
const ERROR_INVALID_LEVEL: i32 = 124;
const ERROR_IO_DEVICE: i32 = 1117;

const ACCESS_LIST_DIRECTORY: u32 = 0x1;
const ACCESS_READ_ATTRIBUTES: u32 = 0x80;
const ACCESS_WRITE_ATTRIBUTES: u32 = 0x100;
pub const ACCESS_DELETE: u32 = 0x1_0000;
const ACCESS_SYNCHRONIZE: u32 = 0x10_0000;
const ACCESS_READ_CONTROL: u32 = 0x2_0000;
const ACCESS_WRITE_DAC: u32 = 0x4_0000;
pub const GENERIC_WRITE: u32 = 0x4000_0000;
const GENERIC_READ: u32 = 0x8000_0000;

const REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;

const CLASS_BASIC: i32 = 0;
const CLASS_RENAME: i32 = 3;
const CLASS_DISPOSITION: i32 = 4;
const CLASS_ATTRIBUTE_TAG: i32 = 9;
const CLASS_ID_BOTH_DIRECTORY: i32 = 10;
const CLASS_ID_BOTH_DIRECTORY_RESTART: i32 = 11;
const CLASS_REMOTE_PROTOCOL: i32 = 13;
const CLASS_DISPOSITION_EX: i32 = 21;
const CLASS_RENAME_EX: i32 = 22;

const RENAME_REPLACE: u32 = 0x1;
const RENAME_POSIX: u32 = 0x2;
const RENAME_IGNORE_READONLY: u32 = 0x40;

const DISPOSITION_DELETE: u32 = 0x1;
const DISPOSITION_POSIX: u32 = 0x2;
const DISPOSITION_IGNORE_READONLY: u32 = 0x10;

const ACCESS_LIST_ONLY: u32 = 0x4;

const ENTRY_HEADER: usize = 104;
const REMOTE_PROTOCOL_INFO_SIZE: usize = 116;
const DIRECTORY_BUFFER_BYTES: usize = 64 * 1024;

#[repr(C)]
#[derive(Default)]
struct ByHandleFileInformation {
    attributes: u32,
    creation_time: [u32; 2],
    access_time: [u32; 2],
    write_time: [u32; 2],
    volume_serial: u32,
    size_high: u32,
    size_low: u32,
    links: u32,
    index_high: u32,
    index_low: u32,
}

#[repr(C)]
#[derive(Default)]
struct BasicInfo {
    creation_time: i64,
    access_time: i64,
    write_time: i64,
    change_time: i64,
    attributes: u32,
}

#[repr(C)]
#[derive(Default)]
struct SystemTimeOfDay {
    boot_time: i64,
    current_time: i64,
    time_zone_bias: i64,
    time_zone_id: u32,
    reserved: u32,
    boot_time_bias: u64,
    sleep_time_bias: u64,
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn GetKernelObjectSecurity(
        object: Handle,
        parts: u32,
        descriptor: *mut c_void,
        size: u32,
        needed: *mut u32,
    ) -> i32;
    fn SetKernelObjectSecurity(object: Handle, parts: u32, descriptor: *const c_void) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetFileInformationByHandle(file: Handle, info: *mut ByHandleFileInformation) -> i32;
    fn GetFileInformationByHandleEx(
        file: Handle,
        class: i32,
        buffer: *mut c_void,
        size: u32,
    ) -> i32;
    fn SetFileInformationByHandle(
        file: Handle,
        class: i32,
        buffer: *const c_void,
        size: u32,
    ) -> i32;
    fn GetVolumeInformationByHandleW(
        file: Handle,
        name: *mut u16,
        name_size: u32,
        serial: *mut u32,
        longest_component: *mut u32,
        flags: *mut u32,
        file_system: *mut u16,
        file_system_size: u32,
    ) -> i32;
    fn GetFinalPathNameByHandleW(file: Handle, path: *mut u16, capacity: u32, flags: u32) -> u32;
    fn GetFileAttributesW(path: *const u16) -> u32;
    fn FileTimeToSystemTime(time: *const i64, calendar: *mut [u16; 8]) -> i32;
    fn SystemTimeToFileTime(calendar: *const [u16; 8], time: *mut i64) -> i32;
    fn SystemTimeToTzSpecificLocalTime(
        zone: *const c_void,
        universal: *const [u16; 8],
        local: *mut [u16; 8],
    ) -> i32;
    fn SetFileAttributesW(path: *const u16, attributes: u32) -> i32;
    fn GetStdHandle(which: u32) -> Handle;
    fn GetConsoleMode(console: Handle, mode: *mut u32) -> i32;
    fn SetConsoleMode(console: Handle, mode: u32) -> i32;
    fn WriteConsoleW(
        console: Handle,
        text: *const u16,
        length: u32,
        written: *mut u32,
        reserved: *mut c_void,
    ) -> i32;
    fn MultiByteToWideChar(
        code_page: u32,
        flags: u32,
        input: *const u8,
        input_length: i32,
        output: *mut u16,
        output_capacity: i32,
    ) -> i32;
    fn WideCharToMultiByte(
        code_page: u32,
        flags: u32,
        input: *const u16,
        input_length: i32,
        output: *mut u8,
        output_capacity: i32,
        substitute: *const u8,
        was_substituted: *mut i32,
    ) -> i32;
    fn SetErrorMode(mode: u32) -> u32;
    fn LoadLibraryExW(name: *const u16, reserved: *mut c_void, flags: u32) -> Handle;
    fn GetProcAddress(library: Handle, name: *const u8) -> *const c_void;
    fn GetCurrentProcess() -> Handle;
    fn TerminateProcess(process: Handle, code: u32) -> i32;
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlUpcaseUnicodeChar(unit: u16) -> u16;
    fn NtQuerySystemInformation(
        class: i32,
        buffer: *mut c_void,
        size: u32,
        returned: *mut u32,
    ) -> i32;
}

#[link(name = "bcrypt")]
unsafe extern "system" {
    fn BCryptGenRandom(algorithm: *mut c_void, buffer: *mut u8, size: u32, flags: u32) -> i32;
}

fn checked(result: i32) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn handle_of(file: &File) -> Handle {
    file.as_raw_handle()
}

fn is_unsupported(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(
            ERROR_INVALID_FUNCTION
                | ERROR_NOT_SUPPORTED
                | ERROR_INVALID_PARAMETER
                | ERROR_INVALID_LEVEL
        )
    )
}

pub fn verbatim(path: &Path) -> io::Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let wide: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    let starts_with = |prefix: &str| wide.iter().copied().take(4).eq(prefix.encode_utf16());

    if starts_with(r"\\?\") || starts_with(r"\\.\") {
        return Ok(absolute);
    }

    let is_share = wide.starts_with(&[b'\\' as u16, b'\\' as u16]);
    let (prefix, rest) = if is_share {
        (r"\\?\UNC\", &wide[2..])
    } else {
        (r"\\?\", &wide[..])
    };
    let mut extended: Vec<u16> = prefix.encode_utf16().collect();
    extended.extend_from_slice(rest);
    Ok(PathBuf::from(OsString::from_wide(&extended)))
}

fn wide_null(path: &Path) -> io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = verbatim(path)?.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }

    wide.push(0);
    Ok(wide)
}

fn is_directory(attributes: u32) -> bool {
    attributes & ATTRIBUTE_DIRECTORY != 0
}

fn is_link(attributes: u32) -> bool {
    attributes & ATTRIBUTE_REPARSE_POINT != 0
}

fn is_readonly(attributes: u32) -> bool {
    attributes & ATTRIBUTE_READONLY != 0
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileInfo {
    pub size: u64,
    pub write_time: i64,
    pub change_time: i64,
    pub file_id: u64,
    pub volume_serial: u32,
    pub attributes: u32,
    pub reparse_tag: u32,
    pub links: u32,
}

impl FileInfo {
    pub fn is_dir(&self) -> bool {
        is_directory(self.attributes)
    }

    pub fn is_reparse_point(&self) -> bool {
        is_link(self.attributes)
    }
}

fn join_halves(high: u32, low: u32) -> u64 {
    (high as u64) << 32 | low as u64
}

pub fn file_info(file: &File) -> io::Result<FileInfo> {
    let mut identity = ByHandleFileInformation::default();
    checked(unsafe { GetFileInformationByHandle(handle_of(file), &mut identity) })?;
    let basic = basic_info(file)?;

    let mut reparse_tag = 0;
    if is_link(identity.attributes) {
        let mut attribute_and_tag = [0u32; 2];
        checked(unsafe {
            GetFileInformationByHandleEx(
                handle_of(file),
                CLASS_ATTRIBUTE_TAG,
                attribute_and_tag.as_mut_ptr().cast(),
                size_of_val(&attribute_and_tag) as u32,
            )
        })?;
        reparse_tag = attribute_and_tag[1];
    }

    Ok(FileInfo {
        size: join_halves(identity.size_high, identity.size_low),
        write_time: basic.write_time,
        change_time: basic.change_time,
        file_id: join_halves(identity.index_high, identity.index_low),
        volume_serial: identity.volume_serial,
        attributes: identity.attributes,
        reparse_tag,
        links: identity.links,
    })
}

#[cfg(feature = "failpoints")]
fn identity_and_path(file: &File) -> io::Result<(u64, PathBuf)> {
    let mut identity = ByHandleFileInformation::default();
    checked(unsafe { GetFileInformationByHandle(handle_of(file), &mut identity) })?;
    let id = join_halves(identity.index_high, identity.index_low);
    Ok((id, path_of(file)?))
}

fn basic_info(file: &File) -> io::Result<BasicInfo> {
    let mut basic = BasicInfo::default();
    checked(unsafe {
        GetFileInformationByHandleEx(
            handle_of(file),
            CLASS_BASIC,
            (&raw mut basic).cast(),
            size_of::<BasicInfo>() as u32,
        )
    })?;
    Ok(basic)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: Vec<u8>,
    pub size: u64,
    pub write_time: i64,
    pub change_time: i64,
    pub file_id: u64,
    pub attributes: u32,
    pub reparse_tag: u32,
}

impl DirEntry {
    pub fn is_dir(&self) -> bool {
        is_directory(self.attributes)
    }

    pub fn is_reparse_point(&self) -> bool {
        is_link(self.attributes)
    }
}

pub struct DirBuffer {
    words: Vec<u64>,
}

impl Default for DirBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl DirBuffer {
    pub fn new() -> Self {
        Self {
            words: vec![0; DIRECTORY_BUFFER_BYTES / size_of::<u64>()],
        }
    }

    fn fill(&mut self, dir: &File, class: i32) -> io::Result<&[u8]> {
        let size = self.words.len() * size_of::<u64>();
        let buffer: *mut c_void = self.words.as_mut_ptr().cast();
        checked(unsafe {
            GetFileInformationByHandleEx(handle_of(dir), class, buffer, size as u32)
        })?;
        Ok(unsafe { std::slice::from_raw_parts(self.words.as_ptr().cast(), size) })
    }
}

pub fn show_path(path: &Path) -> String {
    let text = path.display().to_string();
    match text.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned(),
    }
}

pub fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    let drive_path = path
        .to_str()
        .and_then(|text| text.strip_prefix(r"\\?\"))
        .filter(|rest| rest.as_bytes().get(1) == Some(&b':'));

    match drive_path {
        Some(rest) => PathBuf::from(rest),
        None => path,
    }
}

pub fn is_unreadable_media(code: i32) -> bool {
    matches!(
        code,
        ERROR_CRC | ERROR_SECTOR_NOT_FOUND | ERROR_READ_FAULT | ERROR_IO_DEVICE
    )
}

pub fn retry_on<T>(
    codes: &[i32],
    patience: Duration,
    mut action: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    const LONGEST_PAUSE: Duration = Duration::from_millis(100);
    let started = Instant::now();
    let mut pause = Duration::from_millis(1);

    loop {
        match action() {
            Err(error)
                if error
                    .raw_os_error()
                    .is_some_and(|code| codes.contains(&code))
                    && started.elapsed() < patience =>
            {
                std::thread::sleep(pause);
                pause = (pause * 2).min(LONGEST_PAUSE);
            }
            finished => return finished,
        }
    }
}

pub fn resolve_root(path: &Path) -> io::Result<PathBuf> {
    let root = OpenOptions::new()
        .access_mode(ACCESS_READ_ATTRIBUTES | ACCESS_SYNCHRONIZE)
        .share_mode(SHARE_ALL)
        .custom_flags(FLAG_BACKUP_SEMANTICS)
        .open(verbatim(path)?)?;
    path_of(&root)
}

fn path_of(file: &File) -> io::Result<PathBuf> {
    let mut units = vec![0; 300];

    loop {
        let length = unsafe {
            GetFinalPathNameByHandleW(handle_of(file), units.as_mut_ptr(), units.len() as u32, 0)
        } as usize;
        if length == 0 {
            return Err(io::Error::last_os_error());
        }

        if length < units.len() {
            return Ok(PathBuf::from(OsString::from_wide(&units[..length])));
        }

        units.resize(length, 0);
    }
}

pub fn open_dir(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(ACCESS_LIST_DIRECTORY | ACCESS_READ_ATTRIBUTES | ACCESS_SYNCHRONIZE)
        .share_mode(SHARE_ALL)
        .custom_flags(FLAG_BACKUP_SEMANTICS | FLAG_OPEN_REPARSE_POINT)
        .open(verbatim(path)?)
}

pub fn list_dir(path: &Path, buffer: &mut DirBuffer) -> io::Result<Vec<DirEntry>> {
    let dir = open_dir(path)?;
    let mut entries = Vec::new();
    let mut class = CLASS_ID_BOTH_DIRECTORY_RESTART;

    loop {
        let is_first = class == CLASS_ID_BOTH_DIRECTORY_RESTART;
        match buffer.fill(&dir, class) {
            Ok(bytes) => parse_dir_entries(bytes, &mut entries),
            Err(error) if is_end_of_listing(&error, is_first) => return Ok(entries),
            Err(error) if is_first && is_unsupported(&error) => return list_dir_without_ids(path),
            Err(error) => return Err(error),
        }

        class = CLASS_ID_BOTH_DIRECTORY;
    }
}

fn is_end_of_listing(error: &io::Error, is_first: bool) -> bool {
    match error.raw_os_error() {
        Some(ERROR_NO_MORE_FILES) => true,
        Some(ERROR_FILE_NOT_FOUND) => is_first,
        _ => false,
    }
}

fn parse_dir_entries(bytes: &[u8], entries: &mut Vec<DirEntry>) {
    let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    let u64_at = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
    let mut start = 0;

    loop {
        let next = u32_at(start) as usize;
        let name_bytes = u32_at(start + 60) as usize;
        let name_start = start + ENTRY_HEADER;
        let name: Vec<u16> = bytes[name_start..name_start + name_bytes]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        let name = wpath::from_wide(&name);
        if name != b"." && name != b".." {
            let attributes = u32_at(start + 56);
            entries.push(DirEntry {
                name,
                size: u64_at(start + 40),
                write_time: u64_at(start + 24) as i64,
                change_time: u64_at(start + 32) as i64,
                file_id: u64_at(start + 96),
                attributes,
                reparse_tag: if is_link(attributes) {
                    u32_at(start + 64)
                } else {
                    0
                },
            });
        }

        if next == 0 {
            return;
        }

        start += next;
    }
}

fn list_dir_without_ids(path: &Path) -> io::Result<Vec<DirEntry>> {
    let mut entries = Vec::new();
    for item in std::fs::read_dir(verbatim(path)?)? {
        let item = item?;
        let metadata = item.metadata()?;
        let kind = metadata.file_type();
        let mut reparse_tag = 0;
        if is_link(metadata.file_attributes()) {
            let opened = open_for_info(&item.path());
            reparse_tag = match opened.and_then(|file| file_info(&file)) {
                Ok(info) => info.reparse_tag,
                Err(_) if kind.is_symlink_dir() || kind.is_symlink_file() => REPARSE_TAG_SYMLINK,
                Err(error) => return Err(error),
            };
        }

        let name: Vec<u16> = item.file_name().encode_wide().collect();
        entries.push(DirEntry {
            name: wpath::from_wide(&name),
            size: metadata.file_size(),
            write_time: metadata.last_write_time() as i64,
            change_time: 0,
            file_id: 0,
            attributes: metadata.file_attributes(),
            reparse_tag,
        });
    }

    Ok(entries)
}

pub fn open_for_info(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(ACCESS_READ_ATTRIBUTES | ACCESS_SYNCHRONIZE)
        .share_mode(SHARE_ALL)
        .custom_flags(FLAG_BACKUP_SEMANTICS | FLAG_OPEN_REPARSE_POINT)
        .open(verbatim(path)?)
}

pub fn open_for_move(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(
            ACCESS_DELETE | ACCESS_READ_ATTRIBUTES | ACCESS_WRITE_ATTRIBUTES | ACCESS_SYNCHRONIZE,
        )
        .share_mode(SHARE_ALL)
        .custom_flags(FLAG_BACKUP_SEMANTICS | FLAG_OPEN_REPARSE_POINT)
        .open(verbatim(path)?)
}

pub fn open_held(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(
            ACCESS_DELETE | ACCESS_READ_ATTRIBUTES | ACCESS_WRITE_ATTRIBUTES | ACCESS_SYNCHRONIZE,
        )
        .share_mode(SHARE_READ | SHARE_DELETE)
        .custom_flags(FLAG_OPEN_REPARSE_POINT)
        .open(verbatim(path)?)
}

pub fn create_held(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .access_mode(GENERIC_READ | GENERIC_WRITE | ACCESS_DELETE)
        .share_mode(SHARE_READ | SHARE_DELETE)
        .open(verbatim(path)?)
}

pub fn create_for_move(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .access_mode(GENERIC_READ | GENERIC_WRITE | ACCESS_DELETE)
        .share_mode(SHARE_ALL)
        .open(verbatim(path)?)
}

fn set_info(file: &File, class: i32, buffer: &[u64], size: usize) -> io::Result<()> {
    checked(unsafe {
        SetFileInformationByHandle(
            handle_of(file),
            class,
            buffer.as_ptr().cast(),
            size.max(24) as u32,
        )
    })
}

fn rename_buffer(flags: u32, target: &[u16]) -> (Vec<u64>, usize) {
    let name_bytes = target.len() * 2;
    let size = 20 + name_bytes + 2;
    let mut bytes = vec![0u8; size.max(24).next_multiple_of(8)];
    bytes[0..4].copy_from_slice(&flags.to_le_bytes());
    bytes[16..20].copy_from_slice(&(name_bytes as u32).to_le_bytes());
    for (slot, unit) in bytes[20..].as_chunks_mut::<2>().0.iter_mut().zip(target) {
        slot.copy_from_slice(&unit.to_le_bytes());
    }

    let words = bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|word| u64::from_le_bytes(*word))
        .collect();
    (words, size)
}

pub fn rename_open_file(file: &File, target: &Path, replace: bool) -> io::Result<()> {
    let mut wide = wide_null(target)?;
    wide.pop();
    rename_in_order(file, target, replace, |flags| {
        let (buffer, size) = rename_buffer(flags, &wide);
        set_info(file, CLASS_RENAME_EX, &buffer, size)
    })?;
    note(Deed::Rename, file);
    Ok(())
}

fn rename_in_order(
    file: &File,
    target: &Path,
    replace: bool,
    rename: impl FnMut(u32) -> io::Result<()>,
) -> io::Result<()> {
    let (flags, ignore_readonly) = if replace {
        (RENAME_POSIX | RENAME_REPLACE, RENAME_IGNORE_READONLY)
    } else {
        (RENAME_POSIX, 0)
    };

    let target_is_readonly = || replace && attributes(target).is_ok_and(is_readonly);

    first_supported(flags, ignore_readonly, target_is_readonly, rename)
        .unwrap_or_else(|| rename_open_file_legacy(file, target, replace))
}

fn first_supported(
    flags: u32,
    ignore_readonly: u32,
    is_blocked_by_readonly: impl FnOnce() -> bool,
    mut action: impl FnMut(u32) -> io::Result<()>,
) -> Option<io::Result<()>> {
    let mut attempt = |tried| match action(tried) {
        Err(error) if is_unsupported(&error) => None,
        finished => Some(finished),
    };

    attempt(flags | ignore_readonly).or_else(|| {
        if is_blocked_by_readonly() {
            return None;
        }

        attempt(flags)
    })
}

fn rename_open_file_legacy(file: &File, target: &Path, replace: bool) -> io::Result<()> {
    let mut wide = wide_null(target)?;
    wide.pop();
    let mut previous_attributes = None;
    if replace
        && let Ok(current) = attributes(target)
        && is_readonly(current)
    {
        set_attributes(target, current & !ATTRIBUTE_READONLY)?;
        previous_attributes = Some(current);
    }

    let (buffer, size) = rename_buffer(replace as u32, &wide);
    let renamed = set_info(file, CLASS_RENAME, &buffer, size);
    if let (Err(_), Some(previous)) = (&renamed, previous_attributes) {
        let _ = set_attributes(target, previous);
    }

    renamed
}

pub fn delete_open_file(file: &File) -> io::Result<()> {
    note(Deed::Delete, file);
    delete_in_order(file, |flags| {
        checked(unsafe {
            SetFileInformationByHandle(
                handle_of(file),
                CLASS_DISPOSITION_EX,
                (&raw const flags).cast(),
                size_of::<u32>() as u32,
            )
        })
    })
}

fn delete_in_order(file: &File, delete: impl FnMut(u32) -> io::Result<()>) -> io::Result<()> {
    let flags = DISPOSITION_DELETE | DISPOSITION_POSIX;
    let file_is_readonly = || basic_info(file).is_ok_and(|basic| is_readonly(basic.attributes));

    first_supported(flags, DISPOSITION_IGNORE_READONLY, file_is_readonly, delete)
        .unwrap_or_else(|| delete_open_file_legacy(file))
}

fn delete_open_file_legacy(file: &File) -> io::Result<()> {
    let basic = basic_info(file)?;
    let was_readonly = is_readonly(basic.attributes);
    if was_readonly {
        set_open_file_attributes(file, basic.attributes & !ATTRIBUTE_READONLY)?;
    }

    let delete = 1u8;
    let deleted = checked(unsafe {
        SetFileInformationByHandle(
            handle_of(file),
            CLASS_DISPOSITION,
            (&raw const delete).cast(),
            1,
        )
    });
    if deleted.is_err() && was_readonly {
        let _ = set_open_file_attributes(file, basic.attributes);
    }

    deleted
}

pub fn rename_path(source: &Path, target: &Path, replace: bool) -> io::Result<()> {
    rename_open_file(&open_for_move(source)?, target, replace)
}

pub fn delete_path(path: &Path) -> io::Result<()> {
    delete_open_file(&open_for_move(path)?)
}

pub fn flush_file(file: &File) -> io::Result<()> {
    file.sync_all()?;
    note(Deed::Flush, file);
    Ok(())
}

pub fn flush_dir(path: &Path) -> io::Result<()> {
    let folder = OpenOptions::new()
        .access_mode(GENERIC_WRITE)
        .share_mode(SHARE_ALL)
        .custom_flags(FLAG_BACKUP_SEMANTICS)
        .open(verbatim(path)?)?;

    match folder.sync_all() {
        Err(error) if is_unsupported(&error) => {}
        flushed => flushed?,
    }

    note(Deed::Flush, &folder);
    Ok(())
}

pub fn attributes(path: &Path) -> io::Result<u32> {
    let wide = wide_null(path)?;
    let attributes = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attributes == u32::MAX {
        Err(io::Error::last_os_error())
    } else {
        Ok(attributes)
    }
}

pub fn set_attributes(path: &Path, attributes: u32) -> io::Result<()> {
    let wide = wide_null(path)?;
    let settable = attributes & !(ATTRIBUTE_DIRECTORY | ATTRIBUTE_REPARSE_POINT);
    let value = if settable == 0 {
        ATTRIBUTE_NORMAL
    } else {
        settable
    };
    checked(unsafe { SetFileAttributesW(wide.as_ptr(), value) })
}

pub fn set_open_file_attributes(file: &File, attributes: u32) -> io::Result<()> {
    let basic = BasicInfo {
        attributes: if attributes == 0 {
            ATTRIBUTE_NORMAL
        } else {
            attributes
        },
        ..BasicInfo::default()
    };
    checked(unsafe {
        SetFileInformationByHandle(
            handle_of(file),
            CLASS_BASIC,
            (&raw const basic).cast(),
            size_of::<BasicInfo>() as u32,
        )
    })
}

fn open_for_access(path: &Path, access: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(access | ACCESS_SYNCHRONIZE)
        .share_mode(SHARE_ALL)
        .custom_flags(FLAG_BACKUP_SEMANTICS | FLAG_OPEN_REPARSE_POINT)
        .open(verbatim(path)?)
}

pub fn access_of(path: &Path) -> io::Result<Vec<u8>> {
    let file = open_for_access(path, ACCESS_READ_CONTROL)?;
    let mut words = vec![0u64; 64];
    loop {
        let mut needed = 0;
        let read = checked(unsafe {
            GetKernelObjectSecurity(
                handle_of(&file),
                ACCESS_LIST_ONLY,
                words.as_mut_ptr().cast(),
                size_of_val(&words[..]) as u32,
                &mut needed,
            )
        });
        let needed = needed as usize;
        match read {
            Err(error)
                if error.raw_os_error() == Some(ERROR_INSUFFICIENT_BUFFER)
                    && needed > size_of_val(&words[..]) =>
            {
                words.resize(needed.div_ceil(size_of::<u64>()), 0);
            }
            Err(error) => return Err(error),
            Ok(()) => return Ok(words.iter().flat_map(|word| word.to_le_bytes()).collect()),
        }
    }
}

pub fn set_access(path: &Path, descriptor: &[u8]) -> io::Result<()> {
    let file = open_for_access(path, ACCESS_READ_CONTROL | ACCESS_WRITE_DAC)?;
    let descriptor: Vec<u64> = descriptor
        .chunks(size_of::<u64>())
        .map(|chunk| {
            let mut word = [0; size_of::<u64>()];
            word[..chunk.len()].copy_from_slice(chunk);
            u64::from_le_bytes(word)
        })
        .collect();
    checked(unsafe {
        SetKernelObjectSecurity(
            handle_of(&file),
            ACCESS_LIST_ONLY,
            descriptor.as_ptr().cast(),
        )
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume {
    pub file_system: String,
    pub serial: u32,
    pub is_remote: bool,
}

impl Volume {
    pub fn tracks_change_time(&self) -> bool {
        !self.is_remote && matches!(self.file_system.as_str(), "NTFS" | "ReFS")
    }
}

pub fn volume_of(path: &Path) -> io::Result<Volume> {
    let file = open_for_info(path)?;
    let mut serial = 0;
    let mut name = [0u16; 64];
    checked(unsafe {
        GetVolumeInformationByHandleW(
            handle_of(&file),
            ptr::null_mut(),
            0,
            &mut serial,
            ptr::null_mut(),
            ptr::null_mut(),
            name.as_mut_ptr(),
            name.len() as u32,
        )
    })?;
    let length = name.iter().position(|&unit| unit == 0).unwrap_or(0);

    let mut protocol = [0u32; REMOTE_PROTOCOL_INFO_SIZE / 4];
    let is_remote = unsafe {
        GetFileInformationByHandleEx(
            handle_of(&file),
            CLASS_REMOTE_PROTOCOL,
            protocol.as_mut_ptr().cast(),
            size_of_val(&protocol) as u32,
        )
    } != 0;

    Ok(Volume {
        file_system: String::from_utf16_lossy(&name[..length]),
        serial,
        is_remote,
    })
}

pub fn boot_time() -> io::Result<i64> {
    const TIME_OF_DAY: i32 = 3;
    let mut time = SystemTimeOfDay::default();
    let status = unsafe {
        NtQuerySystemInformation(
            TIME_OF_DAY,
            (&raw mut time).cast(),
            size_of::<SystemTimeOfDay>() as u32,
            ptr::null_mut(),
        )
    };
    if status < 0 {
        return Err(io::Error::other(format!("NTSTATUS {status:#010x}")));
    }

    Ok(time.boot_time.wrapping_sub(time.boot_time_bias as i64))
}

pub fn local_offset_minutes(file_time: i64) -> io::Result<i16> {
    const UNITS_PER_MINUTE: i64 = 600_000_000;
    let mut universal = [0; 8];
    let mut local = [0; 8];
    let mut exact = 0;
    let mut shifted = 0;
    checked(unsafe { FileTimeToSystemTime(&file_time, &mut universal) })?;
    checked(unsafe { SystemTimeToTzSpecificLocalTime(ptr::null(), &universal, &mut local) })?;
    checked(unsafe { SystemTimeToFileTime(&universal, &mut exact) })?;
    checked(unsafe { SystemTimeToFileTime(&local, &mut shifted) })?;
    Ok(((shifted - exact) / UNITS_PER_MINUTE) as i16)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Output,
    Error,
}

fn console_handle(stream: Stream) -> Option<(Handle, u32)> {
    let which = match stream {
        Stream::Output => -11i32 as u32,
        Stream::Error => -12i32 as u32,
    };
    let mut mode = 0;
    let handle = unsafe { GetStdHandle(which) };
    let is_console = unsafe { GetConsoleMode(handle, &mut mode) } != 0;
    is_console.then_some((handle, mode))
}

pub fn is_console(stream: Stream) -> bool {
    console_handle(stream).is_some()
}

pub fn write_console(stream: Stream, text: &[u16]) -> io::Result<()> {
    const UNITS_PER_CALL: usize = 8 * 1024;
    let (handle, _) =
        console_handle(stream).ok_or_else(|| io::Error::from(io::ErrorKind::Unsupported))?;
    let mut rest = text;
    while !rest.is_empty() {
        let mut length = rest.len().min(UNITS_PER_CALL);
        let splits_pair = length < rest.len() && (0xD800..0xDC00).contains(&rest[length - 1]);
        if splits_pair {
            length -= 1;
        }

        let mut written = 0;
        checked(unsafe {
            WriteConsoleW(
                handle,
                rest.as_ptr(),
                length as u32,
                &mut written,
                ptr::null_mut(),
            )
        })?;
        if written == 0 {
            return Err(io::Error::from(io::ErrorKind::WriteZero));
        }

        rest = &rest[(written as usize).min(length)..];
    }

    Ok(())
}

pub fn enable_color(stream: Stream) -> bool {
    const VIRTUAL_TERMINAL: u32 = 0x4;
    match console_handle(stream) {
        Some((_, mode)) if mode & VIRTUAL_TERMINAL != 0 => true,
        Some((handle, mode)) => unsafe { SetConsoleMode(handle, mode | VIRTUAL_TERMINAL) != 0 },
        None => false,
    }
}

pub fn upcase(unit: u16) -> u16 {
    if unit < 0x80 {
        return (unit as u8).to_ascii_uppercase() as u16;
    }

    unsafe { RtlUpcaseUnicodeChar(unit) }
}

pub const CODE_PAGE_KOREAN: u32 = 949;

pub fn is_valid_in_code_page(code_page: u32, data: &[u8]) -> bool {
    const FAIL_ON_INVALID: u32 = 0x8;
    data.is_empty() || convert_to_wide(code_page, FAIL_ON_INVALID, data, &mut []).is_some()
}

pub fn decode_code_page(code_page: u32, data: &[u8]) -> Option<Vec<u16>> {
    if data.is_empty() {
        return Some(Vec::new());
    }

    let length = convert_to_wide(code_page, 0, data, &mut [])?;
    let mut units = vec![0; length];
    let written = convert_to_wide(code_page, 0, data, &mut units)?;
    units.truncate(written);
    Some(units)
}

fn convert_to_wide(code_page: u32, flags: u32, data: &[u8], output: &mut [u16]) -> Option<usize> {
    let input_length = i32::try_from(data.len()).ok()?;
    let output_capacity = i32::try_from(output.len()).ok()?;
    let output_start = if output.is_empty() {
        ptr::null_mut()
    } else {
        output.as_mut_ptr()
    };
    let written = unsafe {
        MultiByteToWideChar(
            code_page,
            flags,
            data.as_ptr(),
            input_length,
            output_start,
            output_capacity,
        )
    };

    usize::try_from(written).ok().filter(|&length| length > 0)
}

pub fn encode_code_page(code_page: u32, text: &str) -> Option<Vec<u8>> {
    const NO_SIMILAR_LETTERS: u32 = 0x400;
    const LONGEST_LETTER: usize = 2;
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.is_empty() {
        return Some(Vec::new());
    }

    let mut bytes = vec![0; units.len() * LONGEST_LETTER];
    let mut was_substituted = 0;
    let written = unsafe {
        WideCharToMultiByte(
            code_page,
            NO_SIMILAR_LETTERS,
            units.as_ptr(),
            i32::try_from(units.len()).ok()?,
            bytes.as_mut_ptr(),
            i32::try_from(bytes.len()).ok()?,
            ptr::null(),
            &mut was_substituted,
        )
    };
    if written <= 0 || was_substituted != 0 {
        return None;
    }

    bytes.truncate(written as usize);
    Some(bytes)
}

pub fn without_error_windows<T>(action: impl FnOnce() -> T) -> T {
    const FAIL_CRITICAL_ERRORS: u32 = 0x1;
    const NO_CRASH_WINDOW: u32 = 0x2;
    let before = unsafe { SetErrorMode(FAIL_CRITICAL_ERRORS | NO_CRASH_WINDOW) };
    let result = action();
    unsafe { SetErrorMode(before) };

    result
}

pub fn fill_random(buffer: &mut [u8]) -> io::Result<()> {
    const USE_SYSTEM_PREFERRED: u32 = 0x2;
    let status = unsafe {
        BCryptGenRandom(
            ptr::null_mut(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            USE_SYSTEM_PREFERRED,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::other(format!("NTSTATUS {status:#010x}")))
    }
}

pub fn terminate_self(code: u32) -> ! {
    unsafe { TerminateProcess(GetCurrentProcess(), code) };
    std::process::abort()
}

#[cfg(test)]
pub fn equal_ignoring_case(left: &[u16], right: &[u16]) -> bool {
    const EQUAL: i32 = 2;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CompareStringOrdinal(
            left: *const u16,
            left_length: i32,
            right: *const u16,
            right_length: i32,
            ignore_case: i32,
        ) -> i32;
    }

    let compared = unsafe {
        CompareStringOrdinal(
            left.as_ptr(),
            left.len() as i32,
            right.as_ptr(),
            right.len() as i32,
            1,
        )
    };
    compared == EQUAL
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("sm-win-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn verbatim_prefixes_every_kind_of_path() {
        let convert = |path: &str| {
            verbatim(Path::new(path))
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(convert(r"C:\a\b"), r"\\?\C:\a\b");
        assert_eq!(convert(r"C:/a/b"), r"\\?\C:\a\b");
        assert_eq!(convert(r"\\server\share\a"), r"\\?\UNC\server\share\a");
        assert_eq!(convert(r"\\?\C:\a\b."), r"\\?\C:\a\b.");
    }

    #[test]
    fn listing_matches_handle_information() {
        let temp = TempDir::new("list");
        fs::write(temp.0.join("가나다.txt"), b"12345").unwrap();
        fs::create_dir(temp.0.join("sub")).unwrap();
        for index in 0..1500 {
            fs::write(temp.0.join(format!("{index:0>80}")), b"").unwrap();
        }

        set_attributes(
            &temp.0.join("가나다.txt"),
            ATTRIBUTE_HIDDEN | ATTRIBUTE_READONLY,
        )
        .unwrap();

        let mut buffer = DirBuffer::new();
        let entries = list_dir(&temp.0, &mut buffer).unwrap();
        assert_eq!(entries.len(), 1502);
        let entry = entries
            .iter()
            .find(|entry| entry.name == "가나다.txt".as_bytes())
            .unwrap();
        let info = file_info(&open_for_info(&temp.0.join("가나다.txt")).unwrap()).unwrap();
        assert_eq!(entry.size, 5);
        assert_eq!(entry.size, info.size);
        assert_eq!(entry.write_time, info.write_time);
        assert_eq!(entry.change_time, info.change_time);
        assert_eq!(entry.file_id, info.file_id);
        assert_eq!(entry.attributes, info.attributes);
        assert_ne!(entry.change_time, 0);
        assert_eq!(info.links, 1);
        assert_eq!(entry.attributes & 3, 3);
        assert!(
            entries
                .iter()
                .any(|entry| entry.name == b"sub" && entry.is_dir())
        );

        let mut plain = list_dir_without_ids(&temp.0).unwrap();
        let mut entries = entries;
        plain.sort_by(|a, b| a.name.cmp(&b.name));
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        for (left, right) in plain.iter().zip(&entries) {
            assert_eq!(left.name, right.name);
            assert_eq!(left.size, right.size);
            assert_eq!(left.attributes, right.attributes);
        }

        assert_eq!(plain.len(), entries.len());
    }

    fn make_junction(link: &Path, target: &Path) {
        let created = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(created.status.success());
    }

    #[test]
    fn a_junction_as_the_root_resolves_to_the_folder_behind_it() {
        let temp = TempDir::new("root");
        let real = temp.0.join("진짜 폴더");
        let junction = temp.0.join("junction");
        fs::create_dir(&real).unwrap();
        fs::write(real.join("안의 파일"), b"x").unwrap();
        make_junction(&junction, &real);
        let names = |dir: &Path| -> Vec<Vec<u8>> {
            let entries = list_dir(dir, &mut DirBuffer::new()).unwrap();
            entries.into_iter().map(|entry| entry.name).collect()
        };
        assert!(names(&junction).is_empty());

        let resolved = resolve_root(&junction).unwrap();
        assert_eq!(resolved, resolve_root(&real).unwrap());
        assert!(resolved.to_str().unwrap().starts_with(r"\\?\"));
        assert!(resolved.ends_with("진짜 폴더"));
        assert_eq!(names(&resolved), ["안의 파일".as_bytes()]);
        assert_eq!(
            volume_of(&resolved).unwrap().serial,
            volume_of(&real).unwrap().serial
        );

        fs::remove_dir_all(&real).unwrap();
        assert!(resolve_root(&junction).is_err());
        fs::remove_dir(&junction).unwrap();
    }

    #[test]
    fn long_and_drive_roots_resolve_to_themselves() {
        let temp = TempDir::new("long-root");
        let mut deep = resolve_root(&temp.0).unwrap();
        for _ in 0..5 {
            deep.push("n".repeat(100));
        }

        fs::create_dir_all(&deep).unwrap();
        assert_eq!(resolve_root(&deep).unwrap(), deep);

        let drive: PathBuf = resolve_root(&temp.0)
            .unwrap()
            .components()
            .take(2)
            .collect();
        assert_eq!(resolve_root(&drive).unwrap(), drive);
    }

    #[test]
    fn hard_links_and_junctions_are_visible() {
        let temp = TempDir::new("links");
        let original = temp.0.join("a");
        fs::write(&original, b"x").unwrap();
        fs::hard_link(&original, temp.0.join("b")).unwrap();
        assert_eq!(
            file_info(&open_for_info(&original).unwrap()).unwrap().links,
            2
        );

        let junction = temp.0.join("j");
        fs::create_dir(temp.0.join("target")).unwrap();
        make_junction(&junction, &temp.0.join("target"));
        let entries = list_dir(&temp.0, &mut DirBuffer::new()).unwrap();
        let entry = entries.iter().find(|entry| entry.name == b"j").unwrap();
        assert!(entry.is_reparse_point());
        assert_eq!(entry.reparse_tag, 0xA000_0003);
        let info = file_info(&open_for_info(&junction).unwrap()).unwrap();
        assert_eq!(info.reparse_tag, 0xA000_0003);
        fs::remove_dir(&junction).unwrap();
    }

    type Rename = fn(&File, &Path, bool) -> io::Result<()>;
    type Delete = fn(&File) -> io::Result<()>;

    #[test]
    fn rename_and_delete_work_both_ways() {
        let ways: [(&str, Rename, Delete); 2] = [
            ("posix", rename_open_file, delete_open_file),
            ("legacy", rename_open_file_legacy, delete_open_file_legacy),
        ];
        for (label, rename, delete) in ways {
            let temp = TempDir::new(label);
            let source = temp.0.join("source");
            let target = temp.0.join("대상");
            fs::write(&source, b"new").unwrap();
            fs::write(&target, b"old").unwrap();
            set_attributes(&target, ATTRIBUTE_READONLY).unwrap();

            assert!(rename(&open_for_move(&source).unwrap(), &target, false).is_err());
            assert_eq!(fs::read(&target).unwrap(), b"old");
            rename(&open_for_move(&source).unwrap(), &target, true).unwrap();
            assert_eq!(fs::read(&target).unwrap(), b"new");
            assert!(!source.exists());

            set_attributes(&target, ATTRIBUTE_READONLY | ATTRIBUTE_HIDDEN).unwrap();
            delete(&open_for_move(&target).unwrap()).unwrap();
            assert!(!target.exists());
        }
    }

    #[test]
    fn readonly_files_give_way_without_the_newest_flags() {
        let temp = TempDir::new("before-1809");
        let source = temp.0.join("source");
        let target = temp.0.join("target");
        fs::write(&source, b"new").unwrap();
        fs::write(&target, b"old").unwrap();
        set_attributes(&target, ATTRIBUTE_READONLY).unwrap();

        let old_windows = |newest: u32| {
            move |flags: u32| {
                let code = if flags & newest != 0 {
                    ERROR_INVALID_PARAMETER
                } else {
                    ERROR_ACCESS_DENIED
                };
                Err(io::Error::from_raw_os_error(code))
            }
        };
        let file = open_for_move(&source).unwrap();
        rename_in_order(&file, &target, true, old_windows(RENAME_IGNORE_READONLY)).unwrap();
        drop(file);
        assert_eq!(fs::read(&target).unwrap(), b"new");

        set_attributes(&target, ATTRIBUTE_READONLY).unwrap();
        let file = open_for_move(&target).unwrap();
        delete_in_order(&file, old_windows(DISPOSITION_IGNORE_READONLY)).unwrap();
        drop(file);
        assert!(!target.exists());
    }

    #[test]
    fn writable_files_keep_the_posix_form_without_the_newest_flags() {
        let temp = TempDir::new("writable");
        let target = temp.0.join("target");
        fs::write(&target, b"old").unwrap();
        let file = open_for_move(&target).unwrap();
        let mut seen = Vec::new();
        delete_in_order(&file, |flags| {
            seen.push(flags);
            match flags & DISPOSITION_IGNORE_READONLY {
                0 => Ok(()),
                _ => Err(io::Error::from_raw_os_error(ERROR_INVALID_PARAMETER)),
            }
        })
        .unwrap();

        let posix = DISPOSITION_DELETE | DISPOSITION_POSIX;
        assert_eq!(seen, [posix | DISPOSITION_IGNORE_READONLY, posix]);
    }

    #[test]
    fn a_folder_that_lists_nothing_at_all_is_empty() {
        let ends = |code: i32, is_first: bool| {
            is_end_of_listing(&io::Error::from_raw_os_error(code), is_first)
        };
        assert!(ends(ERROR_FILE_NOT_FOUND, true));
        assert!(!ends(ERROR_FILE_NOT_FOUND, false));
        assert!(ends(ERROR_NO_MORE_FILES, true));
        assert!(ends(ERROR_NO_MORE_FILES, false));
        assert!(!ends(ERROR_ACCESS_DENIED, true));
    }

    #[test]
    fn posix_forms_are_supported_here() {
        let temp = TempDir::new("forms");
        let source = temp.0.join("source");
        fs::write(&source, b"x").unwrap();
        let reader = File::open(&source).unwrap();
        delete_path(&source).unwrap();
        fs::write(&source, b"y").unwrap();
        drop(reader);
        assert_eq!(fs::read(&source).unwrap(), b"y");
    }

    #[test]
    fn a_network_folder_that_cannot_be_flushed_is_no_error() {
        let folder = TempDir::new("flush-network");
        let local = folder.0.to_str().unwrap();
        let shared = PathBuf::from(local.replacen(":", "$", 1));
        let shared = Path::new(r"\\localhost").join(shared.to_str().unwrap());
        if attributes(&shared).is_err() {
            return;
        }

        flush_dir(&shared).unwrap();
        assert!(flush_dir(&shared.join("missing")).is_err());
    }

    #[test]
    fn a_held_file_cannot_be_written_by_others() {
        let temp = TempDir::new("held");
        let path = temp.0.join("a");
        fs::write(&path, b"1").unwrap();
        let held = open_held(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"1");
        let refused = OpenOptions::new().write(true).open(&path).unwrap_err();
        assert_eq!(refused.raw_os_error(), Some(ERROR_SHARING_VIOLATION));
        delete_open_file(&held).unwrap();
        drop(held);
        assert!(!path.exists());

        let mut made = create_held(&path).unwrap();
        made.write_all(b"2").unwrap();
        let refused = OpenOptions::new().write(true).open(&path).unwrap_err();
        assert_eq!(refused.raw_os_error(), Some(ERROR_SHARING_VIOLATION));
        rename_open_file(&made, &temp.0.join("b"), false).unwrap();
        assert_eq!(fs::read(temp.0.join("b")).unwrap(), b"2");
    }

    #[test]
    fn long_paths_work() {
        let temp = TempDir::new("long");
        let mut deep = verbatim(&temp.0).unwrap();
        for _ in 0..4 {
            deep.push("n".repeat(100));
        }

        fs::create_dir_all(&deep).unwrap();
        let mut file = create_for_move(&deep.join("a")).unwrap();
        file.write_all(b"1").unwrap();
        rename_open_file(&file, &deep.join("b"), false).unwrap();
        flush_file(&file).unwrap();
        drop(file);
        let entries = list_dir(&deep, &mut DirBuffer::new()).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(attributes(&deep.join("b")).unwrap() & ATTRIBUTE_READONLY, 0);
        delete_path(&deep.join("b")).unwrap();
        flush_dir(&deep).unwrap();
    }

    #[test]
    fn system_facts_are_plausible() {
        let volume = volume_of(&std::env::temp_dir()).unwrap();
        assert!(!volume.file_system.is_empty());
        assert!(!volume.is_remote);

        let first = boot_time().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(first, boot_time().unwrap());
        let since_1601 = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos() as i64 / 100
            + 116_444_736_000_000_000;
        assert!(first < since_1601 && first > since_1601 - 10_000_000 * 86_400 * 365);

        let offset = local_offset_minutes(since_1601).unwrap();
        assert!((-12 * 60..=14 * 60).contains(&offset), "{offset}");

        let mut random = [0u8; 16];
        fill_random(&mut random).unwrap();
        assert_ne!(random, [0; 16]);
    }
}
