//! The registered launch path: `node .kimi-code/farukon-mcp-launcher.js`.
//!
//! Every test spawns the exact command line the MCP registration carries — `node`
//! and the checked-in launcher script, never `cargo run` — and speaks JSON-RPC to
//! it over its own stdin/stdout pipes, so the ensure-build step, the build-failure
//! report and the server handshake are exercised exactly as a connecting MCP client
//! sees them.
//!
//! The launcher starts the server with the INHERITED stdio, so the server is a
//! descendant of the `node` child and not of this test. Cleanup therefore goes
//! through a Windows JOB OBJECT carrying `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`: the
//! launcher is assigned to it immediately after it is spawned, and closing the job
//! ends the launcher and everything it started — including a `cargo`/`rustc` below
//! an interrupted rebuild. Nothing is ever ended by a process id.
//!
//! The launcher's own build is owned the same way inside the launcher: it runs as the
//! leader of its own process group on POSIX and is ended with `taskkill /T` on
//! Windows, so the build bound reaches the `rustc` and linker processes too.
//!
//! The two tests that rebuild or deliberately break the build are `#[ignore]`d:
//! they are slow, they move the shared release image aside, and they are run on
//! demand.

use std::io::{BufRead, BufReader, Write};
#[cfg(windows)]
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// How long one launcher start may take: the first run of a wiped build directory
/// performs a full release build of the server.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(1_800);

/// How long the server may take to exit once stdin is closed.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(120);

/// The launcher script, as the registration names it.
const LAUNCHER_SCRIPT: &str = ".kimi-code/farukon-mcp-launcher.js";

/// The seven tools the surface must publish.
const TOOLS: [&str; 7] = [
    "farukon_build",
    "farukon_cargo_test",
    "farukon_start",
    "farukon_stop",
    "farukon_status",
    "farukon_results",
    "farukon_logs",
];

/// The repository root: the parent of this crate.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crate directory has a parent")
        .to_path_buf()
}

/// A name unique to this run, so no artifact of one run can collide with another.
fn unique_id() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or_default()
    )
}

/// A build directory this test created and therefore owns.
///
/// The name is unique and created with `create_dir` (a directory's `create_new`), so
/// nothing pre-existing is ever overwritten, and only this directory is removed on
/// drop — never a path that existed before the test ran.
struct OwnedDir {
    path: PathBuf,
}

impl OwnedDir {
    fn create(name: &str) -> Self {
        let path = repo_root()
            .join("target")
            .join(format!("{name}-{}", unique_id()));
        std::fs::create_dir(&path)
            .unwrap_or_else(|error| panic!("cannot create {}: {error}", path.display()));
        Self { path }
    }
}

impl Drop for OwnedDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// The launcher script the registration runs.
fn launcher_path() -> PathBuf {
    repo_root().join(LAUNCHER_SCRIPT)
}

/// The executable name of the server, as Cargo writes it.
fn binary_name() -> String {
    format!("farukon_mcp{}", std::env::consts::EXE_SUFFIX)
}

/// The server binary the launcher is expected to start.
fn server_binary() -> PathBuf {
    repo_root()
        .join("target")
        .join("release")
        .join(binary_name())
}

// ---------------------------------------------------------------------------
// The job object that owns the whole launch
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod win32 {
    use std::io;

    /// A Win32 `HANDLE`.
    pub type Handle = isize;

    /// A Win32 `BOOL`.
    type Bool = i32;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *const core::ffi::c_void, name: *const u16) -> Handle;
        fn SetInformationJobObject(
            job: Handle,
            class: i32,
            information: *const core::ffi::c_void,
            length: u32,
        ) -> Bool;
        fn AssignProcessToJobObject(job: Handle, process: Handle) -> Bool;
        fn CloseHandle(handle: Handle) -> Bool;
    }

    /// `JobObjectExtendedLimitInformation`.
    const EXTENDED_LIMIT_INFORMATION: i32 = 9;

    /// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
    const LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

    /// `JOBOBJECT_BASIC_LIMIT_INFORMATION`.
    #[repr(C)]
    struct BasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity_mask: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    /// `IO_COUNTERS`.
    #[repr(C)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    /// `JOBOBJECT_EXTENDED_LIMIT_INFORMATION`.
    #[repr(C)]
    struct ExtendedLimitInformation {
        basic: BasicLimitInformation,
        io: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    /// Creates an anonymous job whose processes end when its last handle is closed.
    pub fn create_kill_on_close() -> io::Result<Handle> {
        // SAFETY: no security attributes and no name is the documented anonymous job.
        let job = unsafe { CreateJobObjectW(core::ptr::null(), core::ptr::null()) };
        if job == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: every field is an integer, so an all-zero value is a valid one.
        let mut limits: ExtendedLimitInformation = unsafe { core::mem::zeroed() };
        limits.basic.limit_flags = LIMIT_KILL_ON_JOB_CLOSE;
        let information = (&limits as *const ExtendedLimitInformation).cast();
        // SAFETY: `information` outlives the call and the length is its own size.
        let applied = unsafe {
            SetInformationJobObject(
                job,
                EXTENDED_LIMIT_INFORMATION,
                information,
                u32::try_from(core::mem::size_of::<ExtendedLimitInformation>())
                    .expect("the job limit struct fits a DWORD length"),
            )
        };
        if applied == 0 {
            let error = io::Error::last_os_error();
            close(job);
            return Err(error);
        }
        Ok(job)
    }

    /// Assigns the process `handle` to `job`.
    pub fn assign(job: Handle, process: Handle) -> io::Result<()> {
        // SAFETY: both handles are live and owned by the caller.
        if unsafe { AssignProcessToJobObject(job, process) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Closes a handle. A job ends every process it holds when its last handle goes.
    pub fn close(handle: Handle) {
        // SAFETY: the caller owns the handle and closes it exactly once, here.
        let _ = unsafe { CloseHandle(handle) };
    }
}

/// The job object owning one launcher and every process that launcher starts.
#[cfg(windows)]
struct Job {
    handle: Option<win32::Handle>,
}

#[cfg(windows)]
impl Job {
    fn create() -> std::io::Result<Self> {
        win32::create_kill_on_close().map(|handle| Self {
            handle: Some(handle),
        })
    }

    fn assign(&self, child: &Child) -> std::io::Result<()> {
        let handle = self
            .handle
            .expect("the job is assigned before it is closed");
        win32::assign(handle, child.as_raw_handle() as win32::Handle)
    }

    fn close(&mut self) {
        if let Some(handle) = self.handle.take() {
            win32::close(handle);
        }
    }
}

#[cfg(windows)]
impl Drop for Job {
    fn drop(&mut self) {
        self.close();
    }
}

/// A platform without job objects keeps a stub that owns nothing.
#[cfg(not(windows))]
struct Job;

#[cfg(not(windows))]
impl Job {
    fn create() -> std::io::Result<Self> {
        Ok(Self)
    }

    fn assign(&self, _child: &Child) -> std::io::Result<()> {
        Ok(())
    }

    fn close(&mut self) {}
}

// ---------------------------------------------------------------------------
// A launched server
// ---------------------------------------------------------------------------

/// One launcher process, with the pipes an MCP client would hold.
struct Launched {
    child: Child,
    job: Job,
    stdin: Option<ChildStdin>,
    frames: Receiver<String>,
    stderr: Arc<Mutex<String>>,
    next_id: u64,
}

impl Launched {
    /// Spawns the registered command line with extra environment variables.
    fn spawn(envs: &[(&str, &str)]) -> Self {
        let job = Job::create().expect("the job that owns the launch");
        let mut command = Command::new("node");
        command.arg(launcher_path()).current_dir(repo_root());
        for (name, value) in envs {
            command.env(name, value);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("node starts the launcher script");
        // The launcher and, by inheritance, every process it starts belong to the
        // job from this moment on.
        if let Err(error) = job.assign(&child) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("cannot assign the launcher to its job object: {error}");
        }
        let stdin = child.stdin.take().expect("stdin pipe");
        let stdout = child.stdout.take().expect("stdout pipe");
        let stderr_pipe = child.stderr.take().expect("stderr pipe");
        let (sender, frames) = channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr = Arc::new(Mutex::new(String::new()));
        let sink = Arc::clone(&stderr);
        thread::spawn(move || {
            for line in BufReader::new(stderr_pipe).lines().map_while(Result::ok) {
                if let Ok(mut text) = sink.lock() {
                    text.push_str(&line);
                    text.push('\n');
                }
            }
        });
        Self {
            child,
            job,
            stdin: Some(stdin),
            frames,
            stderr,
            next_id: 1,
        }
    }

    /// Writes one frame to the server's stdin.
    fn send(&mut self, frame: &Value) {
        let stdin = self.stdin.as_mut().expect("stdin is open");
        stdin
            .write_all(format!("{frame}\n").as_bytes())
            .expect("the server reads its stdin");
        stdin.flush().expect("flushed");
    }

    /// The next frame the server wrote, or a panic naming its stderr.
    fn next_frame(&mut self) -> Value {
        match self.frames.recv_timeout(LAUNCH_TIMEOUT) {
            Ok(line) => serde_json::from_str(&line)
                .unwrap_or_else(|error| panic!("non-JSON stdout line {line:?}: {error}")),
            Err(error) => panic!(
                "no frame within {LAUNCH_TIMEOUT:?}: {error}\nstderr: {}",
                self.stderr()
            ),
        }
    }

    /// Sends one request and returns the whole response frame.
    fn request(&mut self, method: &str, params: Option<Value>) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let frame = match params {
            Some(params) => json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
            None => json!({"jsonrpc": "2.0", "id": id, "method": method}),
        };
        self.send(&frame);
        let response = self.next_frame();
        assert_eq!(response["id"], json!(id), "response id echo: {response}");
        response
    }

    /// The MCP handshake, returning the `initialize` result.
    fn initialize(&mut self) -> Value {
        let response = self.request(
            "initialize",
            Some(json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "launch_path", "version": "1.0.0" },
            })),
        );
        assert!(
            response.get("error").is_none(),
            "the handshake was refused: {response}\nstderr: {}",
            self.stderr()
        );
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        response["result"].clone()
    }

    /// The collected stderr, for failure messages.
    fn stderr(&self) -> String {
        self.stderr
            .lock()
            .map(|text| text.clone())
            .unwrap_or_default()
    }

    /// Closes stdin, which is how an MCP client asks for an orderly shutdown.
    fn close_stdin(&mut self) {
        self.stdin = None;
    }

    /// Everything the launcher wrote to stdout, drained from the frame channel.
    fn stdout_text(&mut self) -> String {
        let mut lines = Vec::new();
        while let Ok(line) = self.frames.try_recv() {
            lines.push(line);
        }
        lines.join("\n")
    }

    /// Waits for the launcher process to exit, ending the launch on expiry.
    fn wait(&mut self, bound: Duration) -> ExitStatus {
        let deadline = Instant::now() + bound;
        loop {
            match self.child.try_wait().expect("the child can be polled") {
                Some(status) => return status,
                None if Instant::now() >= deadline => {
                    self.job.close();
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    panic!(
                        "the launcher did not exit within {bound:?}\nstderr: {}",
                        self.stderr()
                    );
                }
                None => thread::sleep(Duration::from_millis(50)),
            }
        }
    }
}

impl Drop for Launched {
    fn drop(&mut self) {
        // Closing stdin is the orderly request; the job is what guarantees that
        // nothing of this launch can outlive the test.
        self.stdin = None;
        self.job.close();
        let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ---------------------------------------------------------------------------
// The acceptance tests
// ---------------------------------------------------------------------------

#[test]
fn starts_from_a_built_binary() {
    let mut server = Launched::spawn(&[]);
    let started = server.initialize();
    assert_eq!(started["serverInfo"]["name"], "farukon-mcp", "{started}");
    assert!(
        started["protocolVersion"].is_string(),
        "the handshake negotiates a protocol version: {started}"
    );

    let listed = server.request("tools/list", None);
    assert!(
        listed.get("error").is_none(),
        "the tool surface is published: {listed}\nstderr: {}",
        server.stderr()
    );
    let tools: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .expect("a tools array")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(tools, TOOLS, "the seven tools are listed: {tools:?}");

    // A read-only status call through the registered launch path.
    let status = server.request(
        "tools/call",
        Some(json!({ "name": "farukon_status", "arguments": {} })),
    );
    assert!(
        status.get("error").is_none(),
        "the status call answers: {status}\nstderr: {}",
        server.stderr()
    );
    assert_eq!(status["result"]["isError"], false, "{status}");
    assert_eq!(
        status["result"]["structuredContent"]["count"], 0,
        "{status}"
    );

    server.close_stdin();
    let status = server.wait(SHUTDOWN_TIMEOUT);
    assert!(
        status.success(),
        "the server exits cleanly when the client closes stdin: {status:?}\nstderr: {}",
        server.stderr()
    );
}

#[test]
fn launch_never_goes_through_a_shimmed_cargo() {
    // 1. The launcher resolves a real cargo, never the rustup shim.
    let output = Command::new("node")
        .arg(launcher_path())
        .arg("--print-cargo-path")
        .current_dir(repo_root())
        .output()
        .expect("node runs the launcher");
    assert!(
        output.status.success(),
        "--print-cargo-path failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cargo = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    assert!(!cargo.is_empty(), "--print-cargo-path printed nothing");
    let cargo_path = Path::new(&cargo);
    assert!(
        cargo_path.is_file(),
        "the printed cargo does not exist: {cargo}"
    );
    let directory = cargo_path
        .parent()
        .expect("cargo has a directory")
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    assert!(
        !directory.ends_with("/.cargo/bin"),
        "the rustup shim is exactly what dies with \"unexpected argument '-p' found\": {cargo}"
    );
    assert!(
        cargo_path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| stem.eq_ignore_ascii_case("cargo")),
        "the printed path is a cargo executable: {cargo}"
    );

    // 2. Neither registration names cargo, `run` or the `-p` flag.
    assert!(
        launcher_path().is_file(),
        "the launcher script is checked in"
    );
    for registration in [".kimi-code/mcp.json", ".kimi-code/mcp.example.json"] {
        let path = repo_root().join(registration);
        let Ok(text) = std::fs::read_to_string(&path) else {
            // The local registration is gitignored: absent on a fresh clone.
            eprintln!("skip: {} is absent", path.display());
            continue;
        };
        let document: Value = serde_json::from_str(&text)
            .unwrap_or_else(|error| panic!("{} is not JSON: {error}", path.display()));
        let farukon = &document["mcpServers"]["farukon"];
        assert_eq!(
            farukon["command"],
            "node",
            "{} must start the launcher with node: {farukon}",
            path.display()
        );
        let args = farukon["args"]
            .as_array()
            .unwrap_or_else(|| panic!("{} carries an args array: {farukon}", path.display()));
        assert_eq!(
            args.len(),
            1,
            "{} passes exactly the launcher script: {args:?}",
            path.display()
        );
        let script = args[0].as_str().expect("the launcher script path");
        let script = script.replace('\\', "/");
        assert!(
            script.ends_with(LAUNCHER_SCRIPT),
            "{} points at {LAUNCHER_SCRIPT}: {script}",
            path.display()
        );
        for forbidden in ["cargo", "run", "-p"] {
            assert!(
                !args.iter().any(|argument| argument == forbidden),
                "{} must never carry {forbidden:?}: {args:?}",
                path.display()
            );
        }
    }
}

#[test]
fn the_launcher_has_a_closed_command_line_surface() {
    let help = Command::new("node")
        .arg(launcher_path())
        .arg("--help")
        .current_dir(repo_root())
        .output()
        .expect("node runs the launcher");
    assert!(help.status.success(), "{}", help.status);
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(text.contains("--print-cargo-path"), "{text}");
    assert!(text.contains("--print-binary-path"), "{text}");

    // An unknown option is refused with the documented `misuse` exit code.
    let misuse = Command::new("node")
        .arg(launcher_path())
        .arg("--execute-anything")
        .current_dir(repo_root())
        .output()
        .expect("node runs the launcher");
    assert_eq!(misuse.status.code(), Some(2), "{}", misuse.status);
    let stderr = String::from_utf8_lossy(&misuse.stderr);
    assert!(stderr.contains("unknown argument"), "{stderr}");
}

// ---------------------------------------------------------------------------
// The slow, mutating rebuild tests
// ---------------------------------------------------------------------------

/// A server binary renamed out of the way so the launcher has to rebuild it.
struct MovedBinary {
    original: PathBuf,
    backup: PathBuf,
}

impl MovedBinary {
    fn take() -> Self {
        let original = server_binary();
        // A unique backup name: a pre-existing path is never removed or reused.
        let backup = original.with_extension(format!("launch-path-backup-{}", unique_id()));
        std::fs::rename(&original, &backup)
            .unwrap_or_else(|error| panic!("cannot move {} aside: {error}", original.display()));
        Self { original, backup }
    }
}

impl Drop for MovedBinary {
    fn drop(&mut self) {
        if self.original.is_file() {
            // The launcher rebuilt the server: the stale backup this test made is dropped.
            let _ = std::fs::remove_file(&self.backup);
        } else {
            let _ = std::fs::rename(&self.backup, &self.original);
        }
    }
}

#[test]
#[ignore = "rebuilds the release server; run on demand with -- --ignored"]
fn rebuilds_when_the_binary_is_missing() {
    let moved = MovedBinary::take();
    assert!(
        !moved.original.is_file(),
        "the server binary was moved out of the way: {}",
        moved.original.display()
    );

    let mut server = Launched::spawn(&[]);
    let started = server.initialize();
    assert_eq!(
        started["serverInfo"]["name"],
        "farukon-mcp",
        "the launcher rebuilt the server and connected: {started}\nstderr: {}",
        server.stderr()
    );
    assert!(
        moved.original.is_file(),
        "the launcher wrote the rebuilt server to {}",
        moved.original.display()
    );
    let listed = server.request("tools/list", None);
    assert_eq!(
        listed["result"]["tools"]
            .as_array()
            .map(|tools| tools.len()),
        Some(7),
        "{listed}\nstderr: {}",
        server.stderr()
    );

    server.close_stdin();
    let _ = server.wait(SHUTDOWN_TIMEOUT);
}

#[test]
#[ignore = "deliberately fails a release build; run on demand with -- --ignored"]
fn build_failure_is_reported_clearly() {
    // An unusable compiler flag and a build directory of this test's own: the build
    // cannot succeed and the shared build directory is left untouched.
    let broken_target = OwnedDir::create("launch-path-build-failure");
    let target = broken_target.path.to_string_lossy().into_owned();

    let mut server = Launched::spawn(&[
        ("RUSTFLAGS", "--farukon-launch-path-rejects-this-flag"),
        ("CARGO_TARGET_DIR", &target),
    ]);
    let status = server.wait(LAUNCH_TIMEOUT);
    let stderr = server.stderr();
    let stdout = server.stdout_text();
    assert!(
        !status.success(),
        "a failed build never reports a working connection: {status:?}"
    );
    assert!(
        stdout.is_empty(),
        "a failed build writes nothing to the protocol stream: {stdout:?}"
    );
    assert!(
        stderr.contains("could not be built") && stderr.contains("FAILED"),
        "the failure is reported as a failure: {stderr}"
    );
    assert!(
        stderr.contains("cargo build --release -p farukon_mcp"),
        "the report names the exact command to run: {stderr}"
    );
    assert!(
        stderr.contains(&binary_name()),
        "the report names the expected server binary: {stderr}"
    );
}

// ---------------------------------------------------------------------------
// The build bound and the whole build tree
// ---------------------------------------------------------------------------

/// Review finding 9, boundary half: the bound the launcher accepts is a validated
/// input, so an impossible value is refused before any build is spawned — never read
/// as a zero bound or as an infinite one.
#[test]
fn an_invalid_build_bound_is_refused_before_any_build() {
    // The bound is refused before the launcher touches the filesystem, so this
    // test-owned parent stays empty; the build path below it must never be created.
    let parent = OwnedDir::create("launch-path-invalid-bound");
    let target = parent.path.join("build");
    let target_value = target.to_string_lossy().into_owned();
    for (configured, expected) in [
        ("0", "1000"),
        ("999", "1000"),
        ("abc", "whole number"),
        ("1.5", "whole number"),
        ("999999999999", "86400000"),
    ] {
        let output = Command::new("node")
            .arg(launcher_path())
            .current_dir(repo_root())
            .env("CARGO_TARGET_DIR", &target_value)
            .env("FARUKON_MCP_BUILD_TIMEOUT_MS", configured)
            .stdin(Stdio::null())
            .output()
            .expect("node runs the launcher");
        assert!(!output.status.success(), "{configured}: {}", output.status);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("FARUKON_MCP_BUILD_TIMEOUT_MS") && stderr.contains(expected),
            "{configured}: {stderr}"
        );
        assert!(
            output.stdout.is_empty(),
            "{configured} writes nothing to the protocol stream: {:?}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
    assert!(
        !target.exists(),
        "a refused bound never starts, so it creates no build directory"
    );
}

/// Review finding 9, ownership half: the build bound owns the whole build tree, not
/// only the direct `cargo`, so a `rustc`/linker descendant cannot outlive a build
/// that was reported as stopped.
///
/// The stub stands in for cargo and starts a descendant that would leave evidence
/// after two seconds. Only a bound that ends the build's process group prevents it.
/// This is Unix-only because the stub must be an executable script; on Windows such a
/// stub cannot be spawned without a shell, so the Windows path (`taskkill /T`) is
/// implemented but not exercised by this test.
#[cfg(unix)]
#[test]
fn a_build_timeout_ends_the_whole_build_tree() {
    use std::os::unix::fs::PermissionsExt;

    let directory = OwnedDir::create("launch-path-build-tree");
    let evidence = directory.path.join("descendant-survived.txt");
    let stub = directory.path.join("fake-cargo.sh");
    std::fs::write(
        &stub,
        "#!/bin/sh\n( sleep 2; : > \"$FARUKON_LAUNCH_PATH_EVIDENCE\" ) &\nsleep 60\n",
    )
    .expect("a stub cargo");
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755))
        .expect("an executable stub");

    let output = Command::new("node")
        .arg(launcher_path())
        .current_dir(repo_root())
        .env("CARGO", &stub)
        .env("CARGO_TARGET_DIR", directory.path.join("target"))
        .env("FARUKON_MCP_BUILD_TIMEOUT_MS", "1000")
        .env("FARUKON_LAUNCH_PATH_EVIDENCE", &evidence)
        .stdin(Stdio::null())
        .output()
        .expect("node runs the launcher");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "a timed-out build fails: {stderr}"
    );
    assert!(
        stderr.contains("did not finish within"),
        "the timeout is reported: {stderr}"
    );
    thread::sleep(Duration::from_secs(3));
    assert!(
        !evidence.exists(),
        "a descendant of the build outlived the bound: {}",
        evidence.display()
    );
}
