//! Lira Runtime
//!
//! Built-in functions and system call bindings.
//! Portable primitives (strings, math, JSON, base64, cryptographic hashes,
//! URL encoding, calendar formatting, UUID) run in `#![no_std]` + `alloc`.
//! Host-OS facilities (console I/O, clocks, sleep, randomness, environment,
//! filesystem, networking, HTTP) delegate through [`Platform`].

pub(crate) mod calendar;
mod json;
pub(crate) mod math;
#[cfg(feature = "std")]
mod regex_ops;

use crate::collections::{HashMap, HashSet};
#[cfg(feature = "std")]
use crate::platform::StdPlatform;
use crate::platform::{parse_header_lines, NoopPlatform, Platform};
use crate::value::Value;
use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;
use md5::{Digest, Md5};
use sha1::Sha1;
use sha2::{Sha256, Sha512};

pub use crate::platform::{FileHandle, SandboxPolicy};

enum PlatformBackend {
    #[cfg(feature = "std")]
    Std(StdPlatform),
    Custom(Box<dyn Platform>),
}

impl PlatformBackend {
    #[inline]
    fn as_platform(&self) -> &dyn Platform {
        match self {
            #[cfg(feature = "std")]
            Self::Std(p) => p,
            Self::Custom(p) => p.as_ref(),
        }
    }

    #[inline]
    fn as_platform_mut(&mut self) -> &mut dyn Platform {
        match self {
            #[cfg(feature = "std")]
            Self::Std(p) => p,
            Self::Custom(p) => p.as_mut(),
        }
    }
}

/// Runtime context for built-in function calls.
pub struct Runtime {
    /// Pluggable host platform backend.
    ///
    /// Stored behind `RefCell` so `&self` runtime methods can invoke `&mut self`
    /// `Platform` methods (e.g. stateful PRNGs, virtual filesystems, console
    /// buffers) without breaking existing callers. No `Platform` method receives
    /// a handle back to `Runtime`, so borrows never nest.
    platform: RefCell<PlatformBackend>,
    /// Per-VM environment overrides (`Some(v)` = set, `None` = removed).
    env_overrides: HashMap<String, Option<String>>,
    /// Sandbox capability policy restricting host FS, network, and env access.
    sandbox: SandboxPolicy,
}

impl Runtime {
    /// Create a runtime backed by [`StdPlatform`] under `feature = "std"` or
    /// [`NoopPlatform`] under `not(feature = "std")`.
    pub fn new() -> Self {
        #[cfg(feature = "std")]
        let backend = PlatformBackend::Std(StdPlatform::new());
        #[cfg(not(feature = "std"))]
        let backend = PlatformBackend::Custom(Box::new(NoopPlatform));

        Self {
            platform: RefCell::new(backend),
            env_overrides: HashMap::new(),
            sandbox: SandboxPolicy::unrestricted(),
        }
    }

    /// Create a runtime backed by an embedder-supplied [`Platform`].
    pub fn with_platform(platform: Box<dyn Platform>) -> Self {
        Self {
            platform: RefCell::new(PlatformBackend::Custom(platform)),
            env_overrides: HashMap::new(),
            sandbox: SandboxPolicy::unrestricted(),
        }
    }

    /// Create a runtime backed by [`NoopPlatform`].
    pub fn noop() -> Self {
        Self::with_platform(Box::new(NoopPlatform))
    }

    /// Whether the underlying platform is the default host `StdPlatform` and
    /// therefore eligible for `io_pool` thread-pool offloading in fiber mode.
    #[cfg(feature = "std")]
    pub(crate) fn supports_io_offload(&self) -> bool {
        matches!(&*self.platform.borrow(), PlatformBackend::Std(_))
    }

    /// Get the active sandbox capability policy.
    pub fn sandbox_policy(&self) -> SandboxPolicy {
        self.sandbox
    }

    /// Set the sandbox capability policy for this runtime.
    pub fn set_sandbox_policy(&mut self, policy: SandboxPolicy) {
        self.sandbox = policy;
        #[cfg(feature = "std")]
        if let PlatformBackend::Std(std_platform) = &mut *self.platform.borrow_mut() {
            std_platform.set_sandbox_policy(policy);
        }
    }

    /// Whether `name` has an explicit per-VM override (set or removed by the
    /// script or host caller).
    pub(crate) fn has_env_override(&self, name: &str) -> bool {
        self.env_overrides.contains_key(name)
    }

    // ========================================================================
    // Console I/O
    // ========================================================================

    /// Write raw text to the platform console without a trailing newline.
    pub fn print_str(&mut self, text: &str) {
        self.platform.borrow_mut().as_platform_mut().print(text);
    }

    /// Write raw text to the platform console followed by a newline.
    pub fn println_str(&mut self, text: &str) {
        self.platform.borrow_mut().as_platform_mut().println(text);
    }

    /// Print a value to the platform console.
    pub fn print(&mut self, value: &Value) {
        let rendered = value.to_string();
        self.print_str(&rendered);
    }

    /// Print a value with a trailing newline.
    pub fn println(&mut self, value: &Value) {
        let rendered = value.to_string();
        self.println_str(&rendered);
    }

    /// Read a line from the platform console input.
    pub fn read_line(&self) -> Result<String, String> {
        self.platform.borrow_mut().as_platform_mut().read_line()
    }

    // ========================================================================
    // Clocks, Sleep & Calendar
    // ========================================================================

    /// Get current time in milliseconds since Unix epoch.
    pub fn current_time_millis(&self) -> i64 {
        self.platform.borrow().as_platform().current_time_millis()
    }

    /// Sleep for the given number of milliseconds.
    pub fn sleep(&self, millis: i64) {
        if millis > 0 {
            self.platform.borrow().as_platform().sleep_millis(millis);
        }
    }

    /// Get current time in seconds since Unix epoch.
    pub fn current_time_secs(&self) -> i64 {
        self.platform.borrow().as_platform().current_time_secs()
    }

    /// Get current time in microseconds since Unix epoch.
    pub fn current_time_micros(&self) -> i64 {
        self.platform.borrow().as_platform().current_time_micros()
    }

    /// Get current time in nanoseconds since Unix epoch.
    pub fn current_time_nanos(&self) -> i64 {
        self.platform.borrow().as_platform().current_time_nanos()
    }

    /// Format timestamp as ISO 8601 / RFC 3339 string.
    pub fn time_format_iso(&self, timestamp_ms: i64) -> String {
        #[cfg(feature = "std")]
        {
            use chrono::DateTime;
            DateTime::from_timestamp_millis(timestamp_ms)
                .map(|dt| dt.to_rfc3339())
                .unwrap_or_default()
        }
        #[cfg(not(feature = "std"))]
        {
            calendar::format_iso(timestamp_ms)
        }
    }

    /// Format timestamp with custom format string.
    /// Returns an empty string if the timestamp is out of range or the format
    /// string is invalid.
    pub fn time_format(&self, timestamp_ms: i64, format: &str) -> String {
        #[cfg(feature = "std")]
        {
            use chrono::DateTime;
            use core::fmt::Write;
            DateTime::from_timestamp_millis(timestamp_ms)
                .and_then(|dt| {
                    let mut out = String::new();
                    write!(&mut out, "{}", dt.format(format)).ok().map(|()| out)
                })
                .unwrap_or_default()
        }
        #[cfg(not(feature = "std"))]
        {
            calendar::format_strftime(timestamp_ms, format)
        }
    }

    /// Parse ISO 8601 / RFC 3339 string to timestamp in milliseconds.
    pub fn time_parse_iso(&self, s: &str) -> i64 {
        #[cfg(feature = "std")]
        {
            use chrono::DateTime;
            DateTime::parse_from_rfc3339(s)
                .map(|dt| dt.timestamp_millis())
                .unwrap_or(0)
        }
        #[cfg(not(feature = "std"))]
        {
            calendar::parse_iso(s)
        }
    }

    /// Get local timezone offset in minutes from UTC.
    pub fn time_timezone_offset(&self) -> i64 {
        self.platform
            .borrow()
            .as_platform()
            .timezone_offset_minutes()
    }

    /// Get date components from timestamp `(year, month, day, hour, minute, second)`.
    pub fn time_components(&self, timestamp_ms: i64) -> Vec<i64> {
        #[cfg(feature = "std")]
        {
            use chrono::{DateTime, Datelike, Timelike};
            DateTime::from_timestamp_millis(timestamp_ms)
                .map(|dt| {
                    vec![
                        dt.year() as i64,
                        dt.month() as i64,
                        dt.day() as i64,
                        dt.hour() as i64,
                        dt.minute() as i64,
                        dt.second() as i64,
                    ]
                })
                .unwrap_or_else(|| vec![0; 6])
        }
        #[cfg(not(feature = "std"))]
        {
            calendar::components(timestamp_ms)
        }
    }

    /// Create timestamp from date components `(year, month, day, hour, minute, second)`.
    pub fn time_from_components(
        &self,
        year: i64,
        month: i64,
        day: i64,
        hour: i64,
        min: i64,
        sec: i64,
    ) -> i64 {
        #[cfg(feature = "std")]
        {
            use chrono::{TimeZone, Utc};
            // Fail closed (return 0, matching a `timegm` failure and the native
            // backend) rather than truncating a component that cannot be held by
            // the underlying narrow chrono types. Without this, an extreme `year`
            // (e.g. i64::MIN) would silently become a plausible but wrong date.
            let Ok(year) = i32::try_from(year) else {
                return 0;
            };
            let Ok(month) = u32::try_from(month) else {
                return 0;
            };
            let Ok(day) = u32::try_from(day) else {
                return 0;
            };
            let Ok(hour) = u32::try_from(hour) else {
                return 0;
            };
            let Ok(min) = u32::try_from(min) else {
                return 0;
            };
            let Ok(sec) = u32::try_from(sec) else {
                return 0;
            };
            Utc.with_ymd_and_hms(year, month, day, hour, min, sec)
                .single()
                .map(|dt| dt.timestamp_millis())
                .unwrap_or(0)
        }
        #[cfg(not(feature = "std"))]
        {
            calendar::from_components(year, month, day, hour, min, sec)
        }
    }

    // ========================================================================
    // Handle registry & blocking helpers for the I/O offload pool (`std` only)
    // ========================================================================

    #[cfg(feature = "std")]
    pub(crate) fn alloc_fd(&mut self) -> FileHandle {
        match &mut *self.platform.borrow_mut() {
            PlatformBackend::Std(std_platform) => std_platform.alloc_fd(),
            PlatformBackend::Custom(_) => -1,
        }
    }

    #[cfg(feature = "std")]
    pub(crate) fn checkout_file(&mut self, fd: FileHandle) -> Option<std::fs::File> {
        match &mut *self.platform.borrow_mut() {
            PlatformBackend::Std(std_platform) => std_platform.checkout_file(fd),
            PlatformBackend::Custom(_) => None,
        }
    }

    #[cfg(feature = "std")]
    pub(crate) fn insert_file(&mut self, fd: FileHandle, file: std::fs::File) {
        if let PlatformBackend::Std(std_platform) = &mut *self.platform.borrow_mut() {
            std_platform.insert_file(fd, file);
        }
    }

    #[cfg(feature = "std")]
    pub(crate) fn alloc_socket_id(&mut self) -> i64 {
        match &mut *self.platform.borrow_mut() {
            PlatformBackend::Std(std_platform) => std_platform.alloc_socket_id(),
            PlatformBackend::Custom(_) => -1,
        }
    }

    #[cfg(feature = "std")]
    pub(crate) fn checkout_socket(&mut self, id: i64) -> Option<std::net::TcpStream> {
        match &mut *self.platform.borrow_mut() {
            PlatformBackend::Std(std_platform) => std_platform.checkout_socket(id),
            PlatformBackend::Custom(_) => None,
        }
    }

    #[cfg(feature = "std")]
    pub(crate) fn insert_socket(&mut self, id: i64, stream: std::net::TcpStream) {
        if let PlatformBackend::Std(std_platform) = &mut *self.platform.borrow_mut() {
            std_platform.insert_socket(id, stream);
        }
    }

    #[cfg(feature = "std")]
    pub(crate) fn sleep_blocking(millis: i64) {
        StdPlatform::sleep_blocking(millis);
    }

    #[cfg(feature = "std")]
    pub(crate) fn open_file_blocking(path: &str, mode: i64) -> Result<std::fs::File, String> {
        StdPlatform::open_file_blocking(path, mode)
    }

    #[cfg(feature = "std")]
    pub(crate) fn read_file_blocking(
        file: &mut std::fs::File,
        max_bytes: i64,
    ) -> Result<String, String> {
        StdPlatform::read_file_blocking(file, max_bytes)
    }

    #[cfg(feature = "std")]
    pub(crate) fn write_file_blocking(file: &mut std::fs::File, data: &str) -> Result<i64, String> {
        StdPlatform::write_file_blocking(file, data)
    }

    #[cfg(feature = "std")]
    pub(crate) fn os_remove_all_blocking(path: &str) -> bool {
        StdPlatform::os_remove_all_blocking(path)
    }

    #[cfg(feature = "std")]
    pub(crate) fn os_listdir_blocking(path: &str) -> Vec<String> {
        StdPlatform::os_listdir_blocking(path)
    }

    #[cfg(feature = "std")]
    pub(crate) fn os_copy_blocking(from: &str, to: &str) -> bool {
        StdPlatform::os_copy_blocking(from, to)
    }

    #[cfg(feature = "std")]
    pub(crate) fn tcp_connect_blocking(host: &str, port: i64) -> Option<std::net::TcpStream> {
        StdPlatform::tcp_connect_blocking(host, port)
    }

    #[cfg(feature = "std")]
    pub(crate) fn tcp_write_blocking(stream: &mut std::net::TcpStream, data: &str) -> i64 {
        StdPlatform::tcp_write_blocking(stream, data)
    }

    #[cfg(feature = "std")]
    pub(crate) fn tcp_read_blocking(stream: &mut std::net::TcpStream, max_bytes: i64) -> String {
        StdPlatform::tcp_read_blocking(stream, max_bytes)
    }

    #[cfg(feature = "std")]
    pub(crate) fn dns_lookup_blocking(hostname: &str) -> String {
        StdPlatform::dns_lookup_blocking(hostname)
    }

    #[cfg(feature = "std")]
    pub(crate) fn http_get_blocking(url: &str) -> Result<(i64, String, String), String> {
        StdPlatform::http_get_blocking(url)
    }

    #[cfg(feature = "std")]
    pub(crate) fn http_post_blocking(
        url: &str,
        body: &str,
        content_type: &str,
    ) -> Result<(i64, String, String), String> {
        StdPlatform::http_post_blocking(url, body, content_type)
    }

    #[cfg(feature = "std")]
    pub(crate) fn http_request_blocking(
        method: &str,
        url: &str,
        headers_str: &str,
        body: &str,
    ) -> Result<(i64, String), String> {
        StdPlatform::http_request_blocking(method, url, headers_str, body)
    }

    // ========================================================================
    // File I/O Operations
    // ========================================================================

    /// Open a file and return a handle.
    /// mode: 0 = read, 1 = write, 2 = append, 3 = read+write
    pub fn file_open(&mut self, path: &str, mode: i64) -> Result<FileHandle, String> {
        if !self.sandbox.allow_fs {
            return Err("sandbox: filesystem access is disabled".to_string());
        }
        self.platform
            .borrow_mut()
            .as_platform_mut()
            .file_open(path, mode)
    }

    /// Read bytes from file into a string (up to `max_bytes`).
    pub fn file_read(&mut self, fd: FileHandle, max_bytes: i64) -> Result<String, String> {
        if !self.sandbox.allow_fs {
            return Err("sandbox: filesystem access is disabled".to_string());
        }
        self.platform
            .borrow_mut()
            .as_platform_mut()
            .file_read(fd, max_bytes)
    }

    /// Write a string to a file, returning bytes written.
    pub fn file_write(&mut self, fd: FileHandle, data: &str) -> Result<i64, String> {
        if !self.sandbox.allow_fs {
            return Err("sandbox: filesystem access is disabled".to_string());
        }
        self.platform
            .borrow_mut()
            .as_platform_mut()
            .file_write(fd, data)
    }

    /// Close a file handle.
    pub fn file_close(&mut self, fd: FileHandle) -> Result<(), String> {
        if !self.sandbox.allow_fs {
            return Err("sandbox: filesystem access is disabled".to_string());
        }
        self.platform.borrow_mut().as_platform_mut().file_close(fd)
    }

    /// Check if a file exists.
    pub fn file_exists(&self, path: &str) -> bool {
        if !self.sandbox.allow_fs {
            return false;
        }
        self.platform.borrow().as_platform().file_exists(path)
    }

    /// Get file size in bytes.
    pub fn file_size(&self, path: &str) -> Result<i64, String> {
        if !self.sandbox.allow_fs {
            return Err("sandbox: filesystem access is disabled".to_string());
        }
        self.platform.borrow().as_platform().file_size(path)
    }

    /// Seek in file, returning new position.
    pub fn file_seek(&mut self, fd: FileHandle, offset: i64, whence: i64) -> Result<i64, String> {
        if !self.sandbox.allow_fs {
            return Err("sandbox: filesystem access is disabled".to_string());
        }
        self.platform
            .borrow_mut()
            .as_platform_mut()
            .file_seek(fd, offset, whence)
    }

    // ========================================================================
    // Environment Operations
    // ========================================================================

    /// Get an environment variable.
    pub fn env_get(&self, name: &str) -> Option<String> {
        match self.env_overrides.get(name) {
            Some(value) => value.clone(),
            None if self.sandbox.allow_env => self.platform.borrow().as_platform().env_get(name),
            None => None,
        }
    }

    /// Override an environment value for this runtime instance only.
    pub(crate) fn set_env_override(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.env_overrides.insert(name.into(), Some(value.into()));
    }

    /// Get command line arguments.
    pub fn env_args(&self) -> Vec<String> {
        if !self.sandbox.allow_env {
            return Vec::new();
        }
        self.platform.borrow().as_platform().env_args()
    }

    /// Set environment variable (isolated to this Runtime instance).
    pub fn env_set(&mut self, name: &str, value: &str) -> bool {
        if name.is_empty() || name.contains('=') || name.contains('\0') || value.contains('\0') {
            return false;
        }
        self.env_overrides
            .insert(name.to_string(), Some(value.to_string()));
        true
    }

    /// Remove environment variable (isolated to this Runtime instance).
    pub fn env_remove(&mut self, name: &str) -> bool {
        if name.is_empty() || name.contains('=') || name.contains('\0') {
            return false;
        }
        self.env_overrides.insert(name.to_string(), None);
        true
    }

    /// Get all environment variables as `key=value` pairs.
    pub fn env_all(&self) -> Vec<String> {
        let mut vars: HashMap<String, String> = if self.sandbox.allow_env {
            self.platform
                .borrow()
                .as_platform()
                .env_all()
                .into_iter()
                .collect()
        } else {
            HashMap::new()
        };
        for (k, v) in &self.env_overrides {
            match v {
                Some(val) => {
                    vars.insert(k.clone(), val.clone());
                }
                None => {
                    vars.remove(k);
                }
            }
        }
        vars.into_iter()
            .map(|(k, v)| format!("{}={}", k, v))
            .collect()
    }

    /// Get all environment variable names.
    pub fn env_keys(&self) -> Vec<String> {
        let mut keys: HashSet<String> = if self.sandbox.allow_env {
            self.platform
                .borrow()
                .as_platform()
                .env_all()
                .into_iter()
                .map(|(k, _)| k)
                .collect()
        } else {
            HashSet::new()
        };
        for (k, v) in &self.env_overrides {
            match v {
                Some(_) => {
                    keys.insert(k.clone());
                }
                None => {
                    keys.remove(k);
                }
            }
        }
        keys.into_iter().collect()
    }

    /// Check if environment variable exists.
    pub fn env_has(&self, name: &str) -> bool {
        match self.env_overrides.get(name) {
            Some(value) => value.is_some(),
            None if self.sandbox.allow_env => {
                self.platform.borrow().as_platform().env_get(name).is_some()
            }
            None => false,
        }
    }

    /// Get executable path.
    pub fn env_exe(&self) -> String {
        if !self.sandbox.allow_env {
            return String::new();
        }
        self.platform.borrow().as_platform().env_exe()
    }

    /// Get temp directory.
    pub fn env_temp_dir(&self) -> String {
        if !self.sandbox.allow_env {
            return String::new();
        }
        self.platform.borrow().as_platform().env_temp_dir()
    }

    /// Get home directory.
    pub fn env_home_dir(&self) -> String {
        if !self.sandbox.allow_env {
            return String::new();
        }
        self.platform.borrow().as_platform().env_home_dir()
    }

    // ========================================================================
    // Random Number Generation
    // ========================================================================

    /// Generate random bytes using the platform CSPRNG.
    ///
    /// Returns an empty vector if the platform does not provide randomness.
    pub fn random_bytes(&self, count: usize) -> Vec<u8> {
        let mut buf = vec![0u8; count];
        if self
            .platform
            .borrow_mut()
            .as_platform_mut()
            .fill_random(&mut buf)
            .is_err()
        {
            buf.clear();
        }
        buf
    }

    /// Generate random float in `[0.0, 1.0]` using the platform CSPRNG.
    pub fn random_float(&self) -> f64 {
        let mut buf = [0u8; 8];
        if self
            .platform
            .borrow_mut()
            .as_platform_mut()
            .fill_random(&mut buf)
            .is_err()
        {
            return 0.0;
        }
        (u64::from_le_bytes(buf) as f64) / (u64::MAX as f64)
    }

    /// Generate random integer in range `[min, max]` (inclusive), overflow-safe
    /// for the entire `i64` domain. When `min > max`, returns `min` (matching
    /// the native backend's contract). Computes the inclusive span in unsigned
    /// arithmetic so a full-domain request cannot overflow.
    pub fn random_int(&self, min: i64, max: i64) -> i64 {
        if max <= min {
            return min;
        }
        let lo = min as u64;
        let hi = max as u64;
        // hi > lo, so `hi - lo` is in [1, UINT64_MAX]; adding one wraps to 0
        // exactly for the full 2^64-domain, in which case every value is valid.
        let span = hi.wrapping_sub(lo).wrapping_add(1);
        let mut raw = [0u8; 8];
        if self
            .platform
            .borrow_mut()
            .as_platform_mut()
            .fill_random(&mut raw)
            .is_err()
        {
            return min;
        }
        let bits = u64::from_le_bytes(raw);
        if span == 0 {
            lo.wrapping_add(bits) as i64
        } else {
            lo.wrapping_add(bits % span) as i64
        }
    }

    // ========================================================================
    // String Operations
    // ========================================================================

    /// Get character code at index (returns -1 if out of bounds).
    pub fn str_char_code(&self, s: &str, index: i64) -> i64 {
        if index < 0 {
            return -1;
        }
        s.chars()
            .nth(index as usize)
            .map(|c| c as i64)
            .unwrap_or(-1)
    }

    /// Create a string from a character code.
    pub fn str_from_char_code(&self, code: i64) -> String {
        if !(0..=0x10FFFF).contains(&code) {
            return String::new();
        }
        char::from_u32(code as u32)
            .map(|c| c.to_string())
            .unwrap_or_default()
    }

    /// Convert string to uppercase.
    pub fn str_to_upper(&self, s: &str) -> String {
        s.to_uppercase()
    }

    /// Convert string to lowercase.
    pub fn str_to_lower(&self, s: &str) -> String {
        s.to_lowercase()
    }

    /// Get substring from start to end (exclusive).
    pub fn str_substring(&self, s: &str, start: i64, end: i64) -> String {
        let len = s.chars().count() as i64;
        let start = start.max(0).min(len) as usize;
        let end = end.max(0).min(len) as usize;
        if start >= end {
            return String::new();
        }
        s.chars().skip(start).take(end - start).collect()
    }

    /// Find first occurrence of substring (returns -1 if not found).
    pub fn str_index_of(&self, s: &str, substr: &str) -> i64 {
        if substr.is_empty() {
            return 0;
        }
        // Find byte position and convert to char position
        s.find(substr)
            .map(|byte_pos| s[..byte_pos].chars().count() as i64)
            .unwrap_or(-1)
    }

    /// Split string by delimiter.
    pub fn str_split(&self, s: &str, delimiter: &str) -> Vec<String> {
        if delimiter.is_empty() {
            // Split into individual characters
            s.chars().map(|c| c.to_string()).collect()
        } else {
            s.split(delimiter).map(|s| s.to_string()).collect()
        }
    }

    /// Trim whitespace from both ends.
    pub fn str_trim(&self, s: &str) -> String {
        s.trim().to_string()
    }

    /// Trim whitespace from start.
    pub fn str_trim_start(&self, s: &str) -> String {
        s.trim_start().to_string()
    }

    /// Trim whitespace from end.
    pub fn str_trim_end(&self, s: &str) -> String {
        s.trim_end().to_string()
    }

    // ========================================================================
    // Base64 Encoding/Decoding
    // ========================================================================

    /// Encode string to base64 (standard encoding).
    pub fn base64_encode(&self, input: &str) -> String {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        STANDARD.encode(input.as_bytes())
    }

    /// Decode base64 to string (standard encoding).
    pub fn base64_decode(&self, input: &str) -> Result<String, String> {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let bytes = STANDARD
            .decode(input)
            .map_err(|e| format!("Base64 decode error: {}", e))?;
        String::from_utf8(bytes).map_err(|e| format!("UTF-8 decode error: {}", e))
    }

    /// Encode string to base64 (URL-safe encoding).
    pub fn base64_encode_url(&self, input: &str) -> String {
        use base64::{engine::general_purpose::URL_SAFE, Engine as _};
        URL_SAFE.encode(input.as_bytes())
    }

    /// Decode URL-safe base64 to string.
    pub fn base64_decode_url(&self, input: &str) -> Result<String, String> {
        use base64::{engine::general_purpose::URL_SAFE, Engine as _};
        let bytes = URL_SAFE
            .decode(input)
            .map_err(|e| format!("Base64 decode error: {}", e))?;
        String::from_utf8(bytes).map_err(|e| format!("UTF-8 decode error: {}", e))
    }

    // ========================================================================
    // Cryptographic Hash Functions
    // ========================================================================

    /// Compute MD5 hash of string, return hex.
    pub fn hash_md5(&self, input: &str) -> String {
        let mut hasher = Md5::new();
        Digest::update(&mut hasher, input.as_bytes());
        hex::encode(hasher.finalize())
    }

    /// Compute SHA1 hash of string, return hex.
    pub fn hash_sha1(&self, input: &str) -> String {
        let mut hasher = Sha1::new();
        Digest::update(&mut hasher, input.as_bytes());
        hex::encode(hasher.finalize())
    }

    /// Compute SHA256 hash of string, return hex.
    pub fn hash_sha256(&self, input: &str) -> String {
        let mut hasher = Sha256::new();
        Digest::update(&mut hasher, input.as_bytes());
        hex::encode(hasher.finalize())
    }

    /// Compute SHA512 hash of string, return hex.
    pub fn hash_sha512(&self, input: &str) -> String {
        let mut hasher = Sha512::new();
        Digest::update(&mut hasher, input.as_bytes());
        hex::encode(hasher.finalize())
    }

    // ========================================================================
    // URL Encoding/Decoding
    // ========================================================================

    /// URL encode a string (percent-encoding).
    pub fn url_encode(&self, input: &str) -> String {
        let mut result = String::with_capacity(input.len() * 3);
        for byte in input.bytes() {
            match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    result.push(byte as char);
                }
                b' ' => result.push('+'),
                _ => {
                    result.push('%');
                    result.push_str(&format!("{:02X}", byte));
                }
            }
        }
        result
    }

    /// URL decode a string (percent-decoding).
    pub fn url_decode(&self, input: &str) -> String {
        fn hex_value(byte: u8) -> Option<u8> {
            match byte {
                b'0'..=b'9' => Some(byte - b'0'),
                b'a'..=b'f' => Some(byte - b'a' + 10),
                b'A'..=b'F' => Some(byte - b'A' + 10),
                _ => None,
            }
        }

        let bytes = input.as_bytes();
        let mut decoded = Vec::with_capacity(input.len());
        let mut index = 0;
        while index < bytes.len() {
            match bytes[index] {
                b'%' => {
                    let remaining = bytes.len() - index;
                    if remaining < 3 {
                        // Match the existing decoder contract: a malformed
                        // escape consumes the percent and any trailing digits.
                        break;
                    }
                    if let (Some(high), Some(low)) =
                        (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
                    {
                        decoded.push((high << 4) | low);
                    }
                    // Invalid hex escapes are consumed, but produce no byte.
                    index += 3;
                }
                b'+' => {
                    decoded.push(b' ');
                    index += 1;
                }
                byte => {
                    decoded.push(byte);
                    index += 1;
                }
            }
        }

        #[cfg(feature = "std")]
        {
            match String::from_utf8(decoded) {
                Ok(result) => result,
                Err(error) => {
                    eprintln!("url_decode error: UTF-8 decode error: {}", error);
                    String::new()
                }
            }
        }
        #[cfg(not(feature = "std"))]
        {
            String::from_utf8(decoded).unwrap_or_default()
        }
    }

    // ========================================================================
    // JSON Operations
    // ========================================================================

    /// Parse JSON string to Lira Value.
    pub fn json_parse(&self, json_str: &str) -> Result<Value, String> {
        json::parse(json_str)
    }

    /// Stringify Lira Value to JSON.
    pub fn json_stringify(&self, value: &Value) -> String {
        json::stringify(value, false)
    }

    /// Stringify with pretty printing.
    pub fn json_stringify_pretty(&self, value: &Value) -> String {
        json::stringify(value, true)
    }

    // ========================================================================
    // TCP Networking Operations
    // ========================================================================

    /// Connect to TCP server, returns socket id or -1 on error.
    pub fn tcp_connect(&mut self, host: &str, port: i64) -> i64 {
        if !self.sandbox.allow_net {
            return -1;
        }
        self.platform
            .borrow_mut()
            .as_platform_mut()
            .tcp_connect(host, port)
    }

    /// Write data to socket, returns bytes written or -1.
    pub fn tcp_write(&mut self, socket_id: i64, data: &str) -> i64 {
        if !self.sandbox.allow_net {
            return -1;
        }
        self.platform
            .borrow_mut()
            .as_platform_mut()
            .tcp_write(socket_id, data)
    }

    /// Read data from socket (up to `max_bytes`).
    pub fn tcp_read(&mut self, socket_id: i64, max_bytes: i64) -> String {
        if !self.sandbox.allow_net {
            return String::new();
        }
        self.platform
            .borrow_mut()
            .as_platform_mut()
            .tcp_read(socket_id, max_bytes)
    }

    /// Read a line from socket.
    pub fn tcp_read_line(&mut self, socket_id: i64) -> String {
        if !self.sandbox.allow_net {
            return String::new();
        }
        self.platform
            .borrow_mut()
            .as_platform_mut()
            .tcp_read_line(socket_id)
    }

    /// Close socket.
    pub fn tcp_close(&mut self, socket_id: i64) -> bool {
        if !self.sandbox.allow_net {
            return false;
        }
        self.platform
            .borrow_mut()
            .as_platform_mut()
            .tcp_close(socket_id)
    }

    /// DNS lookup - resolve hostname to IP.
    pub fn dns_lookup(&self, hostname: &str) -> String {
        if !self.sandbox.allow_net {
            return String::new();
        }
        self.platform.borrow().as_platform().dns_lookup(hostname)
    }

    // ========================================================================
    // OS Operations
    // ========================================================================

    /// Get current working directory.
    pub fn os_getcwd(&self) -> String {
        if !self.sandbox.allow_fs {
            return String::new();
        }
        self.platform.borrow().as_platform().os_getcwd()
    }

    /// Change current directory.
    pub fn os_chdir(&self, path: &str) -> bool {
        if !self.sandbox.allow_fs {
            return false;
        }
        self.platform.borrow_mut().as_platform_mut().os_chdir(path)
    }

    /// Create directory.
    pub fn os_mkdir(&self, path: &str) -> bool {
        if !self.sandbox.allow_fs {
            return false;
        }
        self.platform.borrow_mut().as_platform_mut().os_mkdir(path)
    }

    /// Create directory and parents.
    pub fn os_mkdir_all(&self, path: &str) -> bool {
        if !self.sandbox.allow_fs {
            return false;
        }
        self.platform
            .borrow_mut()
            .as_platform_mut()
            .os_mkdir_all(path)
    }

    /// Remove empty directory.
    pub fn os_rmdir(&self, path: &str) -> bool {
        if !self.sandbox.allow_fs {
            return false;
        }
        self.platform.borrow_mut().as_platform_mut().os_rmdir(path)
    }

    /// Remove file.
    pub fn os_remove(&self, path: &str) -> bool {
        if !self.sandbox.allow_fs {
            return false;
        }
        self.platform.borrow_mut().as_platform_mut().os_remove(path)
    }

    /// Remove directory and all contents.
    pub fn os_remove_all(&self, path: &str) -> bool {
        if !self.sandbox.allow_fs {
            return false;
        }
        self.platform
            .borrow_mut()
            .as_platform_mut()
            .os_remove_all(path)
    }

    /// List directory contents.
    pub fn os_listdir(&self, path: &str) -> Vec<String> {
        if !self.sandbox.allow_fs {
            return Vec::new();
        }
        self.platform.borrow().as_platform().os_listdir(path)
    }

    /// Check if path is a directory.
    pub fn os_is_dir(&self, path: &str) -> bool {
        if !self.sandbox.allow_fs {
            return false;
        }
        self.platform.borrow().as_platform().os_is_dir(path)
    }

    /// Check if path is a file.
    pub fn os_is_file(&self, path: &str) -> bool {
        if !self.sandbox.allow_fs {
            return false;
        }
        self.platform.borrow().as_platform().os_is_file(path)
    }

    /// Rename/move file or directory.
    pub fn os_rename(&self, from: &str, to: &str) -> bool {
        if !self.sandbox.allow_fs {
            return false;
        }
        self.platform
            .borrow_mut()
            .as_platform_mut()
            .os_rename(from, to)
    }

    /// Copy file.
    pub fn os_copy(&self, from: &str, to: &str) -> bool {
        if !self.sandbox.allow_fs {
            return false;
        }
        self.platform
            .borrow_mut()
            .as_platform_mut()
            .os_copy(from, to)
    }

    // ========================================================================
    // Math Functions
    // ========================================================================

    /// Square root.
    pub fn math_sqrt(&self, x: f64) -> f64 {
        math::sqrt(x)
    }

    /// Power function.
    pub fn math_pow(&self, base: f64, exp: f64) -> f64 {
        math::powf(base, exp)
    }

    /// Exponential (`e^x`).
    pub fn math_exp(&self, x: f64) -> f64 {
        math::exp(x)
    }

    /// Natural logarithm.
    pub fn math_ln(&self, x: f64) -> f64 {
        math::ln(x)
    }

    /// Base-10 logarithm.
    pub fn math_log10(&self, x: f64) -> f64 {
        math::log10(x)
    }

    /// Base-2 logarithm.
    pub fn math_log2(&self, x: f64) -> f64 {
        math::log2(x)
    }

    /// Sine.
    pub fn math_sin(&self, x: f64) -> f64 {
        math::sin(x)
    }

    /// Cosine.
    pub fn math_cos(&self, x: f64) -> f64 {
        math::cos(x)
    }

    /// Tangent.
    pub fn math_tan(&self, x: f64) -> f64 {
        math::tan(x)
    }

    /// Arcsine.
    pub fn math_asin(&self, x: f64) -> f64 {
        math::asin(x)
    }

    /// Arccosine.
    pub fn math_acos(&self, x: f64) -> f64 {
        math::acos(x)
    }

    /// Arctangent.
    pub fn math_atan(&self, x: f64) -> f64 {
        math::atan(x)
    }

    /// Two-argument arctangent.
    pub fn math_atan2(&self, y: f64, x: f64) -> f64 {
        math::atan2(y, x)
    }

    /// Hyperbolic sine.
    pub fn math_sinh(&self, x: f64) -> f64 {
        math::sinh(x)
    }

    /// Hyperbolic cosine.
    pub fn math_cosh(&self, x: f64) -> f64 {
        math::cosh(x)
    }

    /// Hyperbolic tangent.
    pub fn math_tanh(&self, x: f64) -> f64 {
        math::tanh(x)
    }

    /// Floor (round down).
    pub fn math_floor(&self, x: f64) -> f64 {
        math::floor(x)
    }

    /// Ceiling (round up).
    pub fn math_ceil(&self, x: f64) -> f64 {
        math::ceil(x)
    }

    /// Round to nearest integer.
    pub fn math_round(&self, x: f64) -> f64 {
        math::round(x)
    }

    /// Truncate (round towards zero).
    pub fn math_trunc(&self, x: f64) -> f64 {
        math::trunc(x)
    }

    /// Absolute value for floats.
    pub fn math_abs_float(&self, x: f64) -> f64 {
        math::abs(x)
    }

    /// Check if value is NaN.
    pub fn math_is_nan(&self, x: f64) -> bool {
        x.is_nan()
    }

    /// Check if value is infinite.
    pub fn math_is_infinite(&self, x: f64) -> bool {
        x.is_infinite()
    }

    /// Check if value is finite.
    pub fn math_is_finite(&self, x: f64) -> bool {
        x.is_finite()
    }

    // ========================================================================
    // HTTP Client Operations
    // ========================================================================

    /// HTTP GET request. Returns `(status_code, headers, body)` or error.
    pub fn http_get(&self, url: &str) -> Result<(i64, String, String), String> {
        if !self.sandbox.allow_net {
            return Err("sandbox: network access is disabled".to_string());
        }
        self.platform.borrow().as_platform().http_get(url)
    }

    /// HTTP POST request. Returns `(status_code, headers, body)` or error.
    pub fn http_post(
        &self,
        url: &str,
        body: &str,
        content_type: &str,
    ) -> Result<(i64, String, String), String> {
        if !self.sandbox.allow_net {
            return Err("sandbox: network access is disabled".to_string());
        }
        self.platform
            .borrow()
            .as_platform()
            .http_post(url, body, content_type)
    }

    /// HTTP request with custom method and headers. Returns `(status_code, body)`.
    pub fn http_request(
        &self,
        method: &str,
        url: &str,
        headers_str: &str,
        body: &str,
    ) -> Result<(i64, String), String> {
        if !self.sandbox.allow_net {
            return Err("sandbox: network access is disabled".to_string());
        }
        let headers = parse_header_lines(headers_str);
        self.platform
            .borrow()
            .as_platform()
            .http_request(method, url, body, &headers)
            .map(|(status, _headers, resp_body)| (status, resp_body))
    }

    // ========================================================================
    // Regex Operations (`std` only)
    // ========================================================================

    /// Check if pattern matches string.
    #[cfg(feature = "std")]
    pub fn regex_match(&self, pattern: &str, text: &str) -> bool {
        regex_ops::is_match(pattern, text)
    }

    /// Find first match, return matched string or empty.
    #[cfg(feature = "std")]
    pub fn regex_find(&self, pattern: &str, text: &str) -> String {
        regex_ops::find(pattern, text)
    }

    /// Find all matches, return array of strings.
    #[cfg(feature = "std")]
    pub fn regex_find_all(&self, pattern: &str, text: &str) -> Vec<String> {
        regex_ops::find_all(pattern, text)
    }

    /// Replace first occurrence.
    #[cfg(feature = "std")]
    pub fn regex_replace(&self, pattern: &str, text: &str, replacement: &str) -> String {
        regex_ops::replace(pattern, text, replacement)
    }

    /// Replace all occurrences.
    #[cfg(feature = "std")]
    pub fn regex_replace_all(&self, pattern: &str, text: &str, replacement: &str) -> String {
        regex_ops::replace_all(pattern, text, replacement)
    }

    /// Split by pattern.
    #[cfg(feature = "std")]
    pub fn regex_split(&self, pattern: &str, text: &str) -> Vec<String> {
        regex_ops::split(pattern, text)
    }

    /// Get capture groups from first match.
    #[cfg(feature = "std")]
    pub fn regex_captures(&self, pattern: &str, text: &str) -> Vec<String> {
        regex_ops::captures(pattern, text)
    }

    /// Check if pattern is valid regex.
    #[cfg(feature = "std")]
    pub fn regex_is_valid(&self, pattern: &str) -> bool {
        regex_ops::is_valid(pattern)
    }

    // ========================================================================
    // UUID Operations
    // ========================================================================

    /// Generate UUID v4 (random) using [`Platform::fill_random`].
    ///
    /// Returns an empty string if the platform does not provide randomness.
    pub fn uuid_v4(&self) -> String {
        let mut bytes = [0u8; 16];
        if self
            .platform
            .borrow_mut()
            .as_platform_mut()
            .fill_random(&mut bytes)
            .is_err()
        {
            return String::new();
        }
        bytes[6] = (bytes[6] & 0x0f) | 0x40; // version 4
        bytes[8] = (bytes[8] & 0x3f) | 0x80; // RFC 4122 / 9562 variant
        uuid::Uuid::from_bytes(bytes).to_string()
    }

    /// Generate UUID v7 (time-ordered) using [`Platform::current_time_millis`]
    /// and [`Platform::fill_random`].
    ///
    /// Returns an empty string if the platform does not provide randomness.
    pub fn uuid_v7(&self) -> String {
        let mut backend = self.platform.borrow_mut();
        let platform = backend.as_platform_mut();
        let ts_ms = platform.current_time_millis();
        let mut rand_bytes = [0u8; 10];
        if platform.fill_random(&mut rand_bytes).is_err() {
            return String::new();
        }
        let ts = u64::try_from(ts_ms).unwrap_or(0);
        let mut bytes = [0u8; 16];
        bytes[0] = (ts >> 40) as u8;
        bytes[1] = (ts >> 32) as u8;
        bytes[2] = (ts >> 24) as u8;
        bytes[3] = (ts >> 16) as u8;
        bytes[4] = (ts >> 8) as u8;
        bytes[5] = ts as u8;
        bytes[6..16].copy_from_slice(&rand_bytes);
        bytes[6] = (bytes[6] & 0x0f) | 0x70; // version 7
        bytes[8] = (bytes[8] & 0x3f) | 0x80; // RFC 9562 variant
        uuid::Uuid::from_bytes(bytes).to_string()
    }

    /// Parse and validate UUID string.
    pub fn uuid_is_valid(&self, s: &str) -> bool {
        uuid::Uuid::parse_str(s).is_ok()
    }

    /// Get nil UUID.
    pub fn uuid_nil(&self) -> String {
        uuid::Uuid::nil().to_string()
    }
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod env_tests {
    use super::Runtime;
    use alloc::vec;

    #[cfg(feature = "std")]
    #[test]
    fn per_runtime_override_wins_without_mutating_process_environment() {
        const NAME: &str = "LIRA_VM_ENV_OVERRIDE_TEST_UNIQUE";
        let process_value = std::env::var(NAME).ok();
        let mut runtime = Runtime::new();
        runtime.set_env_override(NAME, "local-value");

        assert_eq!(runtime.env_get(NAME).as_deref(), Some("local-value"));
        assert_eq!(std::env::var(NAME).ok(), process_value);
    }

    #[cfg(feature = "std")]
    #[test]
    fn env_set_and_remove_are_isolated_per_runtime_without_process_mutation() {
        const NAME: &str = "LIRA_VM_ISOLATED_ENV_TEST_9001";
        let mut rt1 = Runtime::new();
        let rt2 = Runtime::new();

        assert!(rt1.env_set(NAME, "alpha"));
        assert_eq!(rt1.env_get(NAME).as_deref(), Some("alpha"));
        assert!(rt1.env_has(NAME));
        assert!(rt1.env_keys().iter().any(|k| k == NAME));
        assert!(rt1
            .env_all()
            .iter()
            .any(|kv| kv == "LIRA_VM_ISOLATED_ENV_TEST_9001=alpha"));

        // Process environment and other runtimes must not observe rt1's mutations.
        assert_eq!(std::env::var(NAME).ok(), None);
        assert_eq!(rt2.env_get(NAME), None);
        assert!(!rt2.env_has(NAME));

        // Tombstone removal hides both local overrides and inherited process vars.
        assert!(rt1.env_remove(NAME));
        assert_eq!(rt1.env_get(NAME), None);
        assert!(!rt1.env_has(NAME));
        assert!(!rt1.env_keys().iter().any(|k| k == NAME));

        if let Some((existing_key, _)) = std::env::vars().next() {
            assert!(rt1.env_has(&existing_key));
            assert!(rt1.env_remove(&existing_key));
            assert!(!rt1.env_has(&existing_key));
            assert_eq!(rt1.env_get(&existing_key), None);
            assert!(!rt1.env_keys().iter().any(|k| k == &existing_key));
            // Process env & rt2 still see it.
            assert!(rt2.env_has(&existing_key));
            assert!(std::env::var(&existing_key).is_ok());
        }

        // Invalid names return false without panicking.
        assert!(!rt1.env_set("", "v"));
        assert!(!rt1.env_set("A=B", "v"));
        assert!(!rt1.env_set("A\0B", "v"));
        assert!(!rt1.env_set("VALID", "val\0ue"));
        assert!(!rt1.env_remove(""));
        assert!(!rt1.env_remove("A=B"));
    }

    #[test]
    fn time_format_invalid_specifier_returns_empty_without_panicking() {
        let rt = Runtime::new();
        assert_eq!(rt.time_format(0, "%Q"), "");
        assert_eq!(rt.time_format(0, "%"), "");
        assert_eq!(rt.time_format(0, "%Y-%m-%d"), "1970-01-01");
    }

    #[test]
    fn time_functions_handle_pre_1970_negative_timestamps() {
        let rt = Runtime::new();
        // -1500 ms is 1969-12-31T23:59:58.500Z
        assert_eq!(rt.time_format_iso(-1_500), "1969-12-31T23:59:58.500+00:00");
        assert_eq!(
            rt.time_format(-1_500, "%Y-%m-%d %H:%M:%S"),
            "1969-12-31 23:59:58"
        );
        assert_eq!(rt.time_components(-1_500), vec![1969, 12, 31, 23, 59, 58]);
        // -86_400_000 ms is 1969-12-31T00:00:00Z
        assert_eq!(rt.time_components(-86_400_000), vec![1969, 12, 31, 0, 0, 0]);
    }

    #[cfg(feature = "std")]
    #[test]
    fn random_float_uses_os_csprng_and_stays_in_unit_interval() {
        let rt = Runtime::new();
        for _ in 0..32 {
            let v = rt.random_float();
            assert!((0.0..=1.0).contains(&v), "random_float out of range: {v}");
        }
    }
}

#[cfg(test)]
mod url_decode_tests {
    use super::Runtime;

    #[test]
    fn percent_decoding_preserves_utf8_and_plus_behavior() {
        let runtime = Runtime::new();
        assert_eq!(runtime.url_decode("%C3%A9"), "é");
        assert_eq!(runtime.url_decode("hello+world"), "hello world");
        assert_eq!(runtime.url_decode("%E2%9C%93+ok"), "✓ ok");
    }

    #[test]
    fn invalid_utf8_returns_empty_without_panicking() {
        let runtime = Runtime::new();
        assert_eq!(runtime.url_decode("%FF"), "");
        assert_eq!(runtime.url_decode("%C3%28"), "");
    }

    #[test]
    fn malformed_percent_escapes_are_bounded() {
        let runtime = Runtime::new();
        assert_eq!(runtime.url_decode("%"), "");
        assert_eq!(runtime.url_decode("%A"), "");
        assert_eq!(runtime.url_decode("%GGtail"), "tail");
    }
}
