//! [`RecordFilter`]: the query filter surface for chronicle recall (OQ-2).

use crate::visibility::Visibility;
use doltlite::Value;

// --- filters ----------------------------------------------------------------------

/// Recall filter for [`query`]: every field optional; provided fields are
/// ANDed into the WHERE clause over the indexed `(day, scope, type)` columns
/// (OQ-2). Empty filter = whole table (in recall order).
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
    pub(super) fn where_clause(&self) -> (String, Vec<Value>) {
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
