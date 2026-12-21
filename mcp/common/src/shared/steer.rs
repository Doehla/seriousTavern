//! §8.2 steered id-error helpers (task 0015-T3).
//!
//! Single source for the steered-error contract: every unknown-id and
//! malformed-id error carries a named reason + a recovery action (§8.2
//! :1930-1933), built from ONE template and ONE recovery table so the
//! wording cannot drift across tools. Keep-classes (wrong-type/missing/
//! wrong-domain/wrong-kind/unknown-tool) never route through here.

use crate::McpError;
use crate::shared::ids::EntityId;

/// Template shape, single source: `{core} — {recovery}` (EM DASH U+2014).
pub const STEER_SEPARATOR: &str = " — ";

// --- recovery wording (design §2.3 — verbatim; one const per distinct
// wording, pairs sharing wording share the const) ------------------------------

const CHAR: &str =
    "discover valid ids with char_query (omit 'char_id' to list, or search by name_fragment)";
const ORG: &str =
    "discover valid ids with org_query (omit 'org_id' to list, or search by name_fragment)";
const ARC: &str =
    "discover valid ids with arc_query (omit 'id' for list mode, or search by name_fragment)";
const THREAD: &str =
    "discover valid ids with thread_query (omit 'id' for list mode, or search by name_fragment)";
const BELIEF: &str = "discover valid ids with belief_query (omit id for list mode)";
const REP: &str =
    "discover related reps with rep_query by 'holder' or 'faction' (no bare list view)";
const INVENTORY_CATALOG: &str =
    "discover catalog ids with inventory_query (search by name_fragment)";
const INVENTORY_OWNER: &str =
    "discover owner/scope ids with char_query/org_query (omit 'char_id'/'org_id' to list)";
const EVENT: &str = "discover event ids by inspecting a full day range (from_day/to_day) instead";
const EDGE: &str = "discover endpoint ids with edge_query (no 'root': list/filter mode)";
const TRACKER_CHARACTER: &str = "discover character ids with char_query (omit 'char_id' to list)";
const TRACKER_TRACKER: &str = "discover live tracker ids with rule_fetch_applicable";

/// The 18 (tool, field) pairs the recovery table covers — exactly the
/// ID_FIELDS table (lib.rs tests); the static guard (§5.1) pins equality
/// in BOTH directions, so a new id field forces a recovery entry in the
/// same commit.
pub const RECOVERED_PAIRS: &[(&str, &str)] = &[
    ("tracker_read", "character_id"),
    ("tracker_read", "tracker_id"),
    ("char_query", "char_id"),
    ("event_schedule_inspect", "event_id"),
    ("edge_query", "root"),
    ("edge_query", "from"),
    ("edge_query", "to"),
    ("org_query", "org_id"),
    ("inventory_query", "catalog_id"),
    ("inventory_query", "owner_id"),
    ("inventory_query", "scope_ref"),
    ("arc_query", "id"),
    ("thread_query", "id"),
    ("belief_query", "id"),
    ("belief_query", "holder"),
    ("rep_query", "id"),
    ("rep_query", "holder"),
    ("rep_query", "faction"),
];

/// Recovery wording for one (tool, field) pair. Keys are EXACTLY the 18
/// ID_FIELDS pairs; values are the §2.3 consts above. An unknown pair is
/// a coder bug (the §5.1 static guard keeps the table exhaustive in both
/// directions), so it panics — fail-loud house style, unreachable at
/// runtime once the guard is green.
pub fn recovery_for(tool: &str, field: &str) -> &'static str {
    match (tool, field) {
        ("char_query", "char_id") => CHAR,
        ("org_query", "org_id") => ORG,
        ("arc_query", "id") => ARC,
        ("thread_query", "id") => THREAD,
        ("belief_query", "id") => BELIEF,
        ("belief_query", "holder") => BELIEF,
        ("rep_query", "id") => REP,
        ("rep_query", "holder") => REP,
        ("rep_query", "faction") => REP,
        ("inventory_query", "catalog_id") => INVENTORY_CATALOG,
        ("inventory_query", "owner_id") => INVENTORY_OWNER,
        ("inventory_query", "scope_ref") => INVENTORY_OWNER,
        ("event_schedule_inspect", "event_id") => EVENT,
        ("edge_query", "root") => EDGE,
        ("edge_query", "from") => EDGE,
        ("edge_query", "to") => EDGE,
        ("tracker_read", "character_id") => TRACKER_CHARACTER,
        ("tracker_read", "tracker_id") => TRACKER_TRACKER,
        _ => panic!("steer::recovery_for: no recovery for {tool}.{field}"),
    }
}

/// Steered message: `{core} — {recovery}` (the one template).
pub fn steered(core: &str, recovery: &str) -> String {
    format!("{core}{STEER_SEPARATOR}{recovery}")
}

/// S2: parse a §1.2 id arg; grammar refusal → steered InvalidArgs
/// (`{field}: {e} — {recovery}`). Replaces EVERY per-module id-parse
/// site — no module hand-rolls this message again.
pub fn invalid_id(
    tool: &'static str,
    field: &'static str,
    raw: &str,
) -> Result<EntityId, McpError> {
    EntityId::parse(raw).map_err(|e| McpError::InvalidArgs {
        tool,
        message: steered(&format!("{field}: {e}"), recovery_for(tool, field)),
    })
}

/// S1: build the steered Query error for an unknown-id site; `core` is
/// the existing not-found text built verbatim at the call site.
pub fn not_found(tool: &'static str, field: &'static str, core: String) -> McpError {
    McpError::Query {
        tool,
        message: steered(&core, recovery_for(tool, field)),
    }
}
