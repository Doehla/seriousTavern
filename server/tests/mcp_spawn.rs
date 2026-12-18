//! T6 harness spawn + client seam integration suite (0011).
//!
//! Pins the design block's four required behaviors:
//!
//! 1. duplex-fake child: list -> invoke round-trip through the manager
//!    seam, INCLUDING verbatim error-text passthrough (the child's
//!    is_error + content ride through byte-for-byte; only transport/
//!    protocol failures become harness errors) and the named
//!    UnknownDomain error; plus the harness-teardown assertion (the
//!    child dies with the manager).
//! 2. real `mcp-calendar` child through the full `start()` path:
//!    spawn -> list (exactly the catalog, domain-tagged) -> invoke with
//!    a verbatim pin against a direct `mcp_common::calendar::query`
//!    over the same store — this is also the protocol-negotiation pin
//!    (the default client lifecycle MUST work against a real child,
//!    not be assumed).
//! 3. partial failure: valid + missing binary => healthy child keeps
//!    running + one named BinaryMissing error (best-effort start).
//! 4. no store => empty manager, zero behavior change (plus: disabled
//!    entries never spawn, and disabling is not an error).
//!
//! The real-child tests locate `target/debug/mcp-calendar` via an
//! upward search from `current_exe()` (layout-independent) with a
//! `ST_MCP_CALENDAR_BIN` override; a
//! MISSING bin FAILS with a "run cargo build --workspace" message —
//! NO silent skip (a vacuous pass would defeat the acceptance
//! criterion). `cargo test --workspace` builds all bins before tests.
//!
//! Deterministic: no network, no wall-clock dependence (the 5s init
//! guard in the manager is deliberately untested — a hanging fake
//! would add clock dependence; the fakes respond immediately).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use mcp_common::ReadOnlyStore;
use mcp_common::calendar::query;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData,
    Implementation, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
    Tool,
};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler, ServiceExt, serve_client};
use serious_tavern::calendar::{declare_calendar, init_play_state, standard_7x12};
use serious_tavern::campaign::set_manifest;
use serious_tavern::ids::EntityId;
use serious_tavern::mcp::{
    McpDomain, McpManagerError, McpServerEntry, McpServerManager, McpSpawnError, RunningChild,
};
use serious_tavern::store::Store;

// --- store fixtures ------------------------------------------------------

/// Test-scoped temp store file: unique per test (pid + counter + label),
/// removed on drop. Hand-rolled — no tempfile dep (minimal-deps rule).
struct TempStore {
    path: PathBuf,
}

impl TempStore {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-mcp-spawn-{}-{}-{}.doltlite",
            std::process::id(),
            n,
            label
        ));
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn create(&self) -> Store {
        Store::create(self.path()).expect("Store::create")
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn cal_id() -> EntityId {
    EntityId::parse("cal.standard.std7x12").expect("valid cal id")
}

/// Seed a `calendar_read_date` fixture and hand back the store PATH —
/// the writer connection is dropped before return so a spawned child
/// can open the file read-only (the T3 e2e pattern: seed, drop, spawn).
fn seeded_store(label: &str) -> (TempStore, PathBuf) {
    let tmp = TempStore::new(label);
    let store = tmp.create();
    declare_calendar(&store, &cal_id(), &standard_7x12()).expect("declare calendar");
    init_play_state(&store, 1).expect("init play state");
    set_manifest(&store, "selections.calendar_module", "cal.standard.std7x12")
        .expect("select calendar");
    drop(store);
    let path = tmp.path().to_path_buf();
    (tmp, path)
}

/// Locate the real `mcp-calendar` binary: the `ST_MCP_CALENDAR_BIN`
/// override, else an UPWARD search from the test executable for the
/// workspace target dir (the usual layout is target/<profile>/deps/,
/// but sandboxes may place test binaries under
/// target/<profile>/build/<pkg>/<hash>/out/ — the upward walk is
/// layout-independent and stops at the first hit). A MISSING bin FAILS
/// the test — no silent skip (a vacuous pass would defeat the
/// acceptance criterion).
fn calendar_bin() -> PathBuf {
    if let Ok(path) = std::env::var("ST_MCP_CALENDAR_BIN") {
        let bin = PathBuf::from(path);
        assert!(
            bin.is_file(),
            "ST_MCP_CALENDAR_BIN points nowhere: {}",
            bin.display()
        );
        return bin;
    }
    let exe = std::env::current_exe().expect("current_exe");
    let mut dir = exe.parent().map(Path::to_path_buf);
    while let Some(d) = dir {
        let candidate = d.join("mcp-calendar");
        if candidate.is_file() {
            return candidate;
        }
        dir = d.parent().map(Path::to_path_buf);
    }
    panic!(
        "mcp-calendar binary not found above {} — run `cargo build --workspace`",
        exe.display()
    );
}

// --- fake echo server (in-process child seam) -----------------------------

/// Hand-rolled [`ServerHandler`] fake mirroring the real children's
/// response shape: successes carry plain text; failures ride the
/// `Ok(CallToolResult::error)` path with verbatim text (the T3 pattern
/// the harness passthrough must preserve).
#[derive(Default)]
struct EchoServer;

impl ServerHandler for EchoServer {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::new(ServerCapabilities::builder().enable_tools().build());
        info.server_info = Implementation::new("echo", "0.0.0");
        info
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(vec![
            Tool::new("echo", "echoes the msg argument", object_schema()),
            Tool::new("fail", "always fails with verbatim text", object_schema()),
        ]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = Value::Object(request.arguments.unwrap_or_default());
        let result = match request.name.as_ref() {
            "echo" => CallToolResult::success(vec![ContentBlock::text(
                args.get("msg")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            )]),
            "fail" => CallToolResult::error(vec![ContentBlock::text("boom")]),
            other => CallToolResult::error(vec![ContentBlock::text(format!(
                "unknown MCP tool: {other}"
            ))]),
        };
        Ok(result.into())
    }
}

fn object_schema() -> serde_json::Map<String, Value> {
    json!({ "type": "object", "properties": {}, "additionalProperties": false })
        .as_object()
        .cloned()
        .expect("schema literal is a JSON object")
}

/// Connect the fake over an in-memory duplex pair and wrap it in a
/// manager through the documented test seam. Each duplex half is
/// `AsyncRead + AsyncWrite + Send + 'static`, satisfying rmcp's
/// combined transport impl directly. The serve task ends when the
/// client side drops (EOF) — the harness-teardown assertion.
async fn start_fake(domain: McpDomain) -> (McpServerManager, tokio::task::JoinHandle<()>) {
    let (client_half, server_half) = tokio::io::duplex(64 * 1024);
    let serve_task = tokio::spawn(async move {
        let running = EchoServer.serve(server_half).await.expect("fake serve");
        let _ = running.waiting().await;
    });
    let service = serve_client((), client_half)
        .await
        .expect("fake client init");
    let manager = McpServerManager::with_children(vec![RunningChild::new(domain, service)]);
    (manager, serve_task)
}

/// The single text block of a result (the shape both the fake and the
/// real children emit).
fn only_text(result: &CallToolResult) -> String {
    assert_eq!(
        result.content.len(),
        1,
        "expected exactly one content block"
    );
    result.content[0]
        .as_text()
        .map(|text| text.text.clone())
        .expect("text content block")
}

// --- 1. fake child: round-trip + verbatim passthrough + teardown ----------

#[tokio::test]
async fn fake_child_round_trip_and_verbatim_passthrough() {
    let (manager, serve_task) = start_fake(McpDomain::Lore).await;
    assert_eq!(manager.child_count(), 1);

    // Aggregated listing: exactly the fake's catalog, domain-tagged.
    let listings = manager.list_all_tools().await.expect("list");
    let names: BTreeSet<String> = listings
        .iter()
        .map(|l| l.tool.name.as_ref().to_string())
        .collect();
    assert_eq!(
        names,
        BTreeSet::from(["echo".to_string(), "fail".to_string()])
    );
    assert!(listings.iter().all(|l| l.domain == McpDomain::Lore));

    // Success passthrough: the child's text rides through verbatim.
    let result = manager
        .call_tool(
            McpDomain::Lore,
            CallToolRequestParams::new("echo")
                .with_arguments(json!({ "msg": "hello" }).as_object().cloned().expect("obj")),
        )
        .await
        .expect("call echo");
    assert_ne!(result.is_error, Some(true));
    assert_eq!(only_text(&result), "hello");

    // is_error passthrough: the child's error result + text ride through
    // verbatim — NOT a harness error.
    let result = manager
        .call_tool(McpDomain::Lore, CallToolRequestParams::new("fail"))
        .await
        .expect("call fail");
    assert_eq!(result.is_error, Some(true));
    assert_eq!(only_text(&result), "boom");

    // Unknown TOOL is not a harness error: the child's own text passes
    // through verbatim.
    let result = manager
        .call_tool(McpDomain::Lore, CallToolRequestParams::new("nope"))
        .await
        .expect("call unknown tool");
    assert_eq!(result.is_error, Some(true));
    assert_eq!(only_text(&result), "unknown MCP tool: nope");

    // Unknown DOMAIN is a named harness error.
    let err = manager
        .call_tool(McpDomain::Rules, CallToolRequestParams::new("echo"))
        .await
        .expect_err("unknown domain");
    assert!(matches!(
        err,
        McpManagerError::UnknownDomain { domain } if domain == McpDomain::Rules
    ));
    assert!(err.to_string().contains("rules"));

    // Harness teardown: dropping the manager drops the client transport;
    // the fake's serve task must end (the child dies with the harness).
    // Bounded only by a generous failure guard — never by the clock on
    // the success path.
    drop(manager);
    tokio::time::timeout(std::time::Duration::from_secs(10), serve_task)
        .await
        .expect("fake serve task must end after manager drop")
        .expect("serve task join");
}

// --- 2. real mcp-calendar child: full start() path + verbatim pin --------

#[tokio::test]
async fn real_calendar_child_spawn_list_invoke() {
    let bin = calendar_bin();
    let (_tmp, store_path) = seeded_store("real-calendar");

    // Compute the expected value through the direct query surface FIRST
    // (connection closed again before the child opens the store — the
    // child is the only connection, mirroring production).
    let direct = {
        let ro = ReadOnlyStore::open(&store_path).expect("open ro");
        query("calendar_read_date", &ro, &json!({})).expect("direct query")
    };

    let mut entries = BTreeMap::new();
    entries.insert(
        McpDomain::Calendar,
        McpServerEntry {
            enabled: true,
            path: Some(bin),
        },
    );
    let (manager, errors) = McpServerManager::start(&entries, Some(&store_path)).await;
    assert!(errors.is_empty(), "spawn errors: {errors:?}");
    assert_eq!(manager.child_count(), 1);

    // Listing: exactly the calendar catalog, domain-tagged.
    let listings = manager.list_all_tools().await.expect("list");
    let names: BTreeSet<String> = listings
        .iter()
        .map(|l| l.tool.name.as_ref().to_string())
        .collect();
    assert_eq!(
        names,
        BTreeSet::from([
            "calendar_read_date".to_string(),
            "event_list_for_day".to_string(),
            "event_history_query".to_string(),
            "event_schedule_inspect".to_string(),
        ]),
        "tool catalog drifted"
    );
    assert!(listings.iter().all(|l| l.domain == McpDomain::Calendar));

    // Verbatim pin: the child's result text parses to EXACTLY what the
    // direct query surface returns for the same store + args. This also
    // pins the protocol negotiation (default client lifecycle against a
    // real child — not assumed).
    let result = manager
        .call_tool(
            McpDomain::Calendar,
            CallToolRequestParams::new("calendar_read_date"),
        )
        .await
        .expect("call calendar_read_date");
    assert_ne!(
        result.is_error,
        Some(true),
        "child error: {}",
        only_text(&result)
    );
    let text = only_text(&result);
    let through_child: Value = serde_json::from_str(&text).expect("child text is JSON");
    assert_eq!(through_child, direct, "child output must match verbatim");

    // Missing required args: the child's own McpError text passes
    // through verbatim (the harness never pre-validates).
    let result = manager
        .call_tool(
            McpDomain::Calendar,
            CallToolRequestParams::new("event_list_for_day"),
        )
        .await
        .expect("call without required args");
    assert_eq!(result.is_error, Some(true));
    let text = only_text(&result);
    assert!(
        text.starts_with("invalid args for MCP tool"),
        "verbatim McpError text expected, got: {text}"
    );
}

// --- 3. partial failure: best-effort start keeps healthy children ---------

#[tokio::test]
async fn partial_failure_keeps_healthy_children() {
    let bin = calendar_bin();
    let (_tmp, store_path) = seeded_store("partial-failure");
    let missing = std::env::temp_dir().join("st-mcp-spawn-missing-mcp-lore");
    assert!(!missing.exists());

    let mut entries = BTreeMap::new();
    entries.insert(
        McpDomain::Calendar,
        McpServerEntry {
            enabled: true,
            path: Some(bin),
        },
    );
    entries.insert(
        McpDomain::Lore,
        McpServerEntry {
            enabled: true,
            path: Some(missing.clone()),
        },
    );

    let (manager, errors) = McpServerManager::start(&entries, Some(&store_path)).await;
    // ONE named error for the missing binary; the healthy child survives.
    assert_eq!(errors.len(), 1, "errors: {errors:?}");
    assert!(matches!(
        &errors[0],
        McpSpawnError::BinaryMissing { domain, .. } if *domain == McpDomain::Lore
    ));
    let rendered = errors[0].to_string();
    assert!(
        rendered.contains("lore"),
        "named domain in error: {rendered}"
    );
    assert!(
        rendered.contains(&missing.display().to_string()),
        "named path in error: {rendered}"
    );
    assert_eq!(manager.child_count(), 1);

    // The healthy child still serves.
    assert_eq!(manager.list_all_tools().await.expect("list").len(), 4);
    // The failed domain is UnknownDomain on dispatch.
    let err = manager
        .call_tool(McpDomain::Lore, CallToolRequestParams::new("x"))
        .await
        .expect_err("no lore child");
    assert!(matches!(err, McpManagerError::UnknownDomain { .. }));
}

// --- 4. no store / disabled entries => empty manager ----------------------

#[tokio::test]
async fn no_store_or_disabled_means_no_spawn() {
    let bin = calendar_bin();

    // Store absent => NO spawn even with enabled entries (T5: absent =>
    // disabled; zero behavior change preserved).
    let mut entries = BTreeMap::new();
    entries.insert(
        McpDomain::Calendar,
        McpServerEntry {
            enabled: true,
            path: Some(bin),
        },
    );
    let (manager, errors) = McpServerManager::start(&entries, None).await;
    assert_eq!(manager.child_count(), 0);
    assert!(errors.is_empty());
    assert!(
        manager
            .list_all_tools()
            .await
            .expect("empty list")
            .is_empty()
    );
    let err = manager
        .call_tool(McpDomain::Calendar, CallToolRequestParams::new("x"))
        .await
        .expect_err("no child");
    assert!(matches!(err, McpManagerError::UnknownDomain { .. }));

    // Disabled entry + valid store => still no spawn, and disabling is
    // NOT an error (the path points nowhere: a wrong spawn would surface
    // as a BinaryMissing error).
    let tmp = TempStore::new("disabled");
    let _writer = tmp.create();
    let mut disabled = BTreeMap::new();
    disabled.insert(
        McpDomain::Calendar,
        McpServerEntry {
            enabled: false,
            path: Some(PathBuf::from("/nonexistent/mcp-calendar")),
        },
    );
    let (manager, errors) = McpServerManager::start(&disabled, Some(tmp.path())).await;
    assert_eq!(manager.child_count(), 0);
    assert!(errors.is_empty(), "disabling must not error: {errors:?}");
}
