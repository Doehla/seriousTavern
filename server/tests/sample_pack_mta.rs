//! Throwaway validation harness for task 0009 (decision D3): loads the
//! gitignored Mage: The Awakening sample pack under
//! `sample_settings/mage_the_awakening/` via the production loader and
//! asserts the skeleton loads cleanly. Kept until T5, DELETED before
//! ship — no code change ships from this file (pattern: game_pack.rs).

use std::path::Path;

use serious_tavern::game::load_game_pack;

#[test]
fn sample_pack_mta_loads() {
    // Resolve the pack dir robustly from the crate manifest, independent
    // of the test runner's working directory.
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sample_settings/mage_the_awakening");

    let loaded = load_game_pack(&dir).expect("sample pack skeleton loads");
    let pack = &loaded.pack;

    // Manifest identity (decision D1: slug matches the source book).
    assert_eq!(pack.slug, "mage_the_awakening");
    assert_eq!(pack.version, 1);

    // T1 skeleton: all eight content files are empty shells — every
    // typed collection on GamePack must be empty.
    assert!(pack.calendars.is_empty(), "calendars must be empty");
    assert!(pack.lore.is_empty(), "lore must be empty");
    assert!(pack.modules.is_empty(), "modules must be empty");
    assert!(pack.entries.is_empty(), "entries must be empty");
    assert!(pack.events.is_empty(), "events must be empty");
    assert!(pack.scope_kinds.is_empty(), "scope kinds must be empty");
    assert!(
        pack.scope_instances.is_empty(),
        "scope instances must be empty"
    );
    assert!(pack.characters.is_empty(), "characters must be empty");
    assert!(pack.orgs.is_empty(), "orgs must be empty");
    assert!(pack.items.is_empty(), "items must be empty");

    // An empty pack carries no refs at all, so the pack-wide dangling
    // report must be empty (load-time policy, §1.2).
    assert!(loaded.dangling.is_empty(), "dangling report must be empty");

    // Content identity (D7): sha256 hex, present on every successful load.
    assert_eq!(loaded.content_hash.len(), 64);
    assert!(loaded.content_hash.chars().all(|c| c.is_ascii_hexdigit()));
}
