//! Stable namespaced entity IDs (§1.2): the [`EntityId`] grammar newtype
//! and its segment validators. Parse-vs-validate split: parse checks
//! grammar only; registration layers on in registry.rs.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::errors::{IdError, MalformedReason};

// --- identity -------------------------------------------------------------

/// Validated `<domain>.<kind>.<slug>` id (§1.2); canonical string newtype.
///
/// Ids are immutable once assigned and stable across campaign
/// materialization (§1.2). Ordering is lexicographic over the raw string,
/// which gives deterministic sorting in reports and error payloads.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EntityId(String);

impl EntityId {
    /// Parse + grammar-validate only; registration-independent (chronicle
    /// and refs may parse ids without a registry; §1.2 validation rules).
    pub fn parse(raw: &str) -> Result<Self, IdError> {
        let segments: Vec<&str> = raw.split('.').collect();
        if segments.len() != 3 {
            return Err(IdError::malformed(raw, MalformedReason::WrongSegmentCount));
        }
        if segments.iter().any(|segment| segment.is_empty()) {
            return Err(IdError::malformed(raw, MalformedReason::EmptySegment));
        }
        if !is_word_segment(segments[0]) {
            return Err(IdError::malformed(raw, MalformedReason::BadDomainSegment));
        }
        if !is_word_segment(segments[1]) {
            return Err(IdError::malformed(raw, MalformedReason::BadKindSegment));
        }
        if !is_slug_segment(segments[2]) {
            return Err(IdError::malformed(raw, MalformedReason::BadSlugSegment));
        }
        Ok(Self(raw.to_string()))
    }

    /// The canonical string form of the id.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The domain segment (re-splits the stored string).
    pub fn domain(&self) -> &str {
        self.segment(0)
    }

    /// The kind segment (re-splits the stored string).
    pub fn kind(&self) -> &str {
        self.segment(1)
    }

    /// The slug segment (re-splits the stored string).
    pub fn slug(&self) -> &str {
        self.segment(2)
    }

    /// Re-splits the stored string; parse guarantees three non-empty
    /// segments, so the index is always in range.
    fn segment(&self, index: usize) -> &str {
        self.0.split('.').nth(index).unwrap_or_default()
    }
}

impl fmt::Display for EntityId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

// --- serde impl (§1.2 ids travel as JSON strings; NIT-1 relocation from
// orgs/types.rs — the type's natural home; T5 is the second consumer) ---

/// `EntityId` serializes as its canonical string form; deserialization
/// re-runs the §1.2 grammar (a malformed stored id refuses loudly via
/// the caller's named error, never silently defaults). The impl lives
/// with the type so every module with typed serde blobs (orgs
/// structure/cohesion blobs, items) gets it for free — additive, no
/// per-module impl needed.
impl Serialize for EntityId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for EntityId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        EntityId::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Mirrors `^[a-z][a-z0-9_]*$` — the domain/kind segment grammar (§1.2).
/// ASCII-only char classes ⇒ uppercase, unicode, whitespace fail by
/// construction; underscore is legal here but not in slugs.
///
/// Crate-internal (like [`is_slug_segment`]): the store's scope layer
/// validates kind names against this grammar (task 0006-T3, §3.3).
pub(crate) fn is_word_segment(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) if first.is_ascii_lowercase() => {
            chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        }
        _ => false,
    }
}

/// Mirrors `^[a-z][a-z0-9]*(-[a-z0-9]+)*$` — the kebab-case slug grammar
/// (§1.2). Hyphen-split with no empty parts (kills leading/trailing/
/// consecutive hyphens); the first part is a word segment minus underscore,
/// later parts are `[a-z0-9]+` and may start with a digit.
pub(crate) fn is_slug_segment(s: &str) -> bool {
    let mut parts = s.split('-');
    let Some(first) = parts.next() else {
        return false;
    };
    if !is_word_segment(first) || first.contains('_') {
        return false;
    }
    parts.all(|part| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    })
}
