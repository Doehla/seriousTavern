//! T8 integration suite (§3 game content packs): the thin store-free
//! loader's happy path, named-error rejection (bad ids, unknown
//! domains, duplicates, negative days), the one-pass pack-wide dangling
//! report, independent multi-pack loading, and inventory authority.
//! Temp pack dirs are built in-test (hand-rolled removal, no tempfile
//! dep — the bootstrap.rs TempParent pattern, adapted to directories).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serious_tavern::game::{GameError, load_game_pack};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// One temp pack dir; removed on drop.
struct PackDir {
    path: PathBuf,
}

impl PackDir {
    fn new(label: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("st-pack-{}-{}-{}", std::process::id(), label, n));
        fs::create_dir_all(&path).expect("create temp pack dir");
        Self { path }
    }

    fn write(&self, name: &str, contents: &str) {
        fs::write(self.path.join(name), contents).expect("write pack file");
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PackDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

// --- fixture builders ---------------------------------------------------------

/// The standard minimal calendar declaration JSON (week_length 1, one
/// 10-day month — the smallest structure that passes §3.4 validation).
const CAL_JSON: &str = r#"{
  "calendars": [
    {
      "cal_id": "cal.standard.testcal",
      "structure": {
        "name": "Test Cal",
        "epochs": [{"name": "Dawn Age", "start_day": 0}],
        "week_length": 1,
        "week_names": ["day"],
        "months": [{"name": "m1", "length": 10}],
        "day_label": "day",
        "festivals": []
      }
    }
  ]
}"#;

/// The standard lore file: one entry anchored at `scope.region.hq`.
const LORE_JSON: &str = r#"{
  "lore": [
    {
      "id": "lore.root.testgame",
      "kind": "world",
      "tier": "static",
      "scope_anchor": "scope.region.hq",
      "visibility": "gm",
      "body": {},
      "label": "Test lore"
    }
  ]
}"#;

/// The standard rules file: one module + one entry referencing it.
const RULES_JSON: &str = r#"{
  "modules": [{"module_id": "rule.mod.core", "label": "Core", "body": {}}],
  "entries": [
    {
      "entry_id": "rule.entry.first",
      "module_id": "rule.mod.core",
      "kind": "check",
      "refs": [],
      "body": {}
    }
  ]
}"#;

/// The standard events file: one event scheduled on day 5.
const EVENTS_JSON: &str = r#"{
  "events": [
    {
      "event_id": "event.story.intro",
      "scope_anchor": "scope.region.hq",
      "scheduled_day": 5,
      "window_start": null,
      "window_end": null,
      "player_agreed": false,
      "undecided": false,
      "world_event": false,
      "visibility": "player",
      "prereqs": [],
      "resource_reqs": []
    }
  ]
}"#;

/// The standard scope file: one kind + one instance.
const SCOPE_JSON: &str = r#"{
  "kinds": [{"kind": "region", "parent_kind": null, "label": "Region"}],
  "instances": [
    {"id": "scope.region.hq", "kind": "region", "parent": null, "label": "HQ"}
  ]
}"#;

/// The standard characters file (T7): one archetype whose refs stay
/// in-pack (no refs on chars — campaign state is not a wire field).
const CHARACTERS_JSON: &str = r#"{
  "characters": [
    {"id": "char.npc.guide", "label": "Test guide", "kind": "npc", "body": {}}
  ]
}"#;

/// The standard orgs file (T7): one org whose member/stock/scope
/// refs all resolve in-pack (char.npc.guide, item.catalog.potion,
/// scope.region.hq — the dangling report stays empty).
const ORGS_JSON: &str = r#"{
  "orgs": [
    {
      "id": "org.faction.testguild",
      "label": "Test Guild",
      "kind": "faction",
      "body": {},
      "members": ["char.npc.guide"],
      "cohesion_level": "cohesive",
      "stock": [{"item_ref": "item.catalog.potion", "qty": 3}],
      "scope_anchor": "scope.region.hq"
    }
  ]
}"#;

/// The standard items file (T7): one catalog entry with a null
/// grammar-only resclass seam.
const ITEMS_JSON: &str = r#"{
  "items": [
    {
      "catalog_id": "item.catalog.potion",
      "name": "Potion",
      "description": "",
      "category": "consumable",
      "resclass_ref": null,
      "properties": {}
    }
  ]
}"#;

/// Write a complete valid pack (all eight content files + manifest).
fn write_valid_pack(dir: &PackDir) {
    dir.write("calendar.json", CAL_JSON);
    dir.write("lore.json", LORE_JSON);
    dir.write("rules.json", RULES_JSON);
    dir.write("events.json", EVENTS_JSON);
    dir.write("scope.json", SCOPE_JSON);
    dir.write("characters.json", CHARACTERS_JSON);
    dir.write("orgs.json", ORGS_JSON);
    dir.write("items.json", ITEMS_JSON);
    write_manifest(dir, "testgame", 1);
}

/// Write the manifest listing the given inventory.
fn write_manifest(dir: &PackDir, slug: &str, version: u32) {
    let content = [
        "calendar.json",
        "lore.json",
        "rules.json",
        "events.json",
        "scope.json",
        "characters.json",
        "orgs.json",
        "items.json",
    ];
    let files: Vec<String> = content.iter().map(|c| format!("\"{c}\"")).collect();
    dir.write(
        "game.json",
        &format!(
            "{{\"slug\": \"{slug}\", \"version\": {version}, \"content\": [{}]}}",
            files.join(", ")
        ),
    );
}
// --- D8.1: valid pack loads as typed content ---------------------------------

#[test]
fn valid_pack_loads_typed() {
    let dir = PackDir::new("valid");
    write_valid_pack(&dir);

    let loaded = load_game_pack(dir.path()).expect("valid pack loads");
    let pack = &loaded.pack;

    // Manifest identity.
    assert_eq!(pack.slug, "testgame");
    assert_eq!(pack.version, 1);

    // Calendars: typed id + structure.
    assert_eq!(pack.calendars.len(), 1);
    let (cal_id, structure) = &pack.calendars[0];
    assert_eq!(cal_id.as_str(), "cal.standard.testcal");
    assert_eq!(structure.name, "Test Cal");

    // Lore: parsed ids + enums.
    assert_eq!(pack.lore.len(), 1);
    let lore = &pack.lore[0];
    assert_eq!(lore.id.as_str(), "lore.root.testgame");
    assert_eq!(lore.kind, "world");
    assert_eq!(lore.tier, serious_tavern::store::LoreTier::Static);
    assert_eq!(lore.visibility, serious_tavern::visibility::Visibility::Gm);
    assert_eq!(lore.scope_anchor.as_str(), "scope.region.hq");

    // Rules: module + entry, entry kind parsed.
    assert_eq!(pack.modules.len(), 1);
    assert_eq!(pack.modules[0].module_id.as_str(), "rule.mod.core");
    assert_eq!(pack.entries.len(), 1);
    let entry = &pack.entries[0];
    assert_eq!(entry.entry_id.as_str(), "rule.entry.first");
    assert_eq!(entry.module_id.as_str(), "rule.mod.core");
    assert_eq!(entry.kind, serious_tavern::rules::RuleKind::Check);

    // Events: day numbers converted to Dates.
    assert_eq!(pack.events.len(), 1);
    let event = &pack.events[0];
    assert_eq!(event.event_id.as_str(), "event.story.intro");
    assert_eq!(event.scheduled_date.day_number(), 5);
    assert_eq!(
        event.visibility,
        serious_tavern::visibility::Visibility::Player
    );
    assert_eq!(event.scope_anchor.as_str(), "scope.region.hq");

    // Scope: kind + instance.
    assert_eq!(pack.scope_kinds.len(), 1);
    assert_eq!(pack.scope_kinds[0].kind, "region");
    assert_eq!(pack.scope_instances.len(), 1);
    assert_eq!(pack.scope_instances[0].id.as_str(), "scope.region.hq");

    // No dangling refs in a closed pack; the report is attached, empty.
    assert!(loaded.dangling.is_empty());

    // Content identity: stable across two loads of the same dir (D7).
    let again = load_game_pack(dir.path()).expect("reload");
    assert_eq!(again.content_hash, loaded.content_hash);
    assert_eq!(loaded.content_hash.len(), 64); // sha256 hex
    assert!(loaded.content_hash.chars().all(|c| c.is_ascii_hexdigit()));
}

// --- D8.2: malformed ids rejected with named errors ---------------------------

/// Assert the error is a named `Invalid` whose message names `file`.
fn assert_invalid_names(err: &GameError, file: &str) {
    match err {
        GameError::Invalid { file: f, raw } => {
            assert_eq!(f, file, "error must name the offending file");
            assert!(!raw.is_empty(), "error must name the offending value");
        }
        other => panic!("expected named Invalid error, got: {other:?}"),
    }
}

#[test]
fn malformed_ids_rejected() {
    // Grammar-bad id (two segments): named error naming the file.
    let dir = PackDir::new("bad-grammar");
    write_valid_pack(&dir);
    dir.write(
        "lore.json",
        &LORE_JSON.replace("\"lore.root.testgame\"", "\"lore.root\""),
    );
    let err = load_game_pack(dir.path()).expect_err("grammar-bad id rejects");
    assert_invalid_names(&err, "lore.json");

    // Unknown domain (grammar-valid, unregistered): named error naming
    // the file (D5.1 — the domain gate lives in the loader).
    let dir = PackDir::new("bad-domain");
    write_valid_pack(&dir);
    dir.write(
        "lore.json",
        &LORE_JSON.replace("\"lore.root.testgame\"", "\"widget.root.x\""),
    );
    let err = load_game_pack(dir.path()).expect_err("unknown domain rejects");
    assert_invalid_names(&err, "lore.json");
    assert!(
        err.to_string().contains("widget"),
        "message must name the offending domain: {err}"
    );
}

// --- D8.3: duplicate ids rejected ---------------------------------------------

#[test]
fn duplicate_ids_rejected() {
    let dir = PackDir::new("duplicate");
    write_valid_pack(&dir);
    // Same lore id twice in one file: pack-wide duplicate detection
    // (D5.3) rejects by name.
    let dup = LORE_JSON.replace(
        r#""lore": ["#,
        r#""lore": [
    {
      "id": "lore.root.testgame",
      "kind": "world",
      "tier": "static",
      "scope_anchor": "scope.region.hq",
      "visibility": "gm",
      "body": {},
      "label": "Duplicate"
    },
    "#,
    );
    dir.write("lore.json", &dup);
    let err = load_game_pack(dir.path()).expect_err("duplicate id rejects");
    match err {
        GameError::Duplicate { id } => {
            assert_eq!(id, "lore.root.testgame");
        }
        other => panic!("expected Duplicate, got: {other:?}"),
    }
}

// --- D8.4: dangling refs surface in ONE report --------------------------------

#[test]
fn dangling_refs_one_report() {
    let dir = PackDir::new("dangling");
    write_valid_pack(&dir);
    // Three refs across three files point at absent ids; one ref
    // (the entry's module_id) stays resolved.
    dir.write(
        "lore.json",
        &LORE_JSON.replace("scope.region.hq", "scope.region.missing"),
    );
    dir.write(
        "rules.json",
        &RULES_JSON.replace(r#""refs": []"#, r#""refs": ["lore.root.absent"]"#),
    );
    dir.write(
        "events.json",
        &EVENTS_JSON.replace(r#""prereqs": []"#, r#""prereqs": ["event.gone.x"]"#),
    );

    // Load-time policy: dangling is NEVER fatal — the pack loads and
    // every unresolved ref appears in ONE report (§1.2, D6).
    let loaded = load_game_pack(dir.path()).expect("dangling refs never fatal");
    let ids: Vec<String> = loaded
        .dangling
        .entries
        .iter()
        .map(|e| e.id.as_str().to_string())
        .collect();
    // Report is sorted (status, then id) and deduped by find_dangling.
    assert_eq!(
        ids,
        vec!["event.gone.x", "lore.root.absent", "scope.region.missing"],
        "ONE report with every unresolved ref, resolved refs absent"
    );
    // A pack carries no tombstones: every entry is Missing (retired≠missing
    // cannot arise at load time).
    assert!(
        loaded
            .dangling
            .entries
            .iter()
            .all(|e| e.status == serious_tavern::ids::RefStatus::Missing)
    );
    // The resolved module ref left no entry.
    assert!(!ids.contains(&"rule.mod.core".to_string()));
}

// --- D8.5: two packs load independently ---------------------------------------

#[test]
fn two_packs_load_independently() {
    let dir_a = PackDir::new("pack-a");
    write_valid_pack(&dir_a);

    // Pack B: a different game — different calendar declaration, lore,
    // and scope. Same shape, different content.
    let dir_b = PackDir::new("pack-b");
    dir_b.write(
        "calendar.json",
        &CAL_JSON
            .replace("cal.standard.testcal", "cal.standard.altcal")
            .replace("Test Cal", "Alt Cal"),
    );
    dir_b.write(
        "lore.json",
        &LORE_JSON
            .replace("lore.root.testgame", "lore.root.altgame")
            .replace("Test lore", "Alt lore"),
    );
    dir_b.write("rules.json", RULES_JSON);
    dir_b.write("events.json", EVENTS_JSON);
    dir_b.write("scope.json", SCOPE_JSON);
    dir_b.write("characters.json", CHARACTERS_JSON);
    dir_b.write("orgs.json", ORGS_JSON);
    dir_b.write("items.json", ITEMS_JSON);
    write_manifest(&dir_b, "altgame", 2);

    // Both load side by side — the loader is store-free, so nothing is
    // shared between loads (no cross-contamination by construction).
    let a = load_game_pack(dir_a.path()).expect("pack A loads");
    let b = load_game_pack(dir_b.path()).expect("pack B loads");

    assert_eq!(a.pack.slug, "testgame");
    assert_eq!(b.pack.slug, "altgame");
    assert_eq!(b.pack.version, 2);
    assert_eq!(a.pack.calendars[0].0.as_str(), "cal.standard.testcal");
    assert_eq!(b.pack.calendars[0].0.as_str(), "cal.standard.altcal");
    assert_eq!(b.pack.calendars[0].1.name, "Alt Cal");
    assert_eq!(a.pack.lore[0].id.as_str(), "lore.root.testgame");
    assert_eq!(b.pack.lore[0].id.as_str(), "lore.root.altgame");
    // Content identity distinguishes the packs (D7).
    assert_ne!(a.content_hash, b.content_hash);

    // Re-loading A after B still yields A's own content and hash.
    let a2 = load_game_pack(dir_a.path()).expect("pack A reloads");
    assert_eq!(a2.content_hash, a.content_hash);
    assert_eq!(a2.pack.slug, "testgame");
}

// --- D8.6: inventory is authoritative -----------------------------------------

#[test]
fn inventory_is_authoritative() {
    // An unlisted file on disk is ignored — even if its content is junk.
    let dir = PackDir::new("unlisted");
    write_valid_pack(&dir);
    dir.write("bonus.json", "{ this is not even JSON");
    let loaded = load_game_pack(dir.path()).expect("unlisted file ignored");
    assert_eq!(loaded.pack.slug, "testgame");

    // A listed-but-missing file is a NAMED Io error (addendum 1): the
    // error names the file that could not be read.
    let dir = PackDir::new("missing");
    write_valid_pack(&dir);
    fs::remove_file(dir.path().join("lore.json")).expect("remove lore.json");
    dir.write(
        "game.json",
        r#"{"slug": "testgame", "version": 1, "content": ["lore.json"]}"#,
    );
    let err = load_game_pack(dir.path()).expect_err("missing file rejects");
    match err {
        GameError::Io { file, .. } => assert_eq!(file, "lore.json"),
        other => panic!("expected named Io error, got: {other:?}"),
    }

    // A listed name outside the known content set is a named error —
    // never silent (D2).
    let dir = PackDir::new("unknown-inventory");
    write_valid_pack(&dir);
    dir.write(
        "game.json",
        r#"{"slug": "testgame", "version": 1, "content": ["mystery.json"]}"#,
    );
    let err = load_game_pack(dir.path()).expect_err("unknown inventory entry rejects");
    assert_invalid_names(&err, "game.json");
}

// --- D8.7: negative day numbers rejected --------------------------------------

#[test]
fn negative_day_rejected() {
    let dir = PackDir::new("negative-day");
    write_valid_pack(&dir);
    dir.write(
        "events.json",
        &EVENTS_JSON.replace(r#""scheduled_day": 5"#, r#""scheduled_day": -1"#),
    );
    let err = load_game_pack(dir.path()).expect_err("negative day rejects");
    assert_invalid_names(&err, "events.json");
    assert!(
        err.to_string().contains("-1"),
        "message must name the offending day: {err}"
    );
}

// --- review/QA fix round 1: coverage gaps (QA F2) + NIT-1 path -----------------

#[test]
fn json_error_names_file() {
    // D2: a file that is not valid JSON for its wire shape is a named
    // Json error carrying the file and a bounded preview.
    let dir = PackDir::new("bad-json");
    write_valid_pack(&dir);
    dir.write("lore.json", "{ not json at all");
    let err = load_game_pack(dir.path()).expect_err("malformed JSON rejects");
    match err {
        GameError::Json { file, raw } => {
            assert_eq!(file, "lore.json");
            assert!(!raw.is_empty(), "error carries a bounded preview");
        }
        other => panic!("expected named Json error, got: {other:?}"),
    }
}

#[test]
fn short_inventory_rejected() {
    // D2: the pack format requires all eight known content files to be
    // listed; a partial inventory is a NAMED authoring error — not
    // labeled internal (review NIT-1: reachable from authoring input).
    let dir = PackDir::new("short-inventory");
    write_valid_pack(&dir);
    dir.write(
        "game.json",
        r#"{"slug": "testgame", "version": 1, "content": ["calendar.json", "lore.json"]}"#,
    );
    let err = load_game_pack(dir.path()).expect_err("partial inventory rejects");
    assert_invalid_names(&err, "game.json");
    assert!(
        err.to_string().contains("rules.json"),
        "error must name the first missing content file: {err}"
    );
    assert!(
        !err.to_string().contains("internal:"),
        "reachable authoring error must not be labeled internal: {err}"
    );
}

#[test]
fn hash_changes_with_content_bytes() {
    // D7: byte changes ⇒ different hashes (same file names, same ids —
    // only the lore body text differs).
    let dir = PackDir::new("hash-bytes");
    write_valid_pack(&dir);
    let before = load_game_pack(dir.path()).expect("load");
    dir.write(
        "lore.json",
        &LORE_JSON.replace("\"Test lore\"", "\"Test lore, edited\""),
    );
    let after = load_game_pack(dir.path()).expect("reload");
    assert_ne!(before.content_hash, after.content_hash);
}

#[test]
fn cross_file_duplicate_rejected() {
    // D5.3 pack-wide: a rule entry reusing a module's definition id is
    // rejected by name (the shared `seen` set spans all definition ids).
    let dir = PackDir::new("cross-dup");
    write_valid_pack(&dir);
    dir.write(
        "rules.json",
        &RULES_JSON.replace(
            r#""entry_id": "rule.entry.first""#,
            r#""entry_id": "rule.mod.core""#,
        ),
    );
    let err = load_game_pack(dir.path()).expect_err("duplicate definition id rejects");
    match err {
        GameError::Duplicate { id } => assert_eq!(id, "rule.mod.core"),
        other => panic!("expected Duplicate, got: {other:?}"),
    }
}

// --- T7 (D5): baseline entity content — characters / orgs / items --------------

/// Assert the error is a named `Json` error whose file is `file`.
fn assert_json_names(err: &GameError, file: &str) {
    match err {
        GameError::Json { file: f, .. } => {
            assert_eq!(f, file, "error must name the offending file");
        }
        other => panic!("expected named Json error, got: {other:?}"),
    }
}

#[test]
fn baseline_entities_load_typed() {
    // Happy path: the three baseline files load as typed recs — parsed
    // ids, ORDERED members (array order is data, §4.3), preserved qty,
    // preserved bodies, nullable refs parsed; the pack's dangling
    // report stays empty because every ref resolves in-pack; and the
    // content hash stays stable across reloads (D7).
    let dir = PackDir::new("baseline-typed");
    write_valid_pack(&dir);
    // Two chars so the org's member order can be pinned against
    // alphabetical order.
    dir.write(
        "characters.json",
        r#"{
  "characters": [
    {"id": "char.npc.guide", "label": "Test guide", "kind": "npc", "body": {}},
    {"id": "char.npc.ally", "label": "Ally", "kind": "npc", "body": {"hp": 10}}
  ]
}"#,
    );
    dir.write(
        "orgs.json",
        r#"{
  "orgs": [
    {
      "id": "org.faction.testguild",
      "label": "Test Guild",
      "kind": "faction",
      "body": {},
      "members": ["char.npc.guide", "char.npc.ally"],
      "cohesion_level": "cohesive",
      "stock": [{"item_ref": "item.catalog.potion", "qty": 3}],
      "scope_anchor": "scope.region.hq"
    }
  ]
}"#,
    );

    let loaded = load_game_pack(dir.path()).expect("baseline pack loads");
    let pack = &loaded.pack;

    // Characters: parsed ids + verbatim bodies.
    assert_eq!(pack.characters.len(), 2);
    assert_eq!(pack.characters[0].id.as_str(), "char.npc.guide");
    assert_eq!(pack.characters[0].label, "Test guide");
    assert_eq!(pack.characters[0].kind, "npc");
    assert_eq!(pack.characters[0].body, serde_json::json!({}));
    assert_eq!(pack.characters[1].id.as_str(), "char.npc.ally");
    assert_eq!(pack.characters[1].body, serde_json::json!({"hp": 10}));

    // Orgs: parsed ids, member order preserved verbatim (NOT sorted),
    // stock refs + qty preserved, scope anchor parsed.
    assert_eq!(pack.orgs.len(), 1);
    let org = &pack.orgs[0];
    assert_eq!(org.id.as_str(), "org.faction.testguild");
    assert_eq!(org.kind, "faction");
    let member_ids: Vec<&str> = org.members.iter().map(|m| m.as_str()).collect();
    assert_eq!(
        member_ids,
        vec!["char.npc.guide", "char.npc.ally"],
        "member array order IS data (§4.3) — written order differs from sorted order, so a sorting loader would fail this"
    );
    assert_eq!(org.cohesion_level, "cohesive");
    assert_eq!(org.stock.len(), 1);
    assert_eq!(org.stock[0].item_ref.as_str(), "item.catalog.potion");
    assert_eq!(org.stock[0].qty, 3);
    assert_eq!(
        org.scope_anchor.as_ref().unwrap().as_str(),
        "scope.region.hq"
    );

    // Items: parsed catalog ids, null grammar-only resclass seam.
    assert_eq!(pack.items.len(), 1);
    let item = &pack.items[0];
    assert_eq!(item.catalog_id.as_str(), "item.catalog.potion");
    assert_eq!(item.name, "Potion");
    assert!(item.resclass_ref.is_none());
    assert_eq!(item.properties, serde_json::json!({}));

    // Closed pack: no dangling refs.
    assert!(loaded.dangling.is_empty());

    // Content identity: stable across two loads of the same dir (D7).
    let again = load_game_pack(dir.path()).expect("reload");
    assert_eq!(again.content_hash, loaded.content_hash);
}

#[test]
fn baseline_entities_named_errors() {
    // Malformed JSON in each new file: named Json error naming the file.
    for (file, contents) in [
        ("characters.json", "{ not json"),
        ("orgs.json", "{ not json"),
        ("items.json", "{ not json"),
    ] {
        let dir = PackDir::new("baseline-malformed");
        write_valid_pack(&dir);
        dir.write(file, contents);
        let err = load_game_pack(dir.path()).expect_err("malformed JSON rejects");
        assert_json_names(&err, file);
    }

    // Wrong-domain ids in each new file: named Invalid naming the file.
    let dir = PackDir::new("baseline-char-domain");
    write_valid_pack(&dir);
    dir.write(
        "characters.json",
        &CHARACTERS_JSON.replace("char.npc.guide", "widget.npc.guide"),
    );
    let err = load_game_pack(dir.path()).expect_err("wrong-domain char id rejects");
    assert_invalid_names(&err, "characters.json");

    let dir = PackDir::new("baseline-org-domain");
    write_valid_pack(&dir);
    dir.write(
        "orgs.json",
        &ORGS_JSON.replace("org.faction.testguild", "char.npc.guide"),
    );
    let err = load_game_pack(dir.path()).expect_err("wrong-domain org id rejects");
    assert_invalid_names(&err, "orgs.json");

    let dir = PackDir::new("baseline-item-domain");
    write_valid_pack(&dir);
    dir.write(
        "items.json",
        &ITEMS_JSON.replace("item.catalog.potion", "char.npc.guide"),
    );
    let err = load_game_pack(dir.path()).expect_err("wrong-domain item id rejects");
    assert_invalid_names(&err, "items.json");

    // Kind/id mismatch (the store gate, named HERE not at materialization).
    let dir = PackDir::new("baseline-kind-mismatch");
    write_valid_pack(&dir);
    dir.write(
        "characters.json",
        &CHARACTERS_JSON.replace(r#""kind": "npc""#, r#""kind": "player""#),
    );
    let err = load_game_pack(dir.path()).expect_err("kind mismatch rejects");
    assert_invalid_names(&err, "characters.json");
    assert!(
        err.to_string().contains("kind"),
        "message must name the mismatch: {err}"
    );

    // Empty item name (the items store EmptyName guard, mirrored).
    let dir = PackDir::new("baseline-empty-name");
    write_valid_pack(&dir);
    dir.write(
        "items.json",
        &ITEMS_JSON.replace(r#""name": "Potion""#, r#""name": """#),
    );
    let err = load_game_pack(dir.path()).expect_err("empty item name rejects");
    assert_invalid_names(&err, "items.json");

    // Empty character label (the characters store EmptyLabel guard,
    // mirrored — refuse at the authoring surface, not at
    // materialization; the qty precedent).
    let dir = PackDir::new("baseline-empty-label");
    write_valid_pack(&dir);
    dir.write(
        "characters.json",
        &CHARACTERS_JSON.replace(r#""label": "Test guide""#, r#""label": """#),
    );
    let err = load_game_pack(dir.path()).expect_err("empty char label rejects");
    assert_invalid_names(&err, "characters.json");
    assert!(
        err.to_string().contains("label"),
        "message must name the label: {err}"
    );

    // Empty cohesion_level (the orgs store EmptyCohesionLevel guard,
    // mirrored — refuse at the authoring surface, not at
    // materialization; the qty precedent).
    let dir = PackDir::new("baseline-empty-cohesion");
    write_valid_pack(&dir);
    dir.write(
        "orgs.json",
        &ORGS_JSON.replace(r#""cohesion_level": "cohesive""#, r#""cohesion_level": """#),
    );
    let err = load_game_pack(dir.path()).expect_err("empty cohesion_level rejects");
    assert_invalid_names(&err, "orgs.json");
    assert!(
        err.to_string().contains("cohesion_level"),
        "message must name cohesion_level: {err}"
    );

    // Org refs with wrong domains: named Invalid naming orgs.json.
    let dir = PackDir::new("baseline-member-domain");
    write_valid_pack(&dir);
    dir.write(
        "orgs.json",
        &ORGS_JSON.replace(
            r#""members": ["char.npc.guide"]"#,
            r#""members": ["widget.npc.x"]"#,
        ),
    );
    let err = load_game_pack(dir.path()).expect_err("wrong-domain member ref rejects");
    assert_invalid_names(&err, "orgs.json");

    let dir = PackDir::new("baseline-stock-domain");
    write_valid_pack(&dir);
    dir.write(
        "orgs.json",
        &ORGS_JSON.replace(
            r#""item_ref": "item.catalog.potion""#,
            r#""item_ref": "char.npc.guide""#,
        ),
    );
    let err = load_game_pack(dir.path()).expect_err("wrong-domain stock ref rejects");
    assert_invalid_names(&err, "orgs.json");

    // Negative stock qty (the orgs store BadStockQty gate, mirrored —
    // grammar → qty order: a well-formed ref + negative qty refuses
    // HERE, named, not at materialization).
    let dir = PackDir::new("baseline-stock-qty");
    write_valid_pack(&dir);
    dir.write(
        "orgs.json",
        &ORGS_JSON.replace(r#""qty": 3"#, r#""qty": -1"#),
    );
    let err = load_game_pack(dir.path()).expect_err("negative stock qty rejects");
    assert_invalid_names(&err, "orgs.json");
    assert!(
        err.to_string().contains("qty"),
        "message must name the qty: {err}"
    );
}

#[test]
fn baseline_duplicate_ids_rejected() {
    // Pack-wide duplicate detection (D5.3) covers the new definition
    // domains: characters, orgs, item catalogs.
    let dir = PackDir::new("baseline-char-dup");
    write_valid_pack(&dir);
    dir.write(
        "characters.json",
        &CHARACTERS_JSON.replace(
            r#""characters": ["#,
            r#""characters": [
    {"id": "char.npc.guide", "label": "Duplicate", "kind": "npc", "body": {}},
    "#,
        ),
    );
    let err = load_game_pack(dir.path()).expect_err("duplicate char id rejects");
    match err {
        GameError::Duplicate { id } => assert_eq!(id, "char.npc.guide"),
        other => panic!("expected Duplicate, got: {other:?}"),
    }

    let dir = PackDir::new("baseline-org-dup");
    write_valid_pack(&dir);
    dir.write(
        "orgs.json",
        &ORGS_JSON.replace(
            r#""orgs": ["#,
            r#""orgs": [
    {
      "id": "org.faction.testguild",
      "label": "Duplicate",
      "kind": "faction",
      "body": {},
      "members": [],
      "cohesion_level": "cohesive",
      "stock": [],
      "scope_anchor": null
    },
    "#,
        ),
    );
    let err = load_game_pack(dir.path()).expect_err("duplicate org id rejects");
    match err {
        GameError::Duplicate { id } => assert_eq!(id, "org.faction.testguild"),
        other => panic!("expected Duplicate, got: {other:?}"),
    }

    let dir = PackDir::new("baseline-item-dup");
    write_valid_pack(&dir);
    dir.write(
        "items.json",
        &ITEMS_JSON.replace(
            r#""items": ["#,
            r#""items": [
    {
      "catalog_id": "item.catalog.potion",
      "name": "Duplicate",
      "description": "",
      "category": "",
      "resclass_ref": null,
      "properties": {}
    },
    "#,
        ),
    );
    let err = load_game_pack(dir.path()).expect_err("duplicate item id rejects");
    match err {
        GameError::Duplicate { id } => assert_eq!(id, "item.catalog.potion"),
        other => panic!("expected Duplicate, got: {other:?}"),
    }
}

#[test]
fn baseline_dangling_refs_reported() {
    // Org refs are pack-wide dangling refs (D3): members → char.*,
    // stock → item.catalog.*, scope_anchor → scope.*. Unresolved ones
    // land in the ONE report as Missing; the item's resclass_ref is a
    // GRAMMAR-ONLY seam (T5 precedent) and must NOT be collected.
    let dir = PackDir::new("baseline-dangling");
    write_valid_pack(&dir);
    dir.write(
        "orgs.json",
        r#"{
  "orgs": [
    {
      "id": "org.faction.testguild",
      "label": "Test Guild",
      "kind": "faction",
      "body": {},
      "members": ["char.npc.absent"],
      "cohesion_level": "cohesive",
      "stock": [{"item_ref": "item.catalog.absent", "qty": 1}],
      "scope_anchor": "scope.region.missing"
    }
  ]
}"#,
    );
    dir.write(
        "items.json",
        &ITEMS_JSON.replace(
            r#""resclass_ref": null"#,
            r#""resclass_ref": "resclass.healing.absent""#,
        ),
    );

    let loaded = load_game_pack(dir.path()).expect("dangling refs never fatal");
    let ids: Vec<String> = loaded
        .dangling
        .entries
        .iter()
        .map(|e| e.id.as_str().to_string())
        .collect();
    assert_eq!(
        ids,
        vec![
            "char.npc.absent",
            "item.catalog.absent",
            "scope.region.missing"
        ],
        "ONE report with every unresolved org ref, sorted + deduped"
    );
    assert!(
        !ids.contains(&"resclass.healing.absent".to_string()),
        "resclass_ref is grammar-only (D3): never collected into the dangling report"
    );
}

#[test]
fn baseline_hash_sensitivity() {
    // D7: byte changes in ANY content file change the hash — the three
    // new files included (hash_files covers the whole manifest inventory).
    for (file, before, after) in [
        (
            "characters.json",
            CHARACTERS_JSON.to_string(),
            CHARACTERS_JSON.replace("Test guide", "Test guide, edited"),
        ),
        (
            "orgs.json",
            ORGS_JSON.to_string(),
            ORGS_JSON.replace("Test Guild", "Test Guild, edited"),
        ),
        (
            "items.json",
            ITEMS_JSON.to_string(),
            ITEMS_JSON.replace("\"Potion\"", "\"Potion, edited\""),
        ),
    ] {
        let dir = PackDir::new("baseline-hash");
        write_valid_pack(&dir);
        let base = load_game_pack(dir.path()).expect("load");
        assert_eq!(fs::read_to_string(dir.path().join(file)).unwrap(), before);
        dir.write(file, &after);
        let edited = load_game_pack(dir.path()).expect("reload");
        assert_ne!(
            base.content_hash, edited.content_hash,
            "{file} bytes must affect the content hash"
        );
    }
}

#[test]
fn baseline_validation_order_pinned() {
    // Per-file order (T7 hard constraint): id grammar FIRST, then
    // shape/refs. An item with BOTH an empty name and a wrong-domain
    // resclass_ref must fail on the name check (shape) — proving the
    // name guard ran before the resclass ref parse.
    let dir = PackDir::new("baseline-order");
    write_valid_pack(&dir);
    dir.write(
        "items.json",
        &ITEMS_JSON
            .replace(r#""name": "Potion""#, r#""name": """#)
            .replace(r#""resclass_ref": null"#, r#""resclass_ref": "char.npc.x""#),
    );
    let err = load_game_pack(dir.path()).expect_err("invalid item rejects");
    assert_invalid_names(&err, "items.json");
    assert!(
        err.to_string().contains("name must not be empty"),
        "shape check must run before the resclass ref parse: {err}"
    );

    // ...and grammar runs before shape: a grammar-bad id with an empty
    // name fails on the id, never reaching the name guard.
    let dir = PackDir::new("baseline-order-grammar");
    write_valid_pack(&dir);
    dir.write(
        "items.json",
        &ITEMS_JSON
            .replace(
                r#""catalog_id": "item.catalog.potion""#,
                r#""catalog_id": "item.catalog""#,
            )
            .replace(r#""name": "Potion""#, r#""name": """#),
    );
    let err = load_game_pack(dir.path()).expect_err("grammar-bad item id rejects");
    assert_invalid_names(&err, "items.json");
    assert!(
        !err.to_string().contains("name must not be empty"),
        "id grammar must run before the name guard: {err}"
    );
}

#[test]
fn baseline_kind_and_ref_gates_pinned() {
    // D5.2 "bad id domain/kind PER FILE" — the remaining named gates on
    // the new files: an org kind disagreeing with its id's kind segment
    // (the orgs store gate, mirrored HERE), an item id whose kind
    // segment is not `catalog`, and wrong-domain org scope_anchor /
    // item resclass_ref refs. Each rejects with a named Invalid
    // carrying the file.
    //
    // D5.3 boundary (why no cross-domain Duplicate test exists): ids
    // are `<domain>.<kind>.<slug>` (identity.rs) and every file
    // enforces its own disjoint domain prefix via `parse_id_in`
    // (loader.rs), so two definition files can never register the
    // same id string — a literal "char id also used as org id"
    // collision is unconstructible. The constructible reuse attempt
    // (a char.* id in orgs.json) rejects as wrong-domain Invalid
    // BEFORE dedup registration — pinned by the baseline-org-domain
    // subcase of `baseline_entities_named_errors`; the shared
    // pack-wide `seen` mechanism is pinned by
    // `cross_file_duplicate_rejected`.

    // Org kind mismatch: kind 'guild' vs the id's kind segment 'faction'.
    let dir = PackDir::new("baseline-org-kind");
    write_valid_pack(&dir);
    dir.write(
        "orgs.json",
        &ORGS_JSON.replace(r#""kind": "faction""#, r#""kind": "guild""#),
    );
    let err = load_game_pack(dir.path()).expect_err("org kind mismatch rejects");
    assert_invalid_names(&err, "orgs.json");
    assert!(
        err.to_string().contains("kind"),
        "message must name the mismatch: {err}"
    );

    // Item id with a non-`catalog` kind segment: grammar-valid
    // (`item.owned.potion` parses) but not an `item.catalog.*` id.
    let dir = PackDir::new("baseline-item-kind");
    write_valid_pack(&dir);
    dir.write(
        "items.json",
        &ITEMS_JSON.replace(
            r#""catalog_id": "item.catalog.potion""#,
            r#""catalog_id": "item.owned.potion""#,
        ),
    );
    let err = load_game_pack(dir.path()).expect_err("wrong item kind segment rejects");
    assert_invalid_names(&err, "items.json");
    assert!(
        err.to_string().contains("item.catalog"),
        "message must require the catalog kind: {err}"
    );

    // Org scope_anchor with a wrong-domain ref (char.* not scope.*).
    let dir = PackDir::new("baseline-anchor-domain");
    write_valid_pack(&dir);
    dir.write(
        "orgs.json",
        &ORGS_JSON.replace(
            r#""scope_anchor": "scope.region.hq""#,
            r#""scope_anchor": "char.npc.guide""#,
        ),
    );
    let err = load_game_pack(dir.path()).expect_err("wrong-domain scope_anchor rejects");
    assert_invalid_names(&err, "orgs.json");
    assert!(
        err.to_string().contains("scope"),
        "message must name the expected domain: {err}"
    );

    // Item resclass_ref with a wrong-domain ref (char.* not
    // resclass.*) — the grammar-only seam is still DOMAIN-checked.
    let dir = PackDir::new("baseline-resclass-domain");
    write_valid_pack(&dir);
    dir.write(
        "items.json",
        &ITEMS_JSON.replace(r#""resclass_ref": null"#, r#""resclass_ref": "char.npc.x""#),
    );
    let err = load_game_pack(dir.path()).expect_err("wrong-domain resclass_ref rejects");
    assert_invalid_names(&err, "items.json");
    assert!(
        err.to_string().contains("resclass"),
        "message must name the expected domain: {err}"
    );
}
