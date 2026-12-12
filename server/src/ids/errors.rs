//! Named id errors (§1.2): [`MalformedReason`] grammar failures and the
//! structured [`IdError`] variants. Hand-rolled per the minimal-deps
//! house rule (docs/code_rust.md).

use std::fmt;

use super::identity::EntityId;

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
    pub(super) fn malformed(raw: &str, reason: MalformedReason) -> Self {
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
