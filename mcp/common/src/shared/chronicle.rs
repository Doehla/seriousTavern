//! The §1.5 chronicle read surface — the read-side duplication of the
//! server's chronicle module (0011-T2): record type, recall filter,
//! strict provenance, and the indexed `query()` recall. Write paths
//! (append/effects/rebuild) stay server-side; MCP only ever reads.

use std::fmt;

use doltlite::Value;
use serde::{Deserialize, Serialize};

use super::visibility::Visibility;
use crate::store::StoreError;

// --- provenance (§1.5, OQ-6: strict typed enums with serde) ---------------

/// Event provenance (§1.5): where a record came from.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provenance {
    /// Directly observed in play.
    Observed,
    /// Produced by simulation.
    Simulated,
    /// Written by an author.
    Authored,
}

impl Provenance {
    /// Parse the stored TEXT form; unknown strings are a
    /// [`ChronicleError`].
    pub fn parse(raw: &str) -> Result<Provenance, ChronicleError> {
        // The stored TEXT is the bare lowercase form (see
        // `provenance_to_text`) — not JSON-quoted.
        match raw {
            "observed" => Ok(Provenance::Observed),
            "simulated" => Ok(Provenance::Simulated),
            "authored" => Ok(Provenance::Authored),
            _ => Err(ChronicleError::InvalidProvenance {
                value: raw.to_string(),
            }),
        }
    }
}

/// TEXT form of a [`Provenance`] (matches the serde lowercase rename).
pub fn provenance_to_text(p: Provenance) -> &'static str {
    match p {
        Provenance::Observed => "observed",
        Provenance::Simulated => "simulated",
        Provenance::Authored => "authored",
    }
}

// --- errors ----------------------------------------------------------------

/// Chronicle-layer failures reachable on the read surface (the server's
/// full enum covers write paths too; Display strings are byte-identical).
#[derive(Debug)]
pub enum ChronicleError {
    /// `visibility` TEXT is not a known [`Visibility`] (OQ-6 strictness).
    InvalidVisibility { value: String },
    /// `provenance` TEXT is not a known [`Provenance`] (OQ-6 strictness).
    InvalidProvenance { value: String },
    /// Store-layer failure (SQL/engine), message preserved.
    Store(StoreError),
}

impl fmt::Display for ChronicleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ChronicleError::InvalidVisibility { value } => {
                write!(f, "unknown visibility `{value}`")
            }
            ChronicleError::InvalidProvenance { value } => {
                write!(f, "unknown provenance `{value}`")
            }
            ChronicleError::Store(e) => write!(f, "store error: {e}"),
        }
    }
}

impl std::error::Error for ChronicleError {}

impl From<StoreError> for ChronicleError {
    fn from(e: StoreError) -> Self {
        ChronicleError::Store(e)
    }
}

// --- record ----------------------------------------------------------------

/// One chronicle record (§1.5), read-side shape: the row mapper below
/// depends on the column order of [`SELECT_COLUMNS`].
#[derive(Clone, PartialEq, Debug)]
pub struct ChronicleRecord {
    /// Caller-supplied pass identity (§9.1).
    pub pass_id: String,
    /// 0-based step index within the pass.
    pub step_seq: usize,
    /// In-game day from the caller's simulation calendar (OQ-7).
    pub day: i64,
    /// §1.2 scope grammar segment.
    pub scope: String,
    /// Event kind; open, extensible by registration (relaxed rtype
    /// grammar).
    pub rtype: String,
    /// The change itself; one serialized JSON TEXT value (§2.2).
    pub payload: serde_json::Value,
    /// Who may see it (§1.6).
    pub visibility: Visibility,
    /// Where it came from (§1.5).
    pub provenance: Provenance,
}

/// SELECT column order for every chronicle read (fixed; the row mapper
/// depends on it).
const SELECT_COLUMNS: &str =
    "id, pass_id, step_seq, day, scope, type, payload, visibility, provenance";

/// Map one SELECT row (in [`SELECT_COLUMNS`] order) back into a record.
/// Unknown visibility/provenance TEXT is a strict error (OQ-6); the
/// payload TEXT must parse as JSON.
fn row_to_record(row: &doltlite::Row) -> Result<ChronicleRecord, ChronicleError> {
    let text = |idx: usize| -> Result<String, ChronicleError> {
        row.get(idx)
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| {
                ChronicleError::Store(StoreError::Sql(format!(
                    "chronicle row: expected text column #{idx}"
                )))
            })
    };
    let int = |idx: usize| -> Result<i64, ChronicleError> {
        row.get(idx).and_then(|v| v.as_i64()).ok_or_else(|| {
            ChronicleError::Store(StoreError::Sql(format!(
                "chronicle row: expected integer column #{idx}"
            )))
        })
    };
    let pass_id = text(1)?;
    let step_seq = usize::try_from(int(2)?)
        .map_err(|_| ChronicleError::Store(StoreError::Sql("negative step_seq".to_string())))?;
    let payload_text = text(6)?;
    let payload: serde_json::Value = serde_json::from_str(&payload_text)
        .map_err(|e| ChronicleError::Store(StoreError::Sql(format!("payload is not JSON: {e}"))))?;
    // OQ-6 strictness: unknown visibility TEXT is a hard error here (the
    // shared parse is Option-only; chronicle owns the strictness).
    let visibility_text = text(7)?;
    let visibility =
        Visibility::parse(&visibility_text).ok_or(ChronicleError::InvalidVisibility {
            value: visibility_text,
        })?;
    Ok(ChronicleRecord {
        pass_id,
        step_seq,
        day: int(3)?,
        scope: text(4)?,
        rtype: text(5)?,
        payload,
        visibility,
        provenance: Provenance::parse(&text(8)?)?,
    })
}

// --- filters ----------------------------------------------------------------

/// Recall filter: every field optional; provided fields are ANDed into
/// the WHERE clause over the indexed `(day, scope, type)` columns (OQ-2).
/// Empty filter = whole table (in recall order).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct RecordFilter {
    /// Exact day match.
    pub day: Option<i64>,
    /// Inclusive day range (`day >= from AND day <= to`); pairs with
    /// cross-day history queries (§3.5) — `query()` otherwise recalls
    /// exact days.
    pub day_range: Option<(i64, i64)>,
    /// Exact scope match (§1.2 segment).
    pub scope: Option<String>,
    /// Exact event-type match (open vocabulary, §1.5).
    pub rtype: Option<String>,
    /// Audience ceiling (T5 OQ-2): a record is returned iff its tag is
    /// visible to this audience (`Visibility::visible_to_audience` —
    /// `record.visibility >= audience` under the `Gm < Player` order).
    /// Player audience sees player-facing records only; GM sees all;
    /// `None` = no visibility filtering (whole table, pre-T5 behavior).
    pub visibility: Option<Visibility>,
}

impl RecordFilter {
    /// Build the parameterized WHERE clause + bound params for the filter.
    /// Column names are literals (no interpolation); values bind safely.
    fn where_clause(&self) -> (String, Vec<Value>) {
        let mut conds = Vec::new();
        let mut params = Vec::new();
        if let Some(day) = self.day {
            conds.push("day = ?".to_string());
            params.push(Value::Integer(day));
        }
        if let Some((from, to)) = self.day_range {
            conds.push("(day >= ? AND day <= ?)".to_string());
            params.push(Value::Integer(from));
            params.push(Value::Integer(to));
        }
        if let Some(scope) = &self.scope {
            conds.push("scope = ?".to_string());
            params.push(Value::Text(scope.clone()));
        }
        if let Some(rtype) = &self.rtype {
            conds.push("type = ?".to_string());
            params.push(Value::Text(rtype.clone()));
        }
        if let Some(audience) = self.visibility {
            // Audience ceiling: return records at least as public as the
            // audience. `visibility >= ?` mirrors the Rust-side predicate
            // (`Visibility::visible_to_audience`) exactly.
            conds.push("visibility >= ?".to_string());
            params.push(Value::Text(audience.as_text().to_string()));
        }
        let clause = if conds.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", conds.join(" AND "))
        };
        (clause, params)
    }
}

// --- query --------------------------------------------------------------------

/// Recall over the indexed `(day, scope, type)` columns (OQ-2): provided
/// filter fields are ANDed; results ordered by `(day, pass_id, step_seq)`;
/// `limit` caps recall size.
pub fn query(
    store: &crate::store::ReadOnlyStore,
    filter: &RecordFilter,
    limit: Option<usize>,
) -> Result<Vec<ChronicleRecord>, ChronicleError> {
    let (clause, mut params) = filter.where_clause();
    let mut sql =
        format!("SELECT {SELECT_COLUMNS} FROM chronicle{clause} ORDER BY day, pass_id, step_seq");
    if let Some(limit) = limit {
        sql.push_str(" LIMIT ?");
        params.push(Value::Integer(limit as i64));
    }
    let rows = store.query(&sql, &params)?;
    rows.iter().map(row_to_record).collect()
}

// The record's derived id ({pass_id}#{step_seq}, OQ-1) is append-side
// only; the read surface keys rows by the indexed columns above.
