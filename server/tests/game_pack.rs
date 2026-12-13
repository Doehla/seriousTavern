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

/// Write a complete valid pack (all five content files + manifest).
fn write_valid_pack(dir: &PackDir) {
    dir.write("calendar.json", CAL_JSON);
    dir.write("lore.json", LORE_JSON);
    dir.write("rules.json", RULES_JSON);
    dir.write("events.json", EVENTS_JSON);
    dir.write("scope.json", SCOPE_JSON);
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
    // D2: the pack format requires all five known content files to be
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
