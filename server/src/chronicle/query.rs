//! Recall queries and history walks (OQ-2: the `(day, scope, type)`
//! index serves recall; history/rebuild walks are served by the PK).

use crate::store::Store;
use doltlite::Value;

use super::error::ChronicleError;
use super::filter::RecordFilter;
use super::record::{ChronicleRecord, SELECT_COLUMNS, row_to_record};

// --- query / history ----------------------------------------------------------------

/// Recall over the indexed `(day, scope, type)` columns (OQ-2): provided
/// filter fields are ANDed; results ordered by `(day, pass_id, step_seq)`;
/// `limit` caps recall size.
pub fn query(
    store: &Store,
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

/// Audit-trail walk in PK order `(pass_id, step_seq)` (append order == PK
/// order under the OQ-1 id derivation). `from_pass` yields "everything
/// after this point" — rows strictly after the given `(pass_id, step_seq)`.
pub fn history(
    store: &Store,
    from_pass: Option<(&str, usize)>,
    limit: Option<usize>,
) -> Result<Vec<ChronicleRecord>, ChronicleError> {
    let (clause, mut params) = match from_pass {
        Some((pass_id, step_seq)) => (
            " WHERE pass_id > ? OR (pass_id = ? AND step_seq > ?)".to_string(),
            vec![
                Value::Text(pass_id.to_string()),
                Value::Text(pass_id.to_string()),
                Value::Integer(step_seq as i64),
            ],
        ),
        None => (String::new(), Vec::new()),
    };
    let mut sql =
        format!("SELECT {SELECT_COLUMNS} FROM chronicle{clause} ORDER BY pass_id, step_seq");
    if let Some(limit) = limit {
        sql.push_str(" LIMIT ?");
        params.push(Value::Integer(limit as i64));
    }
    let rows = store.query(&sql, &params)?;
    rows.iter().map(row_to_record).collect()
}
