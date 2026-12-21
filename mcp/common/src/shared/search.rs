//! §8.2 name-fragment search helpers (task 0015-T2).
//!
//! Single source for the discovery-search contract: bounded result
//! count + case-insensitive substring matching over human-readable
//! name/label fields (char/org/inventory) or the id slug segment
//! (narrative — no name column exists; DDL deferred, see design
//! doc §3). Matching is Rust-side, NOT SQL LIKE: `%`/`_` are literal
//! (no wildcard escaping), case folding is Unicode-aware (SQLite LIKE
//! is ASCII-only), and every list DAL already orders by pk — filter
//! preserves order, `bounded` takes the first N: deterministic.

use serde_json::Value;

use crate::McpError;

/// Bounded result count for name-fragment search (§8.2: "bounded
/// result count"). Truncation is silent: first N matches in pk order.
pub const NAME_FRAGMENT_RESULT_LIMIT: usize = 50;

/// Read the optional `name_fragment` arg: absent/null → None; string →
/// Some; anything else is a named InvalidArgs (opt_str convention,
/// "calendar precedent"). Callers consult it ONLY in the mode where it
/// applies (§2/§3) so absent-param paths never even parse it.
pub fn opt_name_fragment(args: &Value, tool: &'static str) -> Result<Option<String>, McpError> {
    match args.get("name_fragment") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => Ok(Some(raw.clone())),
        _ => Err(McpError::InvalidArgs {
            tool,
            message: "'name_fragment' must be a string".to_string(),
        }),
    }
}

/// Case-insensitive substring test (Unicode-aware; wildcards literal).
pub fn fragment_matches(haystack: &str, needle: &str) -> bool {
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

/// Keep the first [`NAME_FRAGMENT_RESULT_LIMIT`] rows. Input MUST be
/// already deterministically ordered (every list DAL orders by pk);
/// order-preserving take = deterministic bounded result.
pub fn bounded<T>(rows: Vec<T>) -> Vec<T> {
    rows.into_iter().take(NAME_FRAGMENT_RESULT_LIMIT).collect()
}
