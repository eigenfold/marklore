//! HTTP GET client shared by program updates (`desktop_update.rs`) and
//! on-demand font downloads (`font_cache.rs`): WinHTTP on Windows (no extra
//! crate) and a plain HTTP/1.1 client on non-Windows targets for unit tests.

use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HttpError {
    InvalidUrl,
    Offline(String),
    Status(u16),
    Io(String),
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl => f.write_str("invalid URL"),
            Self::Offline(msg) | Self::Io(msg) => f.write_str(msg),
            Self::Status(code) => write!(f, "HTTP {code}"),
        }
    }
}

/// `http(s)://host[:port]/path` as `(secure, host, port, path)`.
pub fn split_url(url: &str) -> Option<(bool, &str, u16, &str)> {
    let (secure, rest) = match url.split_once("://")? {
        ("https", rest) => (true, rest),
        ("http", rest) => (false, rest),
        _ => return None,
    };
    let (authority, path) = rest.find('/').map_or((rest, "/"), |at| (&rest[..at], &rest[at..]));
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, port.parse().ok()?),
        None => (authority, if secure { 443 } else { 80 }),
    };
    (!host.is_empty()).then_some((secure, host, port, path))
}

#[cfg(windows)]
mod platform {
    use std::ffi::c_void;
    use std::io::{self, Read};
    use std::ptr::{null, null_mut};

    use super::HttpError;

    type Handle = *mut c_void;

    const ACCESS_AUTOMATIC_PROXY: u32 = 4;
    const FLAG_SECURE: u32 = 0x0080_0000;
    const QUERY_CONTENT_LENGTH: u32 = 5;
    const QUERY_STATUS_CODE: u32 = 19;
    const QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

    #[link(name = "winhttp")]
    unsafe extern "system" {
        fn WinHttpOpen(agent: *const u16, access: u32, proxy: *const u16, bypass: *const u16, flags: u32) -> Handle;
        fn WinHttpSetTimeouts(handle: Handle, resolve: i32, connect: i32, send: i32, receive: i32) -> i32;
        fn WinHttpConnect(session: Handle, server: *const u16, port: u16, reserved: u32) -> Handle;
        fn WinHttpOpenRequest(
            connect: Handle,
            verb: *const u16,
            object: *const u16,
            version: *const u16,
            referrer: *const u16,
            accept: *const *const u16,
            flags: u32,
        ) -> Handle;
        fn WinHttpSendRequest(
            request: Handle,
            headers: *const u16,
            headers_len: u32,
            optional: *const c_void,
            optional_len: u32,
            total_len: u32,
            context: usize,
        ) -> i32;
        fn WinHttpReceiveResponse(request: Handle, reserved: *mut c_void) -> i32;
        fn WinHttpQueryHeaders(
            request: Handle,
            level: u32,
            name: *const u16,
            buffer: *mut c_void,
            len: *mut u32,
            index: *mut u32,
        ) -> i32;
        fn WinHttpReadData(request: Handle, buffer: *mut c_void, to_read: u32, read: *mut u32) -> i32;
        fn WinHttpCloseHandle(handle: Handle) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLastError() -> u32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn last_error() -> HttpError {
        let code = unsafe { GetLastError() };
        // 12002 timeout, 12007 DNS, 12029 cannot connect, 12030/12031 reset,
        // 12166/12167/12178 proxy/auto-proxy failure.
        if matches!(code, 12002 | 12007 | 12029 | 12030 | 12031 | 12166 | 12167 | 12178) {
            HttpError::Offline(code.to_string())
        } else {
            HttpError::Io(code.to_string())
        }
    }

    pub struct HttpResponse {
        handles: [Handle; 3],
        pub length: Option<u64>,
    }

    impl Drop for HttpResponse {
        fn drop(&mut self) {
            for handle in self.handles.iter().rev().filter(|h| !h.is_null()) {
                unsafe { WinHttpCloseHandle(*handle) };
            }
        }
    }

    impl Read for HttpResponse {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let mut read = 0u32;
            let want = buf.len().min(u32::MAX as usize) as u32;
            if unsafe { WinHttpReadData(self.handles[2], buf.as_mut_ptr().cast(), want, &mut read) } == 0 {
                return Err(io::Error::other(last_error().to_string()));
            }
            Ok(read as usize)
        }
    }

    fn number(request: Handle, level: u32) -> Option<u32> {
        let (mut value, mut len) = (0u32, 4u32);
        let ok = unsafe {
            WinHttpQueryHeaders(request, level | QUERY_FLAG_NUMBER, null(), (&raw mut value).cast(), &mut len, null_mut())
        };
        (ok != 0).then_some(value)
    }

    pub fn get(url: &str, user_agent: &str, extra_headers: Option<&str>) -> Result<HttpResponse, HttpError> {
        let (secure, host, port, path) = super::split_url(url).ok_or(HttpError::InvalidUrl)?;
        let agent = wide(user_agent);
        let headers = extra_headers.map(wide);
        let (headers_ptr, headers_len) = match &headers {
            Some(w) => (w.as_ptr(), u32::MAX),
            None => (null(), 0),
        };
        let mut response = HttpResponse { handles: [null_mut(); 3], length: None };
        unsafe {
            let session = WinHttpOpen(agent.as_ptr(), ACCESS_AUTOMATIC_PROXY, null(), null(), 0);
            response.handles[0] = session;
            if session.is_null() {
                return Err(last_error());
            }
            WinHttpSetTimeouts(session, 10_000, 10_000, 30_000, 30_000);
            let connect = WinHttpConnect(session, wide(host).as_ptr(), port, 0);
            response.handles[1] = connect;
            if connect.is_null() {
                return Err(last_error());
            }
            let flags = if secure { FLAG_SECURE } else { 0 };
            let request = WinHttpOpenRequest(connect, wide("GET").as_ptr(), wide(path).as_ptr(), null(), null(), null(), flags);
            response.handles[2] = request;
            if request.is_null()
                || WinHttpSendRequest(request, headers_ptr, headers_len, null(), 0, 0, 0) == 0
                || WinHttpReceiveResponse(request, null_mut()) == 0
            {
                return Err(last_error());
            }
            let status = number(request, QUERY_STATUS_CODE).unwrap_or(0) as u16;
            if !(200..300).contains(&status) {
                return Err(HttpError::Status(status));
            }
            response.length = number(request, QUERY_CONTENT_LENGTH).map(u64::from);
        }
        Ok(response)
    }
}

#[cfg(not(windows))]
mod platform {
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::net::{TcpStream, ToSocketAddrs};
    use std::time::Duration;

    use super::HttpError;

    enum BodyMode {
        Fixed(u64),
        Chunked { left_in_chunk: u64, done: bool },
        UntilEof,
    }

    pub struct HttpResponse {
        reader: BufReader<TcpStream>,
        mode: BodyMode,
        pub length: Option<u64>,
    }

    impl Read for HttpResponse {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            match &mut self.mode {
                BodyMode::Fixed(rem) => {
                    if *rem == 0 {
                        return Ok(0);
                    }
                    let want = buf.len().min(*rem as usize);
                    let n = self.reader.read(&mut buf[..want])?;
                    *rem -= n as u64;
                    Ok(n)
                }
                BodyMode::UntilEof => self.reader.read(buf),
                BodyMode::Chunked { left_in_chunk, done } => {
                    if *done {
                        return Ok(0);
                    }
                    if *left_in_chunk == 0 {
                        let mut line = String::new();
                        loop {
                            line.clear();
                            if self.reader.read_line(&mut line)? == 0 {
                                *done = true;
                                return Ok(0);
                            }
                            let trimmed = line.trim();
                            if !trimmed.is_empty() {
                                let size_hex = trimmed.split(';').next().unwrap_or("").trim();
                                let size = u64::from_str_radix(size_hex, 16)
                                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad chunk size"))?;
                                if size == 0 {
                                    *done = true;
                                    return Ok(0);
                                }
                                *left_in_chunk = size;
                                break;
                            }
                        }
                    }
                    let want = buf.len().min(*left_in_chunk as usize);
                    let n = self.reader.read(&mut buf[..want])?;
                    *left_in_chunk -= n as u64;
                    if *left_in_chunk == 0 {
                        let mut crlf = [0u8; 2];
                        let _ = self.reader.read_exact(&mut crlf);
                    }
                    Ok(n)
                }
            }
        }
    }

    fn classify_io(err: io::Error) -> HttpError {
        use io::ErrorKind::*;
        if matches!(err.kind(), ConnectionRefused | ConnectionReset | ConnectionAborted | NotConnected | TimedOut | HostUnreachable | NetworkUnreachable) {
            HttpError::Offline(err.to_string())
        } else {
            let msg = err.to_string();
            if msg.contains("failed to lookup") || msg.contains("Name or service") {
                HttpError::Offline(msg)
            } else {
                HttpError::Io(msg)
            }
        }
    }

    pub fn get(url: &str, user_agent: &str, extra_headers: Option<&str>) -> Result<HttpResponse, HttpError> {
        let mut current = url.to_string();
        for _ in 0..=5 {
            let (secure, host, port, path) = super::split_url(&current).ok_or(HttpError::InvalidUrl)?;
            if secure {
                return Err(HttpError::Io("HTTPS not available in test client".into()));
            }
            let addr = (host, port)
                .to_socket_addrs()
                .map_err(classify_io)?
                .next()
                .ok_or_else(|| HttpError::Offline("no address".into()))?;
            let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(10)).map_err(classify_io)?;
            let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
            let mut req = format!(
                "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUser-Agent: {user_agent}\r\nConnection: close\r\n"
            );
            if let Some(extra) = extra_headers {
                req.push_str(extra);
                if !extra.ends_with("\r\n") {
                    req.push_str("\r\n");
                }
            }
            req.push_str("\r\n");
            let mut stream = stream;
            stream.write_all(req.as_bytes()).map_err(classify_io)?;
            let mut reader = BufReader::new(stream);
            let mut status_line = String::new();
            reader.read_line(&mut status_line).map_err(classify_io)?;
            let status: u16 = status_line
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| HttpError::Io("invalid HTTP status".into()))?;
            let mut length = None;
            let mut chunked = false;
            let mut location = None;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).map_err(classify_io)?;
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if trimmed.is_empty() {
                    break;
                }
                if let Some((k, v)) = trimmed.split_once(':') {
                    let k = k.trim();
                    let v = v.trim();
                    if k.eq_ignore_ascii_case("content-length") {
                        length = v.parse().ok();
                    } else if k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked") {
                        chunked = true;
                    } else if k.eq_ignore_ascii_case("location") {
                        location = Some(v.to_string());
                    }
                }
            }
            if matches!(status, 301 | 302 | 303 | 307 | 308)
                && let Some(loc) = location
            {
                current = if loc.starts_with("http://") || loc.starts_with("https://") {
                    loc
                } else if loc.starts_with('/') {
                    format!("http://{host}:{port}{loc}")
                } else {
                    return Err(HttpError::Status(status));
                };
                continue;
            }
            if !(200..300).contains(&status) {
                return Err(HttpError::Status(status));
            }
            let mode = if chunked {
                BodyMode::Chunked { left_in_chunk: 0, done: false }
            } else if let Some(len) = length {
                BodyMode::Fixed(len)
            } else {
                BodyMode::UntilEof
            };
            return Ok(HttpResponse { reader, mode, length });
        }
        Err(HttpError::Io("too many redirects".into()))
    }
}

pub use platform::{HttpResponse, get};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_split_for_winhttp() {
        assert_eq!(
            split_url("https://api.github.com/repos/eigenfold/marklore/releases/latest"),
            Some((true, "api.github.com", 443, "/repos/eigenfold/marklore/releases/latest"))
        );
        assert_eq!(split_url("http://127.0.0.1:8765/good/latest"), Some((false, "127.0.0.1", 8765, "/good/latest")));
        assert_eq!(split_url("http://localhost"), Some((false, "localhost", 80, "/")));
        assert_eq!(split_url("ftp://x/y"), None);
        assert_eq!(split_url("http://:80/"), None);
    }
}
