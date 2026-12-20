use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::codec::sha256::Sha256;
use crate::error::{Error, ErrorKind, Result, describe_io};
use crate::win::http::{self, Address, Request};
use crate::win::{self, ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};

const LATEST_RELEASE: &str = "https://api.github.com/repos/yuk7392/SourceManager/releases/latest";
const RELEASE_FILE: &str = "sm.exe";
const USER_AGENT: &str = concat!("sm/", env!("CARGO_PKG_VERSION"));
const MIB: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Version {
    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("the package version has three numbers")
    }

    pub fn parse(text: &str) -> Option<Self> {
        let mut numbers = text.split('.').map(|part| {
            let is_number = !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
            is_number.then(|| part.parse().ok()).flatten()
        });
        let version = Self {
            major: numbers.next()??,
            minor: numbers.next()??,
            patch: numbers.next()??,
        };

        numbers.next().is_none().then_some(version)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub current: Version,
    pub latest: Option<Version>,
}

impl Check {
    pub fn newer(&self) -> Option<Version> {
        self.latest.filter(|latest| *latest > self.current)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    NothingNewer(Check),
    Updated {
        from: Version,
        to: Version,
        old_file: Option<PathBuf>,
    },
}

pub fn check() -> Result<Check> {
    let setup = Setup::in_use();
    let release = fetch_latest(&setup)?;

    Ok(setup.compare(release.as_ref()))
}

pub fn update(progress: &mut dyn FnMut(u64, u64)) -> Result<Outcome> {
    let program = std::env::current_exe()
        .map_err(|error| failed_io("실행 중인 프로그램의 위치를 알 수 없습니다", &error))?;

    update_program(&Setup::in_use(), &program, progress)
}

struct Limits {
    silence: Duration,
    total: Duration,
    size: u64,
}

struct Setup {
    latest_release: String,
    plain_http: bool,
    hard_links: bool,
    current: Version,
    reply: Limits,
    file: Limits,
    first_run: Duration,
}

impl Setup {
    #[cfg(not(feature = "failpoints"))]
    fn in_use() -> Self {
        Self::shipped()
    }

    #[cfg(feature = "failpoints")]
    fn in_use() -> Self {
        match std::env::var("SM_UPDATE_ADDRESS") {
            Ok(address) => Self {
                latest_release: address,
                plain_http: true,
                ..Self::shipped()
            },
            Err(_) => Self::shipped(),
        }
    }

    fn shipped() -> Self {
        Self {
            latest_release: LATEST_RELEASE.to_string(),
            plain_http: false,
            hard_links: true,
            current: Version::current(),
            reply: Limits {
                silence: Duration::from_secs(20),
                total: Duration::from_secs(60),
                size: 4 * MIB,
            },
            file: Limits {
                silence: Duration::from_secs(30),
                total: Duration::from_secs(30 * 60),
                size: 64 * MIB,
            },
            first_run: Duration::from_secs(20),
        }
    }

    fn compare(&self, release: Option<&Release>) -> Check {
        Check {
            current: self.current,
            latest: release.map(|release| release.version),
        }
    }
}

fn update_program(
    setup: &Setup,
    program: &Path,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Outcome> {
    let target = Target::locate(program)?;
    let lock = target.lock();
    if lock.is_ok() {
        target.bring_back(program)?;
        target.remove_leftovers();
    }

    reached("prepared");
    let release = fetch_latest(setup)?;
    let comparison = setup.compare(release.as_ref());
    let (Some(to), Some(release)) = (comparison.newer(), release) else {
        return Ok(Outcome::NothingNewer(comparison));
    };

    let _lock = lock.map_err(|error| target.lock_failure(to, &error))?;
    let asset = release.asset(setup.file.size)?;
    let new_file = Scratch::new(target.sibling("new", "tmp"));
    download(setup, &asset, &new_file.path, progress)?;
    reached("downloaded");

    let held = verify(&asset, &new_file.path)?;
    reached("verified");

    check_first_run(&new_file.path, to, setup.first_run)?;
    reached("tried");

    let old_file = target.replace_with(&new_file.path, setup.hard_links)?;
    drop(held);
    reached("replaced");

    Ok(Outcome::Updated {
        from: setup.current,
        to,
        old_file: win::delete_path(&old_file).is_err().then_some(old_file),
    })
}

#[cfg(not(test))]
fn reached(_stage: &str) {}

#[cfg(test)]
use tests::reached;

fn with_old_program(kind: ErrorKind, reason: impl fmt::Display) -> Error {
    Error::new(kind, format!("{reason}. 쓰던 프로그램은 그대로입니다."))
}

fn unchanged(reason: impl fmt::Display) -> Error {
    with_old_program(ErrorKind::Stopped, reason)
}

fn failed_io(what: &str, error: &io::Error) -> Error {
    with_old_program(ErrorKind::Io, format!("{what}: {}", describe_io(error)))
}

const HELD_FILE_PATIENCE: Duration = Duration::from_secs(2);
const VANISHING_LOCK_PATIENCE: Duration = Duration::from_millis(300);

fn while_held<T>(codes: &[i32], action: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    win::retry_on(codes, HELD_FILE_PATIENCE, action)
}

struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = while_held(
            &[ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION],
            || match fs::remove_file(&self.path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                result => result,
            },
        );
    }
}

const MARK_DIGITS: usize = 16;

struct Target {
    path: PathBuf,
    folder: PathBuf,
    name: Vec<u16>,
}

impl Target {
    fn locate(program: &Path) -> Result<Self> {
        let is_link = fs::symlink_metadata(program).is_ok_and(|data| data.is_symlink());
        let program = if is_link {
            fs::canonicalize(program).map(win::without_verbatim_prefix)
        } else {
            std::path::absolute(program)
        }
        .map_err(|error| failed_io("프로그램 파일을 찾을 수 없습니다", &error))?;

        let (Some(folder), Some(name)) = (program.parent(), program.file_name()) else {
            return Err(unchanged("프로그램 파일의 위치를 알 수 없습니다"));
        };

        let name: Vec<u16> = name.encode_wide().collect();
        let name = match unmarked(&name, "old", "exe") {
            Some(original) => original.to_vec(),
            None => name,
        };

        Ok(Self {
            path: folder.join(OsString::from_wide(&name)),
            folder: folder.to_path_buf(),
            name,
        })
    }

    fn sibling(&self, mark: &str, extension: &str) -> PathBuf {
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos() as u32);
        let mut name = OsString::from_wide(&self.name);
        name.push(format!(
            ".{mark}-{:08x}{time:08x}.{extension}",
            std::process::id()
        ));

        self.folder.join(name)
    }

    fn lock(&self) -> io::Result<File> {
        let mut name = OsString::from_wide(&self.name);
        name.push(".update-lock");

        let path = self.folder.join(name);

        win::retry_on(&[ERROR_ACCESS_DENIED], VANISHING_LOCK_PATIENCE, || {
            OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .access_mode(win::GENERIC_WRITE | win::ACCESS_DELETE)
                .share_mode(0)
                .custom_flags(win::FLAG_DELETE_ON_CLOSE)
                .open(&path)
        })
    }

    fn lock_failure(&self, newer: Version, error: &io::Error) -> Error {
        match error.raw_os_error() {
            Some(ERROR_SHARING_VIOLATION) => {
                unchanged("다른 업데이트가 진행 중입니다. 끝난 뒤 다시 실행하세요")
            }
            Some(ERROR_ACCESS_DENIED) => unchanged(format!(
                "새 버전({newer})이 있지만 이 폴더에 쓸 권한이 없습니다: {}",
                win::show_path(&self.folder)
            )),
            _ => {
                let folder = win::show_path(&self.folder);
                failed_io(
                    &format!("새 버전({newer})이 있지만 이 폴더에 쓸 수 없습니다 ({folder})"),
                    error,
                )
            }
        }
    }

    fn bring_back(&self, program: &Path) -> Result<()> {
        if self.path.try_exists().unwrap_or(true) {
            return Ok(());
        }

        fs::rename(program, &self.path).map_err(|error| {
            failed_io(
                "끊긴 업데이트가 남긴 프로그램을 원래 이름으로 되돌리지 못했습니다",
                &error,
            )
        })
    }

    fn remove_leftovers(&self) {
        let Ok(entries) = fs::read_dir(&self.folder) else {
            return;
        };

        for entry in entries.flatten() {
            let name: Vec<u16> = entry.file_name().encode_wide().collect();
            let original = unmarked(&name, "old", "exe").or_else(|| unmarked(&name, "new", "tmp"));
            if original.is_some_and(|original| same_name(original, &self.name)) {
                let _ = win::delete_path(&entry.path());
            }
        }
    }

    fn replace_with(&self, new_file: &Path, hard_links: bool) -> Result<PathBuf> {
        if hard_links {
            let old_link = self.sibling("old", "exe");
            if fs::hard_link(&self.path, &old_link).is_ok() {
                reached("linked");
                let renamed = while_held(&[ERROR_SHARING_VIOLATION], || {
                    win::rename_path(new_file, &self.path, true)
                });
                if renamed.is_ok() {
                    return Ok(old_link);
                }

                let _ = win::delete_path(&old_link);
            }
        }

        self.replace_in_two_steps(new_file)
    }

    fn replace_in_two_steps(&self, new_file: &Path) -> Result<PathBuf> {
        let old_file = self.sibling("old", "exe");
        while_held(&[ERROR_SHARING_VIOLATION], || {
            fs::rename(&self.path, &old_file)
        })
        .map_err(|error| failed_io("프로그램 파일을 바꾸지 못했습니다", &error))?;
        reached("moved away");

        let renamed = while_held(&[ERROR_SHARING_VIOLATION], || {
            fs::rename(new_file, &self.path)
        });
        let Err(error) = renamed else {
            return Ok(old_file);
        };

        match while_held(&[ERROR_SHARING_VIOLATION], || {
            fs::rename(&old_file, &self.path)
        }) {
            Ok(()) => Err(failed_io("프로그램 파일을 바꾸지 못했습니다", &error)),
            Err(_) => Err(Error::stopped(format!(
                "프로그램 파일을 바꾸지 못했고 원래 이름으로 되돌리지도 못했습니다: {}. \
                 쓰던 프로그램은 이 파일입니다: {}",
                describe_io(&error),
                win::show_path(&old_file)
            ))),
        }
    }
}

fn unmarked<'a>(name: &'a [u16], mark: &str, extension: &str) -> Option<&'a [u16]> {
    let tail_length = mark.len() + extension.len() + MARK_DIGITS + 3;
    let (original, tail) = name.split_at_checked(name.len().checked_sub(tail_length)?)?;
    let tail = String::from_utf16(tail).ok()?;
    let digits = tail
        .strip_prefix('.')?
        .strip_prefix(mark)?
        .strip_prefix('-')?
        .strip_suffix(extension)?
        .strip_suffix('.')?;
    let is_mark = digits.len() == MARK_DIGITS && digits.bytes().all(|b| b.is_ascii_hexdigit());

    (is_mark && !original.is_empty()).then_some(original)
}

fn same_name(left: &[u16], right: &[u16]) -> bool {
    OsString::from_wide(left).eq_ignore_ascii_case(OsString::from_wide(right))
}

struct Asset {
    url: String,
    size: u64,
    digest: [u8; 32],
}

struct Release {
    version: Version,
    description: Json,
}

impl Release {
    fn read(reply: &[u8]) -> Result<Self> {
        let description = Json::parse(reply).ok_or_else(unreadable_reply)?;
        let tag = description
            .field("tag_name")
            .and_then(Json::text)
            .ok_or_else(unreadable_reply)?;
        let version = tag
            .strip_prefix('v')
            .and_then(Version::parse)
            .ok_or_else(|| unchanged(format!("최신 버전의 번호를 읽지 못했습니다: {tag}")))?;

        Ok(Self {
            version,
            description,
        })
    }

    fn asset(&self, size_limit: u64) -> Result<Asset> {
        let version = self.version;
        let assets = match self.description.field("assets") {
            Some(Json::Array(assets)) => assets.as_slice(),
            _ => &[],
        };
        let asset = assets
            .iter()
            .find(|asset| asset.field("name").and_then(Json::text) == Some(RELEASE_FILE))
            .ok_or_else(|| unchanged(format!("새 버전 {version}에 {RELEASE_FILE}가 없습니다")))?;

        let digest = asset
            .field("digest")
            .and_then(Json::text)
            .and_then(parse_digest)
            .ok_or_else(|| {
                unchanged(format!(
                    "새 버전 {version}의 파일이 온전한지 확인할 값을 GitHub가 알려 주지 않아 받지 않았습니다"
                ))
            })?;
        let (Some(url), Some(size)) = (
            asset.field("browser_download_url").and_then(Json::text),
            asset.field("size").and_then(Json::number),
        ) else {
            return Err(unreadable_reply());
        };

        if size > size_limit {
            return Err(unchanged(format!(
                "새 버전 {version}의 파일이 너무 커서 받지 않았습니다 ({}MB, 한도 {}MB)",
                size.div_ceil(MIB),
                size_limit.div_ceil(MIB)
            )));
        }

        Ok(Asset {
            url: url.to_string(),
            size,
            digest,
        })
    }
}

fn parse_digest(text: &str) -> Option<[u8; 32]> {
    let digits = text.strip_prefix("sha256:")?.as_bytes();
    if digits.len() != 64 {
        return None;
    }

    let mut digest = [0; 32];
    for (byte, pair) in digest.iter_mut().zip(digits.as_chunks::<2>().0) {
        let high = char::from(pair[0]).to_digit(16)?;
        let low = char::from(pair[1]).to_digit(16)?;
        *byte = (high * 16 + low) as u8;
    }

    Some(digest)
}

fn fetch_latest(setup: &Setup) -> Result<Option<Release>> {
    let response = Response::open(&setup.latest_release, setup.plain_http, &setup.reply)?;
    match response.status {
        200 => {}
        404 => return Ok(None),
        status => return Err(refused_by_server(status)),
    }

    let mut reply = Vec::new();
    while let Some(part) = response.next_part()? {
        reply.extend_from_slice(&part);
        if reply.len() as u64 > setup.reply.size {
            return Err(unchanged("GitHub의 응답이 너무 깁니다"));
        }
    }

    Release::read(&reply).map(Some)
}

fn unreadable_reply() -> Error {
    unchanged("GitHub의 응답을 읽을 수 없습니다")
}

fn refused_by_server(status: u32) -> Error {
    let reason = match status {
        403 | 429 => {
            "업데이트 요청이 거절되었습니다. 한 시간쯤 뒤에 다시 실행하세요. \
             회사 인터넷이면 막혀 있을 수 있습니다"
        }
        300..400 => "서버가 안전하지 않은 주소로 넘기려 해 멈췄습니다",
        _ => "서버가 요청을 받아들이지 않았습니다",
    };

    with_old_program(ErrorKind::Io, reason)
}

fn download(
    setup: &Setup,
    asset: &Asset,
    path: &Path,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<()> {
    let write_failure = |error: io::Error| failed_io("새 프로그램을 저장하지 못했습니다", &error);
    progress(0, asset.size);
    let response = Response::open(&asset.url, setup.plain_http, &setup.file)?;
    if response.status != 200 {
        return Err(refused_by_server(response.status));
    }

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(write_failure)?;
    let mut received = 0;
    while let Some(part) = response.next_part()? {
        received += part.len() as u64;
        if received > asset.size {
            return Err(unchanged("받은 파일이 GitHub가 알려 준 크기보다 큽니다"));
        }

        file.write_all(&part).map_err(write_failure)?;
        win::note(win::Deed::Write, &file);
        progress(received, asset.size);
        reached("receiving");
    }

    if received < asset.size {
        return Err(unchanged("새 버전을 받다가 연결이 끊겼습니다"));
    }

    win::flush_file(&file).map_err(write_failure)
}

fn verify(asset: &Asset, path: &Path) -> Result<File> {
    let read_failure = |error: io::Error| failed_io("받은 파일을 다시 읽지 못했습니다", &error);
    let mut file = while_held(&[ERROR_SHARING_VIOLATION], || {
        OpenOptions::new()
            .read(true)
            .share_mode(win::SHARE_READ | win::SHARE_DELETE)
            .open(path)
    })
    .map_err(read_failure)?;

    let mut hash = Sha256::new();
    let mut buffer = vec![0; 256 * 1024];
    let mut size = 0;
    loop {
        let count = file.read(&mut buffer).map_err(read_failure)?;
        if count == 0 {
            break;
        }

        hash.update(&buffer[..count]);
        size += count as u64;
    }

    if size != asset.size || hash.finalize() != asset.digest {
        return Err(unchanged(
            "받은 파일이 GitHub에 올라온 파일과 달라 쓰지 않았습니다",
        ));
    }

    Ok(file)
}

fn check_first_run(program: &Path, expected: Version, limit: Duration) -> Result<()> {
    let reported = first_line_of_version(program, limit)
        .ok_or_else(|| unchanged("받은 프로그램이 이 PC에서 실행되지 않습니다"))?;
    let matches = reported
        .split_whitespace()
        .any(|word| Version::parse(word) == Some(expected));
    if !matches {
        return Err(unchanged(format!(
            "받은 프로그램이 알린 버전이 기대한 버전({expected})과 다릅니다"
        )));
    }

    Ok(())
}

fn first_line_of_version(program: &Path, limit: Duration) -> Option<String> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const LONGEST_REPLY: u64 = 4096;
    let program = win::verbatim(program).ok()?;
    let deadline = Instant::now() + limit;
    let mut child = win::without_error_windows(|| {
        while_held(&[ERROR_SHARING_VIOLATION], || {
            Command::new(&program)
                .arg("--version")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
        })
    })
    .ok()?;

    let (sender, receiver) = mpsc::channel();
    if let Some(output) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut reply = Vec::new();
            let _ = output.take(LONGEST_REPLY).read_to_end(&mut reply);
            let _ = sender.send(reply);
        });
    }

    let status = loop {
        if let Some(status) = child.try_wait().ok()? {
            break status;
        }

        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }

        std::thread::sleep(Duration::from_millis(5));
    };
    if !status.success() {
        return None;
    }

    let reply = receiver
        .recv_timeout(Duration::from_secs(1))
        .unwrap_or_default();
    let reply = String::from_utf8_lossy(&reply);

    Some(reply.lines().next().unwrap_or_default().to_string())
}

enum Arrival {
    Status(u32),
    Part(Vec<u8>),
    End,
}

struct Response {
    status: u32,
    arrivals: mpsc::Receiver<Result<Arrival>>,
    silence: Duration,
    deadline: Instant,
}

impl Response {
    fn open(url: &str, plain_http: bool, limits: &Limits) -> Result<Self> {
        const PARTS_IN_FLIGHT: usize = 8;
        let address = Address::parse(url)
            .filter(|address| address.secure || plain_http)
            .ok_or_else(|| {
                unchanged("GitHub가 알려 준 주소가 안전한 주소(https)가 아니라 받지 않았습니다")
            })?;

        let (sender, arrivals) = mpsc::sync_channel(PARTS_IN_FLIGHT);
        let silence = limits.silence;
        std::thread::spawn(move || {
            if let Err(error) = exchange(&address, silence, &sender) {
                let _ = sender.send(Err(network_failure(&error)));
            }
        });

        let mut response = Self {
            status: 0,
            arrivals,
            silence,
            deadline: Instant::now() + limits.total,
        };
        match response.next_arrival()? {
            Arrival::Status(status) => response.status = status,
            Arrival::Part(_) | Arrival::End => return Err(timed_out()),
        }

        Ok(response)
    }

    fn next_part(&self) -> Result<Option<Vec<u8>>> {
        match self.next_arrival()? {
            Arrival::Part(part) => Ok(Some(part)),
            Arrival::Status(_) | Arrival::End => Ok(None),
        }
    }

    fn next_arrival(&self) -> Result<Arrival> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(timed_out());
        }

        self.arrivals
            .recv_timeout(self.silence.min(remaining))
            .unwrap_or_else(|_| Err(timed_out()))
    }
}

fn exchange(
    address: &Address,
    silence: Duration,
    arrivals: &mpsc::SyncSender<Result<Arrival>>,
) -> io::Result<()> {
    let request = Request::send(address, USER_AGENT, silence)?;
    let mut arrival = Arrival::Status(request.status()?);
    loop {
        let is_end = matches!(arrival, Arrival::End);
        if arrivals.send(Ok(arrival)).is_err() || is_end {
            return Ok(());
        }

        let part = request.read()?;
        arrival = if part.is_empty() {
            Arrival::End
        } else {
            Arrival::Part(part)
        };
    }
}

fn timed_out() -> Error {
    network_failure(&io::Error::from_raw_os_error(http::ERROR_TIMEOUT))
}

fn network_failure(error: &io::Error) -> Error {
    let reason = match error.raw_os_error() {
        None => "Windows의 인터넷 연결 기능을 쓸 수 없어 업데이트하지 못했습니다",
        Some(http::ERROR_TIMEOUT) => "서버가 제때 응답하지 않았습니다",
        Some(http::ERROR_NAME_NOT_RESOLVED | http::ERROR_CANNOT_CONNECT) => {
            "서버에 연결하지 못했습니다. 인터넷 연결을 확인하세요"
        }
        Some(http::ERROR_CONNECTION_ERROR) => "서버와의 연결이 끊겼습니다",
        Some(http::ERROR_SECURE_FAILURE) => "서버의 보안 인증서를 확인하지 못해 멈췄습니다",
        Some(_) => "서버와 통신하지 못했습니다",
    };

    with_old_program(ErrorKind::Io, reason)
}

const DEEPEST_JSON: usize = 64;

#[derive(Debug, PartialEq)]
enum Json {
    Literal,
    Number(Option<u64>),
    Text(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    fn parse(input: &[u8]) -> Option<Self> {
        let mut reader = JsonReader {
            text: std::str::from_utf8(input).ok()?,
            position: 0,
        };
        let value = reader.value(0)?;
        reader.skip_space();

        (reader.position == input.len()).then_some(value)
    }

    fn field(&self, wanted: &str) -> Option<&Json> {
        let Json::Object(fields) = self else {
            return None;
        };

        fields
            .iter()
            .find(|(name, _)| name == wanted)
            .map(|(_, value)| value)
    }

    fn text(&self) -> Option<&str> {
        match self {
            Json::Text(text) => Some(text),
            _ => None,
        }
    }

    fn number(&self) -> Option<u64> {
        match self {
            Json::Number(number) => *number,
            _ => None,
        }
    }
}

struct JsonReader<'a> {
    text: &'a str,
    position: usize,
}

impl JsonReader<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.position).copied()
    }

    fn take(&mut self, wanted: u8) -> bool {
        let found = self.peek() == Some(wanted);
        if found {
            self.position += 1;
        }

        found
    }

    fn skip_space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.position += 1;
        }
    }

    fn value(&mut self, depth: usize) -> Option<Json> {
        if depth > DEEPEST_JSON {
            return None;
        }

        self.skip_space();
        match self.peek()? {
            b'{' => self.object(depth),
            b'[' => self.array(depth),
            b'"' => self.string().map(Json::Text),
            b'-' | b'0'..=b'9' => self.number(),
            _ => self.literal(),
        }
    }

    fn object(&mut self, depth: usize) -> Option<Json> {
        let mut fields = Vec::new();
        self.position += 1;
        self.skip_space();
        if self.take(b'}') {
            return Some(Json::Object(fields));
        }

        loop {
            self.skip_space();
            let name = self.string()?;
            self.skip_space();
            if !self.take(b':') {
                return None;
            }

            fields.push((name, self.value(depth + 1)?));
            self.skip_space();
            if self.take(b'}') {
                return Some(Json::Object(fields));
            }

            if !self.take(b',') {
                return None;
            }
        }
    }

    fn array(&mut self, depth: usize) -> Option<Json> {
        let mut values = Vec::new();
        self.position += 1;
        self.skip_space();
        if self.take(b']') {
            return Some(Json::Array(values));
        }

        loop {
            values.push(self.value(depth + 1)?);
            self.skip_space();
            if self.take(b']') {
                return Some(Json::Array(values));
            }

            if !self.take(b',') {
                return None;
            }
        }
    }

    fn literal(&mut self) -> Option<Json> {
        let rest = &self.text[self.position..];
        let word = ["true", "false", "null"]
            .into_iter()
            .find(|word| rest.starts_with(word))?;
        self.position += word.len();

        Some(Json::Literal)
    }

    fn digits(&mut self) -> Option<()> {
        let start = self.position;
        while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
            self.position += 1;
        }

        (self.position > start).then_some(())
    }

    fn number(&mut self) -> Option<Json> {
        let start = self.position;
        self.take(b'-');
        if !self.take(b'0') {
            self.digits()?;
        }

        if self.take(b'.') {
            self.digits()?;
        }

        if self.take(b'e') || self.take(b'E') {
            if !self.take(b'+') {
                self.take(b'-');
            }

            self.digits()?;
        }

        Some(Json::Number(self.text[start..self.position].parse().ok()))
    }

    fn string(&mut self) -> Option<String> {
        if !self.take(b'"') {
            return None;
        }

        let mut text = String::new();
        loop {
            let start = self.position;
            while !matches!(self.peek()?, b'"' | b'\\' | 0..=0x1f) {
                self.position += 1;
            }

            text.push_str(&self.text[start..self.position]);
            if self.take(b'"') {
                return Some(text);
            }

            if !self.take(b'\\') {
                return None;
            }

            text.push(self.escaped()?);
        }
    }

    fn escaped(&mut self) -> Option<char> {
        let kind = self.peek()?;
        self.position += 1;
        match kind {
            b'"' | b'\\' | b'/' => Some(char::from(kind)),
            b'b' => Some('\u{8}'),
            b'f' => Some('\u{c}'),
            b'n' => Some('\n'),
            b'r' => Some('\r'),
            b't' => Some('\t'),
            b'u' => self.escaped_code(),
            _ => None,
        }
    }

    fn escaped_code(&mut self) -> Option<char> {
        let first = self.four_digits()?;
        let after_first = self.position;
        if (0xd800..0xdc00).contains(&first) && self.take(b'\\') && self.take(b'u') {
            let second = self.four_digits()?;
            if (0xdc00..0xe000).contains(&second) {
                return char::from_u32(0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00));
            }
        }

        self.position = after_first;
        Some(char::from_u32(first).unwrap_or(char::REPLACEMENT_CHARACTER))
    }

    fn four_digits(&mut self) -> Option<u32> {
        let mut code = 0;
        for _ in 0..4 {
            code = code * 16 + char::from(self.peek()?).to_digit(16)?;
            self.position += 1;
        }

        Some(code)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader};
    use std::net::{TcpListener, TcpStream};
    use std::process::Child;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};

    use super::*;
    use crate::codec::sha256::sha256;

    const STOP_STAGE: &str = "SM_UPDATE_TEST_STOP";
    const SERVER_URL: &str = "SM_UPDATE_TEST_SERVER";
    const TWO_STEPS: &str = "SM_UPDATE_TEST_TWO_STEPS";
    const STARTED: &str = "SM_UPDATE_TEST_STARTED";
    const CHILD_TEST: &str = "update::tests::child_process_updates_itself";
    const OLD_PROGRAM: &[u8] = b"the program in use";
    const SIMULTANEOUS: usize = 6;
    const REFUSED: &str = "업데이트 요청이 거절되었습니다. 한 시간쯤 뒤에 다시 실행하세요. \
                           회사 인터넷이면 막혀 있을 수 있습니다. 쓰던";

    pub(super) fn reached(stage: &str) {
        if std::env::var(STOP_STAGE).is_ok_and(|wanted| wanted == stage) {
            println!("\nSTOPPED");
            std::thread::sleep(Duration::from_secs(120));
        }
    }

    #[derive(Clone)]
    enum Reply {
        Body(u32, Vec<u8>),
        CutShort(Vec<u8>, usize),
        Endless,
        Silent,
        SlowHeader,
        SlowBody,
        Redirect(String),
    }

    struct Server {
        url: String,
        requests: Arc<Mutex<Vec<String>>>,
    }

    impl Server {
        fn start(replies: impl FnOnce(&str) -> HashMap<&'static str, Reply>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let replies = Arc::new(replies(&url));
            let requests = Arc::new(Mutex::new(Vec::new()));
            let seen = requests.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let (replies, seen) = (replies.clone(), seen.clone());
                    std::thread::spawn(move || {
                        let _ = answer(stream.unwrap(), &replies, &seen);
                    });
                }
            });

            Self { url, requests }
        }

        fn offering(version: &str, program: Vec<u8>) -> Self {
            let description = describe(version, &program);
            Self::with_file(description, Reply::Body(200, program))
        }

        fn with_file(description: Description, file: Reply) -> Self {
            Self::start(|url| {
                HashMap::from([
                    ("/latest", Reply::Body(200, description.json(url))),
                    ("/file", Reply::Redirect(format!("{url}/stored"))),
                    ("/stored", file),
                ])
            })
        }

        fn replying(reply: Reply) -> Self {
            Self::start(|_| HashMap::from([("/latest", reply)]))
        }

        fn file_requests(&self) -> usize {
            let requests = self.requests.lock().unwrap();
            requests
                .iter()
                .filter(|request| !request.starts_with("GET /latest "))
                .count()
        }
    }

    fn answer(
        mut stream: TcpStream,
        replies: &HashMap<&'static str, Reply>,
        seen: &Mutex<Vec<String>>,
    ) -> io::Result<()> {
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut request = String::new();
        while !request.ends_with("\r\n\r\n") {
            if reader.read_line(&mut request)? == 0 {
                return Ok(());
            }
        }

        let path = request.split(' ').nth(1).unwrap().to_string();
        seen.lock().unwrap().push(request);
        let pause = || std::thread::sleep(Duration::from_millis(100));
        match replies[path.as_str()].clone() {
            Reply::Body(status, body) => {
                write!(
                    stream,
                    "HTTP/1.1 {status} Status\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )?;
                stream.write_all(&body)
            }
            Reply::CutShort(body, declared) => {
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {declared}\r\n\r\n"
                )?;
                stream.write_all(&body)
            }
            Reply::Endless => {
                write!(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")?;
                loop {
                    stream.write_all(&[7; 4096])?;
                }
            }
            Reply::Silent => {
                std::thread::sleep(Duration::from_secs(60));
                Ok(())
            }
            Reply::SlowHeader => {
                write!(stream, "HTTP/1.1 200 OK\r\nX-Slow: ")?;
                loop {
                    stream.write_all(b"x")?;
                    pause();
                }
            }
            Reply::SlowBody => {
                write!(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")?;
                loop {
                    stream.write_all(b"x")?;
                    pause();
                }
            }
            Reply::Redirect(location) => write!(
                stream,
                "HTTP/1.1 302 Found\r\nLocation: {location}\r\nSet-Cookie: kept=no\r\n\
                 Content-Length: 0\r\nConnection: close\r\n\r\n"
            ),
        }
    }

    struct Description {
        version: String,
        name: &'static str,
        size: u64,
        digest: Option<String>,
    }

    impl Description {
        fn json(&self, url: &str) -> Vec<u8> {
            let digest = match &self.digest {
                Some(digest) => format!("\"{digest}\""),
                None => "null".to_string(),
            };

            format!(
                r#"{{"tag_name":"v{}","draft":false,"body":"새 \"기능\"\r\n","assets":[
                {{"name":"notes.txt","size":1,"digest":null,"browser_download_url":"{url}/no"}},
                {{"name":"{}","size":{},"digest":{digest},"browser_download_url":"{url}/file"}}]}}"#,
                self.version, self.name, self.size
            )
            .into_bytes()
        }
    }

    fn describe(version: &str, program: &[u8]) -> Description {
        let digits: String = sha256(&[program])
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();

        Description {
            version: version.to_string(),
            name: RELEASE_FILE,
            size: program.len() as u64,
            digest: Some(format!("sha256:{digits}")),
        }
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            static COUNT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "sm-update 시험-{}-{}",
                std::process::id(),
                COUNT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir(&path).unwrap();

            Self(path)
        }

        fn with_program() -> (Self, PathBuf) {
            let folder = Self::new();
            let program = folder.0.join("sm.exe");
            fs::write(&program, OLD_PROGRAM).unwrap();

            (folder, program)
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(&self.0)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = while_held(&[ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION], || {
                fs::remove_dir_all(&self.0)
            });
        }
    }

    fn new_program(reply: &str) -> Vec<u8> {
        static COMPILED: OnceLock<Vec<u8>> = OnceLock::new();
        let compiled = COMPILED.get_or_init(|| {
            let folder = Folder::new();
            let source = folder.0.join("program.rs");
            let program = folder.0.join("program.exe");
            let code = r#"
                fn main() {
                    let bytes = std::fs::read(std::env::current_exe().unwrap()).unwrap();
                    let reply = bytes.rsplit(|byte| *byte == b'|').next().unwrap();
                    let reply = String::from_utf8(reply.to_vec()).unwrap();
                    assert_eq!(std::env::args().nth(1).as_deref(), Some("--version"));
                    match reply.as_str() {
                        "hang" => std::thread::sleep(std::time::Duration::from_secs(60)),
                        "fail" => std::process::exit(3),
                        _ => println!("{reply}"),
                    }
                }
            "#;
            fs::write(&source, code).unwrap();
            let status = Command::new("rustc")
                .args(["-O", "-C", "target-feature=+crt-static", "-o"])
                .arg(&program)
                .arg(&source)
                .status()
                .unwrap();
            assert!(status.success());

            fs::read(&program).unwrap()
        });

        [compiled, b"|".as_slice(), reply.as_bytes()].concat()
    }

    fn setup(server: &Server) -> Setup {
        Setup {
            latest_release: format!("{}/latest", server.url),
            plain_http: true,
            hard_links: true,
            current: version("0.1.0"),
            reply: Limits {
                silence: Duration::from_secs(5),
                total: Duration::from_secs(10),
                size: 64 * 1024,
            },
            file: Limits {
                silence: Duration::from_secs(5),
                total: Duration::from_secs(20),
                size: 16 * MIB,
            },
            first_run: Duration::from_secs(20),
        }
    }

    fn hurried(server: &Server) -> Setup {
        let mut setup = setup(server);
        for limits in [&mut setup.reply, &mut setup.file] {
            limits.silence = Duration::from_millis(700);
            limits.total = Duration::from_millis(1500);
        }

        setup
    }

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    fn run_update(setup: &Setup, program: &Path) -> Result<Outcome> {
        update_program(setup, program, &mut |_, _| {})
    }

    #[track_caller]
    fn assert_reads_well(error: &Error) {
        let message = &error.message;
        assert!(
            message.ends_with(". 쓰던 프로그램은 그대로입니다."),
            "{message}"
        );
        for unwanted in [
            "..",
            "HTTP ",
            "바이트",
            "오류 ",
            "os error",
            "exit code",
            "답",
        ] {
            let found = message.replace("응답", "").contains(unwanted);
            assert!(!found, "{message}");
        }
    }

    #[track_caller]
    fn assert_refused(setup: &Setup, expected: &str) {
        let (folder, program) = Folder::with_program();
        let started = Instant::now();
        let error = run_update(setup, &program).unwrap_err();
        assert!(error.message.contains(expected), "{}", error.message);
        assert_reads_well(&error);
        assert!(started.elapsed() < Duration::from_secs(8));
        assert_eq!(fs::read(&program).unwrap(), OLD_PROGRAM);
        assert_eq!(folder.names(), ["sm.exe"]);
    }

    #[test]
    fn versions_compare_as_numbers() {
        assert!(version("0.10.0") > version("0.9.0"));
        assert!(version("1.0.0") > version("0.99.99"));
        assert!(version("0.1.2") > version("0.1.1"));
        assert_eq!(version("12.34.56").to_string(), "12.34.56");
        for text in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "1.2.x",
            "1..3",
            "+1.2.3",
            "1.2.3-rc1",
            " 1.2.3",
            "1.2.99999999999999999999",
        ] {
            assert_eq!(Version::parse(text), None, "{text}");
        }
    }

    #[test]
    fn shipped_setup_reads_only_the_project_over_https() {
        let setup = Setup::shipped();
        let address = Address::parse(&setup.latest_release).unwrap();
        assert!(address.secure && !setup.plain_http && setup.hard_links);
        assert_eq!(address.host, "api.github.com");
        assert_eq!(address.port, 443);
        assert_eq!(address.path, "/repos/yuk7392/SourceManager/releases/latest");
        assert_eq!(setup.current.to_string(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn plain_http_addresses_are_refused_when_shipped() {
        let server = Server::replying(Reply::Body(404, Vec::new()));
        let mut setup = setup(&server);
        setup.plain_http = false;
        let error = fetch_latest(&setup).err().unwrap();
        assert!(error.message.contains("https"), "{}", error.message);
        assert_reads_well(&error);
        assert!(server.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn unusual_addresses_are_refused() {
        for url in [
            "ftp://host/",
            "https://host",
            "https:///path",
            "https://user@host/",
            "https://host:99999/",
            "https://host/a b",
            "https://host/\u{ac00}",
            "https://ho\0st/",
            "",
        ] {
            assert!(Address::parse(url).is_none(), "{url}");
        }
    }

    #[test]
    fn json_values_are_read() {
        let text = br#" {"a":[1,-2,3.5,1e3,18446744073709551616],"b":{"c":"\ud55c\uae00 \ud83d\ude00 \ud800 \n\/"},"d":null,"e":[],"f":{},"g":true} "#;
        let json = Json::parse(text).unwrap();
        assert_eq!(
            json.field("a"),
            Some(&Json::Array(vec![
                Json::Number(Some(1)),
                Json::Number(None),
                Json::Number(None),
                Json::Number(None),
                Json::Number(None),
            ]))
        );
        assert_eq!(
            json.field("b").and_then(|b| b.field("c")).unwrap().text(),
            Some("한글 😀 \u{fffd} \n/")
        );
        assert_eq!(json.field("d"), Some(&Json::Literal));
        assert_eq!(json.field("missing"), None);
    }

    #[test]
    fn broken_json_is_refused_without_panicking() {
        for text in [
            "",
            " ",
            "{",
            "[",
            "[1,]",
            "{\"a\"}",
            "{\"a\":}",
            "{\"a\":1,}",
            "{a:1}",
            "\"",
            "\"\\",
            "\"\\u12\"",
            "\"\\x\"",
            "\"\n\"",
            "01",
            "-",
            "1.",
            "1e",
            "nul",
            "[1] 2",
            "[1 2]",
            "]",
        ] {
            assert_eq!(Json::parse(text.as_bytes()), None, "{text}");
        }

        assert_eq!(Json::parse(b"\"\xff\""), None);
        assert_eq!(Json::parse(&b"[".repeat(1_000_000)), None);
        let nested = |depth: usize| [b"[".repeat(depth), b"]".repeat(depth)].concat();
        assert!(Json::parse(&nested(DEEPEST_JSON + 1)).is_some());
        assert!(Json::parse(&nested(DEEPEST_JSON + 2)).is_none());
    }

    #[test]
    fn every_cut_or_changed_reply_is_survived() {
        let reply = describe("0.2.0", b"program").json("https://host");
        assert!(Release::read(&reply).is_ok());
        for end in 0..reply.len() {
            assert!(Release::read(&reply[..end]).is_err());
        }

        for position in 0..reply.len() {
            for byte in [0, b'"', b'\\', b'{', b']', b'9', 0xff] {
                let mut changed = reply.clone();
                changed[position] = byte;
                if let Ok(release) = Release::read(&changed) {
                    let _ = release.asset(MIB);
                }
            }
        }
    }

    #[test]
    fn replaces_a_program_with_any_name_and_removes_the_old_one() {
        for hard_links in [true, false] {
            let program = new_program("sm 0.2.0");
            let server = Server::offering("0.2.0", program.clone());
            let folder = Folder::new();
            let target = folder.0.join("내 도구.v1.exe");
            fs::write(&target, OLD_PROGRAM).unwrap();
            let mut setup = setup(&server);
            setup.hard_links = hard_links;
            assert_eq!(
                run_update(&setup, &target).unwrap(),
                Outcome::Updated {
                    from: version("0.1.0"),
                    to: version("0.2.0"),
                    old_file: None,
                }
            );
            assert_eq!(fs::read(&target).unwrap(), program);
            assert_eq!(folder.names(), ["내 도구.v1.exe"]);
        }
    }

    #[test]
    fn progress_runs_from_nothing_to_the_whole_file() {
        let new = new_program("sm 0.2.0");
        let total = new.len() as u64;
        let server = Server::offering("0.2.0", new);
        let (_folder, program) = Folder::with_program();
        let mut seen = Vec::new();
        update_program(&setup(&server), &program, &mut |received, whole| {
            seen.push((received, whole));
        })
        .unwrap();
        assert_eq!(seen.first(), Some(&(0, total)));
        assert_eq!(seen.last(), Some(&(total, total)));
        assert!(seen.len() > 2 && seen.is_sorted_by(|before, after| before.0 < after.0));
    }

    #[test]
    fn requests_carry_only_the_user_agent() {
        let server = Server::offering("0.2.0", new_program("sm 0.2.0"));
        let (_folder, program) = Folder::with_program();
        run_update(&setup(&server), &program).unwrap();
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        for request in requests.iter() {
            let mut names: Vec<&str> = request
                .lines()
                .skip(1)
                .filter_map(|line| line.split_once(':').map(|(name, _)| name))
                .collect();
            names.sort();
            assert_eq!(names, ["Connection", "Host", "User-Agent"], "{request}");
            assert!(request.contains(&format!("User-Agent: {USER_AGENT}\r\n")));
        }
    }

    #[test]
    fn same_lower_or_missing_release_downloads_nothing() {
        for offered in ["0.1.0", "0.0.9"] {
            let server = Server::offering(offered, new_program("sm 9.9.9"));
            let (folder, program) = Folder::with_program();
            let expected = Check {
                current: version("0.1.0"),
                latest: Some(version(offered)),
            };
            assert_eq!(expected.newer(), None);
            assert_eq!(
                run_update(&setup(&server), &program).unwrap(),
                Outcome::NothingNewer(expected)
            );
            assert_eq!(server.file_requests(), 0);
            assert_eq!(folder.names(), ["sm.exe"]);
        }

        let server = Server::replying(Reply::Body(404, b"{}".to_vec()));
        let (_folder, program) = Folder::with_program();
        let outcome = run_update(&setup(&server), &program).unwrap();
        let Outcome::NothingNewer(check) = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(check.latest, None);
    }

    #[test]
    fn wrong_contents_are_refused() {
        let program = new_program("sm 0.2.0");
        let mut changed = program.clone();
        changed[1000] ^= 1;
        let server = Server::with_file(describe("0.2.0", &program), Reply::Body(200, changed));
        assert_refused(&setup(&server), "올라온 파일과 달라");

        let longer = [program.as_slice(), b"0"].concat();
        let server = Server::with_file(describe("0.2.0", &program), Reply::Body(200, longer));
        assert_refused(&setup(&server), "큽니다");

        let shorter = program[..program.len() - 1].to_vec();
        let server = Server::with_file(describe("0.2.0", &program), Reply::Body(200, shorter));
        assert_refused(&setup(&server), "끊겼습니다");
    }

    #[test]
    fn interrupted_and_failed_downloads_are_refused() {
        let program = new_program("sm 0.2.0");
        let half = program[..program.len() / 2].to_vec();
        let cases = [
            (Reply::CutShort(half, program.len()), "끊겼습니다"),
            (Reply::Body(404, Vec::new()), "받아들이지 않았습니다"),
            (Reply::Body(403, Vec::new()), REFUSED),
            (Reply::Body(500, Vec::new()), "받아들이지 않았습니다"),
            (Reply::Silent, "제때 응답하지 않았습니다"),
            (Reply::SlowHeader, "제때 응답하지 않았습니다"),
            (Reply::SlowBody, "제때 응답하지 않았습니다"),
            (Reply::Endless, "큽니다"),
        ];
        for (reply, expected) in cases {
            let server = Server::with_file(describe("0.2.0", &program), reply);
            assert_refused(&hurried(&server), expected);
        }
    }

    #[test]
    fn every_network_failure_reads_well() {
        let missing = network_failure(&io::Error::from(io::ErrorKind::Unsupported));
        assert_eq!(
            missing.message,
            "Windows의 인터넷 연결 기능을 쓸 수 없어 업데이트하지 못했습니다. \
             쓰던 프로그램은 그대로입니다."
        );
        for code in [0, 12002, 12007, 12029, 12030, 12152, 12175] {
            assert_reads_well(&network_failure(&io::Error::from_raw_os_error(code)));
        }

        for status in [204, 304, 400, 403, 404, 429, 500] {
            assert_reads_well(&refused_by_server(status));
        }
    }

    #[test]
    fn a_program_that_is_not_there_is_reported() {
        let server = Server::replying(Reply::Body(404, Vec::new()));
        let (folder, program) = Folder::with_program();
        fs::remove_file(&program).unwrap();
        let error = run_update(&setup(&server), &program).unwrap_err();
        assert!(error.message.contains("되돌리지 못했습니다"), "{error}");
        assert_reads_well(&error);
        assert!(folder.names().is_empty());
    }

    #[test]
    fn bad_release_replies_are_refused() {
        let cases = [
            (
                Reply::Body(200, b"{\"tag_name\":".to_vec()),
                "읽을 수 없습니다",
            ),
            (Reply::Body(200, b"{}".to_vec()), "읽을 수 없습니다"),
            (Reply::Body(200, vec![b' '; 100_000]), "너무 깁니다"),
            (Reply::Body(403, Vec::new()), REFUSED),
            (Reply::Body(429, Vec::new()), REFUSED),
            (
                Reply::Body(200, br#"{"tag_name":"v0.2.0-beta","assets":[]}"#.to_vec()),
                "최신 버전의 번호를 읽지 못했습니다: v0.2.0-beta. 쓰던",
            ),
            (
                Reply::Body(200, br#"{"tag_name":"0.2.0","assets":[]}"#.to_vec()),
                "최신 버전의 번호를 읽지 못했습니다: 0.2.0. 쓰던",
            ),
            (Reply::Body(503, Vec::new()), "받아들이지 않았습니다"),
            (Reply::Silent, "제때 응답하지 않았습니다"),
            (Reply::SlowHeader, "제때 응답하지 않았습니다"),
            (Reply::SlowBody, "제때 응답하지 않았습니다"),
        ];
        for (reply, expected) in cases {
            let server = Server::replying(reply);
            assert_refused(&hurried(&server), expected);
        }

        let mut unreachable = setup(&Server::replying(Reply::Silent));
        unreachable.latest_release = "http://127.0.0.1:1/latest".to_string();
        assert_refused(
            &unreachable,
            "서버에 연결하지 못했습니다. 인터넷 연결을 확인하세요. 쓰던",
        );
    }

    #[test]
    fn unusable_release_files_are_refused_before_downloading() {
        let program = new_program("sm 0.2.0");
        let mut without_digest = describe("0.2.0", &program);
        without_digest.digest = None;
        let mut short_digest = describe("0.2.0", &program);
        short_digest.digest = Some("sha256:12".to_string());
        let mut other_digest = describe("0.2.0", &program);
        other_digest.digest = Some(format!("sha512:{}", "0".repeat(64)));
        let mut too_large = describe("0.2.0", &program);
        too_large.size = 16 * MIB + 1;
        let mut other_name = describe("0.2.0", &program);
        other_name.name = "other.exe";
        for (description, expected) in [
            (without_digest, "확인할 값을"),
            (short_digest, "확인할 값을"),
            (other_digest, "확인할 값을"),
            (
                too_large,
                "새 버전 0.2.0의 파일이 너무 커서 받지 않았습니다 (17MB, 한도 16MB). 쓰던",
            ),
            (other_name, "sm.exe가 없습니다"),
        ] {
            let server = Server::with_file(description, Reply::Body(200, program.clone()));
            assert_refused(&setup(&server), expected);
            assert_eq!(server.file_requests(), 0);
        }
    }

    #[test]
    fn programs_that_do_not_run_as_expected_are_refused() {
        let cases = [
            (new_program("sm 0.3.0"), "알린 버전이"),
            (new_program("sm 0.2.01x"), "알린 버전이"),
            (new_program("fail"), "이 PC에서 실행되지 않습니다. 쓰던"),
            (new_program("hang"), "이 PC에서 실행되지 않습니다. 쓰던"),
            (
                b"not a program".to_vec(),
                "이 PC에서 실행되지 않습니다. 쓰던",
            ),
            (Vec::new(), "이 PC에서 실행되지 않습니다. 쓰던"),
        ];
        for (program, expected) in cases {
            let server = Server::offering("0.2.0", program);
            let mut setup = setup(&server);
            setup.first_run = Duration::from_secs(3);
            assert_refused(&setup, expected);
        }
    }

    #[test]
    fn a_folder_without_write_permission_is_reported() {
        let server = Server::offering("0.2.0", new_program("sm 0.2.0"));
        let (folder, program) = Folder::with_program();
        let change_permission = |arguments: &[&str]| {
            let output = Command::new("icacls")
                .arg(&folder.0)
                .args(arguments)
                .output()
                .unwrap();
            assert!(output.status.success());
        };
        change_permission(&["/deny", "*S-1-1-0:(WD,AD)"]);
        let result = run_update(&setup(&server), &program);
        change_permission(&["/remove:d", "*S-1-1-0"]);
        let error = result.unwrap_err();
        assert!(error.message.contains("쓸 권한이 없습니다"), "{error}");
        assert!(error.message.contains("0.2.0"), "{error}");
        assert_reads_well(&error);
        assert_eq!(server.file_requests(), 0);
        assert_eq!(fs::read(&program).unwrap(), OLD_PROGRAM);
        assert_eq!(folder.names(), ["sm.exe"]);
    }

    #[test]
    fn a_program_that_cannot_be_renamed_stays() {
        let server = Server::offering("0.2.0", new_program("sm 0.2.0"));
        let (folder, program) = Folder::with_program();
        let held = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&program)
            .unwrap();
        let error = run_update(&setup(&server), &program).unwrap_err();
        assert!(error.message.contains("바꾸지 못했습니다"), "{error}");
        assert_reads_well(&error);
        drop(held);
        assert_eq!(fs::read(&program).unwrap(), OLD_PROGRAM);
        assert_eq!(folder.names(), ["sm.exe"]);
    }

    #[test]
    fn a_failed_second_step_puts_the_program_back() {
        let (folder, program) = Folder::with_program();
        let target = Target::locate(&program).unwrap();
        let error = target
            .replace_with(&folder.0.join("missing"), false)
            .unwrap_err();
        assert_reads_well(&error);
        assert_eq!(fs::read(&program).unwrap(), OLD_PROGRAM);
        assert_eq!(folder.names(), ["sm.exe"]);
    }

    #[test]
    fn only_leftovers_of_this_program_are_removed() {
        let server = Server::replying(Reply::Body(404, Vec::new()));
        let (folder, program) = Folder::with_program();
        let kept = [
            "a.exe.old-0123456789abcdef.exe",
            "sm.exe.old-0123456789abcde.exe",
            "sm.exe.old-0123456789abcdeg.exe",
            "sm.exe.old.exe",
            "사진.old-0123456789abcdef.exe",
        ];
        let removed = [
            "SM.exe.old-0123456789abcdef.exe",
            "sm.exe.new-0123456789abcdef.tmp",
        ];
        for name in kept.iter().chain(&removed) {
            fs::write(folder.0.join(name), b"x").unwrap();
        }

        run_update(&setup(&server), &program).unwrap();
        let mut expected: Vec<&str> = kept.to_vec();
        expected.push("sm.exe");
        expected.sort();
        assert_eq!(folder.names(), expected);
    }

    #[test]
    fn child_process_updates_itself() {
        let Ok(url) = std::env::var(SERVER_URL) else {
            return;
        };

        if let Ok(folder) = std::env::var(STARTED) {
            let folder = PathBuf::from(folder);
            fs::write(folder.join(std::process::id().to_string()), b"").unwrap();
            while fs::read_dir(&folder).unwrap().count() < SIMULTANEOUS {
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        let mut setup = setup(&Server {
            url,
            requests: Arc::default(),
        });
        setup.hard_links = std::env::var(TWO_STEPS).is_err();
        match run_update(&setup, &std::env::current_exe().unwrap()) {
            Ok(outcome) => println!("\nRESULT {outcome:?}"),
            Err(error) => println!("\nRESULT {error}"),
        }
    }

    fn child_command(program: &Path, server: &Server, stage: &str, hard_links: bool) -> Command {
        let mut command = Command::new(program);
        command
            .args([CHILD_TEST, "--exact", "--nocapture"])
            .env(SERVER_URL, &server.url)
            .env(STOP_STAGE, stage)
            .stdout(Stdio::piped());
        if !hard_links {
            command.env(TWO_STEPS, "1");
        }

        command
    }

    fn start_child(program: &Path, server: &Server, stage: &str, hard_links: bool) -> Child {
        child_command(program, server, stage, hard_links)
            .spawn()
            .unwrap()
    }

    fn result_of(mut child: Child) -> String {
        let output = BufReader::new(child.stdout.take().unwrap());
        let result = output
            .lines()
            .map(|line| line.unwrap())
            .filter(|line| line.starts_with("RESULT "))
            .last();
        assert!(child.wait().unwrap().success());
        result.unwrap()
    }

    fn kill_at(program: &Path, server: &Server, stage: &str, hard_links: bool) {
        let mut child = start_child(program, server, stage, hard_links);
        let output = BufReader::new(child.stdout.take().unwrap());
        let stopped = output
            .lines()
            .map(|line| line.unwrap())
            .any(|line| line == "STOPPED");
        assert!(stopped, "{stage} was not reached");
        child.kill().unwrap();
        child.wait().unwrap();
    }

    fn folder_with_this_program() -> (Folder, PathBuf, Vec<u8>) {
        let folder = Folder::new();
        let program = folder.0.join("sm.exe");
        fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
        let contents = fs::read(&program).unwrap();

        (folder, program, contents)
    }

    fn watched<T>(program: &Path, action: impl FnOnce() -> T) -> (T, u64) {
        let done = AtomicBool::new(false);
        let missing = AtomicU64::new(0);
        let looks = AtomicU64::new(0);
        let result = std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    while !done.load(Ordering::Relaxed) {
                        let look = fs::symlink_metadata(program);
                        missing.fetch_add(
                            u64::from(
                                look.is_err_and(|error| error.kind() == io::ErrorKind::NotFound),
                            ),
                            Ordering::Relaxed,
                        );
                        looks.fetch_add(1, Ordering::Relaxed);
                    }
                });
            }

            while looks.load(Ordering::Relaxed) == 0 {
                std::thread::yield_now();
            }

            let result = action();
            done.store(true, Ordering::Relaxed);
            result
        });

        (result, missing.into_inner())
    }

    #[test]
    fn a_readonly_program_is_never_missing_while_it_is_replaced() {
        let (folder, program) = Folder::with_program();
        let target = Target::locate(&program).unwrap();
        for round in 0..20 {
            let new_file = folder.0.join("new");
            fs::write(&new_file, b"x").unwrap();
            win::set_attributes(&program, win::ATTRIBUTE_READONLY).unwrap();
            let (replaced, missing) = watched(&program, || target.replace_with(&new_file, true));
            fs::remove_file(replaced.unwrap()).unwrap();
            assert_eq!(missing, 0, "round {round}");
        }
    }

    #[test]
    fn a_running_program_is_replaced_without_ever_missing() {
        let new = new_program("sm 0.2.0");
        let server = Server::offering("0.2.0", new.clone());
        let (folder, program, old) = folder_with_this_program();
        let (result, missing) = watched(&program, || {
            result_of(start_child(&program, &server, "", true))
        });
        assert_eq!(missing, 0);
        assert!(result.contains("Updated"), "{result}");
        assert!(result.contains("old_file: Some"), "{result}");
        assert_eq!(fs::read(&program).unwrap(), new);
        let names = folder.names();
        assert_eq!(names.len(), 2, "{names:?}");
        assert_eq!(fs::read(folder.0.join(&names[1])).unwrap(), old);

        let latest = Server::offering("0.2.0", new);
        let mut setup = setup(&latest);
        setup.current = version("0.2.0");
        run_update(&setup, &program).unwrap();
        assert_eq!(folder.names(), ["sm.exe"]);
    }

    #[test]
    fn killing_at_every_stage_leaves_a_usable_program() {
        let new = new_program("sm 0.2.0");
        let server = Server::offering("0.2.0", new.clone());
        let both_ways = [
            "prepared",
            "receiving",
            "downloaded",
            "verified",
            "tried",
            "replaced",
        ];
        let stages = both_ways
            .iter()
            .flat_map(|stage| [(*stage, true), (*stage, false)])
            .chain([("linked", true), ("moved away", false)]);
        for (stage, hard_links) in stages {
            let (folder, program, old) = folder_with_this_program();
            kill_at(&program, &server, stage, hard_links);
            let old_file = folder
                .names()
                .into_iter()
                .find(|name| name.contains(".old-"))
                .map(|name| folder.0.join(name));
            match stage {
                "replaced" => assert_eq!(fs::read(&program).unwrap(), new),
                "moved away" => assert!(!program.exists()),
                _ => assert!(fs::read(&program).unwrap() == old, "{stage}"),
            }

            let usable = if stage == "moved away" {
                let old_file = old_file.unwrap();
                assert!(fs::read(&old_file).unwrap() == old);
                old_file
            } else {
                program.clone()
            };
            if stage != "replaced" {
                let result = result_of(start_child(&usable, &server, "", hard_links));
                assert!(result.contains("Updated"), "{stage}: {result}");
            }

            let mut later = setup(&server);
            later.current = version("0.2.0");
            run_update(&later, &program).unwrap();
            assert_eq!(fs::read(&program).unwrap(), new, "{stage}");
            assert_eq!(folder.names(), ["sm.exe"], "{stage}");
        }
    }

    #[test]
    fn simultaneous_updates_leave_one_whole_program() {
        let new = new_program("sm 0.2.0");
        let server = Server::offering("0.2.0", new.clone());
        for hard_links in [true, false] {
            let (folder, program, _) = folder_with_this_program();
            let started = Folder::new();
            let children: Vec<Child> = (0..SIMULTANEOUS)
                .map(|_| {
                    child_command(&program, &server, "", hard_links)
                        .env(STARTED, &started.0)
                        .spawn()
                        .unwrap()
                })
                .collect();
            let results: Vec<String> = children.into_iter().map(result_of).collect();
            assert!(results.iter().any(|result| result.contains("Updated")));
            for result in &results {
                let expected =
                    result.contains("Updated") || result.contains("다른 업데이트가 진행 중");
                assert!(expected, "{result}");
            }

            assert_eq!(fs::read(&program).unwrap(), new);
            let mut later = setup(&server);
            later.current = version("0.2.0");
            run_update(&later, &program).unwrap();
            assert_eq!(folder.names(), ["sm.exe"]);
        }
    }

    #[test]
    fn a_lock_file_on_its_way_out_is_waited_for() {
        let (folder, program) = Folder::with_program();
        let target = Target::locate(&program).unwrap();
        let open = |flags: u32| {
            OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .access_mode(win::GENERIC_WRITE | win::ACCESS_DELETE)
                .share_mode(win::SHARE_ALL)
                .custom_flags(flags)
                .open(folder.0.join("sm.exe.update-lock"))
                .unwrap()
        };
        let reader = open(0);
        drop(open(win::FLAG_DELETE_ON_CLOSE));
        let closing = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(reader);
        });
        let lock = target.lock();
        closing.join().unwrap();
        assert!(lock.is_ok(), "{lock:?}");
        drop(lock);
        assert_eq!(folder.names(), ["sm.exe"]);
    }

    #[test]
    fn a_readonly_program_is_replaced_and_its_old_file_removed() {
        for hard_links in [true, false] {
            let new = new_program("sm 0.2.0");
            let server = Server::offering("0.2.0", new.clone());
            let (folder, program) = Folder::with_program();
            win::set_attributes(&program, win::ATTRIBUTE_READONLY).unwrap();
            let mut setup = setup(&server);
            setup.hard_links = hard_links;
            let outcome = run_update(&setup, &program).unwrap();
            assert!(
                matches!(outcome, Outcome::Updated { old_file: None, .. }),
                "{hard_links} {outcome:?}"
            );
            assert_eq!(fs::read(&program).unwrap(), new);
            assert_eq!(folder.names(), ["sm.exe"]);

            let leftover = folder.0.join("sm.exe.old-0123456789abcdef.exe");
            fs::write(&leftover, b"x").unwrap();
            win::set_attributes(&leftover, win::ATTRIBUTE_READONLY).unwrap();
            setup.current = version("0.2.0");
            run_update(&setup, &program).unwrap();
            assert_eq!(folder.names(), ["sm.exe"]);
        }
    }

    #[test]
    fn a_program_deep_inside_long_folders_is_updated() {
        let new = new_program("sm 0.2.0");
        let server = Server::offering("0.2.0", new.clone());
        for length in [230, 238, 250, 259, 300] {
            let top = Folder::new();
            let mut folder = win::verbatim(&top.0).unwrap();
            let mut missing = length - win::show_path(&folder).encode_utf16().count() - 7;
            while missing > 0 {
                let part = missing.min(80);
                folder.push("n".repeat(part - 1));
                missing -= part;
            }

            fs::create_dir_all(&folder).unwrap();
            let program = PathBuf::from(win::show_path(&folder.join("sm.exe")));
            fs::write(&program, OLD_PROGRAM).unwrap();
            let outcome = run_update(&setup(&server), &program);
            assert!(outcome.is_ok(), "{length}: {outcome:?}");
            assert_eq!(fs::read(&program).unwrap(), new);
        }
    }

    #[test]
    fn a_checked_file_cannot_be_written_before_it_is_in_place() {
        let folder = Folder::new();
        let path = folder.0.join("new.tmp");
        fs::write(&path, b"checked").unwrap();
        let asset = Asset {
            url: String::new(),
            size: 7,
            digest: sha256(&[b"checked"]),
        };
        let open_to_write = || OpenOptions::new().write(true).open(&path);
        let checked = verify(&asset, &path).unwrap();
        let refused = open_to_write().unwrap_err();
        assert_eq!(refused.raw_os_error(), Some(ERROR_SHARING_VIOLATION));
        drop(checked);
        open_to_write().unwrap();
    }

    #[cfg(feature = "failpoints")]
    #[test]
    fn a_new_program_is_flushed_before_it_takes_the_place() {
        let server = Server::offering("0.2.0", new_program("sm 0.2.0"));
        let (_folder, program, _) = folder_with_this_program();
        let beside = Folder::new();
        let trace = beside.0.join("trace");
        let mut command = child_command(&program, &server, "", true);
        let result = result_of(command.env("SM_TRACE", &trace).spawn().unwrap());
        assert!(result.contains("Updated"), "{result}");
        let trace = fs::read_to_string(trace).unwrap();
        let deeds: Vec<Vec<&str>> = trace
            .lines()
            .map(|line| line.splitn(3, ' ').collect())
            .collect();
        let placing = deeds
            .iter()
            .position(|deed| deed[0] == "Rename" && deed[2].ends_with("\\sm.exe"))
            .unwrap();
        let mut history: Vec<&str> = deeds[..=placing]
            .iter()
            .filter(|deed| deed[1] == deeds[placing][1])
            .map(|deed| deed[0])
            .collect();
        history.dedup();
        assert_eq!(history, ["Write", "Flush", "Rename"]);
    }

    #[test]
    fn a_second_update_waits_for_nobody() {
        let server = Server::offering("0.2.0", new_program("sm 0.2.0"));
        let (_folder, program, _) = folder_with_this_program();
        let mut first = start_child(&program, &server, "verified", true);
        let mut output = BufReader::new(first.stdout.take().unwrap());
        let mut line = String::new();
        while line.trim_end() != "STOPPED" {
            line.clear();
            assert!(output.read_line(&mut line).unwrap() > 0);
        }

        let error = run_update(&setup(&server), &program).unwrap_err();
        first.kill().unwrap();
        first.wait().unwrap();
        assert!(error.message.contains("다른 업데이트가 진행 중"), "{error}");
        assert_reads_well(&error);
    }
}
