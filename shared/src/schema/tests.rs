//! 0015-T0c structural pins (design §4.2.1): the shared schema module is
//! the single source for every schema statement — these tests pin the
//! primitive inventory (46 = 33 tables + 13 indexes, enumerated), the
//! idempotency invariant every statement carries, the group/batch
//! assembly (no drift from the primitives), and the canonical-order
//! render (`FULL_DDL` == `APPLICATION_ORDER` batch-wrapped). The actual
//! stores are pinned against this set by the writer-side drift test
//! (`server/tests/schema_fidelity.rs`) and the reader-side drift test
//! (`mcp/common/tests/schema_fidelity.rs`).

use super::*;

/// The 46 primitive consts in canonical application order (the
/// `APPLICATION_ORDER` flattening). Adding, removing, or renaming a
/// primitive must update this list AND the name pins below — deliberate:
/// the enumeration IS the pin.
const ALL_PRIMITIVES: &[&str] = &[
    MANIFEST_TABLE,
    CHRONICLE_TABLE,
    TOMBSTONE_TABLE,
    SAVE_REFS_TABLE,
    CHRONICLE_DAY_SCOPE_TYPE_INDEX,
    SCOPE_KINDS_TABLE,
    SCOPE_INSTANCES_TABLE,
    SCOPE_INSTANCES_KIND_INDEX,
    SCOPE_INSTANCES_PARENT_INDEX,
    LORE_KINDS_TABLE,
    LORE_RECORDS_TABLE,
    LORE_RECORDS_TIER_INDEX,
    LORE_RECORDS_SCOPE_INDEX,
    RULE_MODULES_TABLE,
    RULE_ENTRIES_TABLE,
    RULE_ENTRIES_MODULE_INDEX,
    RULE_ENTRIES_KIND_INDEX,
    EVENTS_TABLE,
    EVENTS_SCHEDULED_DATE_INDEX,
    CAL_DECLARATIONS_TABLE,
    CALENDAR_STATE_TABLE,
    CALENDAR_ENTRIES_TABLE,
    CHARACTERS_TABLE,
    EDGES_TABLE,
    EDGE_EVOLUTION_TABLE,
    IDX_EDGES_FROM_INDEX,
    IDX_EDGES_TO_INDEX,
    IDX_EDGES_SCOPE_INDEX,
    ORGS_TABLE,
    ITEM_CATALOG_TABLE,
    ITEM_OWNED_TABLE,
    ARCS_TABLE,
    THREADS_TABLE,
    BELIEFS_TABLE,
    BELIEF_EVIDENCE_TABLE,
    REP_TABLE,
    PROMPT_CONFIGS_TABLE,
    UNIT_EMBEDDINGS_TABLE,
    UNIT_EMBEDDINGS_HASH_INDEX,
    UNIT_SALIENCE_TABLE,
    SUMMARIES_TABLE,
    SUMMARIES_TIER_SCOPE_INDEX,
    SOUL_RECORDS_TABLE,
    EVENT_DISPOSITIONS_TABLE,
    CHAPTERS_TABLE,
    BASELINE_TABLE,
];

/// The 33 table names the schema declares (enumerated pin).
const TABLE_NAMES: &[&str] = &[
    "arcs",
    "baseline",
    "belief_evidence",
    "beliefs",
    "cal_declarations",
    "calendar_entries",
    "calendar_state",
    "chapters",
    "characters",
    "chronicle",
    "edge_evolution",
    "edges",
    "event_dispositions",
    "events",
    "item_catalog",
    "item_owned",
    "lore_kinds",
    "lore_records",
    "manifest",
    "orgs",
    "prompt_configs",
    "rep",
    "rule_entries",
    "rule_modules",
    "save_refs",
    "scope_instances",
    "scope_kinds",
    "soul_records",
    "summaries",
    "threads",
    "tombstone",
    "unit_embeddings",
    "unit_salience",
];

/// The 13 index names the schema declares (enumerated pin).
const INDEX_NAMES: &[&str] = &[
    "chronicle_day_scope_type",
    "events_scheduled_date",
    "idx_edges_from",
    "idx_edges_scope",
    "idx_edges_to",
    "lore_records_scope",
    "lore_records_tier",
    "rule_entries_kind",
    "rule_entries_module",
    "scope_instances_kind",
    "scope_instances_parent",
    "summaries_tier_scope",
    "unit_embeddings_hash",
];

/// ddl.rs source, for the const-count pin: any new const (primitive,
/// group, or batch) must be consciously accounted for — the count moves
/// and this file fails until the inventory is updated deliberately.
const DDL_SOURCE: &str = include_str!("ddl.rs");

/// The 46 primitives' (kind, object-name) pairs; `None` when a statement
/// violates the idempotency invariant (must start with
/// `CREATE TABLE IF NOT EXISTS ` / `CREATE INDEX IF NOT EXISTS `).
fn kind_and_name(stmt: &str) -> Option<(&'static str, String)> {
    let stmt = stmt.trim();
    if let Some(rest) = stmt.strip_prefix("CREATE TABLE IF NOT EXISTS ") {
        return Some((
            "table",
            rest.split_whitespace()
                .next()
                .expect("object name")
                .to_string(),
        ));
    }
    if let Some(rest) = stmt.strip_prefix("CREATE INDEX IF NOT EXISTS ") {
        return Some((
            "index",
            rest.split_whitespace()
                .next()
                .expect("object name")
                .to_string(),
        ));
    }
    None
}

/// Split a batch string (`"\n" + stmt + ";\n"` repetition) into its
/// statements.
fn batch_stmts(ddl: &str) -> Vec<String> {
    ddl.split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

#[test]
fn primitive_inventory_is_pinned() {
    assert_eq!(ALL_PRIMITIVES.len(), 46, "primitive count");
    assert_eq!(TABLE_NAMES.len(), 33, "table name pin count");
    assert_eq!(INDEX_NAMES.len(), 13, "index name pin count");
    // The enumerated name pins carry no duplicates themselves.
    let mut tn = TABLE_NAMES.to_vec();
    tn.sort_unstable();
    assert!(tn.windows(2).all(|w| w[0] != w[1]), "TABLE_NAMES dup");
    let mut inn = INDEX_NAMES.to_vec();
    inn.sort_unstable();
    assert!(inn.windows(2).all(|w| w[0] != w[1]), "INDEX_NAMES dup");

    let mut tables: Vec<String> = vec![];
    let mut indexes: Vec<String> = vec![];
    let mut texts: Vec<&str> = vec![];
    for stmt in ALL_PRIMITIVES {
        match kind_and_name(stmt) {
            Some(("table", name)) => tables.push(name),
            Some(("index", name)) => indexes.push(name),
            _ => panic!("statement violates the idempotency invariant: {stmt}"),
        }
        texts.push(stmt);
    }
    assert_eq!(
        sorted(tables),
        sorted(TABLE_NAMES.iter().map(|s| s.to_string()).collect())
    );
    assert_eq!(
        sorted(indexes),
        sorted(INDEX_NAMES.iter().map(|s| s.to_string()).collect())
    );

    // No duplicate statement text: the chronicle convergence index is ONE
    // primitive (regression pin against re-introducing the duplication).
    texts.sort_unstable();
    assert!(
        texts.windows(2).all(|w| w[0] != w[1]),
        "duplicate primitive statement text"
    );
    let chronicle = texts
        .iter()
        .filter(|s| **s == CHRONICLE_DAY_SCOPE_TYPE_INDEX)
        .count();
    assert_eq!(
        chronicle, 1,
        "chronicle_day_scope_type must appear exactly once"
    );
}

#[test]
fn ddl_source_const_count_is_pinned() {
    // 46 primitives + 21 group consts + FULL_DDL + APPLICATION_ORDER +
    // CHRONICLE_COLUMNS (the single-source column list, 0016-T3).
    let count = DDL_SOURCE.matches("pub const ").count();
    assert_eq!(
        count, 70,
        "ddl.rs `pub const` count changed — account for the new const in the inventory pins"
    );
}

#[test]
fn group_consts_are_assembled_from_primitives() {
    // Batch consts: byte-exact reconstruction from the primitives
    // (`"\n" + stmt + ";\n"` repetition — the pre-T0c server bytes).
    assert_eq!(
        BOOTSTRAP_DDL,
        format!(
            "\n{};\n{};\n{};\n{};\n{};\n",
            MANIFEST_TABLE,
            CHRONICLE_TABLE,
            TOMBSTONE_TABLE,
            SAVE_REFS_TABLE,
            CHRONICLE_DAY_SCOPE_TYPE_INDEX
        )
    );
    assert_eq!(
        SCOPE_TABLE_DDL,
        format!(
            "\n{};\n{};\n{};\n{};\n",
            SCOPE_KINDS_TABLE,
            SCOPE_INSTANCES_TABLE,
            SCOPE_INSTANCES_KIND_INDEX,
            SCOPE_INSTANCES_PARENT_INDEX
        )
    );
    assert_eq!(
        LORE_TABLE_DDL,
        format!(
            "\n{};\n{};\n{};\n{};\n",
            LORE_KINDS_TABLE, LORE_RECORDS_TABLE, LORE_RECORDS_TIER_INDEX, LORE_RECORDS_SCOPE_INDEX
        )
    );

    // Bare consts: byte-identical single statements.
    assert_eq!(CHRONICLE_INDEX_DDL, CHRONICLE_DAY_SCOPE_TYPE_INDEX);
    assert_eq!(BASELINE_TABLE_DDL, BASELINE_TABLE);

    // Array consts + parsed batch consts: every statement must BE a
    // primitive (identical text) — the assembly cannot drift.
    let mut all: Vec<String> = vec![];
    for (name, stmts) in [
        ("BOOTSTRAP_DDL", batch_stmts(BOOTSTRAP_DDL)),
        ("CHRONICLE_INDEX_DDL", vec![CHRONICLE_INDEX_DDL.to_string()]),
        ("SCOPE_TABLE_DDL", batch_stmts(SCOPE_TABLE_DDL)),
        ("LORE_TABLE_DDL", batch_stmts(LORE_TABLE_DDL)),
        (
            "RULE_TABLE_DDL",
            RULE_TABLE_DDL.iter().map(|s| s.to_string()).collect(),
        ),
        (
            "EVENT_TABLE_DDL",
            EVENT_TABLE_DDL.iter().map(|s| s.to_string()).collect(),
        ),
        (
            "CAL_TABLE_DDL",
            CAL_TABLE_DDL.iter().map(|s| s.to_string()).collect(),
        ),
        (
            "CHARACTER_TABLE_DDL",
            CHARACTER_TABLE_DDL.iter().map(|s| s.to_string()).collect(),
        ),
        (
            "EDGE_TABLE_DDL",
            EDGE_TABLE_DDL.iter().map(|s| s.to_string()).collect(),
        ),
        (
            "ORG_TABLE_DDL",
            ORG_TABLE_DDL.iter().map(|s| s.to_string()).collect(),
        ),
        (
            "ITEM_TABLE_DDL",
            ITEM_TABLE_DDL.iter().map(|s| s.to_string()).collect(),
        ),
        (
            "ARC_TABLE_DDL",
            ARC_TABLE_DDL.iter().map(|s| s.to_string()).collect(),
        ),
        (
            "THREADS_TABLE_DDL",
            THREADS_TABLE_DDL.iter().map(|s| s.to_string()).collect(),
        ),
        (
            "BELIEFS_TABLE_DDL",
            BELIEFS_TABLE_DDL.iter().map(|s| s.to_string()).collect(),
        ),
        (
            "BELIEF_EVIDENCE_TABLE_DDL",
            BELIEF_EVIDENCE_TABLE_DDL
                .iter()
                .map(|s| s.to_string())
                .collect(),
        ),
        (
            "REP_TABLE_DDL",
            REP_TABLE_DDL.iter().map(|s| s.to_string()).collect(),
        ),
        (
            "PROMPT_CONFIGS_TABLE_DDL",
            PROMPT_CONFIGS_TABLE_DDL
                .iter()
                .map(|s| s.to_string())
                .collect(),
        ),
        (
            "MEMORY_TABLE_DDL",
            MEMORY_TABLE_DDL.iter().map(|s| s.to_string()).collect(),
        ),
        (
            "DISPOSITION_TABLE_DDL",
            DISPOSITION_TABLE_DDL
                .iter()
                .map(|s| s.to_string())
                .collect(),
        ),
        (
            "CHAPTERS_TABLE_DDL",
            CHAPTERS_TABLE_DDL.iter().map(|s| s.to_string()).collect(),
        ),
        ("BASELINE_TABLE_DDL", vec![BASELINE_TABLE_DDL.to_string()]),
    ] {
        for s in &stmts {
            assert!(
                ALL_PRIMITIVES.contains(&s.as_str()),
                "{name}: statement is not a primitive (identical text): {s}"
            );
            all.push(s.clone());
        }
    }

    // 47 group statements = 46 unique + the chronicle index's intentional
    // convergence double-use (bootstrap batch + CHRONICLE_INDEX_DDL).
    assert_eq!(all.len(), 47, "group statement total");
    let mut counts: std::collections::BTreeMap<String, usize> = Default::default();
    for s in &all {
        let (_, name) = kind_and_name(s).expect("group statement violates invariant");
        *counts.entry(name).or_insert(0) += 1;
    }
    assert_eq!(counts.len(), 46, "group object count");
    for (name, c) in &counts {
        let expected = if name == "chronicle_day_scope_type" {
            2
        } else {
            1
        };
        assert_eq!(*c, expected, "object {name}");
    }
}

#[test]
fn application_order_and_full_ddl_are_pinned() {
    // The canonical order flattens to exactly the 46 primitives, each once.
    let mut flat: Vec<&str> = Vec::new();
    for group in APPLICATION_ORDER {
        // group: &[&str]; .iter().copied() yields the &str statements.
        flat.extend(group.iter().copied());
    }
    assert_eq!(flat.len(), 46, "APPLICATION_ORDER flattening count");
    for s in &flat {
        assert!(
            ALL_PRIMITIVES.contains(s),
            "APPLICATION_ORDER references a non-primitive: {s}"
        );
    }
    let mut f = flat.clone();
    f.sort_unstable();
    assert!(
        f.windows(2).all(|w| w[0] != w[1]),
        "APPLICATION_ORDER duplicate"
    );

    // FULL_DDL renders the canonical order byte-exactly: `\n` + stmt +
    // `;\n` per statement (the shape mcp/common support seeds through).
    let mut rendered = String::from("\n");
    for s in &flat {
        rendered.push_str(s);
        rendered.push_str(";\n");
    }
    assert_eq!(FULL_DDL, rendered, "FULL_DDL must render APPLICATION_ORDER");
    assert_eq!(
        sorted(batch_stmts(FULL_DDL)),
        sorted(flat.iter().map(|s| s.to_string()).collect::<Vec<_>>()),
        "FULL_DDL parses back to the canonical order"
    );
}
