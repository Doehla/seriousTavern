//! Manifest read surface (OQ-2: dotted keys in the store's key-value
//! table) — the read-side duplication of the server campaign's
//! `manifest_get` (0011-T2). Writes stay server-side; MCP only reads.

use std::fmt;

use doltlite::Value;

use crate::store::{ReadOnlyStore, StoreError};

/// Manifest-layer failures reachable on the read surface (Display strings
/// byte-identical to the server's `CampaignError` for the shared paths).
#[derive(Debug)]
pub enum ManifestError {
    /// Stored value exists but is not TEXT (strict read contract).
    Invalid(String),
    /// Store-layer failure (SQL/engine), message preserved.
    Store(StoreError),
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ManifestError::Invalid(m) => write!(f, "invalid input: {m}"),
            ManifestError::Store(e) => write!(f, "store error: {e}"),
        }
    }
}

impl std::error::Error for ManifestError {}

impl From<StoreError> for ManifestError {
    fn from(e: StoreError) -> Self {
        ManifestError::Store(e)
    }
}

/// Read one manifest row; `None` when the key is absent (the server's
/// `manifest_get`, message-identical).
pub fn manifest_get(store: &ReadOnlyStore, key: &str) -> Result<Option<String>, ManifestError> {
    let rows = store.query(
        "SELECT value FROM manifest WHERE key = ?",
        &[Value::Text(key.to_string())],
    )?;
    match rows.first() {
        Some(row) => row
            .get(0)
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .map(Some)
            .ok_or_else(|| ManifestError::Invalid(format!("manifest `{key}` is not text"))),
        None => Ok(None),
    }
}
