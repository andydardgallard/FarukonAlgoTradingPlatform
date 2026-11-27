//! The local Farukon MCP server binary: newline-delimited JSON-RPC 2.0 over stdio.
//!
//! Five methods only — `initialize`, `notifications/initialized`, `ping`,
//! `tools/list` and `tools/call` — and, behind `tools/call`, the seven validated
//! tools of [`tools`]. Nothing else is dispatchable.
//!
//! * stdout carries JSON-RPC frames and nothing else; diagnostics go to stderr, so a
//!   Cargo line printed by accident can never corrupt the protocol stream.
//! * stdin is one bounded UTF-8 JSON object per line ([`jsonrpc`]); there is no
//!   `Content-Length` framing and no batch form.
//! * every optimizer process started through `farukon_start` is owned by this process
//!   and is stopped when stdin reaches EOF (the client closed the pipe), when the
//!   process is interrupted, or when this server disappears without either.

mod jsonrpc;
mod process;
mod tools;

use std::process::ExitCode;

use jsonrpc::{LineReader, MAX_MESSAGE_BYTES, ReadError, Request, RpcError};
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, Stdout};

use crate::tools::{Runs, SHUTDOWN_TIMEOUT, ToolContext};

/// The MCP methods this server implements.
const METHODS: [&str; 5] = [
    "initialize",
    "notifications/initialized",
    "ping",
    "tools/list",
    "tools/call",
];

#[tokio::main]
async fn main() -> ExitCode {
    let context = match ToolContext::new() {
        Ok(context) => context,
        Err(error) => {
            eprintln!("farukon_mcp: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut server = Server {
        context,
        runs: Runs::default(),
    };
    match server.serve().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("farukon_mcp: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The stdio server: one context, one registry of tracked runs.
struct Server {
    context: ToolContext,
    runs: Runs,
}

impl Server {
    /// Reads requests until stdin ends or the process is interrupted.
    async fn serve(&mut self) -> anyhow::Result<()> {
        let mut reader = LineReader::new(tokio::io::stdin(), MAX_MESSAGE_BYTES);
        let mut stdout = tokio::io::stdout();
        let interrupted = async {
            let _ = tokio::signal::ctrl_c().await;
        };
        tokio::pin!(interrupted);
        loop {
            let line = tokio::select! {
                line = reader.next_line() => line,
                () = &mut interrupted => {
                    eprintln!("farukon_mcp: interrupt received, stopping runs");
                    break;
                }
            };
            match line {
                Ok(None) => break,
                Ok(Some(line)) => {
                    if let Some(frame) = self.handle(&line).await {
                        write_frame(&mut stdout, &frame).await?;
                    }
                }
                Err(ReadError::TooLong) => {
                    let error = RpcError::new(
                        jsonrpc::INVALID_REQUEST,
                        "MESSAGE_TOO_LONG",
                        format!("a message may be at most {MAX_MESSAGE_BYTES} bytes"),
                    );
                    write_frame(
                        &mut stdout,
                        &redacted_frame(jsonrpc::failure(&Value::Null, &error)),
                    )
                    .await?;
                }
                Err(ReadError::NotUtf8) => {
                    let error = RpcError::new(
                        jsonrpc::PARSE_ERROR,
                        "PARSE_ERROR",
                        "the message is not valid UTF-8",
                    );
                    write_frame(
                        &mut stdout,
                        &redacted_frame(jsonrpc::failure(&Value::Null, &error)),
                    )
                    .await?;
                }
                Err(ReadError::Io(error)) => return Err(error.into()),
            }
        }
        self.stop_all().await;
        Ok(())
    }

    /// Answers one line, or `None` when it needs no frame.
    async fn handle(&mut self, line: &str) -> Option<Value> {
        if line.trim().is_empty() {
            return None;
        }
        let request = match jsonrpc::parse(line) {
            Ok(request) => request,
            Err(error) => {
                return Some(redacted_frame(jsonrpc::failure(&Value::Null, &error)));
            }
        };
        if request.is_notification() {
            // Per JSON-RPC a notification is never answered; the only one this
            // server defines is `notifications/initialized`, which needs no state.
            return None;
        }
        let id = request.id.clone().unwrap_or(Value::Null);
        match self.dispatch(&request).await {
            Ok(result) => Some(redacted_frame(jsonrpc::success(&id, result))),
            Err(error) => Some(redacted_frame(jsonrpc::failure(&id, &error))),
        }
    }

    /// Routes one request to its method.
    async fn dispatch(&mut self, request: &Request) -> Result<Value, RpcError> {
        match request.method.as_str() {
            "initialize" => initialize(request),
            "notifications/initialized" => Ok(json!({})),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(tools::list()),
            "tools/call" => self.call_tool(request).await,
            other => Err(RpcError::new(
                jsonrpc::METHOD_NOT_FOUND,
                "METHOD_NOT_FOUND",
                format!(
                    "unknown method {}; this server implements {}",
                    jsonrpc::truncated(other, 64),
                    METHODS.join(", ")
                ),
            )),
        }
    }

    /// The `tools/call` method: `{name, arguments?}`.
    async fn call_tool(&mut self, request: &Request) -> Result<Value, RpcError> {
        let params = request.arguments()?.ok_or_else(|| {
            RpcError::invalid_params("tools/call requires the parameters {name, arguments}")
        })?;
        for key in params.keys() {
            if !matches!(key.as_str(), "name" | "arguments" | "_meta") {
                return Err(RpcError::invalid_params(format!(
                    "unknown tools/call parameter {key:?}"
                )));
            }
        }
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::invalid_params("tools/call requires a string `name`"))?;
        let arguments = match params.get("arguments") {
            // An omitted `arguments` is the same as `{}`: the tool's defaults apply.
            None => None,
            Some(Value::Object(map)) => Some(map),
            // A written-down `null` is a value of the wrong type, not omission, and it
            // is refused here — before any tool runs — so `{"arguments": null}` can
            // never start a build or an optimizer run.
            Some(Value::Null) => {
                return Err(RpcError::invalid_params(
                    "tools/call `arguments` must be a JSON object; omit it for a tool that takes \
                     no arguments",
                ));
            }
            Some(_) => {
                return Err(RpcError::invalid_params(
                    "tools/call `arguments` must be a JSON object",
                ));
            }
        };
        tools::call(name, arguments, &self.context, &mut self.runs).await
    }

    /// Closes every run this process started.
    async fn stop_all(&mut self) {
        let mut running = self.runs.take_all();
        if running.is_empty() {
            return;
        }
        eprintln!("farukon_mcp: stopping {} run(s)", running.len());
        for entry in &mut running {
            let report = entry.stop(SHUTDOWN_TIMEOUT).await;
            if report.exit_code.is_none() && !report.timed_out {
                eprintln!(
                    "farukon_mcp: run {} was stopped without an exit code",
                    entry.id()
                );
            }
        }
    }
}

/// The `initialize` handshake: version negotiation and the tool capability.
///
/// Version negotiation follows the MCP lifecycle rule: a requested
/// `protocolVersion` this server supports is echoed back unchanged, a request without
/// one is answered with [`jsonrpc::PROTOCOL_VERSION`] (the newest supported version),
/// and an unsupported version is refused with `invalid_params`. Unknown parameters
/// stay strict.
fn initialize(request: &Request) -> Result<Value, RpcError> {
    let mut negotiated = jsonrpc::PROTOCOL_VERSION;
    if let Some(params) = request.arguments()? {
        for key in params.keys() {
            if !matches!(
                key.as_str(),
                "protocolVersion" | "capabilities" | "clientInfo" | "_meta"
            ) {
                return Err(RpcError::invalid_params(format!(
                    "unknown initialize parameter {key:?}"
                )));
            }
        }
        if let Some(version) = params.get("protocolVersion") {
            let version = version
                .as_str()
                .ok_or_else(|| RpcError::invalid_params("protocolVersion must be a string"))?;
            if !jsonrpc::SUPPORTED_PROTOCOL_VERSIONS.contains(&version) {
                return Err(RpcError::invalid_params(format!(
                    "unsupported protocol version {:?}; supported: {}",
                    jsonrpc::truncated(version, 32),
                    jsonrpc::SUPPORTED_PROTOCOL_VERSIONS.join(", ")
                )));
            }
            negotiated = version;
        }
    }
    Ok(json!({
        "protocolVersion": negotiated,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": {
            "name": "farukon-mcp",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "instructions": "Local Farukon optimizer surface: a bounded Cargo build and \
                         test runner, plus start, stop, status, results and log access \
                         for the release optimizer binary of this repository. Every \
                         process is owned and bounded, every path stays inside the \
                         repository, and no secret is ever returned.",
    }))
}

/// Writes one frame and flushes it immediately.
async fn write_frame(stdout: &mut Stdout, frame: &Value) -> anyhow::Result<()> {
    let mut line = serde_json::to_string(frame)?;
    line.push('\n');
    stdout.write_all(line.as_bytes()).await?;
    stdout.flush().await?;
    Ok(())
}

/// Redacts every string an outbound frame carries, keeping the protocol identity.
///
/// A success payload can echo caller input (a config path with a `password=…`
/// segment, a captured log line) and an envelope error is built before any tool
/// runs, so redaction happens once here, over the whole frame: every string value is
/// scrubbed by [`process::redact`], while the top-level `id` is restored unchanged so
/// JSON-RPC correlation survives. The structure itself is never altered.
fn redacted_frame(mut frame: Value) -> Value {
    let id = frame.get("id").cloned().unwrap_or(Value::Null);
    redact_strings(&mut frame);
    if let Some(object) = frame.as_object_mut() {
        object.insert("id".to_owned(), id);
    }
    frame
}

/// Applies [`process::redact`] to every string nested in `value`.
fn redact_strings(value: &mut Value) {
    match value {
        Value::String(text) => *text = process::redact(text),
        Value::Array(items) => items.iter_mut().for_each(redact_strings),
        Value::Object(map) => map.values_mut().for_each(redact_strings),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> Server {
        Server {
            context: ToolContext::new().expect("the repository root"),
            runs: Runs::default(),
        }
    }

    fn request(line: &str) -> Request {
        jsonrpc::parse(line).expect("a valid request")
    }

    #[tokio::test]
    async fn initialize_echoes_a_supported_version() {
        let result = initialize(&request(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
        ))
        .expect("negotiated");
        assert_eq!(result["protocolVersion"], "2025-06-18");
        assert_eq!(result["capabilities"]["tools"]["listChanged"], false);
        assert_eq!(result["serverInfo"]["name"], "farukon-mcp");
    }

    #[tokio::test]
    async fn initialize_refuses_an_unsupported_version() {
        let error = initialize(&request(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}"#,
        ))
        .expect_err("unsupported");
        assert_eq!(error.kind, "INVALID_PARAMS");
        assert!(
            error.message.contains("unsupported protocol version"),
            "{}",
            error.message
        );
    }

    #[tokio::test]
    async fn initialize_refuses_unknown_parameters() {
        let error = initialize(&request(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"root":"C:\\"}}"#,
        ))
        .expect_err("unknown parameter");
        assert_eq!(error.kind, "INVALID_PARAMS");
    }

    #[tokio::test]
    async fn tools_list_publishes_exactly_the_seven_optimizer_tools() {
        let mut server = server();
        let frame = server
            .handle(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
            .await
            .expect("a frame");
        let names: Vec<&str> = frame["result"]["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "farukon_build",
                "farukon_cargo_test",
                "farukon_start",
                "farukon_stop",
                "farukon_status",
                "farukon_results",
                "farukon_logs",
            ]
        );
        for absent in [
            "farukon_rt",
            "farukon_web",
            "farukon_connector_state",
            "farukon_portfolio_snapshot",
            "farukon_message_log",
            "farukon_web_health",
        ] {
            assert!(!names.contains(&absent), "{absent} must not be published");
        }
    }

    #[tokio::test]
    async fn an_unknown_method_is_a_typed_error() {
        let mut server = server();
        let frame = server
            .handle(r#"{"jsonrpc":"2.0","id":3,"method":"resources/list"}"#)
            .await
            .expect("a frame");
        assert_eq!(frame["error"]["code"], jsonrpc::METHOD_NOT_FOUND);
        assert_eq!(frame["error"]["data"]["code"], "METHOD_NOT_FOUND");
    }

    #[tokio::test]
    async fn a_notification_is_never_answered() {
        let mut server = server();
        assert!(
            server
                .handle(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn tools_call_refuses_unknown_parameters() {
        let mut server = server();
        let frame = server
            .handle(
                r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"farukon_status","arguments":{},"shell":"dir"}}"#,
            )
            .await
            .expect("a frame");
        assert_eq!(frame["error"]["data"]["code"], "INVALID_PARAMS");
    }

    /// Review finding 4 (envelope half): errors built before a tool runs — an unknown
    /// `tools/call` parameter or `initialize` parameter — are redacted too, so a secret
    /// echoed in a parameter name cannot come back, while the id and code stay intact.
    #[tokio::test]
    async fn an_envelope_error_never_echoes_a_secret_value() {
        let mut server = server();
        let secret = "synthetic-token-0123456789";
        let lines = [
            format!(
                r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"farukon_status","arguments":{{}},"api_key={secret}":true}}}}"#
            ),
            format!(
                r#"{{"jsonrpc":"2.0","id":8,"method":"initialize","params":{{"api_key={secret}":"x"}}}}"#
            ),
        ];
        for (offset, line) in lines.iter().enumerate() {
            let frame = server.handle(line).await.expect("a frame");
            let expected_id = json!(offset + 7);
            assert_eq!(frame["id"], expected_id, "the id is preserved: {frame}");
            assert_eq!(frame["error"]["data"]["code"], "INVALID_PARAMS", "{frame}");
            let message = frame["error"]["message"].as_str().expect("a message");
            assert!(!message.contains(secret), "leaked: {message}");
            assert!(message.contains(process::REDACTED), "{message}");
        }
    }

    /// Review finding 4 (success half): a successful payload can echo a caller path,
    /// so both `structuredContent` and the serialized `text` copy of a valid
    /// secret-bearing path are redacted, and neither the id nor the structure changes.
    #[test]
    fn a_success_frame_redacts_a_secret_bearing_path_and_keeps_the_id() {
        let secret = "synthetic-token-0123456789";
        let id = json!("request-1");
        let path = format!("portfolios/password={secret}.json");
        let frame = redacted_frame(jsonrpc::success(
            &id,
            json!({
                "content": [{ "type": "text", "text": format!("config: {path}") }],
                "structuredContent": { "config": path, "run_id": "run-0", "count": 1 },
                "isError": false,
            }),
        ));
        assert_eq!(frame["id"], id, "the protocol id is preserved: {frame}");
        assert_eq!(frame["result"]["structuredContent"]["run_id"], "run-0");
        assert_eq!(frame["result"]["structuredContent"]["count"], 1);
        let text = frame["result"]["content"][0]["text"]
            .as_str()
            .expect("the text copy");
        assert!(!text.contains(secret), "text leaked: {text}");
        assert!(text.contains(process::REDACTED), "{text}");
        let config = frame["result"]["structuredContent"]["config"]
            .as_str()
            .expect("the structured copy");
        assert!(
            !config.contains(secret),
            "structuredContent leaked: {config}"
        );
        assert!(config.contains(process::REDACTED), "{config}");
        assert!(!frame.to_string().contains(secret), "{frame}");
    }

    /// Review finding 3: `arguments: null` is a value of the wrong type, not
    /// omission, and is refused for every tool before anything can run.
    #[tokio::test]
    async fn explicit_null_arguments_are_refused_for_every_tool() {
        let mut server = server();
        for tool in crate::tools::TOOL_NAMES {
            let frame = server
                .handle(&format!(
                    r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{tool}","arguments":null}}}}"#
                ))
                .await
                .expect("a frame");
            assert_eq!(
                frame["error"]["data"]["code"], "INVALID_PARAMS",
                "{tool}: {frame}"
            );
            assert!(
                frame["error"]["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("arguments")),
                "{tool} names the refused parameter: {frame}"
            );
        }
    }

    /// The no-subprocess proof: with a Cargo and an optimizer binary that do not
    /// exist, a null-argument call is still answered before a spawn is attempted, and
    /// an omitted `arguments` object still reaches the tool's own defaults.
    #[tokio::test]
    async fn a_null_arguments_call_never_reaches_a_spawn() {
        let mut server = Server {
            context: ToolContext::with_roots(
                std::env::temp_dir(),
                "no-such-cargo-for-null-arguments",
                "no-such-optimizer-for-null-arguments",
            ),
            runs: Runs::default(),
        };
        for tool in ["farukon_build", "farukon_cargo_test", "farukon_start"] {
            let frame = server
                .handle(&format!(
                    r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{tool}","arguments":null}}}}"#
                ))
                .await
                .expect("a frame");
            assert_eq!(
                frame["error"]["data"]["code"], "INVALID_PARAMS",
                "{tool}: {frame}"
            );
            assert_ne!(
                frame["error"]["data"]["code"], "SPAWN_FAILED",
                "{tool} must not reach a process: {frame}"
            );
        }
        // Omission is still omission: the read-only status tool answers without one.
        let frame = server
            .handle(r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"farukon_status"}}"#)
            .await
            .expect("a frame");
        assert_eq!(frame["result"]["isError"], false, "{frame}");
    }
}
