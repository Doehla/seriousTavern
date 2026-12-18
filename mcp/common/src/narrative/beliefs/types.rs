//! Belief record types (§5.3, task 0008-T3): the stance vocabulary,
//! the anchored discriminated subject, the evidence link, and the
//! record itself. Strict JSON + exhaustive matches (0008-D2);
//! hand-rolled — no serde derive on the domain types (the store layer
//! carries TEXT/JSON cells; parsing and validation live in `dal`/
//! `types` — threads/types.rs convention).

use std::fmt;

use crate::shared::chronicle::Provenance;
use crate::shared::ids::EntityId;
use crate::shared::visibility::Visibility;

// --- stance (D2: closed enum, frozen at creation) --------------------------------

/// How a holder stands relative to a belief's subject (§5.3).
///
/// Frozen at creation: `create_belief` takes it as a parameter and
/// `update_belief` never touches the column — stance changes are §9
/// chronicle events (0008-D1/D2; tension T3-c: no W-tool event path
/// exists yet, so the enum IS the vocabulary and the column+enum are
/// the typed seam for the future §9 mutators). A mutable stance would
/// create a second mutation mechanism before §9 lands (exact
/// `ThreadStatus`/`ArcStatus` precedent).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BeliefStance {
    Held,
    Disbelieved,
    Uncertain,
}

impl BeliefStance {
    /// Parse a stance token. Closed set — anything else is refused.
    pub fn parse(raw: &str) -> Option<BeliefStance> {
        match raw {
            "held" => Some(BeliefStance::Held),
            "disbelieved" => Some(BeliefStance::Disbelieved),
            "uncertain" => Some(BeliefStance::Uncertain),
            _ => None,
        }
    }

    /// The canonical storage token for this stance.
    pub fn as_str(&self) -> &'static str {
        match self {
            BeliefStance::Held => "held",
            BeliefStance::Disbelieved => "disbelieved",
            BeliefStance::Uncertain => "uncertain",
        }
    }
}

// --- subject (D1: ONE discriminated anchor, always anchored) ---------------------

/// What a belief is ABOUT (§5.3 L890-896): ONE discriminated JSON ref,
/// always anchored to a world record. Truth-vs-belief split (§5.3
/// L908-910): the subject is a REFERENCE, never a copied value — truth
/// lives in the referenced record; belief lives in the holder record.
/// Discriminated by the `kind` tag; strict JSON (extra keys tolerated,
/// T1 INFO-3; arcs `LinkedEventRef` / threads `ObjectiveCondition`
/// precedent):
///
/// * `chronicle` — `(pass_id, step_seq)` PK pair. Liveness-gated vs
///   the `chronicle` PK at write. The derived row id `{pass_id}#
///   {step_seq}` is not an `EntityId`, so chronicle refs are excluded
///   from the EntityId-shaped dangling report (tension T3-e).
/// * `edge` — `rel.edge.*` id; liveness-gated vs `edges`.
/// * `char` / `org` / `item` — liveness-gated vs `characters.id` /
///   `orgs.org_id` / `item_catalog.catalog_id`.
/// * `rep` — liveness-gated vs the `rep` table since the T4 flip of
///   tension T3-a (unknown vs retired named distinctly at write);
///   rep refs PARTICIPATE in the dangling report (`anchored_id` is
///   `Some`).
/// * `pred` — GRAMMAR-ONLY at T3: no liveness gate (no pred table
///   until T8/T9; tension T3-f; arcs stake `pred.*` skip precedent).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum BeliefSubject {
    Chronicle { pass_id: String, step_seq: i64 },
    Edge(EntityId),
    Char(EntityId),
    Org(EntityId),
    Item(EntityId),
    Rep(EntityId),
    Pred(EntityId),
}

impl BeliefSubject {
    /// Strict JSON parse. Unknown `kind` tags, missing keys, and
    /// wrong-typed values all refuse — corrupt cells must never
    /// decode silently. Id-carrying kinds parse the `id` key without
    /// a domain restriction here: the write-time liveness gates
    /// (`dal`) resolve each kind against its own table.
    pub fn from_json(v: &serde_json::Value) -> Result<BeliefSubject, String> {
        let obj = v
            .as_object()
            .ok_or_else(|| format!("belief subject is not an object: {v}"))?;
        let kind = obj
            .get("kind")
            .and_then(|k| k.as_str())
            .ok_or_else(|| format!("belief subject lacks a `kind` tag: {v}"))?;
        match kind {
            "chronicle" => {
                let pass_id = obj
                    .get("pass_id")
                    .and_then(|p| p.as_str())
                    .ok_or_else(|| format!("chronicle belief subject lacks `pass_id`: {v}"))?;
                let step_seq = obj
                    .get("step_seq")
                    .and_then(|s| s.as_i64())
                    .ok_or_else(|| {
                        format!("chronicle belief subject lacks integer `step_seq`: {v}")
                    })?;
                Ok(BeliefSubject::Chronicle {
                    pass_id: pass_id.to_string(),
                    step_seq,
                })
            }
            "edge" => Ok(BeliefSubject::Edge(parse_id_key(obj, kind, v)?)),
            "char" => Ok(BeliefSubject::Char(parse_id_key(obj, kind, v)?)),
            "org" => Ok(BeliefSubject::Org(parse_id_key(obj, kind, v)?)),
            "item" => Ok(BeliefSubject::Item(parse_id_key(obj, kind, v)?)),
            "rep" => Ok(BeliefSubject::Rep(parse_id_key(obj, kind, v)?)),
            "pred" => Ok(BeliefSubject::Pred(parse_id_key(obj, kind, v)?)),
            other => Err(format!("unknown belief subject kind `{other}`")),
        }
    }

    /// Serialize to the strict JSON shape.
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            BeliefSubject::Chronicle { pass_id, step_seq } => serde_json::json!({
                "kind": "chronicle",
                "pass_id": pass_id,
                "step_seq": step_seq,
            }),
            BeliefSubject::Edge(id) => serde_json::json!({ "kind": "edge", "id": id.as_str() }),
            BeliefSubject::Char(id) => serde_json::json!({ "kind": "char", "id": id.as_str() }),
            BeliefSubject::Org(id) => serde_json::json!({ "kind": "org", "id": id.as_str() }),
            BeliefSubject::Item(id) => serde_json::json!({ "kind": "item", "id": id.as_str() }),
            BeliefSubject::Rep(id) => serde_json::json!({ "kind": "rep", "id": id.as_str() }),
            BeliefSubject::Pred(id) => serde_json::json!({ "kind": "pred", "id": id.as_str() }),
        }
    }

    /// The `EntityId` this subject anchors by — `Some` for the
    /// liveness-gated `edge`/`char`/`org`/`item` kinds AND `rep`
    /// (since the T4 flip of tension T3-a — rep refs participate in
    /// the dangling report), `None` for `chronicle` (a PK pair, not
    /// an id — write-time gate is the enforcement, tension T3-e) and
    /// `pred` (grammar-only at T3, tension T3-f — no live set to
    /// classify against). Used by the two-pass dangling report.
    pub fn anchored_id(&self) -> Option<&EntityId> {
        match self {
            BeliefSubject::Edge(id)
            | BeliefSubject::Char(id)
            | BeliefSubject::Org(id)
            | BeliefSubject::Item(id)
            | BeliefSubject::Rep(id) => Some(id),
            BeliefSubject::Chronicle { .. } | BeliefSubject::Pred(_) => None,
        }
    }
}

/// Strict `id`-key parse for the id-carrying subject kinds; `kind`
/// names the anchor in the refusal message (threads
/// `ObjectiveCondition` strict-parse precedent).
fn parse_id_key(
    obj: &serde_json::Map<String, serde_json::Value>,
    kind: &str,
    v: &serde_json::Value,
) -> Result<EntityId, String> {
    let raw = obj
        .get("id")
        .and_then(|i| i.as_str())
        .ok_or_else(|| format!("{kind} belief subject lacks `id`: {v}"))?;
    EntityId::parse(raw).map_err(|e| format!("bad `id` in {kind} belief subject entry: {e}"))
}

impl fmt::Display for BeliefSubject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BeliefSubject::Chronicle { pass_id, step_seq } => {
                write!(f, "chronicle record `{pass_id}#{step_seq}`")
            }
            BeliefSubject::Edge(id) => write!(f, "edge `{id}`"),
            BeliefSubject::Char(id) => write!(f, "character `{id}`"),
            BeliefSubject::Org(id) => write!(f, "org `{id}`"),
            BeliefSubject::Item(id) => write!(f, "item `{id}`"),
            BeliefSubject::Rep(id) => write!(f, "rep `{id}`"),
            BeliefSubject::Pred(id) => write!(f, "predicate `{id}`"),
        }
    }
}

// --- evidence link (D3: append-only side table) -----------------------------------

/// One evidence citation on a belief (§5.3 L902-905; D3): a chronicle
/// ref `(pass_id, step_seq)` plus its OWN provenance tag ("each
/// carrying its own provenance tag" — §1.5). Rows live in the
/// insert-only `belief_evidence` table (append-only history — "new
/// evidence appends records or links, never edits old ones"); `seq`
/// is the append slot within the belief (`(belief_id, seq)` PK,
/// edges `edge_evolution` precedent). Duplicate citations are
/// ALLOWED (spec silent; tension T3-d).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct BeliefEvidenceLink {
    /// Append slot within the belief (`(belief_id, seq)` PK order).
    pub seq: i64,
    /// Cited chronicle record — pass segment of the PK pair.
    pub pass_id: String,
    /// Cited chronicle record — step segment of the PK pair.
    pub step_seq: i64,
    /// Where THIS citation came from (§1.5; per-row, never shared).
    pub provenance: Provenance,
}

// --- the record ----------------------------------------------------------------------

/// One belief record (§5.3): holder + stance + anchored subject +
/// scope anchor + visibility tag + its append-only evidence links.
/// Reads return FULL records (evidence included) so the T6
/// `belief_query` consumes them without a second query path (D5).
///
/// No truth column and no derived columns (0008-D3; truth-vs-belief
/// split §5.3 L908-910): the schema honors the split by making
/// `subject` a REFERENCE — truth lives in the referenced record,
/// belief lives in the holder record (holder/stance/evidence/scope/
/// visibility are the only epistemic state stored). False belief
/// stays possible because nothing about the world is duplicated.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Belief {
    /// The `belief.*` id (PK).
    pub id: EntityId,
    /// What the belief is about (D1: one anchored ref, never prose).
    pub subject: BeliefSubject,
    /// Who holds the belief — a live `char.*`/`org.*` row (D2;
    /// org-level beliefs first-class, §5.3 L897-899).
    pub holder: EntityId,
    /// How the holder stands toward the subject (D2: frozen at
    /// creation).
    pub stance: BeliefStance,
    /// Optional `scope.*` anchor narrowing WHERE the belief applies
    /// (D2; liveness-gated via `get_scope_instance`).
    pub scope_anchor: Option<EntityId>,
    /// The §1.6 visibility tag on the record itself.
    pub visibility: Visibility,
    /// The append-only evidence history, in `(seq)` order (D3).
    pub evidence: Vec<BeliefEvidenceLink>,
}
