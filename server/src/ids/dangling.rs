//! Tombstone classification & two-pass resolve (§1.2/§1.8):
//! [`RefStatus`] outcomes, dangling-reference reports, and the
//! apply-time ref gate ([`check_apply_refs`]).

use std::fmt;

use super::errors::IdError;
use super::identity::EntityId;
use super::uniqueness::IdIndex;

// --- tombstone classification & two-pass resolve ---------------------------

/// Anything carrying a stable §1.2 id (T6 campaign entities implement this).
pub trait Identifiable {
    /// The entity's stable id.
    fn id(&self) -> &EntityId;
}

/// Outcome of classifying one reference against the live/tombstoned sets.
/// Declaration order defines sort order for reports (determinism).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RefStatus {
    Resolved,
    Retired,
    Missing,
}

impl fmt::Display for RefStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Resolved => "resolved",
            Self::Retired => "retired",
            Self::Missing => "missing",
        };
        f.write_str(label)
    }
}

/// Pure classification of one reference against live/tombstoned id sets.
/// Total/exhaustive: tombstoned ⇒ Retired (tombstone wins over live —
/// retired ids are never reused per §1.8, so overlap is a data bug, not a
/// silent drop); else live ⇒ Resolved; neither ⇒ Missing.
pub fn classify_ref(id: &EntityId, live: &IdIndex, tombstoned: &IdIndex) -> RefStatus {
    if tombstoned.contains(id) {
        RefStatus::Retired
    } else if live.contains(id) {
        RefStatus::Resolved
    } else {
        RefStatus::Missing
    }
}

/// Load-time report entry (never fatal): one per unresolved id.
/// `status` is Retired or Missing only (§1.2/§1.8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DanglingEntry {
    /// The unresolved referenced id.
    pub id: EntityId,
    /// Whether the id is retired (tombstoned) or missing.
    pub status: RefStatus,
}

/// Pass-2 result: unique unresolved ids, sorted by `(status, id)` for
/// determinism (BTreeSet ordering downstream; repeated runs are byte-equal).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DanglingReport {
    /// Unresolved entries, sorted by `(status, id)`.
    pub entries: Vec<DanglingEntry>,
}

impl DanglingReport {
    /// Whether the report has no unresolved ids.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Deterministic multi-line GM-facing text (ids named, one per line:
    /// `- <id>: <status>`). Empty reports render as the empty string.
    pub fn render(&self) -> String {
        let mut out = String::new();
        for entry in &self.entries {
            out.push_str(&format!("- {}: {}\n", entry.id, entry.status));
        }
        out
    }
}

/// Pass 2: resolve references against pass-1 outputs (load/rebuild time;
/// §1.2 two-pass resolve). Never panics on empty input. Entries cover
/// Retired/Missing only, deduped by id, sorted by `(status, id)` ⇒
/// deterministic report; never fatal, never silent.
pub fn find_dangling<'a>(
    refs: impl IntoIterator<Item = &'a EntityId>,
    live: &IdIndex,
    tombstoned: &IdIndex,
) -> DanglingReport {
    let mut entries: Vec<DanglingEntry> = refs
        .into_iter()
        .map(|id| (classify_ref(id, live, tombstoned), id))
        .filter(|(status, _)| matches!(status, RefStatus::Retired | RefStatus::Missing))
        .map(|(status, id)| DanglingEntry {
            id: id.clone(),
            status,
        })
        .collect();
    entries.sort_by(|a, b| a.status.cmp(&b.status).then_with(|| a.id.cmp(&b.id)));
    entries.dedup_by(|a, b| a.status == b.status && a.id == b.id);
    DanglingReport { entries }
}

/// Apply-time gate: every ref must resolve against live ids, else
/// `Err(IdError::UnresolvedRefs { missing })` naming them (sorted, deduped).
/// Retired ids also reject here — retired ids are never reused (§1.2/§1.8),
/// so anything not in `live` (resolved, retired, or missing) is unresolved.
pub fn check_apply_refs<'a>(
    refs: impl IntoIterator<Item = &'a EntityId>,
    live: &IdIndex,
) -> Result<(), IdError> {
    let mut missing: Vec<EntityId> = refs
        .into_iter()
        .filter(|id| !live.contains(id))
        .cloned()
        .collect();
    missing.sort();
    missing.dedup();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(IdError::UnresolvedRefs { missing })
    }
}
