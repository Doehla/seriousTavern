//! 0008-T5 integration suite (§5.5 expressiveness, task 0008): the
//! seven §5.5 bullets (game_system.md L976-1013), one pin per bullet,
//! 0007-T9 non-vacuity pattern. Each test carries its bullet's ONE
//! mechanism through the REAL append boundaries the pin demands
//! (`append_thread_progress`, `chronicle::append`,
//! `append_belief_evidence`, `create_event`) plus raw-table/file
//! censuses where the bullet is about physical storage. Bare TempStore
//! fixtures — NO `create_story`/pack content (0008-D7); deterministic
//! (literal days, injected params, no clock/network); list APIs are
//! id-ordered. Tests-only ticket: no `src/` edits.
//!
//! Pin map (brief D3-D9):
//! 1. IDs — §1.2 grammar + registered domains, stable slug refs.
//! 2. Storage — every §5 record class lives in the single store.
//! 3. History — mutations are chronicle events; projections derived.
//! 4. Visibility — append-only tag disclosure; filtered reads.
//! 5. §3 anchors — scheduling shape, pred objectives, event beats.
//! 6. §4 anchors — cross-module pointers resolve or refuse.
//! 7. No simulation — pure derived views over injected state.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;

use serious_tavern::arcs::dangling_report as arc_dangling_report;
use serious_tavern::arcs::{ArcError, ArcStatus, create_arc, get_arc};
use serious_tavern::beliefs::{
    BeliefStance, BeliefSubject, append_belief_evidence, create_belief, get_belief, list_beliefs,
    update_belief,
};
use serious_tavern::calendar::Date;
use serious_tavern::characters::{Provenance as CharProvenance, create_character};
use serious_tavern::chronicle::{
    ChronicleRecord, Provenance as ChronicleProvenance, append as chronicle_append,
};
use serious_tavern::edges::{EdgeError, create_edge};
use serious_tavern::ids::{DomainRegistry, EntityId};
use serious_tavern::orgs::{
    CohesionInputs, OrgError, OrgStructure, Provenance as OrgProvenance, create_org, get_org,
};
use serious_tavern::reputation::{create_rep, get_rep, list_by_faction, standing_of};
use serious_tavern::store::Store;
use serious_tavern::threads::{
    DeadlineStatus, ObjectiveCondition, ThreadDeadline, ThreadStatus, append_thread_progress,
    create_thread, deadline_status, get_thread, thread_clock,
};
use serious_tavern::visibility::Visibility;

// --- fixtures ------------------------------------------------------------------

/// Test-scoped temp store file: unique per test (pid + counter + label),
/// removed on drop. Hand-rolled — no tempfile dep (minimal-deps rule);
/// reputation.rs harness adapted.
struct TempStore {
    path: PathBuf,
}

impl TempStore {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-exn-{}-{}-{}.doltlite",
            std::process::id(),
            n,
            label
        ));
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    /// The unique file-stem prefix this store owns (side-file census).
    fn stem_prefix(&self) -> String {
        self.path
            .file_stem()
            .expect("temp path has a stem")
            .to_string_lossy()
            .to_string()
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

/// Seed one live character (holder/endpoint liveness fixture).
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

/// Seed one live org (faction liveness fixture).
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

/// Declare the canonical scope fixture (events anchor + stake target).
fn scope_fixture(store: &Store) {
    store
        .declare_scope_kind("region", None, "Continents and large lands")
        .expect("declare region kind");
    store
        .declare_scope_instance("scope.region.theland", "region", None, "The Land")
        .expect("declare theland");
}

/// Every table in the store (the "no parallel mechanism" census;
/// expressiveness_entities.rs precedent).
fn tables(store: &Store) -> BTreeSet<String> {
    store
        .query("SELECT name FROM sqlite_master WHERE type='table'", &[])
        .expect("table census")
        .into_iter()
        .map(|row| {
            row.get(0)
                .and_then(|v| v.as_str())
                .expect("table name")
                .to_string()
        })
        .collect()
}

/// One row count via COUNT(*) (raw probes).
fn count_rows(store: &Store, table: &str) -> i64 {
    let rows = store
        .query(&format!("SELECT COUNT(*) FROM {table}"), &[])
        .expect("count");
    assert_eq!(rows.len(), 1, "COUNT must return one row");
    rows[0]
        .get(0)
        .and_then(|v| v.as_i64())
        .expect("integer count")
}

/// A grammar-valid chronicle record fixture (threads.rs `prog_rec`
/// precedent): word-segment scope (the strict §1.2 grammar — only the
/// RTYPE grammar was relaxed, 0008-T2-R1), literal day, typed
/// visibility/provenance.
fn rec(pass_id: &str, step_seq: usize, rtype: &str, payload: serde_json::Value) -> ChronicleRecord {
    ChronicleRecord {
        pass_id: pass_id.to_string(),
        step_seq,
        day: 1,
        scope: "town".to_string(),
        rtype: rtype.to_string(),
        payload,
        visibility: Visibility::Player,
        provenance: ChronicleProvenance::Simulated,
    }
}

// --- Pin 1: IDs (§5.5 L981-985) ------------------------------------------------

/// §5.5 "IDs" bullet: arcs, threads, beliefs, and reputations all use
/// the §1.2 grammar with REGISTERED domains (`arc`, `thread`, `belief`,
/// `rep`); kinds register per baseline (grammar-only, 0008-D2);
/// `chapter.*` references point at the §7.3 seam (T6-owned); stable
/// references only — no positional references anywhere (§1.2).
///
/// Mechanism pinned: `EntityId::parse` accepts the grammar;
/// [`DomainRegistry`] (with_builtins) registers the four domains +
/// `chapter`; every record class lands via its REAL DAL and `get_*`
/// returns the IDENTICAL id string (stable slug ref — a sibling insert
/// cannot move it); `create_arc` accepts `chapter_ref` (0008-D6) and
/// the dangling report carries NO `chapter.*` entry.
///
/// Non-vacuity: an unregistered domain fails `registry.validate` (an
/// empty registry refuses every id); positional ids would break
/// get-by-id after a sibling insert; a grammar-only parse without the
/// registry would accept `widget.foo.bar` — the census shows it is NOT
/// registered; a dangling chapter entry would surface the seam as
/// unresolved.
#[test]
fn ids_registered_domains_stable_slug_refs() {
    // Grammar acceptance (§1.2 three-segment shape, all five domains).
    for raw in [
        "arc.main.quest",
        "thread.main.x",
        "belief.knowledge.x",
        "rep.fame.x",
        "chapter.main.one",
    ] {
        assert!(EntityId::parse(raw).is_ok(), "{raw} must parse");
    }
    // Negative: two segments refuse to parse (the brief's `widget.x`).
    assert!(EntityId::parse("widget.x").is_err(), "widget.x must refuse");

    // Registration: the four §5 domains + chapter are builtins; an
    // id validates against the registry, not just the grammar.
    let registry = DomainRegistry::with_builtins();
    for domain in ["arc", "thread", "belief", "rep", "chapter"] {
        assert!(registry.contains(domain), "{domain} must be registered");
    }
    for raw in [
        "arc.main.quest",
        "thread.main.x",
        "belief.knowledge.x",
        "rep.fame.x",
    ] {
        registry
            .validate(&id(raw))
            .expect("registered domain validates");
    }
    // Non-vacuity: grammar-only parse would accept `widget.foo.bar`,
    // but the registry does NOT know the domain; an empty registry
    // refuses even registered ids.
    assert!(!registry.contains("widget"), "widget is not a domain");
    let empty = DomainRegistry::empty();
    assert!(
        empty.validate(&id("arc.main.quest")).is_err(),
        "empty registry refuses"
    );

    // Real DAL: one record per domain; `get_*` returns the identical
    // id string (stable slug refs — §1.2).
    let tmp = TempStore::new("ids");
    let store = tmp.create();
    let npc = seed_char(&store, "char.npc.alpha", "Alpha");
    let faction = seed_org(&store, "org.faction.alpha", "Alpha faction");

    create_arc(
        &store,
        &id("arc.main.quest"),
        &ArcStatus::Active,
        std::slice::from_ref(&npc),
        std::slice::from_ref(&npc),
        &[],
        None,
        Some(&id("chapter.main.one")),
        Visibility::Player,
    )
    .expect("create arc");
    create_thread(
        &store,
        &id("thread.main.x"),
        &ThreadStatus::Open,
        &[ObjectiveCondition::Pred(id("pred.state.alpha"))],
        &npc,
        std::slice::from_ref(&npc),
        4,
        None,
        Visibility::Player,
    )
    .expect("create thread");
    create_belief(
        &store,
        &id("belief.knowledge.x"),
        &BeliefSubject::Char(npc.clone()),
        &faction,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create belief");
    create_rep(
        &store,
        &id("rep.fame.x"),
        &npc,
        &faction,
        Visibility::Player,
    )
    .expect("create rep");

    for raw in [
        "arc.main.quest",
        "thread.main.x",
        "belief.knowledge.x",
        "rep.fame.x",
    ] {
        let eid = id(raw);
        let found = match raw.split('.').next().unwrap() {
            "arc" => get_arc(&store, &eid, None).expect("get arc").map(|a| a.id),
            "thread" => get_thread(&store, &eid, None)
                .expect("get thread")
                .map(|t| t.id),
            "belief" => get_belief(&store, &eid, None)
                .expect("get belief")
                .map(|b| b.id),
            _ => get_rep(&store, &eid, None).expect("get rep").map(|r| r.id),
        }
        .expect("record present");
        assert_eq!(found.as_str(), raw, "stable slug ref must round-trip");
    }

    // Stable, never positional: insert a SIBLING after the fact; the
    // original record's id must not move.
    create_arc(
        &store,
        &id("arc.main.second"),
        &ArcStatus::Proposed,
        std::slice::from_ref(&npc),
        &[],
        &[],
        None,
        None,
        Visibility::Player,
    )
    .expect("sibling arc");
    assert_eq!(
        get_arc(&store, &id("arc.main.quest"), None)
            .expect("get")
            .expect("quest survives")
            .id
            .as_str(),
        "arc.main.quest"
    );

    // The §7.3 seam: `chapter.*` is accepted by `create_arc` but is
    // T6-owned — the dangling report must carry NO chapter entry.
    let report = arc_dangling_report(&store).expect("dangling report");
    assert!(
        !report.entries.iter().any(|e| e.id.domain() == "chapter"),
        "chapter.* must be excluded from the dangling report (0008-D6); got {:?}",
        report
            .entries
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>()
    );
}

// --- Pin 2: Storage (§5.5 L986-989) --------------------------------------------

/// §5.5 "Storage" bullet: ALL §5 data — arc records, thread records,
/// clock progress events, belief records, evidence links, rep records
/// — lives as tables/records in the single DoltLite campaign store
/// (§1.7); no second store, no side files.
///
/// Mechanism pinned: every record class is written through its REAL
/// boundary (incl. a `chronicle::append` record and an
/// `append_belief_evidence` link), then a `sqlite_master` table census
/// proves the six storage classes are tables of THIS store and that no
/// narrative side tables exist (0008-D3: `thread_clock`/`rep_delta`/
/// `arc_history` absent — the derived views are Rust projections, not
/// storage), and a file census proves exactly ONE `.doltlite` file is
/// owned by the store (no side-file spill).
///
/// Non-vacuity: a stored projection or side table fails the table
/// census; a side-file spill fails the file census; a record class
/// moved out of the store fails its `get_*` round-trip.
#[test]
fn storage_single_store_census_no_side_tables_or_files() {
    let tmp = TempStore::new("storage");
    let store = tmp.create();
    let npc = seed_char(&store, "char.npc.alpha", "Alpha");
    let faction = seed_org(&store, "org.faction.alpha", "Alpha faction");
    scope_fixture(&store);

    // Every §5 record class, through real boundaries.
    create_arc(
        &store,
        &id("arc.main.quest"),
        &ArcStatus::Active,
        std::slice::from_ref(&npc),
        std::slice::from_ref(&npc),
        &[],
        None,
        None,
        Visibility::Player,
    )
    .expect("create arc");
    create_thread(
        &store,
        &id("thread.main.x"),
        &ThreadStatus::Open,
        &[ObjectiveCondition::Pred(id("pred.state.alpha"))],
        &npc,
        std::slice::from_ref(&npc),
        4,
        None,
        Visibility::Player,
    )
    .expect("create thread");
    create_belief(
        &store,
        &id("belief.knowledge.x"),
        &BeliefSubject::Char(npc.clone()),
        &faction,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create belief");
    create_rep(
        &store,
        &id("rep.fame.x"),
        &npc,
        &faction,
        Visibility::Player,
    )
    .expect("create rep");
    // A clock progress event through the REAL append boundary.
    append_thread_progress(
        &store,
        &rec(
            "p-storage",
            0,
            "thread.progress",
            json!({
                "thread": "thread.main.x",
                "segments": 1,
                "evidence": "p-storage#0",
            }),
        ),
    )
    .expect("append thread progress");
    // A chronicle record + an evidence link through real boundaries.
    chronicle_append(
        &store,
        &rec(
            "p-storage",
            1,
            "beat.note",
            json!({ "note": "storage census" }),
        ),
    )
    .expect("append chronicle record");
    append_belief_evidence(
        &store,
        &id("belief.knowledge.x"),
        "p-storage",
        1,
        ChronicleProvenance::Simulated,
    )
    .expect("append belief evidence");

    // Table census: the six §5 storage classes are tables of this
    // store; NO narrative side tables (derived views are not storage).
    let all = tables(&store);
    for required in [
        "arcs",
        "threads",
        "beliefs",
        "belief_evidence",
        "rep",
        "chronicle",
    ] {
        assert!(all.contains(required), "missing §5 table {required}");
    }
    for side in ["thread_clock", "rep_delta", "arc_history"] {
        assert!(
            !all.contains(side),
            "narrative side table {side} must not exist"
        );
    }

    // File census: exactly one store file owned by this store (no
    // side-file spill — the single-store claim, §1.7).
    let prefix = tmp.stem_prefix();
    let owned: Vec<String> = fs::read_dir(std::env::temp_dir())
        .expect("read temp dir")
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().to_string_lossy().to_string();
            name.starts_with(&prefix).then_some(name)
        })
        .collect();
    assert_eq!(
        owned,
        vec![format!("{prefix}.doltlite")],
        "exactly one .doltlite file, no side files"
    );

    // Record-class round-trips: every class reads back from the store
    // (a class moved out of the store would fail here).
    assert!(
        get_arc(&store, &id("arc.main.quest"), None)
            .expect("get")
            .is_some()
    );
    assert!(
        get_thread(&store, &id("thread.main.x"), None)
            .expect("get")
            .is_some()
    );
    assert!(
        get_belief(&store, &id("belief.knowledge.x"), None)
            .expect("get")
            .is_some()
    );
    assert!(
        get_rep(&store, &id("rep.fame.x"), None)
            .expect("get")
            .is_some()
    );
    let clock = thread_clock(&store, &id("thread.main.x")).expect("clock");
    assert_eq!(clock.filled, 1, "progress event is stored + derived");
    assert_eq!(count_rows(&store, "chronicle"), 2, "two chronicle records");
}

// --- Pin 3: History (§5.5 L990-994) ---------------------------------------------

/// §5.5 "History" bullet: every mutation is a chronicle event applied
/// under the request → validate → apply pipeline (§1.1/§1.5); clocks,
/// deadline status, and standing are DERIVED projections rebuildable
/// from the log, never hidden mutable counters.
///
/// Mechanism pinned (real boundaries): thread clock_size 4 receives
/// `append_thread_progress` +1, +1, then a COMPENSATING -1 (0008-D3:
/// never rewrite — the log carries the correction) → `thread_clock`
/// filled == 1; a chronicle record is seeded via `chronicle::append`
/// and linked via `append_belief_evidence`; two `chronicle::append`
/// `rep.standing` deltas (+5, -2; mandatory payload
/// {rep, delta, evidence:{pass_id,step_seq}} — reputation/dal.rs
/// strict parse) → `standing_of` == 3 (this also pins R2: the REAL
/// append boundary accepts `rep.standing` — no raw-SQL fallback
/// needed). Column census: `threads` stores no filled/progress column,
/// `rep` stores no standing column — the counters are projections.
///
/// Scope note (R1/0008-D1): the §9 pipeline is not landed — this pin
/// tests the data-shape carrier (mutations AS chronicle events,
/// projections rebuildable from the log), not §9 machinery.
///
/// Non-vacuity: a stored counter fails the column census (filled
/// would survive a log rewrite; it does not — it is recomputed from
/// rows); appends bypassing the boundary never trip the fail-loud
/// payload gates (threads.rs progress parse, reputation strict delta
/// parse).
#[test]
fn history_mutations_are_chronicle_events_projections_derived() {
    let tmp = TempStore::new("history");
    let store = tmp.create();
    let npc = seed_char(&store, "char.npc.alpha", "Alpha");
    let faction = seed_org(&store, "org.faction.alpha", "Alpha faction");

    create_thread(
        &store,
        &id("thread.main.x"),
        &ThreadStatus::Open,
        &[ObjectiveCondition::Pred(id("pred.state.alpha"))],
        &npc,
        std::slice::from_ref(&npc),
        4,
        None,
        Visibility::Player,
    )
    .expect("create thread");
    create_belief(
        &store,
        &id("belief.knowledge.hist"),
        &BeliefSubject::Char(npc.clone()),
        &faction,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create belief");
    create_rep(
        &store,
        &id("rep.fame.x"),
        &npc,
        &faction,
        Visibility::Player,
    )
    .expect("create rep");

    // Clock mutations ride the real append boundary — including the
    // compensating correction (never rewriting the log).
    for (step, segments) in [(0usize, 1i64), (1, 1), (2, -1)] {
        append_thread_progress(
            &store,
            &rec(
                "p-hist",
                step,
                "thread.progress",
                json!({
                    "thread": "thread.main.x",
                    "segments": segments,
                    "evidence": format!("p-hist#{step}"),
                }),
            ),
        )
        .expect("append progress");
    }
    let clock = thread_clock(&store, &id("thread.main.x")).expect("clock");
    assert_eq!(clock.size, 4);
    assert_eq!(clock.filled, 1, "+1 +1 -1 == 1, honest sum (never clamped)");
    assert_eq!(clock.segments.len(), 3, "every increment is a log segment");

    // A chronicle record seeded via the boundary + an evidence link.
    chronicle_append(
        &store,
        &rec("p-hist", 3, "beat.note", json!({ "note": "history seed" })),
    )
    .expect("append beat record");
    append_belief_evidence(
        &store,
        &id("belief.knowledge.hist"),
        "p-hist",
        3,
        ChronicleProvenance::Simulated,
    )
    .expect("append evidence");

    // Two rep.standing deltas through the SAME boundary (R2: the
    // grammar admits one dot; the boundary must accept it).
    for (step, delta) in [(4usize, 5i64), (5, -2)] {
        chronicle_append(
            &store,
            &rec(
                "p-hist",
                step,
                "rep.standing",
                json!({
                    "rep": "rep.fame.x",
                    "delta": delta,
                    "evidence": { "pass_id": "p-hist", "step_seq": 3 },
                    "provenance": "observed",
                }),
            ),
        )
        .expect("append rep.standing delta");
    }
    let standing = standing_of(&store, &id("rep.fame.x")).expect("standing");
    assert_eq!(standing.standing, 3, "+5 -2 == 3, derived from the log");
    assert_eq!(standing.segments.len(), 2);

    // Column census: derived views store NOTHING (0008-D3).
    let thread_cols: Vec<String> = store
        .query("PRAGMA table_info(threads)", &[])
        .expect("pragma")
        .into_iter()
        .map(|row| {
            row.get(1)
                .and_then(|v| v.as_str())
                .expect("col")
                .to_string()
        })
        .collect();
    assert!(
        !thread_cols.contains(&"filled".to_string()),
        "no filled column"
    );
    assert!(
        !thread_cols.iter().any(|c| c.contains("progress")),
        "no progress column: {thread_cols:?}"
    );
    let rep_cols: Vec<String> = store
        .query("PRAGMA table_info(rep)", &[])
        .expect("pragma")
        .into_iter()
        .map(|row| {
            row.get(1)
                .and_then(|v| v.as_str())
                .expect("col")
                .to_string()
        })
        .collect();
    assert!(
        !rep_cols.contains(&"standing".to_string()),
        "no standing column"
    );

    // The whole history is the log: 6 records, one per mutation.
    assert_eq!(count_rows(&store, "chronicle"), 6);
}

// --- Pin 4: Visibility (§5.5 L995-999) ------------------------------------------

/// §5.5 "Visibility" bullet: hidden-event revelation is APPEND-ONLY
/// disclosure under §1.6 tags on records already present (§1.1; the
/// §3.5 hidden flag maps onto that tag); belief and rep reports are
/// filtered through the visibility layer (§1.6 consumers, §7.1) — no
/// parallel secret copies.
///
/// Mechanism pinned: twin beliefs (identical subject/holder/stance,
/// entities.rs precedent) differing ONLY in the §1.6 tag;
/// `list_beliefs(Some(Player))` hides the Gm twin, GM (`None`) sees
/// both (beliefs/dal.rs audience filter); disclosure is a TAG UPDATE
/// via `update_belief(..., visibility: Some(Player))` (R5: the only
/// disclosure path — no delete/recreate), proven by a raw probe: the
/// row count is unchanged and the belief id is stable. Rep twin:
/// `list_by_faction(org, Some(Player))` filters the Gm rep.
///
/// Non-vacuity: hiding-by-delete fails the raw probe + the GM
/// round-trip; a side-index visibility surface would make the twins
/// indistinguishable by the read surface; disclosure-by-replacement
/// fails id stability. The raw probe proves one row per belief — no
/// secret copies.
#[test]
fn visibility_append_only_tag_disclosure_filters_reads() {
    let tmp = TempStore::new("visibility");
    let store = tmp.create();
    let char_a = seed_char(&store, "char.npc.alpha", "Alpha");
    let char_b = seed_char(&store, "char.npc.beta", "Beta");
    let faction = seed_org(&store, "org.faction.alpha", "Alpha faction");

    let subject = BeliefSubject::Char(char_a.clone());
    create_belief(
        &store,
        &id("belief.knowledge.secret"),
        &subject,
        &faction,
        BeliefStance::Held,
        None,
        Visibility::Gm,
    )
    .expect("hidden twin");
    create_belief(
        &store,
        &id("belief.knowledge.public"),
        &subject,
        &faction,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("public twin");

    let ids = |aud: Option<Visibility>| -> Vec<String> {
        list_beliefs(&store, aud)
            .expect("list")
            .into_iter()
            .map(|b| b.id.as_str().to_string())
            .collect()
    };
    assert_eq!(
        ids(Some(Visibility::Player)),
        vec!["belief.knowledge.public"],
        "Player view hides the Gm twin"
    );
    assert_eq!(
        ids(None),
        vec!["belief.knowledge.public", "belief.knowledge.secret"],
        "GM view sees both (id-ordered)"
    );
    assert_eq!(count_rows(&store, "beliefs"), 2, "one row per belief");

    // Disclosure = append-only TAG UPDATE (R5: the only path).
    update_belief(
        &store,
        &id("belief.knowledge.secret"),
        None,
        None,
        None,
        Some(Visibility::Player),
    )
    .expect("disclose");
    assert_eq!(
        ids(Some(Visibility::Player)),
        vec!["belief.knowledge.public", "belief.knowledge.secret"],
        "the disclosed twin surfaces for Player"
    );
    // Raw probe: nothing was deleted or recreated — same rows, same
    // stable ids (no parallel secret copies ever existed).
    assert_eq!(count_rows(&store, "beliefs"), 2, "no delete/recreate");
    assert_eq!(
        get_belief(&store, &id("belief.knowledge.secret"), None)
            .expect("get")
            .expect("still present")
            .id
            .as_str(),
        "belief.knowledge.secret",
        "id stability across disclosure"
    );

    // Rep twin: the same §1.6 filter on the rep read surface.
    create_rep(&store, &id("rep.fame.a"), &char_a, &faction, Visibility::Gm).expect("hidden rep");
    create_rep(
        &store,
        &id("rep.fame.b"),
        &char_b,
        &faction,
        Visibility::Player,
    )
    .expect("public rep");
    let rep_ids = |aud: Option<Visibility>| -> Vec<String> {
        list_by_faction(&store, &faction, aud)
            .expect("list reps")
            .into_iter()
            .map(|r| r.id.as_str().to_string())
            .collect()
    };
    assert_eq!(
        rep_ids(Some(Visibility::Player)),
        vec!["rep.fame.b"],
        "Player view hides the Gm rep"
    );
    assert_eq!(
        rep_ids(None),
        vec!["rep.fame.a", "rep.fame.b"],
        "GM view sees both"
    );
    assert_eq!(count_rows(&store, "rep"), 2, "one row per rep");
}

// --- Pin 5: §3 anchors (§5.5 L1000-1004) -----------------------------------------

/// §5.5 "§3 anchors" bullet: deadlines reuse the §3.6 scheduling-field
/// shape (`scheduled_date`/`window`) with the §3.4 calendar date type;
/// completion conditions and arc stakes reference `pred` state
/// conditions (§3.6 registration); scope anchors use `scope.*` (§3.3);
/// scheduled beats are planned `event.*` records (§3.5).
///
/// Mechanism pinned: a thread deadline is
/// `ThreadDeadline::Scheduled { day, window_start, window_end }` (§3.6
/// shape over the §3.4 `Date` type) and a SECOND thread's deadline is
/// `ThreadDeadline::Event(ev)` linked to a planned `event.*` record
/// created via the real `create_event` boundary; objectives carry
/// `ObjectiveCondition::Pred(pred.*)` (grammar-only liveness skip —
/// R3: no pred table until T8/T9); arc stakes carry
/// `[scope.*, org.*, char.*, pred.*]`.
///
/// Non-vacuity: dropping the deadline shape fails parse/
/// `deadline_status`; prose stakes fail the stake domain gate
/// (`item.*` refuses as `BadStakeRef` — prose is unrepresentable in
/// the typed parameter); free-text objectives fail the strict
/// `ObjectiveCondition::from_json` parse (types.rs).
#[test]
fn section3_anchors_scheduling_pred_objectives_event_beats() {
    let tmp = TempStore::new("s3anchors");
    let store = tmp.create();
    let npc = seed_char(&store, "char.npc.alpha", "Alpha");
    let faction = seed_org(&store, "org.faction.alpha", "Alpha faction");
    scope_fixture(&store);

    // A planned beat: scheduled `event.*` record via the real boundary
    // (§3.5), anchored at a live `scope.*` instance (§3.3), dated with
    // the §3.4 calendar type.
    let beat = id("event.beat.gathering");
    let beat_rec = serious_tavern::store::EventRecord {
        event_id: beat.clone(),
        scope_anchor: id("scope.region.theland"),
        scheduled_date: Date::try_from_day_number(20).expect("day 20"),
        window_start: None,
        window_end: None,
        player_agreed: true,
        undecided: false,
        world_event: false,
        visibility: Visibility::Player,
        prereqs: vec![],
        resource_reqs: vec![],
    };
    serious_tavern::store::create_event(&store, &beat_rec).expect("create event");

    // §3.6 scheduling-field shape: scheduled day + window.
    let t1 = id("thread.main.scheduled");
    create_thread(
        &store,
        &t1,
        &ThreadStatus::Open,
        &[ObjectiveCondition::Pred(id("pred.state.alpha"))],
        &npc,
        std::slice::from_ref(&npc),
        2,
        Some(ThreadDeadline::Scheduled {
            day: Date::try_from_day_number(10).expect("day 10"),
            window_start: Some(Date::try_from_day_number(8).expect("day 8")),
            window_end: Some(Date::try_from_day_number(12).expect("day 12")),
        }),
        Visibility::Player,
    )
    .expect("scheduled thread");
    // The deadline is DERIVED against an injected day (§3.6 L495-497:
    // the deadline day itself is still on track).
    assert_eq!(
        deadline_status(&store, &t1, 9).expect("status"),
        Some(DeadlineStatus::OnTrack),
        "day before the deadline is on-track"
    );
    assert_eq!(
        deadline_status(&store, &t1, 13).expect("status"),
        Some(DeadlineStatus::Overdue),
        "day past window_end is overdue"
    );

    // Event-linked deadline: the thread's deadline IS the planned
    // event's scheduled date (§5.2 L870-872).
    let t2 = id("thread.main.event-linked");
    create_thread(
        &store,
        &t2,
        &ThreadStatus::Open,
        &[ObjectiveCondition::Pred(id("pred.state.beta"))],
        &npc,
        std::slice::from_ref(&npc),
        2,
        Some(ThreadDeadline::Event(beat.clone())),
        Visibility::Player,
    )
    .expect("event-linked thread");
    assert_eq!(
        get_thread(&store, &t2, None)
            .expect("get")
            .expect("present")
            .deadline,
        Some(ThreadDeadline::Event(beat.clone())),
        "event deadline round-trips"
    );

    // Arc stakes reference `pred` state conditions alongside
    // scope/org/char (arcs/dal.rs gate: pred is grammar-only — R3).
    create_arc(
        &store,
        &id("arc.main.stakes"),
        &ArcStatus::Active,
        &[
            id("scope.region.theland"),
            faction.clone(),
            npc.clone(),
            id("pred.state.alpha"),
        ],
        std::slice::from_ref(&npc),
        &[],
        None,
        None,
        Visibility::Player,
    )
    .expect("pred stakes accepted");

    // Non-vacuity: a stake outside scope/org/char/pred refuses (the
    // write-boundary face of the parse_stakes domain gate).
    let err = create_arc(
        &store,
        &id("arc.main.bad-stake"),
        &ArcStatus::Active,
        &[id("item.tool.lantern")],
        &[],
        &[],
        None,
        None,
        Visibility::Player,
    )
    .expect_err("item stake must refuse");
    assert!(matches!(err, ArcError::BadStakeRef { .. }), "got {err:?}");

    // Strict objective parse: free text refuses; the typed JSON shape
    // parses (types.rs from_json gate).
    assert!(ObjectiveCondition::from_json(&json!("free prose")).is_err());
    assert!(
        ObjectiveCondition::from_json(&json!({ "kind": "pred", "id": "pred.state.alpha" })).is_ok()
    );
}

// --- Pin 6: §4 anchors (§5.5 L1005-1009) -----------------------------------------

/// §5.5 "§4 anchors" bullet: cross-module pointers between
/// characters, factions, items, and beliefs resolve through stable
/// ids or REFUSE at the write boundary (§4.2; §1.2 stable refs).
/// The bullet names THREE mechanisms; all three are pinned here
/// (brief D8(c)):
///
/// 1. Edge pointers (belief seam + endpoints): a `rel.edge.*`
///    record created through the real `create_edge` boundary carries
///    a `belief.*` pointer that resolves to a live belief row
///    (rel → belief seam, 0008-T3 D4) and a char → org endpoint
///    pair (cross-module); `get_edge` round-trips the identical
///    pointer string. Refusal face: a DANGLING belief ref
///    (`UnknownBeliefRef`), a wrong-domain ref (`BadBeliefRef`),
///    and an unknown char endpoint (`UnknownEndpoint`) all refuse —
///    a §4 pointer either resolves or the write fails; no silent
///    dangling refs are ever stored.
/// 2. §4.3 cohesion seam: `create_org` with `CohesionInputs`
///    carrying a rep ref to a LIVE `rep` row is accepted and
///    `get_org` reads the ref back intact; a GHOST `rep.*` ref
///    refuses with the NAMED `OrgError::UnknownRepRef`
///    (grammar-first, liveness-last — orgs/dal.rs).
/// 3. §5-side resolution cross-ref: the rep-table read face
///    (`list_by_faction` over live rep rows) is pinned by Pin 4
///    (`visibility_append_only_tag_disclosure_filters_reads`,
///    rep-twin block ~:801-827) — the seam's two sides are both
///    covered across the file.
///
/// Disposition (brief D11): the rep holder/faction refusal face
/// (D8(b)) is deliberately not re-pinned here — it is covered by
/// the T4 unit suite (reputation.rs write gates), so the trail
/// records it as considered, not dropped.
///
/// Non-vacuity: every negative face fails ONLY if the write-time
/// liveness gates exist (a grammar-only check would accept the
/// dangling refs); the round-trips prove resolved pointers are
/// stored as stable ids, not re-resolved or positional.
#[test]
fn section4_anchors_cross_module_pointers_resolve_or_refuse() {
    let tmp = TempStore::new("s4anchors");
    let store = tmp.create();
    let alpha = seed_char(&store, "char.npc.alpha", "Alpha");
    let beta = seed_char(&store, "char.npc.beta", "Beta");
    let faction = seed_org(&store, "org.faction.alpha", "Alpha faction");

    // The belief the cross-module pointer will resolve against.
    create_belief(
        &store,
        &id("belief.knowledge.anchor"),
        &BeliefSubject::Char(alpha.clone()),
        &faction,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create belief");

    // A live edge carrying the belief pointer: rel → belief resolves,
    // char → org endpoints cross modules (§4.2).
    let edge = id("rel.edge.knows-alpha");
    create_edge(
        &store,
        &edge,
        "Alpha knows Beta",
        &alpha,
        &beta,
        true,
        "ally",
        None,
        "player",
        None,
        Some(&id("belief.knowledge.anchor")),
        &[],
    )
    .expect("edge with live belief_ref");
    let rec = serious_tavern::edges::get_edge(&store, &edge, None)
        .expect("get edge")
        .expect("edge present");
    assert_eq!(
        rec.belief_ref.as_ref().map(|b| b.as_str()),
        Some("belief.knowledge.anchor"),
        "resolved pointer round-trips as the stable id"
    );

    // A second edge: char → org endpoints (cross-module, no belief).
    create_edge(
        &store,
        &id("rel.edge.serves-faction"),
        "Alpha serves the faction",
        &alpha,
        &faction,
        true,
        "ally",
        None,
        "player",
        None,
        None,
        &[],
    )
    .expect("char→org edge");

    // Refusal face 1: a DANGLING belief pointer refuses at the write
    // boundary (live-belief-row gate) — no silent dangling §4 refs.
    let err = create_edge(
        &store,
        &id("rel.edge.dangling"),
        "dangling pointer",
        &alpha,
        &beta,
        true,
        "ally",
        None,
        "player",
        None,
        Some(&id("belief.knowledge.nope")),
        &[],
    )
    .expect_err("dangling belief_ref must refuse");
    match err {
        EdgeError::UnknownBeliefRef { belief_ref, .. } => {
            assert_eq!(belief_ref, "belief.knowledge.nope");
        }
        other => panic!("expected UnknownBeliefRef, got {other:?}"),
    }

    // Refusal face 2: a wrong-domain pointer refuses (grammar gate —
    // only `belief.*` may ride `belief_ref`).
    let err = create_edge(
        &store,
        &id("rel.edge.bad-domain"),
        "wrong-domain pointer",
        &alpha,
        &beta,
        true,
        "ally",
        None,
        "player",
        None,
        Some(&id("char.npc.alpha")),
        &[],
    )
    .expect_err("non-belief belief_ref must refuse");
    assert!(matches!(err, EdgeError::BadBeliefRef { .. }), "got {err:?}");

    // Refusal face 3: endpoint liveness — an unknown char endpoint
    // refuses (cross-module pointers resolve or refuse, §4.2).
    let err = create_edge(
        &store,
        &id("rel.edge.ghost"),
        "ghost endpoint",
        &id("char.npc.ghost"),
        &beta,
        true,
        "ally",
        None,
        "player",
        None,
        None,
        &[],
    )
    .expect_err("unknown endpoint must refuse");
    assert!(
        matches!(err, EdgeError::UnknownEndpoint { .. }),
        "got {err:?}"
    );

    // --- §4.3 cohesion seam (brief D8(c)) -----------------------------------
    // The org side of the seam: `CohesionInputs.rep` refs resolve
    // against the LIVE rep table (T4 flip). A live rep ref is
    // accepted and `get_org` reads the ref back intact (stable id).
    create_rep(
        &store,
        &id("rep.fame.cohesion"),
        &alpha,
        &faction,
        Visibility::Player,
    )
    .expect("create rep for cohesion");
    let cohesive = id("org.faction.cohesive");
    create_org(
        &store,
        &cohesive,
        "faction",
        OrgProvenance::Campaign,
        None,
        "Cohesive faction",
        "Fixture org with a live cohesion rep ref.",
        None,
        "player",
        &OrgStructure::default(),
        &[],
        &CohesionInputs {
            rep: vec![id("rep.fame.cohesion")],
            ..Default::default()
        },
        "stable",
    )
    .expect("org with live cohesion rep ref");
    let back = get_org(&store, &cohesive, None)
        .expect("get org")
        .expect("org present");
    assert_eq!(
        back.cohesion_inputs
            .rep
            .iter()
            .map(|r| r.as_str())
            .collect::<Vec<_>>(),
        vec!["rep.fame.cohesion"],
        "cohesion rep ref round-trips as the stable id"
    );

    // Refusal face: a GHOST `rep.*` ref refuses with the NAMED
    // error (grammar-first, liveness-last — orgs/dal.rs UnknownRepRef).
    let err = create_org(
        &store,
        &id("org.faction.ghostrep"),
        "faction",
        OrgProvenance::Campaign,
        None,
        "Ghost-rep faction",
        "Fixture org with a dangling cohesion rep ref.",
        None,
        "player",
        &OrgStructure::default(),
        &[],
        &CohesionInputs {
            rep: vec![id("rep.fame.nope")],
            ..Default::default()
        },
        "stable",
    )
    .expect_err("ghost rep ref must refuse");
    match err {
        OrgError::UnknownRepRef { rep_ref, .. } => {
            assert_eq!(rep_ref, "rep.fame.nope");
        }
        other => panic!("expected UnknownRepRef, got {other:?}"),
    }
}

// --- Pin 7: No simulation (§5.5 L1010-1013) ---------------------------------------

/// §5.5 "No simulation" bullet: the engine ships NO simulation loop —
/// clocks, deadline status, and standing are pure DERIVED views over
/// stored state (0008-D3), recomputed on read from the chronicle log
/// against INJECTED parameters (no wall clock, tension T5/AC7).
///
/// Mechanism pinned (two faces):
/// 1. SOURCE CENSUS (D9): the five narrative module trees
///    (`src/{threads,beliefs,reputation,arcs,chronicle}`) declare NO
///    `tick`/`advance`/`simulate` function — the simulation entry
///    points do not exist on the engine surface at all.
/// 2. PURITY: `deadline_status` is a pure function of (thread,
///    injected day) — repeated calls are equal and the status flips
///    ONLY with the injected day; `standing_of`/`thread_clock` are
///    pure reads — repeated calls are equal and the values change
///    ONLY when the chronicle log changes (two `chronicle::append`
///    deltas move standing 4 → 3; a progress append moves the clock
///    0 → 1); list/get/read calls never mutate the log (row counts
///    unchanged across every read surface).
///
/// Non-vacuity: a stored counter or a hidden advance step fails the
/// purity faces (a repeat call after a log mutation without an append
/// would return a stale value; a tick fn would fail the census); an
/// impure read fails the row-count probe.
#[test]
fn no_simulation_pure_derived_views_only() {
    // --- Face 1: source census — no simulation entry points exist. ---
    let mut scanned = 0usize;
    for dir in ["threads", "beliefs", "reputation", "arcs", "chronicle"] {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join(dir);
        assert!(root.is_dir(), "{dir} module tree missing");
        let mut in_dir = 0usize;
        for entry in fs::read_dir(&root).expect("read module dir") {
            let path = entry.expect("dir entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let text = fs::read_to_string(&path).expect("read module source");
            for needle in ["fn tick", "fn advance", "fn simulate"] {
                assert!(
                    !text.contains(needle),
                    "{} declares a simulation entry point ({needle}) — §5.5 forbids it",
                    path.display()
                );
            }
            scanned += 1;
            in_dir += 1;
        }
        assert!(in_dir > 0, "{dir} tree scanned no files (vacuous census)");
    }
    assert!(
        scanned >= 20,
        "census must cover the module trees, scanned {scanned}"
    );

    // --- Face 2: purity — derived views are pure over stored state. ---
    let tmp = TempStore::new("nosim");
    let store = tmp.create();
    let npc = seed_char(&store, "char.npc.alpha", "Alpha");
    let faction = seed_org(&store, "org.faction.alpha", "Alpha faction");

    create_thread(
        &store,
        &id("thread.main.x"),
        &ThreadStatus::Open,
        &[ObjectiveCondition::Pred(id("pred.state.alpha"))],
        &npc,
        std::slice::from_ref(&npc),
        3,
        Some(ThreadDeadline::Scheduled {
            day: Date::try_from_day_number(10).expect("day 10"),
            window_start: None,
            window_end: None,
        }),
        Visibility::Player,
    )
    .expect("create thread");
    create_belief(
        &store,
        &id("belief.knowledge.purity"),
        &BeliefSubject::Char(npc.clone()),
        &faction,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("create belief");
    create_rep(
        &store,
        &id("rep.fame.x"),
        &npc,
        &faction,
        Visibility::Player,
    )
    .expect("create rep");

    // The evidence target for the delta payloads (a live chronicle row).
    chronicle_append(
        &store,
        &rec("p-pure", 0, "beat.note", json!({ "note": "purity seed" })),
    )
    .expect("append beat record");

    // deadline_status: PURE over (thread, injected day) — the deadline
    // day itself is on-track; only the injected day flips it.
    let t = id("thread.main.x");
    let on_track = deadline_status(&store, &t, 10).expect("status");
    assert_eq!(on_track, Some(DeadlineStatus::OnTrack));
    assert_eq!(
        deadline_status(&store, &t, 10).expect("status"),
        on_track,
        "pure: same inputs → same result on repeat"
    );
    assert_eq!(
        deadline_status(&store, &t, 11).expect("status"),
        Some(DeadlineStatus::Overdue),
        "derived from the INJECTED day (day 10 deadline, no window)"
    );

    // standing/clock start empty-neutral and PURE: repeats are equal.
    let s0 = standing_of(&store, &id("rep.fame.x")).expect("standing");
    assert_eq!(s0.standing, 0, "empty-neutral");
    assert_eq!(
        standing_of(&store, &id("rep.fame.x"))
            .expect("standing")
            .standing,
        s0.standing,
        "pure: repeat equal"
    );
    let c0 = thread_clock(&store, &t).expect("clock");
    assert_eq!(c0.filled, 0);
    assert_eq!(thread_clock(&store, &t).expect("clock").filled, c0.filled);

    // The views move ONLY when the log moves: two honest deltas
    // (+4, -1) through the real append boundary → standing 3.
    for (step, delta) in [(1usize, 4i64), (2, -1)] {
        chronicle_append(
            &store,
            &rec(
                "p-pure",
                step,
                "rep.standing",
                json!({
                    "rep": "rep.fame.x",
                    "delta": delta,
                    "evidence": { "pass_id": "p-pure", "step_seq": 0 },
                    "provenance": "observed",
                }),
            ),
        )
        .expect("append rep.standing delta");
    }
    let s1 = standing_of(&store, &id("rep.fame.x")).expect("standing");
    assert_eq!(s1.standing, 3, "derived from the log — no simulation step");
    assert_eq!(s1.segments.len(), 2);

    append_thread_progress(
        &store,
        &rec(
            "p-pure",
            3,
            "thread.progress",
            json!({
                "thread": "thread.main.x",
                "segments": 1,
                "evidence": "p-pure#3",
            }),
        ),
    )
    .expect("append progress");
    assert_eq!(thread_clock(&store, &t).expect("clock").filled, 1);

    // Reads never mutate: every list/get/read surface leaves the log
    // byte-identical (row counts unchanged).
    let before = count_rows(&store, "chronicle");
    assert_eq!(before, 4, "fixture seeded exactly the four log mutations");
    let _ = list_beliefs(&store, None).expect("list beliefs");
    let _ = serious_tavern::threads::list_threads(&store, None).expect("list threads");
    let _ = list_by_faction(&store, &faction, None).expect("list reps");
    let _ = get_thread(&store, &t, None).expect("get thread");
    let _ = get_rep(&store, &id("rep.fame.x"), None).expect("get rep");
    let _ = standing_of(&store, &id("rep.fame.x")).expect("standing");
    let _ = thread_clock(&store, &t).expect("clock");
    let _ = deadline_status(&store, &t, 9).expect("status");
    assert_eq!(
        count_rows(&store, "chronicle"),
        before,
        "read surfaces are pure — the log is untouched"
    );
}
