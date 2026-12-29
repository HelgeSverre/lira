//! Pluggable Platform Abstraction
//!
//! Decouples `liravm` from host OS facilities (console I/O, clocks, sleep,
//! randomness, environment, filesystem, networking, HTTP) so the VM can execute
//! in `#![no_std]` + `alloc` environments (kernels, WASM, embedded targets) or
//! under deterministic test doubles.

use alloc::string::String;
use alloc::vec::Vec;

/// File handle for open files.
pub type FileHandle = i64;

/// Capability policy controlling host resource access in the VM runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SandboxPolicy {
    /// Allow host filesystem syscalls (`file_*`, `getcwd`, `chdir`, `mkdir`,
    /// `listdir`, `remove`, `rename`, `copy`, etc.).
    pub allow_fs: bool,
    /// Allow outbound TCP/DNS/HTTP syscalls (`tcp_*`, `dns_lookup`, `http_*`).
    pub allow_net: bool,
    /// Allow reading host environment variables, process args, and host paths
    /// (`env_get`, `env_has`, `env_all`, `env_keys`, `env_args`, `env_exe`,
    /// `env_temp_dir`, `env_home_dir`).
    pub allow_env: bool,
}

impl SandboxPolicy {
    /// Unrestricted policy allowing filesystem, network, and environment access.
    pub const fn unrestricted() -> Self {
        Self {
            allow_fs: true,
            allow_net: true,
            allow_env: true,
        }
    }

    /// Fully sandboxed policy denying filesystem, network, and host environment access.
    pub const fn sandboxed() -> Self {
        Self {
            allow_fs: false,
            allow_net: false,
            allow_env: false,
        }
    }
}

impl Default for SandboxPolicy {
    fn default() -> Self {
        Self::unrestricted()
    }
}

/// Host platform interface consumed by [`crate::runtime::Runtime`] and [`crate::VM`].
///
/// Every method provides a safe, inert default so custom embedders (e.g.
/// kernels, WASM runtimes, or test harnesses) only need to implement the
/// capabilities they support.
pub trait Platform {
    // ------------------------------------------------------------------------
    // Console I/O
    // ------------------------------------------------------------------------

    /// Write text to the platform console without a trailing newline.
    fn print(&mut self, _text: &str) {}

    /// Write text to the platform console followed by a newline.
    fn println(&mut self, _text: &str) {}

    /// Read a line from the platform console input.
    fn read_line(&mut self) -> Result<String, String> {
        Err(String::from("stdin is not supported on this platform"))
    }

    // ------------------------------------------------------------------------
    // Clocks & Sleep
    // ------------------------------------------------------------------------

    /// Current Unix timestamp in milliseconds.
    fn current_time_millis(&self) -> i64 {
        0
    }

    /// Current Unix timestamp in seconds.
    fn current_time_secs(&self) -> i64 {
        self.current_time_millis().div_euclid(1_000)
    }

    /// Current Unix timestamp in microseconds.
    fn current_time_micros(&self) -> i64 {
        self.current_time_millis().saturating_mul(1_000)
    }

    /// Current Unix timestamp in nanoseconds.
    fn current_time_nanos(&self) -> i64 {
        self.current_time_millis().saturating_mul(1_000_000)
    }

    /// Local timezone offset in minutes from UTC.
    fn timezone_offset_minutes(&self) -> i64 {
        0
    }

    /// Pause execution for `millis` milliseconds (values `<= 0` are a no-op).
    fn sleep_millis(&self, _millis: i64) {}

    // ------------------------------------------------------------------------
    // Randomness
    // ------------------------------------------------------------------------

    /// Fill `buf` with cryptographically strong random bytes.
    fn fill_random(&mut self, _buf: &mut [u8]) -> Result<(), String> {
        Err(String::from("randomness is not supported on this platform"))
    }

    // ------------------------------------------------------------------------
    // Environment
    // ------------------------------------------------------------------------

    /// Read a host environment variable by name.
    fn env_get(&self, _name: &str) -> Option<String> {
        None
    }

    /// Return process command-line arguments.
    fn env_args(&self) -> Vec<String> {
        Vec::new()
    }

    /// Return all host environment variables as `(key, value)` pairs.
    fn env_all(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    /// Return the path to the current executable, or an empty string if unavailable.
    fn env_exe(&self) -> String {
        String::new()
    }

    /// Return the platform temporary directory path, or an empty string if unavailable.
    fn env_temp_dir(&self) -> String {
        String::new()
    }

    /// Return the platform home directory path, or an empty string if unavailable.
    fn env_home_dir(&self) -> String {
        String::new()
    }

    // ------------------------------------------------------------------------
    // File I/O
    // ------------------------------------------------------------------------

    /// Open a file with mode (`0` = read, `1` = write/create/truncate, `2` = append, `3` = read+write).
    fn file_open(&mut self, _path: &str, _mode: i64) -> Result<FileHandle, String> {
        Err(String::from("filesystem is not supported on this platform"))
    }

    /// Read up to `max_bytes` UTF-8 bytes from an open file handle.
    fn file_read(&mut self, _fd: FileHandle, _max_bytes: i64) -> Result<String, String> {
        Err(String::from("filesystem is not supported on this platform"))
    }

    /// Write UTF-8 data to an open file handle, returning the number of bytes written.
    fn file_write(&mut self, _fd: FileHandle, _data: &str) -> Result<i64, String> {
        Err(String::from("filesystem is not supported on this platform"))
    }

    /// Close an open file handle.
    fn file_close(&mut self, _fd: FileHandle) -> Result<(), String> {
        Err(String::from("filesystem is not supported on this platform"))
    }

    /// Check whether a path exists.
    fn file_exists(&self, _path: &str) -> bool {
        false
    }

    /// Return the size of a file in bytes.
    fn file_size(&self, _path: &str) -> Result<i64, String> {
        Err(String::from("filesystem is not supported on this platform"))
    }

    /// Seek within an open file (`whence`: `0` = start, `1` = current, `2` = end).
    fn file_seek(&mut self, _fd: FileHandle, _offset: i64, _whence: i64) -> Result<i64, String> {
        Err(String::from("filesystem is not supported on this platform"))
    }

    // ------------------------------------------------------------------------
    // OS / Directory Operations
    // ------------------------------------------------------------------------

    /// Return the current working directory.
    fn os_getcwd(&self) -> String {
        String::new()
    }

    /// Change the current working directory.
    fn os_chdir(&mut self, _path: &str) -> bool {
        false
    }

    /// Create a single directory.
    fn os_mkdir(&mut self, _path: &str) -> bool {
        false
    }

    /// Create a directory and all missing parents.
    fn os_mkdir_all(&mut self, _path: &str) -> bool {
        false
    }

    /// Remove an empty directory.
    fn os_rmdir(&mut self, _path: &str) -> bool {
        false
    }

    /// Remove a file.
    fn os_remove(&mut self, _path: &str) -> bool {
        false
    }

    /// Recursively remove a directory tree.
    fn os_remove_all(&mut self, _path: &str) -> bool {
        false
    }

    /// List entry names inside a directory.
    fn os_listdir(&self, _path: &str) -> Vec<String> {
        Vec::new()
    }

    /// Check whether a path refers to a directory.
    fn os_is_dir(&self, _path: &str) -> bool {
        false
    }

    /// Check whether a path refers to a regular file.
    fn os_is_file(&self, _path: &str) -> bool {
        false
    }

    /// Rename or move a file or directory.
    fn os_rename(&mut self, _from: &str, _to: &str) -> bool {
        false
    }

    /// Copy a file from `from` to `to`.
    fn os_copy(&mut self, _from: &str, _to: &str) -> bool {
        false
    }

    // ------------------------------------------------------------------------
    // Networking / HTTP
    // ------------------------------------------------------------------------

    /// Connect to a TCP endpoint, returning a non-negative socket id or `-1` on failure.
    fn tcp_connect(&mut self, _host: &str, _port: i64) -> i64 {
        -1
    }

    /// Write data to an open TCP socket, returning bytes written or `-1` on failure.
    fn tcp_write(&mut self, _socket_id: i64, _data: &str) -> i64 {
        -1
    }

    /// Read up to `max_bytes` from an open TCP socket.
    fn tcp_read(&mut self, _socket_id: i64, _max_bytes: i64) -> String {
        String::new()
    }

    /// Read a single newline-terminated line from an open TCP socket.
    fn tcp_read_line(&mut self, _socket_id: i64) -> String {
        String::new()
    }

    /// Close an open TCP socket.
    fn tcp_close(&mut self, _socket_id: i64) -> bool {
        false
    }

    /// Resolve a hostname to an IP address string, or empty on failure.
    fn dns_lookup(&self, _hostname: &str) -> String {
        String::new()
    }

    /// Perform an HTTP GET request, returning `(status, headers, body)`.
    fn http_get(&self, _url: &str) -> Result<(i64, String, String), String> {
        Err(String::from("network is not supported on this platform"))
    }

    /// Perform an HTTP POST request, returning `(status, headers, body)`.
    fn http_post(
        &self,
        _url: &str,
        _body: &str,
        _content_type: &str,
    ) -> Result<(i64, String, String), String> {
        Err(String::from("network is not supported on this platform"))
    }

    /// Perform an HTTP request with custom method, body, and headers, returning `(status, headers, body)`.
    fn http_request(
        &self,
        _method: &str,
        _url: &str,
        _body: &str,
        _headers: &[(String, String)],
    ) -> Result<(i64, String, String), String> {
        Err(String::from("network is not supported on this platform"))
    }
}

/// Inert `#![no_std]` platform with zero host OS dependencies.
///
/// Portable primitives (math, strings, JSON, base64, cryptographic hashes,
/// URL encoding, calendar formatting, UUID parsing) remain fully functional,
/// while host I/O, clocks, randomness, filesystem, and networking operations
/// use [`Platform`]'s safe default implementations.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopPlatform;

impl Platform for NoopPlatform {}

/// Standard host-OS [`Platform`] backed by Rust's `std`, `getrandom`, `chrono`,
/// `dirs`, and `ureq`.
#[cfg(feature = "std")]
pub struct StdPlatform {
    /// Open file handles (fd -> File)
    files: std::collections::HashMap<FileHandle, std::fs::File>,
    /// Next file descriptor to assign
    next_fd: FileHandle,
    /// Open TCP sockets (socket_id -> TcpStream)
    tcp_sockets: std::collections::HashMap<i64, std::net::TcpStream>,
    /// Next socket ID to assign
    next_socket_id: i64,
    /// Sandbox capability policy restricting host FS, network, and env access.
    sandbox: SandboxPolicy,
}

#[cfg(feature = "std")]
impl StdPlatform {
    const HTTP_GLOBAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
    const HTTP_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
    const HTTP_MAX_RESPONSE_BODY_BYTES: u64 = 10 * 1024 * 1024;

    /// Create an unrestricted host-OS platform.
    pub fn new() -> Self {
        Self::with_sandbox(SandboxPolicy::unrestricted())
    }

    /// Create a host-OS platform configured with `sandbox`.
    pub fn with_sandbox(sandbox: SandboxPolicy) -> Self {
        Self {
            files: std::collections::HashMap::new(),
            next_fd: 10, // Start at 10 to avoid confusion with stdin/stdout/stderr
            tcp_sockets: std::collections::HashMap::new(),
            next_socket_id: 100, // Start at 100 to distinguish from file handles
            sandbox,
        }
    }

    /// Return the active sandbox policy.
    pub fn sandbox_policy(&self) -> SandboxPolicy {
        self.sandbox
    }

    /// Update the sandbox policy.
    pub fn set_sandbox_policy(&mut self, policy: SandboxPolicy) {
        self.sandbox = policy;
    }

    // ------------------------------------------------------------------------
    // Handle registry helpers for the I/O offload pool
    // ------------------------------------------------------------------------

    pub(crate) fn alloc_fd(&mut self) -> FileHandle {
        let fd = self.next_fd;
        self.next_fd += 1;
        fd
    }

    pub(crate) fn checkout_file(&mut self, fd: FileHandle) -> Option<std::fs::File> {
        self.files.remove(&fd)
    }

    pub(crate) fn insert_file(&mut self, fd: FileHandle, file: std::fs::File) {
        self.files.insert(fd, file);
    }

    pub(crate) fn alloc_socket_id(&mut self) -> i64 {
        let id = self.next_socket_id;
        self.next_socket_id += 1;
        id
    }

    pub(crate) fn checkout_socket(&mut self, id: i64) -> Option<std::net::TcpStream> {
        self.tcp_sockets.remove(&id)
    }

    pub(crate) fn insert_socket(&mut self, id: i64, stream: std::net::TcpStream) {
        self.tcp_sockets.insert(id, stream);
    }

    // ------------------------------------------------------------------------
    // Blocking helpers usable off the VM thread (I/O thread pool)
    // ------------------------------------------------------------------------

    pub(crate) fn sleep_blocking(millis: i64) {
        if millis > 0 {
            std::thread::sleep(std::time::Duration::from_millis(millis as u64));
        }
    }

    pub(crate) fn open_file_blocking(path: &str, mode: i64) -> Result<std::fs::File, String> {
        use std::fs::{File, OpenOptions};
        let file = match mode {
            0 => File::open(path), // read only
            1 => OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(path), // write (create/truncate)
            2 => OpenOptions::new().append(true).create(true).open(path), // append
            3 => OpenOptions::new().read(true).write(true).open(path), // read+write
            _ => return Err(format!("Invalid file mode: {}", mode)),
        };
        file.map_err(|e| format!("Failed to open '{}': {}", path, e))
    }

    pub(crate) fn read_file_blocking(
        file: &mut std::fs::File,
        max_bytes: i64,
    ) -> Result<String, String> {
        use std::io::Read;
        let mut buffer = vec![0u8; max_bytes.clamp(0, 1024 * 1024) as usize]; // cap at 1MB
        let bytes_read = file
            .read(&mut buffer)
            .map_err(|e| format!("Read error: {}", e))?;
        buffer.truncate(bytes_read);
        String::from_utf8(buffer).map_err(|e| format!("UTF-8 decode error: {}", e))
    }

    pub(crate) fn write_file_blocking(file: &mut std::fs::File, data: &str) -> Result<i64, String> {
        use std::io::Write;
        file.write(data.as_bytes())
            .map(|n| n as i64)
            .map_err(|e| format!("Write error: {}", e))
    }

    pub(crate) fn os_remove_all_blocking(path: &str) -> bool {
        std::fs::remove_dir_all(path).is_ok()
    }

    pub(crate) fn os_listdir_blocking(path: &str) -> Vec<String> {
        std::fs::read_dir(path)
            .map(|entries| {
                entries
                    .filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) fn os_copy_blocking(from: &str, to: &str) -> bool {
        std::fs::copy(from, to).is_ok()
    }

    pub(crate) fn tcp_connect_blocking(host: &str, port: i64) -> Option<std::net::TcpStream> {
        use std::net::{TcpStream, ToSocketAddrs};
        let addr = format!("{}:{}", host, port);
        let socket_addr = addr.to_socket_addrs().ok()?.next()?;
        let stream =
            TcpStream::connect_timeout(&socket_addr, std::time::Duration::from_secs(2)).ok()?;
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(30)))
            .ok();
        stream
            .set_write_timeout(Some(std::time::Duration::from_secs(30)))
            .ok();
        Some(stream)
    }

    pub(crate) fn tcp_write_blocking(stream: &mut std::net::TcpStream, data: &str) -> i64 {
        use std::io::Write;
        match stream.write(data.as_bytes()) {
            Ok(n) => {
                stream.flush().ok();
                n as i64
            }
            Err(_) => -1,
        }
    }

    pub(crate) fn tcp_read_blocking(stream: &mut std::net::TcpStream, max_bytes: i64) -> String {
        use std::io::Read;
        let mut buffer = vec![0u8; max_bytes.clamp(0, 65536) as usize];
        match stream.read(&mut buffer) {
            Ok(n) => {
                buffer.truncate(n);
                String::from_utf8_lossy(&buffer).to_string()
            }
            Err(_) => String::new(),
        }
    }

    pub(crate) fn dns_lookup_blocking(hostname: &str) -> String {
        use std::net::ToSocketAddrs;
        let addr = format!("{}:80", hostname);
        match addr.to_socket_addrs() {
            Ok(mut addrs) => addrs.next().map(|a| a.ip().to_string()).unwrap_or_default(),
            Err(_) => String::new(),
        }
    }

    fn http_agent() -> ureq::Agent {
        ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .http_status_as_error(false)
                .timeout_global(Some(Self::HTTP_GLOBAL_TIMEOUT))
                .timeout_resolve(Some(Self::HTTP_CONNECT_TIMEOUT))
                .timeout_connect(Some(Self::HTTP_CONNECT_TIMEOUT))
                .timeout_send_request(Some(Self::HTTP_GLOBAL_TIMEOUT))
                .timeout_send_body(Some(Self::HTTP_GLOBAL_TIMEOUT))
                .timeout_recv_response(Some(Self::HTTP_GLOBAL_TIMEOUT))
                .timeout_recv_body(Some(Self::HTTP_GLOBAL_TIMEOUT))
                .build(),
        )
    }

    fn read_http_body(response: &mut ureq::http::Response<ureq::Body>) -> String {
        response
            .body_mut()
            .with_config()
            .limit(Self::HTTP_MAX_RESPONSE_BODY_BYTES)
            .lossy_utf8(true)
            .read_to_string()
            .unwrap_or_default()
    }

    fn format_headers(headers: &ureq::http::HeaderMap) -> String {
        headers
            .iter()
            .map(|(name, value)| format!("{}: {}", name, value.to_str().unwrap_or("")))
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub(crate) fn http_get_blocking(url: &str) -> Result<(i64, String, String), String> {
        let req = ureq::http::Request::get(url)
            .body(())
            .map_err(|e| format!("Invalid request: {}", e))?;
        let mut resp = Self::http_agent()
            .run(req)
            .map_err(|e| format!("HTTP error: {}", e))?;
        let status = resp.status().as_u16() as i64;
        let headers = Self::format_headers(resp.headers());
        let body = Self::read_http_body(&mut resp);
        Ok((status, headers, body))
    }

    pub(crate) fn http_post_blocking(
        url: &str,
        body: &str,
        content_type: &str,
    ) -> Result<(i64, String, String), String> {
        let req = ureq::http::Request::post(url)
            .header("Content-Type", content_type)
            .body(body.to_string())
            .map_err(|e| format!("Invalid request: {}", e))?;
        let mut resp = Self::http_agent()
            .run(req)
            .map_err(|e| format!("HTTP error: {}", e))?;
        let status = resp.status().as_u16() as i64;
        let headers = Self::format_headers(resp.headers());
        let resp_body = Self::read_http_body(&mut resp);
        Ok((status, headers, resp_body))
    }

    pub(crate) fn http_request_with_headers(
        method: &str,
        url: &str,
        body: &str,
        headers: &[(String, String)],
    ) -> Result<(i64, String, String), String> {
        let mut builder = ureq::http::Request::builder().method(method).uri(url);
        for (name, value) in headers {
            if let (Ok(name), Ok(value)) = (
                name.parse::<ureq::http::HeaderName>(),
                value.parse::<ureq::http::HeaderValue>(),
            ) {
                builder = builder.header(name, value);
            }
        }
        let req = builder
            .body(body.to_string())
            .map_err(|e| format!("Invalid request: {}", e))?;
        let mut resp = Self::http_agent()
            .run(req)
            .map_err(|e| format!("HTTP error: {}", e))?;
        let status = resp.status().as_u16() as i64;
        let resp_headers = Self::format_headers(resp.headers());
        let resp_body = Self::read_http_body(&mut resp);
        Ok((status, resp_headers, resp_body))
    }

    pub(crate) fn http_request_blocking(
        method: &str,
        url: &str,
        headers_str: &str,
        body: &str,
    ) -> Result<(i64, String), String> {
        let headers = parse_header_lines(headers_str);
        Self::http_request_with_headers(method, url, body, &headers)
            .map(|(status, _headers, resp_body)| (status, resp_body))
    }
}

#[cfg(feature = "std")]
impl Default for StdPlatform {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "std")]
impl Platform for StdPlatform {
    fn print(&mut self, text: &str) {
        print!("{}", text);
    }

    fn println(&mut self, text: &str) {
        println!("{}", text);
    }

    fn read_line(&mut self) -> Result<String, String> {
        let mut line = String::new();
        std::io::stdin()
            .read_line(&mut line)
            .map_err(|e| e.to_string())?;
        Ok(line.trim_end().to_string())
    }

    fn current_time_millis(&self) -> i64 {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }

    fn current_time_secs(&self) -> i64 {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }

    fn current_time_micros(&self) -> i64 {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_micros() as i64)
            .unwrap_or(0)
    }

    fn current_time_nanos(&self) -> i64 {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as i64)
            .unwrap_or(0)
    }

    fn timezone_offset_minutes(&self) -> i64 {
        use chrono::Local;
        Local::now().offset().local_minus_utc() as i64 / 60
    }

    fn sleep_millis(&self, millis: i64) {
        Self::sleep_blocking(millis);
    }

    fn fill_random(&mut self, buf: &mut [u8]) -> Result<(), String> {
        getrandom::getrandom(buf).map_err(|e| format!("Failed to get random bytes from OS: {}", e))
    }

    fn env_get(&self, name: &str) -> Option<String> {
        if !self.sandbox.allow_env {
            return None;
        }
        std::env::var(name).ok()
    }

    fn env_args(&self) -> Vec<String> {
        if !self.sandbox.allow_env {
            return Vec::new();
        }
        std::env::args().collect()
    }

    fn env_all(&self) -> Vec<(String, String)> {
        if !self.sandbox.allow_env {
            return Vec::new();
        }
        std::env::vars().collect()
    }

    fn env_exe(&self) -> String {
        if !self.sandbox.allow_env {
            return String::new();
        }
        std::env::current_exe()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default()
    }

    fn env_temp_dir(&self) -> String {
        if !self.sandbox.allow_env {
            return String::new();
        }
        std::env::temp_dir().to_string_lossy().to_string()
    }

    fn env_home_dir(&self) -> String {
        if !self.sandbox.allow_env {
            return String::new();
        }
        dirs::home_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default()
    }

    fn file_open(&mut self, path: &str, mode: i64) -> Result<FileHandle, String> {
        if !self.sandbox.allow_fs {
            return Err("sandbox: filesystem access is disabled".to_string());
        }
        let file = Self::open_file_blocking(path, mode)?;
        let fd = self.alloc_fd();
        self.insert_file(fd, file);
        Ok(fd)
    }

    fn file_read(&mut self, fd: FileHandle, max_bytes: i64) -> Result<String, String> {
        if !self.sandbox.allow_fs {
            return Err("sandbox: filesystem access is disabled".to_string());
        }
        let file = self
            .files
            .get_mut(&fd)
            .ok_or_else(|| format!("Invalid file handle: {}", fd))?;
        Self::read_file_blocking(file, max_bytes)
    }

    fn file_write(&mut self, fd: FileHandle, data: &str) -> Result<i64, String> {
        if !self.sandbox.allow_fs {
            return Err("sandbox: filesystem access is disabled".to_string());
        }
        let file = self
            .files
            .get_mut(&fd)
            .ok_or_else(|| format!("Invalid file handle: {}", fd))?;
        Self::write_file_blocking(file, data)
    }

    fn file_close(&mut self, fd: FileHandle) -> Result<(), String> {
        if !self.sandbox.allow_fs {
            return Err("sandbox: filesystem access is disabled".to_string());
        }
        self.files
            .remove(&fd)
            .ok_or_else(|| format!("Invalid file handle: {}", fd))?;
        Ok(())
    }

    fn file_exists(&self, path: &str) -> bool {
        if !self.sandbox.allow_fs {
            return false;
        }
        std::path::Path::new(path).exists()
    }

    fn file_size(&self, path: &str) -> Result<i64, String> {
        if !self.sandbox.allow_fs {
            return Err("sandbox: filesystem access is disabled".to_string());
        }
        std::fs::metadata(path)
            .map(|m| m.len() as i64)
            .map_err(|e| format!("Failed to get file size: {}", e))
    }

    fn file_seek(&mut self, fd: FileHandle, offset: i64, whence: i64) -> Result<i64, String> {
        use std::io::{Seek, SeekFrom};
        if !self.sandbox.allow_fs {
            return Err("sandbox: filesystem access is disabled".to_string());
        }
        let file = self
            .files
            .get_mut(&fd)
            .ok_or_else(|| format!("Invalid file handle: {}", fd))?;

        let pos = match whence {
            0 => SeekFrom::Start(offset as u64), // SEEK_SET
            1 => SeekFrom::Current(offset),      // SEEK_CUR
            2 => SeekFrom::End(offset),          // SEEK_END
            _ => return Err(format!("Invalid seek whence: {}", whence)),
        };

        file.seek(pos)
            .map(|p| p as i64)
            .map_err(|e| format!("Seek error: {}", e))
    }

    fn os_getcwd(&self) -> String {
        if !self.sandbox.allow_fs {
            return String::new();
        }
        std::env::current_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default()
    }

    fn os_chdir(&mut self, path: &str) -> bool {
        if !self.sandbox.allow_fs {
            return false;
        }
        std::env::set_current_dir(path).is_ok()
    }

    fn os_mkdir(&mut self, path: &str) -> bool {
        if !self.sandbox.allow_fs {
            return false;
        }
        std::fs::create_dir(path).is_ok()
    }

    fn os_mkdir_all(&mut self, path: &str) -> bool {
        if !self.sandbox.allow_fs {
            return false;
        }
        std::fs::create_dir_all(path).is_ok()
    }

    fn os_rmdir(&mut self, path: &str) -> bool {
        if !self.sandbox.allow_fs {
            return false;
        }
        std::fs::remove_dir(path).is_ok()
    }

    fn os_remove(&mut self, path: &str) -> bool {
        if !self.sandbox.allow_fs {
            return false;
        }
        std::fs::remove_file(path).is_ok()
    }

    fn os_remove_all(&mut self, path: &str) -> bool {
        if !self.sandbox.allow_fs {
            return false;
        }
        Self::os_remove_all_blocking(path)
    }

    fn os_listdir(&self, path: &str) -> Vec<String> {
        if !self.sandbox.allow_fs {
            return Vec::new();
        }
        Self::os_listdir_blocking(path)
    }

    fn os_is_dir(&self, path: &str) -> bool {
        if !self.sandbox.allow_fs {
            return false;
        }
        std::path::Path::new(path).is_dir()
    }

    fn os_is_file(&self, path: &str) -> bool {
        if !self.sandbox.allow_fs {
            return false;
        }
        std::path::Path::new(path).is_file()
    }

    fn os_rename(&mut self, from: &str, to: &str) -> bool {
        if !self.sandbox.allow_fs {
            return false;
        }
        std::fs::rename(from, to).is_ok()
    }

    fn os_copy(&mut self, from: &str, to: &str) -> bool {
        if !self.sandbox.allow_fs {
            return false;
        }
        Self::os_copy_blocking(from, to)
    }

    fn tcp_connect(&mut self, host: &str, port: i64) -> i64 {
        if !self.sandbox.allow_net {
            return -1;
        }
        match Self::tcp_connect_blocking(host, port) {
            Some(stream) => {
                let id = self.alloc_socket_id();
                self.insert_socket(id, stream);
                id
            }
            None => -1,
        }
    }

    fn tcp_write(&mut self, socket_id: i64, data: &str) -> i64 {
        if !self.sandbox.allow_net {
            return -1;
        }
        match self.tcp_sockets.get_mut(&socket_id) {
            Some(stream) => Self::tcp_write_blocking(stream, data),
            None => -1,
        }
    }

    fn tcp_read(&mut self, socket_id: i64, max_bytes: i64) -> String {
        if !self.sandbox.allow_net {
            return String::new();
        }
        match self.tcp_sockets.get_mut(&socket_id) {
            Some(stream) => Self::tcp_read_blocking(stream, max_bytes),
            None => String::new(),
        }
    }

    fn tcp_read_line(&mut self, socket_id: i64) -> String {
        use std::io::{BufRead, BufReader};
        if !self.sandbox.allow_net {
            return String::new();
        }
        if let Some(stream) = self.tcp_sockets.get_mut(&socket_id) {
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(_) => line,
                Err(_) => String::new(),
            }
        } else {
            String::new()
        }
    }

    fn tcp_close(&mut self, socket_id: i64) -> bool {
        if !self.sandbox.allow_net {
            return false;
        }
        self.tcp_sockets.remove(&socket_id).is_some()
    }

    fn dns_lookup(&self, hostname: &str) -> String {
        if !self.sandbox.allow_net {
            return String::new();
        }
        Self::dns_lookup_blocking(hostname)
    }

    fn http_get(&self, url: &str) -> Result<(i64, String, String), String> {
        if !self.sandbox.allow_net {
            return Err("sandbox: network access is disabled".to_string());
        }
        Self::http_get_blocking(url)
    }

    fn http_post(
        &self,
        url: &str,
        body: &str,
        content_type: &str,
    ) -> Result<(i64, String, String), String> {
        if !self.sandbox.allow_net {
            return Err("sandbox: network access is disabled".to_string());
        }
        Self::http_post_blocking(url, body, content_type)
    }

    fn http_request(
        &self,
        method: &str,
        url: &str,
        body: &str,
        headers: &[(String, String)],
    ) -> Result<(i64, String, String), String> {
        if !self.sandbox.allow_net {
            return Err("sandbox: network access is disabled".to_string());
        }
        Self::http_request_with_headers(method, url, body, headers)
    }
}

/// Parse newline-delimited `Name: value` HTTP headers into pairs.
pub(crate) fn parse_header_lines(headers_str: &str) -> Vec<(String, String)> {
    headers_str
        .lines()
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            let name = name.trim();
            let value = value.trim();
            if name.is_empty() {
                return None;
            }
            Some((String::from(name), String::from(value)))
        })
        .collect()
}
