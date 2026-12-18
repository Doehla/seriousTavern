//! `mcp-narrative` — the narrative-domain MCP server (0011-T4b): a
//! standalone MCP server crate replicating the T3 reference pattern
//! (mcp/calendar), served over stdio with the store opened read-only
//! through `mcp-common`.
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
//!
//! Narrative-specific notes (0011-T4b): all four catalog tools dispatch
//! through [`mcp_common::narrative::query`] uniformly — the bin does NOT
//! re-implement dispatch. The W siblings (`arc_status_update`,
//! `thread_progress`, `belief_disclose`, `rep_adjust`) live in the §9
//! pipeline, never MCP (0008-D1) — they surface only in the domain
//! module's "NOT here" doc comments, never in this catalog.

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
mcp-narrative — the narrative-domain MCP server (standalone stdio binary).

Options:
  --store <path>  Campaign store file to serve read-only (required)
  -h, --help      Show this help";

/// The narrative MCP handler: the domain catalog + query impls from
/// `mcp_common::narrative`, served over a read-only store view.
///
/// The store is behind a `Mutex` purely for the trait's `Sync` bound:
/// `doltlite::Connection` is `Send` but deliberately not `Sync` (the
/// engine serializes access internally, but one connection must not be
/// used from two threads at once). A stdio MCP server handles one
/// request at a time, so the lock is never contended.
struct NarrativeServer {
    store: Mutex<ReadOnlyStore>,
}

impl ServerHandler for NarrativeServer {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::new(ServerCapabilities::builder().enable_tools().build());
        info.server_info = Implementation::new("mcp-narrative", env!("CARGO_PKG_VERSION"));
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
        let tools = mcp_common::narrative::fetch_tools()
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
        // Uniform dispatch: `narrative::query` owns ALL FOUR names.
        let result = mcp_common::narrative::query(&request.name, &store, &args);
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

/// Tool description = the catalog summary, plus the one-of contract for
/// `rep_query` (id OR holder OR faction — §5.4 reads are scoped, no
/// bare list view; the schema stays a flat mirror and the contract rides
/// here — calendar XOR-contract precedent; mcp_common enforces it:
/// "rep_query requires one of 'id', 'holder', or 'faction'").
fn description(tool: &mcp_common::FetchTool) -> std::borrow::Cow<'static, str> {
    if tool.name == "rep_query" {
        format!(
            "{} — one of 'id', 'holder', or 'faction' is required",
            tool.summary
        )
        .into()
    } else {
        tool.summary.into()
    }
}

/// Hand-mirrored input schema per tool (mcp_common exports none —
/// [`FetchTool`](mcp_common::FetchTool) is name+summary only). Mirrors
/// the query impls' validation in mcp/common/src/narrative/mod.rs — it
/// must not contradict them (runtime validation stays authoritative:
/// the §1.2 id grammar, the strict `BeliefSubject::from_json` decode,
/// and the visibility/stance token checks all stay runtime-side).
/// Returns the JSON-Schema object map (rmcp's `Tool.input_schema` is an
/// `Arc<serde_json::Map<..>>`; the lockfile carries a single
/// serde_json 1.0.157, so the types are identical).
fn input_schema(name: &str) -> serde_json::Map<String, Value> {
    let schema = match name {
        "arc_query" => json!({
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "status": { "type": "string", "enum": ["proposed", "active", "resolved", "abandoned"] },
                "audience": { "type": "string", "enum": ["gm", "player"] },
            },
            // No required args: `id` absent → list mode (optional
            // client-side `status` filter); present → get-by-id. Unknown
            // args keys are ignored at runtime (forward-compatible);
            // additionalProperties:false is advisory (rmcp never
            // enforces — get_tool unoverridden).
            "additionalProperties": false,
        }),
        "thread_query" => json!({
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "status": { "type": "string", "enum": ["open", "complete", "failed", "abandoned"] },
                "audience": { "type": "string", "enum": ["gm", "player"] },
                "current_day": { "type": "integer" },
            },
            // `current_day` is the OPTIONAL injected in-game day: with
            // it every row carries a `deadline_status` face
            // (`on_track`/`overdue`); without it the face is null (no
            // wall clock, D3/AC2).
            "additionalProperties": false,
        }),
        "belief_query" => json!({
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "holder": { "type": "string" },
                "subject": { "type": "object" },
                "stance": { "type": "string", "enum": ["held", "disbelieved", "uncertain"] },
                "audience": { "type": "string", "enum": ["gm", "player"] },
            },
            // `subject` is strict-decoded at runtime by
            // `BeliefSubject::from_json` (a `kind` tag + per-kind keys;
            // bad shape is a named InvalidArgs) — object is the only
            // shape the decoder accepts, so the type is faithful.
            "additionalProperties": false,
        }),
        "rep_query" => json!({
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "holder": { "type": "string" },
                "faction": { "type": "string" },
                "audience": { "type": "string", "enum": ["gm", "player"] },
            },
            // The one-of('id','holder','faction') requirement is
            // runtime-enforced (the schema stays a flat mirror; the
            // contract rides the description() note — calendar XOR
            // precedent). `holder` wins over `faction` when both given.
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
    let server = NarrativeServer {
        store: Mutex::new(store),
    };
    let running = match server.serve(transport::io::stdio()).await {
        Ok(running) => running,
        Err(err) => {
            eprintln!("mcp-narrative service failed to initialize: {err}");
            std::process::exit(1);
        }
    };
    if let Err(err) = running.waiting().await {
        eprintln!("mcp-narrative service error: {err}");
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
