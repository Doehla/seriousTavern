//! Anchoring + provenance validation gate (0010-T12 S2, spec §7.6).
//!
//! The gate sits between the simulation pipeline and the commit
//! executor: every `Effect::StoreWrite` inserting a chronicle row with
//! `provenance == "simulated"` is checked against the day's OBSERVED
//! anchoring facts before it may commit (F2a: "commit" is the
//! simulation pipeline's state commit, not git — a rejected write
//! never reaches it; the pass itself still succeeds).
//!
//! ## The pinned fact vocabulary (F1c)
//!
//! Facts ride chronicle payloads as ADDITIVE keys (P2: rows without
//! the keys pass through byte-identical — today's sim.summary/sim.report
//! rows carry neither, so the gate is interim-vacuous on production
//! traffic; acceptance pins behaviour via seeded fixtures):
//!
//! - observed rows may carry `anchoring_facts`
//! - simulated rows may carry `asserted_facts`
//!
//! A fact is `{"entity": <EntityId>, "kind": <kind>, "value"?: <EntityId>}`.
//! Observed kinds: `death`, `incident` (terminal), `ownership`,
//! `location` (value = the EntityId, required). Asserted kinds:
//! `activity`, `ownership_change`, `location_move` (value required).
//! A kind outside the vocabulary is not an error: it is UNVERIFIABLE
//! and raises a GM conflict flag — never silently dropped (F1/F3b).
//!
//! ## Contradiction matrix (decidable ⇒ reject + flag, F3b)
//!
//! Join key = the `entity` field; only assertions about entities in
//! the anchored set are checked (P5: the gate consumes the SAME
//! [`anchored_entities`](super::anchored_entities) output the LOD
//! planner uses; assertions about entities outside it are out of
//! same-day-scene scope and pass through).
//!
//! - observed `death`/`incident`(E) + asserted `activity`(E)
//! - observed `ownership`(V)=O + asserted `ownership_change`(V)=W, W≠O
//! - observed `location`(E)=L + asserted `location_move`(E)=M, M≠L
//!
//! Value-match (W==O / M==L) is consistent and never flagged. Any
//! contradiction ⇒ the write is REJECTED and a conflict row lands;
//! otherwise any unverifiable assertion ⇒ the write PASSES and a
//! flag-only conflict row lands (F7a: rtype `sim.flag`, payload key
//! `anchoring_conflict` — the T13 input contract).

use std::collections::BTreeSet;

use crate::chronicle::{ChronicleRecord, Provenance, Visibility, append_effect};
use crate::flow::{Effect, EffectExecutor, FlowError};
use crate::ids::EntityId;
use crate::pipeline::PipelineCommitExecutor;
use crate::simulation::SimulationError;
use crate::store::Store;
use doltlite::Value;
use serde::Serialize;
use serde_json::json;

/// Wrap a named validation refusal (the protected.rs convention —
/// every message names the offending raw value verbatim).
fn named(message: String) -> SimulationError {
    SimulationError::Store(crate::store::StoreError::Sql(message))
}

/// The observed-side vocabulary (F1c). `death`/`incident` are terminal
/// observations; `ownership`/`location` require a `value` EntityId.
const OBSERVED_KINDS: [&str; 4] = ["death", "incident", "ownership", "location"];

/// The simulated-side vocabulary (F1c). `ownership_change`/
/// `location_move` require a `value` EntityId.
const ASSERTED_KINDS: [&str; 3] = ["activity", "ownership_change", "location_move"];

/// Kinds whose `value` cell is required on each side (F1c).
fn value_required(kind: &str, observed: bool) -> bool {
    if observed {
        matches!(kind, "ownership" | "location")
    } else {
        matches!(kind, "ownership_change" | "location_move")
    }
}

/// One parsed anchoring fact (see the module doc for the vocabulary).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchoringFact {
    /// The entity the fact is about — the join key for pairing.
    pub entity: EntityId,
    /// The fact kind (open string; out-of-vocabulary kinds are
    /// unverifiable, never errors).
    pub kind: String,
    /// The fact value (an EntityId cell); required for the value
    /// kinds above, optional elsewhere.
    pub value: Option<EntityId>,
}

/// Parse one fact object strictly: a present-but-malformed fact is a
/// named error (the protected.rs precedent), never a silent skip.
fn parse_fact(
    raw: &serde_json::Value,
    context: &str,
    observed: bool,
) -> Result<AnchoringFact, SimulationError> {
    let obj = raw
        .as_object()
        .ok_or_else(|| named(format!("{context}: fact is not an object: {raw}")))?;
    let entity_raw = obj
        .get("entity")
        .and_then(|v| v.as_str())
        .ok_or_else(|| named(format!("{context}: fact is missing `entity`: {raw}")))?;
    let entity = EntityId::parse(entity_raw).map_err(|e| {
        named(format!(
            "{context}: fact entity `{entity_raw}` is not a valid id: {e}"
        ))
    })?;
    let kind = obj
        .get("kind")
        .and_then(|v| v.as_str())
        .ok_or_else(|| named(format!("{context}: fact is missing `kind`: {raw}")))?;
    let value = match obj.get("value") {
        None => None,
        Some(v) => {
            let value_raw = v
                .as_str()
                .ok_or_else(|| named(format!("{context}: fact `value` is not a string: {raw}")))?;
            Some(EntityId::parse(value_raw).map_err(|e| {
                named(format!(
                    "{context}: fact `value` `{value_raw}` is not a valid id: {e}"
                ))
            })?)
        }
    };
    if value_required(kind, observed) && value.is_none() {
        return Err(named(format!(
            "{context}: fact kind `{kind}` requires a `value` EntityId: {raw}"
        )));
    }
    Ok(AnchoringFact {
        entity,
        kind: kind.to_string(),
        value,
    })
}

/// Extract the facts array under `key` from a payload. A missing key
/// yields an empty vec (P2 pass-through); a present key is strict.
fn parse_facts(
    payload: &serde_json::Value,
    key: &str,
    context: &str,
    observed: bool,
) -> Result<Vec<AnchoringFact>, SimulationError> {
    let Some(arr) = payload.get(key) else {
        return Ok(Vec::new());
    };
    let arr = arr
        .as_array()
        .ok_or_else(|| named(format!("{context}: `{key}` is not an array: {arr}")))?;
    arr.iter()
        .enumerate()
        .map(|(i, v)| parse_fact(v, &format!("{context}: `{key}`[{i}]"), observed))
        .collect()
}

/// Parse a chronicle payload TEXT cell into JSON. Returns `None` for a
/// non-JSON cell: such a row cannot carry a fact key, so the gate
/// treats it as fact-less (P2) rather than refusing (documented
/// coarseness — every writer in-tree serializes payloads via
/// [`crate::chronicle::record::record_row`]).
fn payload_json(raw: Option<&str>) -> Option<serde_json::Value> {
    raw.and_then(|s| serde_json::from_str(s).ok())
}

/// One recorded conflict (the T13 input contract's `facts` entries).
/// Serializes with the exact payload keys: entity, asserted_kind,
/// asserted_value, observed_kind, observed_value, verdict, detail.
#[derive(Debug, Clone, Serialize)]
pub struct Conflict {
    /// The entity the conflict is about.
    pub entity: String,
    /// The simulated side's kind.
    pub asserted_kind: String,
    /// The simulated side's value cell (null when absent).
    pub asserted_value: Option<String>,
    /// The observed side's kind (empty for unverifiable assertions
    /// with no matching observation).
    pub observed_kind: String,
    /// The observed side's value cell (null when absent).
    pub observed_value: Option<String>,
    /// `"contradiction"` (decidable) or `"unverifiable"` (F1/F3b).
    pub verdict: &'static str,
    /// Deterministic human-readable explanation.
    pub detail: String,
}

/// The gate's verdict for one simulated row (F2a/F3b).
#[derive(Debug)]
pub enum RowVerdict {
    /// No conflict: the write commits untouched.
    Pass,
    /// Decidable contradiction: the write is rejected; carries the
    /// conflict rows to land.
    Reject(Vec<Conflict>),
    /// Unverifiable assertion: the write passes; carries the
    /// flag-only conflict rows to land.
    Flag(Vec<Conflict>),
}

/// The preloaded validation state for one day: the anchored set (P5)
/// plus every observed fact recorded for that day.
pub struct ValidationGate {
    anchored: BTreeSet<EntityId>,
    observed: Vec<AnchoringFact>,
}

impl ValidationGate {
    /// Direct constructor (used by [`ValidationGate::preload`] and by
    /// comparator unit tests).
    pub fn new(anchored: BTreeSet<EntityId>, observed: Vec<AnchoringFact>) -> Self {
        Self { anchored, observed }
    }

    /// Preload the gate for `day`: the anchored set (the caller passes
    /// the SAME [`anchored_entities`](super::anchored_entities) output
    /// the LOD planner uses — P5: one resolver, two consumers) plus
    /// every observed fact recorded for that day. Sweep drivers pass
    /// the window-END day (documented coarseness: interior days are
    /// out of scope).
    pub fn preload(
        store: &Store,
        anchored: BTreeSet<EntityId>,
        day: i64,
    ) -> Result<Self, SimulationError> {
        let rows = store
            .query(
                "SELECT payload FROM chronicle \
                 WHERE day = ? AND provenance = 'observed' \
                 ORDER BY pass_id, step_seq",
                &[Value::Integer(day)],
            )
            .map_err(SimulationError::Store)?;
        let mut observed = Vec::new();
        let context = format!("anchoring gate preload (day {day})");
        for row in rows {
            let raw = row.get(0).and_then(|v| v.as_str());
            let Some(payload) = payload_json(raw) else {
                continue;
            };
            observed.extend(parse_facts(&payload, "anchoring_facts", &context, true)?);
        }
        Ok(Self { anchored, observed })
    }

    /// The pure comparator: check one row's asserted facts against the
    /// day's observed facts (see the module doc for the matrix).
    pub fn check(&self, asserted: &[AnchoringFact]) -> RowVerdict {
        let mut contradictions = Vec::new();
        let mut unverifiables = Vec::new();
        for a in asserted {
            // P5 scope: assertions about entities outside the anchored
            // set are out of same-day-scene scope — they pass through.
            if !self.anchored.contains(&a.entity) {
                continue;
            }
            if !ASSERTED_KINDS.contains(&a.kind.as_str()) {
                unverifiables.push(Conflict {
                    entity: a.entity.as_str().to_string(),
                    asserted_kind: a.kind.clone(),
                    asserted_value: a.value.as_ref().map(|v| v.as_str().to_string()),
                    observed_kind: String::new(),
                    observed_value: None,
                    verdict: "unverifiable",
                    detail: format!(
                        "asserted kind `{}` is outside the pinned fact vocabulary",
                        a.kind
                    ),
                });
                continue;
            }
            for o in &self.observed {
                if o.entity != a.entity {
                    continue;
                }
                if !OBSERVED_KINDS.contains(&o.kind.as_str()) {
                    unverifiables.push(Conflict {
                        entity: a.entity.as_str().to_string(),
                        asserted_kind: a.kind.clone(),
                        asserted_value: a.value.as_ref().map(|v| v.as_str().to_string()),
                        observed_kind: o.kind.clone(),
                        observed_value: o.value.as_ref().map(|v| v.as_str().to_string()),
                        verdict: "unverifiable",
                        detail: format!(
                            "observed kind `{}` is outside the pinned fact vocabulary",
                            o.kind
                        ),
                    });
                    continue;
                }
                let contradictory = match (o.kind.as_str(), a.kind.as_str()) {
                    ("death" | "incident", "activity") => true,
                    ("ownership", "ownership_change") | ("location", "location_move") => {
                        o.value != a.value
                    }
                    _ => false,
                };
                if contradictory {
                    contradictions.push(Conflict {
                        entity: a.entity.as_str().to_string(),
                        asserted_kind: a.kind.clone(),
                        asserted_value: a.value.as_ref().map(|v| v.as_str().to_string()),
                        observed_kind: o.kind.clone(),
                        observed_value: o.value.as_ref().map(|v| v.as_str().to_string()),
                        verdict: "contradiction",
                        detail: format!(
                            "observed {} of {} contradicts asserted {}",
                            o.kind, a.entity, a.kind
                        ),
                    });
                }
            }
        }
        if !contradictions.is_empty() {
            RowVerdict::Reject(contradictions)
        } else if !unverifiables.is_empty() {
            RowVerdict::Flag(unverifiables)
        } else {
            RowVerdict::Pass
        }
    }
}

/// The [`EffectExecutor`] wrapper that enforces a [`ValidationGate`]
/// (F2a: the gate runs BEFORE the pipeline's state commit — rejected
/// writes never reach it). Only `Effect::StoreWrite` effects inserting
/// a chronicle row with `provenance == "simulated"` are gated; every
/// other effect (and every fact-less simulated row — P2) forwards
/// byte-identical to the inner [`PipelineCommitExecutor`].
///
/// Conflict rows land through the inner executor's upsert path with a
/// gate-owned suffixed id (`{pass_id}#{step_seq}#anchoring`): they
/// coexist with a forwarded flag row, never collide with the canonical
/// `(pass_id, step_seq)` slot, and `INSERT OR REPLACE` makes re-runs
/// idempotent (flags persist across re-runs — nothing retracts them;
/// documented T13 input behavior).
pub struct ValidationGateExecutor<'a, 'b> {
    inner: PipelineCommitExecutor<'a, 'b>,
    gate: ValidationGate,
}

impl<'a, 'b> ValidationGateExecutor<'a, 'b> {
    /// Wrap a commit executor with a preloaded gate.
    pub fn new(inner: PipelineCommitExecutor<'a, 'b>, gate: ValidationGate) -> Self {
        Self { inner, gate }
    }

    /// Land one conflict row (F7a: rtype `sim.flag`, payload key
    /// `anchoring_conflict`, Gm-visible, Authored provenance). The
    /// row copies the intercepted row's day/scope; its id is the
    /// gate-owned suffixed slot.
    fn emit_conflict(
        &mut self,
        pass_id: &str,
        step_seq: usize,
        row: &serde_json::Value,
        verdict: &str,
        reason: &str,
        conflicts: Vec<Conflict>,
    ) -> Result<(), FlowError> {
        let effect_error = |message: String| FlowError::Effect {
            pass_id: pass_id.to_string(),
            step_seq,
            message,
        };
        let day = row.get("day").and_then(|v| v.as_i64()).ok_or_else(|| {
            effect_error(format!("anchoring gate: intercepted row has no day: {row}"))
        })?;
        let scope = row.get("scope").and_then(|v| v.as_str()).ok_or_else(|| {
            effect_error(format!(
                "anchoring gate: intercepted row has no scope: {row}"
            ))
        })?;
        // Named, never silent (house rule): every cell the conflict
        // payload cites is required — `record_row` always emits `id`,
        // so this only fires on a hand-built malformed effect.
        let row_id = row.get("id").and_then(|v| v.as_str()).ok_or_else(|| {
            effect_error(format!("anchoring gate: intercepted row has no id: {row}"))
        })?;
        let record = ChronicleRecord {
            pass_id: pass_id.to_string(),
            step_seq,
            day,
            scope: scope.to_string(),
            rtype: "sim.flag".to_string(),
            payload: json!({
                "anchoring_conflict": {
                    "verdict": verdict,
                    "reason": reason,
                    "row_id": row_id,
                    "pass_id": pass_id,
                    "step_seq": step_seq,
                    "day": day,
                    "facts": conflicts,
                }
            }),
            visibility: Visibility::Gm,
            provenance: Provenance::Authored,
        };
        let mut effect = append_effect(&record)
            .map_err(|e| effect_error(format!("anchoring gate: conflict row refused: {e}")))?;
        // Retarget the derived id to the gate-owned suffixed slot so
        // the flag coexists with a forwarded row and replays cleanly.
        if let Effect::StoreWrite(write) = &mut effect {
            write["row"]["id"] = json!(format!("{pass_id}#{step_seq}#anchoring"));
        }
        self.inner.execute(pass_id, step_seq, &effect)
    }
}

impl<'a, 'b> EffectExecutor for ValidationGateExecutor<'a, 'b> {
    fn execute(
        &mut self,
        pass_id: &str,
        step_seq: usize,
        effect: &Effect,
    ) -> Result<(), FlowError> {
        let Effect::StoreWrite(write) = effect else {
            return self.inner.execute(pass_id, step_seq, effect);
        };
        let is_chronicle_insert = write.get("table").and_then(|v| v.as_str()) == Some("chronicle")
            && write.get("op").and_then(|v| v.as_str()) == Some("insert");
        let is_simulated = write
            .get("row")
            .and_then(|row| row.get("provenance"))
            .and_then(|v| v.as_str())
            == Some("simulated");
        if !is_chronicle_insert || !is_simulated {
            return self.inner.execute(pass_id, step_seq, effect);
        }
        let row = &write["row"];
        let context = format!("anchoring gate (pass {pass_id}, step {step_seq})");
        let Some(payload) = payload_json(row.get("payload").and_then(|v| v.as_str())) else {
            // Non-JSON payload: cannot carry a fact key — P2 passthrough.
            return self.inner.execute(pass_id, step_seq, effect);
        };
        let asserted = parse_facts(&payload, "asserted_facts", &context, false).map_err(|e| {
            FlowError::Effect {
                pass_id: pass_id.to_string(),
                step_seq,
                message: e.to_string(),
            }
        })?;
        if asserted.is_empty() {
            // P2: fact-less simulated rows pass through byte-identical.
            return self.inner.execute(pass_id, step_seq, effect);
        }
        match self.gate.check(&asserted) {
            RowVerdict::Pass => self.inner.execute(pass_id, step_seq, effect),
            RowVerdict::Reject(conflicts) => {
                // F3b: decidable contradiction — drop the write, land
                // the conflict row. The pass still succeeds (F2a).
                self.emit_conflict(pass_id, step_seq, row, "reject", "contradiction", conflicts)
            }
            RowVerdict::Flag(conflicts) => {
                // F3b: unverifiable — flag-only; the write still lands.
                self.emit_conflict(pass_id, step_seq, row, "flag", "unverifiable", conflicts)?;
                self.inner.execute(pass_id, step_seq, effect)
            }
        }
    }

    fn restore(&mut self, pass_id: &str) -> Result<(), FlowError> {
        self.inner.restore(pass_id)
    }
}
