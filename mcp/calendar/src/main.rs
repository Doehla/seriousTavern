//! `mcp-calendar` — the calendar-domain MCP server (0011-T3): the
//! REFERENCE implementation of the standalone MCP server crate, served
//! over stdio with the store opened read-only through `mcp-common`.
//!
//! # MCP server crate pattern (0011-T3; T4 replicates this exactly)
//!
//! 1. Hand-rolled CLI (server/src/cli.rs conventions): `--store <path>`
//!    required; `-h`/`--help` prints usage and exits 0; usage errors
//!    exit 2.
//! 2. `mcp_common::ReadOnlyStore::open(&path)` — hardcoded READ_ONLY,
//!    no DDL convergence; an open failure exits 1 with the named
//!    [`StoreError`](mcp_common::store::StoreError) (a missing path is
//!    already a named error — no CREATE flag by design).
//! 3. Hand-written [`ServerHandler`] — NO proc macros (ToolRouter would
//!    intercept unknown tool names and clobber the pinned
//!    [`McpError`](mcp_common::McpError) strings): `list_tools` maps the
//!    domain's `fetch_tools()` catalog plus a hand-mirrored
//!    `input_schema` per tool; `call_tool` dispatches to the domain
//!    query fn and answers `CallToolResult::success` with the compact
//!    JSON result, or `CallToolResult::error` with the VERBATIM
//!    `McpError` Display text — rmcp's documented caller-visible error
//!    path (`Err(ErrorData)` renders opaquely to callers). Do NOT
//!    override `get_tool`: the default `None` bypasses rmcp's argument
//!    pre-validation, preserving the InvalidArgs message strings.
//! 4. `serve(rmcp::transport::io::stdio())` + `waiting()` — stdout
//!    carries ONLY newline-delimited JSON-RPC (framing is rmcp's job);
//!    every diagnostic goes to stderr.
//! 5. Hand-rolled JSON-RPC e2e (tests/e2e.rs): spawn the bin via
//!    `CARGO_BIN_EXE`, then initialize → notifications/initialized →
//!    tools/list → tools/call round-trips against a seeded temp store;
//!    kill the child without asserting its exit status.

use std::path::PathBuf;
use std::sync::Mutex;

use serde_json::{Value, json};

use mcp_common::ReadOnlyStore;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
// rmcp's protocol error type; distinct from mcp_common::McpError (the
// domain seam error), which is never imported here — tool failures ride
// the Ok(CallToolResult::error) path, so rmcp::ErrorData only ever
// surfaces for protocol-level problems.
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt, transport};

const HELP: &str = "\
mcp-calendar — the calendar-domain MCP server (standalone stdio binary).

Options:
  --store <path>  Campaign store file to serve read-only (required)
  -h, --help      Show this help";

/// The calendar MCP handler: the domain catalog + query impls from
/// `mcp_common::calendar`, served over a read-only store view.
///
/// The store is behind a `Mutex` purely for the trait's `Sync` bound:
/// `doltlite::Connection` is `Send` but deliberately not `Sync` (the
/// engine serializes access internally, but one connection must not be
/// used from two threads at once). A stdio MCP server handles one
/// request at a time, so the lock is never contended.
struct CalendarServer {
    store: Mutex<ReadOnlyStore>,
}

impl ServerHandler for CalendarServer {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::new(ServerCapabilities::builder().enable_tools().build());
        info.server_info = Implementation::new("mcp-calendar", env!("CARGO_PKG_VERSION"));
        info
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        // `Tool` is #[non_exhaustive] — external crates MUST use the
        // constructor (struct literals are rejected even with
        // `..Default::default()`).
        let tools = mcp_common::calendar::fetch_tools()
            .into_iter()
            .map(|tool| Tool::new(tool.name, description(&tool), input_schema(tool.name)))
            .collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // rmcp's JsonObject IS serde_json::Map<String, Value> (single
        // serde_json 1.0.x in the lockfile) — wrap, don't re-serialize.
        let args = Value::Object(request.arguments.unwrap_or_default());
        // The lock is uncontended in practice (one stdio request at a
        // time); a poisoned lock means a prior panic already killed the
        // session, so propagating is fine.
        let store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let result = mcp_common::calendar::query(&request.name, &store, &args);
        // Tool failures are CALLER-VISIBLE: success carries the compact
        // JSON result; failure carries the verbatim McpError Display
        // text ("unknown MCP tool: …", "invalid args for MCP tool …",
        // "MCP query … failed: …") as an is_error result — never
        // Err(ErrorData), which renders opaquely to callers.
        Ok(match result {
            Ok(value) => CallToolResult::success(vec![ContentBlock::text(value.to_string())]),
            Err(err) => CallToolResult::error(vec![ContentBlock::text(err.to_string())]),
        }
        .into())
    }
}

/// Tool description = the catalog summary, plus the XOR contract for
/// `event_schedule_inspect` (event_id OR a full day range — the schema
/// cannot express the XOR; mcp_common enforces it: "provide event_id or
/// a full day range").
fn description(tool: &mcp_common::FetchTool) -> std::borrow::Cow<'static, str> {
    if tool.name == "event_schedule_inspect" {
        format!("{} — provide event_id or a full day range", tool.summary).into()
    } else {
        tool.summary.into()
    }
}

/// Hand-mirrored input schema per tool (mcp_common exports none —
/// [`FetchTool`](mcp_common::FetchTool) is name+summary only; drift is
/// accepted for T3, T4+ follow-up exports schemas from mcp_common).
/// Mirrors the query impls' validation in mcp/common/src/calendar.rs —
/// it must not contradict it (runtime validation stays authoritative).
/// Returns the JSON-Schema object map (rmcp's `Tool.input_schema` is an
/// `Arc<serde_json::Map<..>>`; the lockfile carries a single
/// serde_json 1.0.157, so the types are identical).
fn input_schema(name: &str) -> serde_json::Map<String, Value> {
    let schema = match name {
        "calendar_read_date" => json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false,
        }),
        "event_list_for_day" => json!({
            "type": "object",
            "properties": {
                "day": { "type": "integer" },
                "scope": { "type": "string" },
                "rtype": { "type": "string" },
                "visibility": { "type": "string", "enum": ["gm", "player"] },
                "limit": { "type": "integer", "minimum": 0 },
            },
            "required": ["day"],
            "additionalProperties": false,
        }),
        "event_history_query" => json!({
            "type": "object",
            "properties": {
                "from_day": { "type": "integer" },
                "to_day": { "type": "integer" },
                "scope": { "type": "string" },
                "rtype": { "type": "string" },
                "visibility": { "type": "string", "enum": ["gm", "player"] },
                "limit": { "type": "integer", "minimum": 0 },
            },
            // from_day > to_day is mcp_common InvalidArgs — not
            // duplicated here (the schema cannot order two fields).
            "required": ["from_day", "to_day"],
            "additionalProperties": false,
        }),
        "event_schedule_inspect" => json!({
            "type": "object",
            "properties": {
                "event_id": { "type": "string" },
                "from_day": { "type": "integer" },
                "to_day": { "type": "integer" },
                "scope": { "type": "string" },
            },
            // XOR (event_id vs. full day range) lives in the tool
            // description; mcp_common enforces it at query time.
            "additionalProperties": false,
        }),
        _ => json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false,
        }),
    };
    schema
        .as_object()
        .cloned()
        .expect("hand-mirrored schema literals are JSON objects")
}

/// Parse CLI arguments (excluding the program name) — hand-rolled per
/// server/src/cli.rs conventions: `--flag value` pairs, unknown
/// arguments are errors. `--store` is REQUIRED.
fn parse_args(args: &[String]) -> Result<PathBuf, String> {
    let mut store = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--store" => store = Some(PathBuf::from(take_value(args, &mut i, "--store")?)),
            other => return Err(format!("unexpected argument {other:?}")),
        }
        i += 1;
    }
    store.ok_or_else(|| "missing required --store <path>".to_string())
}

fn take_value(args: &[String], i: &mut usize, name: &str) -> Result<String, String> {
    *i += 1;
    args.get(*i)
        .cloned()
        .ok_or_else(|| format!("missing value for {name}"))
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{HELP}");
        return;
    }
    let store_path = match parse_args(&args) {
        Ok(path) => path,
        Err(err) => {
            eprintln!("{err}\n\n{HELP}");
            std::process::exit(2);
        }
    };
    // stdout carries ONLY newline-delimited JSON-RPC — every diagnostic
    // goes to stderr (eprintln!) to keep the protocol stream pure.
    let store = match ReadOnlyStore::open(&store_path) {
        Ok(store) => store,
        Err(err) => {
            eprintln!("cannot open store {}: {err}", store_path.display());
            std::process::exit(1);
        }
    };
    let server = CalendarServer {
        store: Mutex::new(store),
    };
    let running = match server.serve(transport::io::stdio()).await {
        Ok(running) => running,
        Err(err) => {
            eprintln!("mcp-calendar service failed to initialize: {err}");
            std::process::exit(1);
        }
    };
    if let Err(err) = running.waiting().await {
        eprintln!("mcp-calendar service error: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::parse_args;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_store_path() {
        assert_eq!(
            parse_args(&args(&["--store", "/tmp/x.doltlite"])).unwrap(),
            std::path::PathBuf::from("/tmp/x.doltlite")
        );
    }

    #[test]
    fn missing_store_is_an_error() {
        assert!(parse_args(&args(&[])).is_err());
    }

    #[test]
    fn unknown_argument_is_an_error() {
        assert!(parse_args(&args(&["--nope"])).is_err());
    }

    #[test]
    fn missing_value_is_an_error() {
        assert!(parse_args(&args(&["--store"])).is_err());
    }
}
