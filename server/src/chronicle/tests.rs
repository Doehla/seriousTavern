//! Unit tests for the chronicle module (split from the former flat file).

use crate::visibility::Visibility;

use super::error::ChronicleError;
use super::provenance::{Provenance, provenance_to_text};

/// NIT-2 pin: the serde lowercase form, the hand-written [`parse`], and
/// the `*_to_text` writers must never drift apart — a future enum
/// variant has to update all three in lockstep or this fails.
#[test]
fn enum_text_forms_agree_across_serde_parse_and_to_text() {
    for (v, text) in [(Visibility::Gm, "gm"), (Visibility::Player, "player")] {
        assert_eq!(
            serde_json::to_string(&v).expect("serialize"),
            format!("\"{text}\""),
            "serde form must be the quoted lowercase text"
        );
        assert_eq!(v.as_text(), text);
        assert_eq!(Visibility::parse(text).expect("parse"), v);
    }
    for (p, text) in [
        (Provenance::Observed, "observed"),
        (Provenance::Simulated, "simulated"),
        (Provenance::Authored, "authored"),
    ] {
        assert_eq!(
            serde_json::to_string(&p).expect("serialize"),
            format!("\"{text}\""),
            "serde form must be the quoted lowercase text"
        );
        assert_eq!(provenance_to_text(p), text);
        assert_eq!(Provenance::parse(text).expect("parse"), p);
    }
    // Shared parse is error-free by design (T5 OQ-1): unknown TEXT is
    // `None`; chronicle's strictness maps it to `InvalidVisibility` on
    // its read paths (OQ-6).
    assert_eq!(Visibility::parse("public"), None);
    assert_eq!(Visibility::parse("unit-test"), None);
    assert!(matches!(
        Provenance::parse("unit-test"),
        Err(ChronicleError::InvalidProvenance { .. })
    ));
    // NIT-1 pin (T5 review): the stored TEXT forms must sort
    // lexicographically in the same order as the derived `Ord` — the
    // chronicle SQL audience filter (`visibility >= ?`) relies on this
    // invariant (see visibility.rs `as_text`).
    let variants = [Visibility::Gm, Visibility::Player];
    for a in variants {
        for b in variants {
            assert_eq!(
                a < b,
                a.as_text() < b.as_text(),
                "TEXT order must mirror enum order"
            );
        }
    }
}
