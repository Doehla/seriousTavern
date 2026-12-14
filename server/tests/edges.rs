//! T3 integration suite (§4.2, task 0007): typed relationship edges —
//! plain-SQL graph tables (D1), write-time gates (D2), the dated
//! evolution history, visibility-filtered reads (§1.6), the
//! recursive-CTE traversal (D4/§6.3 SqliteGraph pattern), retirement via
//! tombstone (§1.8), and the two-pass dangling report (§1.2, retired ≠
//! missing). Every error path is a NAMED error.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use doltlite::Value;
use serde_json::json;

use serious_tavern::beliefs::{BeliefStance, BeliefSubject, create_belief, retire_belief};
use serious_tavern::characters::{Provenance, create_character};
use serious_tavern::edges::{
    EdgeError, EdgeFilter, create_edge, dangling_report, ensure_tables, evolution_for_edge,
    get_edge, list_edges, retire_edge, traverse_from, update_edge,
};
use serious_tavern::ids::EntityId;
use serious_tavern::store::Store;
use serious_tavern::tombstone;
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
            "st-edges-{}-{}-{}.doltlite",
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
    EntityId::parse(raw).expect("valid edge id")
}

/// Seed one campaign character (endpoint fixture — char endpoints gate
/// at write, so every char ref needs a live row).
fn seed_char(store: &Store, raw: &str, label: &str) -> EntityId {
    let cid = id(raw);
    create_character(
        store,
        &cid,
        "npc",
        Provenance::Campaign,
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

/// Scope fixture for `scope_ref` (§3.3 — write-gated to live instances).
fn scope_fixture(store: &Store) {
    store
        .declare_scope_kind("region", None, "Continents and large lands")
        .expect("scope kind");
    store
        .declare_scope_instance("scope.region.theland", "region", None, "The Land")
        .expect("scope instance");
}

/// Seed an edge through the full gated surface (D2), with sensible
/// defaults; callers override what a case exercises.
#[allow(clippy::too_many_arguments)]
fn seed_edge(
    store: &Store,
    edge: &str,
    from: &EntityId,
    to: &EntityId,
    directed: bool,
    kind: &str,
    strength: Option<i64>,
    visibility: &str,
    scope_ref: Option<&EntityId>,
    belief_ref: Option<&EntityId>,
    believed_by: &[EntityId],
) {
    create_edge(
        store,
        &id(edge),
        &format!("label-{edge}"),
        from,
        to,
        directed,
        kind,
        strength,
        visibility,
        scope_ref,
        belief_ref,
        believed_by,
    )
    .expect("seed edge");
}

/// Seed an edge row directly (bypassing the create gates — characters
/// `seed_dangling_row` precedent) so its refs dangle. `belief_ref` is
/// raw too: the create gate (0008-T3 D4) refuses nonexistent beliefs, so
/// a never-existing belief_ref can ONLY enter via this raw path.
fn seed_raw_edge(
    store: &Store,
    edge: &str,
    from: &str,
    to: &str,
    scope_ref: Option<&str>,
    belief_ref: Option<&str>,
) {
    let witnesses = serde_json::Value::Array(Vec::new());
    store
        .query(
            "INSERT INTO edges \
             (id, label, from_id, to_id, directed, kind, strength, visibility, \
              scope_ref, belief_ref, believed_by) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                Value::Text(id(edge).as_str().to_string()),
                Value::Text("raw".to_string()),
                Value::Text(from.to_string()),
                Value::Text(to.to_string()),
                Value::Integer(0),
                Value::Text("family".to_string()),
                Value::Null,
                Value::Text("player".to_string()),
                scope_ref
                    .map(|s| Value::Text(s.to_string()))
                    .unwrap_or(Value::Null),
                belief_ref
                    .map(|s| Value::Text(s.to_string()))
                    .unwrap_or(Value::Null),
                Value::Text(witnesses.to_string()),
            ],
        )
        .expect("seed raw edge");
}

// --- area 1: CRUD round-trip + filters + visibility (D5.1) ----------------------

#[test]
fn crud_roundtrip_and_filters() {
    let tmp = TempStore::new("crud");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");
    scope_fixture(&store);
    let scope = id("scope.region.theland");
    let guild = id("org.faction.guild");

    // The belief_ref is existence-gated at create (0008-T3 D4): seed a
    // live belief for the edge to reference (the round-trip assertion
    // below stays — the seam now resolves against belief RECORDS).
    create_belief(
        &store,
        &id("belief.conviction.trust"),
        &BeliefSubject::Char(bob.clone()),
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("seed belief");

    // The guild is an ungated WITNESS (never write-gated — T3 ruling),
    // so no org row is needed; org ENDPOINT refs are write-gated (T4).
    seed_edge(
        &store,
        "rel.edge.alice-bob",
        &alice,
        &bob,
        true,
        "ally",
        Some(4),
        "player",
        Some(&scope),
        Some(&id("belief.conviction.trust")),
        &[alice.clone(), guild.clone()],
    );
    seed_edge(
        &store,
        "rel.edge.bob-alice-trade",
        &bob,
        &alice,
        false,
        "trade",
        None,
        "gm",
        None,
        None,
        &[],
    );

    // Round-trip: every stored field survives the read path.
    let got = get_edge(&store, &id("rel.edge.alice-bob"), None)
        .expect("get")
        .expect("present");
    assert_eq!(got.id, id("rel.edge.alice-bob"));
    assert_eq!(got.label, "label-rel.edge.alice-bob");
    assert_eq!(got.from_id, alice);
    assert_eq!(got.to_id, bob);
    assert!(got.directed);
    assert_eq!(got.kind, "ally");
    assert_eq!(got.strength, Some(4));
    assert_eq!(got.visibility, Visibility::Player);
    assert_eq!(got.scope_ref, Some(scope.clone()));
    assert_eq!(got.belief_ref, Some(id("belief.conviction.trust")));
    assert_eq!(got.believed_by, vec![alice.clone(), guild]);

    // Unknown id = Ok(None), not an error.
    assert!(
        get_edge(&store, &id("rel.edge.nosuch"), None)
            .expect("get unknown")
            .is_none()
    );

    // ORDER BY id determinism + filter surface.
    let all = list_edges(&store, &EdgeFilter::default(), None).expect("list");
    assert_eq!(
        all.iter().map(|e| e.id.clone()).collect::<Vec<_>>(),
        vec![id("rel.edge.alice-bob"), id("rel.edge.bob-alice-trade")]
    );
    let by_kind = list_edges(
        &store,
        &EdgeFilter {
            kind: Some("trade".to_string()),
            ..Default::default()
        },
        None,
    )
    .expect("list by kind");
    assert_eq!(by_kind.len(), 1);
    assert_eq!(by_kind[0].id, id("rel.edge.bob-alice-trade"));
    let by_scope = list_edges(
        &store,
        &EdgeFilter {
            scope_ref: Some(scope.clone()),
            ..Default::default()
        },
        None,
    )
    .expect("list by scope");
    assert_eq!(by_scope.len(), 1);
    assert_eq!(by_scope[0].id, id("rel.edge.alice-bob"));
    // Endpoint filter matches from OR to (both edges touch alice AND bob).
    let by_endpoint = list_edges(
        &store,
        &EdgeFilter {
            endpoint: Some(alice.clone()),
            ..Default::default()
        },
        None,
    )
    .expect("list by endpoint");
    assert_eq!(by_endpoint.len(), 2);
    let other = seed_char(&store, "char.npc.carol", "Carol");
    let by_endpoint_none = list_edges(
        &store,
        &EdgeFilter {
            endpoint: Some(other),
            ..Default::default()
        },
        None,
    )
    .expect("list by endpoint none");
    assert!(by_endpoint_none.is_empty());

    // ensure_tables is idempotent (re-run on every create/open).
    ensure_tables(&store).expect("re-run ensure_tables");
}

#[test]
fn visibility_gm_vs_player() {
    let tmp = TempStore::new("visibility");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");

    seed_edge(
        &store,
        "rel.edge.public-pact",
        &alice,
        &bob,
        false,
        "pact",
        None,
        "player",
        None,
        None,
        &[],
    );
    seed_edge(
        &store,
        "rel.edge.hidden-deal",
        &alice,
        &bob,
        false,
        "deal",
        None,
        "gm",
        None,
        None,
        &[],
    );

    // GM view (None) sees everything.
    let gm = list_edges(&store, &EdgeFilter::default(), None).expect("gm list");
    assert_eq!(gm.len(), 2);
    assert!(
        get_edge(&store, &id("rel.edge.hidden-deal"), None)
            .expect("gm get")
            .is_some()
    );
    // Player audience hides the gm-tagged edge (count assertion — nothing
    // secret by omission: the row exists, the layer filters, §1.6).
    let player =
        list_edges(&store, &EdgeFilter::default(), Some(Visibility::Player)).expect("player list");
    assert_eq!(player.len(), 1);
    assert_eq!(player[0].id, id("rel.edge.public-pact"));
    assert!(
        get_edge(
            &store,
            &id("rel.edge.hidden-deal"),
            Some(Visibility::Player)
        )
        .expect("player get")
        .is_none()
    );
    // believed_by is per-witness KNOWLEDGE — never filtered by audience
    // at this layer (orthogonal to visibility, §4.2): a player-audience
    // edge keeps its full witness list.
    let witnesses = vec![alice.clone()];
    seed_edge(
        &store,
        "rel.edge.witnessed",
        &alice,
        &bob,
        false,
        "pact",
        None,
        "player",
        None,
        None,
        &witnesses,
    );
    let public = get_edge(&store, &id("rel.edge.witnessed"), Some(Visibility::Player))
        .expect("get")
        .expect("present");
    assert_eq!(public.believed_by, witnesses);
}

// --- area 2: evolution history (D5.2) ---------------------------------------------

#[test]
fn evolution_history() {
    let tmp = TempStore::new("evolution");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");
    seed_edge(
        &store,
        "rel.edge.drift",
        &alice,
        &bob,
        false,
        "ally",
        Some(3),
        "player",
        None,
        None,
        &[],
    );
    let edge = id("rel.edge.drift");

    // Both fields change in one dated update: one evolution row per
    // changed field, ordered by seq, current columns reflect latest.
    update_edge(&store, &edge, 5, Some("sworn"), Some(7)).expect("update both");
    let current = get_edge(&store, &edge, None)
        .expect("get")
        .expect("present");
    assert_eq!(current.kind, "sworn");
    assert_eq!(current.strength, Some(7));
    let history = evolution_for_edge(&store, &edge).expect("history");
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].seq, 1);
    assert_eq!(history[0].day, 5);
    assert_eq!(history[0].kind, Some("sworn".to_string()));
    assert_eq!(history[0].strength, None);
    assert_eq!(history[1].seq, 2);
    assert_eq!(history[1].day, 5);
    assert_eq!(history[1].kind, None);
    assert_eq!(history[1].strength, Some(7));

    // A later single-field update appends under a fresh seq; history is
    // queryable by day (§4.2 "ties drift and decay").
    update_edge(&store, &edge, 9, None, Some(2)).expect("update strength");
    let history = evolution_for_edge(&store, &edge).expect("history");
    assert_eq!(history.len(), 3);
    assert_eq!(history[2].seq, 3);
    assert_eq!(history[2].day, 9);
    assert_eq!(history[2].strength, Some(2));
    let day5: Vec<_> = history.iter().filter(|e| e.day == 5).collect();
    assert_eq!(day5.len(), 2);

    // COALESCE persistence: the strength-only update (day 9) left the
    // untouched `kind` at its current value ("sworn"), never set to
    // NULL — re-read the current row to prove it directly.
    let after = get_edge(&store, &edge, None)
        .expect("get")
        .expect("present");
    assert_eq!(after.kind, "sworn");
    assert_eq!(after.strength, Some(2));

    // Both-None update = named NoChange (an evolution row requires at
    // least one dated change); unknown edge = named UnknownEdge; bad
    // kind grammar refuses like at create.
    assert!(matches!(
        update_edge(&store, &edge, 10, None, None),
        Err(EdgeError::NoChange { .. })
    ));
    assert!(matches!(
        update_edge(&store, &id("rel.edge.nosuch"), 10, Some("x"), None),
        Err(EdgeError::UnknownEdge { .. })
    ));
    assert!(matches!(
        update_edge(&store, &edge, 10, Some("Bad Kind"), None),
        Err(EdgeError::BadKind { .. })
    ));
    // Unknown edge history = empty vec, not an error.
    assert!(
        evolution_for_edge(&store, &id("rel.edge.nosuch"))
            .expect("history unknown")
            .is_empty()
    );
}
// --- area 3: recursive-CTE traversal (D5.3) --------------------------------------

#[test]
fn traversal_family_chain_kind_and_depth() {
    let tmp = TempStore::new("traverse-family");
    let store = tmp.create();
    let root = seed_char(&store, "char.npc.root", "Root");
    let c1 = seed_char(&store, "char.npc.c1", "C1");
    let c2 = seed_char(&store, "char.npc.c2", "C2");
    let c3 = seed_char(&store, "char.npc.c3", "C3");
    seed_edge(
        &store,
        "rel.edge.root-c1",
        &root,
        &c1,
        false,
        "family",
        None,
        "player",
        None,
        None,
        &[],
    );
    seed_edge(
        &store,
        "rel.edge.c1-c2",
        &c1,
        &c2,
        false,
        "family",
        None,
        "player",
        None,
        None,
        &[],
    );
    seed_edge(
        &store,
        "rel.edge.c1-c3",
        &c1,
        &c3,
        false,
        "trade",
        None,
        "player",
        None,
        None,
        &[],
    );

    // Full walk: depth = hop distance from root (the seed row carries no
    // edge and drops out), depth-ordered then edge-id-ordered.
    let rows = traverse_from(&store, &root, None, 10, false).expect("traverse");
    assert_eq!(
        rows.iter()
            .map(|r| (r.depth, r.edge_id.as_str().to_string()))
            .collect::<Vec<_>>(),
        vec![
            (1, "rel.edge.root-c1".to_string()),
            (2, "rel.edge.c1-c2".to_string()),
            (2, "rel.edge.c1-c3".to_string()),
        ]
    );
    // Edges-only rows: endpoints are derivable, direction-agnostic.
    assert_eq!(rows[0].from_id, root);
    assert_eq!(rows[0].to_id, c1);
    assert_eq!(rows[0].kind, "family");

    // Kind whitelist in the recursive step.
    let family = vec!["family".to_string()];
    let rows = traverse_from(&store, &root, Some(&family), 10, false).expect("traverse family");
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| r.kind == "family"));
    // Empty whitelist matches nothing (short-circuit, no `IN ()` SQL).
    assert!(
        traverse_from(&store, &root, Some(&[]), 10, false)
            .expect("traverse empty kinds")
            .is_empty()
    );

    // max_depth hard bound: depth < max_depth in the recursive step —
    // bound 1 admits only first-hop edges (depth 1), bound 0 nothing.
    let rows = traverse_from(&store, &root, None, 1, false).expect("traverse bounded");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].depth, 1);
    let rows = traverse_from(&store, &root, None, 0, false).expect("traverse zero");
    assert!(rows.is_empty());
}

#[test]
fn traversal_cycle_protection() {
    let tmp = TempStore::new("traverse-cycle");
    let store = tmp.create();
    let a = seed_char(&store, "char.npc.a", "A");
    let b = seed_char(&store, "char.npc.b", "B");
    let x = seed_char(&store, "char.npc.x", "X");
    // a->b->a shape: node AND edge path accumulation must terminate.
    seed_edge(
        &store,
        "rel.edge.ab",
        &a,
        &b,
        false,
        "family",
        None,
        "player",
        None,
        None,
        &[],
    );
    seed_edge(
        &store,
        "rel.edge.ba",
        &b,
        &a,
        false,
        "family",
        None,
        "player",
        None,
        None,
        &[],
    );
    // Self-loop: finite even without a second edge.
    seed_edge(
        &store,
        "rel.edge.self-loop",
        &x,
        &x,
        true,
        "family",
        None,
        "player",
        None,
        None,
        &[],
    );

    let first = traverse_from(&store, &a, None, 10, false).expect("traverse cycle");
    let second = traverse_from(&store, &a, None, 10, false).expect("traverse cycle again");
    assert_eq!(first, second); // deterministic across runs
    // BOTH ab and ba are first-hop edges from `a` (distinct edges, each
    // touching a) — depth 1, edge-id-ordered. From `b`, returning to `a`
    // revisits a path node: the node-path guard stops the a->b->a walk —
    // finite, no loop (the epath guard separately forbids edge reuse).
    assert_eq!(first.len(), 2);
    assert_eq!(first[0].edge_id, id("rel.edge.ab"));
    assert_eq!(first[1].edge_id, id("rel.edge.ba"));
    // Self-loop at the root: the next node IS the seeded path root, so
    // the node-path guard skips it — a self-loop adds no reachability.
    let loops = traverse_from(&store, &x, None, 10, false).expect("traverse self-loop");
    assert!(loops.is_empty());
}

#[test]
fn traversal_respect_direction() {
    let tmp = TempStore::new("traverse-direction");
    let store = tmp.create();
    let v1 = seed_char(&store, "char.npc.v1", "V1");
    let v2 = seed_char(&store, "char.npc.v2", "V2");
    let v3 = seed_char(&store, "char.npc.v3", "V3");
    let s1 = seed_char(&store, "char.npc.s1", "S1");
    let s2 = seed_char(&store, "char.npc.s2", "S2");
    // Directed vassal->liege chain: v1 -> v2 -> v3.
    seed_edge(
        &store,
        "rel.edge.v1-v2",
        &v1,
        &v2,
        true,
        "vassal",
        None,
        "player",
        None,
        None,
        &[],
    );
    seed_edge(
        &store,
        "rel.edge.v2-v3",
        &v2,
        &v3,
        true,
        "vassal",
        None,
        "player",
        None,
        None,
        &[],
    );
    // Symmetric peer edge: traversable both ways regardless of the flag.
    seed_edge(
        &store,
        "rel.edge.s1-s2",
        &s1,
        &s2,
        false,
        "peer",
        None,
        "player",
        None,
        None,
        &[],
    );

    // Along the arrows from v1: both edges reachable outgoing-only.
    let out = traverse_from(&store, &v1, None, 10, true).expect("outgoing");
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].edge_id, id("rel.edge.v1-v2"));
    assert_eq!(out[1].edge_id, id("rel.edge.v2-v3"));
    // Backwards from v3 with the flag: the directed edge's `from_id` is
    // not the current node — arrows are not walked against.
    assert!(
        traverse_from(&store, &v3, None, 10, true)
            .expect("backwards")
            .is_empty()
    );
    // Default (no flag): ANY edge touching the current node, either way.
    let both = traverse_from(&store, &v3, None, 10, false).expect("both ways");
    assert_eq!(both.len(), 2);
    // Symmetric edges stay traversable with the flag (directed = 0).
    let peer = traverse_from(&store, &s1, None, 10, true).expect("peer");
    assert_eq!(peer.len(), 1);
    assert_eq!(peer[0].edge_id, id("rel.edge.s1-s2"));
}

// --- area 4: retirement + dangling report (D5.4) ------------------------------------

#[test]
fn retirement_and_dangling() {
    let tmp = TempStore::new("retire-dangling");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");
    let carol = seed_char(&store, "char.npc.carol", "Carol");
    let dave = seed_char(&store, "char.npc.dave", "Dave");
    let eve = seed_char(&store, "char.npc.eve", "Eve");

    // Retirement: row gone, tombstone present with the recorded reason.
    seed_edge(
        &store,
        "rel.edge.alice-bob",
        &alice,
        &bob,
        false,
        "ally",
        None,
        "player",
        None,
        None,
        &[],
    );
    let edge = id("rel.edge.alice-bob");
    retire_edge(&store, &edge, "obsolete").expect("retire");
    assert!(
        get_edge(&store, &edge, None)
            .expect("get retired")
            .is_none()
    );
    assert_eq!(
        tombstone::get(&store, &edge).expect("tombstone").as_deref(),
        Some("obsolete")
    );
    // Retired edges are absent from traversal (row deleted — traversal
    // never resurrects them, D4): alice's only edge was the retired one.
    assert!(
        traverse_from(&store, &alice, None, 10, false)
            .expect("traverse after retire")
            .is_empty()
    );
    // Unknown edge refuses and mints NO tombstone (a ref to a
    // never-existent id must classify Missing, never Retired — §1.2).
    let ghost = id("rel.edge.ghost");
    assert!(matches!(
        retire_edge(&store, &ghost, "nope"),
        Err(EdgeError::UnknownEdge { .. })
    ));
    assert!(
        tombstone::get(&store, &ghost)
            .expect("tombstone ghost")
            .is_none()
    );

    // Dangling report: retired endpoint -> Retired; never-seen endpoint
    // and scope ref -> Missing; live endpoints absent; retired ≠ missing.
    seed_edge(
        &store,
        "rel.edge.alice-carol",
        &alice,
        &carol,
        false,
        "ally",
        None,
        "player",
        None,
        None,
        &[],
    );
    seed_edge(
        &store,
        "rel.edge.dave-eve",
        &dave,
        &eve,
        false,
        "ally",
        None,
        "player",
        None,
        None,
        &[],
    );
    // Belief seam refs are existence-gated at create and REPORTED
    // (0008-T3 D4 — the old exclusion is REMOVED): live beliefs back
    // the gated edges; a raw edge carries a never-existing belief
    // (missing), and a belief retired after edge creation yields
    // retired ≠ missing.
    create_belief(
        &store,
        &id("belief.conviction.trust"),
        &BeliefSubject::Char(bob.clone()),
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("seed belief trust");
    create_belief(
        &store,
        &id("belief.conviction.doubt"),
        &BeliefSubject::Char(bob.clone()),
        &alice,
        BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("seed belief doubt");
    seed_edge(
        &store,
        "rel.edge.believed",
        &alice,
        &bob,
        false,
        "ally",
        None,
        "player",
        None,
        Some(&id("belief.conviction.trust")),
        &[],
    );
    seed_edge(
        &store,
        "rel.edge.doubting",
        &alice,
        &bob,
        false,
        "ally",
        None,
        "player",
        None,
        Some(&id("belief.conviction.doubt")),
        &[],
    );
    retire_belief(&store, &id("belief.conviction.doubt")).expect("retire belief");
    serious_tavern::characters::retire_character(&store, &carol, "dead end").expect("retire char");
    seed_raw_edge(
        &store,
        "rel.edge.ghost-link",
        "char.npc.ghost",
        "char.npc.alice",
        None,
        None,
    );
    seed_raw_edge(
        &store,
        "rel.edge.ghost-scope",
        "char.npc.alice",
        "char.npc.bob",
        Some("scope.region.nowhere"),
        None,
    );
    seed_raw_edge(
        &store,
        "rel.edge.ghost-belief",
        "char.npc.alice",
        "char.npc.bob",
        None,
        Some("belief.conviction.ghost"),
    );

    let report = dangling_report(&store).expect("report");
    let rendered = report.render();
    assert!(
        rendered.contains("- char.npc.carol: retired\n"),
        "{rendered}"
    );
    assert!(
        rendered.contains("- char.npc.ghost: missing\n"),
        "{rendered}"
    );
    assert!(
        rendered.contains("- scope.region.nowhere: missing\n"),
        "{rendered}"
    );
    // Belief refs join the report (0008-T3 D4): never-existing →
    // missing; retired-after-create → retired (retired ≠ missing);
    // the live belief never appears.
    assert!(
        rendered.contains("- belief.conviction.ghost: missing\n"),
        "{rendered}"
    );
    assert!(
        rendered.contains("- belief.conviction.doubt: retired\n"),
        "{rendered}"
    );
    // Live endpoints never appear; the live belief never appears.
    assert!(!rendered.contains("char.npc.alice"));
    assert!(!rendered.contains("char.npc.dave"));
    assert!(!rendered.contains("char.npc.eve"));
    assert!(!rendered.contains("belief.conviction.trust"));
    // Byte-deterministic across runs (§1.2 two-pass report contract).
    let again = dangling_report(&store).expect("report again");
    assert_eq!(again.render(), rendered);
}

// --- area 5: named rejections (D5.5) ---------------------------------------------------

#[test]
fn named_rejections() {
    let tmp = TempStore::new("rejections");
    let store = tmp.create();
    let alice = seed_char(&store, "char.npc.alice", "Alice");
    let bob = seed_char(&store, "char.npc.bob", "Bob");
    scope_fixture(&store);

    // Bad id domain (not `rel.*`).
    assert!(matches!(
        create_edge(
            &store,
            &id("char.npc.alice"),
            "l",
            &alice,
            &bob,
            false,
            "ally",
            None,
            "player",
            None,
            None,
            &[]
        ),
        Err(EdgeError::BadDomain { .. })
    ));
    // Bad id kind segment (not `rel.edge.*`).
    assert!(matches!(
        create_edge(
            &store,
            &id("rel.bond.alice"),
            "l",
            &alice,
            &bob,
            false,
            "ally",
            None,
            "player",
            None,
            None,
            &[]
        ),
        Err(EdgeError::BadKindSegment { .. })
    ));
    // Bad kind grammar (uppercase — registered data is grammar-checked,
    // never hard-coded, but the §1.2 word-segment grammar still applies).
    assert!(matches!(
        create_edge(
            &store,
            &id("rel.edge.bad-kind"),
            "l",
            &alice,
            &bob,
            false,
            "Ally",
            None,
            "player",
            None,
            None,
            &[]
        ),
        Err(EdgeError::BadKind { .. })
    ));
    // Bad visibility string (not `gm`/`player`).
    assert!(matches!(
        create_edge(
            &store,
            &id("rel.edge.bad-vis"),
            "l",
            &alice,
            &bob,
            false,
            "ally",
            None,
            "secret",
            None,
            None,
            &[]
        ),
        Err(EdgeError::BadVisibility { .. })
    ));
    // Unknown char endpoint (grammar fine, no live row).
    assert!(matches!(
        create_edge(
            &store,
            &id("rel.edge.bad-endpoint"),
            "l",
            &id("char.npc.ghost"),
            &bob,
            false,
            "ally",
            None,
            "player",
            None,
            None,
            &[]
        ),
        Err(EdgeError::UnknownEndpoint { .. })
    ));
    // Bad endpoint domain (not char.*/org.*).
    assert!(matches!(
        create_edge(
            &store,
            &id("rel.edge.bad-domain"),
            "l",
            &id("rule.tracker.hp"),
            &bob,
            false,
            "ally",
            None,
            "player",
            None,
            None,
            &[]
        ),
        Err(EdgeError::BadEndpoint { .. })
    ));
    // Bad scope_ref domain / unknown scope instance.
    assert!(matches!(
        create_edge(
            &store,
            &id("rel.edge.bad-scope-domain"),
            "l",
            &alice,
            &bob,
            false,
            "ally",
            None,
            "player",
            Some(&id("char.npc.alice")),
            None,
            &[]
        ),
        Err(EdgeError::BadScopeRef { .. })
    ));
    assert!(matches!(
        create_edge(
            &store,
            &id("rel.edge.bad-scope"),
            "l",
            &alice,
            &bob,
            false,
            "ally",
            None,
            "player",
            Some(&id("scope.region.nowhere")),
            None,
            &[]
        ),
        Err(EdgeError::UnknownScopeRef { .. })
    ));
    // Bad belief_ref domain (grammar first — liveness is
    // UnknownBeliefRef, 0008-T3 D4).
    assert!(matches!(
        create_edge(
            &store,
            &id("rel.edge.bad-belief"),
            "l",
            &alice,
            &bob,
            false,
            "ally",
            None,
            "player",
            None,
            Some(&id("char.npc.alice")),
            &[]
        ),
        Err(EdgeError::BadBeliefRef { .. })
    ));
    // Well-formed but nonexistent belief_ref: grammar fine, no live
    // belief row (0008-T3 D4 — create-only existence gate; a retired
    // belief also refuses here — a tombstoned id is not in `beliefs`).
    assert!(matches!(
        create_edge(
            &store,
            &id("rel.edge.ghost-belief"),
            "l",
            &alice,
            &bob,
            false,
            "ally",
            None,
            "player",
            None,
            Some(&id("belief.conviction.ghost")),
            &[]
        ),
        Err(EdgeError::UnknownBeliefRef { .. })
    ));
    // Bad witness domain (char witness existence is NOT write-gated —
    // dangling-report territory only — but the grammar is).
    assert!(matches!(
        create_edge(
            &store,
            &id("rel.edge.bad-witness"),
            "l",
            &alice,
            &bob,
            false,
            "ally",
            None,
            "player",
            None,
            None,
            &[id("rule.tracker.hp")]
        ),
        Err(EdgeError::BadWitness { .. })
    ));
    // Duplicate id (after a successful create).
    seed_edge(
        &store,
        "rel.edge.dup",
        &alice,
        &bob,
        false,
        "ally",
        None,
        "player",
        None,
        None,
        &[],
    );
    assert!(matches!(
        create_edge(
            &store,
            &id("rel.edge.dup"),
            "l",
            &alice,
            &bob,
            false,
            "ally",
            None,
            "player",
            None,
            None,
            &[]
        ),
        Err(EdgeError::DuplicateEdge { .. })
    ));
    // Rejections leave no partial rows behind.
    let all = list_edges(&store, &EdgeFilter::default(), None).expect("list");
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].id, id("rel.edge.dup"));
}
