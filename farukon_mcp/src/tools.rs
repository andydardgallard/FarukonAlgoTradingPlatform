//! The local MCP tool surface: seven tools, seven closed argument schemas.
//!
//! | tool | what it does |
//! |---|---|
//! | `farukon_build` | `cargo build --workspace [--release]` |
//! | `farukon_cargo_test` | `cargo test -p <closed crate> [--test <known id>] [-- --ignored]` |
//! | `farukon_start` | starts the release `Farukon_2` binary on one validated config |
//! | `farukon_stop` | bounded termination of one run's whole process tree |
//! | `farukon_status` | the state of one run, or of the runs this server tracks |
//! | `farukon_results` | the result files of one run, or one bounded file tail |
//! | `farukon_logs` | the bounded, redacted output of one run |
//!
//! Every argument object denies unknown fields, an explicit `null` for a typed field
//! is refused instead of being read as omission, every number is range-checked before
//! it is converted, every path is confined to the repository, and no tool accepts an
//! environment map, a shell string, an executable, a Cargo flag, a secret or an
//! output path.

use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::jsonrpc::RpcError;
use crate::process::{self, Output};

/// Directory holding the run configs a caller may name.
pub const PORTFOLIO_DIR: &str = "portfolios";
/// Directory every result file of a run must stay below.
pub const RESULTS_DIR: &str = "opt_results";
/// The optimizer binary of the release profile.
#[cfg(windows)]
pub const OPTIMIZER_BINARY: &str = "Farukon_2.exe";
/// The optimizer binary of the release profile.
#[cfg(not(windows))]
pub const OPTIMIZER_BINARY: &str = "Farukon_2";
/// The mode a run is allowed to use; the optimizer writes results only in it.
pub const OPTIMIZER_MODE: &str = "Optimize";

/// Largest accepted run config, in bytes.
pub const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
/// Longest accepted run, crate, test and result identifier, in bytes.
pub const MAX_ID_BYTES: usize = 128;
/// Longest accepted path argument, in bytes.
pub const MAX_PATH_BYTES: usize = 1024;
/// Smallest accepted Cargo bound, in milliseconds; zero is invalid.
pub const MIN_CARGO_TIMEOUT_MS: u64 = 1_000;
/// Largest accepted Cargo bound, in milliseconds.
pub const MAX_CARGO_TIMEOUT_MS: u64 = 600_000;
/// Default Cargo bound, in milliseconds.
pub const DEFAULT_CARGO_TIMEOUT_MS: u64 = MAX_CARGO_TIMEOUT_MS;
/// Internal bound of `farukon_build`; not a caller input.
pub const BUILD_TIMEOUT: Duration = Duration::from_secs(1_200);
/// Smallest accepted optimizer bound, in milliseconds; zero is invalid.
pub const MIN_OPTIMIZER_TIMEOUT_MS: u64 = 1_000;
/// Largest accepted optimizer bound, in milliseconds.
pub const MAX_OPTIMIZER_TIMEOUT_MS: u64 = 3_600_000;
/// Default optimizer bound, in milliseconds.
pub const DEFAULT_OPTIMIZER_TIMEOUT_MS: u64 = MAX_OPTIMIZER_TIMEOUT_MS;
/// Smallest accepted stop bound, in milliseconds; zero is invalid.
pub const MIN_STOP_TIMEOUT_MS: u64 = 1;
/// Largest accepted stop bound, in milliseconds.
pub const MAX_STOP_TIMEOUT_MS: u64 = 120_000;
/// Default stop bound, in milliseconds.
pub const DEFAULT_STOP_TIMEOUT_MS: u64 = 10_000;
/// Smallest accepted result and log limit; zero is invalid.
pub const MIN_ITEM_LIMIT: u64 = 1;
/// Largest accepted result and log limit.
pub const MAX_ITEM_LIMIT: u64 = 400;
/// Default result and log limit.
pub const DEFAULT_ITEM_LIMIT: u64 = 100;
/// Largest number of runs `farukon_status` lists when no id is named.
pub const MAX_RUNS_LISTED: usize = 32;
/// Largest number of runs this server tracks at once.
pub const MAX_TRACKED_RUNS: usize = 32;
/// Bound of each run stopped while the server shuts down.
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// The seven tool names, in the order `tools/list` publishes them.
pub const TOOL_NAMES: [&str; 7] = [
    "farukon_build",
    "farukon_cargo_test",
    "farukon_start",
    "farukon_stop",
    "farukon_status",
    "farukon_results",
    "farukon_logs",
];

// ---------------------------------------------------------------------------
// The tracked runs
// ---------------------------------------------------------------------------

/// The runs this server has started and not yet stopped.
///
/// The registry is the only authority on a run id: a query for an id that is absent
/// — never started, or already stopped — is `NOT_FOUND`.
#[derive(Default)]
pub struct Runs {
    entries: Vec<RunEntry>,
    next_id: u64,
}

/// One started optimizer run.
pub struct RunEntry {
    id: String,
    config: PathBuf,
    results_dirs: Vec<PathBuf>,
    timeout_ms: u64,
    run: process::OwnedRun,
}

impl Runs {
    /// Records a freshly spawned run and returns its server-issued id.
    fn insert(
        &mut self,
        config: PathBuf,
        results_dirs: Vec<PathBuf>,
        timeout_ms: u64,
        run: process::OwnedRun,
    ) -> Result<String, RpcError> {
        self.make_room()?;
        let id = format!("run-{}", self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        self.entries.push(RunEntry {
            id: id.clone(),
            config,
            results_dirs,
            timeout_ms,
            run,
        });
        Ok(id)
    }

    /// Makes room for one more run by forgetting the oldest finished one.
    ///
    /// A finished run holds only its bounded capture buffers; dropping it terminates
    /// an already-ended process tree, so it is the cheapest entry to retire. When
    /// every tracked run is still running, the caller is refused instead of this
    /// server accumulating processes without a bound.
    fn make_room(&mut self) -> Result<(), RpcError> {
        if self.entries.len() < MAX_TRACKED_RUNS {
            return Ok(());
        }
        let finished = self
            .entries
            .iter_mut()
            .position(|entry| !entry.run.running());
        match finished {
            Some(index) => {
                self.entries.remove(index);
                Ok(())
            }
            None => Err(RpcError::tool_failed(
                "TOO_MANY_RUNS",
                format!(
                    "{MAX_TRACKED_RUNS} optimizer runs are already tracked and all of them are \
                     still running; stop one with farukon_stop first"
                ),
            )),
        }
    }

    /// One tracked run, or `NOT_FOUND`.
    fn get_mut(&mut self, run_id: &str) -> Result<&mut RunEntry, RpcError> {
        match self.entries.iter_mut().find(|entry| entry.id == run_id) {
            Some(entry) => Ok(entry),
            None => Err(RpcError::not_found(run_id)),
        }
    }

    /// Removes one run, handing its entry to the caller.
    fn remove(&mut self, run_id: &str) -> Option<RunEntry> {
        let index = self.entries.iter().position(|entry| entry.id == run_id)?;
        Some(self.entries.remove(index))
    }

    /// Takes every run, for the shutdown path.
    pub fn take_all(&mut self) -> Vec<RunEntry> {
        std::mem::take(&mut self.entries)
    }
}

impl RunEntry {
    /// The run id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Stops this run and its whole tree within `timeout`.
    pub async fn stop(&mut self, timeout: Duration) -> process::StopReport {
        self.run.stop(timeout).await
    }
}

// ---------------------------------------------------------------------------
// Tool context
// ---------------------------------------------------------------------------

/// What every tool needs: where the repository is, which Cargo to run and which
/// optimizer binary to start.
#[derive(Debug, Clone)]
pub struct ToolContext {
    repo_root: PathBuf,
    cargo: PathBuf,
    executable: PathBuf,
}

impl ToolContext {
    /// Discovers the repository root, the Cargo executable and the optimizer binary.
    ///
    /// The root is the nearest ancestor of the working directory that carries a
    /// `[workspace]` manifest, falling back to the manifest directory this binary was
    /// built from. A tool path may only resolve inside it.
    pub fn new() -> anyhow::Result<Self> {
        let repo_root = match std::env::current_dir() {
            Ok(directory) => match workspace_root(&directory) {
                Some(root) => root,
                None => manifest_root()?,
            },
            Err(_) => manifest_root()?,
        };
        let cargo = std::env::var_os("CARGO")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("cargo"));
        let executable = repo_root
            .join("target")
            .join("release")
            .join(OPTIMIZER_BINARY);
        Ok(Self {
            repo_root,
            cargo,
            executable,
        })
    }

    /// A context with explicit roots, for tests.
    #[cfg(test)]
    pub fn with_roots(
        repo_root: impl Into<PathBuf>,
        cargo: impl Into<PathBuf>,
        executable: impl Into<PathBuf>,
    ) -> Self {
        Self {
            repo_root: repo_root.into(),
            cargo: cargo.into(),
            executable: executable.into(),
        }
    }

    /// The repository root every path argument is confined to.
    pub fn repo_root(&self) -> &Path {
        &self.repo_root
    }

    /// The Cargo executable; never caller-supplied.
    pub fn cargo(&self) -> &Path {
        &self.cargo
    }

    /// The release optimizer binary; never caller-supplied.
    pub fn executable(&self) -> &Path {
        &self.executable
    }
}

/// The nearest ancestor of `directory` whose `Cargo.toml` declares a workspace.
fn workspace_root(directory: &Path) -> Option<PathBuf> {
    for ancestor in directory.ancestors() {
        let manifest = ancestor.join("Cargo.toml");
        if let Ok(text) = std::fs::read_to_string(&manifest)
            && text.contains("[workspace]")
        {
            return std::fs::canonicalize(ancestor)
                .ok()
                .or(Some(ancestor.into()));
        }
    }
    None
}

/// The repository root as recorded at build time.
fn manifest_root() -> anyhow::Result<PathBuf> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest
        .parent()
        .ok_or_else(|| anyhow::anyhow!("{} has no parent directory", manifest.display()))?;
    Ok(std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf()))
}

// ---------------------------------------------------------------------------
// tools/list
// ---------------------------------------------------------------------------

/// The `tools/list` result: every tool with its closed argument schema.
pub fn list() -> Value {
    json!({ "tools": descriptors() })
}

/// The seven tool descriptors.
fn descriptors() -> Vec<Value> {
    vec![
        json!({
            "name": "farukon_build",
            "description": "Build the whole Cargo workspace with the fixed argument list `cargo build --workspace [--release]`. Output is bounded and redacted.",
            "inputSchema": object(json!({
                "release": {
                    "type": "boolean",
                    "description": "Build the optimized `--release` profile instead of the dev profile."
                }
            }), &[]),
        }),
        json!({
            "name": "farukon_cargo_test",
            "description": "Run `cargo test` for one allow-listed workspace crate, optionally one known integration-test target and the ignored tests too. Arbitrary Cargo flags and shell strings are rejected; the timeout ends the child process tree.",
            "inputSchema": object(json!({
                "crate": {
                    "type": "string",
                    "enum": WorkspaceCrate::names(),
                    "description": "The workspace crate to test."
                },
                "test": {
                    "type": "string",
                    "description": "An existing integration-test target of that crate (`tests/<id>.rs`), 1-128 characters of [A-Za-z0-9_-].",
                    "maxLength": MAX_ID_BYTES,
                    "pattern": "^[A-Za-z0-9_-]{1,128}$"
                },
                "ignored": {
                    "type": "boolean",
                    "description": "Also run the `#[ignore]`d tests (`-- --ignored`)."
                },
                "timeout_ms": {
                    "type": "integer",
                    "minimum": MIN_CARGO_TIMEOUT_MS,
                    "maximum": MAX_CARGO_TIMEOUT_MS,
                    "default": DEFAULT_CARGO_TIMEOUT_MS,
                    "description": "Wall-clock bound in milliseconds, 1000-600000. On expiry the child tree is ended."
                }
            }), &["crate"]),
        }),
        json!({
            "name": "farukon_start",
            "description": "Start the release Farukon_2 optimizer on one validated config (`--config <config>`) and return the server-issued run id. The config must be a JSON file directly under `portfolios/` in mode \"Optimize\", at most 1 MiB, with every referenced path inside the repository and every result path below `opt_results/`.",
            "inputSchema": object(json!({
                "config": {
                    "type": "string",
                    "maxLength": MAX_PATH_BYTES,
                    "description": "The run config, a file directly under `portfolios/` inside the repository."
                },
                "timeout_ms": {
                    "type": "integer",
                    "minimum": MIN_OPTIMIZER_TIMEOUT_MS,
                    "maximum": MAX_OPTIMIZER_TIMEOUT_MS,
                    "default": DEFAULT_OPTIMIZER_TIMEOUT_MS,
                    "description": "Wall-clock bound of the optimizer in milliseconds, 1000-3600000. On expiry its process tree is ended."
                }
            }), &["config"]),
        }),
        json!({
            "name": "farukon_stop",
            "description": "Stop one run within a bounded timeout by ending its whole process tree through the job object the spawn created. Nothing is ever killed by process id.",
            "inputSchema": object(json!({
                "run_id": {
                    "type": "string",
                    "maxLength": MAX_ID_BYTES,
                    "description": "The id `farukon_start` returned."
                },
                "timeout_ms": {
                    "type": "integer",
                    "minimum": MIN_STOP_TIMEOUT_MS,
                    "maximum": MAX_STOP_TIMEOUT_MS,
                    "default": DEFAULT_STOP_TIMEOUT_MS,
                    "description": "Bound of the stop in milliseconds, 1-120000."
                }
            }), &["run_id"]),
        }),
        json!({
            "name": "farukon_status",
            "description": "Report one run's state (running, elapsed, exit code, timeout, result directories), or the state of at most 32 tracked runs when no run id is named.",
            "inputSchema": object(json!({
                "run_id": {
                    "type": "string",
                    "maxLength": MAX_ID_BYTES,
                    "description": "Optional run id; omit to list the tracked runs."
                }
            }), &[]),
        }),
        json!({
            "name": "farukon_results",
            "description": "List the result files of one run below `opt_results/`, or return the bounded tail of one of them. Bytes outside `opt_results/` are never read.",
            "inputSchema": object(json!({
                "run_id": {
                    "type": "string",
                    "maxLength": MAX_ID_BYTES,
                    "description": "The id `farukon_start` returned."
                },
                "file": {
                    "type": "string",
                    "maxLength": MAX_PATH_BYTES,
                    "description": "Optional path of one result file, relative to a result directory of the run."
                },
                "limit": {
                    "type": "integer",
                    "minimum": MIN_ITEM_LIMIT,
                    "maximum": MAX_ITEM_LIMIT,
                    "default": DEFAULT_ITEM_LIMIT,
                    "description": "At most this many files or file lines, 1-400."
                }
            }), &["run_id"]),
        }),
        json!({
            "name": "farukon_logs",
            "description": "Read the bounded, redacted output one run wrote to stdout and stderr.",
            "inputSchema": object(json!({
                "run_id": {
                    "type": "string",
                    "maxLength": MAX_ID_BYTES,
                    "description": "The id `farukon_start` returned."
                },
                "limit": {
                    "type": "integer",
                    "minimum": MIN_ITEM_LIMIT,
                    "maximum": MAX_ITEM_LIMIT,
                    "default": DEFAULT_ITEM_LIMIT,
                    "description": "At most this many trailing lines per stream, 1-400."
                },
                "stream": {
                    "type": "string",
                    "enum": ["stdout", "stderr", "both"],
                    "default": "both",
                    "description": "Which captured stream to return."
                }
            }), &["run_id"]),
        }),
    ]
}

/// An object schema with `additionalProperties: false`.
fn object(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "additionalProperties": false,
        "required": required,
    })
}

// ---------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------

/// Runs one tool call and returns the MCP result object.
///
/// Argument and run problems become [`RpcError`]s (JSON-RPC errors); a tool that ran
/// but reported failure returns `isError: true` with its bounded output, so a failing
/// build stays a readable result instead of an opaque error.
///
/// Every error passes through [`redacted`] on the way out, whatever the tool: a
/// message that names a value the caller sent can otherwise carry a configured
/// secret back, and that must not depend on which tool happened to be called.
pub async fn call(
    name: &str,
    arguments: Option<&Map<String, Value>>,
    context: &ToolContext,
    runs: &mut Runs,
) -> Result<Value, RpcError> {
    dispatch(name, arguments, context, runs)
        .await
        .map_err(redacted)
}

/// The closed per-tool dispatch; its errors are scrubbed by [`call`].
async fn dispatch(
    name: &str,
    arguments: Option<&Map<String, Value>>,
    context: &ToolContext,
    runs: &mut Runs,
) -> Result<Value, RpcError> {
    match name {
        "farukon_build" => {
            let args: BuildArgs = parse_args(name, arguments)?;
            let mut argv = vec!["build".to_owned(), "--workspace".to_owned()];
            if args.release.unwrap_or(false) {
                argv.push("--release".to_owned());
            }
            let output = run_cargo(context, &argv, BUILD_TIMEOUT).await?;
            Ok(tool_result(
                output.to_value("cargo", &argv),
                !output.success,
            ))
        }
        "farukon_cargo_test" => {
            let args: CargoTestArgs = parse_args(name, arguments)?;
            let args = args.validate(context)?;
            let output = run_cargo(context, &args.argv, args.timeout).await?;
            Ok(tool_result(
                output.to_value("cargo", &args.argv),
                !output.success,
            ))
        }
        "farukon_start" => {
            let args: StartArgs = parse_args(name, arguments)?;
            let started = start(args, context, runs)?;
            Ok(tool_result(started, false))
        }
        "farukon_stop" => {
            let args: StopArgs = parse_args(name, arguments)?;
            let stopped = stop(args, runs).await?;
            Ok(tool_result(stopped, false))
        }
        "farukon_status" => {
            let args: StatusArgs = parse_args(name, arguments)?;
            Ok(tool_result(status(args, context, runs)?, false))
        }
        "farukon_results" => {
            let args: ResultsArgs = parse_args(name, arguments)?;
            Ok(tool_result(results(args, context, runs)?, false))
        }
        "farukon_logs" => {
            let args: LogsArgs = parse_args(name, arguments)?;
            Ok(tool_result(logs(args, runs)?, false))
        }
        other => Err(RpcError::new(
            crate::jsonrpc::METHOD_NOT_FOUND,
            "UNKNOWN_TOOL",
            format!(
                "unknown tool {:?}; the surface is {}",
                crate::jsonrpc::truncated(other, 64),
                TOOL_NAMES.join(", ")
            ),
        )),
    }
}

/// The MCP result envelope for one tool call.
fn tool_result(payload: Value, is_error: bool) -> Value {
    let text = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_owned());
    json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": payload,
        "isError": is_error,
    })
}

/// Every tool error, with its message scrubbed of secret-bearing values.
///
/// A validation error names what the caller sent, and what the caller sent can be a
/// configured secret; the message therefore passes through the same
/// [`process::redact`] machinery that keeps secrets out of captured output, so the
/// code and the kind survive unchanged while the value becomes
/// [`process::REDACTED`]. Every tool goes through here, so no tool's error is the one
/// that forgets.
fn redacted(error: RpcError) -> RpcError {
    RpcError::new(error.code, error.kind, process::redact(&error.message))
}

// ---------------------------------------------------------------------------
// Argument parsing and validation
// ---------------------------------------------------------------------------

/// Deserialises the closed argument object of one tool.
///
/// An omitted key takes the field's default; a key that is written down must carry
/// the type its schema publishes, so an explicit `null` is refused here instead of
/// being read as omission.
fn parse_args<T: for<'de> Deserialize<'de>>(
    tool: &str,
    arguments: Option<&Map<String, Value>>,
) -> Result<T, RpcError> {
    let value = Value::Object(arguments.cloned().unwrap_or_default());
    serde_json::from_value(value)
        .map_err(|error| RpcError::argument(format!("{tool}: invalid arguments: {error}")))
}

/// Deserialises an optional field that was written down, refusing an explicit `null`.
///
/// `null` is not omission: omitting the key leaves the field `None` (the default
/// applies), while writing `null` for a field whose schema is a boolean, a string,
/// an integer or an enum is a value of the wrong type and fails here, before any
/// work starts.
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// `release` of `farukon_build`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BuildArgs {
    #[serde(default, deserialize_with = "present")]
    release: Option<bool>,
}

/// `farukon_cargo_test`'s arguments.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CargoTestArgs {
    #[serde(rename = "crate")]
    krate: WorkspaceCrate,
    #[serde(default, deserialize_with = "present")]
    test: Option<String>,
    #[serde(default, deserialize_with = "present")]
    ignored: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    timeout_ms: Option<u64>,
}

/// The validated command line of one `cargo test` call.
#[derive(Debug)]
struct CargoTest {
    argv: Vec<String>,
    timeout: Duration,
}

impl CargoTestArgs {
    fn validate(self, context: &ToolContext) -> Result<CargoTest, RpcError> {
        let mut argv = vec![
            "test".to_owned(),
            "-p".to_owned(),
            self.krate.name().to_owned(),
        ];
        if let Some(test) = &self.test {
            known_integration_test(context, self.krate, test)?;
            argv.push("--test".to_owned());
            argv.push(test.clone());
        }
        if self.ignored.unwrap_or(false) {
            argv.push("--".to_owned());
            argv.push("--ignored".to_owned());
        }
        let timeout_ms = checked_bound(
            "timeout_ms",
            self.timeout_ms.unwrap_or(DEFAULT_CARGO_TIMEOUT_MS),
            MIN_CARGO_TIMEOUT_MS,
            MAX_CARGO_TIMEOUT_MS,
        )?;
        Ok(CargoTest {
            argv,
            timeout: Duration::from_millis(timeout_ms),
        })
    }
}

/// `farukon_start`'s arguments.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StartArgs {
    config: String,
    #[serde(default, deserialize_with = "present")]
    timeout_ms: Option<u64>,
}

/// `farukon_stop`'s arguments.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StopArgs {
    run_id: String,
    #[serde(default, deserialize_with = "present")]
    timeout_ms: Option<u64>,
}

/// `farukon_status`'s arguments.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusArgs {
    #[serde(default, deserialize_with = "present")]
    run_id: Option<String>,
}

/// `farukon_results`' arguments.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultsArgs {
    run_id: String,
    #[serde(default, deserialize_with = "present")]
    file: Option<String>,
    #[serde(default, deserialize_with = "present")]
    limit: Option<u64>,
}

/// `farukon_logs`' arguments.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LogsArgs {
    run_id: String,
    #[serde(default, deserialize_with = "present")]
    limit: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    stream: Option<LogStream>,
}

/// The streams `farukon_logs` may return.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LogStream {
    Stdout,
    Stderr,
    Both,
}

/// The closed set of workspace crates a caller may test.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
enum WorkspaceCrate {
    #[serde(rename = "Farukon_2")]
    Farukon2,
    #[serde(rename = "farukon_core")]
    Core,
    #[serde(rename = "farukon_mcp")]
    Mcp,
    #[serde(rename = "strategy_lib")]
    StrategyLib,
}

impl WorkspaceCrate {
    /// Every crate name, as `tools/list` publishes it.
    fn names() -> Vec<&'static str> {
        vec!["Farukon_2", "farukon_core", "farukon_mcp", "strategy_lib"]
    }

    /// The Cargo package name, which is also the directory name.
    fn name(self) -> &'static str {
        match self {
            WorkspaceCrate::Farukon2 => "Farukon_2",
            WorkspaceCrate::Core => "farukon_core",
            WorkspaceCrate::Mcp => "farukon_mcp",
            WorkspaceCrate::StrategyLib => "strategy_lib",
        }
    }
}

/// Refuses a test id that is not an integration-test target of that crate.
///
/// The character rule alone would allow any name; the existence check makes "known"
/// true, so a typo fails before Cargo runs instead of after.
fn known_integration_test(
    context: &ToolContext,
    krate: WorkspaceCrate,
    test: &str,
) -> Result<(), RpcError> {
    let bytes = test.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_ID_BYTES {
        return Err(RpcError::argument(format!(
            "test must be 1-{MAX_ID_BYTES} bytes, got {}",
            bytes.len()
        )));
    }
    if !bytes
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_' || *byte == b'-')
    {
        return Err(RpcError::argument(
            "test may only contain ASCII [A-Za-z0-9_-] characters",
        ));
    }
    let target = context
        .repo_root()
        .join(krate.name())
        .join("tests")
        .join(format!("{test}.rs"));
    if !target.is_file() {
        return Err(RpcError::argument(format!(
            "{test:?} is not an integration-test target of {}",
            krate.name()
        )));
    }
    Ok(())
}

/// A server-issued run id: bounded ASCII.
fn run_id(raw: &str) -> Result<&str, RpcError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ID_BYTES {
        return Err(RpcError::argument(format!(
            "run_id must be 1-{MAX_ID_BYTES} bytes"
        )));
    }
    if !trimmed
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(RpcError::argument(
            "run_id must be a server-issued ASCII identifier",
        ));
    }
    Ok(trimmed)
}

/// A caller-supplied numeric bound, range-checked before it becomes a `Duration`.
///
/// The deserialiser already refuses a negative, fractional or overflowing number, so
/// this is the purpose-fitted range on top: every bound rejects zero, because a zero
/// bound would end the child before it could do any work.
fn checked_bound(field: &str, value: u64, minimum: u64, maximum: u64) -> Result<u64, RpcError> {
    if (minimum..=maximum).contains(&value) {
        return Ok(value);
    }
    Err(RpcError::argument(format!(
        "{field} must be between {minimum} and {maximum}, got {value}"
    )))
}

/// A caller-supplied result and log limit, as a `usize`.
fn checked_limit(limit: Option<u64>) -> Result<usize, RpcError> {
    let limit = checked_bound(
        "limit",
        limit.unwrap_or(DEFAULT_ITEM_LIMIT),
        MIN_ITEM_LIMIT,
        MAX_ITEM_LIMIT,
    )?;
    usize::try_from(limit).map_err(|_| RpcError::argument("limit does not fit this platform"))
}

/// Resolves `raw` against the repository root without touching the filesystem, and
/// refuses a lexical escape.
fn lexical_inside(root: &Path, field: &str, raw: &str) -> Result<PathBuf, RpcError> {
    if raw.is_empty() || raw.len() > MAX_PATH_BYTES {
        return Err(RpcError::argument(format!(
            "{field} must be 1-{MAX_PATH_BYTES} bytes"
        )));
    }
    if raw.chars().any(char::is_control) {
        return Err(RpcError::argument(format!(
            "{field} must not contain control characters"
        )));
    }
    let candidate = Path::new(raw);
    let absolute = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    };
    let normalized = normalize(&absolute);
    if !normalized.starts_with(root) {
        return Err(RpcError::argument(format!(
            "{field} must resolve inside the repository {}, got {raw}",
            root.display()
        )));
    }
    Ok(normalized)
}

/// Lexically resolves `.` and `..` components without touching the filesystem.
fn normalize(path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other.as_os_str()),
        }
    }
    resolved
}

/// A path that must exist and resolve inside `root`, canonicalised before use.
fn canonical_inside(root: &Path, field: &str, raw: &str) -> Result<PathBuf, RpcError> {
    let candidate = lexical_inside(root, field, raw)?;
    // The reason is the named class of the failure, never `io::Error`'s own
    // rendering: that one speaks the operating system's display language, and this
    // message is what an agent reads back over the protocol.
    let canonical = std::fs::canonicalize(&candidate)
        .map_err(|error| RpcError::argument(format!("{field} {raw} {}", io_reason(&error))))?;
    let canonical_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if !canonical.starts_with(&canonical_root) {
        return Err(RpcError::argument(format!(
            "{field} must resolve inside the repository {}, got {}",
            canonical_root.display(),
            canonical.display()
        )));
    }
    Ok(canonical)
}

/// The named class of a filesystem failure, in this server's own words.
fn io_reason(error: &io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::NotFound => "does not exist",
        io::ErrorKind::PermissionDenied => "is not readable",
        io::ErrorKind::InvalidInput => "is not a valid path",
        _ => "could not be resolved",
    }
}

/// A path rendered relative to the repository, for reports.
fn display_path(root: &Path, path: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(relative) => relative.display().to_string(),
        Err(_) => path.display().to_string(),
    }
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

/// Runs one closed Cargo command inside the repository.
async fn run_cargo(
    context: &ToolContext,
    argv: &[String],
    timeout: Duration,
) -> Result<Output, RpcError> {
    process::run(context.cargo(), argv, context.repo_root(), timeout)
        .await
        .map_err(|error| RpcError::tool_failed("SPAWN_FAILED", error.to_string()))
}

/// A validated run config.
#[derive(Debug, Clone)]
struct ValidatedConfig {
    /// The canonical config path.
    path: PathBuf,
    /// The canonical result directories, deduplicated and sorted.
    results_dirs: Vec<PathBuf>,
}

/// Validates the config a run is started on.
///
/// The rules are the ones a run depends on: the file is a regular JSON file of at
/// most [`MAX_CONFIG_BYTES`] directly under `portfolios/`, it runs in
/// [`OPTIMIZER_MODE`], every path it references resolves inside the repository, and
/// every result path stays below `opt_results/`. A config that names an outside path
/// is refused before anything is started.
fn validate_config(context: &ToolContext, raw: &str) -> Result<ValidatedConfig, RpcError> {
    let root = context.repo_root();
    let canonical = canonical_inside(root, "config", raw)?;
    if !canonical.is_file() {
        return Err(RpcError::argument(format!(
            "config {raw} is not a regular file"
        )));
    }
    if canonical
        .extension()
        .and_then(|extension| extension.to_str())
        != Some("json")
    {
        return Err(RpcError::argument(format!(
            "config {raw} must be a .json file"
        )));
    }
    let portfolio_dir = std::fs::canonicalize(root.join(PORTFOLIO_DIR))
        .unwrap_or_else(|_| root.join(PORTFOLIO_DIR));
    if canonical.parent() != Some(portfolio_dir.as_path()) {
        return Err(RpcError::argument(format!(
            "config {raw} must be a file directly under {PORTFOLIO_DIR}/, got {}",
            canonical.display()
        )));
    }
    let length = std::fs::metadata(&canonical)
        .map_err(|error| RpcError::argument(format!("config {raw} {}", io_reason(&error))))?
        .len();
    if length == 0 {
        return Err(RpcError::argument(format!("config {raw} is empty")));
    }
    if length > MAX_CONFIG_BYTES {
        return Err(RpcError::argument(format!(
            "config {raw} must be at most {MAX_CONFIG_BYTES} bytes, got {length}"
        )));
    }
    let text = std::fs::read_to_string(&canonical)
        .map_err(|error| RpcError::argument(format!("config {raw} {}", io_reason(&error))))?;
    let document: Value = serde_json::from_str(&text)
        .map_err(|error| RpcError::argument(format!("config {raw} is not valid JSON: {error}")))?;
    let mut results_dirs: Vec<PathBuf> = Vec::new();
    let common = document
        .get("common")
        .and_then(Value::as_object)
        .ok_or_else(|| RpcError::argument(format!("config {raw} has no `common` object")))?;
    let mode = common
        .get("mode")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::argument(format!("config {raw} has no `common.mode` string")))?;
    if mode != OPTIMIZER_MODE {
        return Err(RpcError::argument(format!(
            "config {raw} runs in mode {mode:?}; farukon_start starts only {OPTIMIZER_MODE} runs"
        )));
    }
    for key in ["commission_plans_path", "instrument_info_path"] {
        if let Some(value) = common.get(key) {
            let path = value.as_str().ok_or_else(|| {
                RpcError::argument(format!("config {raw} `common.{key}` must be a string"))
            })?;
            confine_config_path(context, &format!("common.{key}"), path)?;
        }
    }
    let portfolio = document
        .get("portfolio")
        .and_then(Value::as_object)
        .ok_or_else(|| RpcError::argument(format!("config {raw} has no `portfolio` object")))?;
    if portfolio.is_empty() {
        return Err(RpcError::argument(format!(
            "config {raw} has an empty `portfolio` object"
        )));
    }
    for (strategy_id, strategy) in portfolio {
        let strategy = strategy.as_object().ok_or_else(|| {
            RpcError::argument(format!("config {raw} `{strategy_id}` is not an object"))
        })?;
        let results = strategy
            .get("exit_results_path")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                RpcError::argument(format!(
                    "config {raw} `{strategy_id}.exit_results_path` must be a string"
                ))
            })?;
        let results = confine_result_path(
            context,
            &format!("{strategy_id}.exit_results_path"),
            results,
        )?;
        if !results_dirs.contains(&results) {
            results_dirs.push(results);
        }
        let strategy_path = strategy
            .get("strategy_path")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                RpcError::argument(format!(
                    "config {raw} `{strategy_id}.strategy_path` must be a string"
                ))
            })?;
        confine_config_path(
            context,
            &format!("{strategy_id}.strategy_path"),
            strategy_path,
        )?;
        let data_path = strategy
            .get("data")
            .and_then(Value::as_object)
            .and_then(|data| data.get("data_path"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                RpcError::argument(format!(
                    "config {raw} `{strategy_id}.data.data_path` must be a string"
                ))
            })?;
        confine_config_path(context, &format!("{strategy_id}.data.data_path"), data_path)?;
    }
    results_dirs.sort();
    Ok(ValidatedConfig {
        path: canonical,
        results_dirs,
    })
}

/// A config path that must stay inside the repository.
///
/// The text is confined first and the path is then resolved through the filesystem:
/// a symbolic link or a Windows junction anywhere on it is followed before the run
/// starts, so a config cannot name a file, or a directory that does not exist yet,
/// that only *lexically* lives inside this repository.
fn confine_config_path(context: &ToolContext, field: &str, raw: &str) -> Result<PathBuf, RpcError> {
    let root = context.repo_root();
    let candidate = lexical_inside(root, field, raw)?;
    let canonical_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let resolved = resolve_existing_ancestor(&candidate)
        .map_err(|error| RpcError::argument(format!("{field} {raw} {}", io_reason(&error))))?;
    if !resolved.starts_with(&canonical_root) {
        return Err(RpcError::argument(format!(
            "{field} must resolve inside the repository {}, got {raw}",
            canonical_root.display()
        )));
    }
    Ok(resolved)
}

/// A result path that must stay strictly below `opt_results/`.
fn confine_result_path(context: &ToolContext, field: &str, raw: &str) -> Result<PathBuf, RpcError> {
    let root = context.repo_root();
    let results_root = root.join(RESULTS_DIR);
    let resolved = lexical_inside(root, field, raw)?;
    if resolved == results_root || !resolved.starts_with(&results_root) {
        return Err(RpcError::argument(format!(
            "{field} must be a directory below {RESULTS_DIR}/, got {raw}"
        )));
    }
    // The directory may not exist yet (the optimizer creates it), so the longest
    // existing ancestor decides: that is where a link or junction would escape.
    let canonical_root = std::fs::canonicalize(&results_root).unwrap_or(results_root);
    let resolved = resolve_existing_ancestor(&resolved)
        .map_err(|error| RpcError::argument(format!("{field} {raw} {}", io_reason(&error))))?;
    if resolved == canonical_root || !resolved.starts_with(&canonical_root) {
        return Err(RpcError::argument(format!(
            "{field} resolves outside {RESULTS_DIR}/ through a link, got {raw}"
        )));
    }
    Ok(resolved)
}

/// `candidate` with its longest existing ancestor canonicalised, the rest appended.
///
/// A path a run is about to use usually does not exist yet (a result directory, a
/// strategy file that was not built). The components that *do* exist are where a
/// link or junction can live, so they are resolved by the filesystem and the missing
/// tail is appended unchanged. A link whose own target is missing is refused instead
/// of being treated as an ordinary absent entry, because writing through it would
/// create the target outside the confined directory.
fn resolve_existing_ancestor(candidate: &Path) -> io::Result<PathBuf> {
    let mut current = candidate.to_path_buf();
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if std::fs::symlink_metadata(&current).is_ok() {
            let mut resolved = std::fs::canonicalize(&current)?;
            for component in missing.iter().rev() {
                resolved.push(component);
            }
            return Ok(resolved);
        }
        let Some(name) = current.file_name().map(|name| name.to_os_string()) else {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        };
        if !current.pop() {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
        missing.push(name);
    }
}

/// Starts one optimizer run and returns its non-sensitive status.
fn start(args: StartArgs, context: &ToolContext, runs: &mut Runs) -> Result<Value, RpcError> {
    let config = validate_config(context, &args.config)?;
    let timeout_ms = checked_bound(
        "timeout_ms",
        args.timeout_ms.unwrap_or(DEFAULT_OPTIMIZER_TIMEOUT_MS),
        MIN_OPTIMIZER_TIMEOUT_MS,
        MAX_OPTIMIZER_TIMEOUT_MS,
    )?;
    let executable = context.executable();
    if !executable.is_file() {
        return Err(RpcError::tool_failed(
            "BINARY_MISSING",
            format!(
                "the release optimizer {} does not exist; run farukon_build with \
                 \"release\": true first",
                display_path(context.repo_root(), executable)
            ),
        ));
    }
    let argv = vec![
        "--config".to_owned(),
        config.path.to_string_lossy().into_owned(),
    ];
    let run = process::OwnedRun::spawn(
        executable,
        &argv,
        context.repo_root(),
        Duration::from_millis(timeout_ms),
    )
    .map_err(|error| RpcError::tool_failed("SPAWN_FAILED", error.to_string()))?;
    let started_at = run.started_at();
    let config_display = display_path(context.repo_root(), &config.path);
    let results_display: Vec<String> = config
        .results_dirs
        .iter()
        .map(|path| display_path(context.repo_root(), path))
        .collect();
    let id = runs.insert(config.path, config.results_dirs, timeout_ms, run)?;
    Ok(json!({
        "run_id": id,
        "config": config_display,
        "executable": display_path(context.repo_root(), executable),
        "args": ["--config", config_display],
        "started_at": started_at.to_rfc3339(),
        "timeout_ms": timeout_ms,
        "results_dirs": results_display,
        "running": true,
    }))
}

/// Stops one run within its bound.
async fn stop(args: StopArgs, runs: &mut Runs) -> Result<Value, RpcError> {
    let id = run_id(&args.run_id)?;
    let timeout_ms = checked_bound(
        "timeout_ms",
        args.timeout_ms.unwrap_or(DEFAULT_STOP_TIMEOUT_MS),
        MIN_STOP_TIMEOUT_MS,
        MAX_STOP_TIMEOUT_MS,
    )?;
    let mut entry = runs.remove(id).ok_or_else(|| RpcError::not_found(id))?;
    let report = entry.stop(Duration::from_millis(timeout_ms)).await;
    Ok(json!({
        "run_id": id,
        "stopped": true,
        "already_exited": report.already_exited,
        "exit_code": report.exit_code,
        "timed_out": report.timed_out,
        "stop_ms": report.stop_ms,
    }))
}

/// The state of one run, or of the tracked runs.
fn status(args: StatusArgs, context: &ToolContext, runs: &mut Runs) -> Result<Value, RpcError> {
    let Some(raw) = args.run_id.as_deref() else {
        let root = context.repo_root();
        let total = runs.entries.len();
        let mut listed = Vec::new();
        for entry in runs.entries.iter_mut().take(MAX_RUNS_LISTED) {
            let running = entry.run.running();
            listed.push(json!({
                "run_id": entry.id,
                "config": display_path(root, &entry.config),
                "running": running,
                "elapsed_ms": elapsed_ms(entry),
                "timed_out": entry.run.timed_out(),
                "exit_code": entry.run.exit_code(),
            }));
        }
        return Ok(json!({
            "count": listed.len(),
            "total": total,
            "truncated": total > listed.len(),
            "runs": listed,
        }));
    };
    let id = run_id(raw)?;
    let root = context.repo_root();
    let entry = runs.get_mut(id)?;
    let running = entry.run.running();
    let results_dirs: Vec<String> = entry
        .results_dirs
        .iter()
        .map(|path| display_path(root, path))
        .collect();
    Ok(json!({
        "run_id": entry.id,
        "config": display_path(root, &entry.config),
        "running": running,
        "started_at": entry.run.started_at().to_rfc3339(),
        "elapsed_ms": elapsed_ms(entry),
        "timeout_ms": entry.timeout_ms,
        "timed_out": entry.run.timed_out(),
        "exit_code": entry.run.exit_code(),
        "results_dirs": results_dirs,
    }))
}

/// How long one run has been running, or ran.
fn elapsed_ms(entry: &RunEntry) -> u64 {
    u64::try_from(entry.run.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// The result files of one run, or the bounded tail of one of them.
fn results(args: ResultsArgs, context: &ToolContext, runs: &mut Runs) -> Result<Value, RpcError> {
    let id = run_id(&args.run_id)?.to_owned();
    let limit = checked_limit(args.limit)?;
    let root = context.repo_root().to_path_buf();
    let results_root =
        std::fs::canonicalize(root.join(RESULTS_DIR)).unwrap_or_else(|_| root.join(RESULTS_DIR));
    let entry = runs.get_mut(&id)?;
    if let Some(file) = args.file.as_deref() {
        let relative = result_file_name(file)?;
        for directory in &entry.results_dirs {
            let Some(candidate) = canonical_result_file(&results_root, directory, &relative) else {
                continue;
            };
            let (text, truncated) = read_tail(&candidate, limit)?;
            let bytes = std::fs::metadata(&candidate)
                .map(|data| data.len())
                .unwrap_or(0);
            return Ok(json!({
                "run_id": id,
                "file": display_path(&root, &candidate),
                "bytes": bytes,
                "truncated": truncated,
                "count": text.lines().count(),
                "text": text,
            }));
        }
        return Err(RpcError::not_found_named("result file", file, &id));
    }
    let mut files = Vec::new();
    let mut total = 0usize;
    for directory in &entry.results_dirs {
        for path in listed_result_files(&results_root, directory) {
            total = total.saturating_add(1);
            if files.len() >= limit {
                continue;
            }
            let metadata = std::fs::metadata(&path).ok();
            files.push(json!({
                "path": display_path(&root, &path),
                "bytes": metadata.as_ref().map(|data| data.len()),
                "modified": metadata
                    .and_then(|data| data.modified().ok())
                    .map(|time| chrono::DateTime::<chrono::Utc>::from(time).to_rfc3339()),
            }));
        }
    }
    let results_dirs: Vec<String> = entry
        .results_dirs
        .iter()
        .map(|path| display_path(&root, path))
        .collect();
    Ok(json!({
        "run_id": id,
        "results_dirs": results_dirs,
        "count": files.len(),
        "total": total,
        "truncated": total > files.len(),
        "files": files,
    }))
}

/// The canonical path of one result file, resolved immediately before it is read.
///
/// The directory and the file are both canonicalised here — after the run validated
/// them and immediately before the open — so a link or junction created in between
/// cannot make the read follow it out of the authorized result directories. Anything
/// that resolves outside `results_root`, or is not a regular file, is `None`.
fn canonical_result_file(
    results_root: &Path,
    directory: &Path,
    relative: &Path,
) -> Option<PathBuf> {
    let directory = std::fs::canonicalize(directory).ok()?;
    if !directory.starts_with(results_root) {
        return None;
    }
    let candidate = std::fs::canonicalize(directory.join(relative)).ok()?;
    if !candidate.starts_with(results_root) || !candidate.is_file() {
        return None;
    }
    Some(candidate)
}

/// The regular files of one result directory, resolved immediately before listing.
///
/// A directory that is absent (the optimizer has not written it yet) lists nothing,
/// and an entry whose canonical path leaves `results_root` is dropped instead of
/// being followed.
fn listed_result_files(results_root: &Path, directory: &Path) -> Vec<PathBuf> {
    let Ok(directory) = std::fs::canonicalize(directory) else {
        return Vec::new();
    };
    if !directory.starts_with(results_root) {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(&directory) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let Ok(canonical) = std::fs::canonicalize(directory.join(entry.file_name())) else {
            continue;
        };
        if canonical.starts_with(results_root) && canonical.is_file() {
            files.push(canonical);
        }
    }
    files.sort();
    files
}

/// A result file name: relative, bounded, and free of any escape.
fn result_file_name(raw: &str) -> Result<PathBuf, RpcError> {
    if raw.is_empty() || raw.len() > MAX_PATH_BYTES {
        return Err(RpcError::argument(format!(
            "file must be 1-{MAX_PATH_BYTES} bytes"
        )));
    }
    if raw.chars().any(char::is_control) {
        return Err(RpcError::argument(
            "file must not contain control characters",
        ));
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return Err(RpcError::argument(
            "file must be relative to a result directory",
        ));
    }
    if path
        .components()
        .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir))
    {
        return Err(RpcError::argument(
            "file must not contain `..` or a root component",
        ));
    }
    Ok(normalize(path))
}

/// The bounded, redacted tail of one result file.
///
/// A result CSV can be large, so only the last [`process::MAX_OUTPUT_BYTES`] of it are
/// read: the head of a big CSV is the header, which is also its first
/// [`MAX_ITEM_LIMIT`] lines at most.
fn read_tail(path: &Path, limit: usize) -> Result<(String, bool), RpcError> {
    use std::io::{Read, Seek, SeekFrom};

    let mut file = std::fs::File::open(path).map_err(|error| {
        RpcError::tool_failed(
            "RESULTS_UNREADABLE",
            format!("{path:?} {}", io_reason(&error)),
        )
    })?;
    let length = file
        .metadata()
        .map(|data| data.len())
        .map_err(|error| RpcError::tool_failed("RESULTS_UNREADABLE", io_reason(&error)))?;
    let bound = process::MAX_OUTPUT_BYTES as u64;
    let start = length.saturating_sub(bound);
    if start > 0 {
        file.seek(SeekFrom::Start(start))
            .map_err(|error| RpcError::tool_failed("RESULTS_UNREADABLE", io_reason(&error)))?;
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(bound)
        .read_to_end(&mut bytes)
        .map_err(|error| RpcError::tool_failed("RESULTS_UNREADABLE", io_reason(&error)))?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let text = process::bounded_lines(&process::redact(&text), limit);
    Ok((text, start > 0))
}

/// The bounded, redacted output of one run.
fn logs(args: LogsArgs, runs: &mut Runs) -> Result<Value, RpcError> {
    let id = run_id(&args.run_id)?.to_owned();
    let limit = checked_limit(args.limit)?;
    let stream = args.stream.unwrap_or(LogStream::Both);
    let entry = runs.get_mut(&id)?;
    let (stdout, stderr) = entry.run.views(limit);
    let mut payload = json!({
        "run_id": id,
        "running": entry.run.running(),
        "timed_out": entry.run.timed_out(),
        "exit_code": entry.run.exit_code(),
        "limit": limit,
    });
    if matches!(stream, LogStream::Stdout | LogStream::Both) {
        payload["stdout"] = stdout.to_value();
    }
    if matches!(stream, LogStream::Stderr | LogStream::Both) {
        payload["stderr"] = stderr.to_value();
    }
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::StreamView;
    use std::path::PathBuf;

    /// A throwaway repository root with the directories a config needs.
    struct Fixture {
        root: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let unique = format!(
                "farukon-mcp-tools-{name}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|elapsed| elapsed.as_nanos())
                    .unwrap_or_default()
            );
            let root = std::env::temp_dir().join(unique);
            std::fs::create_dir_all(root.join(PORTFOLIO_DIR)).expect("portfolios");
            std::fs::create_dir_all(root.join(RESULTS_DIR)).expect("opt_results");
            std::fs::write(root.join("Cargo.toml"), "[workspace]\n").expect("manifest");
            Self { root }
        }

        fn context(&self) -> ToolContext {
            ToolContext::with_roots(
                &self.root,
                PathBuf::from("cargo"),
                self.root.join("target/release").join(OPTIMIZER_BINARY),
            )
        }

        fn write_config(&self, name: &str, body: &str) -> PathBuf {
            let path = self.root.join(PORTFOLIO_DIR).join(name);
            std::fs::write(&path, body).expect("config");
            path
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn config_body(mode: &str, exit_results_path: &str) -> String {
        config_body_with_strategy(mode, exit_results_path, "target/release/strategy_lib.dll")
    }

    /// The same config with an explicit `strategy_path`, for the path-confinement
    /// regressions.
    fn config_body_with_strategy(
        mode: &str,
        exit_results_path: &str,
        strategy_path: &str,
    ) -> String {
        format!(
            r#"{{
                "common": {{
                    "mode": "{mode}",
                    "initial_capital": 1000000.0,
                    "commission_plans_path": "commission_plans.json",
                    "instrument_info_path": "instruments_info.json",
                    "global_data_storage_mode": "arc"
                }},
                "portfolio": {{
                    "Strategy_1": {{
                        "threads": 1,
                        "strategy_name": "MA_cross_1",
                        "strategy_path": "{strategy_path}",
                        "exit_results_path": "{exit_results_path}",
                        "strategy_weight": 1,
                        "slippage": [0.005],
                        "data": {{ "data_path": "Tickers/FBS/RTS", "timeframe": "1min" }},
                        "symbols": ["RTS-9.24"],
                        "strategy_params": {{ "short_window": [5] }},
                        "pos_sizer_params": {{
                            "pos_sizer_name": "mpr",
                            "pos_sizer_params": {{}},
                            "pos_sizer_value": {{ "start": 0.5, "end": 0.5, "step": 1.0 }}
                        }},
                        "margin_params": {{ "min_margin": 0.5, "margin_call_type": "close_deal" }},
                        "optimizer_type": "GridSearch"
                    }}
                }}
            }}"#
        )
    }

    /// A unique path outside every fixture directory, removed by the caller.
    fn outside_directory(name: &str) -> PathBuf {
        let unique = format!(
            "farukon-mcp-outside-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or_default()
        );
        let directory = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&directory).expect("an outside directory");
        directory
    }

    /// Creates a directory symbolic link, or reports that this host forbids it.
    ///
    /// Windows allows a link only with `SeCreateSymbolicLinkPrivilege` (or developer
    /// mode). Where the link cannot be created the link-specific regression is skipped
    /// with a note instead of failing: the confinement rule itself is also covered by
    /// the lexical regressions, which always run.
    fn link_directory(original: &Path, link: &Path) -> bool {
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_dir(original, link);
        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(original, link);
        report_link(created)
    }

    /// Creates a file symbolic link, or reports that this host forbids it.
    fn link_file(original: &Path, link: &Path) -> bool {
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_file(original, link);
        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(original, link);
        report_link(created)
    }

    /// True when a link was created; false (with a note) when the host refused it.
    fn report_link(created: std::io::Result<()>) -> bool {
        match created {
            Ok(()) => true,
            Err(error) => {
                eprintln!("skip: this host does not permit a symbolic link: {error}");
                false
            }
        }
    }

    fn args(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            other => panic!("expected an object, got {other}"),
        }
    }

    #[test]
    fn every_tool_has_a_closed_schema() {
        let tools = descriptors();
        assert_eq!(tools.len(), TOOL_NAMES.len());
        assert_eq!(TOOL_NAMES.len(), 7);
        for (tool, name) in tools.iter().zip(TOOL_NAMES) {
            assert_eq!(tool["name"], name);
            assert_eq!(tool["inputSchema"]["additionalProperties"], false, "{name}");
            assert_eq!(tool["inputSchema"]["type"], "object", "{name}");
            assert!(
                tool["description"]
                    .as_str()
                    .is_some_and(|text| !text.is_empty())
            );
        }
    }

    #[test]
    fn the_crate_allowlist_is_closed() {
        assert_eq!(
            WorkspaceCrate::names(),
            vec!["Farukon_2", "farukon_core", "farukon_mcp", "strategy_lib"]
        );
        let error = parse_args::<CargoTestArgs>(
            "farukon_cargo_test",
            Some(&args(json!({"crate": "farukon_rt"}))),
        )
        .expect_err("unknown crate");
        assert!(
            error.message.contains("unknown variant"),
            "{}",
            error.message
        );
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let error = parse_args::<BuildArgs>(
            "farukon_build",
            Some(&args(json!({"release": true, "env": {"A": "B"}}))),
        )
        .expect_err("unknown field");
        assert!(error.message.contains("unknown field"), "{}", error.message);
    }

    /// The parse error of an argument object carrying an explicit `null`.
    fn null_error<T: for<'de> Deserialize<'de>>(tool: &str, arguments: Value) -> RpcError {
        parse_args::<T>(tool, Some(&args(arguments)))
            .err()
            .unwrap_or_else(|| panic!("{tool}: an explicit null must not be read as omission"))
    }

    #[test]
    fn an_explicit_null_is_refused_for_every_optional_field() {
        let errors = [
            null_error::<BuildArgs>("farukon_build", json!({"release": null})),
            null_error::<CargoTestArgs>(
                "farukon_cargo_test",
                json!({"crate": "farukon_core", "test": null}),
            ),
            null_error::<CargoTestArgs>(
                "farukon_cargo_test",
                json!({"crate": "farukon_core", "ignored": null}),
            ),
            null_error::<CargoTestArgs>(
                "farukon_cargo_test",
                json!({"crate": "farukon_core", "timeout_ms": null}),
            ),
            null_error::<StartArgs>(
                "farukon_start",
                json!({"config": "portfolios/run.json", "timeout_ms": null}),
            ),
            null_error::<StopArgs>(
                "farukon_stop",
                json!({"run_id": "run-0", "timeout_ms": null}),
            ),
            null_error::<StatusArgs>("farukon_status", json!({"run_id": null})),
            null_error::<ResultsArgs>("farukon_results", json!({"run_id": "run-0", "file": null})),
            null_error::<ResultsArgs>("farukon_results", json!({"run_id": "run-0", "limit": null})),
            null_error::<LogsArgs>("farukon_logs", json!({"run_id": "run-0", "limit": null})),
            null_error::<LogsArgs>("farukon_logs", json!({"run_id": "run-0", "stream": null})),
        ];
        for error in errors {
            assert_eq!(error.kind, "INVALID_PARAMS", "{}", error.message);
            assert!(
                error.message.contains("invalid type: null"),
                "{}",
                error.message
            );
        }
        // Omission is still omission and still takes the field's default.
        parse_args::<BuildArgs>("farukon_build", Some(&args(json!({})))).expect("omitted field");
        parse_args::<StatusArgs>("farukon_status", None).expect("no arguments at all");
    }

    #[tokio::test]
    async fn a_null_release_never_runs_the_default_build() {
        let fixture = Fixture::new("null-release");
        // A context with no Cargo at all: had `null` been read as omission, the
        // default dev build would have been attempted and failed with SPAWN_FAILED.
        let context = ToolContext::with_roots(
            &fixture.root,
            fixture.root.join("no-such-cargo"),
            fixture.root.join("target/release").join(OPTIMIZER_BINARY),
        );
        let mut runs = Runs::default();
        let error = call(
            "farukon_build",
            Some(&args(json!({"release": null}))),
            &context,
            &mut runs,
        )
        .await
        .expect_err("a null release");
        assert_eq!(error.kind, "INVALID_PARAMS", "{}", error.message);
    }

    #[tokio::test]
    async fn a_null_status_id_lists_nothing() {
        let fixture = Fixture::new("null-status");
        let mut runs = Runs::default();
        let error = call(
            "farukon_status",
            Some(&args(json!({"run_id": null}))),
            &fixture.context(),
            &mut runs,
        )
        .await
        .expect_err("a null run id");
        assert_eq!(error.kind, "INVALID_PARAMS", "{}", error.message);
    }

    #[tokio::test]
    async fn a_start_validation_error_never_echoes_a_secret_value() {
        let fixture = Fixture::new("start-secret");
        let secret = "synthetic-token-0123456789";
        let mut runs = Runs::default();
        let error = call(
            "farukon_start",
            Some(&args(
                json!({"config": format!("portfolios/password={secret}.json")}),
            )),
            &fixture.context(),
            &mut runs,
        )
        .await
        .expect_err("a config that does not exist");
        assert_eq!(error.kind, "INVALID_PARAMS", "{}", error.message);
        assert!(!error.message.contains(secret), "{}", error.message);
        assert!(
            error.message.contains(process::REDACTED),
            "{}",
            error.message
        );
    }

    #[tokio::test]
    async fn a_start_argument_error_never_echoes_a_secret_field_name() {
        let fixture = Fixture::new("start-secret-field");
        let secret = "synthetic-token-0123456789";
        let mut arguments = Map::new();
        arguments.insert("config".to_owned(), json!("portfolios/run.json"));
        arguments.insert(format!("api_key={secret}"), json!(1));
        let mut runs = Runs::default();
        let error = call(
            "farukon_start",
            Some(&arguments),
            &fixture.context(),
            &mut runs,
        )
        .await
        .expect_err("an unknown field");
        assert_eq!(error.kind, "INVALID_PARAMS", "{}", error.message);
        assert!(error.message.contains("unknown field"), "{}", error.message);
        assert!(!error.message.contains(secret), "{}", error.message);
        assert!(
            error.message.contains(process::REDACTED),
            "{}",
            error.message
        );
    }

    #[test]
    fn a_cargo_timeout_outside_the_bound_is_refused() {
        let fixture = Fixture::new("cargo-timeout");
        for value in [0, 999, 600_001] {
            let parsed: CargoTestArgs = parse_args(
                "farukon_cargo_test",
                Some(&args(json!({"crate": "farukon_core", "timeout_ms": value}))),
            )
            .expect("shape");
            let error = parsed
                .validate(&fixture.context())
                .expect_err("range violation");
            assert!(error.message.contains("timeout_ms"), "{}", error.message);
        }
    }

    #[test]
    fn negative_fractional_and_overflowing_numbers_are_refused_before_conversion() {
        for value in [json!(-1), json!(-1_000), json!(1.5), json!(0.9)] {
            let error = parse_args::<CargoTestArgs>(
                "farukon_cargo_test",
                Some(&args(json!({"crate": "farukon_core", "timeout_ms": value}))),
            )
            .expect_err("an impossible number");
            assert_eq!(error.kind, "INVALID_PARAMS", "{value}");
        }
        // An integer one past `u64::MAX` cannot be carried at all, so it is refused
        // before any conversion could wrap it.
        let overflowing: Map<String, Value> = serde_json::from_str(
            r#"{"crate": "farukon_core", "timeout_ms": 18446744073709551616}"#,
        )
        .expect("a rejected literal");
        let error = parse_args::<CargoTestArgs>("farukon_cargo_test", Some(&overflowing))
            .expect_err("an overflowing number");
        assert_eq!(error.kind, "INVALID_PARAMS");
    }

    #[test]
    fn an_optimizer_timeout_outside_the_bound_is_refused() {
        for value in [0, 999, 3_600_001] {
            let error = checked_bound(
                "timeout_ms",
                value,
                MIN_OPTIMIZER_TIMEOUT_MS,
                MAX_OPTIMIZER_TIMEOUT_MS,
            )
            .expect_err("range violation");
            assert!(error.message.contains("timeout_ms"), "{}", error.message);
        }
        assert_eq!(
            checked_bound(
                "timeout_ms",
                MIN_OPTIMIZER_TIMEOUT_MS,
                MIN_OPTIMIZER_TIMEOUT_MS,
                MAX_OPTIMIZER_TIMEOUT_MS
            )
            .expect("the smallest bound"),
            MIN_OPTIMIZER_TIMEOUT_MS
        );
    }

    #[test]
    fn a_stop_timeout_of_zero_is_refused() {
        let error = checked_bound("timeout_ms", 0, MIN_STOP_TIMEOUT_MS, MAX_STOP_TIMEOUT_MS)
            .expect_err("zero");
        assert!(error.message.contains("between 1 and"), "{}", error.message);
    }

    #[test]
    fn a_limit_of_zero_or_beyond_the_bound_is_refused() {
        for value in [Some(0), Some(401), Some(u64::MAX)] {
            let error = checked_limit(value).expect_err("range violation");
            assert!(error.message.contains("limit"), "{}", error.message);
        }
        assert_eq!(checked_limit(None).expect("the default"), 100);
        assert_eq!(
            checked_limit(Some(MAX_ITEM_LIMIT)).expect("the maximum"),
            400
        );
    }

    #[test]
    fn test_ids_must_be_known_targets() {
        let fixture = Fixture::new("test-ids");
        let context = fixture.context();
        std::fs::create_dir_all(fixture.root.join("farukon_core/tests")).expect("tests");
        std::fs::write(
            fixture.root.join("farukon_core/tests/fixture_target.rs"),
            "",
        )
        .expect("target");
        assert!(known_integration_test(&context, WorkspaceCrate::Core, "fixture_target").is_ok());
        assert!(
            known_integration_test(&context, WorkspaceCrate::Core, "nonexistent_target").is_err()
        );
        let error = known_integration_test(&context, WorkspaceCrate::Core, "../escape")
            .expect_err("charset");
        assert!(error.message.contains("characters"), "{}", error.message);
    }

    #[test]
    fn paths_outside_the_repository_are_refused() {
        let fixture = Fixture::new("paths");
        let context = fixture.context();
        let outside = if cfg!(windows) { "C:\\Windows" } else { "/" };
        let error = canonical_inside(context.repo_root(), "config", outside)
            .expect_err("outside the repository");
        assert!(
            error.message.contains("inside the repository"),
            "{}",
            error.message
        );
        let escaping = lexical_inside(context.repo_root(), "file", "../../etc/passwd")
            .expect_err("lexical escape");
        assert!(
            escaping.message.contains("inside the repository"),
            "{}",
            escaping.message
        );
    }

    #[test]
    fn a_valid_config_is_accepted() {
        let fixture = Fixture::new("valid-config");
        fixture.write_config(
            "run.json",
            &config_body(OPTIMIZER_MODE, "opt_results/run_1"),
        );
        let config = validate_config(&fixture.context(), "portfolios/run.json").expect("valid");
        assert_eq!(config.results_dirs.len(), 1);
        assert!(config.results_dirs[0].ends_with("opt_results/run_1"));
    }

    #[test]
    fn a_config_outside_the_portfolio_directory_is_refused() {
        let fixture = Fixture::new("config-location");
        std::fs::write(
            fixture.root.join("outside.json"),
            config_body(OPTIMIZER_MODE, "opt_results/x"),
        )
        .expect("config");
        let error = validate_config(&fixture.context(), "outside.json").expect_err("location");
        assert!(
            error.message.contains("directly under portfolios/"),
            "{}",
            error.message
        );
        let error =
            validate_config(&fixture.context(), "portfolios/missing.json").expect_err("missing");
        assert!(
            error.message.contains("does not exist"),
            "{}",
            error.message
        );
    }

    #[test]
    fn a_config_that_does_not_run_in_optimize_mode_is_refused() {
        let fixture = Fixture::new("config-mode");
        fixture.write_config("visual.json", &config_body("Visual", "opt_results/x"));
        let error =
            validate_config(&fixture.context(), "portfolios/visual.json").expect_err("mode");
        assert!(error.message.contains("Optimize"), "{}", error.message);
    }

    #[test]
    fn a_result_path_outside_opt_results_is_refused() {
        let fixture = Fixture::new("config-results");
        fixture.write_config(
            "escape.json",
            &config_body(OPTIMIZER_MODE, "elsewhere/results"),
        );
        let error =
            validate_config(&fixture.context(), "portfolios/escape.json").expect_err("results");
        assert!(
            error.message.contains("below opt_results/"),
            "{}",
            error.message
        );
        let error =
            confine_result_path(&fixture.context(), "exit_results_path", "opt_results/../..")
                .expect_err("lexical escape");
        assert!(error.message.contains("opt_results/"), "{}", error.message);
    }

    #[test]
    fn an_oversized_config_is_refused() {
        let fixture = Fixture::new("config-size");
        let oversized = format!(
            "{}{}",
            config_body(OPTIMIZER_MODE, "opt_results/x"),
            " ".repeat(MAX_CONFIG_BYTES as usize)
        );
        fixture.write_config("big.json", &oversized);
        let error = validate_config(&fixture.context(), "portfolios/big.json").expect_err("size");
        assert!(
            error.message.contains("at most 1048576 bytes"),
            "{}",
            error.message
        );
    }

    #[test]
    fn run_ids_are_bounded_ascii() {
        assert!(run_id("run-0").is_ok());
        assert!(run_id("printable-nulls").is_ok());
        assert!(run_id("").is_err());
        assert!(run_id("run 0").is_err());
        assert!(run_id(&"a".repeat(MAX_ID_BYTES + 1)).is_err());
    }

    #[test]
    fn unknown_runs_are_not_found() {
        let mut runs = Runs::default();
        let error = match runs.get_mut("run-1") {
            Ok(_) => panic!("an absent run must not resolve"),
            Err(error) => error,
        };
        assert_eq!(error.code, crate::jsonrpc::NOT_FOUND);
        assert_eq!(error.kind, "NOT_FOUND");
        assert!(runs.remove("run-1").is_none());
    }

    #[test]
    fn result_file_names_cannot_escape() {
        assert!(result_file_name("optimization_results.csv").is_ok());
        assert!(result_file_name("nested/stats.csv").is_ok());
        for refusing in [
            "../escape.csv",
            "..",
            "",
            "C:\\Windows\\x.csv",
            "/etc/passwd",
        ] {
            assert!(result_file_name(refusing).is_err(), "{refusing}");
        }
    }

    #[test]
    fn a_result_tail_is_line_bounded_and_redacted() {
        let fixture = Fixture::new("result-tail");
        let path = fixture.root.join(RESULTS_DIR).join("run_1");
        std::fs::create_dir_all(&path).expect("results directory");
        let body = (0..50)
            .map(|index| format!("row{index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let file = path.join("optimization_results.csv");
        std::fs::write(&file, body).expect("results file");
        let (text, truncated) = read_tail(&file, 5).expect("tail");
        assert!(!truncated, "a small file is read whole");
        assert_eq!(text.lines().count(), 5);
        assert!(text.ends_with("row49"), "{text}");
    }

    #[test]
    fn a_stream_view_is_reported_with_its_bounds() {
        let view = StreamView {
            text: "one\ntwo".to_owned(),
            total_bytes: 7,
            truncated: false,
        };
        let payload = view.to_value();
        assert_eq!(payload["text"], "one\ntwo");
        assert_eq!(payload["truncated"], false);
        assert_eq!(payload["total_bytes"], 7);
    }

    #[tokio::test]
    async fn an_unknown_tool_is_a_typed_error() {
        let fixture = Fixture::new("unknown-tool");
        let mut runs = Runs::default();
        let error = call("farukon_order", None, &fixture.context(), &mut runs)
            .await
            .expect_err("unknown tool");
        assert_eq!(error.kind, "UNKNOWN_TOOL");
    }

    #[tokio::test]
    async fn a_start_without_the_release_binary_names_the_build_tool() {
        let fixture = Fixture::new("binary-missing");
        fixture.write_config(
            "run.json",
            &config_body(OPTIMIZER_MODE, "opt_results/run_1"),
        );
        let mut runs = Runs::default();
        let error = call(
            "farukon_start",
            Some(&args(json!({"config": "portfolios/run.json"}))),
            &fixture.context(),
            &mut runs,
        )
        .await
        .expect_err("no binary");
        assert_eq!(error.kind, "BINARY_MISSING");
        assert!(error.message.contains("farukon_build"), "{}", error.message);
        assert!(runs.take_all().is_empty());
    }

    #[tokio::test]
    async fn status_without_an_id_lists_an_empty_registry() {
        let fixture = Fixture::new("status-empty");
        let mut runs = Runs::default();
        let result = call("farukon_status", None, &fixture.context(), &mut runs)
            .await
            .expect("status");
        let payload = &result["structuredContent"];
        assert_eq!(payload["count"], 0);
        assert_eq!(payload["truncated"], false);
        assert!(payload["runs"].as_array().is_some_and(Vec::is_empty));
    }

    #[tokio::test]
    async fn stopping_an_unknown_run_is_not_found() {
        let fixture = Fixture::new("stop-unknown");
        let mut runs = Runs::default();
        let error = call(
            "farukon_stop",
            Some(&args(json!({"run_id": "run-0"}))),
            &fixture.context(),
            &mut runs,
        )
        .await
        .expect_err("unknown run");
        assert_eq!(error.code, crate::jsonrpc::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_limit_of_zero_is_refused_by_the_logs_tool() {
        let fixture = Fixture::new("logs-limit");
        let mut runs = Runs::default();
        let error = call(
            "farukon_logs",
            Some(&args(json!({"run_id": "run-0", "limit": 0}))),
            &fixture.context(),
            &mut runs,
        )
        .await
        .expect_err("zero limit");
        assert_eq!(error.kind, "INVALID_PARAMS");
        assert!(error.message.contains("limit"), "{}", error.message);
    }

    /// Review finding 4: redaction is centralized, so **every** tool's error is
    /// scrubbed — not only `farukon_start`'s.
    #[tokio::test]
    async fn an_argument_error_of_any_tool_never_echoes_a_secret_value() {
        let fixture = Fixture::new("any-secret");
        let secret = "synthetic-token-0123456789";
        let mut runs = Runs::default();
        let context = fixture.context();
        let cases = [
            ("farukon_build", "api_key"),
            ("farukon_cargo_test", "password"),
            ("farukon_start", "secret"),
            ("farukon_stop", "token"),
            ("farukon_status", "apikey"),
            ("farukon_results", "private_key"),
            ("farukon_logs", "passwd"),
        ];
        for (tool, sign) in cases {
            let mut arguments = Map::new();
            match tool {
                "farukon_build" => {}
                "farukon_cargo_test" => {
                    arguments.insert("crate".to_owned(), json!("farukon_core"));
                }
                "farukon_start" => {
                    arguments.insert("config".to_owned(), json!("portfolios/run.json"));
                }
                _ => {
                    arguments.insert("run_id".to_owned(), json!("run-0"));
                }
            }
            arguments.insert(format!("{sign}={secret}"), json!(1));
            let error = call(tool, Some(&arguments), &context, &mut runs)
                .await
                .expect_err("an unknown field");
            assert_eq!(error.kind, "INVALID_PARAMS", "{tool}: {}", error.message);
            assert!(
                error.message.contains("unknown field"),
                "the readable part stays: {}",
                error.message
            );
            assert!(
                !error.message.contains(secret),
                "{tool} leaked the value: {}",
                error.message
            );
            assert!(
                error.message.contains(process::REDACTED),
                "{tool} carries no redaction mark: {}",
                error.message
            );
        }
    }

    /// Review finding 6: a referenced config path is resolved through the filesystem,
    /// so a link that leaves the repository is refused before anything is started.
    #[test]
    fn a_config_path_through_a_link_outside_the_repository_is_refused() {
        let fixture = Fixture::new("config-link");
        let outside = outside_directory("config-link");
        std::fs::write(outside.join("strategy.dll"), "").expect("an outside file");
        let link = fixture.root.join("linked");
        if link_directory(&outside, &link) {
            fixture.write_config(
                "strategy-link.json",
                &config_body_with_strategy(
                    OPTIMIZER_MODE,
                    "opt_results/run_1",
                    "linked/strategy.dll",
                ),
            );
            let error = validate_config(&fixture.context(), "portfolios/strategy-link.json")
                .expect_err("a strategy path outside the repository");
            assert!(
                error.message.contains("inside the repository"),
                "{}",
                error.message
            );

            // A result directory that is only lexically below `opt_results/`.
            let results_link = fixture.root.join(RESULTS_DIR).join("linked");
            if link_directory(&outside, &results_link) {
                fixture.write_config(
                    "results-link.json",
                    &config_body(OPTIMIZER_MODE, "opt_results/linked/results"),
                );
                let error = validate_config(&fixture.context(), "portfolios/results-link.json")
                    .expect_err("a result directory outside opt_results/");
                assert!(
                    error.message.contains("through a link"),
                    "{}",
                    error.message
                );
            }
        }
        let _ = std::fs::remove_dir_all(&outside);
    }

    /// Review finding 7: a result file or directory is canonicalised immediately
    /// before it is read, so a link out of `opt_results/` is never followed.
    #[test]
    fn a_result_path_that_resolves_outside_opt_results_is_never_read() {
        let fixture = Fixture::new("result-link");
        let root = fixture.root.clone();
        let results_root =
            std::fs::canonicalize(root.join(RESULTS_DIR)).expect("the result root of the fixture");
        let directory = root.join(RESULTS_DIR).join("run_1");
        std::fs::create_dir_all(&directory).expect("a result directory");
        std::fs::write(directory.join("optimization_results.csv"), "row\n").expect("a result file");
        // An ordinary result file is read and listed.
        assert!(
            canonical_result_file(
                &results_root,
                &directory,
                Path::new("optimization_results.csv")
            )
            .is_some()
        );
        assert_eq!(listed_result_files(&results_root, &directory).len(), 1);

        let outside = outside_directory("result-link");
        let secret_file = outside.join("secret.csv");
        std::fs::write(&secret_file, "secret row\n").expect("an outside file");
        let leak = directory.join("leak.csv");
        if link_file(&secret_file, &leak) {
            assert!(
                canonical_result_file(&results_root, &directory, Path::new("leak.csv")).is_none(),
                "a result file that resolves outside opt_results/ must not be opened"
            );
            // The listing skips it instead of following it, and keeps the real one.
            let listed = listed_result_files(&results_root, &directory);
            assert_eq!(listed.len(), 1, "{listed:?}");
            assert!(
                !listed.iter().any(|path| path.ends_with("leak.csv")),
                "{listed:?}"
            );
        }
        // A result **directory** that is a link out of `opt_results/` lists nothing.
        let directory_link = root.join(RESULTS_DIR).join("run_link");
        if link_directory(&outside, &directory_link) {
            assert!(
                listed_result_files(&results_root, &directory_link).is_empty(),
                "a result directory that resolves outside opt_results/ must list nothing"
            );
        }
        let _ = std::fs::remove_dir_all(&outside);
    }
}
