//! Shared story-driver module for the story-driven integration tier
//! (task 0013 T2, design D1–D5): test-side ONLY — zero product code,
//! zero dependency changes. Compiled into every story test binary via
//! `mod story_driver;` (the `mcp/common/tests` support-module
//! precedent; cargo does not treat a `tests/<dir>/` subtree as a
//! target, so the driver compiles once per including binary — hence
//! the file-level dead-code allowance).
//!
//! Pieces (design refs):
//! - D1: [`TempParent`] / [`materialize`] — the T1 materialization
//!   pattern (story_pack.rs), reusing `create_story` + the committed
//!   cairnhold pack. NO separate `Store::open`: `created.store` IS the
//!   single writer on `<TempParent>/stories.doltlite`; the driver only
//!   needs that exact path for the MCP children ([`story_store_path`]).
//! - D2: [`McpChild`] — hand-rolled JSON-RPC 2.0 stdio client (the
//!   mcp/rules e2e template), binary located at
//!   `target/<profile>/mcp-<domain>` (profile from `cfg!`
//!   (debug_assertions); no env dependence).
//! - D3: [`gm_loop`] + [`Termination`] / [`Degradation`] / [`GmBudgets`]
//!   — the scripted GM loop over the existing [`Transport`] seam
//!   (transport-agnostic: T3 reuses it over the product's HTTP
//!   transport unchanged).
//!   Zero network: scripted mode passes [`FakeTransport`] with one
//!   ordered FIFO queue; exhaustion is the named
//!   `LlmError::Transport("fake transport exhausted")`.
//! - D5: [`collect_turn_artifacts`] — the pure-data artifact collector.
//! - D7: the S1-style script fixtures ([`seed_story_world`], prompts,
//!   canned responses).
//! - T5-D1: [`GmMcp`] / [`StoryMcp`] — the GM tool-surface seam and
//!   the multi-child router (one child per story-DECLARED domain,
//!   routing built from the LIVE catalogs).
//! - T5-D4: [`seed_calendar_day`] / [`seed_fair_event`] /
//!   [`seed_npc_world`] — the T5 seed exports (server-side
//!   state/dal surfaces only — no raw SQL; committed before the MCP
//!   children spawn).
//!
//! Determinism rules (D6/no wall clock): fixed journal clock, fixed
//! day constant, no sleeps/retries, no env dependence in the default
//! path.

// Shared driver module: compiled into every story test binary, so not
// every binary uses every helper (the mcp/common support precedent).
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use serious_tavern::assembly::{AssemblyInputs, RecallItem};
use serious_tavern::beliefs::{BeliefStance, BeliefSubject, create_belief};
use serious_tavern::calendar::{Date, get_current_day, init_play_state};
use serious_tavern::campaign::{CreatedStory, CreationInput, Selections, create_story};
use serious_tavern::characters;
use serious_tavern::chronicle::{self, ChronicleRecord, RecordFilter};
use serious_tavern::compaction::{content_hash_of, summary_id_for};
use serious_tavern::edges::create_edge;
use serious_tavern::flow::Journal;
use serious_tavern::ids::EntityId;
use serious_tavern::items;
use serious_tavern::llm::{
    ChatMsg, EnvFn, FakeTransport, HttpRequest, LlmClient, LlmConfig, Profile, Registry, Role,
    Transport, WireFormat,
};
use serious_tavern::memory::{UnitKind, put_embedding};
use serious_tavern::pipeline::{PipelineError, QueuedTracker, WiredTurnReport, run_wired_turn};
use serious_tavern::reputation::create_rep;
use serious_tavern::rules;
use serious_tavern::store::{EventRecord, Store, create_event, list_events_scheduled_between};
use serious_tavern::visibility::Visibility;

// --- D1: materialization helpers (the T1 story_pack.rs pattern) -------------

/// Test-scoped temp parent dir: unique per test (pid + counter + label),
/// removed on drop. Hand-rolled — no tempfile dep (minimal-deps rule).
pub struct TempParent {
    path: PathBuf,
}

impl TempParent {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("st-story-{}-{}-{}", std::process::id(), label, n));
        fs::create_dir_all(&path).expect("create temp parent");
        TempParent { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempParent {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// The repo fixture baseline FOLDER (bootstrap takes the folder, §1.3).
fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/baseline")
}

/// Parse an entity id or panic (test convenience — all ids here are
/// well-formed by construction).
pub fn entity_id(raw: &str) -> EntityId {
    EntityId::parse(raw).expect("valid entity id")
}

/// Creation input pinning the committed pack (mirrors T1's
/// `make_input()`): the two selection pins are the `pack_stage` gates.
/// `story_id` must pass `validate_story_name` (D7: `story-loop-pins`).
fn make_input(story_id: &str) -> CreationInput {
    CreationInput {
        story_id: story_id.to_string(),
        name: "Story Loop Pins".to_string(),
        selections: Selections {
            game: "cairnhold".to_string(),
            ruleset: "rule.mod.cairnhold".to_string(),
            prompt_config: "default".to_string(),
            calendar_module: "cal.town.cairnhold".to_string(),
            scene_tracker: "embedded".to_string(),
        },
        start_message: "It begins.".to_string(),
    }
}

/// Materialize the committed pack into a fresh story store (D1).
/// `games_dir` is `server/tests/fixtures/` itself (pack_stage only
/// READS `games_dir/<slug>`). Returns the TempParent (keep it alive —
/// it owns the store file) and the created story.
///
/// PUBLISH step (T2 finding, 2026-12-19): doltlite resolves the current
/// branch PER CONNECTION — a fresh open lands on `main` (the checkout
/// state is not persisted in the file) — and MCP children open
/// READ-ONLY, so children can only ever see `main`. `create_story`
/// writes the story onto its own branch (§1.3/1.4: story identity =
/// branch), which a child would never see. The driver therefore
/// publishes the story content to `main` (checkout main + `dolt_merge`
/// of the story branch — the merge fast-forwards; the story branch
/// remains as the creation-time fork handle) and leaves the harness
/// writer on `main` for the story run. Production visibility for RO
/// readers is a product decision (HEAD persistence / a `--branch` flag
/// / a publish step) — recorded as a T2 finding, not fixed here
/// (zero-product-code scope).
pub fn materialize(story_id: &str, label: &str) -> (TempParent, CreatedStory) {
    let parent = TempParent::new(label);
    let games = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let created = create_story(parent.path(), &fixture_dir(), &games, &make_input(story_id))
        .expect("committed cairnhold pack materializes");
    // Publish to main (see the doc comment). `story_id` passed
    // `validate_story_name` inside create_story's branch stage, so the
    // literal interpolation follows the codebase's SQL style rule
    // (validate before interpolation).
    created
        .store
        .checkout("main")
        .expect("checkout main for the story publish step");
    created
        .store
        .query(&format!("SELECT dolt_merge('{story_id}')"), &[])
        .expect("story branch merges into main");
    (parent, created)
}

/// The single shared store file path the MCP children open read-only
/// (D1 correction: bootstrap places it at `<TempParent>/stories.doltlite`;
/// `created.store` is already the single writer — NO re-open).
pub fn story_store_path(parent: &TempParent) -> PathBuf {
    parent.path().join("stories.doltlite")
}

// --- D2: hand-rolled MCP stdio client ---------------------------------------

/// Protocol version the client negotiates (within rmcp's KNOWN_VERSIONS,
/// so the server echoes it back — the mcp/rules e2e precedent).
const PROTOCOL: &str = "2025-11-25";

/// Resolve the `mcp-<domain>` binary (D2, settled): the workspace
/// target dir is the repo root (`CARGO_MANIFEST_DIR` for server tests
/// is `server/`), and `cfg!(debug_assertions)` is the only env-free
/// profile signal (cargo sets no `PROFILE` in the integration-test
/// env; `CARGO_BIN_EXE_*` is per-package). Missing binary ⇒ HARD panic
/// with an actionable hint.
pub fn mcp_binary(domain: &str) -> PathBuf {
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("server manifest dir has a parent (repo root)")
        .join("target")
        .join(profile)
        .join(format!("mcp-{domain}{}", std::env::consts::EXE_SUFFIX));
    if !path.exists() {
        panic!(
            "mcp binary missing at {} — build it first (`cargo build -p mcp-{domain}`), \
             or run `cargo test --workspace` (the mcp binary's own e2e test makes cargo \
             build it in the build phase before any test runs)",
            path.display()
        );
    }
    path
}

/// One stdio MCP child + its JSON-RPC plumbing (the mcp/rules e2e
/// template, generalized): synchronous blocking `read_line` (children
/// are sequential within a test — no async client needed), monotonic
/// request ids with id-matched responses, stderr inherited
/// (diagnostics-by-contract).
pub struct McpChild {
    child: Child,
    writer: std::process::ChildStdin,
    reader: BufReader<std::process::ChildStdout>,
    next_id: u64,
}

impl McpChild {
    /// Spawn `mcp-<domain> --store <path>` + the full handshake
    /// (initialize → notifications/initialized). The caller owns
    /// teardown ([`McpChild::kill`]).
    pub fn spawn(domain: &str, store_path: &Path) -> Self {
        let mut child = Command::new(mcp_binary(domain))
            .arg("--store")
            .arg(store_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn mcp child");
        let mut mcp = Self {
            writer: child.stdin.take().expect("child stdin"),
            reader: BufReader::new(child.stdout.take().expect("child stdout")),
            child,
            next_id: 0,
        };
        mcp.handshake();
        mcp
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        json!({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params})
    }

    fn write_message(&mut self, message: &Value) {
        serde_json::to_writer(&mut self.writer, message).expect("serialize JSON-RPC request");
        self.writer
            .write_all(b"\n")
            .expect("newline after JSON-RPC request");
        self.writer.flush().expect("flush JSON-RPC request");
    }

    /// Write one request and read exactly one response line, returning
    /// the RAW line (callers panic on protocol errors with it — D2).
    fn rpc_roundtrip(&mut self, message: &Value) -> String {
        self.write_message(message);
        let mut line = String::new();
        let n = self
            .reader
            .read_line(&mut line)
            .expect("read JSON-RPC response");
        assert!(n > 0, "mcp child closed the connection before responding");
        line
    }

    /// Assert a response is a successful JSON-RPC reply for `id` and
    /// hand back its `result` object. A protocol-level JSON-RPC `error`
    /// object is a named test failure: panic with the raw line (D2).
    fn expect_result(&self, raw_line: &str, id: u64) -> Value {
        let response: Value = serde_json::from_str(raw_line)
            .unwrap_or_else(|e| panic!("malformed JSON-RPC response {raw_line:?}: {e}"));
        assert_eq!(
            response.get("jsonrpc").and_then(Value::as_str),
            Some("2.0"),
            "missing jsonrpc marker: {raw_line}"
        );
        assert_eq!(
            response.get("id"),
            Some(&json!(id)),
            "id mismatch: {raw_line}"
        );
        if let Some(error) = response.get("error") {
            panic!("protocol-level JSON-RPC error (id {id}): {raw_line} (error: {error})");
        }
        assert!(
            response.get("result").is_some(),
            "response carries neither error nor result: {raw_line}"
        );
        response["result"].clone()
    }

    /// The handshake (D2): `initialize` (assert the echoed
    /// protocolVersion + presence of capabilities/serverInfo) then
    /// `notifications/initialized` (write-only notification).
    fn handshake(&mut self) {
        let init = self.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL,
                "capabilities": {},
                "clientInfo": {"name": "story-driver", "version": "0.0.0"},
            }),
        );
        let id = self.next_id;
        let raw = self.rpc_roundtrip(&init);
        let result = self.expect_result(&raw, id);
        assert_eq!(
            result.get("protocolVersion").and_then(Value::as_str),
            Some(PROTOCOL),
            "server must speak the negotiated protocol version: {result}"
        );
        assert!(
            result
                .get("capabilities")
                .and_then(|c| c.get("tools"))
                .is_some(),
            "server must advertise the tools capability: {result}"
        );
        assert!(
            result.get("serverInfo").is_some(),
            "server must advertise serverInfo: {result}"
        );
        // A notification: no id, no response — write-only.
        self.write_message(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    }

    /// The LIVE tool catalog (`tools/list`) — the GM loop's `tools`
    /// array is built from this, never hardcoded test-side (D2/D3).
    pub fn list_tools(&mut self) -> Vec<Value> {
        let req = self.request("tools/list", json!({}));
        let id = self.next_id;
        let raw = self.rpc_roundtrip(&req);
        let result = self.expect_result(&raw, id);
        result
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_else(|| panic!("tools/list result has no tools array: {result}"))
    }

    /// One `tools/call`: `Ok(verbatim content text)` on success (the
    /// text is contract-pinned to be compact JSON — D2), `Err(verbatim
    /// McpError text)` on a tool-level failure (`isError == true`; rmcp
    /// OMITS the field on success). Tool failures are NEVER JSON-RPC
    /// `error` objects — those panic inside [`McpChild::expect_result`].
    /// The success path hands back the RAW text (D5's tool trace pins
    /// verbatim results); callers parse it when they need fields.
    pub fn call_tool(&mut self, name: &str, arguments: Value) -> Result<String, String> {
        let req = self.request("tools/call", json!({"name": name, "arguments": arguments}));
        let id = self.next_id;
        let raw = self.rpc_roundtrip(&req);
        let result = self.expect_result(&raw, id);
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
        if is_error {
            return Err(text.to_string());
        }
        // D2 contract pin: the success payload is compact JSON.
        serde_json::from_str::<Value>(text)
            .unwrap_or_else(|e| panic!("success payload must be compact JSON ({text:?}): {e}"));
        Ok(text.to_string())
    }

    /// Teardown (D2 contract): kill the child WITHOUT asserting its
    /// exit status (stdio servers exit on EOF; the exit code is not
    /// part of the contract).
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// --- T5-D1: the GM tool-surface seam + multi-child router --------------------

/// The GM loop's tool-surface seam (T5-D1): [`gm_loop`] runs over any
/// [`GmMcp`], not just a single [`McpChild`]. The signatures mirror
/// [`McpChild::list_tools`] / [`McpChild::call_tool`] EXACTLY — the
/// verbatim-result / verbatim-error contracts travel with the seam
/// (source-compatible generalization: existing call sites pass
/// `&mut McpChild` and infer).
pub trait GmMcp {
    /// The LIVE tool catalog (`tools/list`) — never hardcoded (D2).
    fn list_tools(&mut self) -> Vec<Value>;
    /// One `tools/call`: `Ok(verbatim content text)` / `Err(verbatim
    /// McpError text)` — the [`McpChild::call_tool`] contract.
    fn call_tool(&mut self, name: &str, arguments: Value) -> Result<String, String>;
}

/// Pure delegation: a single child IS a valid GM tool surface.
impl GmMcp for McpChild {
    fn list_tools(&mut self) -> Vec<Value> {
        McpChild::list_tools(self)
    }
    fn call_tool(&mut self, name: &str, arguments: Value) -> Result<String, String> {
        McpChild::call_tool(self, name, arguments)
    }
}

/// Multi-child tool router (T5-D1): owns one [`McpChild`] per
/// story-DECLARED domain IN DECLARED ORDER, plus the routing map
/// `tool name → child index` built from each child's LIVE
/// `tools/list` result (the `name` field of each catalog entry —
/// read from the child process, NEVER hardcoded). The aggregate
/// catalog is per-domain disjoint, so a collision panics at
/// construction (deterministic — a harness bug, not a runtime state).
///
/// Unknown tool names route to child 0, preserving the verbatim
/// "unknown MCP tool" error contract (the single-child behavior —
/// S6's hallucinated-tool-name injection depends on the error text
/// the MODEL sees, never on the routing).
pub struct StoryMcp {
    children: Vec<McpChild>,
    routes: BTreeMap<String, usize>,
}

impl StoryMcp {
    /// Spawn one child per domain IN DECLARED ORDER + the full
    /// handshake ([`McpChild::spawn`]), then build the routing map
    /// from the live catalogs. The caller owns teardown
    /// ([`StoryMcp::kill`]).
    pub fn spawn(domains: &[&str], store_path: &Path) -> Self {
        assert!(
            !domains.is_empty(),
            "StoryMcp needs at least one domain (unknown-tool routing \
             requires child 0)"
        );
        let mut children: Vec<McpChild> = domains
            .iter()
            .map(|domain| McpChild::spawn(domain, store_path))
            .collect();
        let mut routes: BTreeMap<String, usize> = BTreeMap::new();
        for (idx, child) in children.iter_mut().enumerate() {
            for tool in child.list_tools() {
                let name = tool
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_else(|| panic!("MCP catalog entry lacks a name: {tool}"))
                    .to_string();
                if let Some(prev) = routes.insert(name.clone(), idx) {
                    panic!(
                        "tool-name collision across MCP children: {name} claimed by \
                         children {prev} and {idx} (the aggregate catalog is \
                         per-domain disjoint — this is a harness bug)"
                    );
                }
            }
        }
        Self { children, routes }
    }

    /// Teardown: kill every child in order (the [`McpChild::kill`]
    /// contract — explicit teardown, no Drop magic).
    pub fn kill(&mut self) {
        for child in &mut self.children {
            child.kill();
        }
    }
}

impl GmMcp for StoryMcp {
    /// Concatenated catalogs in spawn order (the union surface the
    /// GM `tools` array is built from).
    fn list_tools(&mut self) -> Vec<Value> {
        let mut catalog = Vec::new();
        for child in &mut self.children {
            catalog.extend(child.list_tools());
        }
        catalog
    }

    /// Route to the owning child; UNKNOWN names route to child 0
    /// (the verbatim "unknown MCP tool" error contract — see the
    /// type doc).
    fn call_tool(&mut self, name: &str, arguments: Value) -> Result<String, String> {
        let idx = self.routes.get(name).copied().unwrap_or(0);
        self.children[idx].call_tool(name, arguments)
    }
}

// --- D3: the GM loop over the Transport seam --------------------------------

/// The named termination registry (D3, settled: no product vocabulary
/// exists — grep-verified). Every GM-loop run ends in EXACTLY ONE
/// named termination.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Termination {
    /// Narration (assistant message without tool_calls) — the normal
    /// end of a GM turn.
    SceneComplete,
    /// The script's turn count reached the run budget
    /// ([`GmBudgets::max_turns`]) — remaining script turns are dropped
    /// and the run ends there.
    TurnBudgetExhausted,
    /// Every tool call issued (executed or degraded) reached the tool
    /// budget ([`GmBudgets::max_tool_calls`]).
    ToolBudgetExhausted,
}

/// S6-style degradation artifacts (D3): recorded per turn while the
/// loop CONTINUES (the error tool-result rides back per protocol);
/// NOT terminations — the run still ends in a named termination.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Degradation {
    /// A tool call's `arguments` string did not parse as JSON.
    MalformedToolArgs,
    /// A tool call named a tool outside the LIVE catalog (the child
    /// still answers with the verbatim "unknown MCP tool" McpError,
    /// which rides back as the tool result).
    UnknownTool,
}

/// Explicit driver budgets (D3): generous in S1-style scripts; the
/// exhaustion paths are exercised by T6's stories. Budgets are
/// RUN-TOTAL (the loop owns the whole story run): the tool budget
/// counts every tool call the model issues (executed OR degraded —
/// malformed-args calls count too, so a runaway script cannot spin);
/// the turn budget caps how many script turns may start.
#[derive(Clone, Copy, Debug)]
pub struct GmBudgets {
    /// Max GM turns that may start ⇒ [`Termination::TurnBudgetExhausted`]
    /// (remaining script turns are dropped; the run ends there).
    pub max_turns: usize,
    /// Max individual tool calls for the whole run ⇒
    /// [`Termination::ToolBudgetExhausted`] (checked before EACH call;
    /// the call that would exceed it is not executed).
    pub max_tool_calls: usize,
}

/// One executed `tools/call` in order, with the VERBATIM result text
/// (success) or verbatim error text (failure) — D5's tool-trace entry.
#[derive(Clone, PartialEq, Debug)]
pub struct ToolTraceEntry {
    pub tool: String,
    pub arguments: Value,
    pub result_verbatim: String,
    pub is_error: bool,
}

/// One GM turn's artifacts (D3/D5): the trace, the final narration
/// (SceneComplete), the EXACT named termination, this turn's
/// degradations, the flattened ChatMsg transcript for the D4 join
/// (user prompts + assistant text, tool observations folded into
/// assistant text — the pipeline has no tool role), and `messages`:
/// the accumulated RAW wire-format history (the conversation grows
/// across GM turns; D3 transcript accumulation).
#[derive(Clone, Debug)]
pub struct GmTurnReport {
    pub tool_trace: Vec<ToolTraceEntry>,
    pub narration: Option<String>,
    pub termination: Termination,
    pub degradations: Vec<Degradation>,
    /// Flattened whole-run history for [`run_wired_turn`] (D4 join).
    pub transcript: Vec<ChatMsg>,
    /// Raw wire-format message history (accumulated across turns).
    pub messages: Vec<Value>,
}

/// The whole-story run report (D3's `GmRunReport`): one per-turn
/// report per turn that started, plus the run-level termination —
/// EXACTLY ONE named termination per run (D3): [`Termination::SceneComplete`]
/// when every script turn finished on narration;
/// [`Termination::TurnBudgetExhausted`] when [`GmBudgets::max_turns`]
/// dropped remaining turns; [`Termination::ToolBudgetExhausted`] when
/// the tool budget stopped a turn mid-flight (the stopped turn's own
/// [`GmTurnReport::termination`] carries the same variant).
#[derive(Clone, Debug)]
pub struct GmRunReport {
    pub turns: Vec<GmTurnReport>,
    pub termination: Termination,
}

/// Per-turn pass id (D3): story id with dashes→underscores + `_t{n}`
/// (1-based turn number) — passes `valid_pass_id` (no dashes, ascii
/// lowercase/digit/underscore). Unique per turn: chronicle writes are
/// `INSERT OR REPLACE` keyed `{pass_id}#{step_seq}` — shared ids would
/// clobber earlier turns' rows.
pub fn pass_id_for(story_id: &str, turn: usize) -> String {
    let slug = story_id.replace('-', "_");
    format!("{slug}_t{turn}")
}

/// Build the OpenAI chat-completions-with-tools `tools` array FROM the
/// child's live `tools/list` result (D3): name/description/schema
/// passed THROUGH — no test-side schema invention.
pub fn openai_tools(catalog: &[Value]) -> Vec<Value> {
    catalog
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "function": {
                    "name": t["name"],
                    "description": t["description"],
                    "parameters": t["inputSchema"],
                },
            })
        })
        .collect()
}

/// The catalog's tool names (for the [`Degradation::UnknownTool`]
/// check — the live catalog is the authority, never a hardcoded list).
fn catalog_names(tools: &[Value]) -> Vec<String> {
    tools
        .iter()
        .filter_map(|t| t["function"]["name"].as_str().map(str::to_string))
        .collect()
}

/// Flatten the raw wire history into the D4 join transcript (D3): user
/// messages pass through; EACH assistant message becomes one assistant
/// ChatMsg with its tool observations folded in (`[tool name(args) =>
/// result]` lines) — the pipeline has no tool role. Deterministic:
/// same history ⇒ same transcript.
pub fn flatten_transcript(messages: &[Value]) -> Vec<ChatMsg> {
    let mut out = Vec::new();
    for msg in messages {
        let role = msg.get("role").and_then(Value::as_str).unwrap_or_default();
        match role {
            "user" => out.push(ChatMsg::user(
                msg.get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )),
            "assistant" => {
                let mut text = msg
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if let Some(calls) = msg.get("tool_calls").and_then(Value::as_array) {
                    for call in calls {
                        let id = call.get("id").and_then(Value::as_str).unwrap_or_default();
                        let name = call["function"]["name"].as_str().unwrap_or_default();
                        let args = call["function"]["arguments"].as_str().unwrap_or_default();
                        let result = messages
                            .iter()
                            .find_map(|m| {
                                (m.get("role").and_then(Value::as_str) == Some("tool")
                                    && m.get("tool_call_id").and_then(Value::as_str) == Some(id))
                                .then(|| {
                                    m.get("content")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string()
                                })
                            })
                            .unwrap_or_default();
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(&format!("[tool {name}({args}) => {result}]"));
                    }
                }
                out.push(ChatMsg::assistant(&text));
            }
            // System/tool messages never surface: tools were folded
            // into their issuing assistant message above.
            _ => {}
        }
    }
    out
}

// --- T4 (0015): the bounded §6.6 scene block (test-side config) --------------

/// T4 cap consts — the test-side instantiation of §6.6 "budgets are
/// config" (`game_system.md:1346-1350`): the driver's only config
/// record is fixed consts. Overflow truncates at the cap in the
/// source's own ORDER BY order and appends the fixed overflow marker
/// (never mid-item — dropped items are named by count).
const SCENE_BLOCK_MAX_PCS: usize = 4;
const SCENE_BLOCK_MAX_ITEMS_PER_PC: usize = 6;
const SCENE_BLOCK_MAX_EVENTS: usize = 8;
/// Caps the tracker's `characters` VECTOR length (the design's §1.3
/// "chars" naming; the bound is on the scene's character list).
const SCENE_BLOCK_MAX_TRACKER_CHARS: usize = 8;

/// T4 fixed rendering chrome (ADJ-2 — deterministic marker consts;
/// pins assert via THESE constants, never via prose). Rendering
/// template only, never world content (§2.1 rule 3). The block header
/// + §1.3 field templates are verbatim from the design.
pub const SCENE_BLOCK_HEADER: &str = "[scene state — authoritative, verbatim]";
pub const SCENE_BLOCK_NO_PCS: &str = "(no active PCs)";
pub const SCENE_BLOCK_NO_DATE: &str = "(unavailable — calendar play state not seeded)";
pub const SCENE_BLOCK_NO_EVENTS: &str = "(no date — today's events unknown)";
pub const SCENE_BLOCK_NO_TRACKER: &str = "(no scene tracker yet — first turn)";

/// T4 overflow marker (fixed chrome, ADJ-2): own line, N derived from
/// the source order — deterministic, no wall clock.
fn scene_block_overflow(n: usize, noun: &str) -> String {
    format!("  (+{n} more {noun}, bounded)")
}

/// T4 §1.3 renderer (the PURE builder): query → filter → cap →
/// fixed-template format. Every world value is a live typed-DAL read
/// (ADJ-3: no raw SQL); every list preserves its source's ORDER BY
/// (characters by id, owned items by owned_id, events by
/// scheduled_date+event_id — all deterministic, §5 rule 2). The
/// tracker section comes from the wired-pipeline artifact argument
/// (never a constant); `None` (turn 1) renders the fixed marker.
///
/// DAL errors panic (the driver's established pattern — the signature
/// returns `String`, not `Result`; a failed read over a seeded world
/// is a test bug). No script/prompt/day parameter reaches the builder
/// (§2.1 rule 4): only store state + the tracker argument can
/// influence the output.
pub fn render_scene_block(store: &Store, tracker: Option<QueuedTracker>) -> String {
    let mut out = String::new();
    out.push_str(SCENE_BLOCK_HEADER);
    out.push('\n');

    // --- active PCs: list_characters (ORDER BY id), kind-filtered, capped.
    // The ONLY whole-table read — its RESULT is immediately kind-
    // filtered + capped (O(active scene), never O(all ids), §1.4).
    out.push_str("active PCs:\n");
    let pcs: Vec<_> = characters::list_characters(store, None, None)
        .expect("list_characters for the scene block")
        .into_iter()
        .filter(|record| record.kind == "pc")
        .collect();
    if pcs.is_empty() {
        out.push_str(SCENE_BLOCK_NO_PCS);
        out.push('\n');
    } else {
        for (idx, record) in pcs.iter().enumerate() {
            if idx == SCENE_BLOCK_MAX_PCS {
                out.push_str(&scene_block_overflow(
                    pcs.len() - SCENE_BLOCK_MAX_PCS,
                    "PCs",
                ));
                out.push('\n');
                break;
            }
            out.push_str(&format!("- {} — {}\n", record.id, record.label));
        }
    }

    // --- inventory: per rendered PC, list_owned_by_owner (ORDER BY
    // owned_id), capped per PC. Zero items renders the §1.3 per-PC
    // empty marker; no PCs rendered ⇒ header only.
    out.push_str("inventory:\n");
    for record in pcs.iter().take(SCENE_BLOCK_MAX_PCS) {
        let owned = items::list_owned_by_owner(store, record.id.as_str())
            .expect("list_owned_by_owner for the scene block");
        if owned.is_empty() {
            out.push_str("  (empty)\n");
            continue;
        }
        for (idx, item) in owned.iter().enumerate() {
            if idx == SCENE_BLOCK_MAX_ITEMS_PER_PC {
                out.push_str(&scene_block_overflow(
                    owned.len() - SCENE_BLOCK_MAX_ITEMS_PER_PC,
                    "items",
                ));
                out.push('\n');
                break;
            }
            out.push_str(&format!(
                "  - {} (catalog {} ×{})\n",
                item.owned_id, item.catalog_ref, item.qty
            ));
        }
    }

    // --- time/date: get_current_day is the ONLY date source (§5 rule
    // 5 — the wired day 7 / seeded event days never feed this field).
    out.push_str("time/date:\n");
    let current_day = get_current_day(store).expect("get_current_day for the scene block");
    match current_day {
        Some(day) => {
            out.push_str(&format!("day {day}\n"));
        }
        None => {
            out.push_str(SCENE_BLOCK_NO_DATE);
            out.push('\n');
        }
    }

    // --- today's events: ONLY when play state is Some(day) (the day
    // is a valid input — a bad day number is a test bug); day-scoped
    // query (ORDER BY scheduled_date, event_id), capped. None ⇒ the
    // fixed no-date marker, NO query.
    out.push_str("today's events:\n");
    if let Some(day) = current_day {
        let scheduled = Date::try_from_day_number(day).expect("play-state day is a valid date");
        let events = list_events_scheduled_between(store, scheduled, scheduled)
            .expect("list_events_scheduled_between for the scene block");
        if events.is_empty() {
            out.push_str(SCENE_BLOCK_NO_EVENTS);
            out.push('\n');
        } else {
            for (idx, event) in events.iter().enumerate() {
                if idx == SCENE_BLOCK_MAX_EVENTS {
                    out.push_str(&scene_block_overflow(
                        events.len() - SCENE_BLOCK_MAX_EVENTS,
                        "events",
                    ));
                    out.push('\n');
                    break;
                }
                out.push_str(&format!(
                    "- {} (day {}, {:?})\n",
                    event.event_id,
                    event.scheduled_date.day_number(),
                    event.status()
                ));
            }
        }
    } else {
        out.push_str(SCENE_BLOCK_NO_EVENTS);
        out.push('\n');
    }

    // --- scene tracker: the latest join artifact verbatim (§6.1);
    // the artifact's `day` (e.g. the wired inputs' 7) renders ONLY
    // inside this section — never mixed with the calendar day (§5
    // rule 5). No artifact yet (turn 1) ⇒ the fixed marker.
    out.push_str("scene tracker:\n");
    match tracker {
        None => {
            out.push_str(SCENE_BLOCK_NO_TRACKER);
            out.push('\n');
        }
        Some(queued) => {
            out.push_str(&format!(
                "scene tracker (pass {}, day {}):\n",
                queued.pass_id, queued.day
            ));
            let t = &queued.tracker;
            out.push_str(&format!("time {}\n", t.time));
            out.push_str(&format!("location {}\n", t.location));
            out.push_str(&format!("weather {}\n", t.weather));
            out.push_str(&format!(
                "topics: primary={} tone={} theme={}\n",
                t.topics.primary_topic, t.topics.emotional_tone, t.topics.interaction_theme
            ));
            for (idx, character) in t.characters.iter().enumerate() {
                if idx == SCENE_BLOCK_MAX_TRACKER_CHARS {
                    out.push_str(&scene_block_overflow(
                        t.characters.len() - SCENE_BLOCK_MAX_TRACKER_CHARS,
                        "characters",
                    ));
                    out.push('\n');
                    break;
                }
                out.push_str(&format!(
                    "- {}: outfit {}; {}\n",
                    character.name, character.outfit, character.posture_and_interaction
                ));
            }
        }
    }
    out
}

/// T4 provider factory (§2.2): each runner supplies a closure over
/// ITS OWN stash type (scripted: the `(pass_id, WiredTurnReport)`
/// stash; live: the `JoinRecord` stash); the factory renders the
/// block FRESH on every call — gm_loop rebuilds it at the top of
/// every turn (§3.2). One factory, no type coupling between the two
/// stash shapes.
pub fn scene_block_provider<L>(store: &Store, latest_tracker: L) -> impl FnMut() -> String
where
    L: Fn() -> Option<QueuedTracker>,
{
    move || render_scene_block(store, latest_tracker())
}

/// The GM loop over the [`Transport`] seam (D3): runs the WHOLE
/// scripted story — one GM turn per script entry, each turn a round
/// loop (model call → tool calls → model call → … → narration or
/// budget) — with the D4 join hook invoked after EVERY completed turn
/// (turn index 0-based). Transport-agnostic and config-injected: T3's
/// live tier reuses this over the product's HTTP transport unchanged
/// (scripted mode
/// passes placeholder URL/model — [`FakeTransport`] ignores the URL;
/// scripted queue exhaustion surfaces as the named
/// `LlmError::Transport("fake transport exhausted")` panic, never
/// silent).
///
/// Tool execution is REAL: every non-degraded call executes against
/// the spawned child + real store (`child`), so the tool trace is live
/// data. Degradations ([`Degradation`]) are recorded per turn while
/// the loop CONTINUES (the error tool-result rides back per protocol).
/// The join hook's `Err` is a hard test failure (panic) — it carries
/// the wired turn + embedding write (D4), which must succeed for the
/// run to be meaningful.
///
/// Wire format: OpenAI chat-completions-with-tools, built test-side
/// (LlmClient stays text-only): `{model, messages, tools,
/// tool_choice: "auto"}`; response parsed as `choices[0].message` →
/// `{content, tool_calls}`; each executed call appends
/// `{role: "tool", tool_call_id, content}`.
#[allow(clippy::too_many_arguments)]
pub async fn gm_loop<J, F, M, S>(
    transport: &dyn Transport,
    url: &str,
    model: &str,
    tools: &[Value],
    budgets: GmBudgets,
    script: &[String],
    child: &mut M,
    mut join: J,
    mut scene_block: S,
) -> GmRunReport
where
    J: FnMut(usize, GmTurnReport) -> F,
    F: Future<Output = Result<(), String>>,
    M: GmMcp,
    S: FnMut() -> String,
{
    let mut messages: Vec<Value> = Vec::new();
    let mut turns: Vec<GmTurnReport> = Vec::new();
    let mut tool_calls_made = 0usize;
    let mut run_termination = Termination::SceneComplete;

    for (turn_idx, prompt) in script.iter().enumerate() {
        // Turn budget (D3): GM turns reaching the budget end the run —
        // remaining script turns are dropped.
        if turn_idx >= budgets.max_turns {
            run_termination = Termination::TurnBudgetExhausted;
            break;
        }
        // T4 §6.6 scene block: rebuild the bounded block EVERY turn and
        // keep it as ONE system message at messages[0] (§3.2 — replace
        // when the head is already system, else insert at 0; the block
        // is authoritative state, never conversation history, and the
        // transcript flattener skips system messages).
        let sys = json!({"role": "system", "content": scene_block()});
        let head_is_system = messages
            .first()
            .and_then(|m| m.get("role"))
            .and_then(Value::as_str)
            == Some("system");
        if head_is_system {
            messages[0] = sys;
        } else {
            messages.insert(0, sys);
        }
        messages.push(json!({"role": "user", "content": prompt}));
        let turn = gm_turn(
            transport,
            url,
            model,
            tools,
            budgets.max_tool_calls,
            &mut messages,
            &mut tool_calls_made,
            child,
        )
        .await;

        let report = GmTurnReport {
            transcript: flatten_transcript(&messages),
            messages: messages.clone(),
            tool_trace: turn.0,
            narration: turn.1,
            termination: turn.2,
            degradations: turn.3,
        };

        // The D4 join: runs AFTER this GM turn and BEFORE the next
        // turn's GM loop starts (ordering is load-bearing for the
        // recall-continuity pin). `Err` ⇒ hard failure.
        if let Err(e) = join(turn_idx, report.clone()).await {
            panic!("story join failed after GM turn {}: {e}", turn_idx + 1);
        }

        let stopped = turn.2 == Termination::ToolBudgetExhausted;
        turns.push(report);
        if stopped {
            run_termination = Termination::ToolBudgetExhausted;
            break;
        }
    }

    GmRunReport {
        turns,
        termination: run_termination,
    }
}

/// ONE GM turn's round loop (inside [`gm_loop`]): model call → execute
/// tool calls (real child) → repeat until narration (SceneComplete) or
/// the tool budget stops the turn (ToolBudgetExhausted). Returns
/// `(tool_trace, narration, termination, degradations)`.
#[allow(clippy::too_many_arguments)]
async fn gm_turn<M: GmMcp>(
    transport: &dyn Transport,
    url: &str,
    model: &str,
    tools: &[Value],
    max_tool_calls: usize,
    messages: &mut Vec<Value>,
    tool_calls_made: &mut usize,
    child: &mut M,
) -> (
    Vec<ToolTraceEntry>,
    Option<String>,
    Termination,
    Vec<Degradation>,
) {
    let mut tool_trace: Vec<ToolTraceEntry> = Vec::new();
    let mut degradations: Vec<Degradation> = Vec::new();
    let known = catalog_names(tools);

    loop {
        // OpenAI chat-completions-with-tools request, built test-side
        // (D3): name/schema passed THROUGH from the live catalog.
        let body = json!({
            "model": model,
            "messages": messages,
            "tools": tools,
            "tool_choice": "auto",
        });
        let req = HttpRequest {
            url: url.to_string(),
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: body.to_string(),
        };
        let resp = transport.post(req).await.unwrap_or_else(|e| {
            panic!(
                "GM transport call failed (scripted queue exhaustion \
                 surfaces here as the named error): {e}"
            )
        });
        let resp_body = resp.body.clone();
        assert_eq!(resp.status, 200, "non-2xx GM response: {resp_body}");
        let parsed: Value = serde_json::from_str(&resp_body)
            .unwrap_or_else(|e| panic!("GM response must be JSON ({resp_body}): {e}"));
        let message = parsed
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
            .and_then(|choice| choice.get("message"))
            .cloned()
            .unwrap_or_else(|| panic!("GM response has no choices[0].message: {resp_body}"));
        // The assistant message rides the history VERBATIM (raw shape
        // resubmitted on the next round — OpenAI protocol).
        messages.push(message.clone());

        let content = message
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_string);
        let tool_calls = message
            .get("tool_calls")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        // Narration (no tool_calls) ⇒ SceneComplete (D3).
        if tool_calls.is_empty() {
            return (
                tool_trace,
                content,
                Termination::SceneComplete,
                degradations,
            );
        }

        let mut stopped = false;
        for call in &tool_calls {
            let id = call.get("id").and_then(Value::as_str).unwrap_or_default();
            let name = call["function"]["name"].as_str().unwrap_or_default();
            let args_raw = call["function"]["arguments"]
                .as_str()
                .unwrap_or_default()
                .to_string();

            // Tool budget (D3): checked before EACH call; the call
            // that would exceed it is not executed. Every issued call
            // counts (executed OR degraded) — no runaway loops.
            if *tool_calls_made >= max_tool_calls {
                stopped = true;
                break;
            }
            *tool_calls_made += 1;

            match serde_json::from_str::<Value>(&args_raw) {
                Ok(args) => {
                    if !known.iter().any(|n| n == name) {
                        degradations.push(Degradation::UnknownTool);
                    }
                    // The CHILD is the authority on tool existence:
                    // unknown names still ride to it and come back as
                    // the verbatim "unknown MCP tool" McpError.
                    let (text, is_error) = match child.call_tool(name, args) {
                        Ok(text) => (text, false),
                        Err(err) => (err, true),
                    };
                    tool_trace.push(ToolTraceEntry {
                        tool: name.to_string(),
                        arguments: serde_json::from_str(&args_raw)
                            .unwrap_or_else(|_| Value::String(args_raw.clone())),
                        result_verbatim: text.clone(),
                        is_error,
                    });
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": id,
                        "content": text,
                    }));
                }
                Err(e) => {
                    // Malformed args: no child call possible — the
                    // driver synthesizes the error text (deterministic)
                    // and the loop CONTINUES (D3: degradation is NOT a
                    // termination).
                    degradations.push(Degradation::MalformedToolArgs);
                    let text = format!("invalid tool arguments for {name}: {e}");
                    tool_trace.push(ToolTraceEntry {
                        tool: name.to_string(),
                        arguments: Value::String(args_raw.clone()),
                        result_verbatim: text.clone(),
                        is_error: true,
                    });
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": id,
                        "content": text,
                    }));
                }
            }
        }
        if stopped {
            return (
                tool_trace,
                None,
                Termination::ToolBudgetExhausted,
                degradations,
            );
        }
        // Otherwise: next model round (the loop continues).
    }
}

// --- D4: the §9 join side (wired-turn helpers) --------------------------------

/// Test env lookup (mirrors wiring.rs `env_from`): a fixed map — the
/// default path never touches the process environment (D6).
pub fn env_from(vars: &[(&'static str, &'static str)]) -> EnvFn {
    let vars: Vec<(String, String)> = vars
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    Arc::new(move |name: &str| {
        vars.iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
            .ok_or(std::env::VarError::NotPresent)
    })
}

/// One profile "p" wired to BOTH pipeline roles (summary + tracker) —
/// the wiring.rs registry fixture mirrored for the story tier.
/// FakeTransport ignores the URL, so the endpoint is a placeholder.
pub fn story_registry() -> Arc<Registry> {
    let mut config = LlmConfig::default();
    config.profiles.insert(
        "p".to_string(),
        Profile {
            base_url: "http://x/v1".to_string(),
            model: "m".to_string(),
            format: WireFormat::Chat,
            api_key_env: Some("TEST_KEY".to_string()),
            source: None,
            fallback: vec![],
            params: None,
        },
    );
    config.roles.insert(Role::Summarization, "p".to_string());
    config.roles.insert(Role::SceneTracker, "p".to_string());
    Arc::new(Registry::new(config).expect("registry"))
}

/// The wired-turn LlmClient over the shared scripted transport (D4):
/// env fixture + registry fixture + the ONE [`FakeTransport`] the GM
/// loop and the pipeline share (the driver controls operation order,
/// so FIFO serving is deterministic).
pub fn test_client(transport: Arc<FakeTransport>) -> LlmClient {
    LlmClient::with_env(
        env_from(&[("TEST_KEY", "secret")]),
        story_registry(),
        transport,
    )
}

/// The wired-turn inputs (D4): mirrors wiring.rs `wired_inputs` with
/// the story tier's pins — day 7 (pass-injected constant, no wall
/// clock), frozen scope anchor `scope.town.cairnhold`, the
/// `scene_tracker` + `pc_state` slots, no queued tracker, no
/// authoritative items, empty recall (recall_phase fills).
pub fn wired_inputs() -> AssemblyInputs {
    let mut slot_values = BTreeMap::new();
    slot_values.insert(
        "scene_tracker".to_string(),
        "dusk, the gate, rain".to_string(),
    );
    slot_values.insert(
        "pc_state".to_string(),
        "healthy, carrying a cargo manifest".to_string(),
    );
    AssemblyInputs {
        config_name: "narration".to_string(),
        role: Role::Summarization,
        audience: Visibility::Gm,
        day: 7,
        scope: Some("scope.town.cairnhold".to_string()),
        slot_values,
        queued_tracker: None,
        authoritative: vec![],
        recall_items: vec![],
    }
}

/// The shared journal: ONE constant-clock journal root per story run
/// (D3/D6 — sidecars are per-pass-id; the fixed "t0" clock removes
/// wall time). The root is created on demand; a subdir of the TempParent
/// keeps teardown automatic.
pub fn story_journal(parent: &TempParent) -> Journal {
    let root = parent.path().join("journal");
    fs::create_dir_all(&root).expect("create journal root");
    Journal::with_clock(&root, || "t0".to_string())
}

/// The canned summary text for one wired turn (1-based) — the chronicle
/// verbatim pin asserts THIS string, and the canned pipeline response
/// below serves it: one source of truth.
pub fn summary_text(turn: usize) -> String {
    format!("The gatekeeper weighs the wagon train's manifest at the Cairnhold gate, turn {turn}.")
}

/// A schema-conforming tracker model output (as a JSON string) —
/// mirrors wiring.rs `tracker_value()`'s shape (time/location/weather/
/// topics/characters); the tracker stage schema-validates it.
pub fn tracker_value() -> Value {
    json!({
        "time": "dusk",
        "location": "the gate",
        "weather": "rain",
        "topics": {
            "primaryTopic": "the cargo manifest",
            "emotionalTone": "wary",
            "interactionTheme": "inspection"
        },
        "characters": [
            {
                "name": "gate-keeper",
                "outfit": "oiled leather",
                "postureAndInteraction": "keeps the ledger close"
            }
        ]
    })
}

/// The TWO canned pipeline responses for one wired turn (1-based), in
/// step order: summary (step_seq 0), then tracker (step_seq 1) — the
/// pipeline ALWAYS calls summary then tracker (wiring.rs pin (a):
/// exactly two transport calls per wired turn).
pub fn wired_responses(turn: usize) -> Vec<Value> {
    vec![
        json!({ "choices": [{ "message": { "content": summary_text(turn) } }] }),
        json!({
            "choices": [{ "message": { "content": tracker_value().to_string() } }]
        }),
    ]
}

/// Canned GM model response: ONE tool call (OpenAI
/// chat-completions-with-tools shape; `arguments` is the JSON STRING
/// the wire format requires — the driver parses it back).
pub fn gm_tool_call_response(id: &str, tool: &str, arguments: Value) -> Value {
    json!({
        "choices": [{
            "message": {
                "content": null,
                "tool_calls": [{
                    "id": id,
                    "type": "function",
                    "function": {
                        "name": tool,
                        "arguments": arguments.to_string(),
                    },
                }],
            },
        }],
    })
}

/// Canned GM model response: narration (no tool_calls) ⇒
/// [`Termination::SceneComplete`].
pub fn gm_narration_response(text: &str) -> Value {
    json!({
        "choices": [{ "message": { "content": text, "tool_calls": null } }],
    })
}

/// The D4 join for ONE GM turn: run the REAL wired turn over the
/// shared transport seam, then write the promoted summary's embedding
/// (D4: `promote_turn_summary` writes the tier-1 row but NO embedding
/// — without this write, recall never surfaces it and the
/// turn-N+1 recall-continuity pin fails). Ordering contract: the
/// caller runs this AFTER GM turn N and BEFORE GM turn N+1 starts.
pub async fn join_turn(
    store: &Store,
    client: &LlmClient,
    journal: &Journal,
    registry: &Registry,
    pass_id: &str,
    transcript: Vec<ChatMsg>,
) -> Result<WiredTurnReport, PipelineError> {
    let wired = run_wired_turn(
        store,
        client,
        journal,
        registry,
        pass_id,
        wired_inputs(),
        transcript,
    )
    .await?;
    put_embedding(
        store,
        UnitKind::Summary,
        &summary_id_for(pass_id, 0),
        &content_hash_of(&wired.turn.summary),
        &[0.5, 0.5],
    )
    .map_err(|e| {
        PipelineError::StageFailed(serious_tavern::flow::FlowError::StageFailed {
            step: "put_embedding",
            message: e.to_string(),
        })
    })?;
    Ok(wired)
}

// --- D5: artifact collector (hard assertions) ---------------------------------

/// One turn's collected artifacts (D5): the GM turn's report fields
/// PLUS the store-side observations — the chronicle rows for this pass
/// (EXACTLY 2 per pass: `{pass}#0` summary, `{pass}#1` tracker, with
/// verbatim content) and the wired turn's recall items (the D4
/// promoted-summary presence pin rides on these). Pure data: the
/// collector asserts nothing itself — the story file pins.
pub struct TurnArtifacts {
    pub pass_id: String,
    pub tool_trace: Vec<ToolTraceEntry>,
    pub narration: Option<String>,
    pub termination: Termination,
    pub degradations: Vec<Degradation>,
    pub chronicle_rows: Vec<ChronicleRecord>,
    pub recall_items: Vec<RecallItem>,
}

/// Collect one turn's artifacts (D5): queries the chronicle with the
/// default filter and narrows to `pass_id` client-side (RecordFilter
/// has no pass_id field — the wiring.rs `all_rows` pattern), then
/// pairs the GM report with the wired turn's recall items.
pub fn collect_turn_artifacts(
    store: &Store,
    pass_id: &str,
    report: &GmTurnReport,
    wired: &WiredTurnReport,
) -> Result<TurnArtifacts, chronicle::ChronicleError> {
    let chronicle_rows = chronicle::query(store, &RecordFilter::default(), None)?
        .into_iter()
        .filter(|row| row.pass_id == pass_id)
        .collect();
    Ok(TurnArtifacts {
        pass_id: pass_id.to_string(),
        tool_trace: report.tool_trace.clone(),
        narration: report.narration.clone(),
        termination: report.termination,
        degradations: report.degradations.clone(),
        chronicle_rows,
        recall_items: wired.recall_items.clone(),
    })
}

// --- D7: canned S1-style story seeding ----------------------------------------

/// Seed the test-side story world (D7): the materialized pack roster
/// has NO tracker, so the driver seeds through the server dal:
/// 1. `rule.tracker.readiness` under `rule.mod.cairnhold` (the
///    `rule.tracker.*` id segment ⇒ Tracker kind),
/// 2. `char.npc.gate-keeper` — kind "npc" (== the id kind segment),
///    Campaign provenance, stats `{"rule.tracker.readiness": 3}`
///    (`validate_stats`-compliant: `rule.tracker.*` keys, numeric
///    values).
///
/// Then `store.commit` (durable on return — the MCP child readers see
/// the rows through the store file).
pub fn seed_story_world(store: &Store) {
    rules::create_entry(
        store,
        &entity_id("rule.tracker.readiness"),
        &entity_id("rule.mod.cairnhold"),
        &json!({
            "label": "Gate readiness",
            "question": "May the wagon train pass the gate?",
            "procedure": "Weigh the manifest against the gatekeeper's conditions.",
        }),
        &[],
        rules::Provenance::Campaign,
    )
    .expect("seed rule.tracker.readiness");
    characters::create_character(
        store,
        &entity_id("char.npc.gate-keeper"),
        "npc",
        characters::Provenance::Campaign,
        None,
        "Gate Keeper",
        &json!({"role": "keeper of the Cairnhold gate"}),
        &json!({"rule.tracker.readiness": 3}),
        None,
        None,
        None,
    )
    .expect("seed char.npc.gate-keeper");
    store
        .commit("story loop pins: seed world")
        .expect("commit seeded world");
}

// --- T5-D4: seed exports (server-side state/dal surfaces only — no raw SQL) --

/// T5-D4: thin wrapper over `calendar::init_play_state` + commit (S3;
/// keeps the seeding surface uniform). Every seed export COMMITS before
/// returning (durable on return — the MCP children spawned afterwards
/// see the rows through the store file; T2 ordering contract).
pub fn seed_calendar_day(store: &Store, day: i64) {
    init_play_state(store, day).expect("seed calendar play state");
    store
        .commit("story seeds: calendar day")
        .expect("commit seeded calendar day");
}

/// T5-D4: the runtime event row for `event.story.caravan-arrival`,
/// mirroring the fixture pack's `events.json` VERBATIM (D2: pack event
/// templates are NOT materialized — campaign/story_materialize.rs — so
/// the test creates the runtime record). The scope anchor is live from
/// the materialized pack (`scope.town.cairnhold` — the create-time
/// liveness gate passes). Commits before returning.
pub fn seed_fair_event(store: &Store) {
    let scheduled_date = Date::try_from_day_number(101).expect("day 101 is a valid date");
    create_event(
        store,
        &EventRecord {
            event_id: entity_id("event.story.caravan-arrival"),
            scope_anchor: entity_id("scope.town.cairnhold"),
            scheduled_date,
            window_start: None,
            window_end: None,
            player_agreed: false,
            undecided: false,
            world_event: false,
            visibility: Visibility::Player,
            prereqs: Vec::new(),
            resource_reqs: Vec::new(),
        },
    )
    .expect("seed event.story.caravan-arrival");
    store
        .commit("story seeds: caravan fair event")
        .expect("commit seeded fair event");
}

/// T4: the scene-block world seed — one active PC + one owned item on
/// that PC (seeded IN ADDITION to `seed_story_world`; the base is
/// untouched). Ordering: the CHARACTER FIRST — `create_owned_item`
/// gates `owner_id` against a LIVE `char.*` row. Provenance is
/// Campaign (a story-tier record, not a baseline pack row); body/stats
/// are empty objects (the create-time gates are grammar checks only).
/// Commits before returning (uniform seed contract).
pub fn seed_scene_block_world(store: &Store) {
    let pc_id = entity_id("char.pc.test-wagoner");
    characters::create_character(
        store,
        &pc_id,
        "pc",
        characters::Provenance::Campaign,
        None,
        "Test Wagoner",
        &json!({}),
        &json!({}),
        None,
        None,
        None,
    )
    .expect("seed the scene-block PC");
    items::create_owned_item(
        store,
        &entity_id("item.owned.hemp-rope-test"),
        &entity_id("item.catalog.hemp-rope"),
        1,
        &pc_id,
        None,
    )
    .expect("seed the scene-block owned item");
    store
        .commit("story seeds: scene block world")
        .expect("commit seeded scene block world");
}

/// T5-D4: the S4 NPC world (D3 seed plan VERBATIM; S5's continuity
/// story REUSES these as the planted facts). Seeded IN ADDITION to
/// `seed_story_world` (the base — untouched; T2 pins depend on it).
///
/// Ordering: BELIEFS FIRST — `create_edge` gates `belief_ref` against
/// LIVE belief rows:
/// 1. two beliefs — `belief.hold.mera-tobin-strict` (Mera holds
///    "Tobin is strict", stance Held) and `belief.hold.tobin-rule-unfair`
///    (Tobin holds "Mera's rule is unfair", stance Disbelieved);
///    scope_anchor None, visibility Player (T1 decision 7).
/// 2. two edges — `rel.edge.mera-tobin` ("Mera–Tobin rivalry" —
///    intentional EN DASH U+2013, mera→tobin, directed, kind `rivals`,
///    strength Some(-2), belief_ref the first belief) and
///    `rel.edge.mera-guild` ("Mera's guild membership", mera→
///    org.faction.caravan-guild, directed, kind `member`, no strength,
///    no belief_ref). Endpoint liveness gates pass: the pack chars/org
///    are materialized.
/// 3. two rep records — `rep.char.mera-guild`, `rep.char.tobin-guild`
///    (both faction `org.faction.caravan-guild`, Player).
/// 4. the standing-delta seed pair (T1 decision 5: "the derived-standing
///    projection is exercised by T5 with chronicle-backed deltas"): the
///    EVIDENCE chronicle record at (story_npc_reaction_seed, 0) FIRST,
///    then the `rep.standing` delta on `rep.char.mera-guild` (+2,
///    authored) — `standing_of` sums the deltas and its evidence gate
///    requires the causing row LIVE at (pass_id, step_seq); evidence-
///    first is safe regardless of when the gate runs.
///
/// Commits before returning.
pub fn seed_npc_world(store: &Store) {
    let mera = entity_id("char.npc.mera-vale");
    let tobin = entity_id("char.npc.tobin-crag");
    let guild = entity_id("org.faction.caravan-guild");

    // 1. Beliefs FIRST (the edge belief_ref gate needs live rows).
    create_belief(
        store,
        &entity_id("belief.hold.mera-tobin-strict"),
        &BeliefSubject::Char(entity_id("char.npc.tobin-crag")),
        &mera,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("seed belief.hold.mera-tobin-strict");
    create_belief(
        store,
        &entity_id("belief.hold.tobin-rule-unfair"),
        &BeliefSubject::Char(entity_id("char.npc.mera-vale")),
        &tobin,
        BeliefStance::Disbelieved,
        None,
        Visibility::Player,
    )
    .expect("seed belief.hold.tobin-rule-unfair");

    // 2. Edges (after beliefs — belief_ref resolves against live rows).
    create_edge(
        store,
        &entity_id("rel.edge.mera-tobin"),
        "Mera–Tobin rivalry",
        &mera,
        &tobin,
        true,
        "rivals",
        Some(-2),
        "player",
        None,
        Some(&entity_id("belief.hold.mera-tobin-strict")),
        &[],
    )
    .expect("seed rel.edge.mera-tobin");
    create_edge(
        store,
        &entity_id("rel.edge.mera-guild"),
        "Mera's guild membership",
        &mera,
        &guild,
        true,
        "member",
        None,
        "player",
        None,
        None,
        &[],
    )
    .expect("seed rel.edge.mera-guild");

    // 3. Rep records (both faction the caravan guild).
    create_rep(
        store,
        &entity_id("rep.char.mera-guild"),
        &mera,
        &guild,
        Visibility::Player,
    )
    .expect("seed rep.char.mera-guild");
    create_rep(
        store,
        &entity_id("rep.char.tobin-guild"),
        &tobin,
        &guild,
        Visibility::Player,
    )
    .expect("seed rep.char.tobin-guild");

    // 4. Standing-delta seed pair: EVIDENCE row first (the delta's
    //    evidence gate requires it LIVE at (pass_id, step_seq)), then
    //    the delta itself (payload EXACTLY the dal parse shape — delta
    //    nonzero, provenance parses; extra keys tolerated).
    chronicle::append(
        store,
        &ChronicleRecord {
            pass_id: "story_npc_reaction_seed".to_string(),
            step_seq: 0,
            day: 0,
            scope: "scope.town.cairnhold".to_string(),
            rtype: "story.seed".to_string(),
            payload: json!({"note": "T5 seed evidence for the rep.standing delta"}),
            visibility: Visibility::Player,
            provenance: chronicle::Provenance::Authored,
        },
    )
    .expect("seed standing-delta evidence record");
    chronicle::append(
        store,
        &ChronicleRecord {
            pass_id: "story_npc_reaction_seed".to_string(),
            step_seq: 1,
            day: 0,
            scope: "scope.town.cairnhold".to_string(),
            rtype: "rep.standing".to_string(),
            payload: json!({
                "rep": "rep.char.mera-guild",
                "delta": 2,
                "evidence": {"pass_id": "story_npc_reaction_seed", "step_seq": 0},
                "provenance": "authored",
            }),
            visibility: Visibility::Player,
            provenance: chronicle::Provenance::Authored,
        },
    )
    .expect("seed rep.standing delta record");

    store
        .commit("story seeds: npc world")
        .expect("commit seeded npc world");
}
