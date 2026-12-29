//! Integration tests for the pluggable [`Platform`] trait, [`NoopPlatform`],
//! and `#![no_std]` + `alloc` execution paths.
//!
//! These tests run under BOTH default (`feature = "std"`) and
//! `--no-default-features` (`#![no_std]` + `alloc`) builds of `liravm`.

use lira_core::bytecode::DebugInfo;
use lira_core::opcode::Opcode;
use lira_core::{BYTECODE_MAGIC, BYTECODE_VERSION};
use liravm::bytecode::Program;
use liravm::platform::FileHandle;
use liravm::runtime::Runtime;
use liravm::{create_vm_with_platform, NoopPlatform, Platform, SandboxPolicy, Value, VM};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;

/// Serialize a minimal `.lic` bytecode buffer so tests exercise `create_vm_with_platform`
/// through real bytecode loading as well as `VM::with_platform`.
fn encode_bytecode(constants: &[Value], code: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&BYTECODE_MAGIC.to_le_bytes());
    out.extend_from_slice(&BYTECODE_VERSION.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // flags
    out.extend_from_slice(&0u32.to_le_bytes()); // entry_point
    out.extend_from_slice(&(constants.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // function_count

    for value in constants {
        match value {
            Value::Null => out.push(0x00),
            Value::Bool(b) => {
                out.push(0x01);
                out.push(u8::from(*b));
            }
            Value::Int(n) => {
                out.push(0x02);
                out.extend_from_slice(&n.to_le_bytes());
            }
            Value::Float(f) => {
                out.push(0x03);
                out.extend_from_slice(&f.to_bits().to_le_bytes());
            }
            Value::String(s) => {
                out.push(0x04);
                out.extend_from_slice(&(s.len() as u32).to_le_bytes());
                out.extend_from_slice(s.as_bytes());
            }
            Value::Function(offset) => {
                out.push(0x05);
                out.extend_from_slice(&(*offset as i64).to_le_bytes());
            }
            other => panic!("unsupported constant in test helper: {other:?}"),
        }
    }

    out.extend_from_slice(&(code.len() as u32).to_le_bytes());
    out.extend_from_slice(code);
    out.extend_from_slice(&0u32.to_le_bytes()); // line_count
    out.extend_from_slice(&0u32.to_le_bytes()); // filename_len
    out
}

fn make_program(constants: Vec<Value>, code: Vec<u8>) -> Program {
    Program {
        constants,
        code,
        entry_point: 0,
        functions: Vec::new(),
        debug_info: DebugInfo::new(),
        source_file: None,
    }
}

fn push_const(code: &mut Vec<u8>, idx: u16) {
    code.push(Opcode::LoadConst as u8);
    code.extend_from_slice(&idx.to_le_bytes());
}

fn push_syscall(code: &mut Vec<u8>, num: u8) {
    code.push(Opcode::Syscall as u8);
    code.push(num);
}

#[derive(Debug, Default)]
struct MockOpenFile {
    path: String,
    cursor: usize,
    writable: bool,
}

#[derive(Debug, Default)]
struct MockState {
    output: Vec<String>,
    stdin_lines: VecDeque<String>,
    now_ms: i64,
    tz_offset_minutes: i64,
    sleeps: Vec<i64>,
    random_stream: VecDeque<u8>,
    random_calls: usize,
    env: BTreeMap<String, String>,
    args: Vec<String>,
    exe: String,
    temp_dir: String,
    home_dir: String,
    cwd: String,
    files: BTreeMap<String, String>,
    dirs: BTreeSet<String>,
    open_files: BTreeMap<FileHandle, MockOpenFile>,
    next_fd: FileHandle,
    tcp_calls: Vec<String>,
    http_calls: Vec<String>,
    dns: BTreeMap<String, String>,
}

struct MockPlatform {
    state: Rc<RefCell<MockState>>,
}

impl MockPlatform {
    fn new() -> (Self, Rc<RefCell<MockState>>) {
        let mut st = MockState {
            now_ms: 1_700_000_000_123,
            tz_offset_minutes: 60,
            exe: "/mock/bin/lira".to_string(),
            temp_dir: "/mock/tmp".to_string(),
            home_dir: "/mock/home".to_string(),
            cwd: "/mock/work".to_string(),
            next_fd: 100,
            ..Default::default()
        };
        st.dirs.insert("/mock/work".to_string());
        let state = Rc::new(RefCell::new(st));
        (
            Self {
                state: Rc::clone(&state),
            },
            state,
        )
    }
}

impl Platform for MockPlatform {
    fn print(&mut self, text: &str) {
        self.state.borrow_mut().output.push(format!("print:{text}"));
    }

    fn println(&mut self, text: &str) {
        self.state
            .borrow_mut()
            .output
            .push(format!("println:{text}"));
    }

    fn read_line(&mut self) -> Result<String, String> {
        self.state
            .borrow_mut()
            .stdin_lines
            .pop_front()
            .ok_or_else(|| "EOF".to_string())
    }

    fn current_time_millis(&self) -> i64 {
        self.state.borrow().now_ms
    }

    fn timezone_offset_minutes(&self) -> i64 {
        self.state.borrow().tz_offset_minutes
    }

    fn sleep_millis(&self, millis: i64) {
        self.state.borrow_mut().sleeps.push(millis);
    }

    fn fill_random(&mut self, buf: &mut [u8]) -> Result<(), String> {
        let mut st = self.state.borrow_mut();
        st.random_calls += 1;
        for (idx, slot) in buf.iter_mut().enumerate() {
            *slot = st
                .random_stream
                .pop_front()
                .unwrap_or(((idx as u8).wrapping_mul(17)).wrapping_add(1));
        }
        Ok(())
    }

    fn env_get(&self, name: &str) -> Option<String> {
        self.state.borrow().env.get(name).cloned()
    }

    fn env_args(&self) -> Vec<String> {
        self.state.borrow().args.clone()
    }

    fn env_all(&self) -> Vec<(String, String)> {
        self.state
            .borrow()
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    fn env_exe(&self) -> String {
        self.state.borrow().exe.clone()
    }

    fn env_temp_dir(&self) -> String {
        self.state.borrow().temp_dir.clone()
    }

    fn env_home_dir(&self) -> String {
        self.state.borrow().home_dir.clone()
    }

    fn file_open(&mut self, path: &str, mode: i64) -> Result<FileHandle, String> {
        let mut st = self.state.borrow_mut();
        match mode {
            0 => {
                if !st.files.contains_key(path) {
                    return Err(format!("not found: {path}"));
                }
            }
            1 => {
                st.files.insert(path.to_string(), String::new());
            }
            2 => {
                st.files.entry(path.to_string()).or_default();
            }
            3 => {
                if !st.files.contains_key(path) {
                    return Err(format!("not found: {path}"));
                }
            }
            _ => return Err(format!("invalid mode: {mode}")),
        }
        let cursor = if mode == 2 {
            st.files.get(path).map_or(0, String::len)
        } else {
            0
        };
        let fd = st.next_fd;
        st.next_fd += 1;
        st.open_files.insert(
            fd,
            MockOpenFile {
                path: path.to_string(),
                cursor,
                writable: mode != 0,
            },
        );
        Ok(fd)
    }

    fn file_read(&mut self, fd: FileHandle, max_bytes: i64) -> Result<String, String> {
        let mut st = self.state.borrow_mut();
        let (path, cursor) = {
            let handle = st
                .open_files
                .get(&fd)
                .ok_or_else(|| format!("invalid fd: {fd}"))?;
            (handle.path.clone(), handle.cursor)
        };
        let content = st
            .files
            .get(&path)
            .ok_or_else(|| format!("missing file: {path}"))?;
        let end = (cursor + max_bytes.max(0) as usize).min(content.len());
        let slice = content[cursor..end].to_string();
        if let Some(handle) = st.open_files.get_mut(&fd) {
            handle.cursor = end;
        }
        Ok(slice)
    }

    fn file_write(&mut self, fd: FileHandle, data: &str) -> Result<i64, String> {
        let mut st = self.state.borrow_mut();
        let (path, writable) = {
            let handle = st
                .open_files
                .get(&fd)
                .ok_or_else(|| format!("invalid fd: {fd}"))?;
            (handle.path.clone(), handle.writable)
        };
        if !writable {
            return Err("file not open for writing".to_string());
        }
        let entry = st.files.entry(path).or_default();
        entry.push_str(data);
        let new_len = entry.len();
        if let Some(handle) = st.open_files.get_mut(&fd) {
            handle.cursor = new_len;
        }
        Ok(data.len() as i64)
    }

    fn file_close(&mut self, fd: FileHandle) -> Result<(), String> {
        self.state
            .borrow_mut()
            .open_files
            .remove(&fd)
            .map(|_| ())
            .ok_or_else(|| format!("invalid fd: {fd}"))
    }

    fn file_exists(&self, path: &str) -> bool {
        let st = self.state.borrow();
        st.files.contains_key(path) || st.dirs.contains(path)
    }

    fn file_size(&self, path: &str) -> Result<i64, String> {
        self.state
            .borrow()
            .files
            .get(path)
            .map(|c| c.len() as i64)
            .ok_or_else(|| format!("not found: {path}"))
    }

    fn file_seek(&mut self, fd: FileHandle, offset: i64, whence: i64) -> Result<i64, String> {
        let mut st = self.state.borrow_mut();
        let (path, cur) = {
            let h = st
                .open_files
                .get(&fd)
                .ok_or_else(|| format!("invalid fd: {fd}"))?;
            (h.path.clone(), h.cursor as i64)
        };
        let len = st.files.get(&path).map_or(0, String::len) as i64;
        let next = match whence {
            0 => offset,
            1 => cur + offset,
            2 => len + offset,
            _ => return Err(format!("invalid whence: {whence}")),
        };
        if next < 0 {
            return Err("negative seek".to_string());
        }
        if let Some(h) = st.open_files.get_mut(&fd) {
            h.cursor = next as usize;
        }
        Ok(next)
    }

    fn os_getcwd(&self) -> String {
        self.state.borrow().cwd.clone()
    }

    fn os_chdir(&mut self, path: &str) -> bool {
        let mut st = self.state.borrow_mut();
        if st.dirs.contains(path) {
            st.cwd = path.to_string();
            true
        } else {
            false
        }
    }

    fn os_mkdir(&mut self, path: &str) -> bool {
        self.state.borrow_mut().dirs.insert(path.to_string())
    }

    fn os_mkdir_all(&mut self, path: &str) -> bool {
        self.state.borrow_mut().dirs.insert(path.to_string());
        true
    }

    fn os_rmdir(&mut self, path: &str) -> bool {
        self.state.borrow_mut().dirs.remove(path)
    }

    fn os_remove(&mut self, path: &str) -> bool {
        self.state.borrow_mut().files.remove(path).is_some()
    }

    fn os_remove_all(&mut self, path: &str) -> bool {
        let mut st = self.state.borrow_mut();
        let prefix = format!("{path}/");
        st.files.retain(|k, _| k != path && !k.starts_with(&prefix));
        st.dirs.retain(|k| k != path && !k.starts_with(&prefix));
        true
    }

    fn os_listdir(&self, path: &str) -> Vec<String> {
        let st = self.state.borrow();
        let prefix = format!("{path}/");
        st.files
            .keys()
            .filter_map(|k| k.strip_prefix(&prefix).map(ToString::to_string))
            .collect()
    }

    fn os_is_dir(&self, path: &str) -> bool {
        self.state.borrow().dirs.contains(path)
    }

    fn os_is_file(&self, path: &str) -> bool {
        self.state.borrow().files.contains_key(path)
    }

    fn os_rename(&mut self, from: &str, to: &str) -> bool {
        let mut st = self.state.borrow_mut();
        if let Some(content) = st.files.remove(from) {
            st.files.insert(to.to_string(), content);
            true
        } else {
            false
        }
    }

    fn os_copy(&mut self, from: &str, to: &str) -> bool {
        let mut st = self.state.borrow_mut();
        if let Some(content) = st.files.get(from).cloned() {
            st.files.insert(to.to_string(), content);
            true
        } else {
            false
        }
    }

    fn tcp_connect(&mut self, host: &str, port: i64) -> i64 {
        self.state
            .borrow_mut()
            .tcp_calls
            .push(format!("connect:{host}:{port}"));
        77
    }

    fn tcp_write(&mut self, socket_id: i64, data: &str) -> i64 {
        self.state
            .borrow_mut()
            .tcp_calls
            .push(format!("write:{socket_id}:{data}"));
        data.len() as i64
    }

    fn tcp_read(&mut self, socket_id: i64, max_bytes: i64) -> String {
        self.state
            .borrow_mut()
            .tcp_calls
            .push(format!("read:{socket_id}:{max_bytes}"));
        "mock-tcp-reply".to_string()
    }

    fn tcp_close(&mut self, socket_id: i64) -> bool {
        self.state
            .borrow_mut()
            .tcp_calls
            .push(format!("close:{socket_id}"));
        socket_id == 77
    }

    fn dns_lookup(&self, hostname: &str) -> String {
        self.state
            .borrow()
            .dns
            .get(hostname)
            .cloned()
            .unwrap_or_default()
    }

    fn http_get(&self, url: &str) -> Result<(i64, String, String), String> {
        self.state
            .borrow_mut()
            .http_calls
            .push(format!("GET {url}"));
        Ok((200, "X-Mock: 1".to_string(), format!("get:{url}")))
    }

    fn http_post(
        &self,
        url: &str,
        body: &str,
        content_type: &str,
    ) -> Result<(i64, String, String), String> {
        self.state
            .borrow_mut()
            .http_calls
            .push(format!("POST {url} {content_type} {body}"));
        Ok((201, String::new(), format!("post:{body}")))
    }

    fn http_request(
        &self,
        method: &str,
        url: &str,
        body: &str,
        headers: &[(String, String)],
    ) -> Result<(i64, String, String), String> {
        self.state
            .borrow_mut()
            .http_calls
            .push(format!("{method} {url} hdrs={} {body}", headers.len()));
        Ok((202, String::new(), format!("req:{method}:{body}")))
    }
}

#[test]
fn mock_platform_routes_print_and_println_opcodes_and_syscalls() {
    let (platform, state) = MockPlatform::new();
    let constants = vec![
        Value::String(Rc::new("hello".to_string())),
        Value::String(Rc::new("world".to_string())),
        Value::String(Rc::new("raw".to_string())),
        Value::String(Rc::new("line".to_string())),
    ];
    let mut code = Vec::new();
    push_const(&mut code, 0);
    code.push(Opcode::Print as u8);
    push_const(&mut code, 1);
    code.push(Opcode::Println as u8);
    push_const(&mut code, 2);
    push_syscall(&mut code, 1); // sys_print
    push_const(&mut code, 3);
    push_syscall(&mut code, 2); // sys_println
    code.push(Opcode::Halt as u8);

    let bytecode = encode_bytecode(&constants, &code);
    let mut vm = create_vm_with_platform(&bytecode, Box::new(platform)).expect("load bytecode");
    assert_eq!(vm.run().expect("run"), 0);

    assert_eq!(
        state.borrow().output,
        vec!["print:hello", "println:world", "print:raw", "println:line"]
    );
}

#[test]
fn mock_platform_routes_time_sleep_and_timezone_in_sequential_and_fiber_modes() {
    for fiber_mode in [false, true] {
        let (platform, state) = MockPlatform::new();
        state.borrow_mut().now_ms = 1_700_000_000_250;
        state.borrow_mut().tz_offset_minutes = -300;

        let constants = vec![Value::Int(60_000)];
        let mut code = Vec::new();
        // time_ms, time_secs, time_micros, time_nanos, timezone_offset
        push_syscall(&mut code, 4);
        code.push(Opcode::Println as u8);
        push_syscall(&mut code, 6);
        code.push(Opcode::Println as u8);
        push_syscall(&mut code, 7);
        code.push(Opcode::Println as u8);
        push_syscall(&mut code, 8);
        code.push(Opcode::Println as u8);
        push_syscall(&mut code, 133);
        code.push(Opcode::Println as u8);
        // sleep(60_000) — must hit MockPlatform::sleep_millis immediately, never real thread::sleep!
        push_const(&mut code, 0);
        push_syscall(&mut code, 5);
        code.push(Opcode::Pop as u8);
        code.push(Opcode::Halt as u8);

        let mut vm = VM::with_platform(make_program(constants, code), Box::new(platform));
        vm.set_fiber_mode(fiber_mode);
        assert_eq!(vm.run().expect("run"), 0);

        let st = state.borrow();
        assert_eq!(st.sleeps, vec![60_000], "fiber_mode={fiber_mode}");
        assert_eq!(
            st.output,
            vec![
                "println:1700000000250",
                "println:1700000000",
                "println:1700000000250000",
                "println:1700000000250000000",
                "println:-300",
            ],
            "fiber_mode={fiber_mode}"
        );
    }
}

#[test]
fn mock_platform_routes_env_and_args_without_host_leakage() {
    let (platform, state) = MockPlatform::new();
    {
        let mut st = state.borrow_mut();
        st.env.insert("APP_MODE".to_string(), "helgeos".to_string());
        st.args = vec!["lira".to_string(), "boot.li".to_string()];
    }

    let constants = vec![
        Value::String(Rc::new("APP_MODE".to_string())),
        Value::String(Rc::new("PATH".to_string())),
    ];
    let mut code = Vec::new();
    // env_get("APP_MODE") -> "helgeos"
    push_const(&mut code, 0);
    push_syscall(&mut code, 20);
    code.push(Opcode::Println as u8);
    // env_get("PATH") -> null (must NOT read host PATH)
    push_const(&mut code, 1);
    push_syscall(&mut code, 20);
    code.push(Opcode::Println as u8);
    // env_args() -> ["lira", "boot.li"]
    push_syscall(&mut code, 21);
    code.push(Opcode::Println as u8);
    // env_exe(), env_temp_dir(), env_home_dir()
    push_syscall(&mut code, 205);
    code.push(Opcode::Println as u8);
    push_syscall(&mut code, 206);
    code.push(Opcode::Println as u8);
    push_syscall(&mut code, 207);
    code.push(Opcode::Println as u8);
    code.push(Opcode::Halt as u8);

    let mut vm = VM::with_platform(make_program(constants, code), Box::new(platform));
    assert_eq!(vm.run().expect("run"), 0);

    assert_eq!(
        state.borrow().output,
        vec![
            "println:helgeos",
            "println:null",
            "println:[lira, boot.li]",
            "println:/mock/bin/lira",
            "println:/mock/tmp",
            "println:/mock/home",
        ]
    );
}

#[test]
fn mock_platform_routes_random_and_uuid_v4_v7_deterministically() {
    let (platform, state) = MockPlatform::new();
    {
        let mut st = state.borrow_mut();
        st.now_ms = 0x0189_0A5D_6C7F; // fixed 48-bit timestamp for UUID v7
                                      // 8 bytes for random_float (all 0x00 -> 0.0)
        st.random_stream.extend([0u8; 8]);
        // 8 bytes for random_int(10, 19) (little-endian 3 -> 10 + 3 = 13)
        st.random_stream.extend(3u64.to_le_bytes());
        // 16 bytes for uuid_v4 (0x11 repeated)
        st.random_stream.extend([0x11u8; 16]);
        // 10 bytes for uuid_v7 (0x22 repeated)
        st.random_stream.extend([0x22u8; 10]);
    }

    let constants = vec![Value::Int(10), Value::Int(19)];
    let mut code = Vec::new();
    push_syscall(&mut code, 40); // random_float -> 0
    code.push(Opcode::Println as u8);
    push_const(&mut code, 0);
    push_const(&mut code, 1);
    push_syscall(&mut code, 41); // random_int(10, 19) -> 13
    code.push(Opcode::Println as u8);
    push_syscall(&mut code, 190); // uuid_v4
    code.push(Opcode::Dup as u8);
    code.push(Opcode::Println as u8);
    push_syscall(&mut code, 192); // uuid_is_valid(v4)
    code.push(Opcode::Println as u8);
    push_syscall(&mut code, 191); // uuid_v7
    code.push(Opcode::Dup as u8);
    code.push(Opcode::Println as u8);
    push_syscall(&mut code, 192); // uuid_is_valid(v7)
    code.push(Opcode::Println as u8);
    push_syscall(&mut code, 193); // uuid_nil
    code.push(Opcode::Println as u8);
    code.push(Opcode::Halt as u8);

    let mut vm = VM::with_platform(make_program(constants, code), Box::new(platform));
    assert_eq!(vm.run().expect("run"), 0);

    let st = state.borrow();
    assert_eq!(st.random_calls, 4);
    assert_eq!(st.output[0], "println:0");
    assert_eq!(st.output[1], "println:13");
    // 0x11 repeated with version=4 nibble at byte 6 and variant=10xx at byte 8:
    // 11111111-1111-4111-9111-111111111111
    assert_eq!(st.output[2], "println:11111111-1111-4111-9111-111111111111");
    assert_eq!(st.output[3], "println:true");
    // 48-bit timestamp 0x01890a5d6c7f + 0x22 repeated with version=7 and variant=10xx:
    // 01890a5d-6c7f-7222-a222-222222222222
    assert_eq!(st.output[4], "println:01890a5d-6c7f-7222-a222-222222222222");
    assert_eq!(st.output[5], "println:true");
    assert_eq!(st.output[6], "println:00000000-0000-0000-0000-000000000000");
}

#[test]
fn mock_platform_routes_file_and_os_syscalls_in_fiber_mode() {
    let (platform, state) = MockPlatform::new();
    let constants = vec![
        Value::String(Rc::new("notes".to_string())),          // 0
        Value::String(Rc::new("notes/a.txt".to_string())),    // 1
        Value::String(Rc::new("hello platform".to_string())), // 2
        Value::String(Rc::new("notes/b.txt".to_string())),    // 3
        Value::Int(1),                                        // 4: write mode
        Value::Int(0),                                        // 5: read mode / SEEK_SET
        Value::Int(6),                                        // 6: seek offset
        Value::Int(32),                                       // 7: read len
    ];
    let mut code = Vec::new();
    // os_mkdir("notes")
    push_const(&mut code, 0);
    push_syscall(&mut code, 92);
    code.push(Opcode::Println as u8);
    // fd = file_open("notes/a.txt", 1)
    push_const(&mut code, 1);
    push_const(&mut code, 4);
    push_syscall(&mut code, 10);
    code.push(Opcode::StoreLocal as u8);
    code.extend_from_slice(&0u16.to_le_bytes());
    // file_write(fd, "hello platform")
    code.push(Opcode::LoadLocal as u8);
    code.extend_from_slice(&0u16.to_le_bytes());
    push_const(&mut code, 2);
    push_syscall(&mut code, 12);
    code.push(Opcode::Println as u8);
    // file_close(fd)
    code.push(Opcode::LoadLocal as u8);
    code.extend_from_slice(&0u16.to_le_bytes());
    push_syscall(&mut code, 13);
    code.push(Opcode::Pop as u8);
    // os_copy("notes/a.txt", "notes/b.txt")
    push_const(&mut code, 1);
    push_const(&mut code, 3);
    push_syscall(&mut code, 101);
    code.push(Opcode::Println as u8);
    // os_listdir("notes")
    push_const(&mut code, 0);
    push_syscall(&mut code, 97);
    code.push(Opcode::Println as u8);
    // fd2 = file_open("notes/b.txt", 0); file_seek(fd2, 6, 0); file_read(fd2, 32)
    push_const(&mut code, 3);
    push_const(&mut code, 5);
    push_syscall(&mut code, 10);
    code.push(Opcode::StoreLocal as u8);
    code.extend_from_slice(&1u16.to_le_bytes());
    code.push(Opcode::LoadLocal as u8);
    code.extend_from_slice(&1u16.to_le_bytes());
    push_const(&mut code, 6);
    push_const(&mut code, 5);
    push_syscall(&mut code, 16);
    code.push(Opcode::Pop as u8);
    code.push(Opcode::LoadLocal as u8);
    code.extend_from_slice(&1u16.to_le_bytes());
    push_const(&mut code, 7);
    push_syscall(&mut code, 11);
    code.push(Opcode::Println as u8);
    // file_exists("notes/b.txt"), file_size("notes/b.txt"), os_is_dir("notes"), os_is_file("notes/b.txt")
    push_const(&mut code, 3);
    push_syscall(&mut code, 14);
    code.push(Opcode::Println as u8);
    push_const(&mut code, 3);
    push_syscall(&mut code, 15);
    code.push(Opcode::Println as u8);
    push_const(&mut code, 0);
    push_syscall(&mut code, 98);
    code.push(Opcode::Println as u8);
    push_const(&mut code, 3);
    push_syscall(&mut code, 99);
    code.push(Opcode::Println as u8);
    // os_remove_all("notes")
    push_const(&mut code, 0);
    push_syscall(&mut code, 96);
    code.push(Opcode::Println as u8);
    // file_exists("notes/b.txt") -> false
    push_const(&mut code, 3);
    push_syscall(&mut code, 14);
    code.push(Opcode::Println as u8);
    code.push(Opcode::Halt as u8);

    // Enable fiber_mode = true to prove custom Platform bypasses std io_pool offload & absolutize!
    let mut vm = VM::with_platform(make_program(constants, code), Box::new(platform));
    vm.set_fiber_mode(true);
    assert_eq!(vm.run().expect("run"), 0);

    let st = state.borrow();
    assert_eq!(
        st.output,
        vec![
            "println:true",
            "println:14",
            "println:true",
            "println:[a.txt, b.txt]",
            "println:platform",
            "println:true",
            "println:14",
            "println:true",
            "println:true",
            "println:true",
            "println:false",
        ]
    );
}

#[test]
fn mock_platform_routes_network_and_http_syscalls_in_fiber_mode() {
    let (platform, state) = MockPlatform::new();
    state
        .borrow_mut()
        .dns
        .insert("api.local".to_string(), "10.0.0.42".to_string());

    let constants = vec![
        Value::String(Rc::new("api.local".to_string())), // 0
        Value::Int(8080),                                // 1
        Value::String(Rc::new("ping".to_string())),      // 2
        Value::Int(64),                                  // 3
        Value::String(Rc::new("https://api.local/v1".to_string())), // 4
        Value::String(Rc::new("{\"a\":1}".to_string())), // 5
        Value::String(Rc::new("application/json".to_string())), // 6
        Value::String(Rc::new("PUT".to_string())),       // 7
        Value::String(Rc::new("X-A: 1\nX-B: 2".to_string())), // 8
    ];
    let mut code = Vec::new();
    // dns_lookup
    push_const(&mut code, 0);
    push_syscall(&mut code, 84);
    code.push(Opcode::Println as u8);
    // tcp_connect -> 77, tcp_write -> 4, tcp_read -> "mock-tcp-reply", tcp_close -> true
    push_const(&mut code, 0);
    push_const(&mut code, 1);
    push_syscall(&mut code, 80);
    code.push(Opcode::StoreLocal as u8);
    code.extend_from_slice(&0u16.to_le_bytes());
    code.push(Opcode::LoadLocal as u8);
    code.extend_from_slice(&0u16.to_le_bytes());
    push_const(&mut code, 2);
    push_syscall(&mut code, 81);
    code.push(Opcode::Println as u8);
    code.push(Opcode::LoadLocal as u8);
    code.extend_from_slice(&0u16.to_le_bytes());
    push_const(&mut code, 3);
    push_syscall(&mut code, 82);
    code.push(Opcode::Println as u8);
    code.push(Opcode::LoadLocal as u8);
    code.extend_from_slice(&0u16.to_le_bytes());
    push_syscall(&mut code, 83);
    code.push(Opcode::Println as u8);
    // http_get, http_post, http_request
    push_const(&mut code, 4);
    push_syscall(&mut code, 120);
    code.push(Opcode::Println as u8);
    push_const(&mut code, 4);
    push_const(&mut code, 5);
    push_const(&mut code, 6);
    push_syscall(&mut code, 121);
    code.push(Opcode::Println as u8);
    push_const(&mut code, 7);
    push_const(&mut code, 4);
    push_const(&mut code, 8);
    push_const(&mut code, 5);
    push_syscall(&mut code, 122);
    code.push(Opcode::Println as u8);
    code.push(Opcode::Halt as u8);

    let mut vm = VM::with_platform(make_program(constants, code), Box::new(platform));
    vm.set_fiber_mode(true);
    assert_eq!(vm.run().expect("run"), 0);

    let st = state.borrow();
    assert_eq!(
        st.output,
        vec![
            "println:10.0.0.42",
            "println:4",
            "println:mock-tcp-reply",
            "println:true",
            "println:(200, get:https://api.local/v1)",
            "println:(201, post:{\"a\":1})",
            "println:(202, req:PUT:{\"a\":1})",
        ]
    );
    assert_eq!(
        st.tcp_calls,
        vec![
            "connect:api.local:8080",
            "write:77:ping",
            "read:77:64",
            "close:77",
        ]
    );
    assert_eq!(
        st.http_calls,
        vec![
            "GET https://api.local/v1",
            "POST https://api.local/v1 application/json {\"a\":1}",
            "PUT https://api.local/v1 hdrs=2 {\"a\":1}",
        ]
    );
}

#[test]
fn sandbox_policy_blocks_custom_platform_capabilities() {
    let (platform, state) = MockPlatform::new();
    state
        .borrow_mut()
        .env
        .insert("SECRET".to_string(), "topsecret".to_string());

    let constants = vec![Value::String(Rc::new("SECRET".to_string()))];
    let mut code = Vec::new();
    push_const(&mut code, 0);
    push_syscall(&mut code, 20); // env_get("SECRET")
    code.push(Opcode::Halt as u8);

    let mut vm = VM::with_platform(make_program(constants, code), Box::new(platform));
    vm.set_sandbox_policy(SandboxPolicy::sandboxed());
    let err = vm.run().expect_err("sandbox must block env_get");
    assert!(
        err.contains("sandbox: environment access is disabled"),
        "{err}"
    );

    let mut rt = Runtime::with_platform(Box::new(MockPlatform::new().0));
    rt.set_sandbox_policy(SandboxPolicy::sandboxed());
    assert!(rt.file_open("a.txt", 1).is_err());
    assert!(!rt.file_exists("a.txt"));
    assert!(rt.http_get("https://example.invalid").is_err());
    assert_eq!(rt.tcp_connect("127.0.0.1", 80), -1);
}

#[test]
fn noop_platform_runs_all_portable_primitives_without_host_os() {
    let rt = Runtime::noop();

    // Strings
    assert_eq!(rt.str_char_code("Az", 0), 65);
    assert_eq!(rt.str_from_char_code(0x2713), "✓");
    assert_eq!(rt.str_to_upper("lira"), "LIRA");
    assert_eq!(rt.str_to_lower("LIRA"), "lira");
    assert_eq!(rt.str_substring("héllo", 1, 4), "éll");
    assert_eq!(rt.str_index_of("héllo", "ll"), 2);
    assert_eq!(rt.str_split("a,b,c", ","), vec!["a", "b", "c"]);
    assert_eq!(rt.str_trim("  hi  "), "hi");
    assert_eq!(rt.str_trim_start("  hi  "), "hi  ");
    assert_eq!(rt.str_trim_end("  hi  "), "  hi");

    // Math (backed by libm under --no-default-features, f64 under std)
    assert!((rt.math_sqrt(9.0) - 3.0).abs() < 1e-12);
    assert!((rt.math_pow(2.0, 10.0) - 1024.0).abs() < 1e-12);
    assert!((rt.math_exp(0.0) - 1.0).abs() < 1e-12);
    assert!((rt.math_ln(1.0)).abs() < 1e-12);
    assert!((rt.math_log10(1000.0) - 3.0).abs() < 1e-12);
    assert!((rt.math_log2(64.0) - 6.0).abs() < 1e-12);
    assert!((rt.math_sin(0.0)).abs() < 1e-12);
    assert!((rt.math_cos(0.0) - 1.0).abs() < 1e-12);
    assert!((rt.math_tan(0.0)).abs() < 1e-12);
    assert!((rt.math_asin(0.0)).abs() < 1e-12);
    assert!((rt.math_acos(1.0)).abs() < 1e-12);
    assert!((rt.math_atan(0.0)).abs() < 1e-12);
    assert!((rt.math_atan2(0.0, 1.0)).abs() < 1e-12);
    assert!((rt.math_sinh(0.0)).abs() < 1e-12);
    assert!((rt.math_cosh(0.0) - 1.0).abs() < 1e-12);
    assert!((rt.math_tanh(0.0)).abs() < 1e-12);
    assert_eq!(rt.math_floor(2.9), 2.0);
    assert_eq!(rt.math_ceil(2.1), 3.0);
    assert_eq!(rt.math_round(2.5), 3.0);
    assert_eq!(rt.math_trunc(-2.9), -2.0);
    assert_eq!(rt.math_abs_float(-4.5), 4.5);
    assert!(rt.math_is_nan(f64::NAN));
    assert!(rt.math_is_infinite(f64::INFINITY));
    assert!(rt.math_is_finite(42.0));

    // JSON
    let parsed = rt
        .json_parse(r#"{"k":[1,true,"ok",null]}"#)
        .expect("json_parse");
    assert_eq!(rt.json_stringify(&parsed), r#"{"k":[1,true,"ok",null]}"#);
    assert!(rt.json_stringify_pretty(&parsed).contains('\n'));
    assert!(rt.json_parse("{bad").is_err());

    // Base64
    let b64 = rt.base64_encode("hello+world/lira");
    assert_eq!(b64, "aGVsbG8rd29ybGQvbGlyYQ==");
    assert_eq!(rt.base64_decode(&b64).expect("b64"), "hello+world/lira");
    let b64_url = rt.base64_encode_url("hello+world/lira");
    assert_eq!(
        rt.base64_decode_url(&b64_url).expect("b64_url"),
        "hello+world/lira"
    );

    // Cryptographic hashes (standard RFC/NIST vectors for "abc")
    assert_eq!(rt.hash_md5("abc"), "900150983cd24fb0d6963f7d28e17f72");
    assert_eq!(
        rt.hash_sha1("abc"),
        "a9993e364706816aba3e25717850c26c9cd0d89d"
    );
    assert_eq!(
        rt.hash_sha256("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        rt.hash_sha512("abc"),
        "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
    );

    // URL encode/decode
    assert_eq!(rt.url_encode("a b/c?é"), "a+b%2Fc%3F%C3%A9");
    assert_eq!(rt.url_decode("a+b%2Fc%3F%C3%A9"), "a b/c?é");

    // Calendar formatting & parsing
    assert_eq!(rt.time_format_iso(0), "1970-01-01T00:00:00+00:00");
    assert_eq!(rt.time_format_iso(-1_500), "1969-12-31T23:59:58.500+00:00");
    assert_eq!(
        rt.time_format(1_577_934_245_000, "%Y-%m-%d %H:%M:%S"),
        "2020-01-02 03:04:05"
    );
    assert_eq!(rt.time_parse_iso("2020-01-02T03:04:05Z"), 1_577_934_245_000);
    assert_eq!(
        rt.time_components(1_577_934_245_000),
        vec![2020, 1, 2, 3, 4, 5]
    );
    assert_eq!(
        rt.time_from_components(2020, 1, 2, 3, 4, 5),
        1_577_934_245_000
    );

    // UUID validation & nil work; random UUIDs fail closed without entropy
    assert_eq!(rt.uuid_nil(), "00000000-0000-0000-0000-000000000000");
    assert!(rt.uuid_is_valid("550e8400-e29b-41d4-a716-446655440000"));
    assert!(!rt.uuid_is_valid("not-a-uuid"));
    assert_eq!(rt.uuid_v4(), "");
    assert_eq!(rt.uuid_v7(), "");

    // Host operations fail closed cleanly on NoopPlatform
    assert_eq!(rt.current_time_millis(), 0);
    assert_eq!(rt.time_timezone_offset(), 0);
    assert!(rt.read_line().is_err());
    assert!(rt.env_get("PATH").is_none());
    assert!(rt.env_args().is_empty());
    assert!(rt.random_bytes(16).is_empty());
    assert!(!rt.file_exists("/"));
    assert!(rt.http_get("https://example.invalid").is_err());

    // Execute float Opcode::Pow and portable syscalls inside a NoopPlatform VM
    let constants = vec![
        Value::Float(2.0),
        Value::Float(8.0),
        Value::String(Rc::new("abc".to_string())),
    ];
    let mut code = Vec::new();
    push_const(&mut code, 0);
    push_const(&mut code, 1);
    code.push(Opcode::Pow as u8);
    code.push(Opcode::Println as u8);
    push_const(&mut code, 2);
    push_syscall(&mut code, 72); // sha256("abc")
    code.push(Opcode::Println as u8);
    code.push(Opcode::Halt as u8);

    let mut vm = VM::with_platform(make_program(constants, code), Box::new(NoopPlatform));
    vm.set_capture_output(true);
    assert_eq!(vm.run().expect("noop VM run"), 0);
    assert_eq!(
        vm.get_output(),
        &[
            "256".to_string(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".to_string(),
        ]
    );
}

#[test]
fn noop_platform_fibers_channels_and_events_work_without_std_mpsc() {
    // Main spawns a worker that sends 99 on channel 1, then main receives and prints it.
    // Code layout:
    //   0..3:  LoadConst 0 (capacity = 1)
    //   3:     ChanNew
    //   4..7:  StoreLocal 0 (ch)
    //   7..10: LoadLocal 0 (ch)
    //  10..16: Spawn worker@27, arg_count=1
    //  16:     Pop (fiber handle)
    //  17..20: LoadLocal 0 (ch)
    //  20:     ChanRecv -> pushes (value, ok)
    //  21:     Pop (ok)
    //  22:     Println (value)
    //  23..26: LoadConst 1 (null)
    //  26:     Return
    //  -- worker @ 27 --
    //  27..30: LoadLocal 0 (ch)
    //  30..33: LoadConst 2 (99)
    //  33:     ChanSend
    //  34..37: LoadConst 1 (null)
    //  37:     Return
    let constants = vec![Value::Int(1), Value::Null, Value::Int(99)];
    let mut code = Vec::new();
    push_const(&mut code, 0);
    code.push(Opcode::ChanNew as u8);
    code.push(Opcode::StoreLocal as u8);
    code.extend_from_slice(&0u16.to_le_bytes());
    code.push(Opcode::LoadLocal as u8);
    code.extend_from_slice(&0u16.to_le_bytes());
    code.push(Opcode::Spawn as u8);
    code.extend_from_slice(&27u32.to_le_bytes());
    code.push(1u8);
    code.push(Opcode::Pop as u8);
    code.push(Opcode::LoadLocal as u8);
    code.extend_from_slice(&0u16.to_le_bytes());
    code.push(Opcode::ChanRecv as u8);
    code.push(Opcode::Pop as u8);
    code.push(Opcode::Println as u8);
    push_const(&mut code, 1);
    code.push(Opcode::Return as u8);
    assert_eq!(code.len(), 27);
    // worker @ 27
    code.push(Opcode::LoadLocal as u8);
    code.extend_from_slice(&0u16.to_le_bytes());
    push_const(&mut code, 2);
    code.push(Opcode::ChanSend as u8);
    push_const(&mut code, 1);
    code.push(Opcode::Return as u8);

    let mut vm = VM::with_platform(make_program(constants, code), Box::new(NoopPlatform));
    vm.set_fiber_mode(true);
    vm.set_capture_output(true);
    vm.enable_fiber_events();

    assert_eq!(vm.run().expect("fiber run"), 0);
    assert_eq!(vm.get_output(), &["99".to_string()]);
    let events = vm.drain_fiber_events();
    assert!(
        events.len() >= 4,
        "expected spawn/channel/state events, got {events:?}"
    );
    assert!(
        vm.drain_fiber_events().is_empty(),
        "draining clears the fiber event queue"
    );
}

#[test]
fn mock_platform_routes_read_line_and_propagates_eof_error() {
    let (platform, state) = MockPlatform::new();
    state
        .borrow_mut()
        .stdin_lines
        .push_back("typed-input".to_string());

    let mut code = Vec::new();
    push_syscall(&mut code, 3); // sys_read_line -> "typed-input"
    code.push(Opcode::Println as u8);
    code.push(Opcode::Halt as u8);

    let mut vm = VM::with_platform(make_program(vec![], code), Box::new(platform));
    assert_eq!(vm.run().expect("read_line should succeed"), 0);
    assert_eq!(state.borrow().output, vec!["println:typed-input"]);

    // Second call with an empty stdin queue must propagate Platform::read_line's Err.
    let (empty_platform, _) = MockPlatform::new();
    let mut eof_code = Vec::new();
    push_syscall(&mut eof_code, 3);
    eof_code.push(Opcode::Halt as u8);
    let mut vm2 = VM::with_platform(make_program(vec![], eof_code), Box::new(empty_platform));
    let err = vm2.run().expect_err("empty stdin must return error");
    assert!(err.contains("EOF"), "unexpected error: {err}");
}

#[cfg(not(feature = "std"))]
#[test]
fn nostd_regex_syscalls_fail_closed_with_explicit_error() {
    let constants = vec![
        Value::String(Rc::new("a+".to_string())),
        Value::String(Rc::new("aaa".to_string())),
    ];
    let mut code = Vec::new();
    push_const(&mut code, 0);
    push_const(&mut code, 1);
    push_syscall(&mut code, 170); // regex_match
    code.push(Opcode::Halt as u8);

    let mut vm = VM::with_platform(make_program(constants, code), Box::new(NoopPlatform));
    let err = vm
        .run()
        .expect_err("regex syscall must fail closed in no_std");
    assert!(
        err.contains("regex syscalls require the 'std' feature"),
        "unexpected error: {err}"
    );
}
