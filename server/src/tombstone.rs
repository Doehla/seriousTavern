//! T7: retirement — tombstones over the store's `tombstone` table (§1.8).
//!
//! Retired ids are reported distinctly from missing ones, and retired ids
//! are never reused (§1.2). Deviations from the design sketch (noted for
//! review): [`get`] and [`report`] return `Result` because the underlying
//! store reads can fail (the design left the error type as `_`); the
//! wrapped error is [`TombstoneError`].

use std::fmt;

use crate::ids::{self, DanglingReport, EntityId, IdError, IdIndex};
use crate::store::{Store, StoreError};

/// Tombstone-pass failure: a store read/write failed, or a stored id (or
/// ref) failed id grammar validation.
#[derive(Debug)]
pub enum TombstoneError {
    /// The store layer failed.
    Store(StoreError),
    /// An id failed grammar/domain validation.
    Id(IdError),
}

impl fmt::Display for TombstoneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TombstoneError::Store(e) => write!(f, "store error: {e}"),
            TombstoneError::Id(e) => write!(f, "id error: {e}"),
        }
    }
}

impl std::error::Error for TombstoneError {}

impl From<StoreError> for TombstoneError {
    fn from(e: StoreError) -> Self {
        TombstoneError::Store(e)
    }
}

impl From<IdError> for TombstoneError {
    fn from(e: IdError) -> Self {
        TombstoneError::Id(e)
    }
}

/// Tombstone `id` with `reason`. Idempotent: re-tombstoning replaces the
/// reason (OQ-5).
pub fn add(store: &Store, id: &EntityId, reason: &str) -> Result<(), TombstoneError> {
    store
        .query(
            "INSERT OR REPLACE INTO tombstone (id, reason) VALUES (?, ?)",
            &[
                doltlite::Value::Text(id.as_str().to_string()),
                doltlite::Value::Text(reason.to_string()),
            ],
        )
        .map(|_| ())
        .map_err(TombstoneError::Store)
}

/// The retirement reason for `id`, if tombstoned.
pub fn get(store: &Store, id: &EntityId) -> Result<Option<String>, TombstoneError> {
    let rows = store.query(
        "SELECT reason FROM tombstone WHERE id = ?",
        &[doltlite::Value::Text(id.as_str().to_string())],
    )?;
    match rows.first() {
        Some(row) => Ok(row.get(0).and_then(|v| v.as_str()).map(str::to_string)),
        None => Ok(None),
    }
}

/// The set of tombstoned ids (for reference classification). Ids stored in
/// the table must parse; malformed rows surface as [`TombstoneError::Id`].
pub fn index(store: &Store) -> Result<IdIndex, TombstoneError> {
    let rows = store.query("SELECT id FROM tombstone ORDER BY id", &[])?;
    let mut ids: Vec<EntityId> = Vec::new();
    for row in rows {
        let text = row.get(0).and_then(|v| v.as_str()).ok_or_else(|| {
            TombstoneError::Store(StoreError::Sql("tombstone row missing id".into()))
        })?;
        ids.push(EntityId::parse(text)?);
    }
    Ok(ids::index_ids(ids.iter())?)
}

/// Dangling-reference report: `refs` resolved against `live` plus the
/// store's tombstones (retired ≠ missing, §1.8; tombstone wins over live
/// per ids.rs total/exhaustive rule).
pub fn report(
    store: &Store,
    live: &IdIndex,
    refs: &[&EntityId],
) -> Result<DanglingReport, TombstoneError> {
    let tombstoned = index(store)?;
    Ok(ids::find_dangling(refs.iter().copied(), live, &tombstoned))
}
