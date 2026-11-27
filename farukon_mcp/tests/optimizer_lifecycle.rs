//! The full, safe optimizer lifecycle through the real server binary.
//!
//! This test is `#[ignore]`d because it builds the release optimizer and the sample
//! strategy, copies one market instrument, runs the real optimizer and then cleans
//! every temporary artifact. It never touches the supplied originals and never
//! replaces a file it does not own: the fixture directory is only read, every artifact
//! this test creates carries a unique name, an existing destination is refused instead
//! of overwritten, and cleanup removes only the paths this run created. A release
//! binary that was already installed is moved aside and put back.
//!
//! What it proves, end to end:
//! 1. `cargo build --release` of `Farukon_2` and `strategy_lib` succeeds (a private
//!    build directory, so it never races the workspace's own `target/`).
//! 2. One short one-candidate MA_cross Grid Search run on a copy of an authorized
//!    current-format CNY instrument completes and produces non-empty result files.
//! 3. A second run is started while active, inspected through `farukon_status` and
//!    `farukon_logs`, and stopped with `farukon_stop`.
//! 4. Every captured byte is redacted: a synthetic token in the server's
//!    environment never appears in the logs.
//! 5. The temporary config, results and data copies are removed; the supplied
//!    instrument files are unchanged.
//!
//! Run it with:
//! `cargo test -p farukon_mcp --test optimizer_lifecycle -- --ignored --nocapture`
//!
//! Fixture requirement: the owner-supplied current-format pair
//! `materials/Tickers/CNY-6.26.soa.bin` and its `.soa.idx` companion must exist.
//! When they are absent the test reports the missing fixture and passes as a skip
//! (it never fabricates data).

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// The read-only owner-supplied fixture directory inside this repository.
const SOURCE_DATA_DIR: &str = "materials/Tickers";

/// The owner-supplied authorized instrument this lifecycle uses.
const SYMBOL: &str = "CNY-6.26";

/// The synthetic token the server process inherits; it must never reach a log.
const SYNTHETIC_TOKEN: &str = "farukon-mcp-lifecycle-synthetic-token-0123456789";

/// The directory the temporary config is written to, directly under `portfolios/`.
const CONFIG_DIR: &str = "portfolios";

/// The result root every temporary result directory stays below.
const RESULTS_DIR: &str = "opt_results";

/// How long one request may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// How long the one short optimizer run may take.
const RUN_TIMEOUT: Duration = Duration::from_secs(900);

/// The repository root: the parent of this crate.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crate directory has a parent")
        .to_path_buf()
}

/// The inspector process's Cargo, never a caller-supplied executable.
fn cargo() -> PathBuf {
    std::env::var_os("CARGO")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("cargo"))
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

/// Copies into `to` only when nothing is there yet.
///
/// `std::fs::copy` overwrites its destination, which would destroy a file this test
/// does not own. The copy is created with `create_new`, so a destination that appeared
/// in the meantime is refused instead of replaced.
fn copy_new(from: &Path, to: &Path) -> Result<(), String> {
    let mut source = std::fs::File::open(from)
        .map_err(|error| format!("cannot open {}: {error}", from.display()))?;
    let mut destination = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(to)
        .map_err(|error| format!("cannot create {}: {error}", to.display()))?;
    std::io::copy(&mut source, &mut destination).map_err(|error| {
        format!(
            "cannot copy {} to {}: {error}",
            from.display(),
            to.display()
        )
    })?;
    Ok(())
}

/// One workspace artifact this run installed, and what it replaced.
struct Installed {
    path: PathBuf,
    backup: Option<PathBuf>,
}

/// Everything temporary this test creates, removed on drop.
///
/// Every path carries [`unique_id`], an existing destination is refused instead of
/// overwritten, and each field records whether this run created that path — so
/// [`TempWorkspace::clean`] can never delete something it did not create.
struct TempWorkspace {
    id: String,
    config: PathBuf,
    config_created: bool,
    results: PathBuf,
    results_pre_existing: bool,
    data_dir: PathBuf,
    data_files: Vec<PathBuf>,
    created_dirs: Vec<PathBuf>,
    build_dir: PathBuf,
    build_dir_created: bool,
    installed: Vec<Installed>,
}

impl TempWorkspace {
    fn new() -> Self {
        let id = unique_id();
        let root = repo_root();
        let results = root
            .join(RESULTS_DIR)
            .join(format!("mcp_ma_cross_smoke_{id}"));
        let data_dir = root.join("Tickers_fbs").join(format!("mcp_lifecycle_{id}"));
        // A unique name should never collide; the snapshot is what decides ownership,
        // so even a collision can only ever be read, never written or removed.
        let results_pre_existing = results.exists();
        Self {
            config: root
                .join(CONFIG_DIR)
                .join(format!(".mcp_ma_cross_smoke_{id}.json")),
            config_created: false,
            results,
            results_pre_existing,
            data_dir,
            data_files: Vec::new(),
            created_dirs: Vec::new(),
            build_dir: root
                .join("target")
                .join(format!("mcp-lifecycle-build-{id}")),
            build_dir_created: false,
            installed: Vec::new(),
            id,
        }
    }

    /// Creates `directory` and records every directory this run actually created.
    ///
    /// Only the recorded paths are ever removed by [`TempWorkspace::clean`], so a
    /// parent that already existed (empty or not) is never this test's to delete.
    fn create_dir_tracked(&mut self, directory: &Path) -> Result<(), String> {
        let mut missing = Vec::new();
        let mut current = Some(directory);
        while let Some(path) = current {
            if path.is_dir() {
                break;
            }
            missing.push(path.to_path_buf());
            current = path.parent();
        }
        for path in missing.into_iter().rev() {
            std::fs::create_dir(&path)
                .map_err(|error| format!("cannot create {}: {error}", path.display()))?;
            self.created_dirs.push(path);
        }
        Ok(())
    }

    /// Copies the read-only supplied instrument into the repository, temporarily.
    ///
    /// The destination directory is this run's own; if anything is already there the
    /// staging is refused, because a copy that lands on an existing file would destroy
    /// data this test does not own.
    fn stage_data(&mut self) -> Result<(), String> {
        if self.data_dir.exists() {
            return Err(format!(
                "refusing to stage into {}, which already exists",
                self.data_dir.display()
            ));
        }
        let source = repo_root().join(SOURCE_DATA_DIR);
        for suffix in ["soa.bin", "soa.idx"] {
            let from = source.join(format!("{SYMBOL}.{suffix}"));
            if !from.is_file() {
                return Err(format!("missing fixture {}", from.display()));
            }
        }
        let data_dir = self.data_dir.clone();
        self.create_dir_tracked(&data_dir)?;
        for suffix in ["soa.bin", "soa.idx"] {
            let from = source.join(format!("{SYMBOL}.{suffix}"));
            let to = self.data_dir.join(format!("{SYMBOL}.{suffix}"));
            copy_new(&from, &to)?;
            self.data_files.push(to);
        }
        Ok(())
    }

    /// Writes the one-candidate MA_cross Grid Search config.
    fn write_config(&mut self) -> Result<(), String> {
        let body = json!({
            "common": {
                "mode": "Optimize",
                "initial_capital": 1_000_000.0,
                "commission_plans_path": "commission_plans.json",
                "instrument_info_path": "instruments_info.json",
                "global_data_storage_mode": "arc"
            },
            "portfolio": {
                "Strategy_1": {
                    "threads": 1,
                    "strategy_name": "MA_cross_1",
                    "strategy_path": "target/release/strategy_lib.dll",
                    "exit_results_path": self.results_display(),
                    "strategy_weight": 1,
                    "slippage": [0.005],
                    "data": {
                        "data_path": self.data_display(),
                        "timeframe": "1min"
                    },
                    "symbols": [SYMBOL],
                    "strategy_params": { "short_window": [5], "long_window": [10] },
                    "pos_sizer_params": {
                        "pos_sizer_name": "mpr",
                        "pos_sizer_params": {},
                        "pos_sizer_value": { "start": 0.5, "end": 0.5, "step": 1.0 }
                    },
                    "margin_params": { "min_margin": 0.5, "margin_call_type": "close_deal" },
                    "portfolio_settings_for_strategy": {
                        "metrics_calculation_mode": "offline"
                    },
                    "optimizer_type": "Grid_Search"
                }
            }
        });
        let bytes = serde_json::to_vec_pretty(&body).expect("serialised");
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.config)
            .map_err(|error| {
                format!(
                    "refusing to overwrite the pre-existing {}: {error}",
                    self.config.display()
                )
            })?;
        file.write_all(&bytes)
            .map_err(|error| format!("cannot write {}: {error}", self.config.display()))?;
        // Ownership is recorded only after `create_new` and the write both succeeded:
        // a refused write must leave this path out of `clean`.
        self.config_created = true;
        Ok(())
    }

    /// A path inside the repository, spelled with `/` as a config takes it.
    fn relative(path: &Path) -> String {
        path.strip_prefix(repo_root())
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    }

    /// The temporary result directory, as the config names it.
    fn results_display(&self) -> String {
        Self::relative(&self.results)
    }

    /// The temporary data directory, as the config names it.
    fn data_display(&self) -> String {
        Self::relative(&self.data_dir)
    }

    /// The config path relative to the repository, as `farukon_start` takes it.
    fn config_relative(&self) -> String {
        Self::relative(&self.config)
    }

    /// Builds the release optimizer and the sample strategy into a private tree and
    /// installs them where the server's fixed launch path expects them.
    ///
    /// A binary that is already installed is moved aside first and put back by
    /// [`TempWorkspace::clean`], so installing never destroys a build of the owner's.
    fn build_release(&mut self) -> Result<(), String> {
        if self.build_dir.exists() {
            return Err(format!(
                "refusing to build into {}, which already exists",
                self.build_dir.display()
            ));
        }
        let outcome = self.run_builds();
        // Cargo creates the tree; from here on it is this run's to remove.
        self.build_dir_created = self.build_dir.is_dir();
        outcome?;
        self.install_release()
    }

    /// Runs the two release builds into the private build directory.
    fn run_builds(&self) -> Result<(), String> {
        let target = self.build_dir.to_string_lossy().into_owned();
        for package in ["Farukon_2", "strategy_lib"] {
            let status = Command::new(cargo())
                .args(["build", "--release", "-p", package])
                .current_dir(repo_root())
                .env("CARGO_TARGET_DIR", &target)
                .status()
                .map_err(|error| format!("cannot run cargo for {package}: {error}"))?;
            if !status.success() {
                return Err(format!(
                    "cargo build --release -p {package} failed: {status}"
                ));
            }
        }
        Ok(())
    }

    /// Copies the two built images to the fixed release paths the server starts.
    fn install_release(&mut self) -> Result<(), String> {
        let release = repo_root().join("target").join("release");
        std::fs::create_dir_all(&release)
            .map_err(|error| format!("cannot create {}: {error}", release.display()))?;
        for file in [
            format!("Farukon_2{}", std::env::consts::EXE_SUFFIX),
            format!("strategy_lib{}", std::env::consts::DLL_SUFFIX),
        ] {
            let from = self.build_dir.join("release").join(&file);
            let to = release.join(&file);
            let backup = if to.exists() {
                let backup = release.join(format!("{file}.mcp-lifecycle-backup-{}", self.id));
                if backup.exists() {
                    return Err(format!(
                        "refusing to move {} aside: {} already exists",
                        to.display(),
                        backup.display()
                    ));
                }
                std::fs::rename(&to, &backup).map_err(|error| {
                    format!(
                        "cannot move the installed {} aside to {}: {error}",
                        to.display(),
                        backup.display()
                    )
                })?;
                Some(backup)
            } else {
                None
            };
            if let Err(problem) = copy_new(&from, &to) {
                if let Some(backup) = &backup {
                    let _ = std::fs::rename(backup, &to);
                }
                return Err(problem);
            }
            self.installed.push(Installed { path: to, backup });
        }
        Ok(())
    }

    /// Records `(len, modified)` of the read-only source files.
    fn source_fingerprint() -> Vec<(String, u64, Option<std::time::SystemTime>)> {
        let source = repo_root().join(SOURCE_DATA_DIR);
        ["soa.bin", "soa.idx"]
            .iter()
            .map(|suffix| {
                let file = format!("{SYMBOL}.{suffix}");
                let path = source.join(&file);
                match std::fs::metadata(&path) {
                    Ok(metadata) => (file, metadata.len(), metadata.modified().ok()),
                    Err(_) => (file, 0, None),
                }
            })
            .collect()
    }

    /// Removes every temporary artifact this run created, and only those.
    fn clean(&mut self) -> Result<(), String> {
        let mut problems = Vec::new();
        // The installed images first: putting the previous build back is what keeps a
        // run from leaving the owner with a binary this test wrote.
        for installed in std::mem::take(&mut self.installed).into_iter().rev() {
            if let Err(error) = std::fs::remove_file(&installed.path)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                problems.push(format!(
                    "cannot remove {}: {error}",
                    installed.path.display()
                ));
            }
            if let Some(backup) = installed.backup
                && let Err(error) = std::fs::rename(&backup, &installed.path)
            {
                problems.push(format!(
                    "cannot restore {} to {}: {error}",
                    backup.display(),
                    installed.path.display()
                ));
            }
        }
        if self.config_created
            && let Err(error) = std::fs::remove_file(&self.config)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            problems.push(format!("cannot remove {}: {error}", self.config.display()));
        }
        if !self.results_pre_existing
            && self.results.is_dir()
            && let Err(error) = std::fs::remove_dir_all(&self.results)
        {
            problems.push(format!("cannot remove {}: {error}", self.results.display()));
        }
        for file in self.data_files.drain(..) {
            if let Err(error) = std::fs::remove_file(&file)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                problems.push(format!("cannot remove {}: {error}", file.display()));
            }
        }
        // Deepest first, and only directories this run created. `remove_dir` refuses a
        // directory that still holds anything, so a pre-existing parent (or an
        // unexpected occupant) is left untouched instead of being deleted recursively.
        for directory in std::mem::take(&mut self.created_dirs).into_iter().rev() {
            if let Err(error) = std::fs::remove_dir(&directory)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                problems.push(format!("cannot remove {}: {error}", directory.display()));
            }
        }
        if self.build_dir_created
            && self.build_dir.is_dir()
            && let Err(error) = std::fs::remove_dir_all(&self.build_dir)
        {
            problems.push(format!(
                "cannot remove {}: {error}",
                self.build_dir.display()
            ));
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems.join("; "))
        }
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        if let Err(problem) = self.clean() {
            eprintln!("optimizer_lifecycle: cleanup problem: {problem}");
        }
    }
}

/// A real server process with its pipes.
struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    frames: Receiver<String>,
    stderr: Arc<Mutex<String>>,
    next_id: u64,
}

impl Server {
    fn spawn() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_farukon_mcp"))
            .current_dir(repo_root())
            .env("FARUKON_MCP_SYNTHETIC_TOKEN", SYNTHETIC_TOKEN)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the server binary starts");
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
            stdin: Some(stdin),
            frames,
            stderr,
            next_id: 1,
        }
    }

    fn send_raw(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().expect("stdin is open");
        stdin
            .write_all(format!("{line}\n").as_bytes())
            .expect("the server reads its stdin");
        stdin.flush().expect("flushed");
    }

    fn close_stdin(&mut self) {
        self.stdin = None;
    }

    fn stderr(&self) -> String {
        self.stderr
            .lock()
            .map(|text| text.clone())
            .unwrap_or_default()
    }

    fn next_frame(&mut self) -> Value {
        match self.frames.recv_timeout(REQUEST_TIMEOUT) {
            Ok(line) => serde_json::from_str(&line)
                .unwrap_or_else(|error| panic!("non-JSON stdout line {line:?}: {error}")),
            Err(error) => panic!(
                "no frame within {REQUEST_TIMEOUT:?}: {error}\nstderr: {}",
                self.stderr()
            ),
        }
    }

    fn request(&mut self, method: &str, params: Option<Value>) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let frame = match params {
            Some(params) => json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
            None => json!({"jsonrpc": "2.0", "id": id, "method": method}),
        };
        self.send_raw(&frame.to_string());
        let response = self.next_frame();
        assert_eq!(response["id"], json!(id), "response id echo: {response}");
        response
    }

    fn initialize(&mut self) {
        let response = self.request(
            "initialize",
            Some(json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "optimizer_lifecycle", "version": "1.0.0" },
            })),
        );
        assert!(
            response.get("error").is_none(),
            "the handshake was refused: {response}\nstderr: {}",
            self.stderr()
        );
        self.send_raw(
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string(),
        );
    }

    fn call_ok(&mut self, tool: &str, arguments: Value) -> Value {
        let response = self.request(
            "tools/call",
            Some(json!({ "name": tool, "arguments": arguments })),
        );
        assert!(
            response.get("error").is_none(),
            "{tool} failed: {response}\nstderr: {}",
            self.stderr()
        );
        assert_eq!(response["result"]["isError"], false, "{tool}: {response}");
        response["result"]["structuredContent"].clone()
    }

    fn call_err(&mut self, tool: &str, arguments: Value) -> Value {
        let response = self.request(
            "tools/call",
            Some(json!({ "name": tool, "arguments": arguments })),
        );
        response
            .get("error")
            .cloned()
            .unwrap_or_else(|| panic!("{tool} was expected to fail: {response}"))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stdin = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Polls one run until it is no longer running.
fn wait_until_finished(server: &mut Server, run_id: &str) {
    let deadline = Instant::now() + RUN_TIMEOUT;
    loop {
        let status = server.call_ok("farukon_status", json!({ "run_id": run_id }));
        if status["running"] == false {
            assert!(
                status["exit_code"].is_i64() || status["timed_out"] == false,
                "the run ended without a status: {status}"
            );
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the optimizer run did not finish within {RUN_TIMEOUT:?}: {status}"
        );
        thread::sleep(Duration::from_millis(250));
    }
}

/// The first result file name of a run, relative to its result directory.
fn first_result_file(results: &Value) -> String {
    let path = results["files"]
        .as_array()
        .and_then(|files| files.first())
        .and_then(|file| file["path"].as_str())
        .unwrap_or_else(|| panic!("the run produced result files: {results}"));
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_else(|| panic!("a result file name: {path}"))
        .to_owned()
}

#[test]
#[ignore = "builds the release optimizer and runs the real optimizer; run on demand with -- --ignored"]
fn one_candidate_run_reports_results_logs_and_stops_a_second_run() {
    let source_before = TempWorkspace::source_fingerprint();
    let mut workspace = TempWorkspace::new();

    // 1. The fixture is external and read-only: when it is absent this is a skip,
    //    never fabricated data.
    if let Err(missing) = workspace.stage_data() {
        eprintln!("skip: {missing}");
        return;
    }
    workspace
        .write_config()
        .unwrap_or_else(|error| panic!("{error}"));

    // 2. The release optimizer and the sample strategy are built from this tree.
    workspace
        .build_release()
        .unwrap_or_else(|error| panic!("{error}"));

    let mut server = Server::spawn();
    server.initialize();

    // 3. One short one-candidate MA_cross Grid Search run.
    let started = server.call_ok(
        "farukon_start",
        json!({ "config": workspace.config_relative(), "timeout_ms": 900_000 }),
    );
    let first = started["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("a generated run id: {started}"))
        .to_owned();
    assert!(first.starts_with("run-"), "{started}");
    assert_eq!(started["running"], true, "{started}");
    // The server reports the config path with the platform's own separators; the
    // expectation is written with `/`. Both name the same file, so compare the
    // normalized forms instead of the raw spelling.
    let reported_config = started["config"]
        .as_str()
        .unwrap_or_else(|| panic!("a reported config path: {started}"))
        .replace('\\', "/");
    assert_eq!(
        reported_config,
        workspace.config_relative(),
        "the run reports the config it was started on: {started}"
    );
    wait_until_finished(&mut server, &first);

    // 4. The run produced real, non-empty result files.
    let results = server.call_ok("farukon_results", json!({ "run_id": first }));
    assert!(
        results["total"].as_u64().unwrap_or(0) > 0,
        "the run wrote result files: {results}"
    );
    let file = first_result_file(&results);
    let content = server.call_ok(
        "farukon_results",
        json!({ "run_id": first, "file": file, "limit": 20 }),
    );
    assert!(
        content["text"]
            .as_str()
            .is_some_and(|text| !text.trim().is_empty()),
        "the result file has content: {content}"
    );

    // 5. The captured output is available and every synthetic secret is redacted.
    let logs = server.call_ok("farukon_logs", json!({ "run_id": first, "limit": 200 }));
    let stdout = logs["stdout"]["text"].as_str().unwrap_or_default();
    let stderr = logs["stderr"]["text"].as_str().unwrap_or_default();
    assert!(
        !stdout.is_empty() || !stderr.is_empty(),
        "the run produced captured output: {logs}"
    );
    assert!(
        !stdout.contains(SYNTHETIC_TOKEN) && !stderr.contains(SYNTHETIC_TOKEN),
        "a synthetic token leaked into the logs: {logs}"
    );

    // 6. A second run started while it is still active: status, logs and stop.
    let second_started = server.call_ok(
        "farukon_start",
        json!({ "config": workspace.config_relative(), "timeout_ms": 900_000 }),
    );
    let second = second_started["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("a generated run id: {second_started}"))
        .to_owned();
    assert_ne!(first, second, "{second_started}");
    assert_eq!(second_started["running"], true, "{second_started}");

    let status = server.call_ok("farukon_status", json!({ "run_id": second }));
    assert_eq!(
        status["running"], true,
        "the second run is active: {status}"
    );
    let listing = server.call_ok("farukon_status", json!({}));
    assert!(
        listing["count"].as_u64().unwrap_or(0) >= 2,
        "both runs are tracked: {listing}"
    );
    let second_logs = server.call_ok("farukon_logs", json!({ "run_id": second }));
    assert_eq!(second_logs["running"], true, "{second_logs}");

    let stopped = server.call_ok(
        "farukon_stop",
        json!({ "run_id": second, "timeout_ms": 30_000 }),
    );
    assert_eq!(stopped["stopped"], true, "{stopped}");
    assert_eq!(
        stopped["already_exited"], false,
        "the second run was active when it was stopped: {stopped}"
    );
    let code = server.call_err("farukon_stop", json!({ "run_id": second }))["data"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert_eq!(code, "NOT_FOUND", "a double stop is NOT_FOUND");
    let code = server.call_err("farukon_status", json!({ "run_id": second }))["data"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert_eq!(code, "NOT_FOUND", "a stopped run is no longer tracked");

    // 7. Closing stdin ends the server and every run it still owns.
    server.close_stdin();
    let status = server.child.wait().expect("the server exits");
    assert!(
        status.success(),
        "the server exited with {status}\nstderr: {}",
        server.stderr()
    );

    // 8. Every temporary artifact is removed, and the read-only source is unchanged.
    let data_copies = workspace.data_files.clone();
    workspace
        .clean()
        .unwrap_or_else(|error| panic!("cleanup failed: {error}"));
    assert!(
        !workspace.config.is_file(),
        "the temporary config was removed"
    );
    assert!(
        !workspace.results.is_dir(),
        "the temporary results were removed"
    );
    for file in &data_copies {
        assert!(
            !file.exists(),
            "the temporary data copy was removed: {}",
            file.display()
        );
    }
    assert!(
        !workspace.data_dir.is_dir(),
        "the temporary data directory was removed: {}",
        workspace.data_dir.display()
    );
    assert!(
        !workspace.build_dir.is_dir(),
        "the temporary build directory was removed: {}",
        workspace.build_dir.display()
    );
    assert_eq!(
        TempWorkspace::source_fingerprint(),
        source_before,
        "the supplied instrument was not modified"
    );
}

// ---------------------------------------------------------------------------
// Fixture ownership: sentinel proofs, no fixtures and no build required
// ---------------------------------------------------------------------------

/// Review finding 1: staging never lands on a file that is already there.
///
/// The sentinel stands for data this test does not own. The staging is refused, the
/// sentinel keeps its bytes, and nothing is recorded for cleanup — so a later `clean`
/// cannot delete it either.
#[test]
fn staging_never_overwrites_a_preexisting_data_file() {
    let mut workspace = TempWorkspace::new();
    std::fs::create_dir_all(&workspace.data_dir).expect("a pre-existing data directory");
    let data_dir = workspace.data_dir.clone();
    let sentinel = data_dir.join(format!("{SYMBOL}.soa.bin"));
    std::fs::write(&sentinel, b"owner-supplied sentinel").expect("a sentinel");

    let error = workspace
        .stage_data()
        .expect_err("staging into an existing directory is refused");
    assert!(error.contains("already exists"), "{error}");
    assert_eq!(
        std::fs::read(&sentinel).expect("the sentinel is still readable"),
        b"owner-supplied sentinel",
        "a pre-existing file kept its bytes"
    );
    assert!(
        workspace.data_files.is_empty(),
        "nothing was staged, so nothing is owned for cleanup"
    );
    // Drop is the deletion path that matters: it runs cleanup while the pre-existing
    // directory is still there and must leave it alone.
    drop(workspace);
    assert!(
        sentinel.is_file(),
        "Drop left the directory this run did not create: {}",
        sentinel.display()
    );
    // Only the sentinel directory this test created is removed here, and then its
    // empty parent: `remove_dir` refuses a directory that still holds other data.
    let _ = std::fs::remove_dir_all(&data_dir);
    if let Some(parent) = data_dir.parent() {
        let _ = std::fs::remove_dir(parent);
    }
}

/// The same rule for the run config: it is created fresh, never written over.
#[test]
fn a_preexisting_config_is_never_overwritten() {
    let mut workspace = TempWorkspace::new();
    let config = workspace.config.clone();
    std::fs::write(&config, b"owner-supplied sentinel").expect("a sentinel config");

    let error = workspace
        .write_config()
        .expect_err("writing over an existing config is refused");
    assert!(error.contains("refusing to overwrite"), "{error}");
    assert_eq!(
        std::fs::read(&config).expect("the sentinel is still readable"),
        b"owner-supplied sentinel"
    );
    // The refused `create_new` must not make this path owned: Drop runs with the
    // sentinel in place and has to leave it there.
    drop(workspace);
    assert_eq!(
        std::fs::read(&config).expect("Drop kept the config it did not create"),
        b"owner-supplied sentinel",
        "Drop deleted a config it never created"
    );
    let _ = std::fs::remove_file(&config);
}

/// The same rule for the private build directory.
#[test]
fn a_preexisting_build_directory_is_refused() {
    let mut workspace = TempWorkspace::new();
    std::fs::create_dir_all(&workspace.build_dir).expect("a pre-existing build directory");
    let build_dir = workspace.build_dir.clone();
    let sentinel = build_dir.join("sentinel.txt");
    std::fs::write(&sentinel, b"keep").expect("a sentinel");

    let error = workspace
        .build_release()
        .expect_err("building into an existing directory is refused");
    assert!(error.contains("already exists"), "{error}");
    assert_eq!(
        std::fs::read(&sentinel).expect("the sentinel is still readable"),
        b"keep",
        "the pre-existing build tree was left alone"
    );
    drop(workspace);
    assert!(
        sentinel.is_file(),
        "Drop left the build directory this run did not create"
    );
    let _ = std::fs::remove_dir_all(&build_dir);
}

/// Cleanup removes only a result directory this run created.
#[test]
fn cleanup_never_removes_a_results_directory_it_did_not_create() {
    let mut workspace = TempWorkspace::new();
    std::fs::create_dir_all(&workspace.results).expect("a results directory");
    let results = workspace.results.clone();
    let sentinel = results.join("sentinel.csv");
    std::fs::write(&sentinel, b"keep").expect("a sentinel");
    // `new` records `results.exists()`; this is the same state, written down so the
    // rule can be proven without depending on a name collision.
    workspace.results_pre_existing = true;

    drop(workspace);
    assert!(
        sentinel.is_file(),
        "a result directory that existed before this run is left alone by Drop"
    );
    let _ = std::fs::remove_dir_all(&results);
}
