//! 0011-T4b hand-rolled JSON-RPC e2e for the `mcp-rules` stdio server
//! — the T3 reference test shape (mcp/calendar/tests/e2e.rs) replicated.
//!
//! Synchronous on purpose (no tokio): the test drives the real binary
//! over its stdio pipes with blocking `read_line` calls, exactly the
//! way an MCP client (the harness) does. Sequence:
//!
//! 1. `initialize` (protocol 2025-11-25) → capabilities/serverInfo.
//! 2. `notifications/initialized` (no response, no read).
//! 3. `tools/list` → name set == the `mcp_common::rules` catalog
//!    (BOTH names pinned: `rule_fetch_applicable` + `tracker_read`).
//! 4. `tools/call` success → `rule_fetch_applicable {}` over a seeded
//!    ruleset selection (one module, ZERO entries) → deterministic
//!    zero-row SUCCESS: the selection resolves and the grouping comes
//!    back with an empty `entries` array. Round-trip choice rationale:
//!    a zero-row success is preferred over a pinned named error; this
//!    path is verified end-to-end against `mcp_common::rules::query`
//!    (fetch_applicable: manifest → module → entries) and the seed
//!    shape follows the ported mcp_rules fixture (`rule.module.combat`
//!    / "Combat" / baseline provenance, mcp/common/tests/mcp_rules.rs).
//! 5. `tools/call` unknown tool → verbatim McpError text
//!    "unknown MCP tool: no_such_tool" in an is_error result.
//! 6. `tools/call` invalid args → EXACT pin: `tracker_read {}` →
//!    "invalid args for MCP tool tracker_read: missing or non-string
//!    'character_id'" (required-arg validation precedes any store
//!    access; mcp/common/src/characters/mod.rs `query_tracker_read`).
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

/// Rules + manifest DDL mirrored byte-faithfully from the server
/// crate's constants — the ONLY tables the success-path query
/// (`rule_fetch_applicable` → manifest `selections.ruleset` +
/// `rule_modules` + `rule_entries`) touches. The ruleset module seeds
/// with ZERO entries: an empty module is a successful empty grouping.
const RULE_DDL: &str = "
CREATE TABLE IF NOT EXISTS manifest (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS rule_modules (
    module_id TEXT PRIMARY KEY,
    label TEXT NOT NULL,
    body JSON TEXT NOT NULL DEFAULT '{}',
    provenance TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS rule_entries (
    entry_id TEXT PRIMARY KEY,
    module_id TEXT NOT NULL REFERENCES rule_modules(module_id),
    kind TEXT NOT NULL CHECK(kind IN ('check','tracker','procedure')),
    refs JSON TEXT NOT NULL DEFAULT '[]',
    body JSON TEXT NOT NULL DEFAULT '{}',
    provenance TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS rule_entries_module ON rule_entries (module_id);
CREATE INDEX IF NOT EXISTS rule_entries_kind ON rule_entries (kind);
";

/// The seeded ruleset selection: manifest key-value (raw TEXT, the
/// `manifest_get` read contract) + one baseline module row (fixed
/// `created_at` — deterministic, no wall clock).
const SEED_RULESET: &str = "\
INSERT INTO rule_modules (module_id, label, body, provenance, created_at) \
VALUES ('rule.module.combat', 'Combat', '{}', 'baseline', '2026-01-01T00:00:00Z');
INSERT INTO manifest (key, value) VALUES ('selections.ruleset', 'rule.module.combat');";

/// Test-scoped temp store file: unique per test (pid + counter + label),
/// removed on drop. Hand-rolled — no tempfile dep (minimal-deps rule,
/// mirrors mcp/common/tests/support/mod.rs).
struct TempStore {
    path: PathBuf,
}

impl TempStore {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-mcp-rules-{}-{}-{}.doltlite",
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
    /// file, the rules + manifest tables (zero rows), then the seeded
    /// ruleset selection (one module, zero entries). The MCP server
    /// opens it READ-ONLY, so all writes happen here, before spawn.
    fn seed_ruleset(&self) {
        let conn = doltlite::Connection::open(self.path()).expect("seed store connection");
        conn.execute_batch(RULE_DDL)
            .expect("rules DDL seeds cleanly");
        // execute_batch (not execute): the seed carries MULTIPLE
        // statements; doltlite's `execute` runs exactly one.
        conn.execute_batch(SEED_RULESET)
            .expect("ruleset selection seeds cleanly");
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
fn stdio_server_serves_the_rules_catalog() {
    let store = TempStore::new("e2e");
    store.seed_ruleset();

    let mut child = Command::new(env!("CARGO_BIN_EXE_mcp-rules"))
        .arg("--store")
        .arg(store.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // Diagnostics go to stderr by contract — inherit so a startup
        // failure is visible in the test log without polluting stdout.
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn mcp-rules");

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
                "clientInfo": {"name": "mcp-rules-e2e", "version": "0.0.0"},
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
        Some("mcp-rules"),
        "serverInfo.name: {init}"
    );

    // 2. notifications/initialized — a notification: no id, no response,
    //    write-only (reading here would block until the next event).
    write_message(
        &mut writer,
        &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    );

    // 3. tools/list — the name set must equal the mcp_common catalog
    //    (BOTH rules names pinned).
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
    let expected: std::collections::BTreeSet<String> = mcp_common::rules::fetch_tools()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert_eq!(names, expected, "tools/list must serve exactly the catalog");
    assert!(
        names.contains("rule_fetch_applicable") && names.contains("tracker_read"),
        "both rules names must be served: {names:?}"
    );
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

    // 4. tools/call success — seeded ruleset selection (one module,
    //    zero entries) → deterministic zero-row success.
    let resp = rpc_roundtrip(
        &mut writer,
        &mut reader,
        &request(
            3,
            "tools/call",
            json!({"name": "rule_fetch_applicable", "arguments": {}}),
        ),
    );
    let result = expect_result(&resp, 3);
    let (is_error, text) = tool_result(result);
    assert!(!is_error, "seeded query must succeed: {result}");
    let parsed: Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("success payload must be compact JSON ({text:?}): {e}"));
    assert_eq!(parsed["ruleset"], json!("rule.module.combat"));
    let modules = parsed["modules"]
        .as_array()
        .unwrap_or_else(|| panic!("modules array expected: {parsed}"));
    assert_eq!(modules.len(), 1, "one-element grouping (§3.2): {parsed}");
    let module = &modules[0];
    assert_eq!(module["module_id"], json!("rule.module.combat"));
    assert_eq!(module["label"], json!("Combat"));
    assert_eq!(module["provenance"], json!("baseline"));
    assert_eq!(
        module["entries"],
        json!([]),
        "zero-entry module yields an empty entries array"
    );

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

    // 6. tools/call invalid args — EXACT pin: `tracker_read` missing
    //    its required `character_id` arg; the schema pre-validation
    //    never runs (get_tool default None), so the message comes from
    //    mcp_common verbatim (validation precedes any store access).
    let resp = rpc_roundtrip(
        &mut writer,
        &mut reader,
        &request(
            5,
            "tools/call",
            json!({"name": "tracker_read", "arguments": {}}),
        ),
    );
    let result = expect_result(&resp, 5);
    let (is_error, text) = tool_result(result);
    assert!(
        is_error,
        "invalid args must be an is_error result: {result}"
    );
    assert_eq!(
        text, "invalid args for MCP tool tracker_read: missing or non-string 'character_id'",
        "exact McpError text pin"
    );

    // Teardown: kill the child, do NOT assert its exit status (the
    // exit code is not part of the stdio contract; rmcp shuts down on
    // EOF regardless).
    let _ = child.kill();
    let _ = child.wait();
}
