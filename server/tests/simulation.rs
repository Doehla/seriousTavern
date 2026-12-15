//! 0010-T1 simulation foundation suite (design brief §6): the
//! `sim_tick_d<day>` pass-id scheme, the per-day checkpoint slug
//! wrapper, resolution through the EXISTING store API (replay
//! idempotence), and the three derived protected categories with
//! their explicit negative boundaries. Deterministic: fixed days, no
//! wall clock, no network (compaction.rs:14-15 precedent).

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use doltlite::Value;
use serious_tavern::ids::{BUILTIN_DOMAINS, EntityId};
use serious_tavern::pipeline;
use serious_tavern::simulation::{
    SimulationError, checkpoint_ref_for_pass, day_checkpoint_ref, parse_tick_pass_id,
    protected_canon_anchors, protected_event_ids, protected_pc_owned, tick_pass_id,
};
use serious_tavern::store::Store;
use serious_tavern::store::refs::{RefKind, RefName};

/// Test-scoped temp store file: unique per test (pid + counter + label),
/// removed on drop. Hand-rolled — no tempfile dep (minimal-deps rule);
/// copied from tests/chronicle.rs:19-51 with the `st-sim-` prefix.
struct TempStore {
    path: PathBuf,
}

impl TempStore {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-sim-{}-{}-{}.doltlite",
            std::process::id(),
            label,
            n
        ));
        TempStore { path }
    }

    fn create(&self) -> Store {
        Store::create(&self.path).expect("Store::create")
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

// --- fixtures ----------------------------------------------------------------

fn id(raw: &str) -> EntityId {
    EntityId::parse(raw).expect("valid fixture id")
}
// Seed helpers: raw INSERTs through the store's SQL channel (the
// tests/events.rs:313 seed pattern — gates bypassed on purpose; the
// resolver reads columns, not DAL invariants, and no FKs apply).

fn seed_event(
    store: &Store,
    event_id: &str,
    scheduled: i64,
    player_agreed: i64,
    undecided: i64,
    world_event: i64,
) {
    store
        .query(
            "INSERT INTO events (event_id, scope_anchor, scheduled_date, player_agreed, \
             undecided, world_event, visibility, prereqs, resource_reqs) \
             VALUES (?, ?, ?, ?, ?, ?, 'player', '[]', '[]')",
            &[
                Value::Text(event_id.to_string()),
                Value::Text("scope.region.test".to_string()),
                Value::Integer(scheduled),
                Value::Integer(player_agreed),
                Value::Integer(undecided),
                Value::Integer(world_event),
            ],
        )
        .expect("seed event row");
}

fn seed_item_owned(store: &Store, owned_id: &str, owner: &str) {
    store
        .query(
            "INSERT INTO item_owned (owned_id, catalog_ref, qty, owner_id, scope_ref) \
             VALUES (?, ?, 1, ?, NULL)",
            &[
                Value::Text(owned_id.to_string()),
                Value::Text("item.catalog.fixture".to_string()),
                Value::Text(owner.to_string()),
            ],
        )
        .expect("seed item_owned row");
}

fn seed_belief(store: &Store, belief_id: &str, holder: &str) {
    store
        .query(
            "INSERT INTO beliefs (belief_id, subject, holder, stance, scope_anchor, visibility) \
             VALUES (?, ?, ?, 'holds', NULL, 'player')",
            &[
                Value::Text(belief_id.to_string()),
                Value::Text("pred.check.fixture".to_string()),
                Value::Text(holder.to_string()),
            ],
        )
        .expect("seed belief row");
}

fn seed_rep(store: &Store, rep_id: &str, holder: &str) {
    store
        .query(
            "INSERT INTO rep (rep_id, holder, faction, visibility) VALUES (?, ?, ?, 'player')",
            &[
                Value::Text(rep_id.to_string()),
                Value::Text(holder.to_string()),
                Value::Text("org.facade.fixture".to_string()),
            ],
        )
        .expect("seed rep row");
}

fn seed_edge(store: &Store, edge_id: &str, from: &str, to: &str) {
    store
        .query(
            "INSERT INTO edges (id, label, from_id, to_id, directed, kind, strength, \
             visibility, scope_ref, belief_ref, believed_by) \
             VALUES (?, ?, ?, ?, 1, 'ally', NULL, 'player', NULL, NULL, '[]')",
            &[
                Value::Text(edge_id.to_string()),
                Value::Text("fixture edge".to_string()),
                Value::Text(from.to_string()),
                Value::Text(to.to_string()),
            ],
        )
        .expect("seed edge row");
}

fn seed_char_row(store: &Store, char_id: &str, provenance: &str) {
    store
        .query(
            "INSERT INTO characters (id, label, kind, provenance, body, stats) \
             VALUES (?, ?, 'npc', ?, '{}', '{}')",
            &[
                Value::Text(char_id.to_string()),
                Value::Text("Fixture".to_string()),
                Value::Text(provenance.to_string()),
            ],
        )
        .expect("seed character row");
}

fn seed_catalog_row(store: &Store, catalog_id: &str, provenance: &str) {
    store
        .query(
            "INSERT INTO item_catalog (catalog_id, name, provenance) VALUES (?, ?, ?)",
            &[
                Value::Text(catalog_id.to_string()),
                Value::Text("Fixture".to_string()),
                Value::Text(provenance.to_string()),
            ],
        )
        .expect("seed item_catalog row");
}

fn seed_org_row(store: &Store, org_id: &str, provenance: &str) {
    store
        .query(
            "INSERT INTO orgs (org_id, kind, label, provenance, visibility, cohesion_level) \
             VALUES (?, 'faction', 'Fixture', ?, 'player', 'stable')",
            &[
                Value::Text(org_id.to_string()),
                Value::Text(provenance.to_string()),
            ],
        )
        .expect("seed org row");
}

fn seed_rule_module(store: &Store, module_id: &str, provenance: &str) {
    store
        .query(
            "INSERT INTO rule_modules (module_id, label, provenance, created_at) \
             VALUES (?, 'Fixture', ?, '2026-01-01T00:00:00Z')",
            &[
                Value::Text(module_id.to_string()),
                Value::Text(provenance.to_string()),
            ],
        )
        .expect("seed rule_module row");
}

fn seed_rule_entry(store: &Store, entry_id: &str, module_id: &str, provenance: &str) {
    store
        .query(
            "INSERT INTO rule_entries (entry_id, module_id, kind, provenance, created_at) \
             VALUES (?, ?, 'check', ?, '2026-01-01T00:00:00Z')",
            &[
                Value::Text(entry_id.to_string()),
                Value::Text(module_id.to_string()),
                Value::Text(provenance.to_string()),
            ],
        )
        .expect("seed rule_entry row");
}

// --- test 1: pass-id format (brief §6.1) -------------------------------------

#[test]
fn pass_id_format_is_pinned() {
    assert_eq!(tick_pass_id(12).unwrap(), "sim_tick_d12");
    for day in [0, 1, 9, 365, 1_000_000] {
        let raw = tick_pass_id(day).unwrap();
        // Journal sidecar filename safety: the id must pass the §1.2
        // word-segment grammar (pub mirror, pipeline/mod.rs:74).
        assert!(
            pipeline::valid_pass_id(&raw),
            "{raw} must pass the pass-id grammar"
        );
        // No hyphens, no uppercase — the scheme's pinned shape.
        assert!(!raw.contains('-'), "{raw} must not contain hyphens");
        assert!(
            raw.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
            "{raw} must be lowercase word-segment chars only"
        );
    }
    match tick_pass_id(-1) {
        Err(SimulationError::NegativeDay { day }) => assert_eq!(day, -1),
        other => panic!("expected NegativeDay, got {other:?}"),
    }
}

// --- test 2: determinism + round-trip + bad corpus (brief §6.2) ---------------

#[test]
fn pass_id_round_trip_and_bad_corpus() {
    for day in [0, 1, 9, 12, 365, 1_000_000] {
        let a = tick_pass_id(day).unwrap();
        let b = tick_pass_id(day).unwrap();
        assert_eq!(a, b, "build must be deterministic for day {day}");
        assert_eq!(parse_tick_pass_id(&a).unwrap(), day, "round-trip {a}");
    }
    // Corpus shape: tests/pipeline.rs:430,671 — every refusal names the
    // raw value verbatim in its error.
    for bad in [
        "",
        "Pass A",
        "9abc",
        "sim_tick_",
        "sim_turn_d1",
        "sim_tick_d-1",
        // Canonical-form inverse rules (pass_id.rs:64-68): zero-padded
        // days and i64-overflow suffixes are refused, not normalized.
        "sim_tick_d012",
        "sim_tick_d99999999999999999999",
    ] {
        match parse_tick_pass_id(bad) {
            Err(SimulationError::BadPassId { raw }) => assert_eq!(raw, bad),
            other => panic!("expected BadPassId({bad:?}), got {other:?}"),
        }
    }
}

// --- test 3: slug determinism + grammar round-trip (brief §6.3) ---------------

#[test]
fn checkpoint_slug_determinism_and_grammar() {
    let first = day_checkpoint_ref(12).unwrap();
    let second = day_checkpoint_ref(12).unwrap();
    assert_eq!(first.as_str(), "save.checkpoint.sim-tick-d12");
    assert_eq!(first, second, "two independent builds must be identical");
    // The sanitized slug re-parses through the full §1.2 ref grammar and
    // round-trips unchanged (refs.rs:71-90).
    let parsed = RefName::parse(first.as_str()).expect("slug satisfies the ref grammar");
    assert_eq!(parsed.as_str(), first.as_str());
    // Pure delegation agrees with the day-bound wrapper.
    assert_eq!(checkpoint_ref_for_pass("sim_tick_d12"), first);
    // Negative days refuse through the pass-id binding.
    assert!(matches!(
        day_checkpoint_ref(-1),
        Err(SimulationError::NegativeDay { day: -1 })
    ));
}

// --- test 4: resolution via the existing store API (brief §6.4) ---------------

#[test]
fn checkpoint_resolution_and_replay_idempotence() {
    let tmp = TempStore::new("checkpoint");
    let store = tmp.create();
    // One seeded row so the barrier commits real state.
    seed_event(&store, "event.main.fixture", 0, 0, 0, 0);

    let pass = tick_pass_id(3).unwrap();
    let info = store
        .checkpoint(&pass, "t1 barrier")
        .expect("checkpoint barrier");
    // The barrier's ref IS the day-derived ref (db.rs:342-369).
    assert_eq!(info.ref_name, day_checkpoint_ref(3).unwrap());

    // Replay: ensure_checkpoint resolves first (db.rs:405-423) ⇒ same
    // ref name AND same commit hash — T2 idempotency depends on this.
    let replay = store.ensure_checkpoint(&pass).expect("replayed ensure");
    assert_eq!(replay.name, info.ref_name);
    assert_eq!(replay.commit_hash, info.commit_hash);

    // Registry-authoritative listing contains the ref.
    let refs = store
        .list_refs(Some(RefKind::Checkpoint))
        .expect("list refs");
    assert!(
        refs.iter().any(|h| h.name == info.ref_name),
        "checkpoint ref missing from registry listing"
    );
}

// --- test 5, cat 1: only player_agreed events are protected (brief §6.5) ------

#[test]
fn protected_events_only_player_agreed() {
    let tmp = TempStore::new("cat1");
    let store = tmp.create();
    seed_event(&store, "event.main.agreed", 1, 1, 0, 0); // player_agreed = 1
    seed_event(&store, "event.main.undecided", 2, 0, 1, 0); // open for negotiation
    seed_event(&store, "event.main.world", 3, 0, 0, 1); // world_event confers nothing

    let got = protected_event_ids(&store).expect("resolver");
    assert_eq!(
        got,
        BTreeSet::from([id("event.main.agreed")]),
        "only player_agreed=1 events are protected"
    );
}

// --- test 5, cat 2: only pc-touched state is protected (brief §6.5) -----------

#[test]
fn protected_pc_owned_only_pc_touched() {
    let tmp = TempStore::new("cat2");
    let store = tmp.create();
    let pc = "char.pc.hero";
    let npc = "char.npc.merchant";
    seed_item_owned(&store, "item.owned.pc-sword", pc);
    seed_item_owned(&store, "item.owned.npc-sword", npc);
    seed_belief(&store, "belief.fact.pc-knows", pc);
    seed_belief(&store, "belief.fact.npc-knows", npc);
    seed_rep(&store, "rep.faction.pc-rep", pc);
    seed_rep(&store, "rep.faction.npc-rep", npc);
    seed_edge(&store, "rel.edge.pc-npc", pc, npc); // pc-incident ⇒ protected
    seed_edge(&store, "rel.edge.npc-npc2", npc, "char.npc.guard"); // not pc-incident

    let got = protected_pc_owned(&store, &id(pc)).expect("resolver");
    assert_eq!(got.owned_items, BTreeSet::from([id("item.owned.pc-sword")]));
    assert_eq!(
        got.held_beliefs,
        BTreeSet::from([id("belief.fact.pc-knows")])
    );
    assert_eq!(
        got.held_reputation,
        BTreeSet::from([id("rep.faction.pc-rep")])
    );
    assert_eq!(got.adjacent_edges, BTreeSet::from([id("rel.edge.pc-npc")]));
}

#[test]
fn protected_pc_owned_refuses_non_char_org_pc() {
    let tmp = TempStore::new("cat2-gate");
    let store = tmp.create();
    // The beliefs holder-gate precedent (beliefs/dal.rs:763-767): a pc
    // outside char.*/org.* is a named error, never a silent empty set.
    match protected_pc_owned(&store, &id("loc.place.nowhere")) {
        Err(SimulationError::BadPcDomain { raw }) => assert_eq!(raw, "loc.place.nowhere"),
        other => panic!("expected BadPcDomain, got {other:?}"),
    }
    // org.* is a legal pc domain (org-level state is first-class) and
    // must pass the gate — empty sets are the legal "untouched pc" case.
    let ok = protected_pc_owned(&store, &id("org.facade.guild")).expect("org pc passes gate");
    assert!(ok.owned_items.is_empty() && ok.adjacent_edges.is_empty());
}

// --- test 5, cat 3: only baseline-provenance content is protected (brief §6.5) -

#[test]
fn protected_canon_anchors_only_baseline() {
    let tmp = TempStore::new("cat3");
    let store = tmp.create();
    seed_char_row(&store, "char.npc.canon-one", "baseline");
    seed_char_row(&store, "char.npc.mutable-one", "campaign");
    seed_catalog_row(&store, "item.catalog.canon-sword", "baseline");
    seed_catalog_row(&store, "item.catalog.mutable-sword", "campaign");
    seed_org_row(&store, "org.facade.canon-guild", "baseline");
    seed_org_row(&store, "org.facade.mutable-guild", "campaign");
    seed_rule_module(&store, "rule.module.canon-combat", "baseline");
    seed_rule_module(&store, "rule.module.mutable-combat", "campaign");
    seed_rule_entry(
        &store,
        "rule.entry.canon-check",
        "rule.module.canon-combat",
        "baseline",
    );
    seed_rule_entry(
        &store,
        "rule.entry.mutable-check",
        "rule.module.mutable-combat",
        "campaign",
    );

    let got = protected_canon_anchors(&store).expect("resolver");
    assert_eq!(got.characters, BTreeSet::from([id("char.npc.canon-one")]));
    assert_eq!(
        got.catalog_items,
        BTreeSet::from([id("item.catalog.canon-sword")])
    );
    assert_eq!(got.orgs, BTreeSet::from([id("org.facade.canon-guild")]));
    assert_eq!(
        got.rule_modules,
        BTreeSet::from([id("rule.module.canon-combat")])
    );
    assert_eq!(
        got.rule_entries,
        BTreeSet::from([id("rule.entry.canon-check")])
    );
}

// --- test 6: no new ID domains; emitted refs re-parse (brief §6.6) ------------

#[test]
fn emitted_refs_reparse_and_builtin_domains_untouched() {
    // Every emitted ref re-parses through the §1.2 ref grammar, and the
    // pure delegation agrees with the day-bound wrapper for each day.
    for day in [0, 1, 12, 365, 1_000_000] {
        let raw = tick_pass_id(day).unwrap();
        let emitted = day_checkpoint_ref(day).unwrap();
        let parsed = RefName::parse(emitted.as_str()).expect("emitted ref must re-parse");
        assert_eq!(parsed, emitted);
        assert_eq!(checkpoint_ref_for_pass(&raw), emitted);
    }
    // Task doc:119-120 — no new ID domains: the builtin registry set
    // (ids/registry.rs:16-19) is untouched; pin it against drift.
    assert_eq!(
        BUILTIN_DOMAINS,
        [
            "char", "org", "item", "lore", "loc", "scope", "rule", "event", "arc", "thread",
            "belief", "rep", "chapter", "prompt", "profile", "save", "cal", "pred", "resclass",
            "rel",
        ]
    );
}
