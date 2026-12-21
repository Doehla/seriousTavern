//! Shared MCP tool-arg helpers (task 0016-T6): the read-side arg-parsing
//! trio that fetch modules used to duplicate per-module. Error text is
//! byte-identical to the removed copies (pinned by the mcp arg/e2e
//! tests): `'{field}' must be a string` (opt_str, and the wrong-type
//! branch of opt_visibility), `'{field}': unknown visibility '{raw}'
//! (expected gm or player)` (opt_visibility), and the steered id
//! refusal from [`crate::shared::steer::invalid_id`] (parse_id).
//!
//! Scope note: only the TOOL-ARG helpers live here. DAL-side id parsing
//! (`parse_id` in `*/dal.rs`, domain-typed errors) and module-local arg
//! helpers (e.g. `require_i64`, `opt_limit`, `opt_current_day`) stay
//! where they are.

use serde_json::Value;

use crate::McpError;
use crate::shared::ids::EntityId;
use crate::shared::steer;
use crate::shared::visibility::Visibility;

/// Optional string arg: absent/null → `None`; string → clone; anything
/// else is a named InvalidArgs (calendar precedent).
pub fn opt_str(args: &Value, field: &str, tool: &'static str) -> Result<Option<String>, McpError> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        _ => Err(McpError::InvalidArgs {
            tool,
            message: format!("'{field}' must be a string"),
        }),
    }
}

/// Parse a stable id arg; malformed ids are named InvalidArgs carrying
/// the §8.2 recovery action (0015-T3 steer single-source).
pub fn parse_id(tool: &'static str, field: &'static str, raw: &str) -> Result<EntityId, McpError> {
    steer::invalid_id(tool, field, raw)
}

/// Audience ceiling (§1.6 visibility grammar): `gm` or `player`;
/// garbage is a named InvalidArgs. Absent/null → `None` → unfiltered
/// GM view (D3).
pub fn opt_visibility(
    args: &Value,
    field: &str,
    tool: &'static str,
) -> Result<Option<Visibility>, McpError> {
    match opt_str(args, field, tool)? {
        None => Ok(None),
        Some(raw) => Visibility::parse(&raw)
            .ok_or_else(|| McpError::InvalidArgs {
                tool,
                message: format!("'{field}': unknown visibility '{raw}' (expected gm or player)"),
            })
            .map(Some),
    }
}
