//! `mcp-lore` — the lore-domain MCP server (0011-T4b): a standalone
//! MCP server crate replicating the T3 reference pattern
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
//!    `input_schema` per tool; `call_tool` answers `CallToolResult::success`
//!    with the compact JSON result, or `CallToolResult::error` with the
//!    VERBATIM `McpError` Display text — rmcp's documented caller-visible
//!    error path (`Err(ErrorData)` renders opaquely to callers). Do NOT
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
//! Lore-specific notes (0011-T4b): lore is the CATALOG-ONLY special
//! case. `mcp_common::lore` exports `fetch_tools()` but NO query fn —
//! `lore_query` stays name-only until the §1.6 visibility/audience
//! wiring lands with the pipeline work (Phase 3+; see the module doc of
//! mcp/common/src/lore.rs). This bin therefore dispatches LOCALLY (the
//! only domain that does not delegate to a `mcp_common::*::query`):
//!
//! * `lore_query` → the not-implemented named error, via the
//!   [`McpError::Query`] seam variant (its documented "no state"
//!   failure mode — the enum carries exactly UnknownTool/InvalidArgs/
//!   Query). The EXACT caller-visible text, pinned in tests/e2e.rs:
//!   "MCP query lore_query failed: not implemented until the §1.6
//!   visibility/audience wiring lands (name-only catalog entry)".
//! * any other name → [`McpError::UnknownTool`] — the verbatim
//!   unknown-tool text is SINGLE-SOURCED from the shared enum, so this
//!   bin cannot drift from the other domains' unknown-tool strings.
//!
//! The input schema is ADVISORY and deliberately an empty object: with
//! no query impl there is no runtime arg validation to mirror, and the
//! §8.3 entry's "ID/topic/scope" prose does not pin JSON arg names —
//! inventing names would fabricate a contract (rmcp never enforces the
//! schema anyway; `get_tool` stays unoverridden). The schema lands with
//! the query impl. `lore_propose_edit` is the W sibling — it runs
//! through the §9 pipeline, never MCP, and appears only in the "NOT
//! here" doc comments of mcp/common/src/lore.rs, never in this catalog.

use std::path::PathBuf;
use std::sync::Mutex;

use serde_json::{Value, json};

use mcp_common::{McpError, ReadOnlyStore};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
// rmcp's protocol error type; distinct from mcp_common::McpError (the
// domain seam error — imported above solely to construct the
// caller-visible not-implemented / unknown-tool error text; it never
// rides the `Err(ErrorData)` path), so rmcp::ErrorData only ever
// surfaces for protocol-level problems.
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt, transport};

const HELP: &str = "\
mcp-lore — the lore-domain MCP server (standalone stdio binary).

Options:
  --store <path>  Campaign store file to serve read-only (required)
  -h, --help      Show this help";

/// The not-implemented message for `lore_query` (see the module doc):
/// the full caller-visible text is
/// "MCP query lore_query failed: not implemented until the §1.6
/// visibility/audience wiring lands (name-only catalog entry)" — the
/// [`McpError::Query`] Display prefix carries the tool name, the
/// message states the deferral and its §1.6 reason. House style:
/// lowercase, no trailing period. Pinned EXACTLY in tests/e2e.rs.
const LORE_QUERY_NOT_IMPLEMENTED: &str =
    "not implemented until the §1.6 visibility/audience wiring lands (name-only catalog entry)";

/// The lore MCP handler: the domain catalog from `mcp_common::lore`
/// served over a read-only store view.
///
/// The store is behind a `Mutex` purely for the trait's `Sync` bound:
/// `doltlite::Connection` is `Send` but deliberately not `Sync` (the
/// engine serializes access internally, but one connection must not be
/// used from two threads at once). A stdio MCP server handles one
/// request at a time, so the lock is never contended. The field is
/// held (template shape) for the day `lore_query` lands — today's
/// not-implemented dispatch does not touch it.
struct LoreServer {
    store: Mutex<ReadOnlyStore>,
}

impl ServerHandler for LoreServer {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::new(ServerCapabilities::builder().enable_tools().build());
        info.server_info = Implementation::new("mcp-lore", env!("CARGO_PKG_VERSION"));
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
        let tools = mcp_common::lore::fetch_tools()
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
        let _args = Value::Object(request.arguments.unwrap_or_default());
        // The lock mirrors the template shape (the store is held for the
        // day `lore_query` lands); a poisoned lock means a prior panic
        // already killed the session, so propagating is fine.
        let _store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        // BIN-LOCAL dispatch (the catalog-only special case — see the
        // module doc): no `mcp_common::lore::query` exists yet, so the
        // seam errors are constructed here. The unknown-tool text is
        // single-sourced via `McpError::UnknownTool`. The Ok type is
        // annotated (both arms are Err today) so the success path
        // compiles unchanged when `lore_query` lands.
        let name: &str = &request.name;
        let result: Result<Value, McpError> = match name {
            "lore_query" => Err(McpError::Query {
                tool: "lore_query",
                message: LORE_QUERY_NOT_IMPLEMENTED.to_string(),
            }),
            other => Err(McpError::UnknownTool {
                name: other.to_string(),
            }),
        };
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

/// Tool description = the catalog summary. `lore_query` carries no
/// contract beyond what the (advisory) schema expresses, so the summary
/// rides verbatim.
fn description(tool: &mcp_common::FetchTool) -> std::borrow::Cow<'static, str> {
    tool.summary.into()
}

/// Hand-mirrored input schema per tool (mcp_common exports none —
/// [`FetchTool`](mcp_common::FetchTool) is name+summary only). ADVISORY
/// only — rmcp never enforces it (`get_tool` unoverridden) — and
/// deliberately an empty object: the catalog has no query impl yet, so
/// there is no runtime arg validation to mirror, and the §8.3 entry's
/// "ID/topic/scope" prose does not pin JSON arg names (mirroring
/// invented names would fabricate a contract). The real schema lands
/// with the query impl. Returns the JSON-Schema object map (rmcp's
/// `Tool.input_schema` is an `Arc<serde_json::Map<..>>`; the lockfile
/// carries a single serde_json 1.0.157, so the types are identical).
fn input_schema(_name: &str) -> serde_json::Map<String, Value> {
    let schema = json!({
        "type": "object",
        "properties": {},
        "additionalProperties": false,
    });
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
    let server = LoreServer {
        store: Mutex::new(store),
    };
    let running = match server.serve(transport::io::stdio()).await {
        Ok(running) => running,
        Err(err) => {
            eprintln!("mcp-lore service failed to initialize: {err}");
            std::process::exit(1);
        }
    };
    if let Err(err) = running.waiting().await {
        eprintln!("mcp-lore service error: {err}");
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
