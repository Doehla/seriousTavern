//! T9 pack materialization (§3): dependency-driven, deterministic
//! conversion of a validated [`GamePack`] into story-store rows — scope
//! kinds + instances, lore kinds + records, rule modules + entries,
//! calendar declarations, and §4 baseline content (item catalogs,
//! characters, orgs — T8). Split out of `story.rs` (module-layout
//! guideline): the creation flow and content materialization are
//! separate concerns.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;

use super::errors::CampaignError;
use crate::calendar;
use crate::characters;
use crate::game::{EntryRec, GamePack, InstanceRec};
use crate::items;
use crate::orgs;
use crate::rules;
use crate::store::Store;
use crate::visibility::Visibility;

/// Topologically order nodes along parent→child edges (Kahn; ties broken
/// by id so materialization order is deterministic). `parents` yields a
/// node's in-set parents. Anything left stuck is a dependency cycle — a
/// named `Invalid` listing the stuck ids (pack content must be acyclic).
fn topo_order<'a>(
    nodes: &[&'a str],
    parents: impl Fn(&str) -> Vec<&'a str>,
    what: &str,
) -> Result<Vec<&'a str>, CampaignError> {
    let mut indeg: BTreeMap<&str, usize> = nodes.iter().map(|n| (*n, 0)).collect();
    let mut children: BTreeMap<&str, Vec<&str>> = nodes.iter().map(|n| (*n, Vec::new())).collect();
    for node in nodes {
        for parent in parents(node) {
            if indeg.contains_key(parent) {
                children.get_mut(parent).expect("parent in map").push(node);
                *indeg.get_mut(node).expect("node in map") += 1;
            }
        }
    }
    let mut ready: BTreeSet<&str> = indeg
        .iter()
        .filter(|(_, depth)| **depth == 0)
        .map(|(node, _)| *node)
        .collect();
    let mut ordered: Vec<&str> = Vec::with_capacity(nodes.len());
    while let Some(node) = ready.iter().next().copied() {
        ready.remove(node);
        ordered.push(node);
        for child in children[node].clone() {
            let depth = indeg.get_mut(child).expect("child in map");
            *depth -= 1;
            if *depth == 0 {
                ready.insert(child);
            }
        }
    }
    if ordered.len() != nodes.len() {
        return Err(CampaignError::Invalid(format!(
            "{what} dependency cycle among: {}",
            nodes
                .iter()
                .filter(|node| !ordered.contains(node))
                .map(|node| node.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    Ok(ordered)
}

/// Materialize a validated game pack into the story store (§3): scope
/// kinds + instances, lore kinds + records, rule modules + entries,
/// calendar declarations, and §4 baseline content (item catalogs →
/// characters → orgs, T8) — in dependency order, deterministically.
/// Idempotent DDL first (rules/calendar/items/characters/orgs tables;
/// lore/scope tables ride the store schema). ALL provenance is
/// `Baseline`: shipped pack content materialized at creation, not
/// campaign-authored at runtime (T9/T8 decisions — recorded for T10).
/// Event templates are NOT materialized here: events are runtime records
/// created via the §9 pipeline (T9 scope note — recorded for T10).
pub(super) fn materialize_pack(store: &Store, pack: &GamePack) -> Result<(), CampaignError> {
    rules::ensure_tables(store).map_err(CampaignError::Rules)?;
    calendar::ensure_tables(store).map_err(CampaignError::CalendarState)?;
    items::ensure_tables(store).map_err(CampaignError::Items)?;
    characters::ensure_tables(store).map_err(CampaignError::Characters)?;
    orgs::ensure_tables(store).map_err(CampaignError::Orgs)?;
    // 1. Scope kinds (pack order). The store's DuplicateKind guard
    //    resolves T8 carry (a): duplicate kind names are named errors,
    //    not silent dedupes. parent_kind cycles are permitted (the
    //    store's gate is existence-only) — recorded choice.
    for rec in &pack.scope_kinds {
        store
            .declare_scope_kind(&rec.kind, rec.parent_kind.as_deref(), &rec.label)
            .map_err(CampaignError::Store)?;
    }
    // 2. Scope instances, parents before children (dangling parents were
    //    rejected in pack_stage, so every in-pack parent is present).
    let by_id: BTreeMap<&str, &InstanceRec> = pack
        .scope_instances
        .iter()
        .map(|r| (r.id.as_str(), r))
        .collect();
    let nodes: Vec<&str> = by_id.keys().copied().collect();
    let order = topo_order(
        &nodes,
        |node| {
            by_id
                .get(node)
                .and_then(|r| r.parent.as_ref())
                .map(|p| p.as_str())
                .into_iter()
                .collect()
        },
        "scope instance",
    )?;
    for id in order {
        let rec = by_id[id];
        store
            .declare_scope_instance(
                rec.id.as_str(),
                &rec.kind,
                rec.parent.as_ref().map(|p| p.as_str()),
                &rec.label,
            )
            .map_err(CampaignError::Store)?;
    }
    // 3. Lore: declare kinds (distinct, pack order; the kind's label is
    //    the first record's label for that kind — deterministic), then
    //    records. Tiers pass THROUGH from the pack: authored content is
    //    the source of truth (static rows materialize as static).
    let mut seen_kinds: BTreeSet<&str> = BTreeSet::new();
    for rec in &pack.lore {
        if seen_kinds.insert(rec.kind.as_str()) {
            store
                .declare_lore_kind(&rec.kind, &rec.label)
                .map_err(CampaignError::Store)?;
        }
    }
    for rec in &pack.lore {
        store
            .create_lore_record(
                rec.id.as_str(),
                &rec.kind,
                rec.tier.as_text(),
                rec.scope_anchor.as_str(),
                rec.visibility,
                &rec.body,
                &rec.label,
            )
            .map_err(CampaignError::Store)?;
    }
    // 4. Rule modules, then entries in ref-topological order: the store
    //    gate resolves refs against LIVE ids, so a referenced entry must
    //    exist before its referent; entry→entry cycles are named errors.
    for rec in &pack.modules {
        rules::create_module(
            store,
            &rec.module_id,
            &rec.label,
            &rec.body,
            rules::Provenance::Baseline,
        )
        .map_err(CampaignError::Rules)?;
    }
    let entries: BTreeMap<&str, &EntryRec> = pack
        .entries
        .iter()
        .map(|r| (r.entry_id.as_str(), r))
        .collect();
    let enodes: Vec<&str> = entries.keys().copied().collect();
    let eorder = topo_order(
        &enodes,
        |node| {
            entries
                .get(node)
                .map(|r| {
                    r.refs
                        .iter()
                        .filter(|dep| entries.contains_key(dep.as_str()))
                        .map(|dep| dep.as_str())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        },
        "rule entry",
    )?;
    for id in eorder {
        let rec = entries[id];
        rules::create_entry(
            store,
            &rec.entry_id,
            &rec.module_id,
            &rec.body,
            &rec.refs,
            rules::Provenance::Baseline,
        )
        .map_err(CampaignError::Rules)?;
    }
    // 5. Calendar declarations (structures validated at pack load).
    for (id, structure) in &pack.calendars {
        calendar::declare_calendar(store, id, structure).map_err(CampaignError::CalendarState)?;
    }
    // 6. Item catalog (§4.4 baseline content, T8; pack order). FIRST of
    //    the three content steps: org stock refs are existence-gated
    //    against item_catalog (T5 flip), so catalogs must exist before
    //    orgs materialize.
    for rec in &pack.items {
        items::create_catalog_item(
            store,
            &rec.catalog_id,
            items::Provenance::Baseline,
            &rec.name,
            &rec.description,
            &rec.category,
            rec.resclass_ref.as_ref(),
            &rec.properties,
        )
        .map_err(CampaignError::Items)?;
    }
    // 7. Characters (§4.1 baseline archetypes, T8; pack order). Before
    //    orgs: membership is existence-gated against live chars. Asset
    //    params (T6) stay empty — baseline rows ship unassigned (NULL +
    //    '[]'); campaign-state fields take store defaults (location/
    //    health/status_flags NULL, stats the empty object);
    //    archetype_ref NULL (baseline IS the top layer — nothing above).
    for rec in &pack.characters {
        characters::create_character(
            store,
            &rec.id,
            &rec.kind,
            characters::Provenance::Baseline,
            None,
            &rec.label,
            &rec.body,
            &json!({}),
            None,
            None,
            None,
        )
        .map_err(CampaignError::Characters)?;
    }
    // 8. Orgs (§4.3 baseline org archetypes, T8; pack order). LAST of
    //    the content steps — membership (vs live chars) and stock (vs
    //    item_catalog) existence gates are satisfied by steps 6–7.
    //    Membership order is VERBATIM (array order IS membership order,
    //    §4.3); stock maps StockRec → StockItem (store serde key `ref`;
    //    qty load-gated ≥ 0, store re-gates); scope_ref ← scope_anchor
    //    (NULL when unset); cohesion_level passes through as free text.
    //    Visibility: baseline orgs are player-facing world content —
    //    T8 ruling (§1.6: `Gm < Player`, so player-tagged rows stay
    //    GM-visible). The org body has no store column (create_org
    //    takes no body) — tolerant authored data, not materialized.
    for rec in &pack.orgs {
        let stock = rec
            .stock
            .iter()
            .map(|entry| orgs::StockItem {
                item_ref: entry.item_ref.clone(),
                qty: entry.qty,
            })
            .collect();
        let cohesion_inputs = orgs::CohesionInputs {
            stock,
            ..orgs::CohesionInputs::default()
        };
        orgs::create_org(
            store,
            &rec.id,
            &rec.kind,
            orgs::Provenance::Baseline,
            None,
            &rec.label,
            "",
            rec.scope_anchor.as_ref(),
            Visibility::Player.as_text(),
            &orgs::OrgStructure::default(),
            &rec.members,
            &cohesion_inputs,
            &rec.cohesion_level,
        )
        .map_err(CampaignError::Orgs)?;
    }
    Ok(())
}
