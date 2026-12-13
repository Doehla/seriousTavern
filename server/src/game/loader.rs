//! Thin game pack loader (task 0006-T8): game directory → typed content.
//!
//! Store-free by construction (no store/DAL dependency — the only
//! `store::` import is the pure [`LoreTier`](crate::store::LoreTier) enum;
//! thin loader, user decision 2026-12-12): read once at story creation (T9),
//! which materializes the typed content into the story's store.
//! Validation per §1.2: ID grammar + registered domains (named errors),
//! duplicates by name, and a one-pass pack-wide dangling check that
//! attaches a report to the loaded pack — never fatal (load-time policy;
//! retired≠missing does not arise: a pack carries no tombstones, so the
//! report is Missing-only by construction).

use std::collections::BTreeSet;
use std::path::Path;

use serde::de::DeserializeOwned;

use crate::calendar::{CalendarStructure, Date};
use crate::campaign::sha256_hex;
use crate::ids::{
    BUILTIN_DOMAINS, DanglingReport, EntityId, find_dangling, index_ids, is_word_segment,
};
use crate::rules::RuleKind;
use crate::store::LoreTier;
use crate::visibility::Visibility;

use super::errors::GameError;
use super::types::*;

/// Parse result of `rules.json`: modules, entries, and collected refs.
type RulesOut = (Vec<ModuleRec>, Vec<EntryRec>, Vec<EntityId>);
/// Parse result of `scope.json`: kinds, instances, and collected refs.
type ScopeOut = (Vec<KindRec>, Vec<InstanceRec>, Vec<EntityId>);

/// A loaded pack: typed content + content identity + the load-time
/// dangling report (D1). T9 decides gating at materialization; the
/// report itself is never fatal here.
#[derive(Debug)]
pub struct LoadedPack {
    /// The validated, typed pack content.
    pub pack: GamePack,
    /// Deterministic content hash (D7): equal packs ⇒ equal hashes,
    /// byte changes ⇒ different hashes. T9 records it in the story
    /// manifest.
    pub content_hash: String,
    /// One-pass pack-wide unresolved-ref report (§1.2; D6).
    pub dangling: DanglingReport,
}

// --- helpers (named errors, D5) ----------------------------------------------

/// Read a pack file as UTF-8; io failures name the file (D2).
fn read_file(dir: &Path, name: &str) -> Result<String, GameError> {
    std::fs::read_to_string(dir.join(name)).map_err(|source| GameError::Io {
        file: name.to_string(),
        source,
    })
}

/// Parse pack JSON; failures name the file and carry a bounded preview
/// of the raw content (the `raw` field is capped so huge files stay
/// debuggable). Unknown keys are skipped (§1.8 tolerance — no
/// `deny_unknown_fields` on any wire type).
fn parse_json<T: DeserializeOwned>(file: &str, raw: &str) -> Result<T, GameError> {
    serde_json::from_str(raw).map_err(|_| GameError::Json {
        file: file.to_string(),
        raw: preview(raw),
    })
}

/// Bounded preview of raw content for error messages (first 160 chars).
fn preview(raw: &str) -> String {
    const LIMIT: usize = 160;
    // Collect at most LIMIT+1 chars: never walk the whole file just to
    // decide whether to append the ellipsis (review NIT-2).
    let head: Vec<char> = raw.chars().take(LIMIT + 1).collect();
    if head.len() > LIMIT {
        let mut s: String = head[..LIMIT].iter().collect();
        s.push('…');
        s
    } else {
        head.into_iter().collect()
    }
}
/// Parse an id: §1.2 grammar, then the registered-domain check (D5.1).
/// Both failures are named `Invalid` errors carrying the file (D8.2);
/// the grammar failure wraps the [`IdError`](crate::ids::IdError) reason.
fn parse_id(file: &str, raw: &str) -> Result<EntityId, GameError> {
    let id = EntityId::parse(raw).map_err(|e| GameError::Invalid {
        file: file.to_string(),
        raw: format!("'{raw}' is not a valid id ({e})"),
    })?;
    if !BUILTIN_DOMAINS.contains(&id.domain()) {
        return Err(GameError::Invalid {
            file: file.to_string(),
            raw: format!("'{raw}' uses unregistered domain '{}'", id.domain()),
        });
    }
    Ok(id)
}

/// Parse an id AND require the per-file expected domain (D5.1): a
/// wrong-domain id is a named error naming the file and the id.
fn parse_id_in(file: &str, raw: &str, domain: &str) -> Result<EntityId, GameError> {
    let id = parse_id(file, raw)?;
    if id.domain() != domain {
        return Err(GameError::Invalid {
            file: file.to_string(),
            raw: format!("'{raw}' is not a {domain}.* id"),
        });
    }
    Ok(id)
}

/// Validate a word-segment value (D5.2): kind names, parent kinds. The
/// grammar lives in the shared §1.2 guard (`is_word_segment`, crate-wide).
fn word_segment(file: &str, what: &str, raw: &str) -> Result<String, GameError> {
    if is_word_segment(raw) {
        Ok(raw.to_string())
    } else {
        Err(GameError::Invalid {
            file: file.to_string(),
            raw: format!("{what} '{raw}' is not a word segment"),
        })
    }
}

/// Parse `calendar.json`: every `cal_id` must be a `cal.*` id; the
/// structure validates against the calendar module's own §3.4 surface
/// (a malformed structure is a named error here, not at T9).
fn load_calendar(file: &str, raw: &str) -> Result<Vec<(EntityId, CalendarStructure)>, GameError> {
    let parsed: CalendarFile = parse_json(file, raw)?;
    let mut out = Vec::new();
    for decl in parsed.calendars {
        let id = parse_id_in(file, &decl.cal_id, "cal")?;
        decl.structure.validate().map_err(|e| GameError::Invalid {
            file: file.to_string(),
            raw: format!("calendar '{}': {e}", decl.cal_id),
        })?;
        out.push((id, decl.structure));
    }
    Ok(out)
}

/// Parse `lore.json`: `lore.*` ids, word-segment kinds, tier/visibility
/// strings parsed through their own surfaces (named `Invalid` on unknown
/// strings). `scope_anchor` is a ref: unresolved anchors land in the
/// dangling report (D6), not a hard error.
fn load_lore(file: &str, raw: &str) -> Result<(Vec<LoreRec>, Vec<EntityId>), GameError> {
    let parsed: LoreFile = parse_json(file, raw)?;
    let mut out = Vec::new();
    let mut refs = Vec::new();
    for wire in parsed.lore {
        let id = parse_id_in(file, &wire.id, "lore")?;
        let kind = word_segment(file, "lore kind", &wire.kind)?;
        let tier = LoreTier::parse(&wire.tier).ok_or_else(|| GameError::Invalid {
            file: file.to_string(),
            raw: format!("lore '{}': unknown tier '{}'", wire.id, wire.tier),
        })?;
        let scope_anchor = parse_id(file, &wire.scope_anchor)?;
        refs.push(scope_anchor.clone());
        let visibility = Visibility::parse(&wire.visibility).ok_or_else(|| GameError::Invalid {
            file: file.to_string(),
            raw: format!(
                "lore '{}': unknown visibility '{}'",
                wire.id, wire.visibility
            ),
        })?;
        out.push(LoreRec {
            id,
            kind,
            tier,
            scope_anchor,
            visibility,
            body: wire.body,
            label: wire.label,
        });
    }
    Ok((out, refs))
}

/// Parse `rules.json`: `rule.*` module + entry ids, `RuleKind::parse`
/// kinds. Entry `module_id` and `refs` are refs (D5.5/D6): unresolved
/// ones land in the dangling report, not a hard error.
fn load_rules(file: &str, raw: &str) -> Result<RulesOut, GameError> {
    let parsed: RulesFile = parse_json(file, raw)?;
    let mut modules = Vec::new();
    let mut entries = Vec::new();
    let mut refs = Vec::new();
    for wire in parsed.modules {
        let module_id = parse_id_in(file, &wire.module_id, "rule")?;
        modules.push(ModuleRec {
            module_id,
            label: wire.label,
            body: wire.body,
        });
    }
    for wire in parsed.entries {
        let entry_id = parse_id_in(file, &wire.entry_id, "rule")?;
        let module_id = parse_id_in(file, &wire.module_id, "rule")?;
        refs.push(module_id.clone());
        let kind = RuleKind::parse(&wire.kind).ok_or_else(|| GameError::Invalid {
            file: file.to_string(),
            raw: format!(
                "rule entry '{}': unknown kind '{}'",
                wire.entry_id, wire.kind
            ),
        })?;
        let mut parsed_refs = Vec::new();
        for raw_ref in wire.refs {
            let rid = parse_id(file, &raw_ref)?;
            refs.push(rid.clone());
            parsed_refs.push(rid);
        }
        entries.push(EntryRec {
            entry_id,
            module_id,
            kind,
            refs: parsed_refs,
            body: wire.body,
        });
    }
    Ok((modules, entries, refs))
}

/// Day number → [`Date`] (named `Invalid` on negatives, D8.7).
fn day_to_date(file: &str, id: &str, what: &str, day: i64) -> Result<Date, GameError> {
    Date::try_from_day_number(day).map_err(|e| GameError::Invalid {
        file: file.to_string(),
        raw: format!("{id}: {what} {day} is invalid ({e})"),
    })
}

/// Parse `events.json`: `event.*` ids, visibility strings, day numbers →
/// `Date`s. `prereqs`, `scope_anchor`, and `resource_reqs` ids are refs:
/// unresolved ones land in the dangling report (D6), not a hard error.
fn load_events(file: &str, raw: &str) -> Result<(Vec<EventRec>, Vec<EntityId>), GameError> {
    let parsed: EventsFile = parse_json(file, raw)?;
    let mut out = Vec::new();
    let mut refs = Vec::new();
    for wire in parsed.events {
        let event_id = parse_id_in(file, &wire.event_id, "event")?;
        let scope_anchor = parse_id(file, &wire.scope_anchor)?;
        refs.push(scope_anchor.clone());
        let scheduled_date =
            day_to_date(file, &wire.event_id, "scheduled_day", wire.scheduled_day)?;
        let mut window_start = None;
        if let Some(d) = wire.window_start {
            window_start = Some(day_to_date(file, &wire.event_id, "window_start", d)?);
        }
        let mut window_end = None;
        if let Some(d) = wire.window_end {
            window_end = Some(day_to_date(file, &wire.event_id, "window_end", d)?);
        }
        let visibility = Visibility::parse(&wire.visibility).ok_or_else(|| GameError::Invalid {
            file: file.to_string(),
            raw: format!(
                "event '{}': unknown visibility '{}'",
                wire.event_id, wire.visibility
            ),
        })?;
        let mut prereqs = Vec::new();
        for raw_pre in wire.prereqs {
            let pid = parse_id(file, &raw_pre)?;
            refs.push(pid.clone());
            prereqs.push(pid);
        }
        let mut resource_reqs = Vec::new();
        for req in wire.resource_reqs {
            let rid = parse_id(file, &req.id)?;
            refs.push(rid.clone());
            resource_reqs.push(ResourceReqRec {
                id: rid,
                qty: req.qty,
            });
        }
        out.push(EventRec {
            event_id,
            scope_anchor,
            scheduled_date,
            window_start,
            window_end,
            player_agreed: wire.player_agreed,
            undecided: wire.undecided,
            world_event: wire.world_event,
            visibility,
            prereqs,
            resource_reqs,
        });
    }
    Ok((out, refs))
}

/// Parse `scope.json`. Hard checks (D5.4): kind names are word segments;
/// `parent_kind` must name a declared kind or be absent (root); an
/// instance's kind must name a declared kind. `parent` is a ref: an
/// unresolved parent lands in the dangling report (D6), not a hard
/// error — load-time policy.
fn load_scope(file: &str, raw: &str) -> Result<ScopeOut, GameError> {
    let parsed: ScopeFile = parse_json(file, raw)?;
    let mut kinds = Vec::new();
    for wire in parsed.kinds {
        let kind = word_segment(file, "scope kind", &wire.kind)?;
        let mut parent_kind = None;
        if let Some(pk) = &wire.parent_kind {
            parent_kind = Some(word_segment(file, "parent kind", pk)?);
        }
        kinds.push(KindRec {
            kind,
            parent_kind,
            label: wire.label,
        });
    }
    // Two-pass within the file: kinds may declare parents in any order.
    let kind_names: BTreeSet<String> = kinds.iter().map(|k| k.kind.clone()).collect();
    for k in &kinds {
        let Some(pk) = &k.parent_kind else {
            continue;
        };
        if !kind_names.contains(pk) {
            return Err(GameError::Invalid {
                file: file.to_string(),
                raw: format!("scope kind '{}': unknown parent kind '{pk}'", k.kind),
            });
        }
    }
    let mut instances = Vec::new();
    let mut refs = Vec::new();
    for wire in parsed.instances {
        let id = parse_id_in(file, &wire.id, "scope")?;
        if !kind_names.contains(&wire.kind) {
            return Err(GameError::Invalid {
                file: file.to_string(),
                raw: format!("scope instance '{}': unknown kind '{}'", wire.id, wire.kind),
            });
        }
        let mut parent = None;
        if let Some(raw_parent) = &wire.parent {
            let pid = parse_id(file, raw_parent)?;
            refs.push(pid.clone());
            parent = Some(pid);
        }
        instances.push(InstanceRec {
            id,
            kind: wire.kind.clone(),
            parent,
            label: wire.label.clone(),
        });
    }
    Ok((kinds, instances, refs))
}

/// Parse `characters.json`: `char.*` ids, word-segment kinds that
/// agree with the id's kind segment, and non-empty labels (the
/// characters store gates — a mismatch/empty label is a named error
/// HERE, not at materialization). No refs: baseline chars carry no
/// wire refs (location/health/stats are campaign state, T7 brief D2).
fn load_characters(file: &str, raw: &str) -> Result<Vec<CharRec>, GameError> {
    let parsed: CharactersFile = parse_json(file, raw)?;
    let mut out = Vec::new();
    for wire in parsed.characters {
        let id = parse_id_in(file, &wire.id, "char")?;
        let kind = word_segment(file, "character kind", &wire.kind)?;
        if kind != id.kind() {
            return Err(GameError::Invalid {
                file: file.to_string(),
                raw: format!(
                    "character '{}': kind '{kind}' must match the id's kind segment '{}'",
                    wire.id,
                    id.kind()
                ),
            });
        }
        // Label gate mirrors the characters store's EmptyLabel: refuse
        // at the authoring surface, not at materialization (the
        // load_items EmptyName / stock qty precedent).
        if wire.label.is_empty() {
            return Err(GameError::Invalid {
                file: file.to_string(),
                raw: format!("character '{}': label must not be empty", wire.id),
            });
        }
        out.push(CharRec {
            id,
            label: wire.label,
            kind,
            body: wire.body,
        });
    }
    Ok(out)
}

/// Parse `orgs.json`: `org.*` ids, word-segment kinds (store gate),
/// non-empty cohesion levels (the store's EmptyCohesionLevel gate
/// mirrored), ORDERED member refs (`char.*`), stock (`item.catalog.*` +
/// qty ≥ 0, the store's BadStockQty gate mirrored), and a nullable scope
/// anchor. `members`/`stock`/`scope_anchor` are refs (D3): unresolved
/// ones land in the dangling report (D6), not a hard error — load-time
/// policy.
fn load_orgs(file: &str, raw: &str) -> Result<(Vec<OrgRec>, Vec<EntityId>), GameError> {
    let parsed: OrgsFile = parse_json(file, raw)?;
    let mut out = Vec::new();
    let mut refs = Vec::new();
    for wire in parsed.orgs {
        let id = parse_id_in(file, &wire.id, "org")?;
        let kind = word_segment(file, "org kind", &wire.kind)?;
        if kind != id.kind() {
            return Err(GameError::Invalid {
                file: file.to_string(),
                raw: format!(
                    "org '{}': kind '{kind}' must match the id's kind segment '{}'",
                    wire.id,
                    id.kind()
                ),
            });
        }
        // cohesion_level gate mirrors the orgs store's
        // EmptyCohesionLevel: refuse at the authoring surface, not at
        // materialization (the stock qty precedent).
        if wire.cohesion_level.is_empty() {
            return Err(GameError::Invalid {
                file: file.to_string(),
                raw: format!("org '{}': cohesion_level must not be empty", wire.id),
            });
        }
        // Member order is data (§4.3): parse verbatim, keep the order.
        let mut members = Vec::new();
        for raw_member in wire.members {
            let mid = parse_id_in(file, &raw_member, "char")?;
            refs.push(mid.clone());
            members.push(mid);
        }
        let mut stock = Vec::new();
        for item in wire.stock {
            let item_ref = parse_id_in(file, &item.item_ref, "item")?;
            if item_ref.kind() != "catalog" {
                return Err(GameError::Invalid {
                    file: file.to_string(),
                    raw: format!(
                        "org '{}': stock ref '{}' must be an item.catalog.* id",
                        wire.id, item.item_ref
                    ),
                });
            }
            // qty gate mirrors the orgs store's BadStockQty (grammar →
            // qty → live-row order): refuse at the authoring surface,
            // not at materialization (the scheduled_day precedent).
            if item.qty < 0 {
                return Err(GameError::Invalid {
                    file: file.to_string(),
                    raw: format!("org '{}': stock qty {} must be >= 0", wire.id, item.qty),
                });
            }
            refs.push(item_ref.clone());
            stock.push(StockRec {
                item_ref,
                qty: item.qty,
            });
        }
        let mut scope_anchor = None;
        if let Some(raw_anchor) = wire.scope_anchor {
            let sid = parse_id_in(file, &raw_anchor, "scope")?;
            refs.push(sid.clone());
            scope_anchor = Some(sid);
        }
        out.push(OrgRec {
            id,
            label: wire.label,
            kind,
            body: wire.body,
            members,
            cohesion_level: wire.cohesion_level,
            stock,
            scope_anchor,
        });
    }
    Ok((out, refs))
}

/// Parse `items.json`: `item.catalog.*` ids, non-empty names (the
/// items store EmptyName guard), and grammar-only `resclass.*` refs
/// (T5 precedent: domain-checked but NEVER collected into the dangling
/// report — there is no resclass registry/table to resolve against).
fn load_items(file: &str, raw: &str) -> Result<Vec<ItemRec>, GameError> {
    let parsed: ItemsFile = parse_json(file, raw)?;
    let mut out = Vec::new();
    for wire in parsed.items {
        let catalog_id = parse_id_in(file, &wire.catalog_id, "item")?;
        if catalog_id.kind() != "catalog" {
            return Err(GameError::Invalid {
                file: file.to_string(),
                raw: format!("item id '{}' must be an item.catalog.* id", wire.catalog_id),
            });
        }
        if wire.name.is_empty() {
            return Err(GameError::Invalid {
                file: file.to_string(),
                raw: format!("item '{}': name must not be empty", wire.catalog_id),
            });
        }
        let mut resclass_ref = None;
        if let Some(raw_rc) = wire.resclass_ref {
            resclass_ref = Some(parse_id_in(file, &raw_rc, "resclass")?);
        }
        out.push(ItemRec {
            catalog_id,
            name: wire.name,
            description: wire.description,
            category: wire.category,
            resclass_ref,
            properties: wire.properties,
        });
    }
    Ok(out)
}

// --- entry point (D1/D2) ------------------------------------------------------

/// Manifest file name (D2).
const MANIFEST_FILE: &str = "game.json";
/// Known content file names (D2). The manifest inventory is
/// authoritative: listed files must exist and are loaded; unlisted files
/// on disk are ignored. A listed name outside this set is a pack
/// authoring error — named, never silent.
const CONTENT_FILES: [&str; 8] = [
    "calendar.json",
    "lore.json",
    "rules.json",
    "events.json",
    "scope.json",
    "characters.json",
    "orgs.json",
    "items.json",
];

/// Register a definition id, rejecting duplicates by name (D5.3: covers
/// within-file and pack-wide uniqueness across all definition ids).
fn push_def(
    defs: &mut Vec<EntityId>,
    seen: &mut BTreeSet<EntityId>,
    id: &EntityId,
) -> Result<(), GameError> {
    if !seen.insert(id.clone()) {
        return Err(GameError::Duplicate {
            id: id.as_str().to_string(),
        });
    }
    defs.push(id.clone());
    Ok(())
}

/// Content identity (D7): sha256 over the deterministic serialization of
/// the pack's files — sorted `(name, bytes)` records, length-prefixed so
/// concatenation is unambiguous: `name\0len\0bytes`, joined. Equal packs
/// ⇒ equal hashes; byte changes ⇒ different hashes.
fn hash_files(raws: &[(String, String)]) -> String {
    let mut sorted: Vec<&(String, String)> = raws.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut buf: Vec<u8> = Vec::new();
    for (name, raw) in sorted {
        buf.extend_from_slice(name.as_bytes());
        buf.push(0);
        buf.extend_from_slice(raw.len().to_string().as_bytes());
        buf.push(0);
        buf.extend_from_slice(raw.as_bytes());
    }
    sha256_hex(&buf)
}

/// Look up a content file's raw bytes by name (inventory-validated).
fn raw_of<'a>(raws: &'a [(String, String)], name: &str) -> Result<&'a str, GameError> {
    raws.iter()
        .find(|(n, _)| n == name)
        .map(|(_, r)| r.as_str())
        .ok_or_else(|| GameError::Invalid {
            file: MANIFEST_FILE.to_string(),
            raw: format!("inventory does not list required content file '{name}'"),
        })
}

/// Entry point (D1): load, validate, and type a game pack directory.
/// Never fatal on dangling refs — they are collected into the attached
/// report (load-time policy, §1.2); everything else that is wrong is a
/// named [`GameError`].
pub fn load_game_pack(dir: &Path) -> Result<LoadedPack, GameError> {
    // Manifest first: it names the pack and its authoritative inventory.
    let manifest_raw = read_file(dir, MANIFEST_FILE)?;
    let manifest: ManifestFile = parse_json(MANIFEST_FILE, &manifest_raw)?;
    let slug = word_segment(MANIFEST_FILE, "game slug", &manifest.slug)?;

    // Inventory is authoritative (D2): every listed name must be a known
    // content file and must exist on disk (missing ⇒ named io error).
    let mut raws: Vec<(String, String)> = Vec::new();
    for name in &manifest.content {
        if !CONTENT_FILES.contains(&name.as_str()) {
            return Err(GameError::Invalid {
                file: MANIFEST_FILE.to_string(),
                raw: format!("inventory names unknown file '{name}'"),
            });
        }
        if raws.iter().any(|(n, _)| n == name) {
            return Err(GameError::Invalid {
                file: MANIFEST_FILE.to_string(),
                raw: format!("inventory lists '{name}' twice"),
            });
        }
        raws.push((name.clone(), read_file(dir, name)?));
    }

    // Inventory completeness (D2): the pack format requires all eight
    // known content files to be listed — a game with no events ships an
    // empty events.json. An unlisted known file is a named authoring
    // error, never silent and never labeled internal (review NIT-1:
    // reachable from ordinary authoring input).
    for name in CONTENT_FILES {
        if !raws.iter().any(|(n, _)| n == name) {
            return Err(GameError::Invalid {
                file: MANIFEST_FILE.to_string(),
                raw: format!("inventory does not list required content file '{name}'"),
            });
        }
    }

    // Per-file parse + validation (each names its own file on failure).
    let calendars = load_calendar("calendar.json", raw_of(&raws, "calendar.json")?)?;
    let (lore, mut refs) = load_lore("lore.json", raw_of(&raws, "lore.json")?)?;
    let (modules, entries, rule_refs) = load_rules("rules.json", raw_of(&raws, "rules.json")?)?;
    refs.extend(rule_refs);
    let (events, event_refs) = load_events("events.json", raw_of(&raws, "events.json")?)?;
    refs.extend(event_refs);
    let (scope_kinds, scope_instances, scope_refs) =
        load_scope("scope.json", raw_of(&raws, "scope.json")?)?;
    refs.extend(scope_refs);
    // T7 (§1.3 packaged baseline): characters / orgs / items. Orgs
    // carry the only new refs (members → char.*, stock →
    // item.catalog.*, scope_anchor → scope.*); char/item defs carry no
    // wire refs.
    let characters = load_characters("characters.json", raw_of(&raws, "characters.json")?)?;
    let (orgs, org_refs) = load_orgs("orgs.json", raw_of(&raws, "orgs.json")?)?;
    refs.extend(org_refs);
    let items = load_items("items.json", raw_of(&raws, "items.json")?)?;

    // Duplicate definition ids: pack-wide by name (D5.3). Covers all
    // definition domains: calendars, lore, rule modules + entries,
    // events, scope instances, characters, orgs, item catalogs.
    let mut defs: Vec<EntityId> = Vec::new();
    let mut seen: BTreeSet<EntityId> = BTreeSet::new();
    for (id, _) in &calendars {
        push_def(&mut defs, &mut seen, id)?;
    }
    for l in &lore {
        push_def(&mut defs, &mut seen, &l.id)?;
    }
    for m in &modules {
        push_def(&mut defs, &mut seen, &m.module_id)?;
    }
    for e in &entries {
        push_def(&mut defs, &mut seen, &e.entry_id)?;
    }
    for ev in &events {
        push_def(&mut defs, &mut seen, &ev.event_id)?;
    }
    for i in &scope_instances {
        push_def(&mut defs, &mut seen, &i.id)?;
    }
    for c in &characters {
        push_def(&mut defs, &mut seen, &c.id)?;
    }
    for o in &orgs {
        push_def(&mut defs, &mut seen, &o.id)?;
    }
    for i in &items {
        push_def(&mut defs, &mut seen, &i.catalog_id)?;
    }

    // One-pass pack-wide dangling check (D6): defs are the live set; a
    // pack carries no tombstones, so the report is Missing-only by
    // construction. Never fatal (load-time policy, §1.2).
    let live = index_ids(defs.iter())?;
    let tombstoned = index_ids(std::iter::empty())?;
    let dangling = find_dangling(refs.iter(), &live, &tombstoned);

    // Content identity (D7): the manifest is part of the pack, so its
    // bytes hash too — a version bump changes the hash.
    let mut hashed = raws;
    hashed.push((MANIFEST_FILE.to_string(), manifest_raw));
    let content_hash = hash_files(&hashed);

    Ok(LoadedPack {
        pack: GamePack {
            slug,
            version: manifest.version,
            calendars,
            lore,
            modules,
            entries,
            events,
            scope_kinds,
            scope_instances,
            characters,
            orgs,
            items,
        },
        content_hash,
        dangling,
    })
}
