//! 0011-T4 hand-rolled JSON-RPC e2e for the `mcp-edges` stdio
//! server — replicates the T3 reference test shape (mcp/calendar).
//!
//! Synchronous on purpose (no tokio): the test drives the real binary
//! over its stdio pipes with blocking `read_line` calls, exactly the
//! way an MCP client (the harness) does. Sequence:
//!
//! 1. `initialize` (protocol 2025-11-25) → capabilities/serverInfo.
//! 2. `notifications/initialized` (no response, no read).
//! 3. `tools/list` → name set == the `mcp_common::edges` catalog.
//! 4. `tools/call` success → `edge_query {}` over a zero-row edges
//!    table → compact JSON `[]` in one text block (list/filter mode
//!    with no filters; empty table = empty list — verified
//!    deterministic against mcp_common::edges::query).
//! 5. `tools/call` unknown tool → verbatim McpError text
//!    "unknown MCP tool: no_such_tool" in an is_error result.
//! 6. `tools/call` invalid args → the EXACT verbatim McpError text for
//!    a wrong-typed `from` (deterministic — pinned from the validation
//!    source: "'from' must be a string").
//!
//! The child is killed at the end WITHOUT asserting its exit status
//! (stdio servers exit on EOF; the exit code is not part of the
//! contract). On an assertion failure mid-test the child is left
//! running, but its stdin pipe closes when the test binary exits, so
//! it self-terminates via EOF — no stray processes survive the run.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

/// Protocol version the e2e client negotiates (within rmcp's
/// KNOWN_VERSIONS, so the server echoes it back).
const PROTOCOL: &str = "2025-11-25";

/// Edges DDL mirrored from the server crate's EDGE_TABLE_DDL
/// (server/src/edges/dal.rs) — the edge tables + access-path indexes,
/// the full domain DDL constant. The success-path query (`edge_query`
/// list/filter mode) touches only `edges`; seeded with zero rows: an
/// empty list is a successful empty list.
const EDGES_DDL: &str = "
CREATE TABLE IF NOT EXISTS edges (
    id          TEXT PRIMARY KEY,
    label       TEXT NOT NULL,
    from_id     TEXT NOT NULL,
    to_id       TEXT NOT NULL,
    directed    INTEGER NOT NULL,
    kind        TEXT NOT NULL,
    strength    INTEGER,
    visibility  TEXT NOT NULL,
    scope_ref   TEXT,
    belief_ref  TEXT,
    believed_by TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS edge_evolution (
    edge_id  TEXT NOT NULL,
    seq      INTEGER NOT NULL,
    day      INTEGER NOT NULL,
    kind     TEXT,
    strength INTEGER,
    note     TEXT,
    PRIMARY KEY (edge_id, seq)
);
CREATE INDEX IF NOT EXISTS idx_edges_from ON edges(from_id);
CREATE INDEX IF NOT EXISTS idx_edges_to ON edges(to_id);
CREATE INDEX IF NOT EXISTS idx_edges_scope ON edges(scope_ref);
";

/// Test-scoped temp store file: unique per test (pid + counter + label),
/// removed on drop. Hand-rolled — no tempfile dep (minimal-deps rule,
/// mirrors mcp/calendar/tests/e2e.rs).
struct TempStore {
    path: PathBuf,
}

impl TempStore {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-mcp-edges-{}-{}-{}.doltlite",
            std::process::id(),
            n,
            label
        ));
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    /// Seed the store the way the writer would at minimum: create the
    /// file and the edge tables (zero rows). The MCP server opens it
    /// READ-ONLY, so all writes happen here, before spawn.
    fn seed_edges(&self) {
        let conn = doltlite::Connection::open(self.path()).expect("seed store connection");
        conn.execute_batch(EDGES_DDL)
            .expect("edges DDL seeds cleanly");
        // Connection drop closes the store file.
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

// --- JSON-RPC plumbing (hand-rolled; no rmcp client in the test) -------

fn request(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

/// Write one newline-delimited JSON-RPC message (no read).
fn write_message(writer: &mut impl Write, message: &Value) {
    serde_json::to_writer(&mut *writer, message).expect("serialize JSON-RPC request");
    writer
        .write_all(b"\n")
        .expect("newline after JSON-RPC request");
    writer.flush().expect("flush JSON-RPC request");
}

/// Write one JSON-RPC message and read exactly one response line,
/// parsing it. Blocking — the pipes are the real thing.
fn rpc_roundtrip(
    writer: &mut impl Write,
    reader: &mut BufReader<std::process::ChildStdout>,
    message: &Value,
) -> Value {
    write_message(writer, message);
    let mut line = String::new();
    let n = reader.read_line(&mut line).expect("read JSON-RPC response");
    assert!(n > 0, "server closed the connection before responding");
    serde_json::from_str(&line)
        .unwrap_or_else(|e| panic!("malformed JSON-RPC response {line:?}: {e}"))
}

/// Assert a response is a successful JSON-RPC reply for `id` and hand
/// back its `result` object.
fn expect_result(response: &Value, id: u64) -> &Value {
    assert_eq!(
        response.get("jsonrpc").and_then(Value::as_str),
        Some("2.0"),
        "missing jsonrpc marker: {response}"
    );
    assert_eq!(
        response.get("id"),
        Some(&json!(id)),
        "id mismatch: {response}"
    );
    assert!(
        response.get("error").is_none(),
        "unexpected JSON-RPC error: {response}"
    );
    &response["result"]
}

/// Unwrap a `tools/call` result into (is_error, first text block).
/// rmcp omits `isError` entirely on success and sets `true` on
/// `CallToolResult::error` — absent means success.
fn tool_result(result: &Value) -> (bool, String) {
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let content = result
        .get("content")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("tools/call result has no content array: {result}"));
    assert_eq!(
        content.len(),
        1,
        "exactly one content block expected: {result}"
    );
    let block = &content[0];
    assert_eq!(
        block.get("type").and_then(Value::as_str),
        Some("text"),
        "text content block expected: {block}"
    );
    let text = block
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("text field missing: {block}"));
    (is_error, text.to_string())
}

// --- the e2e --------------------------------------------------------------

#[test]
fn stdio_server_serves_the_edges_catalog() {
    let store = TempStore::new("e2e");
    store.seed_edges();

    let mut child = Command::new(env!("CARGO_BIN_EXE_mcp-edges"))
        .arg("--store")
        .arg(store.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // Diagnostics go to stderr by contract — inherit so a startup
        // failure is visible in the test log without polluting stdout.
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn mcp-edges");

    let mut writer = child.stdin.take().expect("child stdin");
    let mut reader = BufReader::new(child.stdout.take().expect("child stdout"));

    // 1. initialize — the server's serve() waits for this before it
    //    starts reading further requests.
    let resp = rpc_roundtrip(
        &mut writer,
        &mut reader,
        &request(
            1,
            "initialize",
            json!({
                "protocolVersion": PROTOCOL,
                "capabilities": {},
                "clientInfo": {"name": "mcp-edges-e2e", "version": "0.0.0"},
            }),
        ),
    );
    let init = expect_result(&resp, 1);
    assert_eq!(
        init.get("protocolVersion").and_then(Value::as_str),
        Some(PROTOCOL),
        "server must speak the negotiated protocol version: {init}"
    );
    assert!(
        init.get("capabilities")
            .and_then(|c| c.get("tools"))
            .is_some(),
        "server must advertise the tools capability: {init}"
    );
    assert_eq!(
        init.get("serverInfo")
            .and_then(|s| s.get("name"))
            .and_then(Value::as_str),
        Some("mcp-edges"),
        "serverInfo.name: {init}"
    );

    // 2. notifications/initialized — a notification: no id, no response,
    //    write-only (reading here would block until the next event).
    write_message(
        &mut writer,
        &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    );

    // 3. tools/list — the name set must equal the mcp_common catalog.
    let resp = rpc_roundtrip(
        &mut writer,
        &mut reader,
        &request(2, "tools/list", json!({})),
    );
    let listed = expect_result(&resp, 2);
    let tools = listed
        .get("tools")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("tools/list result has no tools array: {listed}"));
    let names: std::collections::BTreeSet<String> = tools
        .iter()
        .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_string))
        .collect();
    let expected: std::collections::BTreeSet<String> = mcp_common::edges::fetch_tools()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert_eq!(names, expected, "tools/list must serve exactly the catalog");
    // Every listed tool carries a description and an object schema.
    for tool in tools {
        assert!(
            tool.get("description")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty()),
            "tool {tool:?} has no description"
        );
        assert_eq!(
            tool.get("inputSchema")
                .and_then(|s| s.get("type"))
                .and_then(Value::as_str),
            Some("object"),
            "tool {tool:?} has no object inputSchema"
        );
    }

    // 4. tools/call success — zero-row edges table → successful empty
    //    list (list/filter mode, no filters).
    let resp = rpc_roundtrip(
        &mut writer,
        &mut reader,
        &request(
            3,
            "tools/call",
            json!({"name": "edge_query", "arguments": {}}),
        ),
    );
    let result = expect_result(&resp, 3);
    let (is_error, text) = tool_result(result);
    assert!(!is_error, "seeded query must succeed: {result}");
    let parsed: Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("success payload must be compact JSON ({text:?}): {e}"));
    assert_eq!(parsed, json!([]), "empty edges table yields an empty list");

    // 5. tools/call unknown tool — the VERBATIM McpError text rides an
    //    is_error result (the caller-visible error path).
    let resp = rpc_roundtrip(
        &mut writer,
        &mut reader,
        &request(
            4,
            "tools/call",
            json!({"name": "no_such_tool", "arguments": {}}),
        ),
    );
    let result = expect_result(&resp, 4);
    let (is_error, text) = tool_result(result);
    assert!(
        is_error,
        "unknown tool must be an is_error result: {result}"
    );
    assert_eq!(
        text, "unknown MCP tool: no_such_tool",
        "verbatim McpError text"
    );

    // 6. tools/call invalid args — wrong-typed `from`; the schema
    //    pre-validation never runs (get_tool default None), so the
    //    message comes from mcp_common verbatim (exact pin — the
    //    validation message is deterministic).
    let resp = rpc_roundtrip(
        &mut writer,
        &mut reader,
        &request(
            5,
            "tools/call",
            json!({"name": "edge_query", "arguments": {"from": 5}}),
        ),
    );
    let result = expect_result(&resp, 5);
    let (is_error, text) = tool_result(result);
    assert!(
        is_error,
        "invalid args must be an is_error result: {result}"
    );
    assert_eq!(
        text, "invalid args for MCP tool edge_query: 'from' must be a string",
        "verbatim McpError text"
    );

    // Teardown: kill the child, do NOT assert its exit status (the
    // exit code is not part of the stdio contract; rmcp shuts down on
    // EOF regardless).
    let _ = child.kill();
    let _ = child.wait();
}
