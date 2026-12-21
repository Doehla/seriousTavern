//! `narrative` MCP — fetch tools for the §8.3 "Narrative (§5.)" R-class
//! read paths: arcs (§5.1), threads (§5.2), beliefs (§5.3), reputation
//! (§5.4). One module (brief D1): the four tools are thin
//! post-filters/projections over four existing DALs.
//!
//! Fetch tools (READ/QUERY class only):
//!
//! - `arc_query` — arc status/stakes/participants/linked events
//!   (§5.1); visibility-filtered (§1.6).
//! - `thread_query` — threads, derived clock `filled` values, deadline
//!   status vs an INJECTED current in-game date (§5.2; no wall clock).
//! - `belief_query` — belief records by holder/subject/stance (§5.3);
//!   believed-by views resolve pointers (§4.2) over belief RECORDS.
//! - `rep_query` — rep records by (holder, faction) with standing
//!   projection (§5.4; the §4.3 cohesion input read surface — COMPUTE
//!   stays simulation-side, 0008 L28-29).
//!
//! NOT here: the four W-class siblings `arc_status_update`,
//! `thread_progress`, `belief_disclose`, `rep_adjust` (§8.3 L1974/
//! L1978/L1984/L1989) — their `request -> validate -> apply` path runs
//! through the §9 pipeline (0008-D1), never MCP.
//!
//! Query path: [`query`] dispatches a tool name to a pure store query.
//! Args and results are JSON; errors are named
//! ([`McpError`](crate::McpError)) — no new variants (D5):
//! `UnknownTool` (unregistered name), `InvalidArgs` (missing/wrong-
//! typed/malformed id, bad status/stance/current_day token), `Query`
//! (domain error verbatim, not-found, retired-ref). Not-found is a
//! NAMED Query error, never null (characters precedent).
//!
//! VISIBILITY (§1.6): every tool takes an optional `audience` arg
//! (`gm`/`player` via [`Visibility::parse`]); absent/null → `None` →
//! unfiltered GM view (the DAL `visible_to_audience` seam).
//!
//! DERIVED reads only (0008-D3/AC2): thread clock `filled`, deadline
//! status, and rep standing are computed at the read boundary over
//! the chronicle log — never stored counters. Every chronicle access
//! under a tool is SQL type-filtered (`thread.progress` /
//! `rep.standing`), so unknown rtypes are never read (D6); a corrupt
//! payload under a KNOWN rtype propagates loud as `McpError::Query`.
//!
//! Id grammar (§1.2): every id arg goes through [`EntityId::parse`] —
//! exactly three segments `domain.kind.slug`; malformed ids are named
//! `InvalidArgs` (D4). Domain restrictions stay at the DAL (e.g. the
//! belief holder `char|org` gate) — MCP parses, does not re-gate.

pub mod arcs;
pub mod beliefs;
pub mod reputation;
pub mod threads;

use serde_json::{Value, json};

use crate::McpError;
use crate::narrative::arcs::{Arc, ArcStatus, get_arc, list_arcs};
use crate::narrative::beliefs::{
    Belief, BeliefEvidenceLink, BeliefStance, BeliefSubject, beliefs_about_subject,
    beliefs_held_by_holder, evidence_for_belief, get_belief, list_beliefs,
};
use crate::narrative::reputation::{
    Rep, StandingView, get_rep, list_by_faction, list_by_holder, standing_of,
};
use crate::narrative::threads::{
    ClockView, DeadlineStatus, Thread, ThreadDeadline, ThreadStatus, deadline_status, get_thread,
    list_threads, thread_clock,
};
use crate::shared::chronicle::provenance_to_text;
use crate::shared::ids::{ENTITY_ID_PATTERN, EntityId};
use crate::shared::search::{bounded, fragment_matches, opt_name_fragment};
use crate::shared::visibility::Visibility;
use crate::store::ReadOnlyStore;

use super::FetchTool;

/// Fetch tools the `narrative` MCP exposes.
///
/// Names and purposes mirror the §8.3 "Narrative (§5.)" catalog;
/// registration order = the catalog order (pin-tested, D7).
pub fn fetch_tools() -> Vec<FetchTool> {
    vec![
        FetchTool {
            name: "arc_query",
            summary: "arc status/stakes/participants/linked events (§5.1); \
                      visibility-filtered (§1.6)",
            description: "arc status/stakes/participants/linked events \
                          (§5.1); visibility-filtered (§1.6) — id is a \
                          §1.2 id (domain.kind.slug); omit it for list \
                          mode (optionally filter by status), or pass one \
                          to get a single arc. \
                          name_fragment narrows the list by \
                          case-insensitive substring of the id slug \
                          (bounded).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    // §1.2 id grammar (EntityId::parse at runtime —
                    // arc_query); pattern mirrors it.
                    "id": { "type": "string", "pattern": ENTITY_ID_PATTERN },
                    // §8.2 name-fragment search (0015-T2): optional case-insensitive
                    // substring filter (labels for char/org, catalog names for inventory,
                    // id slug for narrative); list/search mode only — ignored when an id
                    // arg is present. NOT an id param: no pattern (pattern-IFF pin).
                    "name_fragment": { "type": "string" },
                    "status": { "type": "string", "enum": ["proposed", "active", "resolved", "abandoned"] },
                    "audience": { "type": "string", "enum": ["gm", "player"] },
                },
                // No required args: `id` absent → list mode (optional
                // client-side `status` filter); present → get-by-id. Unknown
                // args keys are ignored at runtime (forward-compatible);
                // additionalProperties:false is advisory (rmcp never
                // enforces — get_tool unoverridden).
                "additionalProperties": false,
            }),
        },
        FetchTool {
            name: "thread_query",
            summary: "threads, derived clock `filled` values, deadline status \
                      vs the current in-game date (§5.2)",
            description: "threads, derived clock `filled` values, deadline \
                          status vs the current in-game date (§5.2) — id \
                          is a §1.2 id (domain.kind.slug); omit it for \
                          list mode, or pass one to get a single thread. \
                          name_fragment narrows the list by \
                          case-insensitive substring of the id slug \
                          (bounded).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    // §1.2 id grammar (EntityId::parse at runtime —
                    // thread_query); pattern mirrors it.
                    "id": { "type": "string", "pattern": ENTITY_ID_PATTERN },
                    // §8.2 name-fragment search (0015-T2): optional case-insensitive
                    // substring filter (labels for char/org, catalog names for inventory,
                    // id slug for narrative); list/search mode only — ignored when an id
                    // arg is present. NOT an id param: no pattern (pattern-IFF pin).
                    "name_fragment": { "type": "string" },
                    "status": { "type": "string", "enum": ["open", "complete", "failed", "abandoned"] },
                    "audience": { "type": "string", "enum": ["gm", "player"] },
                    "current_day": { "type": "integer" },
                },
                // `current_day` is the OPTIONAL injected in-game day: with
                // it every row carries a `deadline_status` face
                // (`on_track`/`overdue`); without it the face is null (no
                // wall clock, D3/AC2).
                "additionalProperties": false,
            }),
        },
        FetchTool {
            name: "belief_query",
            summary: "belief records by holder/subject/stance (§5.3); \
                      believed-by views resolve pointers (§4.2)",
            description: "belief records by holder/subject/stance (§5.3); \
                          believed-by views resolve pointers (§4.2) — id \
                          and holder are §1.2 ids (domain.kind.slug); \
                          omit id for list mode (filter by holder/subject/\
                          stance), or pass one to get a single belief.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    // §1.2 id grammar (EntityId::parse at runtime —
                    // belief_query); pattern mirrors it. `holder` parses
                    // through the same grammar (fn parse_id).
                    "id": { "type": "string", "pattern": ENTITY_ID_PATTERN },
                    "holder": { "type": "string", "pattern": ENTITY_ID_PATTERN },
                    // `subject` is strict-decoded at runtime by
                    // `BeliefSubject::from_json` (a `kind` tag + per-kind
                    // keys; bad shape is a named InvalidArgs) — object is
                    // the only shape the decoder accepts, so the type is
                    // faithful. No pattern: not an id param.
                    "subject": { "type": "object" },
                    "stance": { "type": "string", "enum": ["held", "disbelieved", "uncertain"] },
                    "audience": { "type": "string", "enum": ["gm", "player"] },
                },
                "additionalProperties": false,
            }),
        },
        FetchTool {
            name: "rep_query",
            summary: "rep records by (holder, faction) with standing \
                      projection (§5.4)",
            description: "rep records by (holder, faction) with standing \
                          projection (§5.4) — id/holder/faction are §1.2 \
                          ids (domain.kind.slug); one of 'id', 'holder', \
                          or 'faction' is required (holder wins over \
                          faction when both given).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    // §1.2 id grammar (EntityId::parse at runtime —
                    // parse_id on each); pattern mirrors it.
                    "id": { "type": "string", "pattern": ENTITY_ID_PATTERN },
                    "holder": { "type": "string", "pattern": ENTITY_ID_PATTERN },
                    "faction": { "type": "string", "pattern": ENTITY_ID_PATTERN },
                    "audience": { "type": "string", "enum": ["gm", "player"] },
                },
                // The one-of('id','holder','faction') requirement is
                // runtime-enforced (the schema stays a flat mirror; the
                // contract rides the description() note — calendar XOR
                // precedent). `holder` wins over `faction` when both given.
                "additionalProperties": false,
            }),
        },
    ]
}

// --- dispatch ----------------------------------------------------------------------

/// Query dispatch (§8.3): tool name → pure store query → JSON result.
/// Unknown names are a named error; the four W-class siblings live in
/// the §9 pipeline, never here (0008-D1).
pub fn query(tool: &str, store: &ReadOnlyStore, args: &Value) -> Result<Value, McpError> {
    match tool {
        "arc_query" => arc_query(store, args),
        "thread_query" => thread_query(store, args),
        "belief_query" => belief_query(store, args),
        "rep_query" => rep_query(store, args),
        other => Err(McpError::UnknownTool {
            name: other.to_string(),
        }),
    }
}

// --- arg parsing ---------------------------------------------------------------------

/// Optional string arg: absent/null → `None`; string → clone; anything
/// else is a named InvalidArgs (edges/calendar precedent).
fn opt_str(args: &Value, field: &str, tool: &'static str) -> Result<Option<String>, McpError> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => Ok(Some(raw.clone())),
        _ => Err(McpError::InvalidArgs {
            tool,
            message: format!("'{field}' must be a string"),
        }),
    }
}

/// Parse a stable id arg; malformed ids are named InvalidArgs
/// (`{field}: {e}`, D4).
fn parse_id(tool: &'static str, field: &str, raw: &str) -> Result<EntityId, McpError> {
    EntityId::parse(raw).map_err(|e| McpError::InvalidArgs {
        tool,
        message: format!("{field}: {e}"),
    })
}

/// Audience ceiling (§1.6 visibility grammar): `gm` or `player`;
/// garbage is a named InvalidArgs (characters precedent). Absent/null
/// → `None` → unfiltered GM view (D3).
fn opt_visibility(
    args: &Value,
    field: &str,
    tool: &'static str,
) -> Result<Option<Visibility>, McpError> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => {
            Visibility::parse(raw)
                .map(Some)
                .ok_or_else(|| McpError::InvalidArgs {
                    tool,
                    message: format!(
                        "'{field}': unknown visibility '{raw}' (expected gm or player)"
                    ),
                })
        }
        _ => Err(McpError::InvalidArgs {
            tool,
            message: format!("'{field}' must be a string"),
        }),
    }
}

/// Optional injected in-game day (`current_day`, thread_query only):
/// absent/null → `None` (deadline face null); integer → the day;
/// anything else is a named InvalidArgs. No wall clock (D3/AC2).
fn opt_current_day(args: &Value, tool: &'static str) -> Result<Option<i64>, McpError> {
    match args.get("current_day") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_i64().map(Some).ok_or_else(|| McpError::InvalidArgs {
            tool,
            message: "'current_day' must be an integer".to_string(),
        }),
    }
}

// --- tools ---------------------------------------------------------------------------

/// `arc_query`: two modes, discriminated by `id`:
///
/// - **get mode** (`id` present): one arc by stable id; missing or
///   audience-hidden → named Query error `arc {raw_id} not found`
///   (never null, D5).
/// - **list mode** (no `id`): all arcs ordered by arc_id, optional
///   client-side `status` filter (`proposed`/`active`/`resolved`/
///   `abandoned`; bad token → InvalidArgs).
///
/// Optional `audience` (§1.6) filters both modes; absent/null → GM
/// view. In list mode `name_fragment` narrows by case-insensitive
/// substring of the id slug (bounded; 0015-T2). Unknown args keys are
/// ignored (forward-compatible).
///
/// NOT here: `arc_status_update` — W tool whose mutation runs through
/// the §9 pipeline (0008-D1); arc status is a column update there,
/// never MCP.
fn arc_query(store: &ReadOnlyStore, args: &Value) -> Result<Value, McpError> {
    const TOOL: &str = "arc_query";
    let audience = opt_visibility(args, "audience", TOOL)?;
    if let Some(raw_id) = opt_str(args, "id", TOOL)? {
        let id = parse_id(TOOL, "id", &raw_id)?;
        let arc = get_arc(store, &id, audience).map_err(|e| McpError::Query {
            tool: TOOL,
            message: e.to_string(),
        })?;
        return match arc {
            Some(arc) => Ok(arc_json(&arc)),
            None => Err(McpError::Query {
                tool: TOOL,
                message: format!("arc {raw_id} not found"),
            }),
        };
    }
    let status = match opt_str(args, "status", TOOL)? {
        None => None,
        Some(raw) => Some(ArcStatus::parse(&raw).ok_or_else(|| McpError::InvalidArgs {
            tool: TOOL,
            message: format!("'status': unknown arc status '{raw}'"),
        })?),
    };
    let mut arcs = list_arcs(store, audience).map_err(|e| McpError::Query {
        tool: TOOL,
        message: e.to_string(),
    })?;
    if let Some(status) = status {
        arcs.retain(|a| a.status == status);
    }
    // 0015-T2 name-fragment search (list mode only; gated — the
    // absent-param path runs byte-identical to today). Slug segment
    // only, never the whole id (design §3).
    if let Some(frag) = opt_name_fragment(args, TOOL)? {
        arcs.retain(|a| fragment_matches(a.id.slug(), &frag));
        arcs = bounded(arcs);
    }
    Ok(arcs.iter().map(arc_json).collect())
}

/// `thread_query`: two modes, discriminated by `id`:
///
/// - **get mode** (`id` present): one thread + its derived clock
///   (+ deadline face when `current_day` is injected); missing →
///   named Query error (never null, D5).
/// - **list mode** (no `id`): all threads ordered by thread_id,
///   optional client-side `status` filter (`open`/`complete`/
///   `failed`/`abandoned`; bad token → InvalidArgs); every row is
///   augmented with the derived clock.
///
/// `current_day` is an OPTIONAL injected integer in-game day: with it,
/// each row carries a `deadline_status` face (`on_track`/`overdue`);
/// without it, `deadline_status` is null. No wall clock (D3/AC2).
/// Optional `audience` (§1.6); absent/null → GM view. In list mode
/// `name_fragment` narrows by case-insensitive substring of the id
/// slug (bounded; 0015-T2). Unknown args keys are ignored.
///
/// NOT here: `thread_progress` — W tool whose clock increments run
/// through the §9 pipeline (0008-D1); `filled` here is DERIVED over
/// the appended log, never stored.
fn thread_query(store: &ReadOnlyStore, args: &Value) -> Result<Value, McpError> {
    const TOOL: &str = "thread_query";
    let audience = opt_visibility(args, "audience", TOOL)?;
    let current_day = opt_current_day(args, TOOL)?;
    if let Some(raw_id) = opt_str(args, "id", TOOL)? {
        let id = parse_id(TOOL, "id", &raw_id)?;
        let thread = get_thread(store, &id, audience).map_err(|e| McpError::Query {
            tool: TOOL,
            message: e.to_string(),
        })?;
        return match thread {
            Some(thread) => Ok(thread_row(store, TOOL, &thread, current_day)?),
            None => Err(McpError::Query {
                tool: TOOL,
                message: format!("thread {raw_id} not found"),
            }),
        };
    }
    let status = match opt_str(args, "status", TOOL)? {
        None => None,
        Some(raw) => Some(
            ThreadStatus::parse(&raw).ok_or_else(|| McpError::InvalidArgs {
                tool: TOOL,
                message: format!("'status': unknown thread status '{raw}'"),
            })?,
        ),
    };
    let mut threads = list_threads(store, audience).map_err(|e| McpError::Query {
        tool: TOOL,
        message: e.to_string(),
    })?;
    if let Some(status) = status {
        threads.retain(|t| t.status == status);
    }
    // 0015-T2 name-fragment search (list mode only; gated — the
    // absent-param path runs byte-identical to today). Slug segment
    // only, never the whole id (design §3).
    if let Some(frag) = opt_name_fragment(args, TOOL)? {
        threads.retain(|t| fragment_matches(t.id.slug(), &frag));
        threads = bounded(threads);
    }
    let mut out = Vec::with_capacity(threads.len());
    for thread in &threads {
        out.push(thread_row(store, TOOL, thread, current_day)?);
    }
    Ok(Value::Array(out))
}

/// One thread row: record JSON + derived clock + deadline face
/// (`on_track`/`overdue` when `current_day` is injected, else null).
/// `filled` sums the `thread.progress` increments honestly — derived,
/// never stored (0008-D3/AC2).
fn thread_row(
    store: &ReadOnlyStore,
    tool: &'static str,
    thread: &Thread,
    current_day: Option<i64>,
) -> Result<Value, McpError> {
    let clock = thread_clock(store, &thread.id).map_err(|e| McpError::Query {
        tool,
        message: e.to_string(),
    })?;
    let deadline = match current_day {
        Some(day) => deadline_status(store, &thread.id, day)
            .map_err(|e| McpError::Query {
                tool,
                message: e.to_string(),
            })?
            .map(|status| Value::String(deadline_status_text(status))),
        None => None,
    };
    let mut row = thread_json(thread);
    row["clock"] = clock_json(&clock);
    row["deadline_status"] = deadline.unwrap_or(Value::Null);
    Ok(row)
}

/// The deadline face token (§5.2/§3.6): the deadline day itself is
/// `on_track`; `overdue` is strictly past the latest acceptable date.
fn deadline_status_text(status: DeadlineStatus) -> String {
    match status {
        DeadlineStatus::OnTrack => "on_track".to_string(),
        DeadlineStatus::Overdue => "overdue".to_string(),
    }
}

/// `belief_query`: modes, in precedence order:
///
/// - **get** (`id`): one belief + its evidence links (D3: get adds
///   `evidence_for_belief` as `"evidence"`); missing → named Query
///   error (never null, D5).
/// - **holder** (`holder`): beliefs held by a `char.*`/`org.*` holder
///   (domain gate lives at the DAL — `BeliefError::BadHolder`
///   surfaces as a named Query error verbatim).
/// - **subject** (`subject`): beliefs about one anchored subject —
///   strict JSON per `BeliefSubject::from_json` (bad shape →
///   InvalidArgs; id-carrying kinds go through the §1.2 grammar, D4).
/// - **list** (neither given): all beliefs.
///
/// `holder` AND `subject` combine (the subject filter applies
/// client-side over the holder rows). Optional `stance`
/// (`held`/`disbelieved`/`uncertain`) filters client-side; bad token
/// → InvalidArgs. Optional `audience` (§1.6); absent/null → GM view.
///
/// Believed-by resolves over belief RECORDS (T3 D5) — no edge
/// cross-read. NOT here: `belief_disclose` — W tool deferred to the
/// §9 pipeline (0008-D1).
fn belief_query(store: &ReadOnlyStore, args: &Value) -> Result<Value, McpError> {
    const TOOL: &str = "belief_query";
    let audience = opt_visibility(args, "audience", TOOL)?;
    let stance = match opt_str(args, "stance", TOOL)? {
        None => None,
        Some(raw) => Some(
            BeliefStance::parse(&raw).ok_or_else(|| McpError::InvalidArgs {
                tool: TOOL,
                message: format!("'stance': unknown stance '{raw}'"),
            })?,
        ),
    };
    if let Some(raw_id) = opt_str(args, "id", TOOL)? {
        let id = parse_id(TOOL, "id", &raw_id)?;
        let mut belief = get_belief(store, &id, audience)
            .map_err(|e| McpError::Query {
                tool: TOOL,
                message: e.to_string(),
            })?
            .ok_or_else(|| McpError::Query {
                tool: TOOL,
                message: format!("belief {raw_id} not found"),
            })?;
        // Get mode adds the evidence history (D3).
        belief.evidence = evidence_for_belief(store, &id).map_err(|e| McpError::Query {
            tool: TOOL,
            message: e.to_string(),
        })?;
        return Ok(belief_json(&belief));
    }
    let raw_holder = opt_str(args, "holder", TOOL)?;
    let raw_subject = args.get("subject").filter(|v| !v.is_null());
    let mut beliefs = match (&raw_holder, raw_subject) {
        (Some(raw_holder), _) => {
            let holder = parse_id(TOOL, "holder", raw_holder)?;
            beliefs_held_by_holder(store, &holder, audience).map_err(|e| McpError::Query {
                tool: TOOL,
                message: e.to_string(),
            })?
        }
        (None, Some(raw_subject)) => {
            let subject = parse_subject(TOOL, raw_subject)?;
            beliefs_about_subject(store, &subject, audience).map_err(|e| McpError::Query {
                tool: TOOL,
                message: e.to_string(),
            })?
        }
        (None, None) => list_beliefs(store, audience).map_err(|e| McpError::Query {
            tool: TOOL,
            message: e.to_string(),
        })?,
    };
    if let Some(raw_subject) = raw_subject {
        let subject = parse_subject(TOOL, raw_subject)?;
        beliefs.retain(|b| b.subject == subject);
    }
    if let Some(stance) = stance {
        beliefs.retain(|b| b.stance == stance);
    }
    Ok(beliefs.iter().map(belief_json).collect())
}

/// `rep_query`: modes, in precedence order:
///
/// - **get** (`id`): one rep + its standing projection
///   (`"standing"`/`"standing_segments"` via `standing_of`); missing →
///   named Query error (never null, D5).
/// - **holder** (`holder`): one holder's reps toward every faction.
/// - **faction** (`faction`): one faction's reps from every holder.
///
/// One of `id`/`holder`/`faction` is REQUIRED (§5.4 reads are scoped;
/// no bare list view) — absent all three is a named InvalidArgs.
/// `holder` wins over `faction` when both are given. Every returned
/// rep carries its DERIVED standing (never stored — 0008-D3); retired
/// or unknown refs refuse as a named Query error carrying the raw id
/// (the DAL drops retired rows — `RetiredRep`/`UnknownRep` are
/// DAL-internal, R5).
///
/// This is the §4.3 cohesion INPUT read surface; aggregation math
/// stays simulation-side (0008 L28-29) — no COMPUTE here. Optional
/// `audience` (§1.6); absent/null → GM view.
///
/// NOT here: `rep_adjust` — W tool whose deltas run through the §9
/// pipeline (0008-D1); standing here is projected over the appended
/// `rep.standing` log, never mutated.
fn rep_query(store: &ReadOnlyStore, args: &Value) -> Result<Value, McpError> {
    const TOOL: &str = "rep_query";
    let audience = opt_visibility(args, "audience", TOOL)?;
    if let Some(raw_id) = opt_str(args, "id", TOOL)? {
        let id = parse_id(TOOL, "id", &raw_id)?;
        let rep = get_rep(store, &id, audience)
            .map_err(|e| McpError::Query {
                tool: TOOL,
                message: e.to_string(),
            })?
            .ok_or_else(|| McpError::Query {
                tool: TOOL,
                message: format!("rep {raw_id} not found"),
            })?;
        let standing = standing_of(store, &id).map_err(|e| McpError::Query {
            tool: TOOL,
            message: e.to_string(),
        })?;
        return Ok(rep_json(&rep, &standing));
    }
    let raw_holder = opt_str(args, "holder", TOOL)?;
    let raw_faction = opt_str(args, "faction", TOOL)?;
    let reps = match (&raw_holder, &raw_faction) {
        (Some(raw_holder), _) => {
            let holder = parse_id(TOOL, "holder", raw_holder)?;
            list_by_holder(store, &holder, audience).map_err(|e| McpError::Query {
                tool: TOOL,
                message: e.to_string(),
            })?
        }
        (None, Some(raw_faction)) => {
            let faction = parse_id(TOOL, "faction", raw_faction)?;
            list_by_faction(store, &faction, audience).map_err(|e| McpError::Query {
                tool: TOOL,
                message: e.to_string(),
            })?
        }
        (None, None) => {
            return Err(McpError::InvalidArgs {
                tool: TOOL,
                message: "rep_query requires one of 'id', 'holder', or 'faction'".to_string(),
            });
        }
    };
    let mut out = Vec::with_capacity(reps.len());
    for rep in &reps {
        let standing = standing_of(store, &rep.id).map_err(|e| McpError::Query {
            tool: TOOL,
            message: e.to_string(),
        })?;
        out.push(rep_json(rep, &standing));
    }
    Ok(Value::Array(out))
}

/// Strict belief-subject arg parse: the §1.2 grammar is enforced
/// inside `from_json` for id-carrying kinds (D4); refusal is a named
/// InvalidArgs carrying the decoder's message.
fn parse_subject(tool: &'static str, raw: &Value) -> Result<BeliefSubject, McpError> {
    BeliefSubject::from_json(raw).map_err(|e| McpError::InvalidArgs {
        tool,
        message: format!("subject: {e}"),
    })
}

// --- JSON shapes -------------------------------------------------------------------------

/// One arc as JSON (§5.1 fields; ids as stable-id text, links via
/// their strict `to_json` shapes — grammar-only pass-through,
/// 0008-D6: no liveness re-check in MCP).
fn arc_json(arc: &Arc) -> Value {
    json!({
        "id": arc.id.as_str(),
        "status": arc.status.as_str(),
        "stakes": arc.stakes.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
        "participants": arc.participants.iter().map(|p| p.as_str()).collect::<Vec<_>>(),
        "linked_events": arc.linked_events.iter().map(|e| e.to_json()).collect::<Vec<_>>(),
        "scope_anchor": arc.scope_anchor.as_ref().map(|a| a.as_str().to_string()),
        "chapter_ref": arc.chapter_ref.as_ref().map(|c| c.as_str().to_string()),
        "visibility": arc.visibility.as_text(),
    })
}

/// One thread as JSON (§5.2 fields; ids as stable-id text). The
/// derived `clock` and `deadline_status` faces are added by
/// [`thread_row`], not here.
fn thread_json(thread: &Thread) -> Value {
    json!({
        "id": thread.id.as_str(),
        "status": thread.status.as_str(),
        "objective": thread.objective.iter().map(|o| o.to_json()).collect::<Vec<_>>(),
        "giver": thread.giver.as_str(),
        "participants": thread.participants.iter().map(|p| p.as_str()).collect::<Vec<_>>(),
        "clock_size": thread.clock_size,
        "deadline": thread.deadline.as_ref().map(deadline_json),
        "visibility": thread.visibility.as_text(),
    })
}

/// One thread deadline as JSON: the §3.6 scheduling shape as data
/// (`scheduled` with integer day numbers) OR an `event.*` link by
/// stable id — never both (types.rs D1).
fn deadline_json(deadline: &ThreadDeadline) -> Value {
    match deadline {
        ThreadDeadline::Scheduled {
            day,
            window_start,
            window_end,
        } => json!({
            "kind": "scheduled",
            "day": day.day_number(),
            "window_start": window_start.map(|w| w.day_number()),
            "window_end": window_end.map(|w| w.day_number()),
        }),
        ThreadDeadline::Event(id) => json!({
            "kind": "event",
            "id": id.as_str(),
        }),
    }
}

/// The derived progress-clock view as JSON (§5.2 D3): `filled` sums
/// the increments HONESTLY — no clamping; `segments` carries every
/// increment's provenance in PK order.
fn clock_json(clock: &ClockView) -> Value {
    json!({
        "size": clock.size,
        "filled": clock.filled,
        "segments": clock.segments.iter().map(|s| json!({
            "pass_id": s.pass_id,
            "step_seq": s.step_seq,
            "segments": s.segments,
            "evidence": s.evidence,
        })).collect::<Vec<_>>(),
    })
}

/// One belief as JSON (§5.3 fields; subject via its strict
/// `to_json` shape; evidence in `(seq)` order).
fn belief_json(belief: &Belief) -> Value {
    json!({
        "id": belief.id.as_str(),
        "subject": belief.subject.to_json(),
        "holder": belief.holder.as_str(),
        "stance": belief.stance.as_str(),
        "scope_anchor": belief.scope_anchor.as_ref().map(|a| a.as_str().to_string()),
        "visibility": belief.visibility.as_text(),
        "evidence": belief.evidence.iter().map(evidence_json).collect::<Vec<_>>(),
    })
}

/// One evidence link as JSON (§5.3 D3): the cited chronicle `(pass_id,
/// step_seq)` pair + this citation's per-row provenance.
fn evidence_json(link: &BeliefEvidenceLink) -> Value {
    json!({
        "seq": link.seq,
        "pass_id": link.pass_id,
        "step_seq": link.step_seq,
        "provenance": provenance_to_text(link.provenance),
    })
}

/// One rep as JSON (§5.4 fields) + its DERIVED standing projection
/// (`standing`/`standing_segments` — the §4.3 cohesion input surface;
/// honest unclamped sum over the `rep.standing` log, never stored).
fn rep_json(rep: &Rep, standing: &StandingView) -> Value {
    json!({
        "id": rep.id.as_str(),
        "holder": rep.holder.as_str(),
        "faction": rep.faction.as_str(),
        "visibility": rep.visibility.as_text(),
        "standing": standing.standing,
        "standing_segments": standing.segments.iter().map(|s| json!({
            "pass_id": s.pass_id,
            "step_seq": s.step_seq,
            "delta": s.delta,
        })).collect::<Vec<_>>(),
    })
}
