//! Bounded, spawn-owned subprocesses: the Cargo runner and the optimizer runs.
//!
//! Everything about a child process is fixed here and in [`crate::tools`]: the
//! executables are Cargo and the release `Farukon_2` binary, the argument lists are
//! closed, the working directory is the repository, stdin is never inherited, and
//! both output streams are captured with a hard byte and line bound. No caller can
//! name an executable, a flag, a shell string, a working directory, an environment
//! variable or an output file.
//!
//! Every child is owned by the [`Job`] created for its spawn, so a timeout, an
//! explicit stop, the end of stdio and the death of this server all end the whole
//! tree below it. Nothing is ever ended by process id: an id can be recycled onto a
//! stranger between the lookup and the kill, and it reaches a process this server
//! never started.
//!
//! The captured text is redacted ([`redact`]) before it leaves this module, so a
//! line a build or an optimizer prints by accident cannot carry a password, a token
//! or a secret reference into a tool response. Process environments are never
//! captured at all.

use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use chrono::{DateTime, Utc};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};

/// Bytes of child output kept per stream, oldest dropped first.
pub const MAX_OUTPUT_BYTES: usize = 64 * 1024;

/// Lines of child output kept per tool call, oldest dropped first.
pub const MAX_OUTPUT_LINES: usize = 400;

/// What is printed instead of a secret.
pub const REDACTED: &str = "<redacted>";

/// Lower-cased fragments that mark the value after them as secret-bearing.
const SECRET_SIGNS: [&str; 7] = [
    "password",
    "passwd",
    "token",
    "secret",
    "api_key",
    "apikey",
    "private_key",
];

/// Shortest environment value that is scrubbed wherever it appears.
///
/// A one-character secret matched verbatim would eat every occurrence of that
/// character and destroy the very output the operator needs to read, so short
/// values are only scrubbed where they stand alone (see [`replace_secret`]).
const MIN_SCRUB_BYTES: usize = 8;

/// A Windows job object holding every process one spawn created.
///
/// The job is created before the child, the child is assigned to it through the
/// handle the spawn returned, and `KILL_ON_JOB_CLOSE` means the tree dies with the
/// last reference to this value — including when this server disappears without
/// running its own shutdown path.
#[cfg(windows)]
mod job {
    use std::ffi::c_void;
    use std::io;

    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: i32 = 9;

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_operations: u64,
        write_operations: u64,
        other_operations: u64,
        read_bytes: u64,
        write_bytes: u64,
        other_bytes: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimitInformation {
        basic: BasicLimitInformation,
        io: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            job: *mut c_void,
            class: i32,
            information: *const c_void,
            length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
        fn TerminateJobObject(job: *mut c_void, exit_code: u32) -> i32;
        fn CloseHandle(object: *mut c_void) -> i32;
    }

    /// One owned job object.
    pub struct Job {
        handle: *mut c_void,
    }

    // The handle is an opaque kernel object; every method is a synchronous
    // kernel call, so sharing it across tasks is sound.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    impl Job {
        /// Creates a job that ends its processes when it is closed.
        pub fn create() -> io::Result<Self> {
            let handle = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = Self { handle };
            let limits = ExtendedLimitInformation {
                basic: BasicLimitInformation {
                    limit_flags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                    ..BasicLimitInformation::default()
                },
                ..ExtendedLimitInformation::default()
            };
            let length =
                u32::try_from(std::mem::size_of::<ExtendedLimitInformation>()).unwrap_or(u32::MAX);
            let assigned = unsafe {
                SetInformationJobObject(
                    job.handle,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                    std::ptr::from_ref(&limits).cast(),
                    length,
                )
            };
            if assigned == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(job)
        }

        /// Assigns a process the spawn returned to this job.
        pub fn assign(&self, process: *mut c_void) -> io::Result<()> {
            match unsafe { AssignProcessToJobObject(self.handle, process) } {
                0 => Err(io::Error::last_os_error()),
                _ => Ok(()),
            }
        }

        /// Ends every process in the job.
        pub fn terminate(&self) {
            unsafe {
                TerminateJobObject(self.handle, 1);
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }
}

/// The owner of every process one spawn created on a Unix host.
///
/// Every spawn asks for a process group of its own (`process_group(0)`), so the
/// child becomes its group's leader: the `rustc` inside a `cargo` and the linkers
/// below that inherit the group. Ending the group with `SIGKILL` therefore ends the
/// whole tree, which is exactly what the job object does on Windows.
#[cfg(unix)]
mod job {
    use std::io;
    use std::sync::atomic::{AtomicI32, Ordering};

    /// `SIGKILL`, on every Unix this server runs on.
    const SIGKILL: i32 = 9;

    unsafe extern "C" {
        /// Ends the process group `group`.
        fn killpg(group: i32, signal: i32) -> i32;
    }

    /// One owned process group.
    ///
    /// The group id is the pid of the child the spawn created, recorded once and
    /// never looked up again: no signal is ever sent to a process this server did
    /// not start.
    pub struct Job {
        group: AtomicI32,
    }

    impl Job {
        /// A group that is not assigned yet.
        pub fn create() -> io::Result<Self> {
            Ok(Self {
                group: AtomicI32::new(0),
            })
        }

        /// Records the group the freshly spawned child leads.
        pub fn assign(&self, group: i32) -> io::Result<()> {
            self.group.store(group, Ordering::SeqCst);
            Ok(())
        }

        /// Ends every process in the group.
        pub fn terminate(&self) {
            let group = self.group.load(Ordering::SeqCst);
            if group > 0 {
                // SAFETY: `killpg` has no precondition; a group that is already gone
                // answers `ESRCH`, which is the state this call wants.
                unsafe {
                    killpg(group, SIGKILL);
                }
            }
        }
    }
}

/// The no-op owner of a platform with neither job objects nor Unix process groups.
///
/// The child is still started with `kill_on_drop`, and [`OwnedRun::drop`] still
/// kills it, so the ownership rule holds; there is no portable way to reach the
/// descendants here, and this server is only built on Windows and Unix.
#[cfg(not(any(windows, unix)))]
mod job {
    use std::ffi::c_void;
    use std::io;

    /// A platform without job objects.
    pub struct Job;

    impl Job {
        /// Nothing to create.
        pub fn create() -> io::Result<Self> {
            Ok(Self)
        }

        /// No assignment is needed.
        pub fn assign(&self, _process: *mut c_void) -> io::Result<()> {
            Ok(())
        }

        /// Nothing to terminate here.
        pub fn terminate(&self) {}
    }
}

use job::Job;

/// Records the process group of a freshly spawned child, on Unix.
///
/// The spawn asked for a group of its own, so the group id is the child's own pid. A
/// child whose group cannot be recorded is ended again: a process this server cannot
/// end must not run.
#[cfg(unix)]
fn adopt_group(owner: &Job, child: &mut Child, executable: &Path) -> Result<(), SpawnError> {
    let group = child.id().and_then(|id| i32::try_from(id).ok());
    let refused = match group {
        Some(group) => owner.assign(group).is_err(),
        None => true,
    };
    if refused {
        let _ = child.start_kill();
        return Err(SpawnError {
            message: format!(
                "{} was started and ended again, because its process group could not be owned",
                executable.display()
            ),
        });
    }
    Ok(())
}

/// The bounded, redacted result of one short-lived child process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    /// The captured text, redacted, newline-joined.
    pub text: String,
    /// The child exited inside the bound.
    pub completed: bool,
    /// The child was killed because the bound elapsed.
    pub timed_out: bool,
    /// The exit code, when the child exited normally.
    pub exit_code: Option<i32>,
    /// True when the child exited with code zero inside the bound.
    pub success: bool,
    /// How long the child ran.
    pub duration_ms: u64,
    /// When the child was started (RFC 3339, UTC), for the report only.
    pub started_at: DateTime<Utc>,
    /// True when output was dropped by the byte or line bound.
    pub truncated: bool,
    /// Total bytes the child produced, before the bound was applied.
    pub total_bytes: u64,
}

impl Output {
    /// The payload a tool returns for this process.
    pub fn to_value(&self, executable: &str, args: &[String]) -> serde_json::Value {
        serde_json::json!({
            "executable": executable,
            "args": args,
            "ok": self.success,
            "completed": self.completed,
            "timed_out": self.timed_out,
            "exit_code": self.exit_code,
            "duration_ms": self.duration_ms,
            "started_at": self.started_at.to_rfc3339(),
            "truncated": self.truncated,
            "total_bytes": self.total_bytes,
            "output": self.text,
        })
    }
}

/// Why a child could not be run at all.
#[derive(Debug)]
pub struct SpawnError {
    /// The explanation, naming the executable but never the environment.
    pub message: String,
}

impl std::fmt::Display for SpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SpawnError {}

/// What one captured stream kept.
#[derive(Debug, Default)]
struct Capture {
    bytes: Vec<u8>,
    truncated: bool,
    total_bytes: u64,
}

impl Capture {
    /// Appends a chunk, keeping the tail once the byte bound is reached.
    fn push(&mut self, chunk: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(chunk.len() as u64);
        self.bytes.extend_from_slice(chunk);
        if self.bytes.len() > MAX_OUTPUT_BYTES {
            let dropped = self.bytes.len() - MAX_OUTPUT_BYTES;
            self.bytes.drain(..dropped);
            self.truncated = true;
        }
    }

    /// The redacted, line-bounded view of what was kept.
    fn view(&self, limit: usize) -> StreamView {
        let text = String::from_utf8_lossy(&self.bytes);
        StreamView {
            text: bounded_lines(&redact(&text), limit),
            total_bytes: self.total_bytes,
            truncated: self.truncated,
        }
    }
}

/// What one captured stream held when it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamView {
    /// The redacted tail of the stream.
    pub text: String,
    /// Total bytes the child produced on that stream.
    pub total_bytes: u64,
    /// True when the byte bound dropped output.
    pub truncated: bool,
}

impl StreamView {
    /// The payload of one stream inside a tool response.
    pub fn to_value(&self) -> serde_json::Value {
        serde_json::json!({
            "total_bytes": self.total_bytes,
            "truncated": self.truncated,
            "text": self.text,
        })
    }
}

/// What one stop left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopReport {
    /// The exit code, when the child exited normally.
    pub exit_code: Option<i32>,
    /// True when the child had already finished before the stop was asked for.
    pub already_exited: bool,
    /// True when the child was killed by its own bound rather than by this stop.
    pub timed_out: bool,
    /// How long the stop itself took.
    pub stop_ms: u64,
}

/// Runs `executable` with the closed argument list `args` inside `cwd`.
///
/// The child is owned before it is started: one [`Job`] is created for this call,
/// the child is assigned to it by the handle the spawn returned, and the job is
/// retained for as long as the child runs. When `timeout` elapses the job is
/// terminated, so the bound takes the whole tree below the child with it — the
/// `rustc` inside a `cargo`, and the linkers below that.
pub async fn run(
    executable: &Path,
    args: &[String],
    cwd: &Path,
    timeout: Duration,
) -> Result<Output, SpawnError> {
    let started = Instant::now();
    let started_at = Utc::now();
    let owner = Arc::new(Job::create().map_err(|error| SpawnError {
        message: format!(
            "the process {} runs could not be owned, so it was not started: {error}",
            executable.display()
        ),
    })?);
    let mut command = Command::new(executable);
    command
        .args(args)
        .current_dir(cwd)
        // stdin is never inherited: no tool may feed input to a child.
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        // A group of its own, so the bound can end the whole tree below it.
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|error| SpawnError {
        message: format!("could not start {}: {error}", executable.display()),
    })?;
    #[cfg(unix)]
    adopt_group(&owner, &mut child, executable)?;
    #[cfg(windows)]
    {
        // The handle the spawn returned, and never a lookup: the process this job
        // holds is the very object that was started. A child that cannot be
        // assigned is ended again through the same handle, because a process this
        // server cannot end must not run.
        let handle = child.raw_handle().ok_or_else(|| SpawnError {
            message: format!(
                "{} was started without a process handle, so it could not be owned",
                executable.display()
            ),
        })?;
        if let Err(refusal) = owner.assign(handle) {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(SpawnError {
                message: format!(
                    "{} was started and ended again, because it could not be given an owner: \
                     {refusal}",
                    executable.display()
                ),
            });
        }
    }
    let stdout = child
        .stdout
        .take()
        .context("captured stdout")
        .map_err(|error| SpawnError {
            message: error.to_string(),
        })?;
    let stderr = child
        .stderr
        .take()
        .context("captured stderr")
        .map_err(|error| SpawnError {
            message: error.to_string(),
        })?;
    let stdout = tokio::spawn(read_into(stdout, Arc::new(Mutex::new(Capture::default()))));
    let stderr = tokio::spawn(read_into(stderr, Arc::new(Mutex::new(Capture::default()))));

    let (status, timed_out) = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(status) => (status.ok(), false),
        Err(_) => {
            // The bound elapsed: terminating the job ends every process it holds.
            owner.terminate();
            let _ = child.wait().await;
            (None, true)
        }
    };

    let mut total_bytes = 0u64;
    let mut truncated = false;
    let mut text = String::new();
    for handle in [stdout, stderr] {
        if let Ok(captured) = handle.await {
            let captured = captured
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let view = captured.view(MAX_OUTPUT_LINES);
            total_bytes = total_bytes.saturating_add(view.total_bytes);
            truncated |= view.truncated;
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&view.text);
        }
    }
    let exit_code = status.and_then(|status| status.code());
    let success = matches!(exit_code, Some(0)) && !timed_out;
    Ok(Output {
        text,
        completed: !timed_out,
        timed_out,
        exit_code,
        success,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        started_at,
        truncated,
        total_bytes,
    })
}

/// Reads a stream into its shared capture until the end of the stream, and hands the
/// capture back so a joined reader task owns the whole result.
async fn read_into<R: AsyncRead + Unpin>(
    mut stream: R,
    capture: Arc<Mutex<Capture>>,
) -> Arc<Mutex<Capture>> {
    let mut chunk = [0u8; 8 * 1024];
    loop {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => capture
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(&chunk[..read]),
        }
    }
    capture
}

/// Keeps the last `limit` lines of `text`.
pub fn bounded_lines(text: &str, limit: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= limit {
        return text.to_owned();
    }
    lines[lines.len() - limit..].join("\n")
}

/// A long-running child this server owns until it is stopped or the server exits.
///
/// The child, its job and the two capture buffers live in this value; the reader
/// tasks and the watchdog keep only shared handles, so dropping it ends the tree
/// and leaves no task pointing at a closed kernel object.
pub struct OwnedRun {
    child: Child,
    owner: Arc<Job>,
    stdout: Arc<Mutex<Capture>>,
    stderr: Arc<Mutex<Capture>>,
    readers: Vec<tokio::task::JoinHandle<Arc<Mutex<Capture>>>>,
    watchdog: Option<tokio::task::JoinHandle<()>>,
    finished: Arc<AtomicBool>,
    timed_out: Arc<AtomicBool>,
    started: Instant,
    started_at: DateTime<Utc>,
    exited: bool,
    exit_code: Option<i32>,
}

impl OwnedRun {
    /// Starts `executable` with the closed argument list `args` inside `cwd`, bounded
    /// by `timeout`.
    pub fn spawn(
        executable: &Path,
        args: &[String],
        cwd: &Path,
        timeout: Duration,
    ) -> Result<Self, SpawnError> {
        let owner = Arc::new(Job::create().map_err(|error| SpawnError {
            message: format!(
                "the process {} runs could not be owned, so it was not started: {error}",
                executable.display()
            ),
        })?);
        let mut command = Command::new(executable);
        command
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        {
            // A group of its own, so a stop or the bound ends the whole tree.
            command.process_group(0);
        }
        let mut child = command.spawn().map_err(|error| SpawnError {
            message: format!("could not start {}: {error}", executable.display()),
        })?;
        #[cfg(unix)]
        adopt_group(&owner, &mut child, executable)?;
        #[cfg(windows)]
        {
            let handle = child.raw_handle().ok_or_else(|| SpawnError {
                message: format!(
                    "{} was started without a process handle, so it could not be owned",
                    executable.display()
                ),
            })?;
            if let Err(refusal) = owner.assign(handle) {
                return Err(SpawnError {
                    message: format!(
                        "{} was started and ended again, because it could not be given an owner: \
                         {refusal}",
                        executable.display()
                    ),
                });
            }
        }
        let stdout = child.stdout.take().ok_or_else(|| SpawnError {
            message: format!(
                "{} was started without a captured stdout",
                executable.display()
            ),
        })?;
        let stderr = child.stderr.take().ok_or_else(|| SpawnError {
            message: format!(
                "{} was started without a captured stderr",
                executable.display()
            ),
        })?;
        let stdout_capture = Arc::new(Mutex::new(Capture::default()));
        let stderr_capture = Arc::new(Mutex::new(Capture::default()));
        let readers = vec![
            tokio::spawn(read_into(stdout, Arc::clone(&stdout_capture))),
            tokio::spawn(read_into(stderr, Arc::clone(&stderr_capture))),
        ];
        let finished = Arc::new(AtomicBool::new(false));
        let timed_out = Arc::new(AtomicBool::new(false));
        let watchdog = {
            let owner = Arc::clone(&owner);
            let finished = Arc::clone(&finished);
            let timed_out = Arc::clone(&timed_out);
            tokio::spawn(async move {
                tokio::time::sleep(timeout).await;
                if finished.load(Ordering::SeqCst) {
                    return;
                }
                timed_out.store(true, Ordering::SeqCst);
                owner.terminate();
            })
        };
        Ok(Self {
            child,
            owner,
            stdout: stdout_capture,
            stderr: stderr_capture,
            readers,
            watchdog: Some(watchdog),
            finished,
            timed_out,
            started: Instant::now(),
            started_at: Utc::now(),
            exited: false,
            exit_code: None,
        })
    }

    /// When the child was started (UTC).
    pub fn started_at(&self) -> DateTime<Utc> {
        self.started_at
    }

    /// How long the child has been running, or ran.
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// True when the bound killed the child.
    pub fn timed_out(&self) -> bool {
        self.timed_out.load(Ordering::SeqCst)
    }

    /// The exit code, once the child was reaped.
    pub fn exit_code(&self) -> Option<i32> {
        self.exit_code
    }

    /// True while the child has not been reaped.
    pub fn running(&mut self) -> bool {
        self.poll();
        !self.exited
    }

    /// Reaps the child when it has finished, recording its exit code.
    fn poll(&mut self) {
        if self.exited {
            return;
        }
        if let Ok(Some(status)) = self.child.try_wait() {
            self.exited = true;
            self.exit_code = status.code();
            self.finished.store(true, Ordering::SeqCst);
        }
    }

    /// The redacted tails of both captured streams.
    pub fn views(&self, limit: usize) -> (StreamView, StreamView) {
        let stdout = self
            .stdout
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .view(limit);
        let stderr = self
            .stderr
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .view(limit);
        (stdout, stderr)
    }

    /// Ends the child and its whole tree within `timeout`.
    pub async fn stop(&mut self, timeout: Duration) -> StopReport {
        let started = Instant::now();
        self.poll();
        let already_exited = self.exited;
        if !already_exited {
            self.owner.terminate();
            let reaped = tokio::time::timeout(timeout, self.child.wait()).await;
            if reaped.is_err() {
                // Last resort through the spawn-owned handle, never through a pid.
                let _ = self.child.start_kill();
                let _ = self.child.wait().await;
            }
            self.exited = true;
            if let Ok(Ok(status)) = reaped {
                self.exit_code = status.code();
            }
            self.finished.store(true, Ordering::SeqCst);
        }
        if let Some(watchdog) = self.watchdog.take() {
            watchdog.abort();
        }
        for reader in self.readers.drain(..) {
            if tokio::time::timeout(timeout, reader).await.is_err() {
                // A stream that never closes does not hold the stop open.
            }
        }
        StopReport {
            exit_code: self.exit_code,
            already_exited,
            timed_out: self.timed_out(),
            stop_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        }
    }
}

impl Drop for OwnedRun {
    fn drop(&mut self) {
        // The registry is the only owner; a value dropped without an explicit stop
        // still ends its tree through the job and the spawn-owned handle.
        self.finished.store(true, Ordering::SeqCst);
        self.owner.terminate();
        let _ = self.child.start_kill();
        for reader in self.readers.drain(..) {
            reader.abort();
        }
        if let Some(watchdog) = self.watchdog.take() {
            watchdog.abort();
        }
    }
}

/// Redacts secret-bearing values.
///
/// Two independent passes, because either alone leaks:
/// 1. every environment value whose *name* looks secret-bearing and is long enough
///    to be a real secret is scrubbed wherever it appears;
/// 2. the value after a secret-signing key (`password=…`, `"token": "…"`) is
///    replaced by [`REDACTED`].
pub fn redact(text: &str) -> String {
    redact_signed_values(&scrub_secrets(text))
}

/// Removes every configured secret value from `text`.
fn scrub_secrets(text: &str) -> String {
    let mut values: Vec<String> = Vec::new();
    for (name, value) in std::env::vars_os() {
        // A non-Unicode name/value is not a configured secret this server can name;
        // skip it instead of panicking on the environment.
        let (Ok(name), Ok(value)) = (name.into_string(), value.into_string()) else {
            continue;
        };
        if value.len() >= MIN_SCRUB_BYTES && is_secret_env_name(&name) {
            values.push(value);
        }
    }
    values.sort();
    values.dedup();
    scrub_values(text, &values)
}

/// Replaces every value in `values` (longest first) with [`REDACTED`].
fn scrub_values(text: &str, values: &[String]) -> String {
    let mut ordered: Vec<&str> = values
        .iter()
        .map(String::as_str)
        .filter(|value| !value.is_empty())
        .collect();
    ordered.sort_by_key(|value| std::cmp::Reverse(value.len()));
    ordered.dedup();
    let mut scrubbed = text.to_owned();
    for value in ordered {
        scrubbed = replace_secret(&scrubbed, value);
    }
    scrubbed
}

/// Replaces one secret value with [`REDACTED`].
///
/// A value of [`MIN_SCRUB_BYTES`] or more is replaced wherever it appears; a shorter
/// one only where it stands alone, because a one-byte secret matched verbatim would
/// redact large parts of an ordinary build log.
fn replace_secret(text: &str, value: &str) -> String {
    if value.len() >= MIN_SCRUB_BYTES {
        return text.replace(value, REDACTED);
    }
    replace_whole_token(text, value)
}

/// Replaces `value` only where it is not part of a longer word.
fn replace_whole_token(text: &str, value: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut copied = 0;
    let mut searched = 0;
    while let Some(offset) = text[searched..].find(value) {
        let start = searched + offset;
        let end = start + value.len();
        searched = end;
        let flanks = text[..start].chars().next_back();
        let follows = text[end..].chars().next();
        if !is_token_boundary(flanks) || !is_token_boundary(follows) {
            continue;
        }
        output.push_str(&text[copied..start]);
        output.push_str(REDACTED);
        copied = end;
    }
    output.push_str(&text[copied..]);
    output
}

/// True when `character` can flank a whole-token secret: nothing that would make the
/// match part of a longer word, number or identifier.
fn is_token_boundary(character: Option<char>) -> bool {
    character.is_none_or(|character| !(character.is_alphanumeric() || character == '_'))
}

/// True when `name` looks secret-bearing.
fn is_secret_env_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SECRET_SIGNS.iter().any(|sign| lower.contains(sign))
}

/// Redacts the value that follows a secret-signing key.
fn redact_signed_values(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let lower = rest.to_ascii_lowercase();
        let mut best: Option<usize> = None;
        for sign in SECRET_SIGNS {
            if let Some(position) = lower.find(sign)
                && best.is_none_or(|current| position < current)
            {
                best = Some(position);
            }
        }
        let Some(start) = best else {
            output.push_str(rest);
            break;
        };
        let key_end = lower[start..]
            .find(|character: char| !character.is_ascii_alphanumeric() && character != '_')
            .map(|offset| start + offset)
            .unwrap_or(lower.len());
        output.push_str(&rest[..key_end]);
        let tail = &rest[key_end..];
        let Some(value_start) = secret_value_start(tail) else {
            // The sign is only a word here (`token bucket`): keep one character and
            // keep scanning, so the pass always advances.
            match tail.char_indices().nth(1) {
                Some((offset, _)) => {
                    output.push_str(&tail[..offset]);
                    rest = &tail[offset..];
                }
                None => {
                    output.push_str(tail);
                    break;
                }
            }
            continue;
        };
        let value_end = tail[value_start..]
            .char_indices()
            .find(|(_, character)| ends_secret_value(*character))
            .map(|(index, _)| value_start + index)
            .unwrap_or(tail.len());
        output.push_str(&tail[..value_start]);
        if value_end > value_start {
            output.push_str(REDACTED);
        }
        rest = &tail[value_end..];
    }
    output
}

/// Where the value of a secret-signing key starts.
///
/// `tail` begins right after the key. The separator may be `=` or `:`, may carry
/// whitespace on either side, and key and value may be quoted, so `password=x`,
/// `password = x`, `"token": "x"` and `"token" : "x"` all name a value here. Returns
/// the byte index where the value starts, or `None` when this occurrence is only a
/// word (`token bucket`).
fn secret_value_start(tail: &str) -> Option<usize> {
    let bytes = tail.as_bytes();
    let mut index = skip_blanks(bytes, 0);
    if matches!(bytes.get(index), Some(b'"' | b'\'')) {
        // The closing quote of a quoted key.
        index = skip_blanks(bytes, index + 1);
    }
    if !matches!(bytes.get(index), Some(b'=' | b':')) {
        return None;
    }
    let mut value_start = skip_blanks(bytes, index + 1);
    if matches!(bytes.get(value_start), Some(b'"' | b'\'')) {
        value_start += 1;
    }
    Some(value_start)
}

/// The index of the first byte at or after `start` that is not a space or a tab.
fn skip_blanks(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    while matches!(bytes.get(index), Some(b' ' | b'\t')) {
        index += 1;
    }
    index
}

/// True when `character` ends a secret value.
fn ends_secret_value(character: char) -> bool {
    matches!(
        character,
        ' ' | '\t' | ',' | ';' | '"' | '\'' | '`' | '\n' | '\r' | '}' | ')' | ']'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_assignments_and_json_fields() {
        let text = "password=hunter2\n{\"token\": \"abc123\", \"read_only\": true}";
        let redacted = redact(text);
        assert!(!redacted.contains("hunter2"), "{redacted}");
        assert!(!redacted.contains("abc123"), "{redacted}");
        assert!(redacted.contains(REDACTED), "{redacted}");
        assert!(redacted.contains("read_only"), "{redacted}");
    }

    #[test]
    fn scrubs_a_configured_secret_value_of_any_length() {
        let values = vec![
            "connection-password-0123456789".to_owned(),
            "short".to_owned(),
        ];
        let text = "stdout: connection-password-0123456789 and short but not shortbread";
        let scrubbed = scrub_values(text, &values);
        assert!(
            !scrubbed.contains("connection-password-0123456789"),
            "{scrubbed}"
        );
        assert_eq!(scrubbed.matches(REDACTED).count(), 2, "{scrubbed}");
        assert!(
            scrubbed.contains("shortbread"),
            "a longer word that merely starts with a short secret stays readable: {scrubbed}"
        );
    }

    #[test]
    fn a_short_value_matches_only_whole_tokens() {
        assert_eq!(
            replace_secret("a b ab a", "a"),
            format!("{REDACTED} b ab {REDACTED}")
        );
        assert_eq!(
            replace_secret("pre-12345678-post", "12345678"),
            format!("pre-{REDACTED}-post")
        );
    }

    #[test]
    fn keeps_ordinary_text_readable() {
        let text = "   Compiling farukon_core v3.3.1\n    Finished dev profile";
        assert_eq!(redact(text), text);
    }

    /// Review finding 5: whitespace around the separator used to hide the value.
    #[test]
    fn redacts_a_signed_value_whatever_the_spacing() {
        let secret = "synthetic-value-0123456789";
        for text in [
            format!("password={secret}"),
            format!("password = {secret}"),
            format!("password\t:\t{secret}"),
            format!(r#"{{"token" : "{secret}"}}"#),
            format!(r#"{{"token":  "{secret}"}}"#),
            format!(r#"{{"api_key" = '{secret}'}}"#),
            format!("private_key : {secret},"),
        ] {
            let redacted = redact(&text);
            assert!(!redacted.contains(secret), "{text} -> {redacted}");
            assert!(redacted.contains(REDACTED), "{text} -> {redacted}");
        }
    }

    /// The same spacing rule inside a validation message, which is what a caller
    /// reads back: the unknown field name and the value after it are both scrubbed.
    #[test]
    fn redacts_a_signed_value_inside_a_message() {
        let secret = "synthetic-value-0123456789";
        let message =
            format!("farukon_build: invalid arguments: unknown field `api_key = {secret}`");
        let redacted = redact(&message);
        assert!(!redacted.contains(secret), "{redacted}");
        assert!(
            redacted.contains("unknown field"),
            "the readable part stays: {redacted}"
        );
    }

    #[test]
    fn does_not_loop_on_a_bare_sign_word() {
        let text = "the token bucket refilled\nsecret garden";
        let redacted = redact(text);
        assert!(redacted.contains("bucket"), "{redacted}");
        assert!(redacted.contains("garden"), "{redacted}");
    }

    #[test]
    fn bounds_the_number_of_kept_lines() {
        let text = (0..(MAX_OUTPUT_LINES + 10))
            .map(|index| index.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let bounded = bounded_lines(&text, MAX_OUTPUT_LINES);
        assert_eq!(bounded.lines().count(), MAX_OUTPUT_LINES);
        assert!(bounded.ends_with(&format!("{}", MAX_OUTPUT_LINES + 9)));
    }

    #[tokio::test]
    async fn runs_an_echo_and_captures_both_streams() {
        #[cfg(windows)]
        let (executable, args) = (
            std::path::PathBuf::from("cmd"),
            vec!["/c".to_owned(), "echo hello".to_owned()],
        );
        #[cfg(not(windows))]
        let (executable, args) = (
            std::path::PathBuf::from("sh"),
            vec!["-c".to_owned(), "echo hello".to_owned()],
        );
        let output = run(&executable, &args, Path::new("."), Duration::from_secs(30))
            .await
            .expect("spawned");
        assert!(output.success, "{output:?}");
        assert_eq!(output.text.trim(), "hello");
    }

    #[tokio::test]
    async fn kills_a_child_that_misses_the_bound() {
        let (executable, args) = slow_command();
        let started = Instant::now();
        let output = run(
            &executable,
            &args,
            Path::new("."),
            Duration::from_millis(300),
        )
        .await
        .expect("spawned");
        assert!(output.timed_out, "{output:?}");
        assert!(!output.success);
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    /// A command that prints once and then sleeps far longer than any test bound.
    fn slow_command() -> (std::path::PathBuf, Vec<String>) {
        #[cfg(windows)]
        let command = (
            std::path::PathBuf::from("cmd"),
            vec!["/c".to_owned(), "ping -n 20 127.0.0.1 > nul".to_owned()],
        );
        #[cfg(not(windows))]
        let command = (
            std::path::PathBuf::from("sh"),
            vec!["-c".to_owned(), "sleep 20".to_owned()],
        );
        command
    }

    #[tokio::test]
    async fn an_owned_run_is_reaped_by_its_own_bound() {
        let (executable, args) = slow_command();
        let mut owned = OwnedRun::spawn(
            &executable,
            &args,
            Path::new("."),
            Duration::from_millis(300),
        )
        .expect("spawned");
        assert!(owned.running(), "the child is alive");
        let deadline = Instant::now() + Duration::from_secs(20);
        while owned.running() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!owned.running(), "the finished child is reaped");
        assert!(owned.timed_out(), "the bound, not the caller, ended it");
    }

    #[tokio::test]
    async fn stopping_an_owned_run_ends_it_within_the_bound() {
        let (executable, args) = slow_command();
        let mut owned =
            OwnedRun::spawn(&executable, &args, Path::new("."), Duration::from_secs(600))
                .expect("spawned");
        assert!(owned.running());
        let report = owned.stop(Duration::from_secs(10)).await;
        assert!(!report.already_exited, "the child was still running");
        assert!(!owned.running(), "the stop reaped the child");
        assert!(
            !owned.timed_out(),
            "the caller's stop, not the bound, ended it"
        );
    }

    /// A unique temporary path, removed by [`Marker`] on drop.
    #[cfg(unix)]
    struct Marker {
        script: std::path::PathBuf,
        evidence: std::path::PathBuf,
    }

    #[cfg(unix)]
    impl Marker {
        /// Writes a script whose background descendant would leave evidence after two
        /// seconds: a group that is not ended lets the descendant finish.
        fn new(name: &str) -> Self {
            let unique = format!(
                "farukon-mcp-group-{name}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|elapsed| elapsed.as_nanos())
                    .unwrap_or_default()
            );
            let directory = std::env::temp_dir().join(&unique);
            std::fs::create_dir_all(&directory).expect("a temporary directory");
            let script = directory.join("descendant.sh");
            let evidence = directory.join("evidence.txt");
            std::fs::write(&script, "( sleep 2; : > \"$1\" ) &\nwait\n").expect("a helper script");
            Self { script, evidence }
        }
    }

    #[cfg(unix)]
    impl Drop for Marker {
        fn drop(&mut self) {
            if let Some(directory) = self.script.parent() {
                let _ = std::fs::remove_dir_all(directory);
            }
        }
    }

    /// Review finding 8: a timeout ends the whole process group, not only the direct
    /// child, so no `rustc`, linker or optimizer descendant survives it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_timeout_ends_the_whole_unix_process_group() {
        let marker = Marker::new("timeout");
        let args = vec![
            marker.script.to_string_lossy().into_owned(),
            marker.evidence.to_string_lossy().into_owned(),
        ];
        let output = run(
            Path::new("sh"),
            &args,
            Path::new("."),
            Duration::from_millis(300),
        )
        .await
        .expect("spawned");
        assert!(output.timed_out, "{output:?}");
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(
            !marker.evidence.exists(),
            "a descendant in the group outlived the bound: {}",
            marker.evidence.display()
        );
    }

    /// The same ownership on the explicit stop path of a long-running run.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_stop_ends_the_whole_unix_process_group() {
        let marker = Marker::new("stop");
        let args = vec![
            marker.script.to_string_lossy().into_owned(),
            marker.evidence.to_string_lossy().into_owned(),
        ];
        let mut owned = OwnedRun::spawn(
            Path::new("sh"),
            &args,
            Path::new("."),
            Duration::from_secs(600),
        )
        .expect("spawned");
        let report = owned.stop(Duration::from_secs(10)).await;
        assert!(!report.already_exited, "{report:?}");
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(
            !marker.evidence.exists(),
            "a descendant in the group outlived the stop: {}",
            marker.evidence.display()
        );
    }
}
