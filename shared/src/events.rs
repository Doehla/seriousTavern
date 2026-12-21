//! Event record types (§3.5/§3.6): [`EventRecord`], [`EventStatus`], and
//! [`ResourceReq`] — the event shapes shared by the server's store layer
//! and the MCP crates (task 0015-T0b). Pure data plus the two derived
//! reads (`status`/`hidden`); no SQL, no store. The server's write paths
//! and the MCP read paths both consume these types unchanged.

use crate::calendar::Date;
use crate::ids::EntityId;
use crate::visibility::Visibility;

// --- types (§3.5/§3.6) --------------------------------------------------------

/// One resource requirement (§3.6): an `item.*` or `resclass.*` reference
/// with an optional quantity (≥ 1 when present; code owns resource state,
/// §1.1). Stored as a JSON object inside the `resource_reqs` array.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ResourceReq {
    /// The required resource (`item.*`/`resclass.*`, §1.2 stable id).
    pub id: EntityId,
    /// Optional quantity; `None` = unquantified ("some").
    pub qty: Option<u32>,
}

/// Derived agreement status (§3.5/§3.6): computed from the flags, never
/// stored — Agreed iff `player_agreed` (the two flags are mutually
/// exclusive, so Undecided covers the proposed state).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EventStatus {
    /// Settled by agreement of the player(s)/GM.
    Agreed,
    /// Proposed, not yet settled; open for negotiation.
    Undecided,
}

/// One authored/planned event (§3.5/§3.6). Constructed as a plain struct
/// value; the write paths validate it before any row is emitted (§1.1).
/// Ids are assigned by the caller — this module validates, never generates
/// (§3.5: authored entities).
#[derive(Clone, PartialEq, Debug)]
pub struct EventRecord {
    /// The event's stable `event.<kind>.<slug>` id (§1.2).
    pub event_id: EntityId,
    /// Scope anchor (§3.3/§3.5): a scope-instance id the event belongs
    /// to; must exist (named `EventError::UnknownScopeAnchor`).
    pub scope_anchor: EntityId,
    /// The target in-game date (§3.6 scheduling field; §3.4 date type).
    pub scheduled_date: Date,
    /// Optional earliest acceptable date (§3.6 window bounds are
    /// independently optional; both present ⇒ start ≤ end).
    pub window_start: Option<Date>,
    /// Optional latest acceptable date (§3.6).
    pub window_end: Option<Date>,
    /// _Player-agreed_ flag (§3.5): settled by agreement of the
    /// player(s)/GM. Mutually exclusive with `undecided`.
    pub player_agreed: bool,
    /// _Undecided_ flag (§3.5): proposed, not yet settled; open for
    /// negotiation.
    pub undecided: bool,
    /// _World event_ flag (§3.5): a world-level occurrence affecting
    /// scope-level state, not just one location. Independent of the
    /// other flags.
    pub world_event: bool,
    /// Visibility tag (§1.6): `Gm` = hidden/storyteller-only (present +
    /// tagged, never absent); `Player` = player-facing.
    pub visibility: Visibility,
    /// Prerequisites (§3.6): stable ids, never positional — other events
    /// (`event.*`), state predicates (`pred.*`), or scope state
    /// (`scope.*`).
    pub prereqs: Vec<EntityId>,
    /// Resource requirements (§3.6): `item.*`/`resclass.*` refs with
    /// optional quantity.
    pub resource_reqs: Vec<ResourceReq>,
}

impl EventRecord {
    /// Derived agreement status (§3.6): Agreed iff `player_agreed` —
    /// never stored, always derived from the flags.
    pub fn status(&self) -> EventStatus {
        if self.player_agreed {
            EventStatus::Agreed
        } else {
            EventStatus::Undecided
        }
    }

    /// Whether the event is hidden (§3.5): the §1.6 visibility mapping —
    /// GM-tagged records are storyteller-only. Present + tagged, never
    /// absent (a hidden event still answers queries for the GM).
    pub fn hidden(&self) -> bool {
        self.visibility == Visibility::Gm
    }
}
