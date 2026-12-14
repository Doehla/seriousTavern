//! T9 integration suite (§4.7 expressiveness check): one non-vacuous pin
//! per §4.7 bullet (game_system.md L751–781) — ids, layering, storage,
//! history, visibility, rule interlock — against the §4 entity store
//! surfaces (characters/orgs/items/edges/chronicle) materialized through
//! `create_story`.
//!
//! TESTS-ONLY ticket: no src edits. Every pin asserts the §4.7 claim "no
//! parallel mechanisms" by pinning the ONE mechanism that carries it;
//! non-vacuity is argued in each test doc comment (QA mutation reasoning:
//! the named mechanism's removal breaks the assertion). Helpers adapted
//! from `expressiveness.rs` / `game_materialize.rs` (integration binaries
//! cannot share modules — repo precedent).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use serious_tavern::beliefs;
use serious_tavern::campaign::{CreationInput, Selections, create_story, manifest_get};
use serious_tavern::characters::{self, CharacterError, Provenance as CharProvenance};
use serious_tavern::chronicle::{
    self, ChronicleError, ChronicleRecord, Provenance as ChronProvenance, RecordFilter,
};
use serious_tavern::edges::{self, EdgeError, EdgeFilter};
use serious_tavern::ids::{DomainRegistry, EntityId, IdError, MalformedReason};
use serious_tavern::items::{self, ItemError, Provenance as ItemProvenance};
use serious_tavern::orgs::{self, Provenance as OrgProvenance};
use serious_tavern::store::Store;
use serious_tavern::visibility::Visibility;

// --- shared fixture (D3: ONE fixture fn; each test gets its own store) ------------

/// Pack slug: all fixture content ids derive from it (slug-derived ids,
/// disjoint from every other suite's content by construction).
const SLUG: &str = "alpha";

/// A valid 64-char lowercase-hex content hash (§4.5 asset keying).
const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// Test-scoped temp parent dir: unique per test (pid + counter + label),
/// removed on drop. Hand-rolled — no tempfile dep (minimal-deps rule).
struct TempParent {
    path: PathBuf,
}

impl TempParent {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "st-expr-ent-{}-{}-{}",
            std::process::id(),
            label,
            n
        ));
        fs::create_dir_all(&path).expect("create temp parent");
        TempParent { path }
    }

    fn path(&self) -> &Path {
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

/// Write the minimal VALID §4 game pack under `<games_dir>/<SLUG>`
/// (adapted from game_materialize.rs's 8-file builder): ≥1 char (npc +
/// pc), ≥1 org referencing both chars by id + stock referencing the
/// catalog item + a scope_anchor that resolves, ≥1 catalog item, plus
/// the §3 scaffolding (scope/rule/calendar/lore/event) materialization
/// requires. Ids: char.npc.alpha, char.pc.alpha, org.faction.alpha,
/// item.catalog.alpha, scope.region.alpha.
fn write_pack(games_dir: &Path) {
    let dir = games_dir.join(SLUG);
    fs::create_dir_all(&dir).expect("create pack dir");
    let scope_id = format!("scope.region.{SLUG}");
    let files: [(&str, serde_json::Value); 8] = [
        (
            "calendar.json",
            json!({
                "calendars": [{
                    "cal_id": format!("cal.standard.{SLUG}"),
                    "structure": {
                        "name": "Test Cal",
                        "epochs": [{"name": "Dawn Age", "start_day": 0}],
                        "week_length": 1,
                        "week_names": ["day"],
                        "months": [{"name": "m1", "length": 10}],
                        "day_label": "day",
                        "festivals": []
                    }
                }]
            }),
        ),
        (
            "lore.json",
            json!({
                "lore": [{
                    "id": format!("lore.root.{SLUG}"),
                    "kind": "world",
                    "tier": "static",
                    "scope_anchor": scope_id,
                    "visibility": "gm",
                    "body": {},
                    "label": "Test lore"
                }]
            }),
        ),
        (
            "rules.json",
            json!({
                "modules": [{ "module_id": format!("rule.mod.{SLUG}"), "label": "Core", "body": {} }],
                "entries": [{
                    "entry_id": format!("rule.check.{SLUG}"),
                    "module_id": format!("rule.mod.{SLUG}"),
                    "kind": "check",
                    "refs": [],
                    "body": {}
                }]
            }),
        ),
        (
            "events.json",
            json!({
                "events": [{
                    "event_id": format!("event.story.{SLUG}"),
                    "scope_anchor": scope_id,
                    "scheduled_day": 5,
                    "window_start": null,
                    "window_end": null,
                    "player_agreed": false,
                    "undecided": false,
                    "world_event": false,
                    "visibility": "player",
                    "prereqs": [],
                    "resource_reqs": []
                }]
            }),
        ),
        (
            "scope.json",
            json!({
                "kinds": [{ "kind": "region", "parent_kind": null, "label": "Region" }],
                "instances": [{ "id": scope_id, "kind": "region", "parent": null, "label": "HQ" }]
            }),
        ),
        (
            "characters.json",
            json!({
                "characters": [
                    { "id": format!("char.npc.{SLUG}"), "label": "Test archetype", "kind": "npc", "body": {} },
                    { "id": format!("char.pc.{SLUG}"), "label": "Second archetype", "kind": "pc", "body": {} }
                ]
            }),
        ),
        (
            "orgs.json",
            json!({
                "orgs": [{
                    "id": format!("org.faction.{SLUG}"),
                    "label": "Test guild",
                    "kind": "faction",
                    "body": {},
                    // pc before npc: materialization preserves the
                    // authored membership order verbatim (§4.3).
                    "members": [format!("char.pc.{SLUG}"), format!("char.npc.{SLUG}")],
                    "cohesion_level": "cohesive",
                    "stock": [{ "item_ref": format!("item.catalog.{SLUG}"), "qty": 1 }],
                    "scope_anchor": scope_id
                }]
            }),
        ),
        (
            "items.json",
            json!({
                "items": [{
                    "catalog_id": format!("item.catalog.{SLUG}"),
                    "name": "Test item",
                    "description": "",
                    "category": "",
                    "resclass_ref": null,
                    "properties": {}
                }]
            }),
        ),
    ];
    for (name, value) in files {
        fs::write(dir.join(name), value.to_string()).expect("write pack file");
    }
    fs::write(
        dir.join("game.json"),
        json!({
            "slug": SLUG,
            "version": 1,
            "content": [
                "calendar.json", "lore.json", "rules.json", "events.json",
                "scope.json", "characters.json", "orgs.json", "items.json"
            ]
        })
        .to_string(),
    )
    .expect("write pack manifest");
}

/// Creation input selecting the `SLUG` pack (ids derived like
/// `write_pack`).
fn make_input(story_id: &str) -> CreationInput {
    CreationInput {
        story_id: story_id.to_string(),
        name: "Test Story".to_string(),
        selections: Selections {
            game: SLUG.to_string(),
            ruleset: format!("rule.mod.{SLUG}"),
            prompt_config: "default".to_string(),
            calendar_module: format!("cal.standard.{SLUG}"),
            scene_tracker: "embedded".to_string(),
        },
        start_message: "It begins.".to_string(),
    }
}

/// THE shared fixture (D3): temp parent + games dir + 8-file §4 pack +
/// one `create_story`. Returns the parent (for file censuses) and the
/// story-branch store. Tests are independent: fresh DB per test, no
/// cross-test state; deterministic (no clock, no network).
fn fixture(label: &str) -> (TempParent, Arc<Store>) {
    let parent = TempParent::new(label);
    let games = parent.path().join("games");
    write_pack(&games);
    let created = create_story(
        parent.path(),
        &fixture_dir(),
        &games,
        &make_input(&format!("story-{label}")),
    )
    .expect("create story");
    (parent, created.store)
}

/// Parse-or-panic id helper (all test ids are grammar-valid by
/// construction; the negative pins call `EntityId::parse` directly).
fn eid(raw: &str) -> EntityId {
    EntityId::parse(raw).expect("valid entity id")
}

/// Every table in the store (the "no parallel mechanism" census;
/// expressiveness.rs precedent).
fn tables(store: &Store) -> BTreeSet<String> {
    store
        .query("SELECT name FROM sqlite_master WHERE type='table'", &[])
        .expect("query")
        .into_iter()
        .map(|row| {
            row.get(0)
                .and_then(|v| v.as_str())
                .expect("text cell")
                .to_string()
        })
        .collect()
}

/// Recursively collect file paths under `root`, relative to it.
fn collect_files(root: &Path, out: &mut Vec<PathBuf>) {
    collect_into(root, root, out);
}

fn collect_into(dir: &Path, root: &Path, out: &mut Vec<PathBuf>) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_into(&path, root, out);
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.push(rel.to_path_buf());
        }
    }
}

// --- §4.7 bullet 1: IDs ---------------------------------------------------------------

/// §4.7 "IDs" bullet (L753–761): characters, orgs, and items use the §1.2
/// grammar with the registered `char`/`org`/`item` domains; relationship
/// edges use the `rel` domain registered via the §1.2 extensibility clause
/// — the same path `cal` (§3.4) and `pred`/`resclass` (§3.6) took;
/// believed-by points at `belief.*`; stable references only, no positional
/// references anywhere.
///
/// Mechanism pinned: the SINGLE domain registry (ids/registry.rs
/// BUILTIN_DOMAINS — the 20-domain set `rel` joined via extensibility) +
/// the §1.2 grammar (ids/identity.rs: exactly three dot-separated
/// segments, kebab-case slug) + store gates that resolve references by
/// stable id and name every refusal.
///
/// Non-vacuity: drop `rel` from BUILTIN_DOMAINS (or the registry gate)
/// and pin 1 fails; relax the grammar to fewer segments and pin 3 fails;
/// remove the endpoint liveness gate and pin 4's named UnknownEndpoint
/// refusal fails (the id would be accepted positionally-ish by nothing —
/// there IS no other resolution path).
#[test]
fn ids_registered_domains_and_stable_refs_only() {
    // Pin 1: char/org/item/rel (+ the belief seam §5 will own) are
    // registered domains — validate() accepts parsed ids from every §4
    // reference surface. `rel` is in the SAME builtin table as char/org/
    // item: one registry, the §1.2 extensibility path, no second mechanism.
    let registry = DomainRegistry::with_builtins();
    for raw in [
        "char.npc.alpha",
        "org.faction.alpha",
        "item.catalog.alpha",
        "item.owned.alpha",
        "rel.edge.alpha-beta",
        "belief.knowledge.alpha",
    ] {
        assert!(
            registry.validate(&eid(raw)).is_ok(),
            "domain registered: {raw}"
        );
    }
    assert!(
        registry.contains("rel"),
        "rel joined via §1.2 extensibility"
    );

    // Pin 2 (negative control): a grammar-valid id in an UNREGISTERED
    // domain is refused BY NAME — the registry is the single domain
    // table; nothing admits unknown domains silently.
    let widget = EntityId::parse("widget.unit.things").expect("grammar-valid");
    match registry.validate(&widget) {
        Err(IdError::UnregisteredDomain { domain }) => assert_eq!(domain, "widget"),
        other => panic!("expected UnregisteredDomain(widget), got {other:?}"),
    }

    // Pin 3: positional references are not representable — "member-0"
    // (the positional form §1.2 outlaws) fails the grammar with the
    // named WrongSegmentCount reason. Every store reference surface
    // takes `&EntityId` parameters, so only grammar-shaped ids can even
    // reach a gate (compile-time half of "no positional references");
    // this named refusal is the runtime half.
    match EntityId::parse("member-0") {
        Err(IdError::Malformed { raw, reason }) => {
            assert_eq!(raw, "member-0");
            assert!(matches!(reason, MalformedReason::WrongSegmentCount));
        }
        other => panic!("positional id must not parse, got {other:?}"),
    }

    // Pin 4: store gates resolve stable ids and name unknown ones —
    // create_edge's endpoint gate refuses an unknown char.* reference
    // as the single named UnknownEndpoint (edges/dal.rs liveness gate).
    let (_parent, store) = fixture("ids");
    let edge = eid("rel.edge.nosuch-endpoint");
    let err = edges::create_edge(
        &store,
        &edge,
        "label",
        &eid("char.npc.ghost"),
        &eid("char.pc.alpha"),
        true,
        "ally",
        None,
        "player",
        None,
        None,
        &[],
    )
    .expect_err("unknown endpoint refuses");
    match err {
        EdgeError::UnknownEndpoint { id, endpoint } => {
            assert_eq!(id, edge.as_str());
            assert_eq!(endpoint, "char.npc.ghost");
        }
        other => panic!("expected UnknownEndpoint, got {other:?}"),
    }
}

// --- §4.7 bullet 2: Layering ----------------------------------------------------------

/// §4.7 "Layering" bullet (L762–769): baseline archetypes, org
/// archetypes, and the item catalog ship packaged and materialize at
/// creation (§1.3, §1.4); campaign records are the single canonical
/// mutable record per entity and REFERENCE baseline entries by ID (§1.1
/// — no dual records); baseline provenance is recorded in the manifest.
///
/// Mechanism pinned: `create_story` materializes §4 baseline content with
/// Baseline provenance (campaign/story_materialize.rs); owned items
/// reference catalog ids (items/dal.rs create_owned_item `catalog_ref`
/// gate); referencing does not copy (catalog row count unchanged);
/// `update_catalog_item` refuses the Baseline row (ImmutableBaseline);
/// the manifest carries `story.game_hash`.
///
/// Non-vacuity: skip materialization and pins 1–2 fail; let
/// create_owned_item duplicate the catalog row and pin 3's count fails;
/// remove the immutability guard and pin 4 fails; drop the manifest row
/// and pin 5 fails.
#[test]
fn layering_baseline_materialized_and_referenced_by_id() {
    let (_parent, store) = fixture("layering");
    let char_id = eid("char.npc.alpha");
    let pc_id = eid("char.pc.alpha");
    let org_id = eid("org.faction.alpha");
    let catalog_id = eid("item.catalog.alpha");

    // Pin 1: baseline materializes AT CREATION with Baseline provenance;
    // the org references its char members by stable id (verbatim order).
    let ch = characters::get_character(&store, &char_id, None)
        .expect("get char")
        .expect("baseline char materialized");
    assert_eq!(ch.provenance, CharProvenance::Baseline);
    let org = orgs::get_org(&store, &org_id, None)
        .expect("get org")
        .expect("baseline org materialized");
    assert_eq!(org.provenance, OrgProvenance::Baseline);
    assert_eq!(org.membership, vec![pc_id.clone(), char_id.clone()]);

    // Pin 2: the baseline catalog entry materialized (the layer the
    // campaign references).
    let cat = items::get_catalog_item(&store, &catalog_id)
        .expect("get catalog")
        .expect("baseline catalog item materialized");
    assert_eq!(cat.provenance, ItemProvenance::Baseline);

    // Pin 3: campaign record REFERENCES the baseline by id — an owned
    // item created against the materialized catalog id; catalog count
    // stays 1 (reference, not duplication — §1.1 no dual records).
    let owned_id = eid("item.owned.alpha");
    items::create_owned_item(&store, &owned_id, &catalog_id, 1, &char_id, None)
        .expect("owned item referencing baseline");
    assert_eq!(
        items::list_catalog_items(&store)
            .expect("list catalog")
            .len(),
        1,
        "no dual records"
    );
    let owned = items::get_owned(&store, &owned_id)
        .expect("get owned")
        .expect("owned row");
    assert_eq!(owned.catalog_ref, catalog_id);
    assert_eq!(owned.owner_id, char_id);

    // Pin 4: baseline frozen — editing the Baseline catalog row refuses
    // BY NAME (ImmutableBaseline), the §4.1/§4.4 two-layer guard.
    match items::update_catalog_item(&store, &catalog_id, Some("renamed"), None, None, None, None) {
        Err(ItemError::ImmutableBaseline { id }) => assert_eq!(id, catalog_id.as_str()),
        other => panic!("expected ImmutableBaseline, got {other:?}"),
    }

    // Pin 5: baseline provenance recorded in the manifest (§1.3/§1.8):
    // the 64-hex content hash of the loaded pack.
    let hash = manifest_get(&store, "story.game_hash")
        .expect("manifest read")
        .expect("story.game_hash recorded");
    assert_eq!(hash.len(), 64);
    assert!(
        hash.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
}

// --- §4.7 bullet 3: Storage -----------------------------------------------------------

/// §4.7 "Storage" bullet (L770–774): all §4 data — character fields, edge
/// rows, org records, inventory entries, asset assignments, voice-sample
/// assignments — lives as tables/records in the SINGLE DoltLite campaign
/// store (§1.7); relationship views are derivable by recursive CTEs over
/// plain SQL (SqliteGraph pattern, §6); pixels are content-hash-keyed
/// assets — assignment is state.
///
/// Mechanism pinned: the table census (characters/orgs/item_catalog/
/// item_owned/edges/edge_evolution/chronicle in the shared DB; asset +
/// voice assignments are COLUMNS on the characters record);
/// edges::traverse_from's WITH RECURSIVE walk (dal.rs:629 — depth
/// ordering, kind whitelist, max_depth bound, empty-whitelist
/// short-circuit); 64-hex assignment strings round-trip on the character
/// row with no pixel files beside the DB.
///
/// Non-vacuity: move any §4 table to a side store and pin 1 fails; add a
/// second mutation/asset file store and pin 2 fails; replace the CTE walk
/// with a non-recursive lookup (or drop the depth/kind/depth-bound
/// handling) and pins 3–4 fail; store pixels in the DB (or drop the
/// asset columns) and pin 5 fails.
#[test]
fn storage_single_store_cte_traversal_assignment_is_state() {
    let (parent, store) = fixture("storage");

    // Pin 1: every §4 table lives in the SINGLE story store.
    let t = tables(&store);
    for expected in [
        "characters",
        "orgs",
        "item_catalog",
        "item_owned",
        "edges",
        "edge_evolution",
        "chronicle",
    ] {
        assert!(
            t.contains(expected),
            "table {expected} lives in the shared DB"
        );
    }
    // Asset + voice assignments are COLUMNS on the character record
    // (assignment-is-state, §4.5/§4.6) — not a parallel asset mechanism.
    let cols: Vec<String> = store
        .query("PRAGMA table_info(characters)", &[])
        .expect("pragma")
        .iter()
        .map(|r| {
            r.get_named("name")
                .and_then(|v| v.as_str())
                .expect("column name")
                .to_string()
        })
        .collect();
    for col in ["avatar_ref", "portrait_ref", "voice_refs"] {
        assert!(cols.contains(&col.to_string()), "asset column {col}");
    }

    // Pin 2: no parallel file storage — the story root holds ONLY the
    // shared DB (+ input packs under games/); pixels are not beside it.
    let mut files = Vec::new();
    collect_files(parent.path(), &mut files);
    let stray: Vec<&PathBuf> = files
        .iter()
        .filter(|p| {
            **p != Path::new("stories.doltlite")
                // doltlite's single-writer lock sidecar next to the DB.
                && **p != Path::new(".stories.doltlite-lock")
                && !p.starts_with("games")
        })
        .collect();
    assert!(
        stray.is_empty(),
        "no side files beyond the shared DB: {stray:?}"
    );

    // Pin 3: CTE traversal over typed rel edges — chain A→B→O with depth
    // ordering (seed row drops out; ORDER BY depth, edge_id).
    let a = eid("char.npc.alpha");
    let b = eid("char.pc.alpha");
    let o = eid("org.faction.alpha");
    for (edge, from, to) in [("rel.edge.a-b", &a, &b), ("rel.edge.b-o", &b, &o)] {
        edges::create_edge(
            &store,
            &eid(edge),
            "link",
            from,
            to,
            true,
            "ally",
            Some(2),
            "player",
            None,
            None,
            &[],
        )
        .expect("seed edge");
    }
    let walk = edges::traverse_from(&store, &a, None, 5, true).expect("traverse");
    let shape: Vec<(i64, String)> = walk
        .iter()
        .map(|r| (r.depth, r.edge_id.as_str().to_string()))
        .collect();
    assert_eq!(
        shape,
        vec![
            (1, "rel.edge.a-b".to_string()),
            (2, "rel.edge.b-o".to_string())
        ]
    );
    assert_eq!(walk[0].from_id, a);
    assert_eq!(walk[0].to_id, b);
    assert_eq!(walk[0].kind, "ally");
    assert_eq!(walk[0].strength, Some(2));

    // Pin 4: max_depth bound + kind whitelist + empty-whitelist
    // short-circuit (dal.rs:636) — the walk is a QUERY, never stored.
    let bounded = edges::traverse_from(&store, &a, None, 1, true).expect("bounded");
    assert_eq!(bounded.len(), 1, "max_depth=1 truncates the chain");
    let wrong_kind =
        edges::traverse_from(&store, &a, Some(&["foe".to_string()]), 5, true).expect("filtered");
    assert!(
        wrong_kind.is_empty(),
        "kind whitelist excludes non-matching"
    );
    let empty = edges::traverse_from(&store, &a, Some(&[]), 5, true).expect("empty");
    assert!(empty.is_empty(), "empty whitelist short-circuits");

    // Pin 5: assignment-is-state — 64-hex content hashes round-trip on
    // the character row; bad hashes refuse BY NAME (BadAssetRef). Pixels
    // live on disk keyed by these hashes (pin 2 proves none land beside
    // the DB; the store holds the ASSIGNMENT, nothing more).
    let asg = eid("char.pc.assets-1");
    characters::create_character(
        &store,
        &asg,
        "pc",
        CharProvenance::Campaign,
        None,
        "Assigned",
        &json!({}),
        &json!({}),
        Some(HASH),
        Some(HASH),
        Some(&json!([HASH])),
    )
    .expect("character with asset assignments");
    let rec = characters::get_character(&store, &asg, None)
        .expect("get")
        .expect("row");
    assert_eq!(rec.avatar_ref.as_deref(), Some(HASH));
    assert_eq!(rec.portrait_ref.as_deref(), Some(HASH));
    assert_eq!(rec.voice_refs, vec![HASH.to_string()]);
    match characters::create_character(
        &store,
        &eid("char.pc.bad-asset"),
        "pc",
        CharProvenance::Campaign,
        None,
        "Bad",
        &json!({}),
        &json!({}),
        Some("not-a-hash"),
        None,
        None,
    ) {
        Err(CharacterError::BadAssetRef { field, raw }) => {
            // src names the field "avatar" (characters/dal.rs:522) —
            // pinned verbatim; the column is `avatar_ref` (cosmetic
            // naming skew, report-only).
            assert_eq!(field, "avatar");
            assert_eq!(raw, "not-a-hash");
        }
        other => panic!("expected BadAssetRef, got {other:?}"),
    }
}

// --- §4.7 bullet 4: History -----------------------------------------------------------

/// §4.7 "History" bullet (L775–778): every mutation to a character, edge,
/// org, or inventory entry is a chronicle event applied under request →
/// validate → apply (§1.1, §1.5); the chronicle remains the SINGLE
/// immutable log.
///
/// Mechanism pinned: chronicle::append/query/history round-trip records
/// whose payload carries entity ids (payload is free JSON — references by
/// stable id, §1.2 chronicle addressing); duplicate (pass_id, step_seq)
/// refuses by name (append-only immutable log); edge mutation appends
/// dated edge_evolution rows (seq = MAX(seq)+1, kind row first —
/// dal.rs:461–470) and retirement keeps them; the owned-item API has NO
/// owner/catalog parameter (transfer/acquisition are chronicle events —
/// items/dal.rs:580–584 docstring: the API shape proves it).
///
/// Non-vacuity: drop the payload id round-trip and pin 1 fails; make the
/// log mutable/replayable and pin 2's DuplicateId fails; break the
/// seq=MAX+1 / dated-row evolution append and pin 3 fails; give
/// update_owned_item an owner parameter (direct row edit) and pin 4's
/// owner-unchanged assertion fails.
#[test]
fn history_chronicle_plus_edge_evolution_single_log() {
    let (_parent, store) = fixture("history");

    // The creation pass itself lands in the SAME single log (its
    // `create#0` opening record) — the baseline for the append-only
    // growth check below.
    let baseline = chronicle::history(&store, None, None)
        .expect("baseline history")
        .len();
    assert!(baseline >= 1, "creation pass recorded in the same log");

    // Pin 1: a mutation expressible as a chronicle record referencing
    // entity ids; the ids round-trip through the payload, and the
    // (day, scope, type) index recalls it (query.rs OQ-2).
    let record = ChronicleRecord {
        pass_id: "pass-1".to_string(),
        step_seq: 0,
        day: 7,
        scope: "story".to_string(),
        rtype: "item_acquired".to_string(),
        payload: json!({
            "owned": "item.owned.alpha",
            "owner": "char.npc.alpha",
            "via_edge": "rel.edge.a-b",
        }),
        visibility: Visibility::Player,
        provenance: ChronProvenance::Observed,
    };
    chronicle::append(&store, &record).expect("append");
    let filter = RecordFilter {
        day: Some(7),
        scope: Some("story".to_string()),
        rtype: Some("item_acquired".to_string()),
        ..RecordFilter::default()
    };
    let got = chronicle::query(&store, &filter, None).expect("query");
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].payload["owned"], "item.owned.alpha");
    assert_eq!(got[0].payload["owner"], "char.npc.alpha");
    assert_eq!(got[0].payload["via_edge"], "rel.edge.a-b");
    // Day-indexed recall: a different day recalls nothing.
    let other_day = RecordFilter {
        day: Some(8),
        ..RecordFilter::default()
    };
    assert!(
        chronicle::query(&store, &other_day, None)
            .expect("query")
            .is_empty()
    );
    // Audit walk (PK order): the log grew by exactly this one append.
    let all = chronicle::history(&store, None, None).expect("history");
    assert_eq!(all.first().unwrap().pass_id, "create");
    assert_eq!(all.first().unwrap().step_seq, 0);
    assert_eq!(
        all.last().unwrap().pass_id,
        "pass-1",
        "newest record is the append"
    );
    assert_eq!(all.len(), baseline + 1, "append-only: grows by one");
    assert!(
        chronicle::history(&store, Some(("pass-1", 0)), None)
            .expect("history")
            .is_empty()
    );

    // Pin 2: append-only immutable log — replaying the same
    // (pass_id, step_seq) refuses BY NAME (OQ-5).
    match chronicle::append(&store, &record) {
        Err(ChronicleError::DuplicateId { id }) => assert_eq!(id, "pass-1#0"),
        other => panic!("expected DuplicateId, got {other:?}"),
    }

    // Pin 3: LIVE edge mutation history — one dated evolution row per
    // changed field (kind first), seq = MAX(seq)+1 continuation, and the
    // dated history SURVIVES retirement (row deleted + tombstoned).
    let a = eid("char.npc.alpha");
    let b = eid("char.pc.alpha");
    let edge = eid("rel.edge.a-b");
    edges::create_edge(
        &store,
        &edge,
        "link",
        &a,
        &b,
        true,
        "ally",
        None,
        "player",
        None,
        None,
        &[],
    )
    .expect("seed edge");
    edges::update_edge(&store, &edge, 12, Some("sworn"), Some(5)).expect("update");
    let evo = edges::evolution_for_edge(&store, &edge).expect("evolution");
    assert_eq!(evo.len(), 2);
    assert_eq!(evo[0].seq, 1);
    assert_eq!(evo[0].day, 12);
    assert_eq!(evo[0].kind.as_deref(), Some("sworn"));
    assert_eq!(evo[0].strength, None);
    assert_eq!(evo[1].seq, 2);
    assert_eq!(evo[1].kind, None);
    assert_eq!(evo[1].strength, Some(5));
    edges::update_edge(&store, &edge, 13, None, Some(6)).expect("update 2");
    let evo = edges::evolution_for_edge(&store, &edge).expect("evolution");
    assert_eq!(evo.len(), 3);
    assert_eq!(evo[2].seq, 3, "seq = MAX(seq)+1");
    assert_eq!(evo[2].day, 13);
    assert_eq!(evo[2].strength, Some(6));
    let rec = edges::get_edge(&store, &edge, None)
        .expect("get")
        .expect("row");
    assert_eq!(rec.kind, "sworn");
    assert_eq!(rec.strength, Some(6));
    edges::retire_edge(&store, &edge, "resolved").expect("retire");
    assert!(edges::get_edge(&store, &edge, None).expect("get").is_none());
    assert_eq!(
        edges::evolution_for_edge(&store, &edge)
            .expect("evolution")
            .len(),
        3,
        "dated history survives retirement"
    );

    // Pin 4: owned-item mutation surface — qty/scope ONLY (the API has
    // no owner/catalog parameter: transfer/acquisition are chronicle
    // events, §4.4 "Mutations are events"). Owner is untouched by any
    // direct edit path because none exists.
    let owned = eid("item.owned.alpha");
    items::create_owned_item(&store, &owned, &eid("item.catalog.alpha"), 1, &a, None)
        .expect("owned item");
    items::update_owned_item(&store, &owned, Some(2), None).expect("qty update");
    let after = items::get_owned(&store, &owned).expect("get").expect("row");
    assert_eq!(after.qty, 2);
    assert_eq!(after.owner_id, a, "owner unchanged — no direct-edit path");
}

// --- §4.7 bullet 5: Visibility --------------------------------------------------------

/// §4.7 "Visibility" bullet (L779–780): visibility tags live ON the
/// present records — nothing secret by omission (the layer FILTERS, never
/// deletes); believed-by separates what is true from who knows it.
///
/// Mechanism pinned: `visibility` is a per-row tag (edges.visibility)
/// that the read surface filters against ([`Visibility::
/// visible_to_audience`]; edges/dal.rs get_edge/list_edges audience
/// params); the underlying ROW persists for every audience (raw-table
/// probe below — filter, not deletion); `believed_by` is data on the
/// record (two edges with identical truth fields, different witnesses);
/// `belief_ref` is existence-gated against the first-class `beliefs`
/// table (§5 seam, the positive table census proves it).
///
/// Non-vacuity: make hiding delete the row and the raw-table probe (or
/// the GM-view round-trip) fails; move visibility off the record into a
/// side index and the twin-edge assertion fails; drop the beliefs table
/// and the census fails.
#[test]
fn visibility_tags_on_records_not_omission() {
    let (_parent, store) = fixture("visibility");
    let npc = eid("char.npc.alpha");
    let pc = eid("char.pc.alpha");

    // Pin 1: a GM-tagged edge carrying believed_by + belief_ref is a
    // PRESENT record — create accepts the §5 belief seam when the
    // referenced belief is LIVE (existence gate, 0008-T3 D4).
    beliefs::create_belief(
        &store,
        &eid("belief.knowledge.alpha"),
        &beliefs::BeliefSubject::Char(pc.clone()),
        &npc,
        beliefs::BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("seed live belief for the seam");
    edges::create_edge(
        &store,
        &eid("rel.edge.secret-ally"),
        "hidden bond",
        &npc,
        &pc,
        true,
        "ally",
        None,
        "gm",
        None,
        Some(&eid("belief.knowledge.alpha")),
        std::slice::from_ref(&npc),
    )
    .expect("gm-tagged edge with belief seam");

    // Pin 2: the PUBLIC TWIN — identical truth fields (same endpoints,
    // same kind, same directedness), differing only in the visibility
    // tag and the witness. Belief attribution is per-record data: what
    // is true (the edge) is separated from who knows it (believed_by).
    edges::create_edge(
        &store,
        &eid("rel.edge.public-ally"),
        "known bond",
        &npc,
        &pc,
        true,
        "ally",
        None,
        "player",
        None,
        None,
        std::slice::from_ref(&pc),
    )
    .expect("public twin");

    // Pin 3: the read surface FILTERS by tag — Player sees only the
    // public twin; GM (audience None) sees both; get_edge agrees.
    let filter = EdgeFilter {
        kind: Some("ally".to_string()),
        ..EdgeFilter::default()
    };
    let player_view =
        edges::list_edges(&store, &filter, Some(Visibility::Player)).expect("list as player");
    assert_eq!(
        player_view
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        vec!["rel.edge.public-ally"],
        "Player view hides the gm-tagged row"
    );
    let gm_view = edges::list_edges(&store, &filter, None).expect("list as gm");
    assert_eq!(gm_view.len(), 2, "GM view sees both rows");
    assert!(
        edges::get_edge(
            &store,
            &eid("rel.edge.secret-ally"),
            Some(Visibility::Player)
        )
        .expect("get")
        .is_none()
    );
    let secret = edges::get_edge(&store, &eid("rel.edge.secret-ally"), None)
        .expect("get")
        .expect("gm sees the record");
    assert_eq!(secret.visibility, Visibility::Gm);
    assert_eq!(secret.believed_by, vec![npc.clone()]);
    assert_eq!(
        secret.belief_ref,
        Some(eid("belief.knowledge.alpha")),
        "belief_ref round-trips (existence-gated seam, 0008-T3 D4)"
    );
    let public = edges::get_edge(&store, &eid("rel.edge.public-ally"), None)
        .expect("get")
        .expect("public row");
    assert_eq!(
        public.believed_by,
        vec![pc.clone()],
        "different witness on the twin"
    );

    // Pin 4: NOTHING BY OMISSION — the hidden row is still physically
    // present for every audience (filter, never delete).
    let raw: Vec<String> = store
        .query("SELECT id FROM edges ORDER BY id", &[])
        .expect("raw probe")
        .into_iter()
        .map(|row| {
            row.get(0)
                .and_then(|v| v.as_str())
                .expect("text")
                .to_string()
        })
        .collect();
    assert_eq!(
        raw,
        vec!["rel.edge.public-ally", "rel.edge.secret-ally"],
        "rows persist regardless of audience"
    );

    // Pin 5: the visibility vocabulary is a CLOSED set of tags on the
    // record — an unregistered tag refuses BY NAME (no free-form
    // omission channel); and the §5 seam is real: the `beliefs` table
    // exists as a FIRST-CLASS table the edge seam resolves against
    // (positive table census — 0008-T3).
    match edges::create_edge(
        &store,
        &eid("rel.edge.bad-tag"),
        "label",
        &npc,
        &pc,
        true,
        "ally",
        None,
        "secret",
        None,
        None,
        &[],
    ) {
        Err(EdgeError::BadVisibility { raw }) => assert_eq!(raw, "secret"),
        other => panic!("expected BadVisibility, got {other:?}"),
    }
    let t = tables(&store);
    assert!(t.contains("beliefs"), "belief table is first-class (§5)");
}

// --- §4.7 bullet 6: Rule interlock ------------------------------------------------------

/// §4.7 "Rule interlock" bullet (L781): scores key on `rule.tracker.*`
/// IDs — never by embedded logic.
///
/// Mechanism pinned: character `stats` keys are validated against the
/// §1.2 id grammar + registry domains (characters/dal.rs validate_stats:
/// key parses as EntityId with domain `rule` AND kind `tracker`; values
/// are JSON numbers); `update_stats` reuses the SAME gate (one
/// mechanism, both surfaces); refusals name the offending key.
///
/// Non-vacuity: drop validate_stats and the bare-key character stores
/// fine (parallel embedded-logic keys) and pin 2's named refusal fails;
/// relax the check to domain-only and pin 3's `rule.check.*` refusal
/// fails; accept non-numeric values and pin 4 fails; give update_stats
/// its own (missing) gate and pin 5 fails.
#[test]
fn rule_interlock_scores_key_on_tracker_ids() {
    let (_parent, store) = fixture("rules");
    let id = eid("char.pc.statted-1");

    // Pin 1: scores key on `rule.tracker.*` ids — a well-formed tracker
    // stat round-trips verbatim (the key IS the rule-system reference).
    characters::create_character(
        &store,
        &id,
        "pc",
        CharProvenance::Campaign,
        None,
        "Statted",
        &json!({}),
        &json!({ "rule.tracker.strength": 15 }),
        None,
        None,
        None,
    )
    .expect("tracker-keyed stats");
    let rec = characters::get_character(&store, &id, None)
        .expect("get")
        .expect("row");
    assert_eq!(rec.stats["rule.tracker.strength"], 15);

    // Pin 2 (negative): a BARE key ("strength" — the embedded-logic
    // form §4.7 outlaws) refuses BY NAME.
    match characters::update_stats(&store, &id, &json!({ "strength": 5 })) {
        Err(CharacterError::BadStatKey { raw }) => assert_eq!(raw, "strength"),
        other => panic!("expected BadStatKey(strength), got {other:?}"),
    }

    // Pin 3 (negative): the `rule` domain alone is not enough — kind
    // must be `tracker` (a check id is not a score key).
    match characters::update_stats(&store, &id, &json!({ "rule.check.alpha": 1 })) {
        Err(CharacterError::BadStatKey { raw }) => assert_eq!(raw, "rule.check.alpha"),
        other => panic!("expected BadStatKey(rule.check.alpha), got {other:?}"),
    }

    // Pin 4 (negative): values are JSON numbers — a string refuses,
    // naming key + raw value.
    match characters::update_stats(&store, &id, &json!({ "rule.tracker.strength": "strong" })) {
        Err(CharacterError::BadStatValue { key, raw }) => {
            assert_eq!(key, "rule.tracker.strength");
            assert!(
                raw.contains("strong"),
                "raw names the offending value: {raw}"
            );
        }
        other => panic!("expected BadStatValue, got {other:?}"),
    }

    // Pin 5: update_stats uses the SAME gate (one mechanism): after the
    // refused writes the row is untouched, and a valid tracker update
    // succeeds through the same surface.
    let rec = characters::get_character(&store, &id, None)
        .expect("get")
        .expect("row");
    assert_eq!(
        rec.stats["rule.tracker.strength"], 15,
        "refusals changed nothing"
    );
    characters::update_stats(&store, &id, &json!({ "rule.tracker.strength": 17 }))
        .expect("valid update");
    let rec = characters::get_character(&store, &id, None)
        .expect("get")
        .expect("row");
    assert_eq!(rec.stats["rule.tracker.strength"], 17);
}
