//! `characters` MCP — fetch tools for character records (game_system.md
//! §4.1, §8.3 "Characters").
//!
//! Fetch tools (READ/QUERY class only):
//!
//! - `char_query` — character records and field groups (§4.1);
//!   visibility-filtered on GM-only fields/secrets (§1.6).
//!
//! NOT here: `char_state_update`, `char_appearance_update`,
//! `char_motivation_update` — W (propose-write) tools whose
//! `request -> validate -> apply` path runs through the §9 pipeline at
//! the end of the loop, not MCP.
//!
//! Query path: [`query`] dispatches a tool name to a pure store query
//! over the §4.1 character state. Args and results are JSON; errors are
//! named ([`McpError`](crate::McpError)). The catalog
//! ([`fetch_tools`](super::FetchTool)) stays metadata — the transport
//! lists it and dispatches through this module.
//!
//! This module also HOSTS [`query_tracker_read`] for the rules MCP's
//! `tracker_read` delegation: the §8.3 clarification (2026-12-12,
//! user-confirmed) reframes tracker values as §4.1 character state, so
//! the lookup lands with character stat state while the NAME stays in
//! the rules catalog (§3.2 position). `query_tracker_read` is
//! deliberately NOT in [`fetch_tools`] here — the name is pinned once,
//! in `rules::fetch_tools()`.
//!
//! VISIBILITY SEAM (`char_query` audience): characters carry no
//! visibility COLUMN (§4.1); the filterable surface today is
//! `body.secrets` (§1.6 tags), which the DAL filters per audience. The
//! `audience` arg is parsed per the §1.6 grammar and passed through —
//! §5 secrets (ticket 0008) extend the same seam; no speculative
//! filtering beyond what stored data supports.

mod dal;
mod error;
mod types;

pub use dal::{get_character, list_characters};
pub use error::CharacterError;
pub use types::{CharacterRecord, Provenance};

use serde_json::{Value, json};

use crate::McpError;
use crate::rules::{RuleKind, get_entry};
use crate::shared::ids::{ENTITY_ID_PATTERN, EntityId};
use crate::shared::search::{bounded, fragment_matches, opt_name_fragment};
use crate::shared::steer;
use crate::shared::visibility::Visibility;
use crate::store::ReadOnlyStore;

use super::FetchTool;

/// Fetch tools the `characters` MCP exposes.
///
/// Names and purposes mirror the §8.3 catalog.
pub fn fetch_tools() -> Vec<FetchTool> {
    vec![FetchTool {
        name: "char_query",
        summary: "character records and field groups (§4.1); \
                  visibility-filtered on GM-only fields/secrets (§1.6)",
        description: "character records and field groups (§4.1); \
                      visibility-filtered on GM-only fields/secrets \
                      (§1.6) — char_id is a §1.2 id (domain.kind.slug); \
                      omit it to list all characters (the way to discover \
                      ids), or pass one to get a single record. \
                      name_fragment narrows the list by case-insensitive \
                      label substring (bounded).",
        input_schema: json!({
            "type": "object",
            "properties": {
                // §1.2 id grammar (EntityId::parse at runtime —
                // char_query); pattern mirrors it.
                "char_id": { "type": "string", "pattern": ENTITY_ID_PATTERN },
                // §8.2 name-fragment search (0015-T2): optional case-insensitive
                // substring filter (labels for char/org, catalog names for inventory,
                // id slug for narrative); list/search mode only — ignored when an id
                // arg is present. NOT an id param: no pattern (pattern-IFF pin).
                "name_fragment": { "type": "string" },
                "audience": { "type": "string", "enum": ["gm", "player"] },
            },
            // No required args: char_id absent → full ordered list (id
            // discovery); present → get-by-id. Runtime validation stays
            // authoritative.
            "additionalProperties": false,
        }),
    }]
}

// --- dispatch ----------------------------------------------------------------------

/// Query dispatch (§8.3): tool name → pure store query → JSON result.
/// Unknown names are a named error; the W-class tools live in the §9
/// pipeline, never here.
pub fn query(tool: &str, store: &ReadOnlyStore, args: &Value) -> Result<Value, McpError> {
    match tool {
        "char_query" => char_query(store, args),
        other => Err(McpError::UnknownTool {
            name: other.to_string(),
        }),
    }
}

// --- tools ---------------------------------------------------------------------------

/// `char_query`: character records (§4.1) — get-by-id when `char_id` is
/// given, the full ordered list otherwise (mirrors the DAL get/list
/// surface). `audience` is the §1.6 visibility seam (module doc):
/// parsed and passed to the DAL, which filters `body.secrets` per
/// audience. In list mode `name_fragment` narrows the ordered list by
/// case-insensitive label substring (bounded; 0015-T2) — ignored when
/// `char_id` is given. Unknown args keys are ignored
/// (forward-compatible).
fn char_query(store: &ReadOnlyStore, args: &Value) -> Result<Value, McpError> {
    const TOOL: &str = "char_query";
    let query_err = |message: String| McpError::Query {
        tool: TOOL,
        message,
    };
    let audience = opt_visibility(args, "audience", TOOL)?;
    // Present-but-wrong-typed `char_id` is named as such — it must not
    // silently fall through to the list path (schedule_inspect precedent).
    let char_id_arg = match args.get("char_id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_str().ok_or_else(|| McpError::InvalidArgs {
            tool: TOOL,
            message: "'char_id' must be a string".to_string(),
        })?),
    };
    if let Some(raw_id) = char_id_arg {
        let char_id = steer::invalid_id(TOOL, "char_id", raw_id)?;
        return match get_character(store, &char_id, audience)
            .map_err(|e| query_err(e.to_string()))?
        {
            Some(record) => Ok(character_json(&record)),
            None => Err(steer::not_found(
                TOOL,
                "char_id",
                format!("character {raw_id} not found"),
            )),
        };
    }
    let mut records =
        list_characters(store, None, audience).map_err(|e| query_err(e.to_string()))?;
    // 0015-T2 name-fragment search (list mode only; gated — the
    // absent-param path above/below runs byte-identical to today).
    if let Some(frag) = opt_name_fragment(args, TOOL)? {
        records.retain(|r| fragment_matches(&r.label, &frag));
        records = bounded(records);
    }
    Ok(Value::Array(records.iter().map(character_json).collect()))
}

/// `tracker_read` implementation (hosted here, dispatched from the
/// rules MCP — the §8.3 clarification 2026-12-12 reframes tracker
/// values as §4.1 character state). The NAME stays in the rules
/// catalog (§3.2 position); this fn is deliberately NOT in
/// [`fetch_tools`] here.
///
/// Args: `{character_id, tracker_id}` — both required strings; missing,
/// wrong-typed, or malformed ids are named InvalidArgs. The character
/// must exist, and `tracker_id` must be a LIVE `rule.tracker.*` entry
/// in the rule catalog (§3.2; cross-domain live-id resolution
/// precedent — the characters dangling-report stats keys). A character
/// whose stats lack that key is a named Query error (fail-loud house
/// style, never a silent null). Result: character id, tracker id, stat
/// value, plus the character's label/kind for convenience.
pub fn query_tracker_read(store: &ReadOnlyStore, args: &Value) -> Result<Value, McpError> {
    const TOOL: &str = "tracker_read";
    let query_err = |message: String| McpError::Query {
        tool: TOOL,
        message,
    };
    let required_id = |field: &'static str| -> Result<EntityId, McpError> {
        let raw =
            args.get(field)
                .and_then(|v| v.as_str())
                .ok_or_else(|| McpError::InvalidArgs {
                    tool: TOOL,
                    message: format!("missing or non-string '{field}'"),
                })?;
        steer::invalid_id(TOOL, field, raw)
    };
    let character_id = required_id("character_id")?;
    let tracker_id = required_id("tracker_id")?;
    let record = get_character(store, &character_id, None)
        .map_err(|e| query_err(e.to_string()))?
        .ok_or_else(|| {
            steer::not_found(
                TOOL,
                "character_id",
                format!("character {} not found", character_id.as_str()),
            )
        })?;
    // Live-catalog check (§3.2): the tracker id must resolve to a LIVE
    // rule_entries row of kind `tracker` (the characters dangling
    // report resolves stat keys against the same live set).
    let entry = get_entry(store, &tracker_id)
        .map_err(|e| query_err(e.to_string()))?
        .ok_or_else(|| {
            steer::not_found(
                TOOL,
                "tracker_id",
                format!(
                    "tracker {} not a live rule.tracker.* entry in the rule catalog (§3.2)",
                    tracker_id.as_str()
                ),
            )
        })?;
    if entry.kind != RuleKind::Tracker {
        return Err(query_err(format!(
            "tracker {} is not a rule.tracker.* entry in the rule catalog (§3.2)",
            tracker_id.as_str()
        )));
    }
    // Fail-loud: a missing stat key is a named error, never null.
    let value = record
        .stats
        .get(tracker_id.as_str())
        .ok_or_else(|| {
            query_err(format!(
                "character {} has no value for tracker {}",
                character_id.as_str(),
                tracker_id.as_str()
            ))
        })?
        .clone();
    Ok(json!({
        "character_id": character_id.as_str(),
        "tracker_id": tracker_id.as_str(),
        "value": value,
        "label": record.label,
        "kind": record.kind,
    }))
}

// --- arg parsing ---------------------------------------------------------------------

/// Audience ceiling (§1.6 visibility grammar): `gm` or `player`;
/// garbage is a named InvalidArgs (calendar precedent).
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

// --- JSON shapes -------------------------------------------------------------------------

/// One character record as JSON (§4.1 fields; ids as stable-id text,
/// blobs pass through as stored).
fn character_json(record: &CharacterRecord) -> Value {
    json!({
        "id": record.id.as_str(),
        "label": record.label,
        "kind": record.kind,
        "provenance": record.provenance.as_str(),
        "archetype_ref": record.archetype_ref.as_ref().map(|r| r.as_str().to_string()),
        "body": record.body,
        "location": record.location.as_ref().map(|l| l.as_str().to_string()),
        "health": record.health,
        "status_flags": record.status_flags,
        "stats": record.stats,
        "avatar_ref": record.avatar_ref,
        "portrait_ref": record.portrait_ref,
        "voice_refs": record.voice_refs,
    })
}
