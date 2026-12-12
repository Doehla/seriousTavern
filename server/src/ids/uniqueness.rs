//! Id uniqueness (§1.2): the [`IdIndex`] assigned-id set and batch
//! [`index_ids`] construction.

use std::collections::BTreeSet;

use super::errors::IdError;
use super::identity::EntityId;

// --- uniqueness -------------------------------------------------------------

/// Set of assigned ids; immutable, insert is clone-on-write (Phase-1
/// volumes — O(n) per insert is fine at baseline entity-set sizes).
/// BTreeSet gives deterministic iteration for reports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdIndex(BTreeSet<EntityId>);

impl IdIndex {
    /// Clone-on-write insert; `Err(IdError::DuplicateId)` on collision —
    /// pure, no mutation at call sites (§1.2: the triple is unique per
    /// campaign store).
    pub fn insert(&self, id: &EntityId) -> Result<Self, IdError> {
        if self.0.contains(id) {
            return Err(IdError::DuplicateId { id: id.clone() });
        }
        let mut next = self.clone();
        next.0.insert(id.clone());
        Ok(next)
    }

    /// Whether the id is in the set.
    pub fn contains(&self, id: &EntityId) -> bool {
        self.0.contains(id)
    }

    /// Number of assigned ids.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the set is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Pure batch build; first duplicate (input order) aborts.
pub fn index_ids<'a>(ids: impl IntoIterator<Item = &'a EntityId>) -> Result<IdIndex, IdError> {
    let mut index = IdIndex::default();
    for id in ids {
        index = index.insert(id)?;
    }
    Ok(index)
}
