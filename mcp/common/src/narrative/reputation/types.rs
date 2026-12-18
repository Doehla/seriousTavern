//! Reputation record types (§5.4, task 0008-T4): the rep record, the
//! delta event payload, and the derived standing projection. Strict
//! JSON + exhaustive matches (0008-D2/D4); hand-rolled — no serde
//! derive on the domain types (the store layer carries TEXT/JSON
//! cells; parsing and validation live in `dal`/`types` — beliefs
//! types.rs convention).

use crate::shared::chronicle::Provenance;
use crate::shared::ids::EntityId;
use crate::shared::visibility::Visibility;

// --- the record ----------------------------------------------------------------------

/// One reputation record (§5.4): a holder's standing toward a
/// viewing faction. The standing itself is NEVER stored (0008-D3:
/// no derived column — `standing_of` sums the `rep.standing`
/// chronicle deltas; the DDL-const test proves the absence). One
/// LIVE record per (holder, faction) pair, write-time enforced
/// (D1); retired-pair re-record takes a fresh slug (§1.2: retired
/// ids are never reused).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Rep {
    /// The `rep.*` id (PK): `rep.<kind>.<slug>` — the §1.2 slug
    /// grammar rejects numeric-only ids (first char `[a-z]`).
    pub id: EntityId,
    /// Who holds the reputation — a live `char.*`/`org.*` row
    /// (liveness-gated at write, D1).
    pub holder: EntityId,
    /// The viewing faction — a live `org.*` row (D1).
    pub faction: EntityId,
    /// The §1.6 visibility tag on the record itself (GM-only vs
    /// player-facing; T6 filters cohesion inputs through it).
    pub visibility: Visibility,
}

// --- delta events (D4: chronicle-ridden history, NO rep_delta table) ------------------

/// One parsed `rep.standing` delta payload (§5.4 L948-952): the
/// change itself plus its evidence — the causing chronicle record
/// `(pass_id, step_seq)` and its OWN provenance tag (§1.5). Deltas
/// ride the EXISTING chronicle append path (D4: no new machinery);
/// the strict parse happens at the projection boundary, fail-loud
/// (whole-view refusal on any corrupt payload — threads/progress.rs
/// precedent).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct StandingDelta {
    /// The `rep.*` record this delta moves.
    pub rep: EntityId,
    /// The honest change — negative values are compensating
    /// corrections ("never rewriting the log", §5.4); zero explains
    /// nothing and refuses at parse.
    pub delta: i64,
    /// The causing chronicle record — pass segment of the PK pair.
    pub pass_id: String,
    /// The causing chronicle record — step segment of the PK pair.
    pub step_seq: i64,
    /// Where the delta came from (§1.5; per-event, never shared).
    pub provenance: Provenance,
}

// --- the projection (D3: derived, never stored) ----------------------------------------

/// One projected delta segment, in `(pass_id, step_seq)` PK order
/// (deterministic) — carries the chronicle provenance of every
/// matching increment (threads `ClockSegment` precedent).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct StandingSegment {
    /// Cited chronicle record — pass segment of the PK pair.
    pub pass_id: String,
    /// Cited chronicle record — step segment of the PK pair.
    pub step_seq: i64,
    /// The honest increment this segment contributes.
    pub delta: i64,
    /// The increment's provenance (§1.5).
    pub provenance: Provenance,
}

/// The derived standing projection for one rep record (D3):
/// `standing` sums the rep's `rep.standing` deltas HONESTLY — no
/// clamping at 0 (compensating corrections must survive; tension
/// T4-c) and no date parameter (the whole log, deterministic PK
/// order); `segments` carries every matching delta into its chronicle
/// evidence. A malformed payload ANYWHERE in the log refuses the
/// WHOLE view (0008-D4 fail-loud) — never silently under-count.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct StandingView {
    /// The honest unclamped sum of the rep's deltas (0 when no
    /// delta events exist — empty-neutral).
    pub standing: i64,
    /// Every matching delta segment, in `(pass_id, step_seq)` order.
    pub segments: Vec<StandingSegment>,
}
