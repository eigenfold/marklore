//! HTTP GET client shared by program updates (`desktop_update.rs`) and
//! on-demand font downloads (`font_cache.rs`): WinHTTP on Windows (no extra
//! crate), system `curl` for HTTPS off Windows, and a loopback-only HTTP/1.1
//! client off Windows for local test servers.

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

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn last_error() -> HttpError {
        let code = io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32;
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
                // SAFETY: Each non-null handle is an owned WinHTTP handle closed in reverse dependency order once on drop.
                unsafe { WinHttpCloseHandle(*handle) };
            }
        }
    }

    impl Read for HttpResponse {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let mut read = 0u32;
            let want = buf.len().min(u32::MAX as usize) as u32;
            // SAFETY: `self.handles[2]` is an open request handle; `buf` is writable for `want` bytes
            // (`want <= buf.len()`), and `&mut read` is a valid stack `u32`.
            if unsafe { WinHttpReadData(self.handles[2], buf.as_mut_ptr().cast(), want, &mut read) } == 0 {
                return Err(io::Error::other(last_error().to_string()));
            }
            Ok(read as usize)
        }
    }

    fn number(request: Handle, level: u32) -> Option<u32> {
        let (mut value, mut len) = (0u32, 4u32);
        // SAFETY: `request` is an open WinHTTP request handle; `value` is a 4-byte `u32` matching `len == 4`
        // for `WINHTTP_QUERY_FLAG_NUMBER`, and optional pointers are null.
        let ok = unsafe {
            WinHttpQueryHeaders(request, level | QUERY_FLAG_NUMBER, null(), (&raw mut value).cast(), &mut len, null_mut())
        };
        (ok != 0).then_some(value)
    }

    pub fn get(url: &str, user_agent: &str, extra_headers: Option<&str>) -> Result<HttpResponse, HttpError> {
        let (secure, host, port, path) = super::split_url(url).ok_or(HttpError::InvalidUrl)?;
        let agent = wide(user_agent);
        let host = wide(host);
        let verb = wide("GET");
        let path = wide(path);
        let headers = extra_headers.map(wide);
        let (headers_ptr, headers_len) = match &headers {
            Some(w) => (w.as_ptr(), u32::MAX),
            None => (null(), 0),
        };
        let mut response = HttpResponse { handles: [null_mut(); 3], length: None };
        // SAFETY: `agent`, `host`, `verb`, `path`, and optional `headers` are NUL-terminated UTF-16
        // buffers living until after `get` returns (so no `Drop` runs before `last_error()`); each
        // non-null WinHTTP handle is stored in `response.handles` to be closed on drop.
        unsafe {
            let session = WinHttpOpen(agent.as_ptr(), ACCESS_AUTOMATIC_PROXY, null(), null(), 0);
            response.handles[0] = session;
            if session.is_null() {
                return Err(last_error());
            }
            WinHttpSetTimeouts(session, 10_000, 10_000, 30_000, 30_000);
            let connect = WinHttpConnect(session, host.as_ptr(), port, 0);
            response.handles[1] = connect;
            if connect.is_null() {
                return Err(last_error());
            }
            let flags = if secure { FLAG_SECURE } else { 0 };
            let request = WinHttpOpenRequest(connect, verb.as_ptr(), path.as_ptr(), null(), null(), null(), flags);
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
    use std::os::fd::AsRawFd;
    use std::path::Path;
    use std::process::{Child, ChildStderr, ChildStdout, Command, ExitStatus, Stdio};
    use std::time::{Duration, Instant};

    use super::HttpError;

    #[cfg(target_os = "macos")]
    const DEFAULT_CURL: &str = "/usr/bin/curl";
    #[cfg(not(target_os = "macos"))]
    const DEFAULT_CURL: &str = "curl";

    const CONNECT_TIMEOUT_SECS: u64 = 10;
    const READ_TIMEOUT_SECS: u64 = 30;
    const MAX_REDIRECTS: usize = 5;
    const MAX_HEADER_BYTES: usize = 64 * 1024;
    const MAX_RESPONSE_BYTES: u64 = 128 * 1024 * 1024;
    const POLLIN: i16 = 0x0001;

    #[cfg(target_os = "macos")]
    type Nfds = u32;
    #[cfg(not(target_os = "macos"))]
    type Nfds = usize;

    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }

    unsafe extern "C" {
        fn poll(fds: *mut PollFd, nfds: Nfds, timeout: i32) -> i32;
    }

    fn wait_readable(fd: i32, timeout: Duration) -> io::Result<bool> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let ms = if remaining.is_zero() {
                0
            } else {
                remaining.as_millis().clamp(1, i32::MAX as u128) as i32
            };
            let mut pfd = PollFd { fd, events: POLLIN, revents: 0 };
            // SAFETY: `&mut pfd` points to a single valid `#[repr(C)] PollFd` matching `struct pollfd`,
            // so passing `nfds == 1` stays in bounds for the duration of the call.
            let rc = unsafe { poll(&mut pfd, 1, ms) };
            if rc > 0 {
                return Ok(true);
            }
            if rc == 0 {
                return Ok(false);
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                if Instant::now() >= deadline {
                    return Ok(false);
                }
                continue;
            }
            return Err(err);
        }
    }

    fn read_header_line(
        reader: &mut BufReader<ChildStdout>,
        deadline: Instant,
        budget: &mut usize,
    ) -> io::Result<Option<String>> {
        let mut line = Vec::new();
        loop {
            if reader.buffer().is_empty() {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "HTTP header timed out"));
                }
                let fd = reader.get_ref().as_raw_fd();
                if !wait_readable(fd, remaining)? {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "HTTP header timed out"));
                }
            }
            let buf = reader.fill_buf()?;
            if buf.is_empty() {
                if line.is_empty() {
                    return Ok(None);
                }
                break;
            }
            let (take, found_nl) = match buf.iter().position(|&b| b == b'\n') {
                Some(pos) => (pos + 1, true),
                None => (buf.len(), false),
            };
            if take > *budget {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "HTTP headers too large"));
            }
            *budget -= take;
            line.extend_from_slice(&buf[..take]);
            reader.consume(take);
            if found_nl {
                break;
            }
        }
        Ok(Some(String::from_utf8_lossy(&line).into_owned()))
    }

    enum BodyMode {
        Fixed(u64),
        Chunked { left_in_chunk: u64, done: bool },
        UntilEof,
    }

    struct CurlStream {
        child: Child,
        stdout: Option<BufReader<ChildStdout>>,
        stderr: Option<ChildStderr>,
        read_bytes: u64,
        max_bytes: u64,
        read_timeout: Duration,
        finished: bool,
    }

    impl CurlStream {
        fn kill_and_wait(&mut self) {
            if self.finished {
                return;
            }
            self.stdout = None;
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.finished = true;
        }

        fn finish_and_check(&mut self) -> Result<ExitStatus, io::Error> {
            self.stdout = None;
            let status = self.child.wait()?;
            self.finished = true;
            Ok(status)
        }

        fn stderr_snippet(&mut self) -> String {
            let Some(mut stderr) = self.stderr.take() else {
                return String::new();
            };
            let mut buf = Vec::new();
            let _ = stderr.by_ref().take(4096).read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).trim().to_string()
        }
    }

    impl Drop for CurlStream {
        fn drop(&mut self) {
            self.kill_and_wait();
        }
    }

    impl Read for CurlStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() || self.finished {
                return Ok(0);
            }
            let remaining_cap = self.max_bytes.saturating_sub(self.read_bytes);
            let want = buf
                .len()
                .min(remaining_cap.saturating_add(1).min(usize::MAX as u64) as usize);
            enum ReadStep {
                Eof,
                Bytes(usize),
                TimedOut,
                Err(io::Error),
            }
            let step = match self.stdout.as_mut() {
                None => return Ok(0),
                Some(reader) => {
                    let ready = if reader.buffer().is_empty() {
                        wait_readable(reader.get_ref().as_raw_fd(), self.read_timeout)
                    } else {
                        Ok(true)
                    };
                    match ready {
                        Ok(true) => match reader.read(&mut buf[..want]) {
                            Ok(0) => ReadStep::Eof,
                            Ok(n) => ReadStep::Bytes(n),
                            Err(e) => ReadStep::Err(e),
                        },
                        Ok(false) => ReadStep::TimedOut,
                        Err(e) => ReadStep::Err(e),
                    }
                }
            };
            match step {
                ReadStep::TimedOut => {
                    self.kill_and_wait();
                    Err(io::Error::new(io::ErrorKind::TimedOut, "HTTP read timed out"))
                }
                ReadStep::Err(e) => {
                    self.kill_and_wait();
                    Err(e)
                }
                ReadStep::Eof => {
                    let status = self.finish_and_check()?;
                    if !status.success() {
                        let detail = format_curl_failure(status, &self.stderr_snippet());
                        return Err(io::Error::other(detail));
                    }
                    Ok(0)
                }
                ReadStep::Bytes(n) => {
                    self.read_bytes = self.read_bytes.saturating_add(n as u64);
                    if self.read_bytes > self.max_bytes {
                        self.kill_and_wait();
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "response exceeds size limit",
                        ));
                    }
                    Ok(n)
                }
            }
        }
    }

    enum ResponseBackend {
        Plain {
            reader: BufReader<TcpStream>,
            mode: BodyMode,
        },
        Curl(CurlStream),
    }

    pub struct HttpResponse {
        backend: ResponseBackend,
        pub length: Option<u64>,
    }

    impl Read for HttpResponse {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            match &mut self.backend {
                ResponseBackend::Curl(stream) => stream.read(buf),
                ResponseBackend::Plain { reader, mode } => match mode {
                    BodyMode::Fixed(rem) => {
                        if *rem == 0 {
                            return Ok(0);
                        }
                        let want = buf.len().min(*rem as usize);
                        let n = reader.read(&mut buf[..want])?;
                        *rem -= n as u64;
                        Ok(n)
                    }
                    BodyMode::UntilEof => reader.read(buf),
                    BodyMode::Chunked { left_in_chunk, done } => {
                        if *done {
                            return Ok(0);
                        }
                        if *left_in_chunk == 0 {
                            let mut line = String::new();
                            loop {
                                line.clear();
                                if reader.read_line(&mut line)? == 0 {
                                    *done = true;
                                    return Ok(0);
                                }
                                let trimmed = line.trim();
                                if !trimmed.is_empty() {
                                    let size_hex = trimmed.split(';').next().unwrap_or("").trim();
                                    let size = u64::from_str_radix(size_hex, 16).map_err(|_| {
                                        io::Error::new(io::ErrorKind::InvalidData, "bad chunk size")
                                    })?;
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
                        let n = reader.read(&mut buf[..want])?;
                        *left_in_chunk -= n as u64;
                        if *left_in_chunk == 0 {
                            let mut crlf = [0u8; 2];
                            let _ = reader.read_exact(&mut crlf);
                        }
                        Ok(n)
                    }
                },
            }
        }
    }

    fn is_loopback_host(host: &str) -> bool {
        host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost") || host == "[::1]"
    }

    fn is_https_redirect_target(loc: &str) -> bool {
        let trimmed = loc.trim();
        if trimmed
            .get(..8)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
        {
            return true;
        }
        trimmed.starts_with('/') && !trimmed.starts_with("//")
    }

    fn format_curl_failure(status: ExitStatus, stderr: &str) -> String {
        match (status.code(), stderr.is_empty()) {
            (Some(code), false) => format!("curl ({code}): {stderr}"),
            (Some(code), true) => format!("curl exit {code}"),
            (None, false) => format!("curl terminated: {stderr}"),
            (None, true) => "curl terminated by signal".to_string(),
        }
    }

    fn classify_curl_exit(status: ExitStatus, stderr: &str) -> HttpError {
        let detail = format_curl_failure(status, stderr);
        if matches!(status.code(), Some(5 | 6 | 7 | 28 | 52 | 55 | 56)) {
            HttpError::Offline(detail)
        } else {
            HttpError::Io(detail)
        }
    }

    fn classify_io(err: io::Error) -> HttpError {
        use io::ErrorKind::*;
        if matches!(
            err.kind(),
            ConnectionRefused
                | ConnectionReset
                | ConnectionAborted
                | NotConnected
                | TimedOut
                | HostUnreachable
                | NetworkUnreachable
        ) {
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

    fn get_plain_http(
        url: &str,
        user_agent: &str,
        extra_headers: Option<&str>,
    ) -> Result<HttpResponse, HttpError> {
        let mut current = url.to_string();
        for _ in 0..=MAX_REDIRECTS {
            let (secure, host, port, path) =
                super::split_url(&current).ok_or(HttpError::InvalidUrl)?;
            if secure || !is_loopback_host(host) {
                return Err(HttpError::InvalidUrl);
            }
            let addr = (host, port)
                .to_socket_addrs()
                .map_err(classify_io)?
                .next()
                .ok_or_else(|| HttpError::Offline("no address".into()))?;
            let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(CONNECT_TIMEOUT_SECS))
                .map_err(classify_io)?;
            let _ = stream.set_read_timeout(Some(Duration::from_secs(READ_TIMEOUT_SECS)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(CONNECT_TIMEOUT_SECS)));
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
                    } else if k.eq_ignore_ascii_case("transfer-encoding")
                        && v.to_ascii_lowercase().contains("chunked")
                    {
                        chunked = true;
                    } else if k.eq_ignore_ascii_case("location") {
                        location = Some(v.to_string());
                    }
                }
            }
            if matches!(status, 301 | 302 | 303 | 307 | 308)
                && let Some(loc) = location
            {
                current = if loc.starts_with("http://") {
                    loc
                } else if loc.starts_with('/') && !loc.starts_with("//") {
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
            return Ok(HttpResponse { backend: ResponseBackend::Plain { reader, mode }, length });
        }
        Err(HttpError::Io("too many redirects".into()))
    }

    fn header_has_control_chars(s: &str) -> bool {
        s.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n')
    }

    fn next_curl_header_line(
        stream: &mut CurlStream,
        deadline: Instant,
        budget: &mut usize,
        eof_err: Option<&str>,
    ) -> Result<String, HttpError> {
        let res = {
            let Some(reader) = stream.stdout.as_mut() else {
                return Err(HttpError::Io("missing curl stdout".into()));
            };
            read_header_line(reader, deadline, budget)
        };
        match res {
            Ok(Some(line)) => Ok(line),
            Ok(None) => {
                let exit = stream.finish_and_check().map_err(|e| HttpError::Io(e.to_string()))?;
                let err_text = stream.stderr_snippet();
                if let Some(msg) = eof_err
                    && exit.success()
                {
                    return Err(HttpError::Io(msg.into()));
                }
                Err(classify_curl_exit(exit, &err_text))
            }
            Err(e) if e.kind() == io::ErrorKind::TimedOut => {
                stream.kill_and_wait();
                Err(HttpError::Offline("HTTP timed out".into()))
            }
            Err(e) => {
                stream.kill_and_wait();
                Err(HttpError::Io(e.to_string()))
            }
        }
    }

    pub(super) fn get_with_curl_opts(
        curl_bin: &Path,
        url: &str,
        user_agent: &str,
        extra_headers: Option<&str>,
        max_bytes: u64,
        connect_timeout: Duration,
        read_timeout: Duration,
    ) -> Result<HttpResponse, HttpError> {
        if url.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
            || header_has_control_chars(user_agent)
        {
            return Err(HttpError::InvalidUrl);
        }
        let mut parsed_headers = Vec::new();
        if let Some(extra) = extra_headers {
            for raw in extra.split(['\r', '\n']) {
                let line = raw.trim();
                if line.is_empty() {
                    continue;
                }
                if line.bytes().any(|b| b == 0 || b < 0x20) || !line.contains(':') {
                    return Err(HttpError::InvalidUrl);
                }
                parsed_headers.push(line);
            }
        }

        let connect_secs = connect_timeout.as_secs().max(1).to_string();
        let read_secs = read_timeout.as_secs().max(1).to_string();
        let max_redirs = MAX_REDIRECTS.to_string();

        let mut cmd = Command::new(curl_bin);
        cmd.arg("-q")
            .args([
                "-s",
                "-S",
                "-N",
                "-g",
                "-L",
                "--max-redirs",
                &max_redirs,
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--suppress-connect-headers",
                "--connect-timeout",
                &connect_secs,
                "--speed-limit",
                "1",
                "--speed-time",
                &read_secs,
                "-i",
                "-A",
                user_agent,
            ]);
        for h in parsed_headers {
            cmd.arg("-H").arg(h);
        }
        cmd.arg("--")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn().map_err(|e| HttpError::Io(e.to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| HttpError::Io("missing curl stdout".into()))?;
        let stderr = child.stderr.take();
        let mut stream = CurlStream {
            child,
            stdout: Some(BufReader::new(stdout)),
            stderr,
            read_bytes: 0,
            max_bytes,
            read_timeout,
            finished: false,
        };

        let deadline = Instant::now() + connect_timeout + read_timeout;
        let mut header_budget = MAX_HEADER_BYTES;
        let mut redirects = 0usize;

        loop {
            let status_line = next_curl_header_line(&mut stream, deadline, &mut header_budget, None)?;
            let trimmed_status = status_line.trim_end_matches(['\r', '\n']);
            if trimmed_status.is_empty() {
                continue;
            }
            let status: u16 = trimmed_status
                .starts_with("HTTP/")
                .then(|| trimmed_status.split_whitespace().nth(1).and_then(|s| s.parse().ok()))
                .flatten()
                .ok_or_else(|| {
                    stream.kill_and_wait();
                    HttpError::Io("invalid HTTP status".into())
                })?;

            let mut length: Option<u64> = None;
            let mut location: Option<String> = None;
            loop {
                let line = next_curl_header_line(
                    &mut stream,
                    deadline,
                    &mut header_budget,
                    Some("truncated HTTP headers"),
                )?;
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if trimmed.is_empty() {
                    break;
                }
                if let Some((k, v)) = trimmed.split_once(':') {
                    let k = k.trim();
                    let v = v.trim();
                    if k.eq_ignore_ascii_case("content-length") {
                        length = v.parse().ok();
                    } else if k.eq_ignore_ascii_case("location") {
                        location = Some(v.to_string());
                    }
                }
            }

            if (100..200).contains(&status) {
                continue;
            }
            if matches!(status, 301 | 302 | 303 | 307 | 308)
                && let Some(loc) = location
            {
                if !is_https_redirect_target(&loc) {
                    stream.kill_and_wait();
                    return Err(HttpError::Io("non-HTTPS redirect".into()));
                }
                redirects += 1;
                if redirects > MAX_REDIRECTS {
                    stream.kill_and_wait();
                    return Err(HttpError::Io("too many redirects".into()));
                }
                continue;
            }
            if !(200..300).contains(&status) {
                stream.kill_and_wait();
                return Err(HttpError::Status(status));
            }
            if length.is_some_and(|n| n > max_bytes) {
                stream.kill_and_wait();
                return Err(HttpError::Io("response exceeds size limit".into()));
            }
            return Ok(HttpResponse { backend: ResponseBackend::Curl(stream), length });
        }
    }

    pub fn get(url: &str, user_agent: &str, extra_headers: Option<&str>) -> Result<HttpResponse, HttpError> {
        if url.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace()) {
            return Err(HttpError::InvalidUrl);
        }
        let (secure, host, _, _) = super::split_url(url).ok_or(HttpError::InvalidUrl)?;
        if !secure {
            if !is_loopback_host(host) {
                return Err(HttpError::InvalidUrl);
            }
            return get_plain_http(url, user_agent, extra_headers);
        }
        get_with_curl_opts(
            Path::new(DEFAULT_CURL),
            url,
            user_agent,
            extra_headers,
            MAX_RESPONSE_BYTES,
            Duration::from_secs(CONNECT_TIMEOUT_SECS),
            Duration::from_secs(READ_TIMEOUT_SECS),
        )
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

    #[cfg(not(windows))]
    #[test]
    fn rejects_non_loopback_http_and_bad_urls() {
        assert_eq!(get("http://example.com/file", "Marklore/1", None).err(), Some(HttpError::InvalidUrl));
        assert_eq!(get("ftp://example.com/file", "Marklore/1", None).err(), Some(HttpError::InvalidUrl));
        assert_eq!(get("https://example.com/a b", "Marklore/1", None).err(), Some(HttpError::InvalidUrl));
        assert_eq!(get("https://example.com/\n", "Marklore/1", None).err(), Some(HttpError::InvalidUrl));
    }

    #[cfg(unix)]
    mod unix_curl_tests {
        use std::fs;
        use std::io::{Read, Write};
        use std::path::PathBuf;
        use std::process::{Command, Stdio};
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::time::{Duration, Instant};

        use super::super::HttpError;
        use super::super::platform::get_with_curl_opts;

        static NEXT: AtomicU32 = AtomicU32::new(0);

        struct TempDir(PathBuf);

        impl TempDir {
            fn new(tag: &str) -> Self {
                let id = NEXT.fetch_add(1, Ordering::Relaxed);
                let dir = std::env::temp_dir().join(format!("marklore-http-{tag}-{}-{id}", std::process::id()));
                fs::create_dir_all(&dir).unwrap();
                Self(dir)
            }

            fn write_script(&self, name: &str, body: &str) -> PathBuf {
                let path = self.0.join(name);
                // Written by a shell of its own: a child that another test starts
                // meanwhile would inherit our handle on the file, and a file open
                // for writing cannot be run ("text file busy").
                let mut shell = Command::new("/bin/sh")
                    .args(["-c", "cat > \"$0\" && chmod 755 \"$0\""])
                    .arg(&path)
                    .stdin(Stdio::piped())
                    .spawn()
                    .unwrap();
                shell.stdin.take().unwrap().write_all(body.as_bytes()).unwrap();
                assert!(shell.wait().unwrap().success());
                path
            }
        }

        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }

        fn process_alive(pid: u32) -> bool {
            let Ok(pid) = i32::try_from(pid) else { return false };
            const EPERM: i32 = 1;
            unsafe { kill(pid, 0) == 0 || std::io::Error::last_os_error().raw_os_error() == Some(EPERM) }
        }

        fn wait_until_dead(pid: u32) -> bool {
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if !process_alive(pid) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            !process_alive(pid)
        }

        #[test]
        fn curl_args_headers_redirects_and_streaming_body() {
            let dir = TempDir::new("ok");
            let args_log = dir.0.join("args.txt");
            let script = dir.write_script(
                "fake-curl",
                &format!(
                    r#"#!/bin/sh
printf '%s\n' "$@" > "{}"
printf 'HTTP/2 302\r\nLocation: https://cdn.example.test/asset\r\n\r\n'
printf 'HTTP/2 200\r\nContent-Length: 11\r\n\r\n'
printf 'hello '
printf 'world'
"#,
                    args_log.display()
                ),
            );
            let url = "https://api.example.test/-leading-dash?x=1";
            let mut resp = get_with_curl_opts(
                &script,
                url,
                "Marklore/0.7",
                Some("Accept: application/vnd.github+json\r\n"),
                1024,
                Duration::from_secs(2),
                Duration::from_secs(2),
            )
            .unwrap();
            assert_eq!(resp.length, Some(11));
            let mut body = String::new();
            resp.read_to_string(&mut body).unwrap();
            assert_eq!(body, "hello world");

            let recorded: Vec<String> = fs::read_to_string(&args_log)
                .unwrap()
                .lines()
                .map(str::to_string)
                .collect();
            assert_eq!(recorded.first().map(String::as_str), Some("-q"));
            assert!(recorded.windows(2).any(|w| w == ["--proto", "=https"]));
            assert!(recorded.windows(2).any(|w| w == ["--proto-redir", "=https"]));
            assert!(recorded.windows(2).any(|w| w == ["-H", "Accept: application/vnd.github+json"]));
            assert_eq!(
                recorded.get(recorded.len().saturating_sub(2)..),
                Some(["--".to_string(), url.to_string()].as_slice())
            );
        }

        #[test]
        fn curl_maps_status_offline_tls_and_rejects_http_downgrade() {
            let dir = TempDir::new("errs");

            let status_404 = dir.write_script(
                "curl-404",
                "#!/bin/sh\nprintf 'HTTP/1.1 404 Not Found\\r\\nContent-Length: 0\\r\\n\\r\\n'\n",
            );
            assert_eq!(
                get_with_curl_opts(&status_404, "https://example.test/", "Marklore/1", None, 1024, Duration::from_secs(2), Duration::from_secs(2)).err(),
                Some(HttpError::Status(404))
            );

            let offline = dir.write_script(
                "curl-offline",
                "#!/bin/sh\necho 'curl: (6) Could not resolve host' >&2\nexit 6\n",
            );
            assert!(matches!(
                get_with_curl_opts(&offline, "https://example.test/", "Marklore/1", None, 1024, Duration::from_secs(2), Duration::from_secs(2)),
                Err(HttpError::Offline(msg)) if msg.contains("6")
            ));

            let tls_err = dir.write_script(
                "curl-tls",
                "#!/bin/sh\necho 'curl: (60) SSL certificate problem' >&2\nexit 60\n",
            );
            assert!(matches!(
                get_with_curl_opts(&tls_err, "https://example.test/", "Marklore/1", None, 1024, Duration::from_secs(2), Duration::from_secs(2)),
                Err(HttpError::Io(msg)) if msg.contains("60")
            ));

            let downgrade = dir.write_script(
                "curl-http-redir",
                "#!/bin/sh\nprintf 'HTTP/1.1 302 Found\\r\\nLocation: http://insecure.test/a\\r\\n\\r\\n'\nexec sleep 5\n",
            );
            assert!(matches!(
                get_with_curl_opts(&downgrade, "https://example.test/", "Marklore/1", None, 1024, Duration::from_secs(2), Duration::from_secs(2)),
                Err(HttpError::Io(msg)) if msg.contains("non-HTTPS")
            ));
        }

        #[test]
        fn curl_streaming_size_limit_and_content_length_kill_child() {
            let dir = TempDir::new("limit");
            let pid_file = dir.0.join("stream.pid");
            let stream_big = dir.write_script(
                "curl-big-stream",
                &format!(
                    "#!/bin/sh\necho $$ > \"{}\"\nprintf 'HTTP/1.1 200 OK\\r\\n\\r\\n'\nwhile true; do printf '0123456789ABCDEF'; sleep 0.05; done\n",
                    pid_file.display()
                ),
            );
            let mut resp = get_with_curl_opts(
                &stream_big,
                "https://example.test/stream",
                "Marklore/1",
                None,
                20,
                Duration::from_secs(2),
                Duration::from_secs(2),
            )
            .unwrap();
            let pid: u32 = fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
            let mut out = Vec::new();
            let err = resp.read_to_end(&mut out).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
            assert!(wait_until_dead(pid), "curl child {pid} stayed alive after size overflow");

            let cl_big = dir.write_script(
                "curl-cl-big",
                "#!/bin/sh\nprintf 'HTTP/1.1 200 OK\\r\\nContent-Length: 999\\r\\n\\r\\n'\nexec sleep 5\n",
            );
            assert!(matches!(
                get_with_curl_opts(&cl_big, "https://example.test/cl", "Marklore/1", None, 100, Duration::from_secs(2), Duration::from_secs(2)),
                Err(HttpError::Io(msg)) if msg.contains("size limit")
            ));
        }

        #[test]
        fn curl_drop_cancel_and_header_timeout_end_child() {
            let dir = TempDir::new("cancel");
            let pid_drop = dir.0.join("drop.pid");
            let slow_body = dir.write_script(
                "curl-slow-body",
                &format!(
                    "#!/bin/sh\necho $$ > \"{}\"\nprintf 'HTTP/1.1 200 OK\\r\\n\\r\\nfirst'\nexec sleep 30\n",
                    pid_drop.display()
                ),
            );
            let mut resp = get_with_curl_opts(
                &slow_body,
                "https://example.test/slow",
                "Marklore/1",
                None,
                1024,
                Duration::from_secs(2),
                Duration::from_secs(2),
            )
            .unwrap();
            let pid: u32 = fs::read_to_string(&pid_drop).unwrap().trim().parse().unwrap();
            let mut first = [0u8; 5];
            resp.read_exact(&mut first).unwrap();
            assert_eq!(&first, b"first");
            drop(resp);
            assert!(wait_until_dead(pid), "curl child {pid} stayed alive after drop");

            let pid_hdr = dir.0.join("hdr.pid");
            let hang_hdr = dir.write_script(
                "curl-hang-hdr",
                &format!(
                    "#!/bin/sh\necho $$ > \"{}\"\nexec sleep 30\n",
                    pid_hdr.display()
                ),
            );
            let res = get_with_curl_opts(
                &hang_hdr,
                "https://example.test/hang",
                "Marklore/1",
                None,
                1024,
                Duration::from_millis(250),
                Duration::from_millis(250),
            );
            assert!(matches!(res, Err(HttpError::Offline(_))), "{:?}", res.err());
            let hpid: u32 = fs::read_to_string(&pid_hdr).unwrap().trim().parse().unwrap();
            assert!(wait_until_dead(hpid), "curl child {hpid} stayed alive after header timeout");
        }
    }
}
