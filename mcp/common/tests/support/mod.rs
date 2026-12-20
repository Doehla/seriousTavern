//! Shared test support for the `mcp-common` integration suites
//! (0014-T1): the complete server schema as a DDL mirror, a hand-rolled
//! temp store, raw-SQL seeding helpers that mirror the server DAL write
//! shapes byte-for-byte, and the date-grammar helpers the ported suites
//! compute expected values through.
//!
//! Self-contained by design: nothing here touches the server crate. The
//! seeding helpers write the SAME stored shapes the server DALs write
//! (single autocommit statements on a writable connection; `commit` is
//! the server's `dolt_add('-A')` + `dolt_commit`), so the read-only
//! query surface sees identical rows. Compiled into every test binary
//! via `mod support;` — hence the file-level dead-code allowance.

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use doltlite::{Connection, Value};
use serde_json::json;

use mcp_common::shared::calendar_core::{
    CalendarStructure, Date, EpochDecl, FestivalDecl, MonthDecl,
};
use mcp_common::store::ReadOnlyStore;

/// The complete server schema as one DDL mirror (0014-T1): every
/// `CREATE TABLE` / `CREATE INDEX` statement the server DALs run,
/// verbatim, in the server's own application order (so FK targets —
/// `rule_modules` before `rule_entries` — come first). The duplicated
/// `chronicle_day_scope_type` index (server/src/store/db.rs:51 batch +
/// db.rs:58 literal) appears ONCE — `IF NOT EXISTS` makes the second a
/// no-op. T2/T3 add seeding helpers on top; the schema itself is final.
pub const FULL_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS item_catalog (
        catalog_id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        description TEXT NOT NULL DEFAULT '',
        category TEXT NOT NULL DEFAULT '',
        resclass_ref TEXT,
        properties TEXT NOT NULL DEFAULT '{}',
        provenance TEXT NOT NULL
    );
CREATE TABLE IF NOT EXISTS item_owned (
        owned_id TEXT PRIMARY KEY,
        catalog_ref TEXT NOT NULL,
        qty INTEGER NOT NULL,
        owner_id TEXT NOT NULL,
        scope_ref TEXT
    );
CREATE TABLE IF NOT EXISTS prompt_configs (config_name TEXT NOT NULL, role TEXT NOT NULL, template TEXT NOT NULL, PRIMARY KEY (config_name, role));
CREATE TABLE IF NOT EXISTS manifest (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS chronicle (
    id TEXT PRIMARY KEY,
    pass_id TEXT NOT NULL,
    step_seq INTEGER NOT NULL,
    day INTEGER NOT NULL,
    scope TEXT NOT NULL,
    type TEXT NOT NULL,
    payload TEXT NOT NULL,
    visibility TEXT NOT NULL,
    provenance TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS tombstone (
    id TEXT PRIMARY KEY,
    reason TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS save_refs (
    name TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    slug TEXT NOT NULL,
    pass_id TEXT,
    commit_hash TEXT NOT NULL,
    content_hashes TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS chronicle_day_scope_type ON chronicle (day, scope, type);
CREATE TABLE IF NOT EXISTS events (
        event_id TEXT PRIMARY KEY,
        scope_anchor TEXT NOT NULL,
        scheduled_date INTEGER NOT NULL,
        window_start INTEGER,
        window_end INTEGER,
        player_agreed INTEGER NOT NULL,
        undecided INTEGER NOT NULL,
        world_event INTEGER NOT NULL,
        visibility TEXT NOT NULL,
        prereqs TEXT NOT NULL DEFAULT '[]',
        resource_reqs TEXT NOT NULL DEFAULT '[]'
    );
CREATE INDEX IF NOT EXISTS events_scheduled_date ON events (scheduled_date);
CREATE TABLE IF NOT EXISTS lore_kinds (
    kind TEXT PRIMARY KEY,
    label TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS lore_records (
    lore_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    tier TEXT NOT NULL,
    scope_anchor TEXT NOT NULL,
    visibility TEXT NOT NULL,
    body TEXT NOT NULL,
    label TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS lore_records_tier ON lore_records (tier);
CREATE INDEX IF NOT EXISTS lore_records_scope ON lore_records (scope_anchor);
CREATE TABLE IF NOT EXISTS scope_kinds (
    kind TEXT PRIMARY KEY,
    parent_kind TEXT,
    label TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS scope_instances (
    instance_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    parent_instance TEXT,
    label TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS scope_instances_kind ON scope_instances (kind);
CREATE INDEX IF NOT EXISTS scope_instances_parent ON scope_instances (parent_instance);
CREATE TABLE IF NOT EXISTS beliefs (
        belief_id TEXT PRIMARY KEY,
        subject TEXT NOT NULL,
        holder TEXT NOT NULL,
        stance TEXT NOT NULL,
        scope_anchor TEXT,
        visibility TEXT NOT NULL
    );
CREATE TABLE IF NOT EXISTS belief_evidence (
        belief_id TEXT NOT NULL,
        seq INTEGER NOT NULL,
        pass_id TEXT NOT NULL,
        step_seq INTEGER NOT NULL,
        provenance TEXT NOT NULL,
        PRIMARY KEY (belief_id, seq)
    );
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
CREATE TABLE IF NOT EXISTS event_dispositions (
        event_id TEXT PRIMARY KEY,
        decision TEXT NOT NULL,
        provenance TEXT NOT NULL,
        reasoning TEXT,
        evidence_json TEXT NOT NULL,
        day INTEGER NOT NULL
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
CREATE TABLE IF NOT EXISTS unit_embeddings (unit_kind TEXT NOT NULL, unit_id TEXT NOT NULL, content_hash TEXT NOT NULL, dim INTEGER NOT NULL, embedding TEXT NOT NULL, PRIMARY KEY (unit_kind, unit_id));
CREATE INDEX IF NOT EXISTS unit_embeddings_hash ON unit_embeddings (content_hash);
CREATE TABLE IF NOT EXISTS unit_salience (unit_kind TEXT NOT NULL, unit_id TEXT NOT NULL, score REAL NOT NULL, scored_day INTEGER NOT NULL, PRIMARY KEY (unit_kind, unit_id));
CREATE TABLE IF NOT EXISTS summaries (summary_id TEXT PRIMARY KEY, tier INTEGER NOT NULL, scope TEXT, content TEXT NOT NULL, content_hash TEXT NOT NULL, source_ids TEXT NOT NULL, day INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS summaries_tier_scope ON summaries (tier, scope);
CREATE TABLE IF NOT EXISTS soul_records (char_id TEXT PRIMARY KEY, content_hash TEXT NOT NULL, payload TEXT NOT NULL, updated_day INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS cal_declarations (
        cal_id TEXT PRIMARY KEY,
        structure TEXT NOT NULL
    );
CREATE TABLE IF NOT EXISTS calendar_state (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        current_day INTEGER NOT NULL
    );
CREATE TABLE IF NOT EXISTS calendar_entries (
        entry_day INTEGER NOT NULL,
        event_id TEXT NOT NULL,
        PRIMARY KEY (entry_day, event_id)
    );
CREATE TABLE IF NOT EXISTS rep (
        rep_id TEXT PRIMARY KEY,
        holder TEXT NOT NULL,
        faction TEXT NOT NULL,
        visibility TEXT NOT NULL
    );
CREATE TABLE IF NOT EXISTS chapters (chapter_id TEXT PRIMARY KEY, open_day INTEGER NOT NULL, close_day INTEGER);
CREATE TABLE IF NOT EXISTS orgs (
        org_id TEXT PRIMARY KEY,
        kind TEXT NOT NULL,
        label TEXT NOT NULL,
        purpose TEXT NOT NULL DEFAULT '',
        provenance TEXT NOT NULL,
        archetype_ref TEXT,
        scope_ref TEXT,
        visibility TEXT NOT NULL,
        structure TEXT NOT NULL DEFAULT '{}',
        membership TEXT NOT NULL DEFAULT '[]',
        cohesion_inputs TEXT NOT NULL DEFAULT '{}',
        cohesion_level TEXT NOT NULL
    );
CREATE TABLE IF NOT EXISTS arcs (arc_id TEXT PRIMARY KEY, status TEXT NOT NULL, stakes TEXT NOT NULL DEFAULT '[]', participants TEXT NOT NULL DEFAULT '[]', linked_events TEXT NOT NULL DEFAULT '[]', scope_anchor TEXT, chapter_ref TEXT, visibility TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS characters (
        id            TEXT PRIMARY KEY,
        label         TEXT NOT NULL,
        kind          TEXT NOT NULL,
        provenance    TEXT NOT NULL,
        archetype_ref TEXT,
        body          TEXT NOT NULL,
        location      TEXT,
        health        TEXT,
        status_flags  TEXT,
        stats         TEXT NOT NULL,
        avatar_ref    TEXT,
        portrait_ref  TEXT,
        voice_refs    TEXT NOT NULL DEFAULT '[]'
    );
CREATE TABLE IF NOT EXISTS threads (thread_id TEXT PRIMARY KEY, status TEXT NOT NULL, objective TEXT NOT NULL DEFAULT '[]', giver TEXT NOT NULL, participants TEXT NOT NULL DEFAULT '[]', clock_size INTEGER NOT NULL, deadline_event TEXT, scheduled_day INTEGER, window_start INTEGER, window_end INTEGER, visibility TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS baseline (key TEXT PRIMARY KEY, value TEXT NOT NULL);
"#;

/// Test-scoped temp store file: unique per test (pid + counter + label),
/// removed on drop. Hand-rolled — no tempfile dep (minimal-deps rule).
///
/// `new` ONLY computes the path — no file exists until [`TempStore::open_rw`]
/// runs, mirroring the ported suites' contract that a never-created path
/// stays missing (the RO-open-of-missing-path test asserts the failed
/// open creates nothing on disk).
pub struct TempStore {
    path: PathBuf,
}

impl TempStore {
    pub fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-mcp-port-{}-{}-{}.doltlite",
            std::process::id(),
            n,
            label
        ));
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The writable connection the seeding helpers write through — the
    /// ported counterpart of the server's `Store::create` (server/src/store/db.rs):
    /// full DDL mirror applied, schema-version manifest row set, all in
    /// autocommit. The server's `Store::connect` busy timeout matches.
    pub fn open_rw(&self) -> Connection {
        let conn = Connection::open(&self.path).expect("open store file");
        conn.busy_timeout(5_000).expect("busy timeout");
        conn.execute_batch(FULL_DDL).expect("apply full DDL mirror");
        conn.execute(
            "INSERT OR IGNORE INTO manifest (key, value) VALUES ('schema_version', '1')",
            &[],
        )
        .expect("schema_version manifest row");
        conn
    }

    /// Open a second connection to the same file in READ-ONLY mode —
    /// the surface the MCP query tools see (0011-T2: the query crate
    /// never holds write access).
    pub fn open_ro(&self) -> ReadOnlyStore {
        ReadOnlyStore::open(&self.path).expect("ReadOnlyStore::open")
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

// --- date grammar + declaration data ------------------------------------------

/// Day-number helper: grammar-valid dates only in tests (mirrors the
/// server suites' `day()`).
pub fn day(n: i64) -> Date {
    Date::try_from_day_number(n).expect("valid day number")
}

/// The baseline §3.4 declaration data (server/src/calendar/standard.rs):
/// 7-day week, 12-month year, one epoch from day 0, one festival. Pure
/// data — expected values go through this literal and the `mcp_common`
/// formatting surface, never hardcoded strings.
pub fn standard_7x12() -> CalendarStructure {
    CalendarStructure {
        name: "Standard 7x12".to_string(),
        epochs: vec![EpochDecl {
            name: "Standard Era".to_string(),
            start_day: 0,
        }],
        week_length: 7,
        week_names: (1..=7).map(|n| format!("Weekday {n}")).collect(),
        months: (1..=12)
            .map(|n| MonthDecl {
                name: format!("Month {n}"),
                length: 30,
            })
            .collect(),
        day_label: "day".to_string(),
        festivals: vec![FestivalDecl {
            name: "New Year".to_string(),
            month: 1,
            day: 1,
        }],
    }
}

// --- seeding helpers (raw SQL mirroring the server DAL writes) ------------------

/// Declare a calendar structure (server/src/calendar/state.rs: the
/// structure blob is serde JSON of the declaration).
pub fn declare_calendar(
    conn: &Connection,
    cal_id: &str,
    structure: &CalendarStructure,
) -> Result<(), doltlite::Error> {
    conn.execute(
        "INSERT INTO cal_declarations (cal_id, structure) VALUES (?, ?)",
        &[
            Value::Text(cal_id.to_string()),
            Value::Text(serde_json::to_string(structure).expect("structure serializes")),
        ],
    )
    .map(|_| ())
}

/// Initialize the play state at `day` (server/src/calendar/state.rs).
pub fn init_play_state(conn: &Connection, day: i64) -> Result<(), doltlite::Error> {
    conn.execute(
        "INSERT OR REPLACE INTO calendar_state (id, current_day) VALUES (1, ?)",
        &[Value::Integer(day)],
    )
    .map(|_| ())
}

/// Set one manifest key (server/src/campaign: `INSERT OR REPLACE`).
pub fn set_manifest(conn: &Connection, key: &str, value: &str) -> Result<(), doltlite::Error> {
    conn.execute(
        "INSERT OR REPLACE INTO manifest (key, value) VALUES (?, ?)",
        &[Value::Text(key.to_string()), Value::Text(value.to_string())],
    )
    .map(|_| ())
}

/// Append one chronicle record (server/src/chronicle/record.rs stored
/// shape: id `{pass_id}#{step_seq}`, payload as serialized JSON TEXT,
/// the pipeline upserts with INSERT OR REPLACE; visibility/provenance
/// are the stored lowercase strings — §1.6 / §1.5). The parameter list
/// mirrors the server's `ChronicleRecord` field set one-for-one.
#[allow(clippy::too_many_arguments)]
pub fn append_chronicle(
    conn: &Connection,
    pass_id: &str,
    step_seq: usize,
    day: i64,
    scope: &str,
    rtype: &str,
    visibility: &str,
    payload: &serde_json::Value,
) -> Result<(), doltlite::Error> {
    conn.execute(
        "INSERT OR REPLACE INTO chronicle \
         (id, pass_id, step_seq, day, scope, type, payload, visibility, provenance) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            Value::Text(format!("{pass_id}#{step_seq}")),
            Value::Text(pass_id.to_string()),
            Value::Integer(step_seq as i64),
            Value::Integer(day),
            Value::Text(scope.to_string()),
            Value::Text(rtype.to_string()),
            Value::Text(payload.to_string()),
            Value::Text(visibility.to_string()),
            Value::Text("simulated".to_string()),
        ],
    )
    .map(|_| ())
}

/// Build the scope fixture events anchor against (mirrors the events.rs
/// suite): one region kind + the canonical anchor instance + a child
/// instance (server/src/store/scope.rs insert shapes).
pub fn scope_fixture(conn: &Connection) -> Result<(), doltlite::Error> {
    conn.execute(
        "INSERT INTO scope_kinds (kind, parent_kind, label) VALUES (?, ?, ?)",
        &[
            Value::Text("region".to_string()),
            Value::Null,
            Value::Text("Continents and large lands".to_string()),
        ],
    )
    .map(|_| ())?;
    conn.execute(
        "INSERT INTO scope_instances (instance_id, kind, parent_instance, label) \
         VALUES (?, ?, ?, ?)",
        &[
            Value::Text("scope.region.theland".to_string()),
            Value::Text("region".to_string()),
            Value::Null,
            Value::Text("The Land".to_string()),
        ],
    )
    .map(|_| ())?;
    conn.execute(
        "INSERT INTO scope_instances (instance_id, kind, parent_instance, label) \
         VALUES (?, ?, ?, ?)",
        &[
            Value::Text("scope.region.marches".to_string()),
            Value::Text("region".to_string()),
            Value::Text("scope.region.theland".to_string()),
            Value::Text("The Marches".to_string()),
        ],
    )
    .map(|_| ())
}

/// Seed one live catalog entry (server/src/items/dal.rs shape; campaign
/// provenance — the item-domain resource-req gate needs a live row).
pub fn seed_catalog_item(conn: &Connection, id: &str) -> Result<(), doltlite::Error> {
    seed_catalog_item_full(
        conn,
        id,
        "Torch",
        "A pitch-soaked torch.",
        "adventuring",
        None,
        &json!({}),
        "campaign",
    )
}

/// Insert one catalog row with the FULL column set parameterized
/// (server/src/items/dal.rs `create_catalog_item`'s 7-column INSERT).
#[allow(clippy::too_many_arguments)] // mirrors the 7 stored columns one-for-one
pub fn seed_catalog_item_full(
    conn: &Connection,
    catalog_id: &str,
    name: &str,
    description: &str,
    category: &str,
    resclass_ref: Option<&str>,
    properties: &serde_json::Value,
    provenance: &str,
) -> Result<(), doltlite::Error> {
    conn.execute(
        "INSERT INTO item_catalog \
         (catalog_id, name, description, category, resclass_ref, properties, \
          provenance) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
        &[
            Value::Text(catalog_id.to_string()),
            Value::Text(name.to_string()),
            Value::Text(description.to_string()),
            Value::Text(category.to_string()),
            resclass_ref
                .map(|r| Value::Text(r.to_string()))
                .unwrap_or(Value::Null),
            Value::Text(properties.to_string()),
            Value::Text(provenance.to_string()),
        ],
    )
    .map(|_| ())
}

/// Insert one owned-item record (server/src/items/dal.rs
/// `create_owned_item`'s 5-column INSERT; scope_ref NULL when absent).
pub fn seed_owned_item(
    conn: &Connection,
    owned_id: &str,
    catalog_ref: &str,
    qty: i64,
    owner_id: &str,
    scope_ref: Option<&str>,
) -> Result<(), doltlite::Error> {
    conn.execute(
        "INSERT INTO item_owned (owned_id, catalog_ref, qty, owner_id, scope_ref) \
         VALUES (?, ?, ?, ?, ?)",
        &[
            Value::Text(owned_id.to_string()),
            Value::Text(catalog_ref.to_string()),
            Value::Integer(qty),
            Value::Text(owner_id.to_string()),
            scope_ref
                .map(|r| Value::Text(r.to_string()))
                .unwrap_or(Value::Null),
        ],
    )
    .map(|_| ())
}

/// Insert one org (server/src/orgs/dal.rs `create_org`'s 12-column
/// INSERT: archetype/scope refs NULL when absent; structure/membership/
/// cohesion_inputs are full serde blobs — leadership/offices, an array
/// of id strings, and stock/conflicts/pressure/rep respectively). The
/// parameter list mirrors the stored column set one-for-one.
#[allow(clippy::too_many_arguments)] // mirrors the 12 stored columns one-for-one
pub fn seed_org(
    conn: &Connection,
    org_id: &str,
    kind: &str,
    label: &str,
    purpose: &str,
    provenance: &str,
    archetype_ref: Option<&str>,
    scope_ref: Option<&str>,
    visibility: &str,
    structure: &serde_json::Value,
    membership: &serde_json::Value,
    cohesion_inputs: &serde_json::Value,
    cohesion_level: &str,
) -> Result<(), doltlite::Error> {
    conn.execute(
        "INSERT INTO orgs \
         (org_id, kind, label, purpose, provenance, archetype_ref, scope_ref, \
          visibility, structure, membership, cohesion_inputs, cohesion_level) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            Value::Text(org_id.to_string()),
            Value::Text(kind.to_string()),
            Value::Text(label.to_string()),
            Value::Text(purpose.to_string()),
            Value::Text(provenance.to_string()),
            archetype_ref
                .map(|r| Value::Text(r.to_string()))
                .unwrap_or(Value::Null),
            scope_ref
                .map(|r| Value::Text(r.to_string()))
                .unwrap_or(Value::Null),
            Value::Text(visibility.to_string()),
            Value::Text(structure.to_string()),
            Value::Text(membership.to_string()),
            Value::Text(cohesion_inputs.to_string()),
            Value::Text(cohesion_level.to_string()),
        ],
    )
    .map(|_| ())
}

// --- character / rule seeds (0014-T2) ------------------------------------------------

/// Insert one character (server/src/characters/dal.rs `create_character`'s
/// 13-column INSERT: location/health/status_flags NULL, avatar/portrait
/// NULL when absent, voice_refs None → the empty array §4.6). The
/// parameter list mirrors the stored column set one-for-one.
pub fn seed_character(
    conn: &Connection,
    id: &str,
    label: &str,
    kind: &str,
    provenance: &str,
    body: &serde_json::Value,
    stats: &serde_json::Value,
) -> Result<(), doltlite::Error> {
    conn.execute(
        "INSERT INTO characters \
         (id, label, kind, provenance, archetype_ref, body, location, \
          health, status_flags, stats, avatar_ref, portrait_ref, voice_refs) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            Value::Text(id.to_string()),
            Value::Text(label.to_string()),
            Value::Text(kind.to_string()),
            Value::Text(provenance.to_string()),
            Value::Null, // archetype_ref — absent in the ported fixtures
            Value::Text(body.to_string()),
            Value::Null, // location
            Value::Null, // health
            Value::Null, // status_flags
            Value::Text(stats.to_string()),
            Value::Null, // avatar_ref — absent in the ported fixtures
            Value::Null, // portrait_ref — absent in the ported fixtures
            // None → store the empty array (§4.6: empty = no samples).
            Value::Text("[]".to_string()),
        ],
    )
    .map(|_| ())
}

/// Fixed `created_at` stamp for the ported rule seeds: the server writes
/// an epoch-ms TEXT string (`now_stamp`); the ported suites never assert
/// on it, and a fixed literal keeps the seeds deterministic.
const RULE_SEED_CREATED_AT: &str = "0";

/// Insert one rule module (server/src/rules/dal.rs `create_module`'s
/// 5-column INSERT; `created_at` is the fixed literal above).
pub fn seed_rule_module(
    conn: &Connection,
    module_id: &str,
    label: &str,
    body: &serde_json::Value,
    provenance: &str,
) -> Result<(), doltlite::Error> {
    conn.execute(
        "INSERT INTO rule_modules (module_id, label, body, provenance, created_at) \
         VALUES (?, ?, ?, ?, ?)",
        &[
            Value::Text(module_id.to_string()),
            Value::Text(label.to_string()),
            Value::Text(body.to_string()),
            Value::Text(provenance.to_string()),
            Value::Text(RULE_SEED_CREATED_AT.to_string()),
        ],
    )
    .map(|_| ())
}

/// Insert one rule entry (server/src/rules/dal.rs `create_entry`'s
/// 7-column INSERT). `kind` is derived from the id's second segment
/// (`rule.<kind>.<slug>`) exactly like the server DAL — the DDL CHECK
/// keeps it to check/tracker/procedure. `refs` is stored as a JSON array
/// of id strings, verbatim.
pub fn seed_rule_entry(
    conn: &Connection,
    entry_id: &str,
    module_id: &str,
    body: &serde_json::Value,
    refs: &[&str],
    provenance: &str,
) -> Result<(), doltlite::Error> {
    let kind = entry_id
        .split('.')
        .nth(1)
        .expect("rule entry id carries its kind segment");
    let refs: Vec<String> = refs.iter().map(|r| (*r).to_string()).collect();
    conn.execute(
        "INSERT INTO rule_entries (entry_id, module_id, kind, refs, body, provenance, \
         created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
        &[
            Value::Text(entry_id.to_string()),
            Value::Text(module_id.to_string()),
            Value::Text(kind.to_string()),
            Value::Text(json!(refs).to_string()),
            Value::Text(body.to_string()),
            Value::Text(provenance.to_string()),
            Value::Text(RULE_SEED_CREATED_AT.to_string()),
        ],
    )
    .map(|_| ())
}

/// Insert one edge (server/src/edges/dal.rs `create_edge`'s 11-column
/// INSERT: directed 0/1, strength NULL when absent, scope/belief refs
/// NULL when absent, believed_by a JSON array of witness id strings).
/// The parameter list mirrors the stored column set one-for-one.
#[allow(clippy::too_many_arguments)] // mirrors the 11 stored columns one-for-one
pub fn seed_edge(
    conn: &Connection,
    id: &str,
    label: &str,
    from_id: &str,
    to_id: &str,
    directed: bool,
    kind: &str,
    visibility: &str,
) -> Result<(), doltlite::Error> {
    conn.execute(
        "INSERT INTO edges \
         (id, label, from_id, to_id, directed, kind, strength, visibility, \
          scope_ref, belief_ref, believed_by) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            Value::Text(id.to_string()),
            Value::Text(label.to_string()),
            Value::Text(from_id.to_string()),
            Value::Text(to_id.to_string()),
            Value::Integer(i64::from(directed)),
            Value::Text(kind.to_string()),
            Value::Null, // strength — absent in the ported fixtures
            Value::Text(visibility.to_string()),
            Value::Null, // scope_ref — absent in the ported fixtures
            Value::Null, // belief_ref — absent in the ported fixtures
            Value::Text(json!([]).to_string()), // believed_by — no witnesses
        ],
    )
    .map(|_| ())
}

// --- narrative seeds (0014-T3) ---------------------------------------------------

/// Insert one arc (server/src/arcs/dal.rs `create_arc`'s 8-column
/// INSERT: stakes/participants serialize as JSON string arrays,
/// linked_events a JSON array of the strict `LinkedEventRef::to_json`
/// shapes; scope_anchor/chapter_ref NULL when absent; visibility the
/// stored lowercase token). The parameter list mirrors the stored
/// column set one-for-one.
#[allow(clippy::too_many_arguments)] // mirrors the 8 stored columns one-for-one
pub fn seed_arc(
    conn: &Connection,
    arc_id: &str,
    status: &str,
    stakes: &[&str],
    participants: &[&str],
    linked_events: &serde_json::Value,
    scope_anchor: Option<&str>,
    chapter_ref: Option<&str>,
    visibility: &str,
) -> Result<(), doltlite::Error> {
    conn.execute(
        "INSERT INTO arcs \
         (arc_id, status, stakes, participants, linked_events, \
          scope_anchor, chapter_ref, visibility) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            Value::Text(arc_id.to_string()),
            Value::Text(status.to_string()),
            Value::Text(serde_json::to_string(stakes).expect("stakes serialize")),
            Value::Text(serde_json::to_string(participants).expect("participants serialize")),
            Value::Text(linked_events.to_string()),
            scope_anchor
                .map(|a| Value::Text(a.to_string()))
                .unwrap_or(Value::Null),
            chapter_ref
                .map(|c| Value::Text(c.to_string()))
                .unwrap_or(Value::Null),
            Value::Text(visibility.to_string()),
        ],
    )
    .map(|_| ())
}

/// Insert one thread (server/src/threads/dal.rs `create_thread`'s
/// 11-column INSERT: objective a JSON array of the strict
/// `ObjectiveCondition::to_json` shapes, participants a JSON string
/// array, clock_size an INTEGER). The deadline column group mirrors
/// the server's representation choice exactly (threads/dal.rs
/// `create_thread`'s deadline match): all-NULL for no deadline,
/// `deadline_event` set for an event link, or `scheduled_day`
/// (+ optional window days) for a scheduled deadline — exactly one
/// representation, or all-NULL.
#[allow(clippy::too_many_arguments)] // mirrors the 11 stored columns one-for-one
#[allow(clippy::type_complexity)] // the four deadline columns are plain Option scalars
pub fn seed_thread(
    conn: &Connection,
    thread_id: &str,
    status: &str,
    objective: &serde_json::Value,
    giver: &str,
    participants: &[&str],
    clock_size: i64,
    deadline_event: Option<&str>,
    scheduled_day: Option<i64>,
    window_start: Option<i64>,
    window_end: Option<i64>,
    visibility: &str,
) -> Result<(), doltlite::Error> {
    conn.execute(
        "INSERT INTO threads \
         (thread_id, status, objective, giver, participants, clock_size, \
          deadline_event, scheduled_day, window_start, window_end, visibility) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            Value::Text(thread_id.to_string()),
            Value::Text(status.to_string()),
            Value::Text(objective.to_string()),
            Value::Text(giver.to_string()),
            Value::Text(serde_json::to_string(participants).expect("participants serialize")),
            Value::Integer(clock_size),
            deadline_event
                .map(|e| Value::Text(e.to_string()))
                .unwrap_or(Value::Null),
            scheduled_day.map(Value::Integer).unwrap_or(Value::Null),
            window_start.map(Value::Integer).unwrap_or(Value::Null),
            window_end.map(Value::Integer).unwrap_or(Value::Null),
            Value::Text(visibility.to_string()),
        ],
    )
    .map(|_| ())
}

/// Insert one belief (server/src/beliefs/dal.rs `create_belief`'s
/// 6-column INSERT: subject the strict `BeliefSubject::to_json` shape,
/// stance/visibility the stored lowercase tokens, scope_anchor NULL
/// when absent).
pub fn seed_belief(
    conn: &Connection,
    belief_id: &str,
    subject: &serde_json::Value,
    holder: &str,
    stance: &str,
    scope_anchor: Option<&str>,
    visibility: &str,
) -> Result<(), doltlite::Error> {
    conn.execute(
        "INSERT INTO beliefs (belief_id, subject, holder, stance, scope_anchor, visibility) \
         VALUES (?, ?, ?, ?, ?, ?)",
        &[
            Value::Text(belief_id.to_string()),
            Value::Text(subject.to_string()),
            Value::Text(holder.to_string()),
            Value::Text(stance.to_string()),
            scope_anchor
                .map(|s| Value::Text(s.to_string()))
                .unwrap_or(Value::Null),
            Value::Text(visibility.to_string()),
        ],
    )
    .map(|_| ())
}

/// Insert one belief-evidence citation (server/src/beliefs/dal.rs
/// `append_belief_evidence`'s 5-column INSERT into the insert-only
/// side table; `seq` mirrors the module's `next_evidence_seq`:
/// `COALESCE(MAX(seq), 0)` then +1 — duplicate citations allowed,
/// each minting a fresh slot).
pub fn seed_belief_evidence(
    conn: &Connection,
    belief_id: &str,
    pass_id: &str,
    step_seq: i64,
    provenance: &str,
) -> Result<(), doltlite::Error> {
    let rows = conn.query(
        "SELECT COALESCE(MAX(seq), 0) FROM belief_evidence WHERE belief_id = ?",
        &[Value::Text(belief_id.to_string())],
    )?;
    let seq = rows
        .first()
        .and_then(|row| row.get(0))
        .and_then(|v| v.as_i64())
        .expect("COALESCE(MAX(seq), 0) returns an integer")
        + 1;
    conn.execute(
        "INSERT INTO belief_evidence (belief_id, seq, pass_id, step_seq, provenance) \
         VALUES (?, ?, ?, ?, ?)",
        &[
            Value::Text(belief_id.to_string()),
            Value::Integer(seq),
            Value::Text(pass_id.to_string()),
            Value::Integer(step_seq),
            Value::Text(provenance.to_string()),
        ],
    )
    .map(|_| ())
}

/// Insert one rep record (server/src/reputation/dal.rs `create_rep`'s
/// 4-column INSERT).
pub fn seed_rep(
    conn: &Connection,
    rep_id: &str,
    holder: &str,
    faction: &str,
    visibility: &str,
) -> Result<(), doltlite::Error> {
    conn.execute(
        "INSERT INTO rep (rep_id, holder, faction, visibility) VALUES (?, ?, ?, ?)",
        &[
            Value::Text(rep_id.to_string()),
            Value::Text(holder.to_string()),
            Value::Text(faction.to_string()),
            Value::Text(visibility.to_string()),
        ],
    )
    .map(|_| ())
}

/// Retire one rep record (server/src/reputation/dal.rs `retire_rep`:
/// DELETE the row, then mint the tombstone with the module's
/// `RETIRE_REASON` = "rep retired" — server/src/tombstone.rs `add`'s
/// `INSERT OR REPLACE`). The delta history survives in the chronicle
/// (append-only); retired rows are gone from `rep`.
pub fn retire_rep(conn: &Connection, rep_id: &str) -> Result<(), doltlite::Error> {
    conn.execute(
        "DELETE FROM rep WHERE rep_id = ?",
        &[Value::Text(rep_id.to_string())],
    )?;
    conn.execute(
        "INSERT OR REPLACE INTO tombstone (id, reason) VALUES (?, ?)",
        &[
            Value::Text(rep_id.to_string()),
            Value::Text("rep retired".to_string()),
        ],
    )
    .map(|_| ())
}

// --- event seeds (§3.5/§3.6 stored shapes) ----------------------------------------

/// One resource requirement in stored form: id + optional qty.
pub struct ResourceReqSeed {
    /// The required resource id (§1.2).
    pub id: String,
    /// Optional quantity; `None` = unquantified (stored with qty omitted).
    pub qty: Option<u32>,
}

/// One planned event seed (mirrors the events.rs `EventRecord` builder):
/// proposed, player-facing, anchored at `scope.region.theland`.
pub struct SeedEvent {
    /// The event's stable id (§1.2).
    pub event_id: String,
    /// Scope anchor (§3.3/§3.5).
    pub scope_anchor: String,
    /// Target in-game date (§3.6).
    pub scheduled_date: Date,
    /// Optional earliest acceptable date.
    pub window_start: Option<Date>,
    /// Optional latest acceptable date.
    pub window_end: Option<Date>,
    /// Player-agreement flag (§3.6).
    pub player_agreed: bool,
    /// Undecided flag (§3.6).
    pub undecided: bool,
    /// World-event flag (§3.6).
    pub world_event: bool,
    /// Visibility ceiling (§1.6).
    pub visibility: String,
    /// Prerequisite event ids (§3.6).
    pub prereqs: Vec<String>,
    /// Resource requirements (§3.6).
    pub resource_reqs: Vec<ResourceReqSeed>,
}

/// Canonical event builder (mirrors the events.rs suite `ev()`).
pub fn ev(id: &str, scheduled: i64) -> SeedEvent {
    SeedEvent {
        event_id: id.to_string(),
        scope_anchor: "scope.region.theland".to_string(),
        scheduled_date: day(scheduled),
        window_start: None,
        window_end: None,
        player_agreed: false,
        undecided: false,
        world_event: false,
        visibility: "player".to_string(),
        prereqs: vec![],
        resource_reqs: vec![],
    }
}

/// Optional window bound → Value (NULL when absent — the window columns
/// are independently nullable; server/src/store/event.rs `day_value`).
fn day_value(day: Option<Date>) -> Value {
    day.map_or(Value::Null, |d| Value::Integer(d.day_number()))
}

/// Insert one event (server/src/store/event.rs `create_event`'s 11-column
/// INSERT: flags 0/1, prereqs a JSON array of id strings, resource_reqs a
/// JSON array of `{"id": ..., "qty": ...}` objects with qty omitted when
/// None). The port seeds raw SQL — the server's ref-validation gates are
/// bypassed, but the stored shape is byte-identical.
pub fn seed_event(conn: &Connection, record: &SeedEvent) -> Result<(), doltlite::Error> {
    let mut req_objects = Vec::new();
    for req in &record.resource_reqs {
        let mut object = serde_json::Map::new();
        object.insert("id".to_string(), serde_json::Value::String(req.id.clone()));
        if let Some(qty) = req.qty {
            object.insert("qty".to_string(), serde_json::Value::from(qty));
        }
        req_objects.push(serde_json::Value::Object(object));
    }
    conn.execute(
        "INSERT INTO events (event_id, scope_anchor, scheduled_date, window_start, \
         window_end, player_agreed, undecided, world_event, visibility, prereqs, \
         resource_reqs) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            Value::Text(record.event_id.clone()),
            Value::Text(record.scope_anchor.clone()),
            Value::Integer(record.scheduled_date.day_number()),
            day_value(record.window_start),
            day_value(record.window_end),
            Value::Integer(i64::from(record.player_agreed)),
            Value::Integer(i64::from(record.undecided)),
            Value::Integer(i64::from(record.world_event)),
            Value::Text(record.visibility.clone()),
            Value::Text(json!(record.prereqs).to_string()),
            Value::Text(serde_json::Value::Array(req_objects).to_string()),
        ],
    )
    .map(|_| ())
}

/// Commit the writer's working state exactly like the server's
/// `Store::commit` (server/src/store/db.rs): `dolt_add('-A')` then
/// `dolt_commit('-m', message)`.
pub fn commit(conn: &Connection, message: &str) -> Result<(), doltlite::Error> {
    conn.execute("SELECT dolt_add('-A')", &[]).map(|_| ())?;
    conn.query_row(
        "SELECT dolt_commit('-m', ?)",
        &[Value::Text(message.to_string())],
    )
    .map(|_| ())
}
