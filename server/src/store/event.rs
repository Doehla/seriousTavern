//! Event repository (§3.5/§3.6): authored/planned events as `event.*`
//! entities — flags, scheduling fields, prerequisites, and resource
//! requirements — with the §1.2 two-pass dangling-ID policy applied to
//! event references. Free functions over `&Store` (tombstone.rs style) —
//! this module owns ALL event SQL; the store layer only calls
//! [`ensure_event_tables`] for lifecycle convergence (rules precedent).
//!
//! # Model (§3.5/§3.6)
//!
//! * **Event entities** (`event.<kind>.<slug>`) are planned/authored
//!   events, distinct from chronicle records (§1.5 log entries). The kind
//!   segment is FREE here — baseline kind registration is T8/T9 — but the
//!   domain segment must be `event` (named [`EventError::BadDomain`]).
//! * **Flags (§3.5):** `player_agreed`, `undecided`, `world_event` are
//!   stored booleans; `player_agreed && undecided` is refused
//!   ([`EventError::ContradictoryFlags`]). *Hidden* is NOT a fifth flag:
//!   it maps onto the §1.6 visibility layer — a GM-tagged record
//!   ([`crate::visibility::Visibility`]); hidden content is present and
//!   tagged, never absent. [`EventRecord::status`] derives agreed vs
//!   undecided from the flags (Agreed iff player_agreed) and is never
//!   stored.
//! * **Scheduling (§3.6):** `scheduled_date` (required) and
//!   `window_start`/`window_end` (independently optional) are module date
//!   values (§3.4) stored as absolute day numbers; both bounds present
//!   ⇒ start ≤ end ([`EventError::BadWindow`]).
//! * **References (§3.6, §1.2):** prerequisites name other events, state
//!   predicates (`pred.*`), or scope state (`scope.*`); resource
//!   requirements name `item.*`/`resclass.*` ids with optional quantity.
//!   Write-time domain whitelists refuse anything else
//!   ([`EventError::BadRefDomain`]).
//! * **Dangling policy (§1.2):** apply-time named rejection
//!   ([`create_event`]/[`update_event`] gate event/scope prereqs against
//!   the live event + scope-instance id set, and item-domain resource
//!   reqs against the live item id set — task 0007-T5 seam flip) plus a
//!   load-time [`dangling_report`] collecting EVERY ref column (prereqs,
//!   resource ids, scope anchors). `pred`/`resclass` are GRAMMAR-ONLY
//!   until their registration tables land (T8/T9) — skipped by both the
//!   gate and the report, never silently dropped from the docs.
//! * **History vs schedule (§3.5):** history queries ("what happened on
//!   day N in scope S") are served by the §1.5 chronicle
//!   `(day, scope, type)` index — NOT this table; schedule queries over
//!   planned events are lookups here
//!   ([`list_events_scheduled_between`]).

use std::fmt;

use crate::calendar::Date;
use crate::ids::{self, EntityId, IdError, IdIndex};
use crate::store::Store;
use crate::store::StoreError;
use crate::tombstone;
use crate::visibility::Visibility;
use doltlite::{Row, Value};

// --- DDL (additive only; existing tables untouched) --------------------------

/// Event table + access-path index statements (task 0006-T6). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by
/// [`ensure_event_tables`] (OQ-2 ruling B pattern, cf. the lore/scope/
/// rules convergence steps). One statement per entry — the event surface
/// reaches the store through the public query channel, which prepares a
/// single statement per call.
pub(super) const EVENT_TABLE_DDL: [&str; 2] = [
    "CREATE TABLE IF NOT EXISTS events (
        event_id TEXT PRIMARY KEY,
        scope_anchor TEXT NOT NULL,
        scheduled_date INTEGER NOT NULL,
        window_start INTEGER,
        window_end INTEGER,
        player_agreed INTEGER NOT NULL,
        undecided INTEGER NOT NULL,
        world_event INTEGER NOT NULL,
        visibility TEXT NOT NULL,
        prereqs TEXT NOT NULL DEFAULT '[]',
        resource_reqs TEXT NOT NULL DEFAULT '[]'
    )",
    "CREATE INDEX IF NOT EXISTS events_scheduled_date ON events (scheduled_date)",
];

// --- errors (hand-rolled; minimal-deps house rule) ---------------------------

/// Why an event operation was refused — named reasons with deterministic
/// Display (scope/lore/rules error convention). Every variant names the
/// offending raw id/string verbatim so callers (and tests) never
/// string-match blindly.
#[derive(Debug)]
pub enum EventError {
    /// The store layer failed.
    Store(StoreError),
    /// Id machinery failed — including the apply-time gate's
    /// [`IdError::UnresolvedRefs`], which names every missing id
    /// (sorted, deduped, §1.2).
    Id(IdError),
    /// An id text (from stored data) failed [`EntityId::parse`].
    MalformedId { raw: String },
    /// An event id's domain segment is not `event` (§1.2/§3.5).
    BadDomain { raw: String },
    /// An event id was assigned twice (PK collision, named up front).
    DuplicateEvent { event_id: String },
    /// An update named an event that does not exist (the update chain's
    /// inverted duplicate guard).
    UnknownEvent { event_id: String },
    /// A scope anchor names no scope instance (§3.3/§3.5).
    UnknownScopeAnchor { event_id: String, scope: String },
    /// `player_agreed` and `undecided` were both set (§3.5 flags are
    /// mutually exclusive by definition).
    ContradictoryFlags { event_id: String },
    /// A scheduling window's start is after its end (§3.6).
    BadWindow { event_id: String },
    /// A resource requirement carried a zero quantity (§3.6: quantities
    /// are ≥ 1 when present).
    BadQty { raw: String },
    /// A prereq/resource reference carries a domain outside the §3.6
    /// whitelist (prereqs: `event`/`pred`/`scope`; resources:
    /// `item`/`resclass`).
    BadRefDomain { raw: String },
    /// A stored day number failed [`Date::try_from_day_number`] (a
    /// negative day is a corrupt row — §3.4 day numbers never go
    /// negative).
    BadDate { raw: String },
    /// A stored JSON cell (prereqs/resource_reqs) did not parse (§3.6
    /// body contract).
    InvalidBody { raw: String },
}

impl fmt::Display for EventError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(e) => write!(f, "store error: {e}"),
            Self::Id(e) => write!(f, "id error: {e}"),
            Self::MalformedId { raw } => write!(f, "malformed event id `{raw}`"),
            Self::BadDomain { raw } => {
                write!(f, "event id `{raw}`: domain segment must be `event`")
            }
            Self::DuplicateEvent { event_id } => write!(f, "event `{event_id}` already exists"),
            Self::UnknownEvent { event_id } => write!(f, "unknown event `{event_id}`"),
            Self::UnknownScopeAnchor { event_id, scope } => {
                write!(f, "event `{event_id}`: unknown scope anchor `{scope}`")
            }
            Self::ContradictoryFlags { event_id } => write!(
                f,
                "event `{event_id}`: `player_agreed` and `undecided` are mutually exclusive"
            ),
            Self::BadWindow { event_id } => {
                write!(
                    f,
                    "event `{event_id}`: scheduling window start is after its end"
                )
            }
            Self::BadQty { raw } => {
                write!(
                    f,
                    "resource requirement `{raw}`: quantity must be at least 1"
                )
            }
            Self::BadRefDomain { raw } => write!(
                f,
                "reference `{raw}`: domain outside the whitelist \
                 (prereqs: event/pred/scope; resources: item/resclass)"
            ),
            Self::BadDate { raw } => write!(f, "event date `{raw}`: day numbers are non-negative"),
            Self::InvalidBody { raw } => write!(f, "invalid event JSON body `{raw}`"),
        }
    }
}

impl std::error::Error for EventError {}

impl From<StoreError> for EventError {
    fn from(e: StoreError) -> Self {
        EventError::Store(e)
    }
}

impl From<IdError> for EventError {
    fn from(e: IdError) -> Self {
        EventError::Id(e)
    }
}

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
    /// to; must exist (named [`EventError::UnknownScopeAnchor`]).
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

// --- row helpers --------------------------------------------------------------

/// Column order fixed for every SELECT over `events` (row parsers depend
/// on it; chronicle SELECT_COLUMNS precedent).
const SELECT_COLUMNS: &str = "event_id, scope_anchor, scheduled_date, \
     window_start, window_end, player_agreed, undecided, world_event, \
     visibility, prereqs, resource_reqs";

/// Text cell at `idx` (missing/typed-wrong cell = corrupt row — refuse
/// loudly, rules row-helper precedent).
fn text(row: &Row, idx: usize, column: &str) -> Result<String, EventError> {
    row.get(idx)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| {
            EventError::Store(StoreError::Sql(format!(
                "event row missing `{column}` cell"
            )))
        })
}

/// Integer cell at `idx` (day numbers, flags); same corruption contract.
fn int(row: &Row, idx: usize, column: &str) -> Result<i64, EventError> {
    row.get(idx).and_then(|v| v.as_i64()).ok_or_else(|| {
        EventError::Store(StoreError::Sql(format!(
            "event row missing `{column}` cell"
        )))
    })
}

/// Integer-or-NULL cell at `idx` (window bounds; scope opt_text pattern —
/// `Some(Value::Null)` and `None` are both NULL).
fn opt_int(row: &Row, idx: usize, column: &str) -> Result<Option<i64>, EventError> {
    match row.get(idx) {
        Some(Value::Integer(n)) => Ok(Some(*n)),
        Some(Value::Null) | None => Ok(None),
        _ => Err(EventError::Store(StoreError::Sql(format!(
            "event row: `{column}` must be an integer or NULL"
        )))),
    }
}

/// Parse a stored id cell; unparseable = corrupt data (named
/// [`EventError::MalformedId`] carrying the raw string).
fn parse_id(raw: &str) -> Result<EntityId, EventError> {
    EntityId::parse(raw).map_err(|_| EventError::MalformedId {
        raw: raw.to_string(),
    })
}

/// Parse a stored event id: grammar + `event` domain (§3.5; the kind
/// segment is free — baseline kind registration is T8/T9).
fn parse_event_id(raw: &str) -> Result<EntityId, EventError> {
    let id = parse_id(raw)?;
    if id.domain() != "event" {
        return Err(EventError::BadDomain {
            raw: raw.to_string(),
        });
    }
    Ok(id)
}

/// Parse a stored JSON cell (prereqs/resource_reqs); unparseable =
/// corrupt data (named [`EventError::InvalidBody`]).
fn parse_json(raw: &str) -> Result<serde_json::Value, EventError> {
    serde_json::from_str(raw).map_err(|_| EventError::InvalidBody {
        raw: raw.to_string(),
    })
}

/// Parse a stored prereqs cell: a JSON array of id strings (§3.6 stable
/// ids, never positional).
fn parse_refs(raw: &str) -> Result<Vec<EntityId>, EventError> {
    let value = parse_json(raw)?;
    let mut ids = Vec::new();
    for item in value.as_array().ok_or_else(|| EventError::InvalidBody {
        raw: raw.to_string(),
    })? {
        let text = item.as_str().ok_or_else(|| EventError::InvalidBody {
            raw: raw.to_string(),
        })?;
        ids.push(parse_id(text)?);
    }
    Ok(ids)
}

/// Parse a stored resource_reqs cell: a JSON array of objects
/// `{"id": "<stable id>"[, "qty": <int ≥ 1>]}` (§3.6).
fn parse_resource_reqs(raw: &str) -> Result<Vec<ResourceReq>, EventError> {
    let value = parse_json(raw)?;
    let mut reqs = Vec::new();
    for item in value.as_array().ok_or_else(|| EventError::InvalidBody {
        raw: raw.to_string(),
    })? {
        let id_text = item
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| EventError::InvalidBody {
                raw: raw.to_string(),
            })?;
        let id = parse_id(id_text)?;
        let qty = match item.get("qty") {
            None | Some(serde_json::Value::Null) => None,
            Some(q) => {
                let n = q.as_u64().ok_or_else(|| EventError::BadQty {
                    raw: item.to_string(),
                })?;
                let qty = u32::try_from(n).map_err(|_| EventError::BadQty {
                    raw: item.to_string(),
                })?;
                if qty < 1 {
                    return Err(EventError::BadQty {
                        raw: item.to_string(),
                    });
                }
                Some(qty)
            }
        };
        reqs.push(ResourceReq { id, qty });
    }
    Ok(reqs)
}

/// Parse a stored day number (§3.4): non-negative i64 → [`Date`];
/// negative = corrupt row (named [`EventError::BadDate`]).
fn parse_day(raw: i64) -> Result<Date, EventError> {
    Date::try_from_day_number(raw).map_err(|_| EventError::BadDate {
        raw: raw.to_string(),
    })
}

/// Parse a stored 0/1 flag cell (§3.5 booleans stored as INTEGER).
fn parse_flag(raw: i64, column: &str) -> Result<bool, EventError> {
    match raw {
        0 => Ok(false),
        1 => Ok(true),
        other => Err(EventError::Store(StoreError::Sql(format!(
            "event row: `{column}` must be 0 or 1, got {other}"
        )))),
    }
}

/// Parse a stored visibility cell (§1.6): bare lowercase TEXT; unknown =
/// corrupt row (chronicle OQ-6 strictness precedent — the shared parse is
/// Option-only; the event layer owns strictness via the Sql channel).
fn parse_visibility(raw: &str) -> Result<Visibility, EventError> {
    Visibility::parse(raw).ok_or_else(|| {
        EventError::Store(StoreError::Sql(format!(
            "event row carries unknown visibility `{raw}`"
        )))
    })
}

/// Parse an `events` row (column order fixed by [`SELECT_COLUMNS`]).
fn parse_event_row(row: Row) -> Result<EventRecord, EventError> {
    let window_start = opt_int(&row, 3, "window_start")?
        .map(parse_day)
        .transpose()?;
    let window_end = opt_int(&row, 4, "window_end")?.map(parse_day).transpose()?;
    Ok(EventRecord {
        event_id: parse_event_id(&text(&row, 0, "event_id")?)?,
        scope_anchor: parse_id(&text(&row, 1, "scope_anchor")?)?,
        scheduled_date: parse_day(int(&row, 2, "scheduled_date")?)?,
        window_start,
        window_end,
        player_agreed: parse_flag(int(&row, 5, "player_agreed")?, "player_agreed")?,
        undecided: parse_flag(int(&row, 6, "undecided")?, "undecided")?,
        world_event: parse_flag(int(&row, 7, "world_event")?, "world_event")?,
        visibility: parse_visibility(&text(&row, 8, "visibility")?)?,
        prereqs: parse_refs(&text(&row, 9, "prereqs")?)?,
        resource_reqs: parse_resource_reqs(&text(&row, 10, "resource_reqs")?)?,
    })
}

// --- existence + live-id helpers ------------------------------------------------

/// Event existence (create-time duplicate guard / update existence guard).
fn event_exists(store: &Store, event_id: &EntityId) -> Result<bool, EventError> {
    let rows = store.query(
        "SELECT event_id FROM events WHERE event_id = ?",
        &[Value::Text(event_id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Scope-anchor existence (§3.3/§3.5): the anchor must name a live scope
/// instance (lore.rs anchor precedent — a dedicated named error, not the
/// ref gate).
fn scope_anchor_exists(store: &Store, anchor: &str) -> Result<bool, EventError> {
    let rows = store.query(
        "SELECT instance_id FROM scope_instances WHERE instance_id = ?",
        &[Value::Text(anchor.to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Pass-1 id set for the apply-time gate (§1.2): every existing event id
/// PLUS every scope-instance id (scope-state prereqs resolve against the
/// scope table; rules live-rule-ids precedent). Corrupt rows refuse
/// loudly; duplicate ids are impossible (PKs) — `index_ids` would name
/// one as a data bug.
fn live_event_ids(store: &Store) -> Result<IdIndex, EventError> {
    let mut ids: Vec<EntityId> = Vec::new();
    for row in store.query("SELECT event_id FROM events ORDER BY event_id", &[])? {
        ids.push(parse_id(&text(&row, 0, "event_id")?)?);
    }
    for row in store.query(
        "SELECT instance_id FROM scope_instances ORDER BY instance_id",
        &[],
    )? {
        ids.push(parse_id(&text(&row, 0, "instance_id")?)?);
    }
    Ok(ids::index_ids(ids.iter())?)
}

/// Pass-1 id set for the item-domain resource-req gate (§1.2; task
/// 0007-T5 seam flip): every LIVE `item_catalog` id UNION every live
/// `item_owned` id (both item tables; retired items leave the sets via
/// hard delete + tombstone, so later refs classify Retired, never
/// Missing). Deliberately NOT merged into [`live_event_ids`] — prereqs
/// never name items; only resource reqs do (separate gate step,
/// separate live set). Corrupt rows refuse loudly; duplicate ids are
/// impossible within a table (PKs) — the union of two disjoint id
/// domains (`item.catalog.*`/`item.owned.*` vs prereq domains) can
/// still not collide.
fn live_item_ids(store: &Store) -> Result<IdIndex, EventError> {
    let mut ids: Vec<EntityId> = Vec::new();
    for row in store.query(
        "SELECT catalog_id FROM item_catalog ORDER BY catalog_id",
        &[],
    )? {
        ids.push(parse_id(&text(&row, 0, "catalog_id")?)?);
    }
    for row in store.query("SELECT owned_id FROM item_owned ORDER BY owned_id", &[])? {
        ids.push(parse_id(&text(&row, 0, "owned_id")?)?);
    }
    Ok(ids::index_ids(ids.iter())?)
}

// --- validation chain (§3.5/§3.6, §1.2) ----------------------------------------

/// Prereq reference domain whitelist (§3.6): other events, state
/// predicates, scope states.
fn prereq_domain_ok(domain: &str) -> bool {
    matches!(domain, "event" | "pred" | "scope")
}

/// Resource reference domain whitelist (§3.6): items and resource
/// classes (both registered §1.2 domains; item tables landed in T5,
/// resclass registry arrives T8/T9).
fn resource_domain_ok(domain: &str) -> bool {
    matches!(domain, "item" | "resclass")
}

/// Filter prereq refs to the domains the prereq apply-time gate can
/// resolve (§1.2): `event`/`scope` have live tables; `pred` is
/// GRAMMAR-ONLY until its registration table lands (T8/T9) — gating
/// it would false-reject valid content, so it skips the gate
/// (documented here and in [`dangling_report`]). Item-domain refs are
/// NOT prereqs and never pass through this filter — they are gated
/// separately against [`live_item_ids`] (task 0007-T5 seam flip).
fn gateable(refs: &[EntityId]) -> Vec<EntityId> {
    refs.iter()
        .filter(|id| matches!(id.domain(), "event" | "scope"))
        .cloned()
        .collect()
}

/// The full write-time validation chain (deterministic order): domain
/// check → existence guard → scope anchor → flag consistency →
/// window/qty → ref domain whitelist → apply-time ref gate → item-domain
/// resource-req gate (task 0007-T5). `is_update` inverts the existence
/// guard (update requires the event to exist).
fn validate_record(store: &Store, record: &EventRecord, is_update: bool) -> Result<(), EventError> {
    // 1. id domain (grammar is guaranteed by the typed EntityId; the
    //    domain segment must be `event` — §3.5).
    if record.event_id.domain() != "event" {
        return Err(EventError::BadDomain {
            raw: record.event_id.as_str().to_string(),
        });
    }
    let id_text = record.event_id.as_str().to_string();
    // 2. existence guard (create: duplicate; update: must exist).
    let exists = event_exists(store, &record.event_id)?;
    if is_update && !exists {
        return Err(EventError::UnknownEvent { event_id: id_text });
    }
    if !is_update && exists {
        return Err(EventError::DuplicateEvent { event_id: id_text });
    }
    // 3. scope anchor (§3.3/§3.5): must name a live scope instance.
    if !scope_anchor_exists(store, record.scope_anchor.as_str())? {
        return Err(EventError::UnknownScopeAnchor {
            event_id: id_text,
            scope: record.scope_anchor.as_str().to_string(),
        });
    }
    // 4. flag consistency (§3.5: player-agreed and undecided are
    //    mutually exclusive by definition).
    if record.player_agreed && record.undecided {
        return Err(EventError::ContradictoryFlags { event_id: id_text });
    }
    // 5a. window bounds (§3.6: independently optional; both present ⇒
    //     start ≤ end).
    let bad_window = matches!(
        (record.window_start, record.window_end),
        (Some(start), Some(end)) if start.day_number() > end.day_number()
    );
    if bad_window {
        return Err(EventError::BadWindow { event_id: id_text });
    }
    // 5b. resource quantities (§3.6: ≥ 1 when present).
    for req in &record.resource_reqs {
        if req.qty == Some(0) {
            return Err(EventError::BadQty {
                raw: req.id.as_str().to_string(),
            });
        }
    }
    // 6. ref domain whitelists (§3.6): prereqs event/pred/scope;
    //    resources item/resclass.
    for id in &record.prereqs {
        if !prereq_domain_ok(id.domain()) {
            return Err(EventError::BadRefDomain {
                raw: id.as_str().to_string(),
            });
        }
    }
    for req in &record.resource_reqs {
        if !resource_domain_ok(req.id.domain()) {
            return Err(EventError::BadRefDomain {
                raw: req.id.as_str().to_string(),
            });
        }
    }
    // 7. apply-time ref gate (§1.2): gateable domains only (see
    //    [`gateable`]). Rejects with UnresolvedRefs naming every missing
    //    id (sorted, deduped).
    let gate_refs = gateable(&record.prereqs);
    ids::check_apply_refs(gate_refs.iter(), &live_event_ids(store)?).map_err(EventError::Id)?;
    // 7b. item-domain resource-req gate (§3.6; task 0007-T5 seam flip):
    //    every item-domain ref (ANY kind — item.catalog.*/item.owned.*)
    //    must name a LIVE row in the item tables; `pred`/`resclass`
    //    remain grammar-only until T8/T9. Reuses the UnresolvedRefs
    //    shape (sorted, deduped) via the shared ids gate — no new error
    //    variant. Deterministic: step 7 (prereq gate) fires first when
    //    both fail.
    let item_refs: Vec<&EntityId> = record
        .resource_reqs
        .iter()
        .filter(|req| req.id.domain() == "item")
        .map(|req| &req.id)
        .collect();
    ids::check_apply_refs(item_refs, &live_item_ids(store)?).map_err(EventError::Id)?;
    Ok(())
}

// --- CRUD surface (§3.5/§3.6; task 0006-T6) ------------------------------------

/// Optional window bound → Value (NULL when absent — the window columns
/// are independently nullable, §3.6).
fn day_value(day: Option<Date>) -> Value {
    day.map_or(Value::Null, |d| Value::Integer(d.day_number()))
}

/// Serialize prereqs to the stored JSON array of id strings.
fn prereqs_json(prereqs: &[EntityId]) -> serde_json::Value {
    serde_json::Value::Array(
        prereqs
            .iter()
            .map(|id| serde_json::Value::String(id.as_str().to_string()))
            .collect(),
    )
}

/// Serialize resource requirements to the stored JSON array of
/// `{"id": ..., "qty": ...}` objects (qty omitted when None).
fn resource_reqs_json(reqs: &[ResourceReq]) -> serde_json::Value {
    serde_json::Value::Array(
        reqs.iter()
            .map(|req| {
                let mut object = serde_json::Map::new();
                object.insert(
                    "id".to_string(),
                    serde_json::Value::String(req.id.as_str().to_string()),
                );
                if let Some(qty) = req.qty {
                    object.insert("qty".to_string(), serde_json::Value::from(qty));
                }
                serde_json::Value::Object(object)
            })
            .collect(),
    )
}

/// Create an event (§3.5 authored entity; ids assigned by the caller).
/// Runs the full validation chain with the create-time duplicate guard,
/// then INSERTs the row.
pub fn create_event(store: &Store, record: &EventRecord) -> Result<(), EventError> {
    validate_record(store, record, false)?;
    let id_text = record.event_id.as_str().to_string();
    store.query(
        "INSERT INTO events (event_id, scope_anchor, scheduled_date, window_start, \
         window_end, player_agreed, undecided, world_event, visibility, prereqs, \
         resource_reqs) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            Value::Text(id_text),
            Value::Text(record.scope_anchor.as_str().to_string()),
            Value::Integer(record.scheduled_date.day_number()),
            day_value(record.window_start),
            day_value(record.window_end),
            Value::Integer(i64::from(record.player_agreed)),
            Value::Integer(i64::from(record.undecided)),
            Value::Integer(i64::from(record.world_event)),
            Value::Text(record.visibility.as_text().to_string()),
            Value::Text(prereqs_json(&record.prereqs).to_string()),
            Value::Text(resource_reqs_json(&record.resource_reqs).to_string()),
        ],
    )?;
    Ok(())
}

/// Fetch one event by id; `Ok(None)` = absent (get-or-null contract,
/// scope get precedent).
pub fn get_event(store: &Store, event_id: &EntityId) -> Result<Option<EventRecord>, EventError> {
    let rows = store.query(
        &format!("SELECT {SELECT_COLUMNS} FROM events WHERE event_id = ?"),
        &[Value::Text(event_id.as_str().to_string())],
    )?;
    rows.into_iter().next().map(parse_event_row).transpose()
}

/// Update an existing event's full state (the §9 apply path rewrites
/// records wholesale). Runs the validation chain with the inverted
/// existence guard (update requires the event), then UPDATEs every
/// column except the PK.
pub fn update_event(store: &Store, record: &EventRecord) -> Result<(), EventError> {
    validate_record(store, record, true)?;
    let id_text = record.event_id.as_str().to_string();
    store.query(
        "UPDATE events SET scope_anchor = ?, scheduled_date = ?, window_start = ?, \
         window_end = ?, player_agreed = ?, undecided = ?, world_event = ?, \
         visibility = ?, prereqs = ?, resource_reqs = ? WHERE event_id = ?",
        &[
            Value::Text(record.scope_anchor.as_str().to_string()),
            Value::Integer(record.scheduled_date.day_number()),
            day_value(record.window_start),
            day_value(record.window_end),
            Value::Integer(i64::from(record.player_agreed)),
            Value::Integer(i64::from(record.undecided)),
            Value::Integer(i64::from(record.world_event)),
            Value::Text(record.visibility.as_text().to_string()),
            Value::Text(prereqs_json(&record.prereqs).to_string()),
            Value::Text(resource_reqs_json(&record.resource_reqs).to_string()),
            Value::Text(id_text),
        ],
    )?;
    Ok(())
}

/// Delete an event (hard delete + tombstone: the tombstone row keeps
/// refs to the deleted event classifying Retired, never Missing — §1.2).
/// `reason` is recorded on the tombstone (brief D6). Deleting a
/// never-existent id is rejected with [`EventError::UnknownEvent`] and
/// mints NO tombstone — otherwise a ref to an id that never existed
/// would misclassify Retired instead of Missing (§1.2).
pub fn delete_event(store: &Store, event_id: &EntityId, reason: &str) -> Result<(), EventError> {
    if !event_exists(store, event_id)? {
        return Err(EventError::UnknownEvent {
            event_id: event_id.as_str().to_string(),
        });
    }
    store.query(
        "DELETE FROM events WHERE event_id = ?",
        &[Value::Text(event_id.as_str().to_string())],
    )?;
    tombstone::add(store, event_id, reason).map_err(|e| match e {
        crate::tombstone::TombstoneError::Store(e) => EventError::Store(e),
        crate::tombstone::TombstoneError::Id(e) => EventError::Id(e),
    })?;
    Ok(())
}

/// List events with a target date inside `[start, end]` (inclusive both
/// ends — §3.6 scheduling query), ordered by `(scheduled_date,
/// event_id)` for determinism.
pub fn list_events_scheduled_between(
    store: &Store,
    start: Date,
    end: Date,
) -> Result<Vec<EventRecord>, EventError> {
    if start.day_number() > end.day_number() {
        return Ok(Vec::new());
    }
    let rows = store.query(
        &format!(
            "SELECT {SELECT_COLUMNS} FROM events \
             WHERE scheduled_date BETWEEN ? AND ? \
             ORDER BY scheduled_date, event_id"
        ),
        &[
            Value::Integer(start.day_number()),
            Value::Integer(end.day_number()),
        ],
    )?;
    rows.into_iter().map(parse_event_row).collect()
}

/// Load-time two-pass dangling report (§1.2): pass 1 loads every live
/// event id AND scope-instance id (prereqs resolve against both) plus
/// every event's refs — prereqs AND the scope anchor itself (an anchor
/// naming a deleted scope must show up here, not silently — rules
/// MINOR-1 lesson) AND the item-domain resource-req ids (task 0007-T5
/// seam flip); pass 2 resolves each ref against live + tombstoned
/// (`crate::tombstone`) and returns ONE report (retired ≠ missing,
/// sorted, deduped). Dangling refs are never fatal and never silent —
/// event data stays readable alongside the report; corrupt stored cells
/// still refuse loudly as named errors (the strict-parse rule).
///
/// Grammar-only domains are skipped until their registration tables
/// land (T8/T9): `pred.*` prereqs and `resclass.*` resource-req ids
/// (the §3.6 whitelist) have no table to resolve against yet, so they
/// leave no report entries (revisit then — same skip as the apply-time
/// gate). Item-domain resource refs DO enter the report since T5: they
/// resolve against a SEPARATE live item id set (item tables — the same
/// separation the apply-time gate keeps; see [`live_item_ids`]), with
/// retired items classifying Retired via the tombstone index.
pub fn dangling_report(store: &Store) -> Result<crate::ids::DanglingReport, EventError> {
    let live = live_event_ids(store)?;
    let live_items = live_item_ids(store)?;
    let mut refs: Vec<EntityId> = Vec::new();
    let mut item_refs: Vec<EntityId> = Vec::new();
    for row in store.query(
        "SELECT scope_anchor, prereqs, resource_reqs FROM events ORDER BY event_id",
        &[],
    )? {
        refs.push(parse_id(&text(&row, 0, "scope_anchor")?)?);
        refs.extend(
            parse_refs(&text(&row, 1, "prereqs")?)?
                .into_iter()
                .filter(|id| matches!(id.domain(), "event" | "scope")),
        );
        // resource_reqs (col 2): item-domain refs enter the report
        // (task 0007-T5 seam flip); resclass stays grammar-only until
        // T8/T9 (doc comment above). Stored as an object array — parse
        // with the resource-reqs parser, not the plain id-array parser.
        item_refs.extend(
            parse_resource_reqs(&text(&row, 2, "resource_reqs")?)?
                .into_iter()
                .filter(|req| req.id.domain() == "item")
                .map(|req| req.id),
        );
    }
    let tombstoned = tombstone::index(store).map_err(|e| match e {
        crate::tombstone::TombstoneError::Store(e) => EventError::Store(e),
        crate::tombstone::TombstoneError::Id(e) => EventError::Id(e),
    })?;
    // Two live sets, ONE report: anchors/prereqs resolve against the
    // event/scope set, item refs against the item set. The id domains
    // are disjoint, so the two resolutions cannot collide; the merge
    // re-sorts to keep the report contract (sorted by (status, id),
    // deduped — [`crate::ids::find_dangling`] ordering).
    let mut report = ids::find_dangling(refs.iter(), &live, &tombstoned);
    let items = ids::find_dangling(item_refs.iter(), &live_items, &tombstoned);
    report.entries.extend(items.entries);
    report
        .entries
        .sort_by(|a, b| a.status.cmp(&b.status).then_with(|| a.id.cmp(&b.id)));
    report
        .entries
        .dedup_by(|a, b| a.status == b.status && a.id == b.id);
    Ok(report)
}

/// Ensure the event table + index exist (idempotent; called on every
/// create/open beside the lore/scope/rules ensures).
pub(super) fn ensure_event_tables(store: &Store) -> Result<(), EventError> {
    for statement in EVENT_TABLE_DDL {
        store.query(statement, &[])?;
    }
    Ok(())
}
