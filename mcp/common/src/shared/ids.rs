//! Stable namespaced entity IDs (§1.2): the [`EntityId`] grammar newtype
//! and its named errors — the read-side duplication of the server's
//! `ids::identity` + `ids::errors` grammar surface (0011-T2). Parse-only:
//! registration layers on in the server crate, never here.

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

// --- serde impl (§1.2 ids travel as JSON strings) ---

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
fn is_word_segment(s: &str) -> bool {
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
fn is_slug_segment(s: &str) -> bool {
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

// --- errors (hand-rolled; minimal-deps house rule) -------------------------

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

/// Every way an id can be rejected on the read surface. Display messages
/// are deterministic and byte-identical to the server's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdError {
    /// Grammar failure; `raw` is the rejected string, verbatim.
    Malformed {
        raw: String,
        reason: MalformedReason,
    },
}

impl IdError {
    fn malformed(raw: &str, reason: MalformedReason) -> Self {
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
        }
    }
}

impl std::error::Error for IdError {}
