//! The not-found answers of the read tools.
//!
//! An unknown run id and an unknown result file of a **known** run are different
//! absences: the answer must name what was asked for. Answering a missing result
//! file with "no known optimizer run" would send the caller looking for a run that
//! is tracked all along.
//!
//! Every assertion drives the real server binary over its own stdio pipes.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

/// How long one request may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// The JSON-RPC code every not-found answer carries.
const NOT_FOUND: i64 = -32_001;

/// The repository root: the parent of this crate.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crate directory has a parent")
        .to_path_buf()
}

/// The release optimizer the start path executes.
fn release_optimizer() -> PathBuf {
    repo_root()
        .join("target")
        .join("release")
        .join(format!("Farukon_2{}", std::env::consts::EXE_SUFFIX))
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

/// A temporary config and result directory written for the known-run case.
///
/// Both names are unique to this run and the config is created with `create_new`, so
/// a pre-existing file is never overwritten; each path is removed on drop only
/// because this run created it.
struct TempConfig {
    path: PathBuf,
    results: PathBuf,
    results_pre_existing: bool,
}

impl TempConfig {
    /// Writes a one-candidate Grid Search config directly under `portfolios/`.
    fn write() -> Self {
        let id = unique_id();
        let path = repo_root()
            .join("portfolios")
            .join(format!(".mcp_not_found_probe_{id}.json"));
        let results = repo_root()
            .join("opt_results")
            .join(format!("mcp_not_found_probe_{id}"));
        let results_pre_existing = results.exists();
        let exit_results_path = format!("opt_results/mcp_not_found_probe_{id}");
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
                    "exit_results_path": exit_results_path,
                    "strategy_weight": 1,
                    "slippage": [0.005],
                    "data": { "data_path": "Tickers_fbs/soa/CNY", "timeframe": "1min" },
                    "symbols": ["CNY-9.24"],
                    "strategy_params": { "short_window": [5], "long_window": [10] },
                    "pos_sizer_params": {
                        "pos_sizer_name": "mpr",
                        "pos_sizer_params": {},
                        "pos_sizer_value": { "start": 0.5, "end": 0.5, "step": 1.0 }
                    },
                    "margin_params": { "min_margin": 0.5, "margin_call_type": "close_deal" },
                    "optimizer_type": "Grid_Search"
                }
            }
        });
        let bytes = serde_json::to_vec_pretty(&body).expect("serialised");
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap_or_else(|error| panic!("cannot create {}: {error}", path.display()));
        file.write_all(&bytes)
            .unwrap_or_else(|error| panic!("cannot write {}: {error}", path.display()));
        Self {
            path,
            results,
            results_pre_existing,
        }
    }

    /// The path, relative to the repository, as `farukon_start` takes it.
    fn relative(&self) -> String {
        self.path
            .strip_prefix(repo_root())
            .expect("inside the repository")
            .to_string_lossy()
            .replace('\\', "/")
    }
}

impl Drop for TempConfig {
    fn drop(&mut self) {
        // `create_new` succeeded, so this file is this run's to remove.
        if let Err(error) = std::fs::remove_file(&self.path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!(
                "not_found_messages: cannot remove {}: {error}",
                self.path.display()
            );
        }
        if !self.results_pre_existing && self.results.is_dir() {
            let _ = std::fs::remove_dir_all(&self.results);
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
                "clientInfo": { "name": "not_found_messages", "version": "1.0.0" },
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
        response["result"].clone()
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

#[test]
fn an_unknown_run_is_answered_as_an_unknown_run() {
    let mut server = Server::spawn();
    server.initialize();

    for (tool, arguments) in [
        ("farukon_status", json!({ "run_id": "run-999999" })),
        ("farukon_results", json!({ "run_id": "run-999999" })),
        ("farukon_logs", json!({ "run_id": "run-999999" })),
        ("farukon_stop", json!({ "run_id": "run-999999" })),
    ] {
        let error = server.call_err(tool, arguments);
        assert_eq!(error["code"], json!(NOT_FOUND), "{tool}: {error}");
        assert_eq!(error["data"]["code"], "NOT_FOUND", "{tool}: {error}");
        let message = error["message"].as_str().expect("a message");
        assert!(
            message.contains("no known optimizer run") && message.contains("run-999999"),
            "{tool} names the missing run: {message}"
        );
        assert!(message.is_ascii(), "{tool}: {message:?}");
    }

    server.close_stdin();
    let status = server.child.wait().expect("the server exits");
    assert!(status.success(), "the server exited with {status}");
}

#[test]
fn an_unknown_result_file_of_a_known_run_names_the_file_and_the_run() {
    if !release_optimizer().is_file() {
        // The tracked-run case needs a real `farukon_start`, which refuses to start
        // when the release optimizer is absent. The lifecycle test builds it.
        eprintln!(
            "skip: {} is absent; run the ignored optimizer_lifecycle test first",
            release_optimizer().display()
        );
        return;
    }

    let config = TempConfig::write();
    let mut server = Server::spawn();
    server.initialize();

    let started = server.call_ok("farukon_start", json!({ "config": config.relative() }));
    let run_id = started["structuredContent"]["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("a generated run id: {started}"))
        .to_owned();
    assert!(run_id.starts_with("run-"), "{started}");

    let error = server.call_err(
        "farukon_results",
        json!({ "run_id": run_id, "file": "no-such-file.csv" }),
    );
    assert_eq!(error["code"], json!(NOT_FOUND), "{error}");
    assert_eq!(error["data"]["code"], "NOT_FOUND", "{error}");
    let message = error["message"].as_str().expect("a message");
    assert!(
        message.contains("result file"),
        "the answer names the missing object kind: {message}"
    );
    assert!(
        message.contains("no-such-file.csv"),
        "the answer names the requested file: {message}"
    );
    assert!(
        message.contains(&run_id),
        "the answer names the run it searched: {message}"
    );
    assert!(
        !message.contains("no known optimizer run"),
        "an unknown file of a known run is not a missing run: {message}"
    );

    // A file name that escapes a result directory is an argument problem of the
    // known run, never a missing object.
    for file in ["../secret.csv", "/absolute.csv", "C:\\Windows\\win.ini"] {
        let error = server.call_err("farukon_results", json!({ "run_id": run_id, "file": file }));
        assert_eq!(error["data"]["code"], "INVALID_PARAMS", "{file}: {error}");
    }

    // The run is tracked; stop it so the server's shutdown path is exercised too.
    let stopped = server.call_ok("farukon_stop", json!({ "run_id": run_id }));
    assert_eq!(stopped["structuredContent"]["stopped"], true, "{stopped}");

    server.close_stdin();
    let status = server.child.wait().expect("the server exits");
    assert!(status.success(), "the server exited with {status}");
}

#[test]
fn an_invalid_argument_is_not_a_missing_run() {
    let mut server = Server::spawn();
    server.initialize();

    // A malformed id never reaches the registry: it is an argument problem.
    for value in [json!("bad id!"), json!(""), json!("x".repeat(129))] {
        let error = server.call_err("farukon_status", json!({ "run_id": value }));
        assert_eq!(error["data"]["code"], "INVALID_PARAMS", "{value}: {error}");
        assert_ne!(error["code"], json!(NOT_FOUND), "{value}: {error}");
    }

    // A result file name is validated only for a known run (the case above); an
    // unknown run is answered before any file argument is considered.
    let error = server.call_err(
        "farukon_results",
        json!({ "run_id": "run-0", "file": "../secret.csv" }),
    );
    assert_eq!(
        error["code"],
        json!(NOT_FOUND),
        "an unknown run is answered first: {error}"
    );

    server.close_stdin();
    let status = server.child.wait().expect("the server exits");
    assert!(status.success(), "the server exited with {status}");
}
