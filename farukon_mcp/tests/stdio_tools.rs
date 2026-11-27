//! Real stdio acceptance for the seven-tool MCP server.
//!
//! Every test spawns the actual `farukon_mcp` binary and talks to it over its own
//! stdin/stdout pipes — no function of the server is called in-process — so the
//! newline framing, the initialize handshake, the closed tool schemas, the
//! validator of every argument and the typed refusals are exercised exactly as an
//! MCP client sees them.
//!
//! The one test that runs a nested Cargo command (the redaction probe) is
//! `#[ignore]`d: `cargo test` already holds the build directory, so the nested
//! invocation is exercised on demand, never in the normal suite.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

/// The synthetic secret the spawned server process inherits. The name carries the
/// `TOKEN` sign, so the server scrubs the value wherever it appears; nothing here
/// is a real credential.
const SYNTHETIC_TOKEN: &str = "farukon-mcp-stdio-synthetic-token-0123456789";

/// The password-shaped value the ignored probe prints, redacted by the
/// `password=…` signing pass.
const SYNTHETIC_PASSWORD: &str = "hunter2secret";

/// How long one request may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// The seven tools the surface must publish, in order.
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

/// A real server process with its pipes.
struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    frames: Receiver<String>,
    stderr: Arc<Mutex<String>>,
    next_id: u64,
}

impl Server {
    /// Spawns the built binary and connects to its stdio.
    fn spawn() -> Self {
        Self::spawn_with(&[])
    }

    /// Spawns the built binary with additional environment variables.
    fn spawn_with(envs: &[(&str, &str)]) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_farukon_mcp"));
        command
            .current_dir(repo_root())
            .env("FARUKON_MCP_SYNTHETIC_TOKEN", SYNTHETIC_TOKEN);
        for (name, value) in envs {
            command.env(name, value);
        }
        let mut child = command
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

    /// Writes one raw line to the server's stdin.
    fn send_raw(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().expect("stdin is open");
        stdin
            .write_all(format!("{line}\n").as_bytes())
            .expect("the server reads its stdin");
        stdin.flush().expect("flushed");
    }

    /// Closes stdin, which is how an MCP client asks for an orderly shutdown.
    fn close_stdin(&mut self) {
        self.stdin = None;
    }

    /// The collected stderr, for failure messages.
    fn stderr(&self) -> String {
        self.stderr
            .lock()
            .map(|text| text.clone())
            .unwrap_or_default()
    }

    /// The next frame the server wrote, or a panic naming its stderr.
    fn next_frame(&mut self) -> Value {
        let line = self.next_raw_frame();
        serde_json::from_str(&line)
            .unwrap_or_else(|error| panic!("non-JSON stdout line {line:?}: {error}"))
    }

    /// The next frame exactly as the server wrote it, before any JSON round trip.
    fn next_raw_frame(&mut self) -> String {
        match self.frames.recv_timeout(REQUEST_TIMEOUT) {
            Ok(line) => line,
            Err(error) => panic!(
                "no frame within {REQUEST_TIMEOUT:?}: {error}\nstderr: {}",
                self.stderr()
            ),
        }
    }

    /// The MCP handshake followed by `notifications/initialized`.
    fn initialize(&mut self) -> Value {
        let response = self.request(
            "initialize",
            Some(json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "stdio_tools", "version": "1.0.0" },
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
        response["result"].clone()
    }

    /// Sends one request and returns the whole response frame.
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
        assert_eq!(response["jsonrpc"], "2.0", "envelope: {response}");
        response
    }

    /// Calls one tool; returns `Ok(result)` or `Err(error object)`.
    fn call(&mut self, tool: &str, arguments: Value) -> Result<Value, Value> {
        let response = self.request(
            "tools/call",
            Some(json!({ "name": tool, "arguments": arguments })),
        );
        match response.get("error") {
            Some(error) => Err(error.clone()),
            None => Ok(response["result"].clone()),
        }
    }

    /// The typed error code of a refused call.
    fn error_code(&mut self, tool: &str, arguments: Value) -> String {
        match self.call(tool, arguments) {
            Ok(result) => panic!("{tool} should have been refused, got {result}"),
            Err(error) => error["data"]["code"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stdin = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// All seven tool names from `tools/list`.
fn tool_names(list: &Value) -> Vec<String> {
    list["tools"]
        .as_array()
        .expect("a tools array")
        .iter()
        .map(|tool| tool["name"].as_str().expect("a name").to_owned())
        .collect()
}

// ---------------------------------------------------------------------------
// Transport and discovery
// ---------------------------------------------------------------------------

#[test]
fn initialize_and_tool_discovery_over_stdio() {
    let mut server = Server::spawn();
    let started = server.initialize();
    assert_eq!(started["protocolVersion"], "2025-06-18", "{started}");
    assert_eq!(started["serverInfo"]["name"], "farukon-mcp", "{started}");
    assert_eq!(started["capabilities"]["tools"]["listChanged"], false);

    let list = server.request("tools/list", None);
    let names = tool_names(&list["result"]);
    assert_eq!(names, TOOLS, "{names:?}");
    for tool in list["result"]["tools"].as_array().expect("tools") {
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false, "{tool}");
        assert!(
            tool["description"]
                .as_str()
                .is_some_and(|text| !text.is_empty()),
            "{tool}"
        );
    }

    // A read-only status call with no run id lists the (empty) registry.
    let status = server
        .call("farukon_status", json!({}))
        .expect("status succeeds");
    assert_eq!(status["structuredContent"]["count"], 0, "{status}");
    assert_eq!(status["structuredContent"]["total"], 0, "{status}");
    assert_eq!(status["structuredContent"]["runs"], json!([]), "{status}");

    let pong = server.request("ping", None);
    assert_eq!(pong["result"], json!({}));

    server.close_stdin();
    let status = server.child.wait().expect("the server exits");
    assert!(
        status.success(),
        "the server exited with {status}\nstderr: {}",
        server.stderr()
    );
}

#[test]
fn protocol_version_negotiation_echoes_the_client_version() {
    let mut server = Server::spawn();

    for version in ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"] {
        let response = server.request(
            "initialize",
            Some(json!({
                "protocolVersion": version,
                "capabilities": {},
                "clientInfo": { "name": "negotiation", "version": "1.0.0" },
            })),
        );
        assert_eq!(response["result"]["protocolVersion"], version, "{response}");
    }

    // Without a requested version the answer is the newest supported version.
    let absent = server.request("initialize", Some(json!({ "capabilities": {} })));
    assert_eq!(
        absent["result"]["protocolVersion"], "2025-11-25",
        "{absent}"
    );

    server.send_raw(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string());
    let pong = server.request("ping", None);
    assert_eq!(pong["result"], json!({}));
}

#[test]
fn malformed_input_and_unknown_methods_get_typed_errors() {
    let mut server = Server::spawn();
    server.initialize();

    // Unknown method.
    let unknown = server.request("resources/list", None);
    assert_eq!(unknown["error"]["code"], json!(-32601), "{unknown}");
    assert_eq!(unknown["error"]["data"]["code"], "METHOD_NOT_FOUND");

    // Unknown tool.
    let error = server
        .call("farukon_web_health", json!({}))
        .expect_err("unknown tool");
    assert_eq!(error["code"], json!(-32601), "{error}");
    assert_eq!(error["data"]["code"], "UNKNOWN_TOOL", "{error}");

    // A batch is refused instead of being guessed at.
    server.send_raw(r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#);
    let batch = server.next_frame();
    assert_eq!(batch["error"]["code"], json!(-32600), "{batch}");
    assert_eq!(batch["error"]["data"]["code"], "BATCH_NOT_SUPPORTED");

    // Invalid JSON is a parse error, not a crash.
    server.send_raw("{not json");
    let malformed = server.next_frame();
    assert_eq!(malformed["error"]["code"], json!(-32700), "{malformed}");

    // A request without an id is refused (there would be nowhere to answer it).
    server.send_raw(r#"{"jsonrpc":"2.0","method":"tools/list"}"#);
    let anonymous = server.next_frame();
    assert_eq!(
        anonymous["error"]["data"]["code"], "MISSING_ID",
        "{anonymous}"
    );

    // Only the supported protocol versions are negotiated, and the refusal names
    // the whole supported set, newest first.
    let version = server.request(
        "initialize",
        Some(json!({ "protocolVersion": "1999-01-01", "capabilities": {} })),
    );
    assert_eq!(version["error"]["code"], json!(-32602), "{version}");
    assert_eq!(version["error"]["data"]["code"], "INVALID_PARAMS");
    let message = version["error"]["message"]
        .as_str()
        .expect("an error message");
    for supported in ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"] {
        assert!(
            message.contains(supported),
            "{supported} missing: {message}"
        );
    }

    // The server is still healthy after every refusal.
    let pong = server.request("ping", None);
    assert_eq!(pong["result"], json!({}));
}

#[test]
fn an_integer_id_beyond_two_to_the_53_is_echoed_exactly() {
    let mut server = Server::spawn();

    server.send_raw(r#"{"jsonrpc":"2.0","id":9007199254740993,"method":"ping"}"#);
    let line = server.next_raw_frame();
    assert!(
        line.contains(r#""id":9007199254740993"#),
        "the id is echoed as the exact integer text, got {line}"
    );
    let echoed: Value = serde_json::from_str(&line).expect("JSON");
    assert_eq!(echoed["result"], json!({}), "{line}");

    // An id the JSON layer cannot hold exactly is refused by name.
    server.send_raw(r#"{"jsonrpc":"2.0","id":18446744073709551616,"method":"ping"}"#);
    let refused = server.next_frame();
    assert_eq!(refused["error"]["data"]["code"], "INVALID_ID", "{refused}");
    assert_eq!(refused["id"], Value::Null, "{refused}");

    let pong = server.request("ping", None);
    assert_eq!(pong["result"], json!({}));
}

#[test]
fn argument_validation_is_typed_and_closed() {
    let mut server = Server::spawn();
    server.initialize();

    // `timeout_ms` below and above the bound, including zero.
    for value in [json!(0), json!(999), json!(600_001)] {
        let error = server
            .call(
                "farukon_cargo_test",
                json!({ "crate": "farukon_core", "timeout_ms": value }),
            )
            .expect_err("out of range");
        assert_eq!(error["data"]["code"], "INVALID_PARAMS", "{error}");
        assert!(
            error["message"]
                .as_str()
                .is_some_and(|text| text.contains("timeout_ms")),
            "{error}"
        );
    }

    // A crate outside the closed enum.
    let error = server
        .call("farukon_cargo_test", json!({ "crate": "farukon_rt" }))
        .expect_err("unknown crate");
    assert_eq!(error["data"]["code"], "INVALID_PARAMS", "{error}");

    // A test id that is not a target of that crate.
    for test in ["no_such_target", "../escape", "bad name"] {
        let error = server
            .call(
                "farukon_cargo_test",
                json!({ "crate": "farukon_mcp", "test": test }),
            )
            .expect_err("unknown test target");
        assert_eq!(error["data"]["code"], "INVALID_PARAMS", "{error}");
    }

    // No tool accepts an arbitrary argument, an environment map or a shell string.
    for (tool, arguments) in [
        (
            "farukon_build",
            json!({ "release": false, "env": { "RUSTFLAGS": "-C target-cpu=native" } }),
        ),
        (
            "farukon_build",
            json!({ "args": ["--message-format=json"] }),
        ),
        (
            "farukon_cargo_test",
            json!({ "crate": "farukon_core", "shell": "rm -rf /" }),
        ),
        (
            "farukon_start",
            json!({ "config": "portfolios/MA_cross_Portfolio.json", "host": "0.0.0.0" }),
        ),
        (
            "farukon_start",
            json!({ "config": "portfolios/MA_cross_Portfolio.json", "token": "x" }),
        ),
        (
            "farukon_status",
            json!({ "run_id": "run-0", "output_path": "out.log" }),
        ),
        (
            "farukon_results",
            json!({ "run_id": "run-0", "url": "http://example.com" }),
        ),
        (
            "farukon_logs",
            json!({ "run_id": "run-0", "executable": "cmd.exe" }),
        ),
    ] {
        let error = server.call(tool, arguments).expect_err("unknown argument");
        assert_eq!(error["data"]["code"], "INVALID_PARAMS", "{tool}: {error}");
        assert!(
            error["message"]
                .as_str()
                .is_some_and(|text| text.contains("unknown field")),
            "{tool}: {error}"
        );
    }

    // A path outside the repository is refused even when it exists.
    let outside = if cfg!(windows) { "C:\\Windows" } else { "/" };
    let escaped = server
        .call("farukon_start", json!({ "config": outside }))
        .expect_err("outside the repository");
    assert_eq!(escaped["data"]["code"], "INVALID_PARAMS", "{escaped}");

    // A config that is absent, or not a `.json` file.
    let absent = server
        .call(
            "farukon_start",
            json!({ "config": "portfolios/absent-config.json" }),
        )
        .expect_err("an absent config");
    assert_eq!(absent["data"]["code"], "INVALID_PARAMS", "{absent}");
    let not_json = server
        .call("farukon_start", json!({ "config": "Cargo.toml" }))
        .expect_err("not a JSON config");
    assert_eq!(not_json["data"]["code"], "INVALID_PARAMS", "{not_json}");

    // A stop bound outside `1..=120000` is refused.
    for value in [json!(0), json!(120_001)] {
        let code = server.error_code(
            "farukon_stop",
            json!({ "run_id": "run-0", "timeout_ms": value }),
        );
        assert_eq!(code, "INVALID_PARAMS", "{value}");
    }

    // A result and a log limit outside `1..=400` is refused.
    for value in [json!(0), json!(401)] {
        let code = server.error_code(
            "farukon_results",
            json!({ "run_id": "run-0", "limit": value }),
        );
        assert_eq!(code, "INVALID_PARAMS", "results limit {value}");
        let code = server.error_code("farukon_logs", json!({ "run_id": "run-0", "limit": value }));
        assert_eq!(code, "INVALID_PARAMS", "logs limit {value}");
    }

    // A malformed run id is an argument problem, not a missing run.
    let code = server.error_code("farukon_status", json!({ "run_id": "bad id!" }));
    assert_eq!(code, "INVALID_PARAMS");
    for value in [json!(""), json!("x".repeat(129))] {
        let code = server.error_code("farukon_status", json!({ "run_id": value }));
        assert_eq!(code, "INVALID_PARAMS", "{value}");
    }

    // An unknown run is NOT_FOUND on every query and on stop.
    for (tool, arguments) in [
        ("farukon_status", json!({ "run_id": "run-999999" })),
        ("farukon_results", json!({ "run_id": "run-999999" })),
        ("farukon_logs", json!({ "run_id": "run-999999" })),
        ("farukon_stop", json!({ "run_id": "run-999999" })),
    ] {
        let code = server.error_code(tool, arguments);
        assert_eq!(code, "NOT_FOUND", "{tool}");
    }

    // The server is still healthy after every refusal.
    let pong = server.request("ping", None);
    assert_eq!(pong["result"], json!({}));
}

/// Vaccine: refusals are the only text an agent reads back, so a filesystem
/// refusal is answered in English, naming the path — never with the operating
/// system's own display-language message.
#[test]
fn a_refused_config_path_is_explained_in_english() {
    let mut server = Server::spawn();
    server.initialize();
    for absent in [
        "portfolios/absent-config.json",
        "portfolios/../portfolios/absent-config.json",
    ] {
        let error = server
            .call("farukon_start", json!({ "config": absent }))
            .expect_err("a missing config is refused");
        let message = error["message"].as_str().expect("a message");
        assert!(message.contains("does not exist"), "{message}");
        assert!(
            message.contains("absent-config.json"),
            "the message names the requested path: {message}"
        );
        assert!(
            message.is_ascii(),
            "the protocol surface is English, got {message:?}"
        );
        assert!(
            !message.contains("os error"),
            "the operating system's rendering never reaches the wire: {message}"
        );
    }
    let pong = server.request("ping", None);
    assert_eq!(pong["result"], json!({}));
}

#[test]
fn registration_names_only_the_local_farukon_launcher() {
    let path = repo_root().join(".kimi-code/mcp.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        // The local registration is machine-local (it names an absolute path) and
        // gitignored; the tracked template is covered by `mcp_example`.
        eprintln!(
            "skip: {} is absent (machine-local registration)",
            path.display()
        );
        return;
    };
    let document: Value = serde_json::from_str(&text).expect("the registration is JSON");
    let servers = document["mcpServers"]
        .as_object()
        .expect("an mcpServers object");
    assert_eq!(
        servers.keys().collect::<Vec<_>>(),
        vec!["farukon"],
        "the local registration carries only the farukon server: {servers:?}"
    );

    // The farukon entry runs the checked-in launcher script with node, from the
    // repository root. It never names `cargo`, `run` or `-p`.
    let farukon = servers.get("farukon").expect("the farukon server");
    assert_eq!(farukon["command"], "node", "{farukon}");
    let args = farukon["args"].as_array().expect("args");
    assert_eq!(
        args.len(),
        1,
        "the registration passes exactly the launcher script: {farukon}"
    );
    let script = args[0]
        .as_str()
        .expect("the launcher script path")
        .replace('\\', "/");
    assert!(
        script.ends_with(".kimi-code/farukon-mcp-launcher.js"),
        "the registration points at the launcher script: {farukon}"
    );
    for forbidden in ["cargo", "run", "-p"] {
        assert!(
            !args.iter().any(|argument| argument == forbidden),
            "the launch path must never go through a shimmed cargo ({forbidden:?}): {farukon}"
        );
    }
    let expected = repo_root().to_string_lossy().replace('\\', "/");
    let cwd = farukon["cwd"]
        .as_str()
        .expect("a local cwd")
        .replace('\\', "/");
    assert!(
        cwd.eq_ignore_ascii_case(&expected),
        "the local cwd is this machine's repository root: {cwd} vs {expected}"
    );

    // The MCP registration never carries a secret.
    let farukon_text = serde_json::to_string(farukon).expect("serialised");
    assert!(!farukon_text.contains("TOKEN"), "{farukon}");
}

/// The real Cargo runner and the redaction pass, end to end.
///
/// Ignored because it runs `cargo build` and `cargo test` to completion from
/// inside the already-running `cargo test`; run it on demand with:
/// `cargo test -p farukon_mcp --test stdio_tools -- --ignored --nocapture`.
#[test]
#[ignore = "nested cargo build/test; run on demand with -- --ignored"]
fn builds_and_runs_the_redaction_probe_through_the_tools() {
    let mut server = Server::spawn();
    server.initialize();

    // 1. A real workspace build with the fixed argument list.
    let build = server
        .call("farukon_build", json!({}))
        .unwrap_or_else(|error| panic!("the build runs: {error}\nstderr: {}", server.stderr()));
    assert_eq!(build["isError"], false, "{build}");
    let build = build["structuredContent"].clone();
    assert_eq!(build["ok"], true, "{build}");
    assert_eq!(build["exit_code"], 0, "{build}");
    assert_eq!(build["executable"], "cargo", "{build}");
    assert_eq!(build["args"], json!(["build", "--workspace"]), "{build}");

    // 2. The ignored probe panics with secret-shaped text; the tool must report the
    //    failure with every secret-shaped value replaced by `<redacted>`.
    let probe = server
        .call(
            "farukon_cargo_test",
            json!({ "crate": "farukon_mcp", "test": "redaction_probe", "ignored": true }),
        )
        .expect("the probe runs");
    assert_eq!(
        probe["isError"], true,
        "the probe is meant to fail: {probe}"
    );
    let probe = probe["structuredContent"].clone();
    assert_eq!(probe["ok"], false, "{probe}");
    assert_eq!(probe["timed_out"], false, "{probe}");
    assert_eq!(
        probe["args"],
        json!([
            "test",
            "-p",
            "farukon_mcp",
            "--test",
            "redaction_probe",
            "--",
            "--ignored"
        ]),
        "{probe}"
    );
    let output = probe["output"].as_str().expect("output text");
    assert!(
        output.contains("upstream failure"),
        "the probe did not run: {output}"
    );
    assert!(
        !output.contains(SYNTHETIC_PASSWORD),
        "the password leaked: {output}"
    );
    assert!(
        !output.contains(SYNTHETIC_TOKEN),
        "the synthetic token leaked: {output}"
    );
    assert!(
        output.contains("<redacted>"),
        "nothing was redacted: {output}"
    );

    server.close_stdin();
    let status = server.child.wait().expect("the server exits");
    assert!(status.success(), "the server exited with {status}");
}
