//! Store schema DDL - the single source for every schema statement the
//! project applies (task 0015-T0c). 46 per-statement primitives (33
//! tables and 13 indexes), the historical server group consts assembled
//! from them, and the reader-seed batch (`FULL_DDL`) + canonical order
//! (`APPLICATION_ORDER`). See the parent module docs for the layering and
//! the convergence model.

// Statement text exists EXACTLY ONCE: inside the per-statement
// `macro_rules!` literals below. `concat!` accepts literals only (not
// const identifiers), so the primitive consts alias the macros and the
// batch consts concatenate the macros at compile time - byte-identical
// to the pre-T0c server batches, single-sourced.

// --- primitives: one macro + one const per statement, no trailing `;` ---------
// Grouped by domain in canonical application order (ddl::APPLICATION_ORDER).

// --- store bootstrap (BOOTSTRAP_DDL batch) ---------------------------------------

macro_rules! manifest_table {
    () => {
        "CREATE TABLE IF NOT EXISTS manifest (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
)"
    };
}
pub const MANIFEST_TABLE: &str = manifest_table!();

macro_rules! chronicle_table {
    () => {
        "CREATE TABLE IF NOT EXISTS chronicle (
    id TEXT PRIMARY KEY,
    pass_id TEXT NOT NULL,
    step_seq INTEGER NOT NULL,
    day INTEGER NOT NULL,
    scope TEXT NOT NULL,
    type TEXT NOT NULL,
    payload TEXT NOT NULL,
    visibility TEXT NOT NULL,
    provenance TEXT NOT NULL
)"
    };
}
pub const CHRONICLE_TABLE: &str = chronicle_table!();

macro_rules! tombstone_table {
    () => {
        "CREATE TABLE IF NOT EXISTS tombstone (
    id TEXT PRIMARY KEY,
    reason TEXT NOT NULL
)"
    };
}
pub const TOMBSTONE_TABLE: &str = tombstone_table!();

macro_rules! save_refs_table {
    () => {
        "CREATE TABLE IF NOT EXISTS save_refs (
    name TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    slug TEXT NOT NULL,
    pass_id TEXT,
    commit_hash TEXT NOT NULL,
    content_hashes TEXT NOT NULL
)"
    };
}
pub const SAVE_REFS_TABLE: &str = save_refs_table!();

macro_rules! chronicle_day_scope_type_index {
    () => {
        "CREATE INDEX IF NOT EXISTS chronicle_day_scope_type ON chronicle (day, scope, type)"
    };
}
pub const CHRONICLE_DAY_SCOPE_TYPE_INDEX: &str = chronicle_day_scope_type_index!();

// --- scope hierarchy (SCOPE_TABLE_DDL batch) -------------------------------------

macro_rules! scope_kinds_table {
    () => {
        "CREATE TABLE IF NOT EXISTS scope_kinds (
    kind TEXT PRIMARY KEY,
    parent_kind TEXT,
    label TEXT NOT NULL
)"
    };
}
pub const SCOPE_KINDS_TABLE: &str = scope_kinds_table!();

macro_rules! scope_instances_table {
    () => {
        "CREATE TABLE IF NOT EXISTS scope_instances (
    instance_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    parent_instance TEXT,
    label TEXT NOT NULL
)"
    };
}
pub const SCOPE_INSTANCES_TABLE: &str = scope_instances_table!();

macro_rules! scope_instances_kind_index {
    () => {
        "CREATE INDEX IF NOT EXISTS scope_instances_kind ON scope_instances (kind)"
    };
}
pub const SCOPE_INSTANCES_KIND_INDEX: &str = scope_instances_kind_index!();

macro_rules! scope_instances_parent_index {
    () => {
        "CREATE INDEX IF NOT EXISTS scope_instances_parent ON scope_instances (parent_instance)"
    };
}
pub const SCOPE_INSTANCES_PARENT_INDEX: &str = scope_instances_parent_index!();

// --- lore (LORE_TABLE_DDL batch) -------------------------------------------------

macro_rules! lore_kinds_table {
    () => {
        "CREATE TABLE IF NOT EXISTS lore_kinds (
    kind TEXT PRIMARY KEY,
    label TEXT NOT NULL
)"
    };
}
pub const LORE_KINDS_TABLE: &str = lore_kinds_table!();

macro_rules! lore_records_table {
    () => {
        "CREATE TABLE IF NOT EXISTS lore_records (
    lore_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    tier TEXT NOT NULL,
    scope_anchor TEXT NOT NULL,
    visibility TEXT NOT NULL,
    body TEXT NOT NULL,
    label TEXT NOT NULL
)"
    };
}
pub const LORE_RECORDS_TABLE: &str = lore_records_table!();

macro_rules! lore_records_tier_index {
    () => {
        "CREATE INDEX IF NOT EXISTS lore_records_tier ON lore_records (tier)"
    };
}
pub const LORE_RECORDS_TIER_INDEX: &str = lore_records_tier_index!();

macro_rules! lore_records_scope_index {
    () => {
        "CREATE INDEX IF NOT EXISTS lore_records_scope ON lore_records (scope_anchor)"
    };
}
pub const LORE_RECORDS_SCOPE_INDEX: &str = lore_records_scope_index!();

// --- rules (RULE_TABLE_DDL) ------------------------------------------------------

macro_rules! rule_modules_table {
    () => {
        "CREATE TABLE IF NOT EXISTS rule_modules (
        module_id TEXT PRIMARY KEY,
        label TEXT NOT NULL,
        body JSON TEXT NOT NULL DEFAULT '{}',
        provenance TEXT NOT NULL,
        created_at TEXT NOT NULL
    )"
    };
}
pub const RULE_MODULES_TABLE: &str = rule_modules_table!();

macro_rules! rule_entries_table {
    () => {
        "CREATE TABLE IF NOT EXISTS rule_entries (
        entry_id TEXT PRIMARY KEY,
        module_id TEXT NOT NULL REFERENCES rule_modules(module_id),
        kind TEXT NOT NULL CHECK(kind IN ('check','tracker','procedure')),
        refs JSON TEXT NOT NULL DEFAULT '[]',
        body JSON TEXT NOT NULL DEFAULT '{}',
        provenance TEXT NOT NULL,
        created_at TEXT NOT NULL
    )"
    };
}
pub const RULE_ENTRIES_TABLE: &str = rule_entries_table!();

macro_rules! rule_entries_module_index {
    () => {
        "CREATE INDEX IF NOT EXISTS rule_entries_module ON rule_entries (module_id)"
    };
}
pub const RULE_ENTRIES_MODULE_INDEX: &str = rule_entries_module_index!();

macro_rules! rule_entries_kind_index {
    () => {
        "CREATE INDEX IF NOT EXISTS rule_entries_kind ON rule_entries (kind)"
    };
}
pub const RULE_ENTRIES_KIND_INDEX: &str = rule_entries_kind_index!();

// --- events (EVENT_TABLE_DDL) ----------------------------------------------------

macro_rules! events_table {
    () => {
        "CREATE TABLE IF NOT EXISTS events (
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
    )"
    };
}
pub const EVENTS_TABLE: &str = events_table!();

macro_rules! events_scheduled_date_index {
    () => {
        "CREATE INDEX IF NOT EXISTS events_scheduled_date ON events (scheduled_date)"
    };
}
pub const EVENTS_SCHEDULED_DATE_INDEX: &str = events_scheduled_date_index!();

// --- calendar (CAL_TABLE_DDL) ----------------------------------------------------

macro_rules! cal_declarations_table {
    () => {
        "CREATE TABLE IF NOT EXISTS cal_declarations (
        cal_id TEXT PRIMARY KEY,
        structure TEXT NOT NULL
    )"
    };
}
pub const CAL_DECLARATIONS_TABLE: &str = cal_declarations_table!();

macro_rules! calendar_state_table {
    () => {
        "CREATE TABLE IF NOT EXISTS calendar_state (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        current_day INTEGER NOT NULL
    )"
    };
}
pub const CALENDAR_STATE_TABLE: &str = calendar_state_table!();

macro_rules! calendar_entries_table {
    () => {
        "CREATE TABLE IF NOT EXISTS calendar_entries (
        entry_day INTEGER NOT NULL,
        event_id TEXT NOT NULL,
        PRIMARY KEY (entry_day, event_id)
    )"
    };
}
pub const CALENDAR_ENTRIES_TABLE: &str = calendar_entries_table!();

// --- characters (CHARACTER_TABLE_DDL) --------------------------------------------

macro_rules! characters_table {
    () => {
        "CREATE TABLE IF NOT EXISTS characters (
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
    )"
    };
}
pub const CHARACTERS_TABLE: &str = characters_table!();

// --- edges (EDGE_TABLE_DDL) ------------------------------------------------------

macro_rules! edges_table {
    () => {
        "CREATE TABLE IF NOT EXISTS edges (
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
    )"
    };
}
pub const EDGES_TABLE: &str = edges_table!();

macro_rules! edge_evolution_table {
    () => {
        "CREATE TABLE IF NOT EXISTS edge_evolution (
        edge_id  TEXT NOT NULL,
        seq      INTEGER NOT NULL,
        day      INTEGER NOT NULL,
        kind     TEXT,
        strength INTEGER,
        note     TEXT,
        PRIMARY KEY (edge_id, seq)
    )"
    };
}
pub const EDGE_EVOLUTION_TABLE: &str = edge_evolution_table!();

macro_rules! idx_edges_from_index {
    () => {
        "CREATE INDEX IF NOT EXISTS idx_edges_from ON edges(from_id)"
    };
}
pub const IDX_EDGES_FROM_INDEX: &str = idx_edges_from_index!();

macro_rules! idx_edges_to_index {
    () => {
        "CREATE INDEX IF NOT EXISTS idx_edges_to ON edges(to_id)"
    };
}
pub const IDX_EDGES_TO_INDEX: &str = idx_edges_to_index!();

macro_rules! idx_edges_scope_index {
    () => {
        "CREATE INDEX IF NOT EXISTS idx_edges_scope ON edges(scope_ref)"
    };
}
pub const IDX_EDGES_SCOPE_INDEX: &str = idx_edges_scope_index!();

// --- orgs (ORG_TABLE_DDL) --------------------------------------------------------

macro_rules! orgs_table {
    () => {
        "CREATE TABLE IF NOT EXISTS orgs (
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
    )"
    };
}
pub const ORGS_TABLE: &str = orgs_table!();

// --- items (ITEM_TABLE_DDL) ------------------------------------------------------

macro_rules! item_catalog_table {
    () => {
        "CREATE TABLE IF NOT EXISTS item_catalog (
        catalog_id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        description TEXT NOT NULL DEFAULT '',
        category TEXT NOT NULL DEFAULT '',
        resclass_ref TEXT,
        properties TEXT NOT NULL DEFAULT '{}',
        provenance TEXT NOT NULL
    )"
    };
}
pub const ITEM_CATALOG_TABLE: &str = item_catalog_table!();

macro_rules! item_owned_table {
    () => {
        "CREATE TABLE IF NOT EXISTS item_owned (
        owned_id TEXT PRIMARY KEY,
        catalog_ref TEXT NOT NULL,
        qty INTEGER NOT NULL,
        owner_id TEXT NOT NULL,
        scope_ref TEXT
    )"
    };
}
pub const ITEM_OWNED_TABLE: &str = item_owned_table!();

// --- arcs (ARC_TABLE_DDL) --------------------------------------------------------

macro_rules! arcs_table {
    () => {
        "CREATE TABLE IF NOT EXISTS arcs (arc_id TEXT PRIMARY KEY, status TEXT NOT NULL, stakes TEXT NOT NULL DEFAULT '[]', participants TEXT NOT NULL DEFAULT '[]', linked_events TEXT NOT NULL DEFAULT '[]', scope_anchor TEXT, chapter_ref TEXT, visibility TEXT NOT NULL)"
    };
}
pub const ARCS_TABLE: &str = arcs_table!();

// --- threads (THREADS_TABLE_DDL) -------------------------------------------------

macro_rules! threads_table {
    () => {
        "CREATE TABLE IF NOT EXISTS threads (thread_id TEXT PRIMARY KEY, status TEXT NOT NULL, objective TEXT NOT NULL DEFAULT '[]', giver TEXT NOT NULL, participants TEXT NOT NULL DEFAULT '[]', clock_size INTEGER NOT NULL, deadline_event TEXT, scheduled_day INTEGER, window_start INTEGER, window_end INTEGER, visibility TEXT NOT NULL)"
    };
}
pub const THREADS_TABLE: &str = threads_table!();

// --- beliefs (BELIEFS_TABLE_DDL + BELIEF_EVIDENCE_TABLE_DDL) ---------------------

macro_rules! beliefs_table {
    () => {
        "CREATE TABLE IF NOT EXISTS beliefs (
        belief_id TEXT PRIMARY KEY,
        subject TEXT NOT NULL,
        holder TEXT NOT NULL,
        stance TEXT NOT NULL,
        scope_anchor TEXT,
        visibility TEXT NOT NULL
    )"
    };
}
pub const BELIEFS_TABLE: &str = beliefs_table!();

macro_rules! belief_evidence_table {
    () => {
        "CREATE TABLE IF NOT EXISTS belief_evidence (
        belief_id TEXT NOT NULL,
        seq INTEGER NOT NULL,
        pass_id TEXT NOT NULL,
        step_seq INTEGER NOT NULL,
        provenance TEXT NOT NULL,
        PRIMARY KEY (belief_id, seq)
    )"
    };
}
pub const BELIEF_EVIDENCE_TABLE: &str = belief_evidence_table!();

// --- reputation (REP_TABLE_DDL) --------------------------------------------------

macro_rules! rep_table {
    () => {
        "CREATE TABLE IF NOT EXISTS rep (
        rep_id TEXT PRIMARY KEY,
        holder TEXT NOT NULL,
        faction TEXT NOT NULL,
        visibility TEXT NOT NULL
    )"
    };
}
pub const REP_TABLE: &str = rep_table!();

// --- prompt configs (PROMPT_CONFIGS_TABLE_DDL) -----------------------------------

macro_rules! prompt_configs_table {
    () => {
        "CREATE TABLE IF NOT EXISTS prompt_configs (config_name TEXT NOT NULL, role TEXT NOT NULL, template TEXT NOT NULL, PRIMARY KEY (config_name, role))"
    };
}
pub const PROMPT_CONFIGS_TABLE: &str = prompt_configs_table!();

// --- memory (MEMORY_TABLE_DDL) ---------------------------------------------------

macro_rules! unit_embeddings_table {
    () => {
        "CREATE TABLE IF NOT EXISTS unit_embeddings (unit_kind TEXT NOT NULL, unit_id TEXT NOT NULL, content_hash TEXT NOT NULL, dim INTEGER NOT NULL, embedding TEXT NOT NULL, PRIMARY KEY (unit_kind, unit_id))"
    };
}
pub const UNIT_EMBEDDINGS_TABLE: &str = unit_embeddings_table!();

macro_rules! unit_embeddings_hash_index {
    () => {
        "CREATE INDEX IF NOT EXISTS unit_embeddings_hash ON unit_embeddings (content_hash)"
    };
}
pub const UNIT_EMBEDDINGS_HASH_INDEX: &str = unit_embeddings_hash_index!();

macro_rules! unit_salience_table {
    () => {
        "CREATE TABLE IF NOT EXISTS unit_salience (unit_kind TEXT NOT NULL, unit_id TEXT NOT NULL, score REAL NOT NULL, scored_day INTEGER NOT NULL, PRIMARY KEY (unit_kind, unit_id))"
    };
}
pub const UNIT_SALIENCE_TABLE: &str = unit_salience_table!();

macro_rules! summaries_table {
    () => {
        "CREATE TABLE IF NOT EXISTS summaries (summary_id TEXT PRIMARY KEY, tier INTEGER NOT NULL, scope TEXT, content TEXT NOT NULL, content_hash TEXT NOT NULL, source_ids TEXT NOT NULL, day INTEGER NOT NULL)"
    };
}
pub const SUMMARIES_TABLE: &str = summaries_table!();

macro_rules! summaries_tier_scope_index {
    () => {
        "CREATE INDEX IF NOT EXISTS summaries_tier_scope ON summaries (tier, scope)"
    };
}
pub const SUMMARIES_TIER_SCOPE_INDEX: &str = summaries_tier_scope_index!();

macro_rules! soul_records_table {
    () => {
        "CREATE TABLE IF NOT EXISTS soul_records (char_id TEXT PRIMARY KEY, content_hash TEXT NOT NULL, payload TEXT NOT NULL, updated_day INTEGER NOT NULL)"
    };
}
pub const SOUL_RECORDS_TABLE: &str = soul_records_table!();

// --- simulation (DISPOSITION_TABLE_DDL) ------------------------------------------

macro_rules! event_dispositions_table {
    () => {
        "CREATE TABLE IF NOT EXISTS event_dispositions (
        event_id TEXT PRIMARY KEY,
        decision TEXT NOT NULL,
        provenance TEXT NOT NULL,
        reasoning TEXT,
        evidence_json TEXT NOT NULL,
        day INTEGER NOT NULL
    )"
    };
}
pub const EVENT_DISPOSITIONS_TABLE: &str = event_dispositions_table!();

// --- chapters (CHAPTERS_TABLE_DDL) -----------------------------------------------

macro_rules! chapters_table {
    () => {
        "CREATE TABLE IF NOT EXISTS chapters (chapter_id TEXT PRIMARY KEY, open_day INTEGER NOT NULL, close_day INTEGER)"
    };
}
pub const CHAPTERS_TABLE: &str = chapters_table!();

// --- campaign baseline (BASELINE_TABLE_DDL - outside the store open chain) -------

macro_rules! baseline_table {
    () => {
        "CREATE TABLE IF NOT EXISTS baseline (key TEXT PRIMARY KEY, value TEXT NOT NULL)"
    };
}
pub const BASELINE_TABLE: &str = baseline_table!();

// --- group layer: mirrors the pre-T0c server const names/shapes ----------------
// (server DDL consts are re-export shims of these; call sites unchanged).

/// Store bootstrap batch (server/src/store/db.rs): manifest, chronicle,
/// tombstone, save_refs + the chronicle convergence index. Applied via
/// `execute_batch` on create. Minimal S1.5/S1.8 shape (OQ-7): the schema
/// version lives IN the manifest table - no separate `schema_version`
/// table.
/// Batch wrapping: `"\n" + stmt + ";\n"` repetition (byte-identical to the pre-T0c server const).
pub const BOOTSTRAP_DDL: &str = concat!(
    "\n",
    manifest_table!(),
    ";\n",
    chronicle_table!(),
    ";\n",
    tombstone_table!(),
    ";\n",
    save_refs_table!(),
    ";\n",
    chronicle_day_scope_type_index!(),
    ";\n",
);

/// The chronicle column list — the ONE source of the column order
/// (0016-T3, beside `BOOTSTRAP_DDL` which embeds [`CHRONICLE_TABLE`]).
/// Server column lists (the pipeline upsert's positional bind list, the
/// chronicle SELECT list) reference this const instead of carrying
/// literals; the `schema_fidelity` pin asserts the order here matches
/// the DDL, so a reordering on either side fails the gate.
pub const CHRONICLE_COLUMNS: &str =
    "id, pass_id, step_seq, day, scope, type, payload, visibility, provenance";

/// T4 convergence index (OQ-2): the `(day, scope, type)` recall access
/// pattern. Also part of `BOOTSTRAP_DDL`; the server's
/// `Store::ensure_chronicle_index` re-runs it idempotently on every
/// open/create so stores created before the index existed converge
/// without a migration framework. ONE primitive const, two server use
/// sites - the intentional convergence double-use, without duplicate
/// text.
pub const CHRONICLE_INDEX_DDL: &str = CHRONICLE_DAY_SCOPE_TYPE_INDEX;

/// Scope-hierarchy tables + access-path indexes (task 0006-T3).
/// Idempotent (`IF NOT EXISTS`), re-run on every create/open by
/// `Store::ensure_scope_tables` (OQ-2 ruling B pattern).
/// Batch wrapping: `"\n" + stmt + ";\n"` repetition (byte-identical to the pre-T0c server const).
pub const SCOPE_TABLE_DDL: &str = concat!(
    "\n",
    scope_kinds_table!(),
    ";\n",
    scope_instances_table!(),
    ";\n",
    scope_instances_kind_index!(),
    ";\n",
    scope_instances_parent_index!(),
    ";\n",
);

/// Lore tables + access-path indexes (task 0006-T4). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by
/// `Store::ensure_lore_tables` (OQ-2 ruling B pattern).
/// Batch wrapping: `"\n" + stmt + ";\n"` repetition (byte-identical to the pre-T0c server const).
pub const LORE_TABLE_DDL: &str = concat!(
    "\n",
    lore_kinds_table!(),
    ";\n",
    lore_records_table!(),
    ";\n",
    lore_records_tier_index!(),
    ";\n",
    lore_records_scope_index!(),
    ";\n",
);

/// Event table + access-path index statements (task 0006-T6). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by `ensure_event_tables`
/// (OQ-2 ruling B pattern).
/// One statement per entry - the public query channel prepares a single statement per call.
pub const EVENT_TABLE_DDL: [&str; 2] = [EVENTS_TABLE, EVENTS_SCHEDULED_DATE_INDEX];

/// Campaign-layer table DDL (via the query escape hatch, like manifest
/// rows): the immutable baseline content, committed to `main` once
/// (S1.3). The ONLY table outside the store open chain - created by
/// campaign bootstrap, not by `Store::create`/`Store::open`.
/// Bare single statement (no batch wrapping), byte-identical to the pre-T0c const.
pub const BASELINE_TABLE_DDL: &str = BASELINE_TABLE;

/// Calendar state table statements (task 0006-T7). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by `ensure_tables`
/// (OQ-2 ruling B pattern).
/// One statement per entry - the public query channel prepares a single statement per call.
pub const CAL_TABLE_DDL: [&str; 3] = [
    CAL_DECLARATIONS_TABLE,
    CALENDAR_STATE_TABLE,
    CALENDAR_ENTRIES_TABLE,
];

/// Edge tables + access-path index statements (task 0007-T3). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by `ensure_tables`.
/// One statement per entry - the public query channel prepares a single statement per call.
pub const EDGE_TABLE_DDL: [&str; 5] = [
    EDGES_TABLE,
    EDGE_EVOLUTION_TABLE,
    IDX_EDGES_FROM_INDEX,
    IDX_EDGES_TO_INDEX,
    IDX_EDGES_SCOPE_INDEX,
];

/// The `characters` table statement (task 0007-T2). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by `ensure_tables`.
/// One statement per entry - the public query channel prepares a single statement per call.
pub const CHARACTER_TABLE_DDL: [&str; 1] = [CHARACTERS_TABLE];

/// Belief tables (task 0008-T3). Idempotent (`IF NOT EXISTS`), re-run
/// on every create/open by `ensure_tables`.
/// One statement per entry - the public query channel prepares a single statement per call.
pub const BELIEFS_TABLE_DDL: [&str; 1] = [BELIEFS_TABLE];

/// The insert-only belief evidence side table (0008-D3). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by `ensure_tables`.
/// One statement per entry - the public query channel prepares a single statement per call.
pub const BELIEF_EVIDENCE_TABLE_DDL: [&str; 1] = [BELIEF_EVIDENCE_TABLE];

/// The rep table (task 0008-T4). Idempotent (`IF NOT EXISTS`), re-run
/// on every create/open by `ensure_tables`.
/// One statement per entry - the public query channel prepares a single statement per call.
pub const REP_TABLE_DDL: [&str; 1] = [REP_TABLE];

/// The `arcs` table statement (task 0008-T1). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by `ensure_tables`.
/// One statement per entry - the public query channel prepares a single statement per call.
pub const ARC_TABLE_DDL: [&str; 1] = [ARCS_TABLE];

/// The `threads` table statement (task 0008-T2). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by `ensure_tables`.
/// One statement per entry - the public query channel prepares a single statement per call.
pub const THREADS_TABLE_DDL: [&str; 1] = [THREADS_TABLE];

/// The `prompt_configs` table statement (S6.2). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by `ensure_tables`.
/// One statement per entry - the public query channel prepares a single statement per call.
pub const PROMPT_CONFIGS_TABLE_DDL: [&str; 1] = [PROMPT_CONFIGS_TABLE];

/// The item table statements (task 0007-T5). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by `ensure_tables`.
/// One statement per entry - the public query channel prepares a single statement per call.
pub const ITEM_TABLE_DDL: [&str; 2] = [ITEM_CATALOG_TABLE, ITEM_OWNED_TABLE];

/// The simulation carrier DDL (S8.2, pinned). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by
/// `ensure_disposition_tables`.
/// One statement per entry - the public query channel prepares a single statement per call.
pub const DISPOSITION_TABLE_DDL: [&str; 1] = [EVENT_DISPOSITIONS_TABLE];

/// The `orgs` table statement (task 0007-T4). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by `ensure_tables`.
/// One statement per entry - the public query channel prepares a single statement per call.
pub const ORG_TABLE_DDL: [&str; 1] = [ORGS_TABLE];

/// Rule table + access-path index statements (task 0006-T5). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by `ensure_tables`.
/// One statement per entry - the public query channel prepares a single statement per call.
pub const RULE_TABLE_DDL: [&str; 4] = [
    RULE_MODULES_TABLE,
    RULE_ENTRIES_TABLE,
    RULE_ENTRIES_MODULE_INDEX,
    RULE_ENTRIES_KIND_INDEX,
];

/// The S6.3 memory tables + access-path indexes. Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by `ensure_tables`
/// (OQ-2 ruling B additive-convergence pattern - no schema-version
/// bump, D-6).
/// One statement per entry - the public query channel prepares a single statement per call.
pub const MEMORY_TABLE_DDL: [&str; 6] = [
    UNIT_EMBEDDINGS_TABLE,
    UNIT_EMBEDDINGS_HASH_INDEX,
    UNIT_SALIENCE_TABLE,
    SUMMARIES_TABLE,
    SUMMARIES_TIER_SCOPE_INDEX,
    SOUL_RECORDS_TABLE,
];

/// The `chapters` table statement (task 0010-T10). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by `ensure_tables`.
/// One statement per entry - the public query channel prepares a single statement per call.
pub const CHAPTERS_TABLE_DDL: [&str; 1] = [CHAPTERS_TABLE];

// --- batch layer: reader seed + canonical order documentation -------------------

/// The complete schema as ONE batch string, in canonical application order
/// (S2.3: the server open order), `"\n" + stmt + ";\n"` wrapped - the seed
/// for mcp/common test support's single `execute_batch` (replaces the old
/// 214-line hand-mirrored `FULL_DDL`). Zero FOREIGN KEY constraints exist
/// and every statement is `IF NOT EXISTS`, so order is semantically inert
/// today; it is canonical for FK safety if FKs are ever introduced.
pub const FULL_DDL: &str = concat!(
    "\n",
    manifest_table!(),
    ";\n",
    chronicle_table!(),
    ";\n",
    tombstone_table!(),
    ";\n",
    save_refs_table!(),
    ";\n",
    chronicle_day_scope_type_index!(),
    ";\n",
    scope_kinds_table!(),
    ";\n",
    scope_instances_table!(),
    ";\n",
    scope_instances_kind_index!(),
    ";\n",
    scope_instances_parent_index!(),
    ";\n",
    lore_kinds_table!(),
    ";\n",
    lore_records_table!(),
    ";\n",
    lore_records_tier_index!(),
    ";\n",
    lore_records_scope_index!(),
    ";\n",
    rule_modules_table!(),
    ";\n",
    rule_entries_table!(),
    ";\n",
    rule_entries_module_index!(),
    ";\n",
    rule_entries_kind_index!(),
    ";\n",
    events_table!(),
    ";\n",
    events_scheduled_date_index!(),
    ";\n",
    cal_declarations_table!(),
    ";\n",
    calendar_state_table!(),
    ";\n",
    calendar_entries_table!(),
    ";\n",
    characters_table!(),
    ";\n",
    edges_table!(),
    ";\n",
    edge_evolution_table!(),
    ";\n",
    idx_edges_from_index!(),
    ";\n",
    idx_edges_to_index!(),
    ";\n",
    idx_edges_scope_index!(),
    ";\n",
    orgs_table!(),
    ";\n",
    item_catalog_table!(),
    ";\n",
    item_owned_table!(),
    ";\n",
    arcs_table!(),
    ";\n",
    threads_table!(),
    ";\n",
    beliefs_table!(),
    ";\n",
    belief_evidence_table!(),
    ";\n",
    rep_table!(),
    ";\n",
    prompt_configs_table!(),
    ";\n",
    unit_embeddings_table!(),
    ";\n",
    unit_embeddings_hash_index!(),
    ";\n",
    unit_salience_table!(),
    ";\n",
    summaries_table!(),
    ";\n",
    summaries_tier_scope_index!(),
    ";\n",
    soul_records_table!(),
    ";\n",
    event_dispositions_table!(),
    ";\n",
    chapters_table!(),
    ";\n",
    baseline_table!(),
    ";\n",
);

/// The canonical application order as grouped references to the same
/// primitive consts (grouped by the server module that applies them). The
/// first 18 groups are the store open chain (db.rs `Store::create`/
/// `Store::open` ensure sequence); the last is the campaign baseline -
/// the only table outside the open chain. Flattening this list yields
/// exactly the 46 primitives; `FULL_DDL` is their batch wrapping.
pub const APPLICATION_ORDER: &[&[&str]] = &[
    // store bootstrap (BOOTSTRAP_DDL batch)
    &[
        MANIFEST_TABLE,
        CHRONICLE_TABLE,
        TOMBSTONE_TABLE,
        SAVE_REFS_TABLE,
        CHRONICLE_DAY_SCOPE_TYPE_INDEX,
    ],
    // scope hierarchy (SCOPE_TABLE_DDL batch)
    &[
        SCOPE_KINDS_TABLE,
        SCOPE_INSTANCES_TABLE,
        SCOPE_INSTANCES_KIND_INDEX,
        SCOPE_INSTANCES_PARENT_INDEX,
    ],
    // lore (LORE_TABLE_DDL batch)
    &[
        LORE_KINDS_TABLE,
        LORE_RECORDS_TABLE,
        LORE_RECORDS_TIER_INDEX,
        LORE_RECORDS_SCOPE_INDEX,
    ],
    // rules (RULE_TABLE_DDL)
    &[
        RULE_MODULES_TABLE,
        RULE_ENTRIES_TABLE,
        RULE_ENTRIES_MODULE_INDEX,
        RULE_ENTRIES_KIND_INDEX,
    ],
    // events (EVENT_TABLE_DDL)
    &[EVENTS_TABLE, EVENTS_SCHEDULED_DATE_INDEX],
    // calendar (CAL_TABLE_DDL)
    &[
        CAL_DECLARATIONS_TABLE,
        CALENDAR_STATE_TABLE,
        CALENDAR_ENTRIES_TABLE,
    ],
    // characters (CHARACTER_TABLE_DDL)
    &[CHARACTERS_TABLE],
    // edges (EDGE_TABLE_DDL)
    &[
        EDGES_TABLE,
        EDGE_EVOLUTION_TABLE,
        IDX_EDGES_FROM_INDEX,
        IDX_EDGES_TO_INDEX,
        IDX_EDGES_SCOPE_INDEX,
    ],
    // orgs (ORG_TABLE_DDL)
    &[ORGS_TABLE],
    // items (ITEM_TABLE_DDL)
    &[ITEM_CATALOG_TABLE, ITEM_OWNED_TABLE],
    // arcs (ARC_TABLE_DDL)
    &[ARCS_TABLE],
    // threads (THREADS_TABLE_DDL)
    &[THREADS_TABLE],
    // beliefs (BELIEFS_TABLE_DDL + BELIEF_EVIDENCE_TABLE_DDL)
    &[BELIEFS_TABLE, BELIEF_EVIDENCE_TABLE],
    // reputation (REP_TABLE_DDL)
    &[REP_TABLE],
    // prompt configs (PROMPT_CONFIGS_TABLE_DDL)
    &[PROMPT_CONFIGS_TABLE],
    // memory (MEMORY_TABLE_DDL)
    &[
        UNIT_EMBEDDINGS_TABLE,
        UNIT_EMBEDDINGS_HASH_INDEX,
        UNIT_SALIENCE_TABLE,
        SUMMARIES_TABLE,
        SUMMARIES_TIER_SCOPE_INDEX,
        SOUL_RECORDS_TABLE,
    ],
    // simulation (DISPOSITION_TABLE_DDL)
    &[EVENT_DISPOSITIONS_TABLE],
    // chapters (CHAPTERS_TABLE_DDL)
    &[CHAPTERS_TABLE],
    // campaign baseline (BASELINE_TABLE_DDL - outside the store open chain)
    &[BASELINE_TABLE],
];
