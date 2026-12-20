use std::ffi::{OsStr, c_void};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::ptr;
use std::time::Duration;

use super::{GetProcAddress, LoadLibraryExW, checked};

pub const ERROR_TIMEOUT: i32 = 12002;
pub const ERROR_NAME_NOT_RESOLVED: i32 = 12007;
pub const ERROR_CANNOT_CONNECT: i32 = 12029;
pub const ERROR_CONNECTION_ERROR: i32 = 12030;
pub const ERROR_SECURE_FAILURE: i32 = 12175;

pub struct Address {
    pub secure: bool,
    pub host: String,
    pub port: u16,
    pub path: String,
}

impl Address {
    pub fn parse(url: &str) -> Option<Self> {
        let (secure, rest) = match url.strip_prefix("https://") {
            Some(rest) => (true, rest),
            None => (false, url.strip_prefix("http://")?),
        };
        let path_start = rest.find('/')?;
        let (authority, path) = rest.split_at(path_start);
        let (host, port) = match authority.split_once(':') {
            Some((host, port)) => (host, port.parse().ok()?),
            None => (authority, if secure { 443 } else { 80 }),
        };
        let host_is_plain = !host.is_empty()
            && host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-');
        let path_is_plain = path.bytes().all(|byte| byte.is_ascii_graphic());

        (host_is_plain && path_is_plain).then(|| Self {
            secure,
            host: host.to_owned(),
            port,
            path: path.to_owned(),
        })
    }
}

fn wide(text: &str) -> Vec<u16> {
    OsStr::new(text).encode_wide().chain([0]).collect()
}

macro_rules! winhttp_functions {
    ($($field:ident = $name:literal ($($argument:ty),*) -> $result:ty;)*) => {
        #[derive(Clone, Copy)]
        struct WinHttp {
            $($field: unsafe extern "system" fn($($argument),*) -> $result,)*
        }

        impl WinHttp {
            fn load() -> Option<Self> {
                const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0800;
                let name = wide("winhttp.dll");
                let library = unsafe {
                    LoadLibraryExW(name.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32)
                };
                if library.is_null() {
                    return None;
                }

                Some(Self {
                    $($field: unsafe {
                        let address =
                            GetProcAddress(library, concat!($name, "\0").as_ptr());
                        if address.is_null() {
                            return None;
                        }

                        std::mem::transmute::<
                            *const c_void,
                            unsafe extern "system" fn($($argument),*) -> $result,
                        >(address)
                    },)*
                })
            }
        }
    };
}

type Internet = *mut c_void;

winhttp_functions! {
    open = "WinHttpOpen"(*const u16, u32, *const u16, *const u16, u32) -> Internet;
    set_timeouts = "WinHttpSetTimeouts"(Internet, i32, i32, i32, i32) -> i32;
    set_option = "WinHttpSetOption"(Internet, u32, *const u32, u32) -> i32;
    connect = "WinHttpConnect"(Internet, *const u16, u16, u32) -> Internet;
    open_request = "WinHttpOpenRequest"(
        Internet, *const u16, *const u16, *const u16, *const u16, *const *const u16, u32
    ) -> Internet;
    send_request = "WinHttpSendRequest"(
        Internet, *const u16, u32, *const c_void, u32, u32, usize
    ) -> i32;
    receive_response = "WinHttpReceiveResponse"(Internet, *mut c_void) -> i32;
    query_headers = "WinHttpQueryHeaders"(
        Internet, u32, *const u16, *mut u32, *mut u32, *mut u32
    ) -> i32;
    query_data_available = "WinHttpQueryDataAvailable"(Internet, *mut u32) -> i32;
    read_data = "WinHttpReadData"(Internet, *mut u8, u32, *mut u32) -> i32;
    close_handle = "WinHttpCloseHandle"(Internet) -> i32;
}

struct InternetHandle {
    raw: Internet,
    close: unsafe extern "system" fn(Internet) -> i32,
}

impl InternetHandle {
    fn new(winhttp: &WinHttp, raw: Internet) -> io::Result<Self> {
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }

        Ok(Self {
            raw,
            close: winhttp.close_handle,
        })
    }
}

impl Drop for InternetHandle {
    fn drop(&mut self) {
        unsafe { (self.close)(self.raw) };
    }
}

pub struct Request {
    request: InternetHandle,
    _connection: InternetHandle,
    _session: InternetHandle,
    winhttp: WinHttp,
}

impl Request {
    pub fn send(address: &Address, user_agent: &str, silence: Duration) -> io::Result<Self> {
        const ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
        const OPTION_DISABLE_FEATURE: u32 = 63;
        const OPTION_REDIRECT_POLICY: u32 = 88;
        const NEVER_FROM_HTTPS_TO_HTTP: u32 = 1;
        const DISABLE_COOKIES: u32 = 1;
        const FLAG_SECURE: u32 = 0x0080_0000;

        let winhttp = WinHttp::load().ok_or_else(|| io::Error::from(io::ErrorKind::Unsupported))?;

        let agent = wide(user_agent);
        let session = InternetHandle::new(&winhttp, unsafe {
            (winhttp.open)(
                agent.as_ptr(),
                ACCESS_TYPE_AUTOMATIC_PROXY,
                ptr::null(),
                ptr::null(),
                0,
            )
        })?;
        let silence = silence.as_millis() as i32;
        checked(unsafe {
            (winhttp.set_timeouts)(session.raw, silence, silence, silence, silence)
        })?;

        let host = wide(&address.host);
        let connection = InternetHandle::new(&winhttp, unsafe {
            (winhttp.connect)(session.raw, host.as_ptr(), address.port, 0)
        })?;
        let path = wide(&address.path);
        let flags = if address.secure { FLAG_SECURE } else { 0 };
        let request = InternetHandle::new(&winhttp, unsafe {
            (winhttp.open_request)(
                connection.raw,
                ptr::null(),
                path.as_ptr(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                flags,
            )
        })?;

        for (option, value) in [
            (OPTION_REDIRECT_POLICY, NEVER_FROM_HTTPS_TO_HTTP),
            (OPTION_DISABLE_FEATURE, DISABLE_COOKIES),
        ] {
            checked(unsafe { (winhttp.set_option)(request.raw, option, &value, 4) })?;
        }

        checked(unsafe {
            (winhttp.send_request)(request.raw, ptr::null(), 0, ptr::null(), 0, 0, 0)
        })?;
        checked(unsafe { (winhttp.receive_response)(request.raw, ptr::null_mut()) })?;

        Ok(Self {
            request,
            _connection: connection,
            _session: session,
            winhttp,
        })
    }

    pub fn status(&self) -> io::Result<u32> {
        const QUERY_STATUS_CODE_AS_NUMBER: u32 = 0x2000_0000 | 19;
        let mut status = 0;
        let mut status_size = 4;
        checked(unsafe {
            (self.winhttp.query_headers)(
                self.request.raw,
                QUERY_STATUS_CODE_AS_NUMBER,
                ptr::null(),
                &mut status,
                &mut status_size,
                ptr::null_mut(),
            )
        })?;

        Ok(status)
    }

    pub fn read(&self) -> io::Result<Vec<u8>> {
        const LONGEST_PART: u32 = 64 * 1024;
        let mut available = 0;
        checked(unsafe { (self.winhttp.query_data_available)(self.request.raw, &mut available) })?;

        let wanted = available.min(LONGEST_PART);
        let mut part = vec![0; wanted as usize];
        if wanted == 0 {
            return Ok(part);
        }

        let mut count = 0;
        checked(unsafe {
            (self.winhttp.read_data)(self.request.raw, part.as_mut_ptr(), wanted, &mut count)
        })?;
        part.truncate(count as usize);

        Ok(part)
    }
}
