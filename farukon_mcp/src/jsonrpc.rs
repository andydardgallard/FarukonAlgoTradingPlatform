//! Newline-delimited JSON-RPC 2.0 over stdio: framing, envelope validation and
//! the typed error vocabulary of the local Farukon MCP server.
//!
//! The transport is one bounded UTF-8 JSON object per line. There is deliberately
//! no `Content-Length` framing, no batch support and no arbitrary method dispatch:
//! every deviation from that shape is answered with a typed JSON-RPC error instead
//! of being guessed at.
//!
//! | violation | answer |
//! |---|---|
//! | invalid JSON / invalid UTF-8 / trailing garbage | `-32700` parse error |
//! | batch array, non-object, wrong `jsonrpc`, bad `id` type, missing `id` on a request | `-32600` invalid request |
//! | one line longer than [`MAX_MESSAGE_BYTES`] | `-32600` invalid request (`MESSAGE_TOO_LONG`) |
//! | unknown method, unsupported protocol version | `-32601` / `-32602` |
//! | tool argument or run problem | `-32602` / [`NOT_FOUND`] |

use std::io;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};

/// Largest accepted message, in bytes, including the trailing newline.
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

/// The newest protocol version this server speaks, and the one it answers with
/// when a client requests no `protocolVersion` at all.
///
/// Negotiation is echo-based: a requested version that appears in
/// [`SUPPORTED_PROTOCOL_VERSIONS`] is answered with that same version, so this
/// constant is only the fallback for a version-less handshake.
pub const PROTOCOL_VERSION: &str = "2025-11-25";

/// The protocol versions this server speaks, newest first.
///
/// A client request naming any of these is echoed back unchanged; any other
/// version is refused with [`INVALID_PARAMS`].
pub const SUPPORTED_PROTOCOL_VERSIONS: [&str; 4] =
    ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// Invalid JSON (or invalid UTF-8) on the line.
pub const PARSE_ERROR: i64 = -32_700;
/// The envelope is not a single JSON-RPC 2.0 object with a usable `id`.
pub const INVALID_REQUEST: i64 = -32_600;
/// The method is not one of the five this server implements.
pub const METHOD_NOT_FOUND: i64 = -32_601;
/// The parameters of a known method failed validation.
pub const INVALID_PARAMS: i64 = -32_602;
/// The referenced optimizer run does not exist or has been stopped.
pub const NOT_FOUND: i64 = -32_001;
/// The tool ran but could not complete (spawn, validation of the workspace).
pub const TOOL_FAILED: i64 = -32_002;

/// A typed JSON-RPC error.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    /// The JSON-RPC error code.
    pub code: i64,
    /// The machine-readable sub-code (`INVALID_PARAMS`, `NOT_FOUND`, …).
    pub kind: &'static str,
    /// The human-readable explanation. Never carries a secret.
    pub message: String,
}

impl RpcError {
    /// An error with an explicit code and kind.
    pub fn new(code: i64, kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            kind,
            message: message.into(),
        }
    }

    /// The arguments of a known method failed validation.
    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS, "INVALID_PARAMS", message)
    }

    /// A tool argument carried an unknown field or an impossible value.
    pub fn argument(message: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS, "INVALID_PARAMS", message)
    }

    /// The referenced run is unknown or already stopped.
    pub fn not_found(run_id: &str) -> Self {
        Self::new(
            NOT_FOUND,
            "NOT_FOUND",
            format!("no known optimizer run {run_id:?}"),
        )
    }

    /// An object of a **known** run is absent.
    ///
    /// Naming the object is the point: a missing result file inside a known run is
    /// that file's absence, and answering it with [`RpcError::not_found`] would send
    /// the caller looking for a run that is known all along. The code stays
    /// [`NOT_FOUND`]; only the message is precise.
    pub fn not_found_named(object_kind: &str, object_id: &str, run_id: &str) -> Self {
        Self::new(
            NOT_FOUND,
            "NOT_FOUND",
            format!("no {object_kind} {object_id:?} in the optimizer run {run_id:?}"),
        )
    }

    /// The tool could not complete.
    pub fn tool_failed(kind: &'static str, message: impl Into<String>) -> Self {
        Self::new(TOOL_FAILED, kind, message)
    }

    /// The error object as it appears inside a JSON-RPC response.
    pub fn to_value(&self) -> Value {
        json!({
            "code": self.code,
            "message": self.message,
            "data": { "code": self.kind },
        })
    }
}

/// One validated JSON-RPC request.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    /// The request id; `None` for a notification.
    pub id: Option<Value>,
    /// The method name.
    pub method: String,
    /// The raw parameters, still unvalidated.
    pub params: Option<Value>,
}

impl Request {
    /// True when the client must not receive a response.
    pub fn is_notification(&self) -> bool {
        self.id.is_none()
    }

    /// The object parameters, or `None` when none were sent.
    ///
    /// A `params` value that is not an object is refused here, so every tool sees
    /// exactly one shape.
    pub fn arguments(&self) -> Result<Option<&Map<String, Value>>, RpcError> {
        match &self.params {
            None => Ok(None),
            Some(Value::Null) => Ok(None),
            Some(Value::Object(map)) => Ok(Some(map)),
            Some(_) => Err(RpcError::invalid_params(
                "params must be a JSON object of named arguments",
            )),
        }
    }
}

/// The wire envelope. Unknown fields are refused: an MCP frame carries exactly
/// these four keys.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Incoming {
    jsonrpc: String,
    id: Option<Value>,
    method: String,
    params: Option<Value>,
}

/// Parses one line into a request, or into a typed error.
pub fn parse(line: &str) -> Result<Request, RpcError> {
    let incoming: Incoming = match serde_json::from_str(line) {
        Ok(envelope) => envelope,
        // An array is the JSON-RPC batch form, which this transport does not
        // implement; everything else is plain invalid JSON.
        Err(_) if line.trim_start().starts_with('[') => {
            return Err(RpcError::new(
                INVALID_REQUEST,
                "BATCH_NOT_SUPPORTED",
                "batches are not supported; send one JSON-RPC object per line",
            ));
        }
        Err(error) => {
            return Err(RpcError::new(
                PARSE_ERROR,
                "PARSE_ERROR",
                format!("the line is not valid JSON: {error}"),
            ));
        }
    };
    if incoming.jsonrpc != "2.0" {
        return Err(RpcError::new(
            INVALID_REQUEST,
            "UNSUPPORTED_VERSION",
            format!(
                "jsonrpc must be \"2.0\", got {:?}",
                truncated(&incoming.jsonrpc, 40)
            ),
        ));
    }
    if let Some(id) = &incoming.id
        && !matches!(id, Value::String(_) | Value::Number(_) | Value::Null)
    {
        return Err(RpcError::new(
            INVALID_REQUEST,
            "INVALID_ID",
            "id must be a string, an integer or null",
        ));
    }
    // An id answers one question — "which request is this?" — so it must come back
    // exactly as it arrived. A JSON number outside `i64`/`u64` (or a fractional one)
    // is held as an `f64` by the JSON layer, which rounds it: echoing such an id
    // would return a *different* number and the client would never match the reply.
    // The exact forms are kept verbatim; anything that cannot be is refused by name.
    if let Some(Value::Number(number)) = &incoming.id
        && !(number.is_i64() || number.is_u64())
    {
        return Err(RpcError::new(
            INVALID_REQUEST,
            "INVALID_ID",
            format!(
                "id must be a string or an exact i64/u64 integer; {} cannot be echoed \
                 without rounding",
                truncated(&number.to_string(), 40)
            ),
        ));
    }
    if incoming.method.is_empty() {
        return Err(RpcError::new(
            INVALID_REQUEST,
            "INVALID_REQUEST",
            "method must be a non-empty string",
        ));
    }
    let request = Request {
        id: incoming.id.filter(|id| !id.is_null()),
        method: incoming.method,
        params: incoming.params,
    };
    if request.is_notification() && !request.method.starts_with("notifications/") {
        return Err(RpcError::new(
            INVALID_REQUEST,
            "MISSING_ID",
            "a request must carry an id; only notifications/… methods may omit it",
        ));
    }
    Ok(request)
}

/// A successful response frame.
pub fn success(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

/// An error response frame.
pub fn failure(id: &Value, error: &RpcError) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": error.to_value() })
}

/// Why a line could not be read.
#[derive(Debug)]
pub enum ReadError {
    /// The stream failed.
    Io(io::Error),
    /// The line exceeded the message bound and was discarded.
    TooLong,
    /// The line was not valid UTF-8.
    NotUtf8,
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadError::Io(error) => write!(f, "{error}"),
            ReadError::TooLong => write!(
                f,
                "the message exceeds the {MAX_MESSAGE_BYTES} byte bound and was discarded"
            ),
            ReadError::NotUtf8 => f.write_str("the message is not valid UTF-8"),
        }
    }
}

impl std::error::Error for ReadError {}

/// Reads newline-delimited messages with a hard byte bound per line.
///
/// An over-long line is drained and reported once, so a hostile or broken client
/// cannot make the server allocate without limit and cannot desynchronise the
/// stream either.
pub struct LineReader<R> {
    reader: BufReader<R>,
    buffer: Vec<u8>,
    limit: usize,
}

impl<R: AsyncRead + Unpin> LineReader<R> {
    /// A reader over `source` that accepts at most `limit` bytes per message.
    pub fn new(source: R, limit: usize) -> Self {
        Self {
            reader: BufReader::with_capacity(8 * 1024, source),
            buffer: Vec::new(),
            limit,
        }
    }

    /// The next line, or `None` at end of stream.
    pub async fn next_line(&mut self) -> Result<Option<String>, ReadError> {
        self.buffer.clear();
        let mut overflow = false;
        loop {
            let step = {
                let available = match self.reader.fill_buf().await {
                    Ok(bytes) => bytes,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(ReadError::Io(error)),
                };
                if available.is_empty() {
                    Step::Eof
                } else if let Some(position) = available.iter().position(|byte| *byte == b'\n') {
                    if !overflow {
                        overflow = !append(&mut self.buffer, &available[..position], self.limit);
                    }
                    Step::Line(position + 1)
                } else {
                    if !overflow {
                        overflow = !append(&mut self.buffer, available, self.limit);
                    }
                    Step::Chunk(available.len())
                }
            };
            match step {
                Step::Eof => {
                    if overflow {
                        return Err(ReadError::TooLong);
                    }
                    if self.buffer.is_empty() {
                        return Ok(None);
                    }
                    break;
                }
                Step::Line(consumed) => {
                    self.reader.consume(consumed);
                    if overflow {
                        return Err(ReadError::TooLong);
                    }
                    break;
                }
                Step::Chunk(consumed) => self.reader.consume(consumed),
            }
        }
        while matches!(self.buffer.last(), Some(b'\r') | Some(b'\n')) {
            self.buffer.pop();
        }
        let line = std::str::from_utf8(&self.buffer).map_err(|_| ReadError::NotUtf8)?;
        Ok(Some(line.to_owned()))
    }
}

/// One read step of [`LineReader::next_line`], taken while the fill buffer is
/// borrowed.
enum Step {
    /// End of stream.
    Eof,
    /// A complete line ending at the given offset (including the newline).
    Line(usize),
    /// A partial line of the given length.
    Chunk(usize),
}

/// Appends a chunk; returns `false` when the message bound would be exceeded.
fn append(buffer: &mut Vec<u8>, chunk: &[u8], limit: usize) -> bool {
    match buffer.len().checked_add(chunk.len()) {
        Some(total) if total <= limit => {
            buffer.extend_from_slice(chunk);
            true
        }
        _ => false,
    }
}

/// A diagnostic rendering of untrusted text, bounded so an error message cannot
/// become a payload of its own.
pub fn truncated(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[test]
    fn parses_a_request_with_an_integer_id() {
        let request = parse(r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#).expect("valid");
        assert_eq!(request.id, Some(json!(7)));
        assert_eq!(request.method, "ping");
        assert!(!request.is_notification());
    }

    /// 2^53 + 1 has no `f64` counterpart: an id this size survives only when the
    /// integer is carried as an integer, so the response must echo it exactly.
    #[test]
    fn an_integer_id_beyond_the_f64_range_round_trips_exactly() {
        let request =
            parse(r#"{"jsonrpc":"2.0","id":9007199254740993,"method":"ping"}"#).expect("valid");
        let id = request.id.clone().expect("an id");
        assert_eq!(id, json!(9_007_199_254_740_993u64));
        let frame = success(&id, json!({}));
        assert_eq!(
            serde_json::to_string(&frame).expect("serialised"),
            r#"{"id":9007199254740993,"jsonrpc":"2.0","result":{}}"#
        );
    }

    /// The rejected half of the same rule: an id the JSON layer cannot hold exactly
    /// is refused by name instead of being answered as a rounded, different number.
    #[test]
    fn rejects_an_id_that_cannot_be_echoed_exactly() {
        for line in [
            r#"{"jsonrpc":"2.0","id":18446744073709551616,"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":1.5,"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":9007199254740993.0,"method":"ping"}"#,
        ] {
            let error = parse(line).expect_err("an inexact id");
            assert_eq!(error.code, INVALID_REQUEST, "{line}");
            assert_eq!(error.kind, "INVALID_ID", "{line}");
            assert!(error.message.contains("rounding"), "{line}");
        }
    }

    #[test]
    fn rejects_batches_with_a_typed_error() {
        let error = parse(r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#).expect_err("batch");
        assert_eq!(error.code, INVALID_REQUEST);
        assert_eq!(error.kind, "BATCH_NOT_SUPPORTED");
    }

    #[test]
    fn rejects_malformed_json() {
        let error = parse("{nope").expect_err("malformed");
        assert_eq!(error.code, PARSE_ERROR);
    }

    #[test]
    fn rejects_unknown_envelope_fields() {
        let error =
            parse(r#"{"jsonrpc":"2.0","id":1,"method":"ping","extra":1}"#).expect_err("unknown");
        assert_eq!(error.code, PARSE_ERROR);
    }

    #[test]
    fn rejects_a_missing_id_on_a_request() {
        let error = parse(r#"{"jsonrpc":"2.0","method":"tools/list"}"#).expect_err("no id");
        assert_eq!(error.code, INVALID_REQUEST);
        assert_eq!(error.kind, "MISSING_ID");
    }

    #[test]
    fn accepts_a_notification() {
        let request = parse(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .expect("notification");
        assert!(request.is_notification());
    }

    #[test]
    fn rejects_a_wrong_jsonrpc_version() {
        let error = parse(r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#).expect_err("version");
        assert_eq!(error.kind, "UNSUPPORTED_VERSION");
    }

    #[test]
    fn rejects_structurally_invalid_ids() {
        let error = parse(r#"{"jsonrpc":"2.0","id":{"a":1},"method":"ping"}"#).expect_err("id");
        assert_eq!(error.kind, "INVALID_ID");
    }

    #[test]
    fn rejects_non_object_params() {
        let request = parse(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":[]}"#)
            .expect("envelope");
        assert_eq!(
            request.arguments().expect_err("params").kind,
            "INVALID_PARAMS"
        );
    }

    async fn collect(input: &[u8], limit: usize) -> (Vec<String>, Vec<String>) {
        let (mut writer, reader) = tokio::io::duplex(64);
        writer.write_all(input).await.expect("write");
        drop(writer);
        let mut lines = LineReader::new(reader, limit);
        let mut text = Vec::new();
        let mut errors = Vec::new();
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => text.push(line),
                Ok(None) => break,
                Err(error) => errors.push(error.to_string()),
            }
        }
        (text, errors)
    }

    #[tokio::test]
    async fn splits_lines_and_tolerates_crlf() {
        let (lines, errors) = collect(b"{\"a\":1}\r\n{\"b\":2}\n", 1024).await;
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(lines, vec!["{\"a\":1}", "{\"b\":2}"]);
    }

    #[tokio::test]
    async fn reports_an_over_long_line_and_recovers() {
        let (lines, errors) = collect(b"0123456789\nok\n", 8).await;
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("bound"), "{errors:?}");
        assert_eq!(lines, vec!["ok"]);
    }

    #[tokio::test]
    async fn rejects_invalid_utf8() {
        let (lines, errors) = collect(&[0xff, 0xfe, b'\n'], 64).await;
        assert!(lines.is_empty());
        assert_eq!(errors.len(), 1);
    }
}
