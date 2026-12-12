//! Manifest (OQ-2: dotted keys in the store's key-value table):
//! [`manifest_get`] is the read surface; `set_manifest` the write.

use super::errors::CampaignError;
use crate::store::Store;

// --- manifest (OQ-2: dotted keys in the store's key-value table) ---------------

/// Read one manifest row; `None` when the key is absent.
pub fn manifest_get(store: &Store, key: &str) -> Result<Option<String>, CampaignError> {
    let rows = store
        .query(
            "SELECT value FROM manifest WHERE key = ?",
            &[doltlite::Value::Text(key.to_string())],
        )
        .map_err(CampaignError::Store)?;
    match rows.first() {
        Some(row) => row
            .get(0)
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .map(Some)
            .ok_or_else(|| CampaignError::Invalid(format!("manifest `{key}` is not text"))),
        None => Ok(None),
    }
}

pub(super) fn set_manifest(store: &Store, key: &str, value: &str) -> Result<(), CampaignError> {
    store
        .query(
            "INSERT OR REPLACE INTO manifest (key, value) VALUES (?, ?)",
            &[
                doltlite::Value::Text(key.to_string()),
                doltlite::Value::Text(value.to_string()),
            ],
        )
        .map_err(CampaignError::Store)?;
    Ok(())
}
