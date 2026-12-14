//! T4a integration suite (§5.4, task 0008-T4a): reputation CORE — the
//! D1 schema (rep table; standing NEVER stored), D2 write gates (id
//! domain → duplicate → holder/faction grammar+liveness → pair
//! uniqueness), retirement via tombstone (retired ≠ missing), D3 the
//! derived standing projection (sums `rep.standing` chronicle deltas
//! honestly — unclamped, empty-neutral, rebuildable from the log;
//! DDL-const test proves the absent standing column), D4 the strict
//! payload parse (evidence mandatory, typed provenance, unknown
//! chronicle refs refused — whole-view fail-loud), the §1.6
//! visibility filter, the ordered list views, and the two-pass
//! dangling report. Every error path is a NAMED error; corrupt cells
//! refuse LOUDLY on read (raw-seed precedent — never silently default).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use doltlite::Value;
use serde_json::json;

use serious_tavern::beliefs::dangling_report as belief_dangling_report;
use serious_tavern::beliefs::{BeliefError, BeliefStance, BeliefSubject, create_belief};
use serious_tavern::characters::Provenance as CharProvenance;
use serious_tavern::characters::{create_character, retire_character};
use serious_tavern::chronicle::Provenance;
use serious_tavern::ids::{EntityId, RefStatus};
use serious_tavern::orgs::dangling_report as org_dangling_report;
use serious_tavern::orgs::{
    CohesionInputs, OrgError, OrgStructure, Provenance as OrgProvenance, create_org, retire_org,
    update_org,
};
use serious_tavern::reputation::dal::REP_TABLE_DDL;
use serious_tavern::reputation::{
    RepError, create_rep, dangling_report, ensure_tables, get_rep, list_by_faction, list_by_holder,
    retire_rep, standing_of,
};
use serious_tavern::store::Store;
use serious_tavern::visibility::Visibility;

// --- fixtures ------------------------------------------------------------------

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
            "st-rep-{}-{}-{}.doltlite",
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

fn id(raw: &str) -> EntityId {
    EntityId::parse(raw).expect("valid id")
}

/// Seed one live character (holder liveness fixture).
fn seed_char(store: &Store, raw: &str, label: &str) -> EntityId {
    let cid = id(raw);
    create_character(
        store,
        &cid,
        "npc",
        CharProvenance::Campaign,
        None,
        label,
        &json!({ "basics": { "name": label } }),
        &json!({}),
        None,
        None,
        None,
    )
    .expect("seed character");
    cid
}

/// Seed one live org (faction + org-holder liveness fixture).
fn seed_org(store: &Store, raw: &str, label: &str) -> EntityId {
    let oid = id(raw);
    create_org(
        store,
        &oid,
        "faction",
        OrgProvenance::Campaign,
        None,
        label,
        "Fixture org.",
        None,
        "player",
        &OrgStructure::default(),
        &[],
        &CohesionInputs::default(),
        "stable",
    )
    .expect("seed org");
    oid
}

/// Raw-SQL `chronicle` row insert (bypasses the append-side gates) —
/// seeds a `(pass_id, step_seq)` pair as delta-EVIDENCE target
/// (existence only; never parsed as a delta). The derived row id is
/// `{pass_id}#{step_seq}` (threads `seed_raw_chronicle` verbatim).
fn seed_raw_chronicle(store: &Store, pass_id: &str, step_seq: i64) {
    store
        .query(
            "INSERT INTO chronicle \
             (id, pass_id, step_seq, day, scope, type, payload, visibility, provenance) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                Value::Text(format!("{pass_id}#{step_seq}")),
                Value::Text(pass_id.to_string()),
                Value::Integer(step_seq),
                Value::Integer(1),
                Value::Text("scope.region.theland".to_string()),
                Value::Text("thread.progress".to_string()),
                Value::Text(json!({}).to_string()),
                Value::Text("player".to_string()),
                Value::Text("simulated".to_string()),
            ],
        )
        .expect("seed raw chronicle row");
}

/// Raw-SQL `rep.standing` delta row insert (D4: deltas ride the
/// EXISTING chronicle path — the projection reads them from here).
fn seed_delta(store: &Store, pass_id: &str, step_seq: i64, payload: serde_json::Value) {
    store
        .query(
            "INSERT INTO chronicle \
             (id, pass_id, step_seq, day, scope, type, payload, visibility, provenance) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                Value::Text(format!("{pass_id}#{step_seq}")),
                Value::Text(pass_id.to_string()),
                Value::Integer(step_seq),
                Value::Integer(1),
                Value::Text("scope.region.theland".to_string()),
                Value::Text("rep.standing".to_string()),
                Value::Text(payload.to_string()),
                Value::Text("player".to_string()),
                Value::Text("simulated".to_string()),
            ],
        )
        .expect("seed raw delta row");
}

/// A VALID delta payload (D4 shape): every key present and typed.
fn delta_payload(
    rep: &str,
    delta: i64,
    pass_id: &str,
    step_seq: i64,
    provenance: &str,
) -> serde_json::Value {
    json!({
        "rep": rep,
        "delta": delta,
        "evidence": { "pass_id": pass_id, "step_seq": step_seq },
        "provenance": provenance,
    })
}

/// Raw-SQL `rep` row insert (bypasses the create gates) — seeds rows
/// whose refs the write gates would refuse (dangling fixtures).
fn seed_raw_rep(store: &Store, rep_id: &str, holder: &str, faction: &str, visibility: &str) {
    store
        .query(
            "INSERT INTO rep (rep_id, holder, faction, visibility) VALUES (?, ?, ?, ?)",
            &[
                Value::Text(rep_id.to_string()),
                Value::Text(holder.to_string()),
                Value::Text(faction.to_string()),
                Value::Text(visibility.to_string()),
            ],
        )
        .expect("raw-seed rep row");
}

// --- CRUD (§5.4 record lifecycle) ------------------------------------------------

/// (1) create/get roundtrip: the created record reads back verbatim
/// (GM view AND player view for a player-tagged record); an unknown
/// id is `None`, never an error.
#[test]
fn create_and_get_roundtrip() {
    let tmp = TempStore::new("roundtrip");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    let rep_id = id("rep.governance.dave-guild");
    let created =
        create_rep(&store, &rep_id, &dave, &guild, Visibility::Player).expect("create rep");
    assert_eq!(created.id, rep_id);
    assert_eq!(created.holder, dave);
    assert_eq!(created.faction, guild);
    assert_eq!(created.visibility, Visibility::Player);
    let fetched = get_rep(&store, &rep_id, None)
        .expect("get gm view")
        .expect("present");
    assert_eq!(fetched, created);
    let as_player = get_rep(&store, &rep_id, Some(Visibility::Player))
        .expect("get player view")
        .expect("player-tagged record visible to players");
    assert_eq!(as_player, created);
    assert!(
        get_rep(&store, &id("rep.governance.nobody"), None)
            .expect("get unknown")
            .is_none(),
        "unknown rep id reads as None, never an error"
    );
}

/// (2) slug grammar + id domain: §1.2 rejects numeric-only slugs and
/// bad kind segments at parse; `create_rep` refuses a non-`rep`
/// domain id and a duplicate id — both NAMED.
#[test]
fn slug_grammar_and_id_domain_gates() {
    let tmp = TempStore::new("grammar");
    let store = tmp.create();
    // §1.2 slug grammar: first char `[a-z]` — numeric-only slugs refuse.
    assert!(EntityId::parse("rep.governance.42").is_err());
    // kind segment: word grammar — a numeric-only kind refuses.
    assert!(EntityId::parse("rep.42.guild").is_err());
    // a slug part may start with a digit only AFTER a lettered part
    // (grammar `^[a-z][a-z0-9]*(-[a-z0-9]+)*$` — §1.2).
    assert!(EntityId::parse("rep.governance.2fa").is_err());
    assert!(EntityId::parse("rep.governance.ab12").is_ok());
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    let other = seed_org(&store, "org.faction.other", "Other");
    // non-`rep` domain id refuses (BadRepId, named).
    let err = create_rep(&store, &id("char.npc.dave"), &dave, &guild, Visibility::Gm)
        .expect_err("non-rep domain id refuses");
    assert!(
        matches!(err, RepError::BadRepId { ref raw } if raw == "char.npc.dave"),
        "expected named BadRepId, got {err:?}"
    );
    // duplicate id refuses (named up front — PK collision guard).
    let rep_id = id("rep.governance.dup");
    create_rep(&store, &rep_id, &dave, &guild, Visibility::Gm).expect("first create");
    let err = create_rep(&store, &rep_id, &dave, &other, Visibility::Gm)
        .expect_err("duplicate id refuses");
    assert!(
        matches!(err, RepError::DuplicateRep { ref id } if id == "rep.governance.dup"),
        "expected named DuplicateRep, got {err:?}"
    );
}

/// (3) holder gate: `char.*` AND `org.*` holders accepted (org-level
/// rep first-class); other domains refuse (InvalidHolder); dead refs
/// name distinctly — unknown (UnknownHolder) vs retired
/// (RetiredHolder, tombstoned anchor).
#[test]
fn holder_gate_grammar_and_liveness() {
    let tmp = TempStore::new("holder-gate");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    let other = seed_org(&store, "org.faction.other", "Other");
    create_rep(
        &store,
        &id("rep.governance.dave-guild"),
        &dave,
        &guild,
        Visibility::Gm,
    )
    .expect("char holder");
    create_rep(
        &store,
        &id("rep.governance.guild-other"),
        &guild,
        &other,
        Visibility::Gm,
    )
    .expect("org holder");
    // non-char/org domain refuses (grammar first — liveness last).
    let err = create_rep(
        &store,
        &id("rep.governance.item"),
        &id("item.sword.excalibur"),
        &guild,
        Visibility::Gm,
    )
    .expect_err("item holder refuses");
    assert!(
        matches!(err, RepError::InvalidHolder { ref raw } if raw == "item.sword.excalibur"),
        "expected named InvalidHolder, got {err:?}"
    );
    // unknown char.* holder: named distinctly from retired.
    let err = create_rep(
        &store,
        &id("rep.governance.ghost"),
        &id("char.npc.ghost"),
        &guild,
        Visibility::Gm,
    )
    .expect_err("unknown holder refuses");
    assert!(
        matches!(err, RepError::UnknownHolder { .. }),
        "expected named UnknownHolder, got {err:?}"
    );
    // retired char.* holder: RetiredHolder (retired ≠ missing).
    retire_character(&store, &dave, "fixture").expect("retire dave");
    let err = create_rep(
        &store,
        &id("rep.governance.dave-again"),
        &dave,
        &guild,
        Visibility::Gm,
    )
    .expect_err("retired holder refuses");
    assert!(
        matches!(err, RepError::RetiredHolder { .. }),
        "expected named RetiredHolder, got {err:?}"
    );
}

/// (4) faction gate: ONLY `org.*` factions (D1 viewing faction);
/// other domains refuse (InvalidFaction); dead refs name distinctly —
/// unknown (UnknownFaction) vs retired (RetiredFaction).
#[test]
fn faction_gate_grammar_and_liveness() {
    let tmp = TempStore::new("faction-gate");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    let other = seed_org(&store, "org.faction.other", "Other");
    create_rep(
        &store,
        &id("rep.governance.dave-guild"),
        &dave,
        &guild,
        Visibility::Gm,
    )
    .expect("org faction");
    // char.* faction refuses (grammar first).
    let err = create_rep(
        &store,
        &id("rep.governance.char-faction"),
        &dave,
        &dave,
        Visibility::Gm,
    )
    .expect_err("char faction refuses");
    assert!(
        matches!(err, RepError::InvalidFaction { ref raw } if raw == "char.npc.dave"),
        "expected named InvalidFaction, got {err:?}"
    );
    // unknown org.* faction: named distinctly from retired.
    let err = create_rep(
        &store,
        &id("rep.governance.ghost-faction"),
        &dave,
        &id("org.faction.ghost"),
        Visibility::Gm,
    )
    .expect_err("unknown faction refuses");
    assert!(
        matches!(err, RepError::UnknownFaction { .. }),
        "expected named UnknownFaction, got {err:?}"
    );
    // retired org.* faction: RetiredFaction (retired ≠ missing).
    retire_org(&store, &guild, "fixture").expect("retire guild");
    let err = create_rep(
        &store,
        &id("rep.governance.guild-again"),
        &dave,
        &guild,
        Visibility::Gm,
    )
    .expect_err("retired faction refuses");
    assert!(
        matches!(err, RepError::RetiredFaction { .. }),
        "expected named RetiredFaction, got {err:?}"
    );
    let _ = other;
}

/// (5) the rep's OWN id surface: unknown vs retired named distinctly
/// on every read path — get/retire/standing on unknown refuse
/// UnknownRep (get reads None); after retirement standing refuses
/// RetiredRep and the row is gone (retire twice → UnknownRep).
#[test]
fn unknown_vs_retired_rep_named_distinctly() {
    let tmp = TempStore::new("retired-surface");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    let unknown = id("rep.governance.nobody");
    assert!(
        get_rep(&store, &unknown, None)
            .expect("get unknown")
            .is_none(),
        "unknown rep reads as None"
    );
    let err = retire_rep(&store, &unknown).expect_err("retire unknown refuses");
    assert!(
        matches!(err, RepError::UnknownRep { ref id } if id == "rep.governance.nobody"),
        "expected named UnknownRep, got {err:?}"
    );
    let err = standing_of(&store, &unknown).expect_err("standing unknown refuses");
    assert!(
        matches!(err, RepError::UnknownRep { .. }),
        "expected named UnknownRep from standing_of, got {err:?}"
    );
    let rep_id = id("rep.governance.dave-guild");
    create_rep(&store, &rep_id, &dave, &guild, Visibility::Gm).expect("create rep");
    retire_rep(&store, &rep_id).expect("retire rep");
    let err = standing_of(&store, &rep_id).expect_err("standing retired refuses");
    assert!(
        matches!(err, RepError::RetiredRep { ref id } if id == "rep.governance.dave-guild"),
        "expected named RetiredRep, got {err:?}"
    );
    // retired rows are DELETED: retiring twice refuses UnknownRep
    // (the tombstone survives — retirement ≠ absence of history).
    let err = retire_rep(&store, &rep_id).expect_err("retire twice refuses");
    assert!(
        matches!(err, RepError::UnknownRep { .. }),
        "expected UnknownRep on second retire, got {err:?}"
    );
}

/// (6) pair uniqueness (D1): one LIVE record per (holder, faction) —
/// a second live record for the same pair refuses PairTaken (named
/// with both ids); a different faction for the same holder is fine.
#[test]
fn pair_uniqueness_refused() {
    let tmp = TempStore::new("pair-uniqueness");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    let other = seed_org(&store, "org.faction.other", "Other");
    create_rep(
        &store,
        &id("rep.governance.dave-guild"),
        &dave,
        &guild,
        Visibility::Gm,
    )
    .expect("first create");
    let err = create_rep(
        &store,
        &id("rep.governance.dave-guild-2"),
        &dave,
        &guild,
        Visibility::Gm,
    )
    .expect_err("second live record for the pair refuses");
    match err {
        RepError::PairTaken { holder, faction } => {
            assert_eq!(holder, "char.npc.dave");
            assert_eq!(faction, "org.faction.guild");
        }
        other => panic!("expected named PairTaken, got {other:?}"),
    }
    // the PAIR is unique, not the holder: a different faction is fine.
    create_rep(
        &store,
        &id("rep.governance.dave-other"),
        &dave,
        &other,
        Visibility::Gm,
    )
    .expect("different faction");
}

/// (7) retired-pair re-record (D1 + §1.2): retirement does NOT block
/// a new record for the same (holder, faction) — the re-record takes
/// a FRESH slug; the retired id stays retired (never reused).
#[test]
fn retired_pair_rerecord_takes_fresh_slug() {
    let tmp = TempStore::new("rerecord");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    let first = id("rep.governance.dave-guild");
    create_rep(&store, &first, &dave, &guild, Visibility::Gm).expect("first create");
    retire_rep(&store, &first).expect("retire first");
    // same pair, FRESH slug: accepted (tombstones never block).
    let second = id("rep.governance.dave-guild-ii");
    create_rep(&store, &second, &dave, &guild, Visibility::Player).expect("re-record");
    assert!(get_rep(&store, &second, None).expect("get").is_some());
    // the retired id stays retired: reads None, retire-twice UnknownRep.
    assert!(
        get_rep(&store, &first, None)
            .expect("get retired")
            .is_none()
    );
    assert!(matches!(
        retire_rep(&store, &first),
        Err(RepError::UnknownRep { .. })
    ));
    // and the fresh record starts empty-neutral (history is per-record).
    let view = standing_of(&store, &second).expect("project");
    assert_eq!(view.standing, 0);
    assert!(view.segments.is_empty());
}

/// (8) projection sums (D3/D4): `standing_of` sums the rep's
/// `rep.standing` deltas in `(pass_id, step_seq)` order with
/// per-event provenance; other reps' deltas do not move it; and the
/// view is REBUILDABLE FROM THE LOG (re-query after more appends —
/// the projection is a pure function of the chronicle).
#[test]
fn standing_sums_deltas_in_pk_order() {
    let tmp = TempStore::new("standing-sum");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    let rep_id = id("rep.governance.dave-guild");
    create_rep(&store, &rep_id, &dave, &guild, Visibility::Gm).expect("create rep");
    // evidence targets (the causing records) — existence only, in a
    // SEPARATE pass namespace: derived ids `{pass_id}#{step_seq}` must
    // not collide with the delta rows' own ids.
    seed_raw_chronicle(&store, "pass.e1", 1);
    seed_raw_chronicle(&store, "pass.e1", 2);
    seed_raw_chronicle(&store, "pass.e2", 1);
    // delta rows inserted OUT of PK order on purpose (b before a).
    seed_delta(
        &store,
        "pass.b",
        2,
        delta_payload("rep.governance.dave-guild", 4, "pass.e1", 2, "observed"),
    );
    seed_delta(
        &store,
        "pass.a",
        1,
        delta_payload("rep.governance.dave-guild", 3, "pass.e1", 1, "authored"),
    );
    // a delta for ANOTHER rep must not move this projection.
    seed_delta(
        &store,
        "pass.a",
        3,
        delta_payload("rep.governance.other", 100, "pass.e2", 1, "simulated"),
    );
    let view = standing_of(&store, &rep_id).expect("project");
    assert_eq!(view.standing, 7);
    assert_eq!(view.segments.len(), 2);
    // PK order, not insertion order.
    assert_eq!(
        (view.segments[0].pass_id.as_str(), view.segments[0].step_seq),
        ("pass.a", 1)
    );
    assert_eq!(
        (view.segments[1].pass_id.as_str(), view.segments[1].step_seq),
        ("pass.b", 2)
    );
    // per-event provenance carried through (§1.5 — never shared).
    assert_eq!(view.segments[0].provenance, Provenance::Authored);
    assert_eq!(view.segments[1].provenance, Provenance::Observed);
    // REBUILDABLE FROM THE LOG: append more deltas, re-query — the
    // projection reflects the whole log (no cached/stored standing).
    seed_delta(
        &store,
        "pass.b",
        3,
        delta_payload("rep.governance.dave-guild", -1, "pass.e2", 1, "simulated"),
    );
    let rebuilt = standing_of(&store, &rep_id).expect("re-project");
    assert_eq!(rebuilt.standing, 6);
    assert_eq!(rebuilt.segments.len(), 3);
}

/// (9) compensating corrections (tension T4-c): negative deltas
/// SURVIVE — sums are honest and UNCLAMPED (no floor at 0; "never
/// rewriting the log", §5.4).
#[test]
fn standing_compensating_negatives_survive() {
    let tmp = TempStore::new("compensating");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    let cult = seed_org(&store, "org.faction.cult", "Cult");
    let rep_id = id("rep.governance.dave-guild");
    create_rep(&store, &rep_id, &dave, &guild, Visibility::Gm).expect("create rep");
    // evidence in a separate pass namespace (no derived-id collisions
    // with the delta rows seeded below).
    seed_raw_chronicle(&store, "pass.e", 1);
    seed_raw_chronicle(&store, "pass.e", 2);
    seed_raw_chronicle(&store, "pass.e", 3);
    seed_delta(
        &store,
        "pass.x",
        1,
        delta_payload("rep.governance.dave-guild", 5, "pass.e", 1, "observed"),
    );
    seed_delta(
        &store,
        "pass.x",
        2,
        delta_payload("rep.governance.dave-guild", -3, "pass.e", 2, "authored"),
    );
    let view = standing_of(&store, &rep_id).expect("project");
    assert_eq!(view.standing, 2, "compensating correction survives");
    assert_eq!(view.segments.len(), 2);
    assert_eq!(view.segments[0].delta, 5);
    assert_eq!(view.segments[1].delta, -3);
    // no clamping at 0: a negative-only record stands NEGATIVE.
    let rep2 = id("rep.governance.dave-cult");
    create_rep(&store, &rep2, &dave, &cult, Visibility::Gm).expect("create rep 2");
    seed_delta(
        &store,
        "pass.x",
        3,
        delta_payload("rep.governance.dave-cult", -10, "pass.e", 3, "simulated"),
    );
    let view2 = standing_of(&store, &rep2).expect("project 2");
    assert_eq!(view2.standing, -10, "no hidden floor at zero (0008-D3)");
}

/// (10) empty-neutral + DDL const: a rep with no delta events stands
/// 0 with no segments; and the schema itself carries NO standing /
/// score / value column — standing is derived, never stored
/// (0008-D3; asserted by reading the DDL const, beliefs precedent).
#[test]
fn standing_empty_neutral_and_ddl_has_no_standing_column() {
    let tmp = TempStore::new("empty-neutral");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    let rep_id = id("rep.governance.dave-guild");
    create_rep(&store, &rep_id, &dave, &guild, Visibility::Gm).expect("create rep");
    let view = standing_of(&store, &rep_id).expect("project");
    assert_eq!(view.standing, 0, "empty-neutral: no deltas stand 0");
    assert!(view.segments.is_empty());
    // DDL const: the absence the design demands (0008-D3).
    let ddl = REP_TABLE_DDL.concat().to_lowercase();
    assert!(!ddl.contains("standing"), "no standing column (0008-D3)");
    assert!(!ddl.contains("score"), "no score column (0008-D3)");
    assert!(!ddl.contains("value"), "no value column (0008-D3)");
    // sanity: the declared columns ARE present (negative checks not vacuous).
    assert!(ddl.contains("rep_id"));
    assert!(ddl.contains("holder"));
    assert!(ddl.contains("faction"));
    assert!(ddl.contains("visibility"));
}

/// (11) evidence mandatory + shape (D4/0008-D4): missing evidence,
/// zero delta, wrong-typed rep ref, and non-JSON payloads ALL refuse
/// with the NAMED BadDeltaPayload — and a corrupt row ANYWHERE in the
/// log refuses the WHOLE view (a valid delta for another rep does not
/// save it). Each shape gets a fresh store: by design a corrupt row
/// poisons the entire projection, so shapes cannot coexist in one log.
#[test]
fn delta_payload_requires_evidence_and_valid_shape() {
    // (a) missing evidence — plus a VALID delta for another rep: the
    // whole view still refuses (fail-loud, never silently under-count).
    let tmp = TempStore::new("delta-shape-a");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    let rep_id = id("rep.governance.dave-guild");
    create_rep(&store, &rep_id, &dave, &guild, Visibility::Gm).expect("create rep");
    seed_raw_chronicle(&store, "pass.e", 1);
    seed_delta(
        &store,
        "pass.a",
        1,
        json!({ "rep": "rep.governance.dave-guild", "delta": 1, "provenance": "observed" }),
    );
    seed_delta(
        &store,
        "pass.a",
        2,
        delta_payload("rep.governance.other", 5, "pass.e", 1, "observed"),
    );
    let err = standing_of(&store, &rep_id).expect_err("corrupt payload refuses");
    assert!(
        matches!(err, RepError::BadDeltaPayload { ref raw } if raw.contains("\"delta\":1")),
        "expected named BadDeltaPayload for the missing-evidence row, got {err:?}"
    );
    // (b) zero delta — zero explains nothing.
    let tmp = TempStore::new("delta-shape-b");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    create_rep(&store, &rep_id, &dave, &guild, Visibility::Gm).expect("create rep");
    seed_delta(
        &store,
        "pass.a",
        1,
        json!({
            "rep": "rep.governance.dave-guild", "delta": 0,
            "evidence": { "pass_id": "pass.e", "step_seq": 1 },
            "provenance": "observed",
        }),
    );
    assert!(matches!(
        standing_of(&store, &rep_id),
        Err(RepError::BadDeltaPayload { .. })
    ));
    // (c) wrong-typed rep ref (parses but not a `rep.*` domain).
    let tmp = TempStore::new("delta-shape-c");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    create_rep(&store, &rep_id, &dave, &guild, Visibility::Gm).expect("create rep");
    seed_delta(
        &store,
        "pass.a",
        1,
        json!({
            "rep": "belief.stance.x", "delta": 1,
            "evidence": { "pass_id": "pass.e", "step_seq": 1 },
            "provenance": "observed",
        }),
    );
    assert!(matches!(
        standing_of(&store, &rep_id),
        Err(RepError::BadDeltaPayload { .. })
    ));
    // (d) non-JSON payload text — refuses at the JSON boundary.
    let tmp = TempStore::new("delta-shape-d");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    create_rep(&store, &rep_id, &dave, &guild, Visibility::Gm).expect("create rep");
    store
        .query(
            "INSERT INTO chronicle \
             (id, pass_id, step_seq, day, scope, type, payload, visibility, provenance) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                Value::Text("pass.a#1".to_string()),
                Value::Text("pass.a".to_string()),
                Value::Integer(1),
                Value::Integer(1),
                Value::Text("scope.region.theland".to_string()),
                Value::Text("rep.standing".to_string()),
                Value::Text("not-json".to_string()),
                Value::Text("player".to_string()),
                Value::Text("simulated".to_string()),
            ],
        )
        .expect("seed non-JSON delta row");
    assert!(matches!(
        standing_of(&store, &rep_id),
        Err(RepError::BadDeltaPayload { .. })
    ));
}

/// (12) typed provenance (D4/§1.5): an unknown provenance token or a
/// missing one refuses BadDeltaPayload; all three valid tokens
/// (observed/simulated/authored) project onto their segments.
#[test]
fn delta_provenance_must_be_valid() {
    let rep_id = id("rep.governance.dave-guild");
    // (a) unknown token refuses.
    let tmp = TempStore::new("prov-a");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    create_rep(&store, &rep_id, &dave, &guild, Visibility::Gm).expect("create rep");
    seed_delta(
        &store,
        "pass.a",
        1,
        delta_payload("rep.governance.dave-guild", 1, "pass.e", 1, "hearsay"),
    );
    assert!(matches!(
        standing_of(&store, &rep_id),
        Err(RepError::BadDeltaPayload { .. })
    ));
    // (b) missing provenance refuses.
    let tmp = TempStore::new("prov-b");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    create_rep(&store, &rep_id, &dave, &guild, Visibility::Gm).expect("create rep");
    seed_delta(
        &store,
        "pass.a",
        1,
        json!({
            "rep": "rep.governance.dave-guild", "delta": 1,
            "evidence": { "pass_id": "pass.e", "step_seq": 1 },
        }),
    );
    assert!(matches!(
        standing_of(&store, &rep_id),
        Err(RepError::BadDeltaPayload { .. })
    ));
    // (c) all three valid tokens project, each on its own segment.
    let tmp = TempStore::new("prov-c");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    create_rep(&store, &rep_id, &dave, &guild, Visibility::Gm).expect("create rep");
    seed_raw_chronicle(&store, "pass.e", 1);
    seed_delta(
        &store,
        "pass.a",
        1,
        delta_payload("rep.governance.dave-guild", 1, "pass.e", 1, "observed"),
    );
    seed_delta(
        &store,
        "pass.a",
        2,
        delta_payload("rep.governance.dave-guild", 2, "pass.e", 1, "simulated"),
    );
    seed_delta(
        &store,
        "pass.a",
        3,
        delta_payload("rep.governance.dave-guild", 3, "pass.e", 1, "authored"),
    );
    let view = standing_of(&store, &rep_id).expect("project");
    assert_eq!(view.standing, 6);
    assert_eq!(view.segments[0].provenance, Provenance::Observed);
    assert_eq!(view.segments[1].provenance, Provenance::Simulated);
    assert_eq!(view.segments[2].provenance, Provenance::Authored);
}

/// (13) evidence liveness (D4): a delta whose evidence
/// `(pass_id, step_seq)` pair is absent from the `chronicle` table
/// refuses with the NAMED `UnknownDeltaEvidence` — the delta must
/// explain nothing the log cannot explain.
#[test]
fn delta_evidence_must_reference_live_chronicle_row() {
    let tmp = TempStore::new("evidence-ref");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    let rep_id = id("rep.governance.dave-guild");
    create_rep(&store, &rep_id, &dave, &guild, Visibility::Gm).expect("create rep");
    // a valid delta citing an existing evidence row projects fine.
    seed_raw_chronicle(&store, "pass.e", 1);
    seed_delta(
        &store,
        "pass.a",
        1,
        delta_payload("rep.governance.dave-guild", 3, "pass.e", 1, "observed"),
    );
    assert_eq!(standing_of(&store, &rep_id).expect("project").standing, 3);
    // a delta citing an ABSENT chronicle record refuses, named with
    // the offending PK pair.
    seed_delta(
        &store,
        "pass.a",
        2,
        delta_payload("rep.governance.dave-guild", 1, "pass.z", 99, "observed"),
    );
    let err = standing_of(&store, &rep_id).expect_err("unknown evidence refuses");
    match err {
        RepError::UnknownDeltaEvidence { pass_id, step_seq } => {
            assert_eq!(pass_id, "pass.z");
            assert_eq!(step_seq, 99);
        }
        other => panic!("expected named UnknownDeltaEvidence, got {other:?}"),
    }
}

/// (14) visibility filter (§1.6): GM view (None) sees BOTH tags —
/// hidden content is present and tagged, never absent; player view
/// FILTERS the `gm`-tagged record (the layer filters, never deletes).
#[test]
fn visibility_filters_gm_records() {
    let tmp = TempStore::new("visibility");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    let other = seed_org(&store, "org.faction.other", "Other");
    let public_id = id("rep.governance.dave-guild");
    create_rep(&store, &public_id, &dave, &guild, Visibility::Player).expect("player rep");
    let secret_id = id("rep.governance.dave-other");
    create_rep(&store, &secret_id, &dave, &other, Visibility::Gm).expect("gm rep");
    assert!(get_rep(&store, &public_id, None).expect("gm get").is_some());
    assert!(get_rep(&store, &secret_id, None).expect("gm get").is_some());
    assert!(
        get_rep(&store, &public_id, Some(Visibility::Player))
            .expect("player get")
            .is_some()
    );
    assert!(
        get_rep(&store, &secret_id, Some(Visibility::Player))
            .expect("player get")
            .is_none(),
        "gm-tagged record filtered from player view (present for GM)"
    );
}

/// (15) list_by_faction: ordered by rep_id (deterministic) and
/// audience-filtered like get_rep (§5.4 L968-971 — T6 cohesion input).
#[test]
fn list_by_faction_orders_and_filters() {
    let tmp = TempStore::new("list-faction");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let maria = seed_char(&store, "char.npc.maria", "Maria");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    let cult = seed_org(&store, "org.faction.cult", "Cult");
    create_rep(
        &store,
        &id("rep.governance.mmm"),
        &maria,
        &guild,
        Visibility::Gm,
    )
    .expect("gm rep");
    create_rep(
        &store,
        &id("rep.governance.aaa"),
        &dave,
        &guild,
        Visibility::Player,
    )
    .expect("player rep");
    create_rep(
        &store,
        &id("rep.governance.ccc"),
        &cult,
        &guild,
        Visibility::Player,
    )
    .expect("org-holder rep");
    let gm_view = list_by_faction(&store, &guild, None).expect("gm list");
    let gm_ids: Vec<&str> = gm_view.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        gm_ids,
        [
            "rep.governance.aaa",
            "rep.governance.ccc",
            "rep.governance.mmm"
        ],
        "ordered by rep_id, GM sees all tags"
    );
    let player_view =
        list_by_faction(&store, &guild, Some(Visibility::Player)).expect("player list");
    let player_ids: Vec<&str> = player_view.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        player_ids,
        ["rep.governance.aaa", "rep.governance.ccc"],
        "player view filters the gm-tagged record"
    );
}

/// (16) list_by_holder: ordered + audience-filtered; retirement
/// DROPS the row from the list views and its standing refuses
/// RetiredRep (retired ≠ missing; history survives in the chronicle).
#[test]
fn list_by_holder_and_retire_drops_row() {
    let tmp = TempStore::new("list-holder");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    let cult = seed_org(&store, "org.faction.cult", "Cult");
    let a = id("rep.governance.a-guild");
    let b = id("rep.governance.b-cult");
    create_rep(&store, &a, &dave, &guild, Visibility::Player).expect("rep a");
    create_rep(&store, &b, &dave, &cult, Visibility::Gm).expect("rep b");
    let gm_view = list_by_holder(&store, &dave, None).expect("gm list");
    let gm_ids: Vec<&str> = gm_view.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(gm_ids, ["rep.governance.a-guild", "rep.governance.b-cult"]);
    let player_view = list_by_holder(&store, &dave, Some(Visibility::Player)).expect("player list");
    assert_eq!(
        player_view.iter().map(|r| r.id.clone()).collect::<Vec<_>>(),
        vec![a.clone()],
        "player view filters the gm-tagged record"
    );
    retire_rep(&store, &a).expect("retire a");
    let after = list_by_holder(&store, &dave, None).expect("gm list after");
    assert_eq!(
        after.iter().map(|r| r.id.clone()).collect::<Vec<_>>(),
        vec![b],
        "retired row drops from the list"
    );
    assert!(matches!(
        standing_of(&store, &a),
        Err(RepError::RetiredRep { .. })
    ));
}

/// (17) dangling report — MISSING: a raw-seeded rep whose holder
/// never existed classifies its ref Missing (named status), and the
/// report renders GM-facing text naming the id (§1.2 two-pass).
#[test]
fn dangling_report_names_missing_refs() {
    let tmp = TempStore::new("dangling-missing");
    let store = tmp.create();
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    seed_raw_rep(
        &store,
        "rep.governance.ghost-guild",
        "char.npc.ghost",
        "org.faction.guild",
        "player",
    );
    let report = dangling_report(&store).expect("report");
    assert_eq!(report.entries.len(), 1, "only the dead ref is unresolved");
    let entry = &report.entries[0];
    assert_eq!(entry.id, id("char.npc.ghost"));
    assert_eq!(entry.status, RefStatus::Missing);
    assert!(
        report.render().contains("char.npc.ghost"),
        "render names the id (GM-facing)"
    );
    let _ = guild;
}

/// (18) dangling report — RETIRED: retiring the holder leaves the
/// rep row in place (no cascade); the dead ref classifies Retired,
/// named DISTINCTLY from missing (§1.2/§1.8: retired ≠ missing).
#[test]
fn dangling_report_names_retired_refs() {
    let tmp = TempStore::new("dangling-retired");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    let rep_id = id("rep.governance.dave-guild");
    create_rep(&store, &rep_id, &dave, &guild, Visibility::Gm).expect("create rep");
    assert!(
        dangling_report(&store).expect("report").is_empty(),
        "live refs: empty report"
    );
    retire_character(&store, &dave, "fixture").expect("retire dave");
    let report = dangling_report(&store).expect("report");
    assert_eq!(report.entries.len(), 1);
    assert_eq!(report.entries[0].id, dave);
    assert_eq!(
        report.entries[0].status,
        RefStatus::Retired,
        "retired ≠ missing (tombstone wins)"
    );
}

/// (19) ensure_tables idempotency: re-running it after create, and
/// via the open() path on an existing file, converges without error
/// (additive `IF NOT EXISTS` DDL — the lifecycle contract), and the
/// table stays fully usable afterwards.
#[test]
fn ensure_tables_is_idempotent() {
    let tmp = TempStore::new("idempotent");
    let store = tmp.create(); // create path already ran the ensure chain
    ensure_tables(&store).expect("re-run after create");
    ensure_tables(&store).expect("third run");
    // open() converges too (open path runs the same chain).
    let reopened = Store::open(tmp.path()).expect("open");
    ensure_tables(&reopened).expect("ensure after open");
    // table still fully usable after all that.
    let dave = seed_char(&reopened, "char.npc.dave", "Dave");
    let guild = seed_org(&reopened, "org.faction.guild", "Guild");
    let rep_id = id("rep.governance.dave-guild");
    create_rep(&reopened, &rep_id, &dave, &guild, Visibility::Gm).expect("create");
    assert!(get_rep(&reopened, &rep_id, None).expect("get").is_some());
}

// --- T4b flip fixtures ----------------------------------------------------------
//
// Raw-SQL row inserts (bypass the write-side gates) — seeds ref cells
// that the post-flip write gates now REFUSE (dead rep refs). Used ONLY
// by the flip-coverage fixtures below (raw-seed precedent, threads
// `seed_raw_belief`/`seed_raw_org` verbatim).

/// Raw-SQL `beliefs` row insert — lets a stored row carry a dead rep
/// subject (the create/update gates would refuse it).
fn seed_raw_belief(
    store: &Store,
    belief_id: &str,
    subject: serde_json::Value,
    holder: &str,
    stance: &str,
    visibility: &str,
) {
    store
        .query(
            "INSERT INTO beliefs \
             (belief_id, subject, holder, stance, scope_anchor, visibility) \
             VALUES (?, ?, ?, ?, NULL, ?)",
            &[
                Value::Text(belief_id.to_string()),
                Value::Text(subject.to_string()),
                Value::Text(holder.to_string()),
                Value::Text(stance.to_string()),
                Value::Text(visibility.to_string()),
            ],
        )
        .expect("raw-seed belief row");
}

/// Raw-SQL `orgs` row insert — lets a stored row carry a dead rep
/// cohesion ref (the create/update gates would refuse it).
fn seed_raw_org(
    store: &Store,
    org: &str,
    scope_ref: Option<&str>,
    membership: &str,
    structure: &str,
    cohesion_inputs: &str,
) {
    store
        .query(
            "INSERT INTO orgs (org_id, kind, label, purpose, provenance, \
             archetype_ref, scope_ref, visibility, structure, membership, \
             cohesion_inputs, cohesion_level) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                Value::Text(id(org).as_str().to_string()),
                Value::Text("faction".to_string()),
                Value::Text("raw".to_string()),
                Value::Text(String::new()),
                Value::Text("campaign".to_string()),
                Value::Null,
                scope_ref
                    .map(|s| Value::Text(s.to_string()))
                    .unwrap_or(Value::Null),
                Value::Text("player".to_string()),
                Value::Text(structure.to_string()),
                Value::Text(membership.to_string()),
                Value::Text(cohesion_inputs.to_string()),
                Value::Text("cohesive".to_string()),
            ],
        )
        .expect("seed raw org");
}

// --- T4b flip coverage: items 20-24 (the rep FLIP) -------------------------------

/// (20) T4b flip — beliefs rep-subject LIVENESS gate: the `rep`
/// subject is gated vs the `rep` table (unknown vs retired named
/// distinctly; tombstone beats absence §1.2/§1.8). Live ref accepted;
/// retired ref → RetiredRepSubject; ghost ref → UnknownRepSubject.
#[test]
fn beliefs_rep_subject_liveness_gate() {
    let tmp = TempStore::new("flip-belief-rep-gate");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    let rep_id = id("rep.governance.dave-guild");
    create_rep(&store, &rep_id, &dave, &guild, Visibility::Player).expect("create rep");

    // LIVE rep subject → accepted through the real gate.
    create_belief(
        &store,
        &id("belief.trust.live"),
        &BeliefSubject::Rep(rep_id.clone()),
        &dave,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("live rep subject accepted");

    // RETIRED rep subject → RetiredRepSubject (named, distinct).
    retire_rep(&store, &rep_id).expect("retire rep");
    let err = create_belief(
        &store,
        &id("belief.trust.retired"),
        &BeliefSubject::Rep(rep_id.clone()),
        &dave,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect_err("retired rep refused");
    match err {
        BeliefError::RetiredRepSubject { raw, .. } => {
            assert_eq!(raw, "rep.governance.dave-guild");
        }
        other => panic!("wrong error: {other:?}"),
    }

    // GHOST rep subject → UnknownRepSubject (never conflated).
    let err = create_belief(
        &store,
        &id("belief.trust.ghost"),
        &BeliefSubject::Rep(id("rep.governance.ghost")),
        &dave,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect_err("ghost rep refused");
    match err {
        BeliefError::UnknownRepSubject { raw, .. } => {
            assert_eq!(raw, "rep.governance.ghost");
        }
        other => panic!("wrong error: {other:?}"),
    }
}

/// (21) T4b flip — the beliefs dangling report now INCLUDES rep refs
/// (T3 excluded them; tension T3-a inverted): live → silent, retired
/// → Retired (real lifecycle), missing → Missing (raw-seeded; the
/// write gate would refuse a dead ref). Determinism: byte-equal.
#[test]
fn beliefs_dangling_report_includes_rep_refs() {
    let tmp = TempStore::new("flip-belief-rep-dangling");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    let rep_id = id("rep.governance.dave-guild");
    create_rep(&store, &rep_id, &dave, &guild, Visibility::Player).expect("create rep");

    // LIVE rep ref stays silent.
    create_belief(
        &store,
        &id("belief.trust.live"),
        &BeliefSubject::Rep(rep_id.clone()),
        &dave,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("live belief");
    let report = belief_dangling_report(&store).expect("report");
    assert!(
        report.is_empty(),
        "live rep ref leaked: {}",
        report.render()
    );

    // Retire → the stored ref RESOLVES as Retired (tombstone beats
    // absence §1.8) — never Missing.
    retire_rep(&store, &rep_id).expect("retire rep");
    let report = belief_dangling_report(&store).expect("report");
    assert_eq!(
        report.entries.len(),
        1,
        "only the retired ref is unresolved"
    );
    assert_eq!(report.entries[0].id, rep_id);
    assert_eq!(report.entries[0].status, RefStatus::Retired);

    // Raw-seed a ghost rep subject (the write gate refuses it) →
    // Missing, named DISTINCTLY from Retired.
    seed_raw_belief(
        &store,
        "belief.trust.ghost",
        BeliefSubject::Rep(id("rep.governance.ghost")).to_json(),
        "char.npc.dave",
        "held",
        "player",
    );
    let report = belief_dangling_report(&store).expect("report");
    assert_eq!(report.entries.len(), 2, "retired + missing both reported");
    let ghost = report
        .entries
        .iter()
        .find(|e| e.id.as_str() == "rep.governance.ghost")
        .expect("ghost entry");
    assert_eq!(ghost.status, RefStatus::Missing);
    let retired = report
        .entries
        .iter()
        .find(|e| e.id.as_str() == "rep.governance.dave-guild")
        .expect("retired entry");
    assert_eq!(retired.status, RefStatus::Retired);

    // Determinism: repeated runs are byte-equal.
    assert_eq!(
        report.render(),
        belief_dangling_report(&store)
            .expect("report again")
            .render()
    );
}

/// (22) T4b flip — orgs cohesion rep refs are LIVENESS-GATED at write
/// (grammar FIRST, existence LAST — T5 stock ordering preserved): a
/// non-`rep.*` ref refuses BadRepRef; a well-formed ghost ref refuses
/// UnknownRepRef; a live ref passes.
#[test]
fn orgs_rep_ref_write_gate() {
    let tmp = TempStore::new("flip-orgs-rep-gate");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    let try_org = |org: &str, inputs: &CohesionInputs| {
        create_org(
            &store,
            &id(org),
            "faction",
            OrgProvenance::Campaign,
            None,
            "Fixture",
            "Fixture org.",
            None,
            "player",
            &OrgStructure::default(),
            &[],
            inputs,
            "stable",
        )
    };

    // Grammar fires FIRST (before any liveness check).
    let inputs = CohesionInputs {
        rep: vec![id("char.npc.dave")],
        ..Default::default()
    };
    let err = try_org("org.faction.bad-rep", &inputs).expect_err("non-rep refused");
    assert!(
        matches!(err, OrgError::BadRepRef { .. }),
        "grammar error expected, got: {err:?}"
    );

    // Well-formed but GHOST ref → UnknownRepRef (named, distinct).
    let inputs = CohesionInputs {
        rep: vec![id("rep.governance.ghost")],
        ..Default::default()
    };
    let err = try_org("org.faction.ghost-rep", &inputs).expect_err("ghost refused");
    match err {
        OrgError::UnknownRepRef { rep_ref, .. } => {
            assert_eq!(rep_ref, "rep.governance.ghost");
        }
        other => panic!("wrong error: {other:?}"),
    }

    // LIVE rep ref → accepted.
    let rep_id = id("rep.governance.dave-guild");
    create_rep(&store, &rep_id, &dave, &guild, Visibility::Player).expect("create rep");
    let inputs = CohesionInputs {
        rep: vec![rep_id],
        ..Default::default()
    };
    try_org("org.faction.live-rep", &inputs).expect("live rep ref accepted");
}

/// (23) T4b flip — the orgs dangling report now RESOLVES rep refs (T3
/// kept them excluded; tension T3-a inverted): live → silent, retired
/// → Retired (real lifecycle), missing → Missing (raw-seeded; the
/// write gate would refuse a dead ref). Determinism: byte-equal.
#[test]
fn orgs_dangling_report_resolves_rep_refs() {
    let tmp = TempStore::new("flip-orgs-rep-dangling");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    let rep_id = id("rep.governance.dave-guild");
    create_rep(&store, &rep_id, &dave, &guild, Visibility::Player).expect("create rep");

    // LIVE rep ref stays silent.
    let inputs = CohesionInputs {
        rep: vec![rep_id.clone()],
        ..Default::default()
    };
    create_org(
        &store,
        &id("org.faction.live-rep"),
        "faction",
        OrgProvenance::Campaign,
        None,
        "Fixture",
        "Fixture org.",
        None,
        "player",
        &OrgStructure::default(),
        &[],
        &inputs,
        "stable",
    )
    .expect("org with live rep ref");
    let report = org_dangling_report(&store).expect("report");
    assert!(
        report.is_empty(),
        "live rep ref leaked: {}",
        report.render()
    );

    // Retire → the stored ref RESOLVES as Retired (tombstone beats
    // absence §1.8) — never Missing.
    retire_rep(&store, &rep_id).expect("retire rep");
    let report = org_dangling_report(&store).expect("report");
    assert_eq!(
        report.entries.len(),
        1,
        "only the retired ref is unresolved"
    );
    assert_eq!(report.entries[0].id, rep_id);
    assert_eq!(report.entries[0].status, RefStatus::Retired);

    // Raw-seed a ghost rep ref (the write gate refuses it) → Missing,
    // named DISTINCTLY from Retired.
    seed_raw_org(
        &store,
        "org.faction.raw-ghost",
        None,
        "[]",
        "{}",
        &json!({ "rep": ["rep.governance.ghost"] }).to_string(),
    );
    let report = org_dangling_report(&store).expect("report");
    assert_eq!(report.entries.len(), 2, "retired + missing both reported");
    let ghost = report
        .entries
        .iter()
        .find(|e| e.id.as_str() == "rep.governance.ghost")
        .expect("ghost entry");
    assert_eq!(ghost.status, RefStatus::Missing);
    let retired = report
        .entries
        .iter()
        .find(|e| e.id.as_str() == "rep.governance.dave-guild")
        .expect("retired entry");
    assert_eq!(retired.status, RefStatus::Retired);

    // Determinism: repeated runs are byte-equal.
    assert_eq!(
        report.render(),
        org_dangling_report(&store).expect("report again").render()
    );
}

/// (24) T4b flip — org UPDATE re-gates rep refs: the cohesion gate
/// runs on BOTH create and update ([`update_org`]). After retiring the
/// rep, updating the org with the stale ref refuses UnknownRepRef
/// (retired vs missing NOT distinguished at write — T5 precedent);
/// re-pointing at a fresh live rep succeeds and the report goes quiet.
#[test]
fn orgs_update_regates_rep_refs() {
    let tmp = TempStore::new("flip-orgs-rep-update");
    let store = tmp.create();
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let guild = seed_org(&store, "org.faction.guild", "Guild");
    let rep_id = id("rep.governance.dave-guild");
    create_rep(&store, &rep_id, &dave, &guild, Visibility::Player).expect("create rep");

    let org_id = id("org.faction.crown");
    let inputs = CohesionInputs {
        rep: vec![rep_id.clone()],
        ..Default::default()
    };
    create_org(
        &store,
        &org_id,
        "faction",
        OrgProvenance::Campaign,
        None,
        "Crown",
        "Fixture org.",
        None,
        "player",
        &OrgStructure::default(),
        &[],
        &inputs,
        "stable",
    )
    .expect("create with live rep ref");

    // Retire → an update carrying the stale ref refuses (named error).
    retire_rep(&store, &rep_id).expect("retire rep");
    let err = update_org(
        &store,
        &org_id,
        None,
        None,
        None,
        None,
        None,
        Some(&inputs),
        None,
    )
    .expect_err("stale rep ref refused on update");
    match err {
        OrgError::UnknownRepRef { rep_ref, .. } => {
            assert_eq!(rep_ref, "rep.governance.dave-guild");
        }
        other => panic!("wrong error: {other:?}"),
    }

    // Fresh live rep (the holder+faction pair is free — the old rep is
    // retired) → the update succeeds; the report then stays silent.
    let rep2 = id("rep.governance.dave-second");
    create_rep(&store, &rep2, &dave, &guild, Visibility::Player).expect("create rep 2");
    let inputs = CohesionInputs {
        rep: vec![rep2],
        ..Default::default()
    };
    update_org(
        &store,
        &org_id,
        None,
        None,
        None,
        None,
        None,
        Some(&inputs),
        None,
    )
    .expect("update to live rep accepted");
    let report = org_dangling_report(&store).expect("report");
    assert!(
        report.is_empty(),
        "stale/dangling refs leaked: {}",
        report.render()
    );
}
