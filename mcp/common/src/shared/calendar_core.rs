//! Calendar core read surface (§3.4): the pure core (date types,
//! structure declarations, named errors, formatting surface) is
//! re-exported from the shared crate (task 0015-T0b) —
//! `serious-tavern-shared` is the single source. This shim keeps every
//! `crate::shared::calendar_core::...` path stable (0011
//! self-containedness: mcp still never depends on the server crate).
//! Leftovers below (named entanglement, 0011 read-side split): the
//! crate-local state error + the store-backed state reads, coupled to
//! this crate's ReadOnlyStore/StoreError + doltlite rows. Write paths
//! (declare/advance/rollover) stay server-side; MCP only ever reads.

use super::ids::EntityId;
use crate::store::{ReadOnlyStore, StoreError};

pub use serious_tavern_shared::calendar::{
    CalendarError, CalendarStructure, Date, DeclaredCalendar, EpochDecl, FestivalDecl, MonthDecl,
    StructureFault, Ymd, format_in_fiction, format_player,
};

/// Calendar-state failures reachable on the read surface (the server's
/// full enum covers write paths too; Display strings for these variants
/// are byte-identical).
#[derive(Debug)]
pub enum CalendarStateError {
    /// The store layer failed.
    Store(StoreError),
    /// A stored structure blob does not parse as a calendar declaration.
    CorruptStructure { raw: String },
}

impl std::fmt::Display for CalendarStateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Store(e) => write!(f, "store error: {e}"),
            Self::CorruptStructure { raw } => {
                write!(f, "stored calendar structure does not parse: {raw}")
            }
        }
    }
}

impl std::error::Error for CalendarStateError {}

impl From<StoreError> for CalendarStateError {
    fn from(e: StoreError) -> Self {
        CalendarStateError::Store(e)
    }
}

// --- state reads (§3.4 store-backed state) ------------------------------------

fn text(row: &doltlite::Row, idx: usize, column: &str) -> Result<String, CalendarStateError> {
    row.get(idx)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| CalendarStateError::CorruptStructure {
            raw: format!("missing or non-text column {column}"),
        })
}

/// Parse a stored structure blob; a corrupt cell is a NAMED error (the
/// T6 N3 split: dangling refs are collected by the report and never
/// fatal, but corrupt structure cells surface by name on read).
fn parse_structure(raw: &str) -> Result<CalendarStructure, CalendarStateError> {
    serde_json::from_str(raw).map_err(|e| CalendarStateError::CorruptStructure {
        raw: format!("{e}"),
    })
}

/// Read one declaration; `None` when the id was never declared. The
/// stored blob parses through serde — a corrupt cell is a named error,
/// never a silent default.
pub fn get_declaration(
    store: &ReadOnlyStore,
    id: &EntityId,
) -> Result<Option<CalendarStructure>, CalendarStateError> {
    let rows = store.query(
        "SELECT structure FROM cal_declarations WHERE cal_id = ?",
        &[doltlite::Value::Text(id.as_str().to_string())],
    )?;
    match rows.first() {
        Some(row) => Ok(Some(parse_structure(&text(row, 0, "structure")?)?)),
        None => Ok(None),
    }
}

/// The play-state current day, or `None` before the play state is
/// initialized.
pub fn get_current_day(store: &ReadOnlyStore) -> Result<Option<i64>, CalendarStateError> {
    let rows = store.query("SELECT current_day FROM calendar_state WHERE id = 1", &[])?;
    match rows.first() {
        Some(row) => match row.get(0) {
            Some(v) => Ok(Some(v.as_i64().ok_or_else(|| {
                CalendarStateError::CorruptStructure {
                    raw: "current_day is not an integer".to_string(),
                }
            })?)),
            None => Ok(None),
        },
        None => Ok(None),
    }
}
