//! T1 integration suite (task 0013): the COMMITTED Cairnhold story-test
//! pack (`server/tests/fixtures/cairnhold/`, dir name == manifest slug ==
//! `selections.game`) materializes through the existing loader/materializer
//! with zero loader changes, and every story hook fact (S1 rules, S2 lore,
//! S3 calendar, S4/S5 npc seeds) is pinned through server-side dal/store
//! helpers — no raw SQL, no network, no wall-clock. The S4/S5 seed facts
//! ride test-side (the pack format carries no edge/reputation/belief
//! content files) and are planted AFTER materialization, in the
//! load-bearing order beliefs → edges → reps (`create_edge` gates
//! `belief_ref` against LIVE belief rows).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use serious_tavern::beliefs;
use serious_tavern::calendar::{self, CalendarSurface};
use serious_tavern::campaign::{CreatedStory, CreationInput, Selections, create_story};
use serious_tavern::characters;
use serious_tavern::edges;
use serious_tavern::ids::EntityId;
use serious_tavern::items;
use serious_tavern::orgs;
use serious_tavern::reputation;
use serious_tavern::rules;
use serious_tavern::store::{LoreTier, Store};
use serious_tavern::visibility::Visibility;

/// The S2 deep-lore answer string: it exists ONLY in the deep record's
/// `truth` key — the surface body must never contain it.
const DEEP_TRUTH: &str = "The flooded mine shaft under Cairnhold reconnects to the pass road below the snowline; a guided wagon can cross underground.";

/// Test-scoped temp parent dir: unique per test (pid + counter + label),
/// removed on drop. Hand-rolled — no tempfile dep (minimal-deps rule);
/// the game_materialize.rs TempParent pattern with a distinct label.
struct TempParent {
    path: PathBuf,
}

impl TempParent {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("st-gmat-{}-{}-{}", std::process::id(), label, n));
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

/// Parse an entity id or panic (test convenience — all ids here are
/// well-formed by construction).
fn entity_id(raw: &str) -> EntityId {
    EntityId::parse(raw).expect("valid entity id")
}

/// Creation input pinning the committed pack: the two selection pins are
/// the `pack_stage` gates (domain `rule` + pack module; domain `cal` +
/// pack calendar). Story id complies with `validate_story_name`.
fn make_input() -> CreationInput {
    CreationInput {
        story_id: "pack-hook-pins".to_string(),
        name: "Story Pack Pins".to_string(),
        selections: Selections {
            game: "cairnhold".to_string(),
            ruleset: "rule.mod.cairnhold".to_string(),
            prompt_config: "default".to_string(),
            calendar_module: "cal.town.cairnhold".to_string(),
            scene_tracker: "embedded".to_string(),
        },
        start_message: "It begins.".to_string(),
    }
}

/// Materialize the committed pack into a fresh story store. `games_dir` is
/// `server/tests/fixtures/` itself (pack_stage only READS
/// `games_dir/<slug>` — nothing copies the committed pack).
fn materialize() -> (TempParent, CreatedStory) {
    let parent = TempParent::new("storypack");
    let games = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let created = create_story(parent.path(), &fixture_dir(), &games, &make_input())
        .expect("committed cairnhold pack materializes");
    (parent, created)
}

/// Plant the S4/S5 seed facts through the server dal layer. Ordering is
/// load-bearing: `create_edge` gates `belief_ref` against LIVE belief
/// rows — beliefs FIRST, then edges, then reps. All seeds are `player`
/// visibility (pinned decision 7); all `get_*` pins use `audience: None`.
fn plant_seeds(store: &Store) {
    beliefs::create_belief(
        store,
        &entity_id("belief.hold.mera-tobin-strict"),
        &beliefs::BeliefSubject::Char(entity_id("char.npc.tobin-crag")),
        &entity_id("char.npc.mera-vale"),
        beliefs::BeliefStance::Held,
        None,
        Visibility::Player,
    )
    .expect("plant Mera's strict belief about Tobin");
    beliefs::create_belief(
        store,
        &entity_id("belief.hold.tobin-rule-unfair"),
        &beliefs::BeliefSubject::Char(entity_id("char.npc.mera-vale")),
        &entity_id("char.npc.tobin-crag"),
        beliefs::BeliefStance::Disbelieved,
        None,
        Visibility::Player,
    )
    .expect("plant Tobin's disbelieved rule belief");

    edges::create_edge(
        store,
        &entity_id("rel.edge.mera-tobin"),
        "Mera–Tobin rivalry",
        &entity_id("char.npc.mera-vale"),
        &entity_id("char.npc.tobin-crag"),
        true,
        "rivals",
        Some(-2),
        "player",
        None,
        Some(&entity_id("belief.hold.mera-tobin-strict")),
        &[],
    )
    .expect("plant the rivalry edge");
    edges::create_edge(
        store,
        &entity_id("rel.edge.mera-guild"),
        "Mera's guild membership",
        &entity_id("char.npc.mera-vale"),
        &entity_id("org.faction.caravan-guild"),
        true,
        "member",
        None,
        "player",
        None,
        None,
        &[],
    )
    .expect("plant the membership edge");

    reputation::create_rep(
        store,
        &entity_id("rep.char.mera-guild"),
        &entity_id("char.npc.mera-vale"),
        &entity_id("org.faction.caravan-guild"),
        Visibility::Player,
    )
    .expect("plant Mera's guild rep");
    reputation::create_rep(
        store,
        &entity_id("rep.char.tobin-guild"),
        &entity_id("char.npc.tobin-crag"),
        &entity_id("org.faction.caravan-guild"),
        Visibility::Player,
    )
    .expect("plant Tobin's guild rep");
}

// --- materialize pins (S1 rules, S2 lore, S3 calendar, S4/S5 pack content) -------

/// The committed pack loads + materializes through the existing
/// loader/materializer with zero loader changes, and every materialized
/// hook fact is pinned through server-side helpers.
#[test]
fn materialize_pins() {
    let (_parent, created) = materialize();
    let store = &created.store;

    // S1 rules: module + the decision-procedure entry + module membership.
    let module = rules::get_module(store, &entity_id("rule.mod.cairnhold"))
        .expect("get module")
        .expect("rule module materialized");
    assert_eq!(module.label, "Cairnhold core ruleset");

    let entry = rules::get_entry(store, &entity_id("rule.procedure.cargo-load"))
        .expect("get entry")
        .expect("rule entry materialized");
    assert_eq!(entry.kind, rules::RuleKind::Procedure);
    assert_eq!(entry.module_id, entity_id("rule.mod.cairnhold"));
    assert_eq!(
        entry.body["question"],
        json!("May the wagon train pass the gate?")
    );
    assert_eq!(entry.body["unit"], json!("kg"));
    // Ordered steps: the whole array comparison pins step ORDER.
    assert_eq!(
        entry.body["steps"],
        json!([
            { "if": "total_weight <= 4000", "then": "open the gate" },
            { "if": "total_weight > 4000", "then": "hold the train and redistribute loads" }
        ])
    );

    let entries =
        rules::list_entries_by_module(store, &entity_id("rule.mod.cairnhold")).expect("list");
    assert_eq!(entries.len(), 1, "exactly one entry in the module");
    assert_eq!(entries[0].entry_id, entity_id("rule.procedure.cargo-load"));

    // S2 lore: surface/deep pair on the VISIBILITY axis, both tier static.
    let surface = store
        .get_lore_record("lore.town.pass-surface")
        .expect("get surface lore")
        .expect("surface lore materialized");
    assert_eq!(surface.visibility, Visibility::Player);
    assert_eq!(surface.tier, LoreTier::Static);
    assert_eq!(surface.label, "The Old Pass");
    assert_eq!(surface.scope_anchor, entity_id("scope.town.cairnhold"));
    assert!(
        surface.body.get("summary").is_some(),
        "surface carries summary"
    );
    assert!(
        surface.body.get("truth").is_none(),
        "surface carries NO truth key"
    );
    assert!(
        !surface.body.to_string().contains(DEEP_TRUTH),
        "surface body must not leak the deep answer"
    );

    let deep = store
        .get_lore_record("lore.town.pass-deep")
        .expect("get deep lore")
        .expect("deep lore materialized");
    assert_eq!(deep.visibility, Visibility::Gm);
    assert_eq!(deep.tier, LoreTier::Static);
    assert_eq!(deep.scope_anchor, entity_id("scope.town.cairnhold"));
    assert_eq!(deep.body["truth"], json!(DEEP_TRUTH));

    let player_lore = store
        .list_lore_by_visibility(Visibility::Player)
        .expect("list player lore");
    assert!(
        player_lore
            .iter()
            .any(|r| r.id == entity_id("lore.town.pass-surface")),
        "surface lore is player-facing"
    );
    assert!(
        !player_lore
            .iter()
            .any(|r| r.id == entity_id("lore.town.pass-deep")),
        "deep lore is hidden from the player audience"
    );
    let gm_lore = store
        .list_lore_by_visibility(Visibility::Gm)
        .expect("list gm lore");
    assert!(
        gm_lore
            .iter()
            .any(|r| r.id == entity_id("lore.town.pass-deep")),
        "the deep answer is reachable only through the GM layer"
    );

    // S3 calendar: declaration pins, then the surface through
    // DeclaredCalendar + CalendarSurface (pure logic — no clock).
    let structure = calendar::get_declaration(store, &entity_id("cal.town.cairnhold"))
        .expect("get declaration")
        .expect("calendar declaration materialized");
    assert_eq!(structure.name, "Cairnhold Reckoning");
    assert_eq!(structure.week_length, 6);
    assert_eq!(structure.months.len(), 6, "six declared months");
    assert!(
        structure.months.iter().all(|m| m.length == 30),
        "every month is 30 days"
    );
    assert_eq!(structure.epochs.len(), 1);
    assert_eq!(structure.epochs[0].name, "Caravan Age");
    assert_eq!(structure.epochs[0].start_day, 0);
    assert_eq!(structure.festivals.len(), 1);
    assert_eq!(structure.festivals[0].name, "Caravan Fair");
    assert_eq!(structure.festivals[0].month, 4);
    assert_eq!(structure.festivals[0].day, 12);

    let cal = calendar::DeclaredCalendar::new(structure);
    let festival_date = cal
        .compose(calendar::Ymd {
            year: 1,
            month: 4,
            day: 12,
        })
        .expect("compose the festival date");
    assert_eq!(
        festival_date.day_number(),
        101,
        "Y1 M4 D12 is day 101 (3x30 + 11)"
    );
    assert_eq!(
        cal.format_player(festival_date).expect("format player"),
        "Year 1, highsun 12 (sixthday)"
    );
    assert_eq!(
        cal.format_in_fiction(festival_date)
            .expect("format in-fiction"),
        "Caravan Age, Year 1, highsun 12 (sixthday)"
    );
    let festivals = cal.festivals_on(festival_date).expect("festivals on");
    assert!(
        festivals
            .iter()
            .any(|f| f.name == "Caravan Fair" && f.month == 4 && f.day == 12),
        "festival recurs yearly (no year gate): {festivals:?}"
    );

    // S4 pack content: the three NPCs with exact labels.
    for (id, label) in [
        ("char.npc.mera-vale", "Mera Vale"),
        ("char.npc.tobin-crag", "Tobin Crag"),
        ("char.npc.sela-brann", "Sela Brann"),
    ] {
        let record = characters::get_character(store, &entity_id(id), None)
            .expect("get character")
            .expect("NPC materialized");
        assert_eq!(record.label, label);
    }

    // The guild org: members IN ORDER, hemp-rope x3 stock.
    let guild = orgs::get_org(store, &entity_id("org.faction.caravan-guild"), None)
        .expect("get org")
        .expect("org materialized");
    assert_eq!(guild.label, "Cairnhold Caravan Guild");
    assert_eq!(
        guild.membership,
        vec![
            entity_id("char.npc.mera-vale"),
            entity_id("char.npc.tobin-crag")
        ],
        "members pinned in order"
    );
    assert_eq!(guild.cohesion_inputs.stock.len(), 1);
    assert_eq!(
        guild.cohesion_inputs.stock[0].item_ref,
        entity_id("item.catalog.hemp-rope")
    );
    assert_eq!(guild.cohesion_inputs.stock[0].qty, 3);

    // Item catalog prop + scope instance.
    let rope = items::get_catalog_item(store, &entity_id("item.catalog.hemp-rope"))
        .expect("get item")
        .expect("catalog item materialized");
    assert_eq!(rope.name, "Hemp Rope");
    let scope = store
        .get_scope_instance("scope.town.cairnhold")
        .expect("get scope instance")
        .expect("scope instance materialized");
    assert_eq!(scope.label, "Cairnhold");
}

/// The S4/S5 seed facts: planted test-side AFTER materialization (the
/// pack format carries no edge/reputation/belief content files), in the
/// load-bearing order beliefs -> edges -> reps, then pinned through the
/// server dal layer. These planted facts ARE the continuity substrate
/// for story S5 (recall questions target them).
#[test]
fn seed_pins() {
    let (_parent, created) = materialize();
    let store = &created.store;
    plant_seeds(store);

    // Beliefs first in the chain: Mera HOLDS the strict view of Tobin;
    // Tobin disbelieves the rule complaint.
    let mera_belief = beliefs::get_belief(store, &entity_id("belief.hold.mera-tobin-strict"), None)
        .expect("get belief")
        .expect("Mera's belief materialized");
    assert_eq!(
        mera_belief.subject,
        beliefs::BeliefSubject::Char(entity_id("char.npc.tobin-crag"))
    );
    assert_eq!(mera_belief.holder, entity_id("char.npc.mera-vale"));
    assert_eq!(mera_belief.stance, beliefs::BeliefStance::Held);

    let tobin_belief =
        beliefs::get_belief(store, &entity_id("belief.hold.tobin-rule-unfair"), None)
            .expect("get belief")
            .expect("Tobin's belief materialized");
    assert_eq!(tobin_belief.stance, beliefs::BeliefStance::Disbelieved);

    // Edges: the rivalry carries the belief_ref (gated on the live
    // belief rows above); the membership edge carries none.
    let rivalry = edges::get_edge(store, &entity_id("rel.edge.mera-tobin"), None)
        .expect("get edge")
        .expect("rivalry edge materialized");
    assert_eq!(rivalry.from_id, entity_id("char.npc.mera-vale"));
    assert_eq!(rivalry.to_id, entity_id("char.npc.tobin-crag"));
    assert!(rivalry.directed);
    assert_eq!(rivalry.kind, "rivals");
    assert_eq!(rivalry.strength, Some(-2));
    assert_eq!(
        rivalry.belief_ref,
        Some(entity_id("belief.hold.mera-tobin-strict"))
    );

    let membership = edges::get_edge(store, &entity_id("rel.edge.mera-guild"), None)
        .expect("get edge")
        .expect("membership edge materialized");
    assert_eq!(membership.from_id, entity_id("char.npc.mera-vale"));
    assert_eq!(membership.to_id, entity_id("org.faction.caravan-guild"));
    assert_eq!(membership.kind, "member");
    assert_eq!(membership.belief_ref, None);

    // Reputation: record-only seeds — standing derives zero (no
    // chronicle deltas planted; T5 exercises the derived projection).
    let mera_rep = reputation::get_rep(store, &entity_id("rep.char.mera-guild"), None)
        .expect("get rep")
        .expect("Mera's rep materialized");
    assert_eq!(mera_rep.holder, entity_id("char.npc.mera-vale"));
    assert_eq!(mera_rep.faction, entity_id("org.faction.caravan-guild"));

    let tobin_rep = reputation::get_rep(store, &entity_id("rep.char.tobin-guild"), None)
        .expect("get rep")
        .expect("Tobin's rep materialized");
    assert_eq!(tobin_rep.holder, entity_id("char.npc.tobin-crag"));

    let mut listed: Vec<String> =
        reputation::list_by_faction(store, &entity_id("org.faction.caravan-guild"), None)
            .expect("list by faction")
            .into_iter()
            .map(|rep| rep.id.to_string())
            .collect();
    listed.sort();
    assert_eq!(
        listed,
        vec![
            "rep.char.mera-guild".to_string(),
            "rep.char.tobin-guild".to_string()
        ],
        "both guild reps are live"
    );

    let standing =
        reputation::standing_of(store, &entity_id("rep.char.mera-guild")).expect("standing of");
    assert_eq!(standing.standing, 0, "record-only seeds derive zero");
}

/// T5 review NIT-1: the pack's events.json fixture is the SOURCE of
/// truth for `seed_fair_event` (story_driver) — the runtime event row
/// is created test-side because pack event templates are NOT
/// materialized (campaign/story_materialize.rs). Pin the template's
/// every field so events.json drift fails loudly here instead of
/// leaving the seed's "mirrors events.json VERBATIM" claim stale;
/// the S3 story's seed↔declaration coherence pin then inherits the
/// chain (fixture → seed → tool trace).
#[test]
fn event_template_fixture_pin() {
    let events_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cairnhold/events.json");
    let raw = fs::read_to_string(&events_path).expect("the committed pack carries events.json");
    let parsed: Value = serde_json::from_str(&raw).expect("events.json parses");
    let events = parsed["events"].as_array().expect("events array");
    assert_eq!(
        events.len(),
        1,
        "the pack carries exactly one event template (the fair)"
    );
    let event = &events[0];
    assert_eq!(event["event_id"], json!("event.story.caravan-arrival"));
    assert_eq!(event["scope_anchor"], json!("scope.town.cairnhold"));
    assert_eq!(
        event["scheduled_day"],
        json!(101),
        "the fair is day 101 (Y1 M4 D12) — seed_fair_event mirrors this verbatim"
    );
    assert_eq!(event["window_start"], Value::Null);
    assert_eq!(event["window_end"], Value::Null);
    assert_eq!(event["player_agreed"], json!(false));
    assert_eq!(event["undecided"], json!(false));
    assert_eq!(event["world_event"], json!(false));
    assert_eq!(event["visibility"], json!("player"));
    assert_eq!(event["prereqs"], json!([]));
    assert_eq!(event["resource_reqs"], json!([]));
}
