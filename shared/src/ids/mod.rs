//! The §1.2 id grammar: the [`EntityId`] grammar newtype, its named errors
//! ([`IdError`], [`MalformedReason`]), the segment validators, and the
//! canonical JSON-Schema id pattern constants — single-sourced here for the
//! server crate and the MCP crates (task 0015-T0). Parse-vs-validate split:
//! parse checks grammar only; registration layers on in the server's ids
//! module. Hand-rolled per the minimal-deps house rule (docs/code_rust.md).

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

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
pub fn is_word_segment(s: &str) -> bool {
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
pub fn is_slug_segment(s: &str) -> bool {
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

// --- canonical JSON-Schema pattern constants (task 0015-T1) ---------------
// Written for JSON Schema `pattern` (ECMA-262): anchored, so a pattern
// match = full-string match. Embedded into schemas via serde_json (which
// re-escapes the backslashes); never hand-concatenated into JSON text.
// Pinned against the validators by the tests below — if one changes, both
// must change in the same commit.

/// §1.2 word-segment grammar (id `domain` + `kind` segments, content-file
/// `kind`/`parent_kind`, manifest game slugs): mirrors `is_word_segment`.
pub const WORD_SEGMENT_PATTERN: &str = "^[a-z][a-z0-9_]*$";

/// §1.2 kebab-case slug grammar (id `slug` segment): mirrors
/// `is_slug_segment`.
pub const SLUG_SEGMENT_PATTERN: &str = "^[a-z][a-z0-9]*(-[a-z0-9]+)*$";

/// §1.2 full entity id `<domain>.<kind>.<slug>`: the composition of the
/// two segment grammars above; mirrors `EntityId::parse` grammar rules.
pub const ENTITY_ID_PATTERN: &str =
    "^[a-z][a-z0-9_]*\\.[a-z][a-z0-9_]*\\.[a-z][a-z0-9]*(-[a-z0-9]+)*$";

// --- errors (hand-rolled; minimal-deps house rule, docs/code_rust.md) -----

/// Why a raw id string failed grammar validation (§1.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MalformedReason {
    WrongSegmentCount,
    EmptySegment,
    BadDomainSegment,
    BadKindSegment,
    BadSlugSegment,
}

impl fmt::Display for MalformedReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::WrongSegmentCount => "expected exactly 3 dot-separated segments",
            Self::EmptySegment => "segment is empty",
            Self::BadDomainSegment => "invalid domain segment",
            Self::BadKindSegment => "invalid kind segment",
            Self::BadSlugSegment => "invalid slug segment",
        };
        f.write_str(message)
    }
}

impl std::error::Error for MalformedReason {}

/// Every way an id can be rejected or fail to resolve. Structured variants
/// let callers (and tests) assert on `reason`/named ids without string
/// matching; Display messages are deterministic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdError {
    /// Grammar failure; `raw` is the rejected string, verbatim.
    Malformed {
        raw: String,
        reason: MalformedReason,
    },
    /// The id's domain segment is not registered (§1.2 domains).
    UnregisteredDomain { domain: String },
    /// An id was assigned twice; the triple is unique per campaign store.
    DuplicateId { id: EntityId },
    /// Apply-time: refs that do not resolve against live ids, sorted and
    /// deduped (§1.2 dangling-ID policy; retired ids reject here too).
    UnresolvedRefs { missing: Vec<EntityId> },
}

impl IdError {
    pub fn malformed(raw: &str, reason: MalformedReason) -> Self {
        Self::Malformed {
            raw: raw.to_string(),
            reason,
        }
    }
}

impl fmt::Display for IdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed { raw, reason } => write!(f, "invalid id {raw:?}: {reason}"),
            Self::UnregisteredDomain { domain } => write!(f, "unregistered domain {domain:?}"),
            Self::DuplicateId { id } => write!(f, "duplicate id {id}"),
            Self::UnresolvedRefs { missing } => {
                let names: Vec<String> = missing.iter().map(ToString::to_string).collect();
                write!(f, "unresolved references: {}", names.join(", "))
            }
        }
    }
}

impl std::error::Error for IdError {}

#[cfg(test)]
mod tests;
