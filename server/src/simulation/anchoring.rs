//! T12 anchoring resolver (spec §7.6:1687-1689; brief 0010 §8.1 ruling):
//! derives the per-tick-day ANCHORED entity set — "entities the player
//! interacted with that day" — from EXISTING data only (the §8.1
//! "read existing data" ruling: no new writer, no new chronicle
//! records, no schema change).
//!
//! Sources (union, deduped, deterministic — BTreeSet):
//!
//! 1. PC-incident edges: the opposite endpoint of every `edges` row
//!    incident to the PC (the F4a backbone; the protected.rs
//!    `PcOwnedState` column — edges not incident to the pc protect
//!    nothing, so only pc-incident edges anchor).
//! 2. Active-arc co-participants: participants of `Active` arcs the PC
//!    participates in, minus the PC — the entity-level analogue of the
//!    `pc_attended_events` §2c binding. Active-only per the same
//!    precedent (Proposed = not yet live; Resolved/Abandoned = past
//!    storylines).
//! 3. PC-held beliefs with `char`/`org` subjects: entities the PC
//!    knows facts about (the beliefs `holder` column). Subject kinds
//!    outside char/org carry no LOD-candidate id and are skipped by
//!    design (edge ids, chronicle PK pairs, items, reps, preds are
//!    not LOD manifest candidates).
//! 4. Scene-tracker presence: the day's `scene_tracker` chronicle
//!    records' `characters[].name` matched EXACTLY (case-sensitive)
//!    against `characters.label` — best-effort (tracker names are
//!    free-form story text, §8.1): unmatched names anchor nothing;
//!    duplicate labels resolve to the lowest id (`ORDER BY id` first
//!    wins).
//!
//! The PC itself is excluded (the PC is never an LOD candidate,
//! lod.rs). Coarseness is accepted knowingly (§8.1): the backbone is
//! a standing participation graph, not actual same-day scene presence,
//! and tracker presence is per-turn — a tick day may contain zero
//! turns (P1 vacuity honesty: the union then simply contributes
//! nothing from source 4; the backbone still applies). Filling the LOD
//! seam changes `plan_lod` output ONLY for non-empty input (P3).
//!
//! Corrupt cells refuse loudly (the protected.rs `query_ids` precedent):
//! the real write path stores strict JSON subjects (beliefs/dal.rs
//! `subject.to_json()`), so an unparseable cell is a store-level data
//! bug and names itself.

use std::collections::{BTreeMap, BTreeSet};

use crate::arcs::{ArcStatus, list_arcs};
use crate::beliefs::BeliefSubject;
use crate::characters::list_characters;
use crate::chronicle::{RecordFilter, query};
use crate::ids::EntityId;
use crate::simulation::SimulationError;
use crate::store::{Store, StoreError};
use doltlite::Value;

/// Wrap a named store-level refusal (the protected.rs convention —
/// every variant names the offending raw value verbatim).
fn named(message: String) -> SimulationError {
    SimulationError::Store(StoreError::Sql(message))
}

/// The anchored-entity set for `day` — the `LodInputs.anchored` input
/// (lod.rs:156-159) and the validation gate's anchored set (P5: ONE
/// resolver, TWO consumers). See the module doc for the four sources.
/// The PC is pass-injected (no stored PC marker exists — the
/// protected.rs precedent); callers thread a validated identity.
pub fn anchored_entities(
    store: &Store,
    pc: &EntityId,
    day: i64,
) -> Result<BTreeSet<EntityId>, SimulationError> {
    let mut anchored = BTreeSet::new();
    let pc_param = Value::Text(pc.as_str().to_string());

    // Source 1: PC-incident edges — the opposite endpoint of every
    // incident edge (both columns; an edge with pc on both sides
    // contributes nothing).
    let rows = store
        .query(
            "SELECT from_id, to_id FROM edges WHERE from_id = ? OR to_id = ? ORDER BY id",
            &[pc_param.clone(), pc_param.clone()],
        )
        .map_err(SimulationError::Store)?;
    for row in rows {
        for column in [0usize, 1] {
            let raw = row.get(column).and_then(|v| v.as_str()).ok_or_else(|| {
                named("anchoring: edge row is missing an endpoint cell".to_string())
            })?;
            let id = EntityId::parse(raw).map_err(|e| {
                named(format!(
                    "anchoring: edge endpoint `{raw}` is not a valid id: {e}"
                ))
            })?;
            if &id != pc {
                anchored.insert(id);
            }
        }
    }

    // Source 2: Active-arc co-participants (the pc_attended_events
    // §2c binding at entity level; list_arcs is DAL-deterministic).
    let arcs = list_arcs(store, None).map_err(|e| named(format!("anchoring arc pre-read: {e}")))?;
    for arc in arcs {
        if arc.status != ArcStatus::Active || !arc.participants.contains(pc) {
            continue;
        }
        for participant in &arc.participants {
            if participant != pc {
                anchored.insert(participant.clone());
            }
        }
    }

    // Source 3: PC-held beliefs with char/org subjects (the subject
    // is a strict discriminated JSON anchor — beliefs/types.rs D1;
    // write-time liveness gates make corrupt cells a data bug).
    let rows = store
        .query(
            "SELECT belief_id, subject FROM beliefs WHERE holder = ? ORDER BY belief_id",
            &[pc_param],
        )
        .map_err(SimulationError::Store)?;
    for row in rows {
        let raw = row.get(1).and_then(|v| v.as_str()).ok_or_else(|| {
            named("anchoring: belief row is missing its subject cell".to_string())
        })?;
        let value: serde_json::Value = serde_json::from_str(raw).map_err(|e| {
            named(format!(
                "anchoring: belief subject `{raw}` is not JSON: {e}"
            ))
        })?;
        let subject = BeliefSubject::from_json(&value)
            .map_err(|e| named(format!("anchoring: belief subject `{raw}` refused: {e}")))?;
        match subject {
            BeliefSubject::Char(id) | BeliefSubject::Org(id) if &id != pc => {
                anchored.insert(id);
            }
            // Not LOD-candidate shaped (edge/chronicle/item/rep/pred) —
            // skipped by design (module doc source 3), incl. a
            // char/org subject that IS the pc.
            _ => {}
        }
    }

    // Source 4: scene-tracker presence — the day's scene_tracker
    // records' character names matched exactly against character
    // labels (best-effort; §8.1). The label map builds only when the
    // day has tracker records (no character pre-read otherwise).
    let records = query(
        store,
        &RecordFilter {
            day: Some(day),
            rtype: Some("scene_tracker".to_string()),
            ..Default::default()
        },
        None,
    )
    .map_err(|e| named(format!("anchoring tracker pre-read: {e}")))?;
    if !records.is_empty() {
        let mut labels: BTreeMap<String, EntityId> = BTreeMap::new();
        let characters = list_characters(store, None, None)
            .map_err(|e| named(format!("anchoring character pre-read: {e}")))?;
        for record in characters {
            labels.entry(record.label).or_insert(record.id);
        }
        for record in records {
            let Some(present) = record.payload.get("characters").and_then(|v| v.as_array()) else {
                continue;
            };
            for character in present {
                let Some(name) = character.get("name").and_then(|v| v.as_str()) else {
                    continue;
                };
                if let Some(id) = labels.get(name).filter(|id| *id != pc) {
                    anchored.insert(id.clone());
                }
            }
        }
    }

    Ok(anchored)
}
