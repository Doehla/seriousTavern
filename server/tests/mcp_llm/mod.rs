//! Shared helpers for the MCP × local-LLM integration suites (0012).
//!
//! Pins the suite's invariants (design brief `docs/tasks/0012-notes.md`):
//!
//! 1. Wire types are the MINIMAL OpenAI chat-completions tool-calling
//!    subset (design 2): `Option` fields + `skip_serializing_if`, no
//!    unconsumed fields — serde ignores unknown fields, so full
//!    responses still parse.
//! 2. One async model-backend seam serves both tiers (design 3):
//!    `ScriptedBackend` (canned JSON, zero network) in T1/T2 and
//!    `LiveBackend` (T3, reqwest HTTP POST to `{base}/chat/completions`)
//!    plug into the same trait. Hand-rolled `BoxFuture` trait
//!    (no async-trait in the lockfile) — the `Transport` pattern
//!    (server/src/llm/transport.rs).
//! 3. The loop driver (design 4) treats turn-budget exhaustion as a
//!    NAMED `Ok` outcome, never an error; tool `isError` text rides
//!    back verbatim as a `role: "tool"` message and the loop continues
//!    (the manager's verbatim-passthrough contract).
//! 4. Error layering: `BackendError` (model-side) and
//!    `McpManagerError` (MCP-side) never mix — the loop wraps both
//!    into `LoopError`.
//! 5. Expected values are NEVER hardcoded: the verbatim pins compute
//!    store truth through the same query surface the tools use
//!    (mcp_spawn.rs / mcp_calendar.rs convention).
//! 6. Deterministic: zero network in the default run (the probe
//!    helper is env-injected and its T1 test never reaches the
//!    network; T3's live tier is the SOLE network exception, gated on
//!    `ST_LLM_TEST_BASE_URL`), no wall-clock-dependent assertions —
//!    every timeout is a bounded I/O gate, never an assertion input;
//!    temp stores are pid+counter+label unique and removed on drop, so
//!    the suite passes repeatedly under cargo's parallel test threads.
//!
//! T2 (0012) extends this module with the per-domain fixture seeders
//! (`seed_rules` … `seed_narrative`, design D4 — same seed→drop→
//! spawn contract as [`seed_calendar`]) and the generalized binary
//! locator / manager builders (`bin_for`, `manager_for`,
//! `manager_for_domains`, design D3 — the `ST_MCP_<KEY>_BIN` env
//! overrides keep the T1 `ST_MCP_CALENDAR_BIN` name exactly).
//!
//! T3 (0012) adds the live tier's infrastructure: [`LiveBackend`]
//! (the third `ModelBackend` impl, bounded by
//! [`LIVE_CHAT_TIMEOUT_SECS`]) and [`live_tier`] — the env probe plus
//! an unconditional bounded reachability GET, so "endpoint set but
//! down" skips GREEN (warning + `None`) even on the no-I/O
//! `ST_LLM_TEST_MODEL` path. The gate contract: unset/empty
//! `ST_LLM_TEST_BASE_URL` → skip before any I/O; `ST_LLM_TEST_MODEL`
//! set → pass-through (the T1-pinned probe contract, unedited).
//!
//! Dead-code hygiene: every helper here is exercised by the test
//! binary (`mcp_llm_tool_loop.rs`) — each test file is its own binary,
//! so an unused helper would fail the clippy `-D warnings` gate. No
//! `#[allow(dead_code)]` anywhere. The live-only items
//! ([`LiveBackend`], [`live_tier`], [`LIVE_CHAT_TIMEOUT_SECS`]) are
//! referenced by live test functions that ALWAYS COMPILE — the skip is
//! a runtime event (`let Some(ep) = ... else { return; }`), so every
//! binary always sees the references and the gate stays quiet.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::Serialize;
use serde_json::{Value, json};

use rmcp::model::{CallToolRequestParams, CallToolResult};
use serious_tavern::llm::transport::BoxFuture;
use serious_tavern::mcp::{
    McpDomain, McpManagerError, McpServerEntry, McpServerManager, ToolListing,
};

// --- wire types: minimal OpenAI chat-completions shapes (design 2) ----------

/// Message role, OpenAI spelling (snake_case).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireRole {
    System,
    User,
    Assistant,
    Tool,
}

/// One chat message. `content` is null/absent on assistant tool-call
/// turns; `tool_calls` on assistant turns only; `tool_call_id` on
/// `role: "tool"` turns only.
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct WireMessage {
    pub role: WireRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<WireToolCall>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl WireMessage {
    pub fn system(content: &str) -> Self {
        Self {
            role: WireRole::System,
            content: Some(content.to_string()),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    pub fn user(content: &str) -> Self {
        Self {
            role: WireRole::User,
            content: Some(content.to_string()),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    /// An assistant turn carrying tool calls and NO content (OpenAI
    /// sends `content: null` or omits it — we omit).
    pub fn assistant_tool_calls(tool_calls: Vec<WireToolCall>) -> Self {
        Self {
            role: WireRole::Assistant,
            content: None,
            tool_calls: Some(tool_calls),
            tool_call_id: None,
        }
    }

    /// The `role: "tool"` result message feeding a tool call back.
    pub fn tool_result(tool_call_id: &str, content: &str) -> Self {
        Self {
            role: WireRole::Tool,
            content: Some(content.to_string()),
            tool_calls: None,
            tool_call_id: Some(tool_call_id.to_string()),
        }
    }
}

/// One assistant tool call. `arguments` is a JSON-ENCODED STRING
/// (OpenAI's wire shape), not a nested object — the loop driver parses
/// it before dispatch (design 4).
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct WireToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub function: WireFunction,
}

impl WireToolCall {
    /// Constructor filling the `"function"` discriminator.
    pub fn new(id: &str, name: &str, arguments: &str) -> Self {
        Self {
            id: id.to_string(),
            kind: "function".to_string(),
            function: WireFunction {
                name: name.to_string(),
                arguments: arguments.to_string(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct WireFunction {
    pub name: String,
    pub arguments: String,
}

/// A function tool offered to the model (OpenAI `tools[]` shape).
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct WireTool {
    #[serde(rename = "type")]
    pub kind: String,
    pub function: WireToolFunction,
}

#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct WireToolFunction {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// JSON Schema object — the rmcp tool's `input_schema` passes
    /// through UNTOUCHED (design 5).
    pub parameters: Value,
}

/// The chat-completions request: Serialize-only (the loop and both
/// backends only ever SEND this shape).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<WireMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<WireTool>>,
}

/// The chat-completions response: Deserialize-only. Unknown fields
/// (e.g. `finish_reason`) are ignored by serde — full OpenAI responses
/// parse (design 2).
#[derive(Debug, Clone, serde::Deserialize)]
pub struct ChatResponse {
    pub choices: Vec<WireChoice>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct WireChoice {
    pub message: WireMessage,
}
// --- model backend seam (design 3): one async seam, both tiers ---------------

/// Named errors for the model side (hand-rolled, repo convention —
/// the `LlmError` pattern, server/src/llm/client.rs:52-103).
#[derive(Debug)]
pub enum BackendError {
    /// The scripted queue is empty (a fake exhaustion named error —
    /// mirrors `FakeTransport`'s exhausted path).
    Exhausted,
    /// The backend's response did not decode into [`ChatResponse`].
    Decode(serde_json::Error),
    /// The live tier's HTTP call failed (T3: connection error, or a
    /// non-2xx status surfaced via `error_for_status`). One variant by
    /// design — the reqwest error carries the detail (design D2).
    Transport(reqwest::Error),
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exhausted => write!(f, "model backend exhausted"),
            Self::Decode(err) => write!(f, "response decode error: {err}"),
            Self::Transport(err) => write!(f, "model backend transport error: {err}"),
        }
    }
}

impl std::error::Error for BackendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Decode(err) => Some(err),
            Self::Transport(err) => Some(err),
            Self::Exhausted => None,
        }
    }
}

/// The injectable model seam: `ScriptedBackend` (T1/T2, canned JSON,
/// zero network) and `LiveBackend` (T3, reqwest POST to
/// `{base_url}/chat/completions`). Hand-rolled async trait via the
/// repo's `BoxFuture` pattern — no async-trait in the lockfile
/// (server/src/llm/transport.rs:19-20 is the template).
pub trait ModelBackend: Send + Sync {
    // NOTE: the lifetime is EXPLICIT (not elided `'_`): with two
    // reference parameters, output elision becomes a free lifetime
    // parameter no boxed future can satisfy — the future must borrow
    // `self` (and the cloned-in `req`) for one named lifetime.
    fn chat<'a>(
        &'a self,
        req: &'a ChatRequest,
    ) -> BoxFuture<'a, Result<ChatResponse, BackendError>>;
}

/// Scripted backend mirroring `FakeTransport` exactly
/// (server/src/llm/transport.rs:49-99): canned responses in order +
/// recorded requests, zero network. Holds RAW JSON values (not typed
/// responses) so tests script OpenAI-shaped literals and the decode
/// path is exercised.
#[derive(Default)]
pub struct ScriptedBackend {
    responses: Mutex<VecDeque<Value>>,
    recorded: Mutex<Vec<ChatRequest>>,
}

impl ScriptedBackend {
    /// A backend serving `responses` in order.
    pub fn new(responses: Vec<Value>) -> Self {
        Self {
            responses: Mutex::new(responses.into_iter().collect()),
            recorded: Mutex::new(Vec::new()),
        }
    }

    /// Every request seen so far, in order (test assertions).
    pub fn requests(&self) -> Vec<ChatRequest> {
        self.recorded.lock().expect("record poisoned").clone()
    }
}

impl ModelBackend for ScriptedBackend {
    fn chat<'a>(
        &'a self,
        req: &'a ChatRequest,
    ) -> BoxFuture<'a, Result<ChatResponse, BackendError>> {
        Box::pin(async move {
            self.recorded
                .lock()
                .expect("record poisoned")
                .push(req.clone());
            let value = self
                .responses
                .lock()
                .expect("queue poisoned")
                .pop_front()
                .ok_or(BackendError::Exhausted)?;
            serde_json::from_value(value).map_err(BackendError::Decode)
        })
    }
}

// --- live HTTP backend (T3 design D2): the third ModelBackend impl ------------

/// Bounded timeout for the live tier's chat POSTs (T3 D7). A starting
/// point for local CPU inference — QA may tune the constant if the
/// recorded endpoint is slower; the bound stays (acceptance (d): no
/// unbounded waits). Worst case: [`DEFAULT_TURN_BUDGET`] × this = 12
/// minutes per test before a NAMED failure — never an infinite hang.
/// Every network call the live tier makes is a bounded I/O gate or
/// request, never an assertion input (the shipped `discover_model`
/// justification, below) — the test tier never inherits
/// `HttpTransport`'s no-timeout production posture
/// (server/src/llm/transport.rs:107-128).
pub const LIVE_CHAT_TIMEOUT_SECS: u64 = 120;

/// Live HTTP backend (T3 D2): POSTs the serialized [`ChatRequest`]
/// (Serialize-only by design — the minimal OpenAI shape, no unknown
/// fields ride outbound) as JSON to `{base_url}/chat/completions`
/// (trailing `/` trimmed) and decodes the body into [`ChatResponse`]
/// (Deserialize-only; unknown fields ignored — invariant 1). No auth
/// header in v1 (local servers — the same posture model discovery
/// documents). The hand-rolled `BoxFuture` async trait is unchanged;
/// the loop driver is unchanged — it already wraps backend errors into
/// [`LoopError::Backend`].
pub struct LiveBackend {
    client: reqwest::Client,
    base_url: String,
}

impl LiveBackend {
    /// A backend posting to `base_url` under the bounded
    /// [`LIVE_CHAT_TIMEOUT_SECS`] client.
    pub fn new(base_url: &str) -> Self {
        Self {
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(LIVE_CHAT_TIMEOUT_SECS))
                .build()
                .expect("reqwest client builder (no TLS customization in v1)"),
            base_url: base_url.trim_end_matches('/').to_string(),
        }
    }
}

impl ModelBackend for LiveBackend {
    fn chat<'a>(
        &'a self,
        req: &'a ChatRequest,
    ) -> BoxFuture<'a, Result<ChatResponse, BackendError>> {
        Box::pin(async move {
            let url = format!("{}/chat/completions", self.base_url);
            let response = self
                .client
                .post(&url)
                .json(req)
                .send()
                .await
                .map_err(BackendError::Transport)?;
            // Non-2xx surfaces through the SAME variant (the reqwest
            // error carries the status) — one transport error, no new
            // wire concepts (design D2).
            let response = response
                .error_for_status()
                .map_err(BackendError::Transport)?;
            // Body read (transport) vs decode ([`BackendError::Decode`],
            // the same variant `ScriptedBackend` uses for an
            // undecodable response) — the taxonomy stays honest:
            // connection/HTTP failures are Transport, an undecodable
            // body is Decode.
            let body = response.bytes().await.map_err(BackendError::Transport)?;
            serde_json::from_slice::<ChatResponse>(&body).map_err(BackendError::Decode)
        })
    }
}

// --- catalog bridge: ToolListing → OpenAI tools (design 5) -------------------

/// The bridged catalog: the wire tools for `ChatRequest.tools` PLUS
/// the name→domain dispatch map (OpenAI function tools are flat, but
/// `McpServerManager::call_tool` REQUIRES a domain —
/// server/src/mcp/manager.rs:265-269).
#[derive(Debug)]
pub struct ToolCatalog {
    pub tools: Vec<WireTool>,
    domains: BTreeMap<String, McpDomain>,
}

impl ToolCatalog {
    /// The serving domain of a tool name; `None` = hallucinated name
    /// (the catalog is the authority — design 4).
    pub fn domain_of(&self, tool: &str) -> Option<McpDomain> {
        self.domains.get(tool).copied()
    }
}

#[derive(Debug)]
pub enum BridgeError {
    /// The same tool name is served by two domains. Defensive: the
    /// catalog names are globally unique (pinned invariant), so this
    /// makes a future collision loud instead of silently
    /// last-write-wins.
    DuplicateTool {
        name: String,
        first: McpDomain,
        second: McpDomain,
    },
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateTool {
                name,
                first,
                second,
            } => {
                write!(
                    f,
                    "duplicate tool name {name}: served by {} and {}",
                    first.key(),
                    second.key()
                )
            }
        }
    }
}

impl std::error::Error for BridgeError {}

/// Bridge MCP listings into the wire catalog. The child's JSON Schema
/// passes through UNTOUCHED — the model sees exactly what the MCP
/// child advertises.
pub fn bridge_catalog(listings: &[ToolListing]) -> Result<ToolCatalog, BridgeError> {
    let mut tools = Vec::with_capacity(listings.len());
    let mut domains = BTreeMap::new();
    for listing in listings {
        let name = listing.tool.name.to_string();
        if let Some(first) = domains.get(&name) {
            return Err(BridgeError::DuplicateTool {
                name,
                first: *first,
                second: listing.domain,
            });
        }
        domains.insert(name.clone(), listing.domain);
        tools.push(WireTool {
            kind: "function".to_string(),
            function: WireToolFunction {
                name,
                description: listing.tool.description.as_deref().map(str::to_string),
                parameters: Value::Object((*listing.tool.input_schema).clone()),
            },
        });
    }
    Ok(ToolCatalog { tools, domains })
}

// --- fixture store seeder (design 6) -----------------------------------------

/// Test-scoped temp store file: unique per test (pid + counter +
/// label), removed on drop. Hand-rolled — no tempfile dep (minimal-
/// deps rule); per-file duplication over a shared helper crate is the
/// established pattern (mcp_spawn.rs:61-91, mcp_calendar.rs:30-58).
/// `pub` only because [`seed_calendar`] hands it back in its return
/// type (tests bind-and-drop it); the methods stay private.
pub struct TempStore {
    path: PathBuf,
}

impl TempStore {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-mcp-llm-{}-{}-{}.doltlite",
            std::process::id(),
            n,
            label
        ));
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn create(&self) -> serious_tavern::store::Store {
        serious_tavern::store::Store::create(self.path()).expect("Store::create")
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn cal_id() -> serious_tavern::ids::EntityId {
    serious_tavern::ids::EntityId::parse("cal.standard.std7x12").expect("valid cal id")
}

/// Seed a `calendar_read_date` fixture through the server crate's DALs
/// and hand back the store PATH — the writer connection is dropped
/// before return so a spawned child can open the file read-only (the
/// proven seed→drop→spawn pattern, mcp_spawn.rs:97-110). T2 adds one
/// `seed_<domain>` per domain with this same shape.
pub fn seed_calendar(label: &str) -> (TempStore, PathBuf) {
    use serious_tavern::calendar::{declare_calendar, init_play_state, standard_7x12};
    use serious_tavern::campaign::set_manifest;

    let tmp = TempStore::new(label);
    let store = tmp.create();
    declare_calendar(&store, &cal_id(), &standard_7x12()).expect("declare calendar");
    init_play_state(&store, 1).expect("init play state");
    set_manifest(&store, "selections.calendar_module", "cal.standard.std7x12")
        .expect("select calendar");
    drop(store); // writer gone BEFORE the child opens RO
    let path = tmp.path().to_path_buf();
    (tmp, path)
}

/// The read-only direct-query surface the MCP tools see. Callers must
/// CLOSE the connection again before the child spawns (scoped block —
/// mcp_spawn.rs:311-317).
pub fn open_ro(path: &Path) -> mcp_common::ReadOnlyStore {
    mcp_common::ReadOnlyStore::open(path).expect("ReadOnlyStore::open")
}

fn ent_id(raw: &str) -> serious_tavern::ids::EntityId {
    serious_tavern::ids::EntityId::parse(raw).expect("valid fixture id")
}

/// Seed a rules fixture through the server crate's DALs (the
/// `ruleset_fixture` port, mcp_rules.rs:75-129): a baseline module
/// (`rule.module.combat`) with four entries (two checks — the second
/// referencing the first — one campaign tracker, one procedure), plus a
/// second campaign module (`rule.module.fieldwork`) OUT of the
/// selection, and the manifest ruleset selection `rule_fetch_applicable`
/// resolves. Same seed→drop→spawn contract as [`seed_calendar`].
pub fn seed_rules(label: &str) -> (TempStore, PathBuf) {
    use serious_tavern::campaign::set_manifest;
    use serious_tavern::rules::{Provenance, create_entry, create_module};

    let tmp = TempStore::new(label);
    let store = tmp.create();
    create_module(
        &store,
        &ent_id("rule.module.combat"),
        "Combat",
        &json!({ "version": 1 }),
        Provenance::Baseline,
    )
    .expect("create combat module");
    create_module(
        &store,
        &ent_id("rule.module.fieldwork"),
        "Fieldwork",
        &json!({}),
        Provenance::Campaign,
    )
    .expect("create fieldwork module");
    create_entry(
        &store,
        &ent_id("rule.check.attack-roll"),
        &ent_id("rule.module.combat"),
        &json!({ "formula": "2d6" }),
        &[],
        Provenance::Baseline,
    )
    .expect("create attack-roll");
    create_entry(
        &store,
        &ent_id("rule.check.opposed-strength"),
        &ent_id("rule.module.combat"),
        &json!({ "formula": "opposed" }),
        &[ent_id("rule.check.attack-roll")],
        Provenance::Baseline,
    )
    .expect("create opposed-strength");
    create_entry(
        &store,
        &ent_id("rule.tracker.strength"),
        &ent_id("rule.module.combat"),
        &json!({ "min": 1 }),
        &[],
        Provenance::Campaign,
    )
    .expect("create strength tracker");
    create_entry(
        &store,
        &ent_id("rule.procedure.stance-change"),
        &ent_id("rule.module.combat"),
        &json!({ "step": "declare" }),
        &[],
        Provenance::Baseline,
    )
    .expect("create stance-change procedure");
    set_manifest(&store, "selections.ruleset", "rule.module.combat").expect("select ruleset");
    drop(store); // writer gone BEFORE the child opens RO
    let path = tmp.path().to_path_buf();
    (tmp, path)
}

/// Seed two campaign characters (the `seed_char` port,
/// mcp_characters.rs:69-86) with non-trivial bodies (stats ride
/// empty — the inline note explains) so a `char_query` get returns
/// real §4.1 state. Same seed→drop→spawn contract as [`seed_calendar`].
pub fn seed_characters(label: &str) -> (TempStore, PathBuf) {
    use serious_tavern::characters::{Provenance as CharProvenance, create_character};

    let tmp = TempStore::new(label);
    let store = tmp.create();
    for (raw, name) in [("char.npc.ada", "Ada"), ("char.npc.brann", "Brann")] {
        create_character(
            &store,
            &ent_id(raw),
            "npc",
            CharProvenance::Campaign,
            None,
            name,
            &json!({ "basics": { "name": name } }),
            // Stats ride as `rule.tracker.*`-keyed values in
            // production; the source fixture seeds `{}` and stat keys
            // are validated against the rule catalog (validate_stats,
            // server/src/characters/dal.rs:225-245), so the fixture
            // shape stays empty here.
            &json!({}),
            None,
            None,
            None,
        )
        .expect("seed character");
    }
    drop(store);
    let path = tmp.path().to_path_buf();
    (tmp, path)
}

/// Seed two characters + one undirected edge between them (the
/// `seed_char`/`seed_edge` ports, mcp_edges.rs:68-105 — endpoints gate
/// to live character rows at write, so the characters come first).
/// Gives `edge_query`'s list mode a non-empty "touching" result. Same
/// seed→drop→spawn contract as [`seed_calendar`].
pub fn seed_edges(label: &str) -> (TempStore, PathBuf) {
    use serious_tavern::characters::{Provenance as CharProvenance, create_character};
    use serious_tavern::edges::create_edge;

    let tmp = TempStore::new(label);
    let store = tmp.create();
    for (raw, name) in [("char.npc.a", "A"), ("char.npc.b", "B")] {
        create_character(
            &store,
            &ent_id(raw),
            "npc",
            CharProvenance::Campaign,
            None,
            name,
            &json!({ "basics": { "name": name } }),
            &json!({}),
            None,
            None,
            None,
        )
        .expect("seed character");
    }
    create_edge(
        &store,
        &ent_id("rel.edge.a-b"),
        "label-rel.edge.a-b",
        &ent_id("char.npc.a"),
        &ent_id("char.npc.b"),
        false,
        "parent",
        None,
        "player",
        None,
        None,
        &[],
    )
    .expect("seed edge");
    drop(store);
    let path = tmp.path().to_path_buf();
    (tmp, path)
}

/// Seed an org fixture (the `scope_fixture` + `seed_catalog_item` +
/// `create_org` ports, mcp_orgs.rs:90-162): one scope kind/instance,
/// one catalog item, two characters, and one org whose membership is
/// seeded OUT of alphabetical order (stored order must ride verbatim)
/// with cohesion inputs. Same seed→drop→spawn contract as
/// [`seed_calendar`].
pub fn seed_orgs(label: &str) -> (TempStore, PathBuf) {
    use serious_tavern::characters::{Provenance as CharProvenance, create_character};
    use serious_tavern::orgs::{
        CohesionInputs, OrgStructure, Provenance as OrgProvenance, StockItem, create_org,
    };

    let tmp = TempStore::new(label);
    let store = tmp.create();
    store
        .declare_scope_kind("region", None, "Continents and large lands")
        .expect("scope kind");
    store
        .declare_scope_instance("scope.region.theland", "region", None, "The Land")
        .expect("scope instance");
    serious_tavern::items::create_catalog_item(
        &store,
        &ent_id("item.catalog.ingot"),
        serious_tavern::items::Provenance::Campaign,
        "Iron ingot",
        "Standard worked iron.",
        "materials",
        None,
        &json!({}),
    )
    .expect("seed catalog item");
    for (raw, name) in [("char.npc.a", "A"), ("char.npc.b", "B")] {
        create_character(
            &store,
            &ent_id(raw),
            "npc",
            CharProvenance::Campaign,
            None,
            name,
            &json!({ "basics": { "name": name } }),
            &json!({}),
            None,
            None,
            None,
        )
        .expect("seed character");
    }
    // Membership seeded OUT of alphabetical order (the source fixture's
    // stored order): the surface must return it verbatim.
    let a = ent_id("char.npc.a");
    let b = ent_id("char.npc.b");
    let structure = OrgStructure {
        leadership: vec![a.clone()],
        offices: BTreeMap::new(),
    };
    let mut cohesion_inputs = CohesionInputs::default();
    cohesion_inputs.stock.push(StockItem {
        item_ref: ent_id("item.catalog.ingot"),
        qty: 2,
    });
    create_org(
        &store,
        &ent_id("org.guild.smiths"),
        "guild",
        OrgProvenance::Campaign,
        None,
        "Smiths",
        "Works iron for the garrison.",
        Some(&ent_id("scope.region.theland")),
        "player",
        &structure,
        &[b, a],
        &cohesion_inputs,
        "steady",
    )
    .expect("create org");
    drop(store);
    let path = tmp.path().to_path_buf();
    (tmp, path)
}

/// Seed an inventory fixture (the `seed_inventory` port,
/// mcp_items.rs:100-130): one scope kind/instance, one owner character,
/// one catalog entry, and two owned items for the owner (one
/// scope-anchored, one not). Same seed→drop→spawn contract as
/// [`seed_calendar`].
pub fn seed_items(label: &str) -> (TempStore, PathBuf) {
    use serious_tavern::characters::{Provenance as CharProvenance, create_character};
    use serious_tavern::items::{create_catalog_item, create_owned_item};

    let tmp = TempStore::new(label);
    let store = tmp.create();
    store
        .declare_scope_kind("region", None, "Continents and large lands")
        .expect("scope kind");
    store
        .declare_scope_instance("scope.region.theland", "region", None, "The Land")
        .expect("scope instance");
    create_character(
        &store,
        &ent_id("char.npc.carrier"),
        "npc",
        CharProvenance::Campaign,
        None,
        "Carrier",
        &json!({ "basics": { "name": "Carrier" } }),
        &json!({}),
        None,
        None,
        None,
    )
    .expect("seed character");
    create_catalog_item(
        &store,
        &ent_id("item.catalog.ration"),
        serious_tavern::items::Provenance::Campaign,
        "Ration",
        "A day's food.",
        "consumables",
        None,
        &json!({ "weight": 0.5 }),
    )
    .expect("seed catalog item");
    create_owned_item(
        &store,
        &ent_id("item.owned.ration"),
        &ent_id("item.catalog.ration"),
        3,
        &ent_id("char.npc.carrier"),
        Some(&ent_id("scope.region.theland")),
    )
    .expect("seed owned ration");
    create_owned_item(
        &store,
        &ent_id("item.owned.lamp"),
        &ent_id("item.catalog.ration"),
        1,
        &ent_id("char.npc.carrier"),
        None,
    )
    .expect("seed owned lamp");
    drop(store);
    let path = tmp.path().to_path_buf();
    (tmp, path)
}

/// Seed a narrative fixture (the `create_arc` usage,
/// mcp_narrative.rs:200-213): one stake character and one active
/// player-visible arc. Same seed→drop→spawn contract as
/// [`seed_calendar`].
pub fn seed_narrative(label: &str) -> (TempStore, PathBuf) {
    use serious_tavern::arcs::{ArcStatus, create_arc};
    use serious_tavern::characters::{Provenance as CharProvenance, create_character};
    use serious_tavern::visibility::Visibility;

    let tmp = TempStore::new(label);
    let store = tmp.create();
    create_character(
        &store,
        &ent_id("char.npc.alpha"),
        "npc",
        CharProvenance::Campaign,
        None,
        "Alpha",
        &json!({ "basics": { "name": "Alpha" } }),
        &json!({}),
        None,
        None,
        None,
    )
    .expect("seed character");
    let stake = [ent_id("char.npc.alpha")];
    create_arc(
        &store,
        &ent_id("arc.main.alpha"),
        &ArcStatus::Active,
        &stake,
        &stake,
        &[],
        None,
        None,
        Visibility::Player,
    )
    .expect("create arc");
    drop(store);
    let path = tmp.path().to_path_buf();
    (tmp, path)
}

// --- MCP manager builder (design 7) -------------------------------------------

/// Locate the real `mcp-<domain>` binary: the `ST_MCP_<KEY>_BIN`
/// override (KEY = the domain's uppercase handle — calendar keeps the
/// T1 name `ST_MCP_CALENDAR_BIN` exactly), else an UPWARD search from
/// the test executable for the workspace target dir (layout-
/// independent). A MISSING bin FAILS the test — no silent skip (a
/// vacuous pass would defeat the acceptance criterion; generalized
/// from mcp_spawn.rs:112-143, design D3).
pub fn bin_for(domain: McpDomain) -> PathBuf {
    let key = domain.key();
    let override_name = format!("ST_MCP_{}_BIN", key.to_uppercase());
    if let Ok(path) = std::env::var(&override_name) {
        let bin = PathBuf::from(path);
        assert!(
            bin.is_file(),
            "{override_name} points nowhere: {}",
            bin.display()
        );
        return bin;
    }
    let bin_name = format!("mcp-{key}");
    let exe = std::env::current_exe().expect("current_exe");
    let mut dir = exe.parent().map(Path::to_path_buf);
    while let Some(d) = dir {
        let candidate = d.join(&bin_name);
        if candidate.is_file() {
            return candidate;
        }
        dir = d.parent().map(Path::to_path_buf);
    }
    panic!(
        "{bin_name} binary not found above {} — run `cargo build --workspace`",
        exe.display()
    );
}

/// Spawn ONE child for `domain` against `store_path` (per-test
/// manager, no shared state; teardown is pure Drop — the child dies
/// with the manager). Panics loudly on spawn errors or a missing
/// binary.
pub async fn manager_for(domain: McpDomain, store_path: &Path) -> McpServerManager {
    manager_for_domains(std::slice::from_ref(&domain), store_path).await
}

/// Spawn one child per domain in `domains`, ALL against the SAME
/// `store_path` (the catalog-bridge test's shared-store shape, design
/// D6). Panics loudly on spawn errors or a missing binary.
pub async fn manager_for_domains(domains: &[McpDomain], store_path: &Path) -> McpServerManager {
    let mut entries = BTreeMap::new();
    for &domain in domains {
        entries.insert(
            domain,
            McpServerEntry {
                enabled: true,
                path: Some(bin_for(domain)),
            },
        );
    }
    let (manager, errors) = McpServerManager::start(&entries, Some(store_path)).await;
    assert!(errors.is_empty(), "MCP spawn errors: {errors:?}");
    assert_eq!(manager.child_count(), domains.len());
    manager
}

// --- loop driver (design 4): bounded scenario → dispatch → repeat --------------

/// Default model-turn budget (task doc: "small, e.g. 6"): fits T2's
/// multi-tool scenarios plus one error-recovery round with headroom,
/// and bounds any runaway loop cheaply. Parameterizable — the
/// budget-exhaustion test passes a smaller value explicitly; the
/// driver never hardcodes it.
pub const DEFAULT_TURN_BUDGET: usize = 6;

/// Structured loop outcome. Turn-budget exhaustion is a control-flow
/// signal, NOT an error: a named `Ok` outcome the tests assert on.
#[derive(Debug)]
pub enum LoopOutcome {
    /// Model stopped calling tools (no `tool_calls` on the last turn).
    Completed {
        messages: Vec<WireMessage>,
        model_turns: usize,
    },
    /// Budget consumed while the model still wanted turns.
    TurnBudgetExhausted {
        messages: Vec<WireMessage>,
        model_turns: usize,
    },
}

/// Named loop errors. Error layering: [`BackendError`] (model-side)
/// and [`McpManagerError`] (MCP-side) never mix — both are wrapped
/// here (design 3). Hand-rolled Debug + Display + `std::error::Error`
/// + `source()` (client.rs:78-103 pattern).
#[derive(Debug)]
pub enum LoopError {
    /// The model backend failed (queue exhausted / undecodable).
    Backend(BackendError),
    /// The response had no choices / no usable message.
    MalformedResponse { detail: String },
    /// Hallucinated tool name — the catalog is the authority.
    UnknownTool { name: String },
    /// The call's `arguments` string is not a JSON object.
    BadToolArgs { name: String, detail: String },
    /// Transport/protocol failure dispatching to a domain.
    Dispatch {
        domain: McpDomain,
        source: Box<McpManagerError>,
    },
}

impl fmt::Display for LoopError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backend(err) => write!(f, "model backend error: {err}"),
            Self::MalformedResponse { detail } => {
                write!(f, "malformed model response: {detail}")
            }
            Self::UnknownTool { name } => write!(f, "unknown tool: {name}"),
            Self::BadToolArgs { name, detail } => {
                write!(f, "tool {name} bad arguments: {detail}")
            }
            Self::Dispatch { domain, source } => {
                write!(f, "mcp dispatch failed ({}): {source}", domain.key())
            }
        }
    }
}

impl std::error::Error for LoopError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Backend(err) => Some(err),
            Self::Dispatch { source, .. } => Some(&**source),
            Self::MalformedResponse { .. }
            | Self::UnknownTool { .. }
            | Self::BadToolArgs { .. } => None,
        }
    }
}

/// The single text block of a result (the shape both the fake and the
/// real children emit — mcp_spawn.rs:219-231).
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

/// The bounded tool loop: `model_turns` counts model requests issued;
/// `turn_budget` is the max per run. Tool `isError` text rides back
/// verbatim as a `role: "tool"` message and the loop CONTINUES (the
/// manager's verbatim-passthrough contract + OpenAI tool-error
/// convention; design 4). No wall clock anywhere — every iteration is
/// driven by canned responses or real local IPC.
pub async fn run_tool_loop(
    backend: &dyn ModelBackend,
    catalog: &ToolCatalog,
    model: &str,
    system_prompt: &str,
    user_prompt: &str,
    manager: &McpServerManager,
    turn_budget: usize,
) -> Result<LoopOutcome, LoopError> {
    let mut messages = vec![
        WireMessage::system(system_prompt),
        WireMessage::user(user_prompt),
    ];
    let mut model_turns = 0usize;
    loop {
        // Budget check at the TOP: at most `turn_budget` requests are
        // ever issued; exhaustion is a named outcome, not an error.
        if model_turns >= turn_budget {
            return Ok(LoopOutcome::TurnBudgetExhausted {
                messages,
                model_turns,
            });
        }
        model_turns += 1;
        let request = ChatRequest {
            model: model.to_string(),
            messages: messages.clone(),
            tools: Some(catalog.tools.clone()),
        };
        let response = backend.chat(&request).await.map_err(LoopError::Backend)?;
        let message = response
            .choices
            .into_iter()
            .next()
            .map(|choice| choice.message)
            .ok_or_else(|| LoopError::MalformedResponse {
                detail: "response carried no choices".to_string(),
            })?;
        let calls = message.tool_calls.clone().unwrap_or_default();
        messages.push(message);
        if calls.is_empty() {
            return Ok(LoopOutcome::Completed {
                messages,
                model_turns,
            });
        }
        for call in calls {
            let name = call.function.name.clone();
            let domain = catalog
                .domain_of(&name)
                .ok_or_else(|| LoopError::UnknownTool { name: name.clone() })?;
            let args = serde_json::from_str::<Value>(&call.function.arguments).map_err(|err| {
                LoopError::BadToolArgs {
                    name: name.clone(),
                    detail: err.to_string(),
                }
            })?;
            let arguments = args
                .as_object()
                .cloned()
                .ok_or_else(|| LoopError::BadToolArgs {
                    name: name.clone(),
                    detail: "arguments must be a JSON object".to_string(),
                })?;
            let result = manager
                .call_tool(
                    domain,
                    CallToolRequestParams::new(name.clone()).with_arguments(arguments),
                )
                .await
                .map_err(|err| LoopError::Dispatch {
                    domain,
                    source: Box::new(err),
                })?;
            // isError policy: the result text — success OR the child's
            // own error text — becomes the tool message verbatim, and
            // the loop continues (design 4).
            let text = only_text(&result);
            messages.push(WireMessage::tool_result(&call.id, &text));
        }
    }
}

// --- probe + skip helper (design 8): env-gated live tier ----------------------

/// A discovered live endpoint (T3's live tier input).
pub struct LiveEndpoint {
    pub base_url: String,
    pub model: String,
}

/// Probe the env-gated live tier: `None` means "skip", signalled by a
/// visible [`eprintln`] warning. The env lookup is INJECTED (mirrors
/// the repo's `EnvFn` seam — client.rs:21, `resolve_key` at
/// client.rs:109-121): cargo runs tests in parallel threads and
/// `std::env` mutation is process-global, so an injected closure keeps
/// the probe test hermetic and race-free.
///
/// Cargo has no runtime skip — the caller does:
///
/// ```ignore
/// let Some(ep) = probe_live_endpoint(&|name| std::env::var(name)).await else {
///     return; // visible warning already printed by the helper; test PASSES
/// };
/// ```
///
/// The probe is gating I/O, not an assertion input — no assertion
/// depends on the clock or the network result, preserving the
/// determinism rule (the gated live suite is the sole network
/// exception).
pub async fn probe_live_endpoint(
    env: &dyn Fn(&str) -> Result<String, std::env::VarError>,
) -> Option<LiveEndpoint> {
    let base_url = match env("ST_LLM_TEST_BASE_URL") {
        Ok(url) if !url.trim().is_empty() => url.trim().to_string(),
        _ => {
            eprintln!(
                "live-LLM tier skipped: ST_LLM_TEST_BASE_URL unset — set it to an OpenAI-compatible /v1 endpoint to run"
            );
            return None;
        }
    };
    let model = match env("ST_LLM_TEST_MODEL") {
        Ok(name) if !name.trim().is_empty() => name.trim().to_string(),
        _ => match discover_model(&base_url).await {
            Some(model) => model,
            None => return None, // the warning already printed
        },
    };
    Some(LiveEndpoint { base_url, model })
}

/// Default-model discovery: `GET {base_url}/models` (OpenAI-compatible
/// listing; no auth header in v1 — local servers) → first `data[].id`.
/// Bounded timeout: an I/O bound, NOT an assertion clock — a probe
/// that can hang on a black-holed endpoint would violate T3
/// acceptance "endpoint set but down → warning + skip, still green".
/// Every failure path prints a visible warning and returns `None`.
async fn discover_model(base_url: &str) -> Option<String> {
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            eprintln!("live-LLM tier skipped: model-discovery client failed: {err}");
            return None;
        }
    };
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let response = match client.get(&url).send().await {
        Ok(response) => response,
        Err(err) => {
            eprintln!("live-LLM tier skipped: GET {url} failed: {err}");
            return None;
        }
    };
    if !response.status().is_success() {
        eprintln!(
            "live-LLM tier skipped: GET {url} returned {}",
            response.status()
        );
        return None;
    }
    let value: Value = match response.json().await {
        Ok(value) => value,
        Err(err) => {
            eprintln!("live-LLM tier skipped: GET {url} body did not decode: {err}");
            return None;
        }
    };
    match value
        .get("data")
        .and_then(Value::as_array)
        .and_then(|data| data.first())
        .and_then(|entry| entry.get("id"))
        .and_then(Value::as_str)
    {
        Some(id) => Some(id.to_string()),
        None => {
            eprintln!("live-LLM tier skipped: GET {url} carried no data[].id");
            None
        }
    }
}

/// The live tier's single gate (T3 D3): the shipped env probe PLUS an
/// unconditional bounded reachability check. `None` = skip, signalled
/// by the visible [`eprintln`] warnings the underlying helpers already
/// print; the caller does the documented runtime skip:
///
/// ```ignore
/// let Some(ep) = live_tier().await else {
///     return; // warning already printed; test PASSES
/// };
/// ```
///
/// Why the reachability step exists (a gap in the shipped probe): with
/// `ST_LLM_TEST_MODEL` set, [`probe_live_endpoint`] performs no I/O at
/// all — a down endpoint would surface only as a
/// [`BackendError::Transport`] on the first chat turn, i.e. a RED test
/// where acceptance (b) demands "endpoint set but down → warning +
/// skip, still green". `live_tier` makes (b) unconditional WITHOUT
/// touching the T1-pinned pass-through contract (the probe test stays
/// green, zero edits). Cost: one cheap GET per live test.
///
/// Env vars are READ-ONLY here (no mutation — parallel-safe; the T1
/// injected-closure rationale applies to the probe's hermeticity test,
/// not to the live tier).
pub async fn live_tier() -> Option<LiveEndpoint> {
    let ep = probe_live_endpoint(&|name| std::env::var(name)).await?;
    if !endpoint_reachable(&ep.base_url).await {
        return None;
    }
    Some(ep)
}

/// Bounded reachability check for the live tier (T3 D3): `GET
/// {base_url}/models` under the same 5s bound as [`discover_model`];
/// ANY 2xx = reachable. Every failure path prints a visible warning
/// and returns `false` — the caller skips (acceptance (b)).
async fn endpoint_reachable(base_url: &str) -> bool {
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            eprintln!("live-LLM tier skipped: reachability client failed: {err}");
            return false;
        }
    };
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    match client.get(&url).send().await {
        Ok(response) if response.status().is_success() => true,
        Ok(response) => {
            eprintln!(
                "live-LLM tier skipped: GET {url} returned {}",
                response.status()
            );
            false
        }
        Err(err) => {
            eprintln!("live-LLM tier skipped: GET {url} failed: {err}");
            false
        }
    }
}
