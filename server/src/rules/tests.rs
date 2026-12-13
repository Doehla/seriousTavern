//! Co-located tests for the rule repository (task 0006-T5, §3.2/§1.2).
//! Deterministic: unique per-test temp dirs under `std::env::temp_dir()`
//! (cargo test runs tests in parallel threads), removed at end; no
//! wall-clock assertions, no network.

use std::path::PathBuf;

use crate::ids::{DanglingEntry, EntityId, IdError, RefStatus};
use crate::store::Store;
use crate::tombstone;
use doltlite::Value;

use super::error::RulesError;
use super::{
    Provenance, RuleKind, create_entry, create_module, dangling_report, get_entry, get_module,
    list_entries_by_kind, list_entries_by_module,
};

// --- fixture ----------------------------------------------------------------

/// Temp-store fixture: deterministic unique dir per test name (parallel
/// safe), removed on drop even when a test panics.
struct Fixture {
    dir: PathBuf,
    store: Store,
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        let dir = std::env::temp_dir().join(format!("st-rules-{name}"));
        let _ = std::fs::remove_dir_all(&dir); // stale from a failed run
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("store.doltlite");
        let store = Store::create(&path).expect("create store");
        Fixture { dir, store }
    }

    fn id(&self, raw: &str) -> EntityId {
        EntityId::parse(raw).expect("valid test id")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Seed one entry directly via SQL (bypasses the apply-time gate) so
/// historical rows can dangle — the load-time report's subject.
fn seed_entry(store: &Store, entry_id: &EntityId, module_id: &EntityId, refs: &[&EntityId]) {
    let refs_json =
        serde_json::json!(refs.iter().map(|id| id.as_str()).collect::<Vec<_>>()).to_string();
    let kind = RuleKind::parse(entry_id.kind()).expect("seeded entry kinds are rule kinds");
    store
        .query(
            "INSERT INTO rule_entries \
             (entry_id, module_id, kind, refs, body, provenance, created_at) \
             VALUES (?, ?, ?, ?, '{}', 'baseline', '0')",
            &[
                Value::Text(entry_id.as_str().to_string()),
                Value::Text(module_id.as_str().to_string()),
                Value::Text(kind.as_str().to_string()),
                Value::Text(refs_json),
            ],
        )
        .expect("seed entry");
}

// --- 1. module + entry CRUD round-trip --------------------------------------

#[test]
fn module_and_entry_round_trip() {
    let fx = Fixture::new("round-trip");
    let store = &fx.store;
    let module_id = fx.id("rule.module.combat");
    let entry_id = fx.id("rule.check.attack-roll");
    let body = serde_json::json!({
        "nested": { "list": [1, 2, 3], "unicode": "ünïcödé ✓" },
        "flag": true,
    });
    create_module(store, &module_id, "Combat", &body, Provenance::Baseline).expect("module");
    create_entry(
        store,
        &entry_id,
        &module_id,
        &body,
        &[],
        Provenance::Campaign,
    )
    .expect("entry");

    let module = get_module(store, &module_id)
        .expect("get")
        .expect("module present");
    assert_eq!(module.module_id, module_id);
    assert_eq!(module.label, "Combat");
    assert_eq!(module.body, body); // value-level byte-exact round-trip
    assert_eq!(module.provenance, Provenance::Baseline);

    let entry = get_entry(store, &entry_id)
        .expect("get")
        .expect("entry present");
    assert_eq!(entry.entry_id, entry_id);
    assert_eq!(entry.module_id, module_id);
    assert_eq!(entry.kind, RuleKind::Check);
    assert!(entry.refs.is_empty());
    assert_eq!(entry.body, body);
    assert_eq!(entry.provenance, Provenance::Campaign);
}

/// Durability half of the round-trip: data survives close + reopen.
#[test]
fn data_survives_close_and_reopen() {
    let dir = std::env::temp_dir().join("st-rules-reopen");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let path = dir.join("store.doltlite");
    let module_id = EntityId::parse("rule.module.combat").expect("id");
    let body = serde_json::json!({ "unicode": "ünïcödé ✓" });
    {
        let store = Store::create(&path).expect("create");
        create_module(&store, &module_id, "Combat", &body, Provenance::Baseline).expect("module");
    } // store closed here
    let store = Store::open(&path).expect("reopen");
    let module = get_module(&store, &module_id)
        .expect("get")
        .expect("present");
    assert_eq!(module.body, body);
    assert_eq!(module.provenance, Provenance::Baseline);
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

// --- 2. grouping by the reference field (§3.2) -------------------------------

#[test]
fn entries_group_by_module_reference_field() {
    let fx = Fixture::new("grouping");
    let store = &fx.store;
    let combat = fx.id("rule.module.combat");
    let exploration = fx.id("rule.module.exploration");
    create_module(
        store,
        &combat,
        "Combat",
        &serde_json::json!({}),
        Provenance::Baseline,
    )
    .expect("module");
    create_module(
        store,
        &exploration,
        "Exploration",
        &serde_json::json!({}),
        Provenance::Baseline,
    )
    .expect("module");
    // inserted out of order: grouping/ordering must come from the
    // referencing field + ORDER BY entry_id, never insertion order
    create_entry(
        store,
        &fx.id("rule.check.zed"),
        &combat,
        &serde_json::json!({}),
        &[],
        Provenance::Campaign,
    )
    .expect("entry");
    create_entry(
        store,
        &fx.id("rule.check.abc"),
        &combat,
        &serde_json::json!({}),
        &[],
        Provenance::Campaign,
    )
    .expect("entry");
    create_entry(
        store,
        &fx.id("rule.tracker.lantern"),
        &exploration,
        &serde_json::json!({}),
        &[],
        Provenance::Campaign,
    )
    .expect("entry");

    let combat_entries = list_entries_by_module(store, &combat).expect("list");
    let ids: Vec<EntityId> = combat_entries.iter().map(|e| e.entry_id.clone()).collect();
    assert_eq!(ids, vec![fx.id("rule.check.abc"), fx.id("rule.check.zed")]);
    let exploration_entries = list_entries_by_module(store, &exploration).expect("list");
    assert_eq!(exploration_entries.len(), 1);
    assert_eq!(
        exploration_entries[0].entry_id,
        fx.id("rule.tracker.lantern")
    );
}

// --- 3. kind derivation + kind separation (§3.2) ------------------------------

#[test]
fn kind_derived_from_id_segment_and_kinds_separate() {
    let fx = Fixture::new("kinds");
    let store = &fx.store;
    let module = fx.id("rule.module.core");
    create_module(
        store,
        &module,
        "Core",
        &serde_json::json!({}),
        Provenance::Baseline,
    )
    .expect("module");
    for raw in [
        "rule.check.roll",
        "rule.tracker.hp",
        "rule.procedure.initiative",
    ] {
        create_entry(
            store,
            &fx.id(raw),
            &module,
            &serde_json::json!({}),
            &[],
            Provenance::Baseline,
        )
        .expect("entry");
    }

    // the kind column is derived from the id segment: each listing
    // returns exactly its own kind, ascending by entry_id
    let checks = list_entries_by_kind(store, RuleKind::Check).expect("list");
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].entry_id, fx.id("rule.check.roll"));
    let trackers = list_entries_by_kind(store, RuleKind::Tracker).expect("list");
    assert_eq!(trackers.len(), 1);
    assert_eq!(trackers[0].entry_id, fx.id("rule.tracker.hp"));
    let procedures = list_entries_by_kind(store, RuleKind::Procedure).expect("list");
    assert_eq!(procedures.len(), 1);
    assert_eq!(procedures[0].entry_id, fx.id("rule.procedure.initiative"));

    // mismatch: an entry id whose kind segment is not a rule kind
    let err = create_entry(
        store,
        &fx.id("rule.module.nope"),
        &module,
        &serde_json::json!({}),
        &[],
        Provenance::Baseline,
    )
    .expect_err("kind mismatch must be refused");
    assert!(matches!(
        err,
        RulesError::BadKind { ref raw } if raw == "rule.module.nope"
    ));
}

// --- 4. campaign-extension provenance (§3.2) ----------------------------------

#[test]
fn provenance_baseline_vs_campaign_recorded_and_queryable() {
    let fx = Fixture::new("provenance");
    let store = &fx.store;
    let module = fx.id("rule.module.ext");
    create_module(
        store,
        &module,
        "Ext",
        &serde_json::json!({}),
        Provenance::Baseline,
    )
    .expect("module");
    create_entry(
        store,
        &fx.id("rule.check.campaign-only"),
        &module,
        &serde_json::json!({}),
        &[],
        Provenance::Campaign,
    )
    .expect("entry");

    // the two remain distinguishable, both stored and parsed
    let entry = get_entry(store, &fx.id("rule.check.campaign-only"))
        .expect("get")
        .expect("present");
    assert_eq!(entry.provenance, Provenance::Campaign);
    assert_eq!(entry.provenance.as_str(), "campaign");
    let module_row = get_module(store, &module).expect("get").expect("present");
    assert_eq!(module_row.provenance, Provenance::Baseline);
    assert_eq!(
        Provenance::parse(entry.provenance.as_str()),
        Some(Provenance::Campaign)
    );

    // bad provenance => named error carrying the raw string
    store
        .query(
            "INSERT INTO rule_entries \
             (entry_id, module_id, kind, refs, body, provenance, created_at) \
             VALUES ('rule.check.bad', ?, 'check', '[]', '{}', 'bogus', '0')",
            &[Value::Text(module.as_str().to_string())],
        )
        .expect("seed bad-provenance row");
    let err = get_entry(store, &fx.id("rule.check.bad")).expect_err("bad provenance");
    assert!(matches!(
        err,
        RulesError::BadProvenance { ref raw } if raw == "bogus"
    ));
}

// --- 5. apply-time dangling gate (§1.2) ----------------------------------------

#[test]
fn apply_time_gate_names_every_missing_id_sorted() {
    let fx = Fixture::new("apply-gate");
    let store = &fx.store;
    let module = fx.id("rule.module.core");
    create_module(
        store,
        &module,
        "Core",
        &serde_json::json!({}),
        Provenance::Baseline,
    )
    .expect("module");
    let existing = fx.id("rule.check.anchor");
    create_entry(
        store,
        &existing,
        &module,
        &serde_json::json!({}),
        &[],
        Provenance::Baseline,
    )
    .expect("entry");
    let missing_a = fx.id("rule.check.missing-a");
    let missing_b = fx.id("rule.tracker.missing-b");

    // >=2 missing refs (plus one live id and a duplicate) => Err naming
    // ALL missing ids, sorted and deduped; nothing inserted
    let err = create_entry(
        store,
        &fx.id("rule.procedure.new"),
        &module,
        &serde_json::json!({}),
        &[
            missing_b.clone(),
            missing_a.clone(),
            missing_a.clone(),
            existing.clone(),
        ],
        Provenance::Campaign,
    )
    .expect_err("dangling refs must be refused");
    match err {
        RulesError::Id(IdError::UnresolvedRefs { missing }) => {
            assert_eq!(missing, vec![missing_a, missing_b]);
        }
        other => panic!("expected UnresolvedRefs, got {other:?}"),
    }
    assert!(
        get_entry(store, &fx.id("rule.procedure.new"))
            .expect("get")
            .is_none()
    );

    // every ref existing => Ok
    create_entry(
        store,
        &fx.id("rule.check.ok"),
        &module,
        &serde_json::json!({}),
        std::slice::from_ref(&existing),
        Provenance::Campaign,
    )
    .expect("existing refs resolve");
    assert!(
        get_entry(store, &fx.id("rule.check.ok"))
            .expect("get")
            .is_some()
    );
}

// --- 6. load-time two-pass dangling report (§1.2) -------------------------------

#[test]
fn load_time_report_is_one_pass_sorted_deduped_and_never_fatal() {
    let fx = Fixture::new("load-report");
    let store = &fx.store;
    let module = fx.id("rule.module.core");
    create_module(
        store,
        &module,
        "Core",
        &serde_json::json!({}),
        Provenance::Baseline,
    )
    .expect("module");
    let anchor = fx.id("rule.check.anchor");
    create_entry(
        store,
        &anchor,
        &module,
        &serde_json::json!({}),
        &[],
        Provenance::Baseline,
    )
    .expect("entry");

    // retired id: tombstoned, so the report must call it Retired, not Missing
    let retired = fx.id("rule.tracker.old-hp");
    tombstone::add(store, &retired, "replaced by rule.tracker.hp").expect("tombstone");

    // historical rows seeded directly (bypassing the apply-time gate) so
    // their refs dangle: one resolved, one retired, two missing — and
    // missing-a repeats across rows to prove dedup
    let missing_a = fx.id("rule.check.missing-a");
    let missing_z = fx.id("rule.check.missing-z");
    seed_entry(
        store,
        &fx.id("rule.procedure.legacy-one"),
        &module,
        &[&missing_a, &anchor, &retired],
    );
    seed_entry(
        store,
        &fx.id("rule.procedure.legacy-two"),
        &module,
        &[&missing_a, &missing_z, &missing_a],
    );

    let report = dangling_report(store).expect("report is never fatal");
    // exactly the unresolved ids: Retired first (RefStatus ordering),
    // then Missing, each ascending by id; duplicates collapsed
    assert_eq!(
        report.entries,
        vec![
            DanglingEntry {
                id: retired.clone(),
                status: RefStatus::Retired,
            },
            DanglingEntry {
                id: missing_a.clone(),
                status: RefStatus::Missing,
            },
            DanglingEntry {
                id: missing_z.clone(),
                status: RefStatus::Missing,
            },
        ]
    );
    // deterministic GM-facing rendering names every unresolved id
    assert_eq!(
        report.render(),
        format!(
            "- {}: retired\n- {}: missing\n- {}: missing\n",
            retired, missing_a, missing_z
        )
    );

    // non-fatal: rule data stays readable alongside the report
    assert!(get_entry(store, &anchor).expect("get").is_some());
    assert_eq!(
        list_entries_by_module(store, &module).expect("list").len(),
        3
    );
}

// --- 6b. dangling module_id is reported too (review MINOR-1) -------------------

#[test]
fn dangling_module_id_is_reported_like_any_other_ref() {
    let fx = Fixture::new("dangling-module-ref");
    let store = &fx.store;
    let module = fx.id("rule.module.core");
    create_module(
        store,
        &module,
        "Core",
        &serde_json::json!({}),
        Provenance::Baseline,
    )
    .expect("module");
    let anchor = fx.id("rule.check.anchor");
    create_entry(
        store,
        &anchor,
        &module,
        &serde_json::json!({}),
        &[],
        Provenance::Baseline,
    )
    .expect("entry");

    // an entry whose module row is gone (FK enforcement is off, so a
    // direct delete leaves the reference dangling): the module_id must
    // surface in the load report, matching the apply-time gate's ref set
    let ghost = fx.id("rule.module.ghost");
    seed_entry(store, &fx.id("rule.procedure.orphan"), &ghost, &[]);

    let report = dangling_report(store).expect("report is never fatal");
    assert_eq!(
        report.entries,
        vec![DanglingEntry {
            id: ghost,
            status: RefStatus::Missing,
        }]
    );
}

// --- 7. malformed stored ids name the raw string (§1.2) -------------------------

#[test]
fn malformed_stored_ids_are_named_not_silent() {
    // malformed module id: the load pass parses stored ids, so a corrupt
    // row surfaces as a named error carrying the raw string verbatim
    let fx = Fixture::new("malformed-module");
    fx.store
        .query(
            "INSERT INTO rule_modules \
             (module_id, label, body, provenance, created_at) \
             VALUES ('bad module id', 'Core', '{}', 'baseline', '0')",
            &[],
        )
        .expect("seed malformed module");
    let err = dangling_report(&fx.store).expect_err("malformed module id must be named");
    assert!(matches!(
        err,
        RulesError::MalformedId { ref raw } if raw == "bad module id"
    ));

    // malformed entry id: same contract, entry side
    let fx = Fixture::new("malformed-entry");
    let module = fx.id("rule.module.core");
    create_module(
        &fx.store,
        &module,
        "Core",
        &serde_json::json!({}),
        Provenance::Baseline,
    )
    .expect("module");
    fx.store
        .query(
            "INSERT INTO rule_entries \
             (entry_id, module_id, kind, refs, body, provenance, created_at) \
             VALUES ('rule.check.bad id', 'rule.module.core', 'check', '[]', '{}', 'baseline', '0')",
            &[],
        )
        .expect("seed malformed entry");
    let err = dangling_report(&fx.store).expect_err("malformed entry id must be named");
    assert!(matches!(
        err,
        RulesError::MalformedId { ref raw } if raw == "rule.check.bad id"
    ));
}

// --- 8. duplicate ids are named (§3.2) ------------------------------------------

#[test]
fn duplicate_module_and_entry_ids_are_named() {
    let fx = Fixture::new("duplicates");
    let store = &fx.store;
    let module = fx.id("rule.module.core");
    create_module(
        store,
        &module,
        "Core",
        &serde_json::json!({}),
        Provenance::Baseline,
    )
    .expect("module");
    let err = create_module(
        store,
        &module,
        "Core again",
        &serde_json::json!({}),
        Provenance::Campaign,
    )
    .expect_err("duplicate module id must be refused");
    assert!(matches!(
        err,
        RulesError::DuplicateModule { ref module_id } if module_id == "rule.module.core"
    ));

    let entry = fx.id("rule.check.twice");
    create_entry(
        store,
        &entry,
        &module,
        &serde_json::json!({}),
        &[],
        Provenance::Baseline,
    )
    .expect("first entry");
    let err = create_entry(
        store,
        &entry,
        &module,
        &serde_json::json!({}),
        &[],
        Provenance::Campaign,
    )
    .expect_err("duplicate entry id must be refused");
    assert!(matches!(
        err,
        RulesError::DuplicateEntry { ref entry_id } if entry_id == "rule.check.twice"
    ));
    // nothing second was inserted
    assert_eq!(
        list_entries_by_module(store, &module).expect("list").len(),
        1
    );
}
