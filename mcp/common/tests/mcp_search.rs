//! 0015-T2 helper unit tests (§6.3): the `shared::search` helpers are
//! pure functions — no store, no clock, no network. Every assertion
//! maps 1:1 to the design's helper contract: case-insensitive
//! substring matching with LITERAL wildcards, the bounded 50-row cap
//! in pk order, and the opt-string arg convention (absent/null →
//! None; string → Some; anything else → named InvalidArgs).

use serde_json::{Value, json};

use mcp_common::McpError;
use mcp_common::shared::search::*;

// --- fragment_matches ------------------------------------------------------------------

#[test]
fn fragment_matches_is_case_insensitive_substring() {
    // NOTE (0015-T2 deviation): design §6.3's example needle was
    // "lova"/"LOVA", but "lova" is NOT a substring of "lovelace"
    // (lov-e) — the §4.1 verbatim `contains` impl returns false.
    // Corrected to a real substring ("love"), preserving the
    // design's claimed true/true/false pattern.
    assert!(fragment_matches("Ada Lovelace", "love"));
    assert!(fragment_matches("Ada Lovelace", "LOVE"));
    assert!(!fragment_matches("Ada Lovelace", "zzz"));
    assert!(
        !fragment_matches("Ada Lovelace", "lova"),
        "lov-e, not lov-a"
    );
}

#[test]
fn fragment_matches_treats_wildcards_literally() {
    // Rust-side matching: `%`/`_` are ordinary characters, never LIKE
    // wildcards (design §4.4).
    assert!(fragment_matches("100% Guard", "100%"));
    assert!(!fragment_matches("100% Guard", "100x"));
}

#[test]
fn empty_fragment_matches_any_haystack() {
    // Deliberate no-special-case (§9 risk 3): the empty needle is a
    // substring of everything.
    assert!(fragment_matches("anything", ""));
    assert!(fragment_matches("", ""));
}

// --- bounded ---------------------------------------------------------------------------

#[test]
fn bounded_keeps_first_fifty_in_order() {
    let rows: Vec<usize> = (0..60).collect();
    let out = bounded(rows);
    assert_eq!(out.len(), NAME_FRAGMENT_RESULT_LIMIT);
    assert_eq!(out, (0..NAME_FRAGMENT_RESULT_LIMIT).collect::<Vec<_>>());
}

#[test]
fn bounded_passes_short_input_through_unchanged() {
    let rows: Vec<usize> = (0..49).collect();
    let out = bounded(rows);
    assert_eq!(out, (0..49).collect::<Vec<_>>());
}

// --- opt_name_fragment -------------------------------------------------------------------

#[test]
fn opt_name_fragment_absent_or_null_is_none() {
    assert_eq!(opt_name_fragment(&json!({}), "t").expect("absent"), None);
    assert_eq!(
        opt_name_fragment(&json!({ "name_fragment": Value::Null }), "t").expect("null"),
        None
    );
}

#[test]
fn opt_name_fragment_string_is_some() {
    assert_eq!(
        opt_name_fragment(&json!({ "name_fragment": "lova" }), "t").expect("string"),
        Some("lova".to_string())
    );
}

#[test]
fn opt_name_fragment_wrong_type_is_named_invalid_args() {
    let err = opt_name_fragment(&json!({ "name_fragment": 42 }), "t")
        .expect_err("number must be refused");
    assert!(
        matches!(&err, McpError::InvalidArgs { tool, message }
            if *tool == "t" && message == "'name_fragment' must be a string"),
        "expected named InvalidArgs, got {err:?}"
    );
}
