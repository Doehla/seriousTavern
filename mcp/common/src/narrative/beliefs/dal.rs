//! The beliefs DAL (§5.3, task 0008-T3): DDL, belief CRUD with the
//! write-time gate chain (grammar first, liveness last — arcs
//! create_arc precedent), the insert-only `belief_evidence` side
//! table (D3: append-only history, [`append_belief_evidence`] is the
//! ONLY writer — no UPDATE/DELETE over the table anywhere in this
//! module), the believed-by query views (D5: resolve over belief
//! RECORDS, never the §4.2 `believed_by` JSON pointer — the JSON is
//! never the resolution source, no sync mechanism by design,
//! tension T3-b), retirement via tombstone (§1.8), and the two-pass
//! load-time dangling report (§1.2). Free functions over `&ReadOnlyStore`
//! (characters/dal.rs style) — this module owns ALL belief SQL; the
//! store layer only calls [`ensure_tables`] for lifecycle convergence.
//!
//! Truth-vs-belief split (§5.3 L908-910): no truth column — `subject`
//! is a REFERENCE (truth lives in the referenced record; belief lives
//! in the holder record), so false belief stays possible and nothing
//! about the world is duplicated into the belief row.

use crate::shared::chronicle::Provenance;
use crate::shared::ids::EntityId;
use crate::shared::visibility::Visibility;
use crate::store::ReadOnlyStore;
use doltlite::{Row, Value};

use super::error::BeliefError;
use super::types::{Belief, BeliefEvidenceLink, BeliefStance, BeliefSubject};

/// Column lists shared by every SELECT (row indices are positional).
const BELIEF_SELECT_COLUMNS: &str = "belief_id, subject, holder, stance, scope_anchor, visibility";
const EVIDENCE_SELECT_COLUMNS: &str = "seq, pass_id, step_seq, provenance";

// --- row helpers (strict parse; corrupt cells refuse loudly) ----------------------

fn text(row: &Row, idx: usize, column: &str) -> Result<String, BeliefError> {
    row.get(idx)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| {
            BeliefError::Store(crate::store::StoreError::Sql(format!(
                "belief row missing `{column}` cell"
            )))
        })
}

fn opt_text(row: &Row, idx: usize, column: &str) -> Result<Option<String>, BeliefError> {
    match row.get(idx) {
        Some(Value::Text(s)) => Ok(Some(s.clone())),
        Some(Value::Null) | None => Ok(None),
        _ => Err(BeliefError::Store(crate::store::StoreError::Sql(format!(
            "belief row column `{column}` must be text or NULL"
        )))),
    }
}

fn int(row: &Row, idx: usize, column: &str) -> Result<i64, BeliefError> {
    row.get(idx).and_then(|v| v.as_i64()).ok_or_else(|| {
        BeliefError::Store(crate::store::StoreError::Sql(format!(
            "belief row column `{column}` is not an integer"
        )))
    })
}

/// Parse one stored `subject` JSON cell: strict JSON → strict
/// kind-tagged anchor. Any failure (not JSON, no/unknown `kind`,
/// missing/wrong-typed keys) refuses as [`BeliefError::BadSubject`]
/// carrying the raw cell (threads `BadObjective` precedent — corrupt
/// cells never decode silently).
fn parse_subject_cell(raw: &str) -> Result<BeliefSubject, BeliefError> {
    let bad = || BeliefError::BadSubject {
        raw: raw.to_string(),
    };
    let value = serde_json::from_str::<serde_json::Value>(raw).map_err(|_| bad())?;
    BeliefSubject::from_json(&value).map_err(|_| bad())
}

/// Parse a stored belief row into its base fields (evidence attached
/// separately by [`with_evidence`]). Every corrupt cell refuses with
/// its NAMED error (the cell's domain error verbatim — threads
/// dangling_report named-refusal precedent).
fn parse_belief_row(row: Row) -> Result<Belief, BeliefError> {
    let id_raw = text(&row, 0, "belief_id")?;
    let id = EntityId::parse(&id_raw).map_err(|_| BeliefError::BadBeliefId { raw: id_raw })?;
    let subject = parse_subject_cell(&text(&row, 1, "subject")?)?;
    let holder_raw = text(&row, 2, "holder")?;
    let holder =
        EntityId::parse(&holder_raw).map_err(|_| BeliefError::BadHolder { raw: holder_raw })?;
    let stance_raw = text(&row, 3, "stance")?;
    let stance = BeliefStance::parse(&stance_raw).ok_or_else(|| BeliefError::BadStance {
        raw: stance_raw.clone(),
    })?;
    let scope_anchor = match opt_text(&row, 4, "scope_anchor")? {
        Some(raw) => Some(
            EntityId::parse(&raw).map_err(|_| BeliefError::BadScopeAnchor { raw: raw.clone() })?,
        ),
        None => None,
    };
    let visibility_raw = text(&row, 5, "visibility")?;
    let visibility =
        Visibility::parse(&visibility_raw).ok_or_else(|| BeliefError::BadVisibility {
            raw: visibility_raw.clone(),
        })?;
    Ok(Belief {
        id,
        subject,
        holder,
        stance,
        scope_anchor,
        visibility,
        evidence: Vec::new(),
    })
}

/// Fetch one belief row (base fields; evidence empty). Absent id =
/// `Ok(None)` (arcs/threads `fetch_raw` precedent).
fn fetch_raw(store: &ReadOnlyStore, id: &EntityId) -> Result<Option<Belief>, BeliefError> {
    let rows = store.query(
        &format!("SELECT {BELIEF_SELECT_COLUMNS} FROM beliefs WHERE belief_id = ?"),
        &[Value::Text(id.as_str().to_string())],
    )?;
    rows.into_iter().next().map(parse_belief_row).transpose()
}

/// Fetch one belief as a FULL record (evidence attached, D5). Absent
/// id = `Ok(None)`.
fn fetch_full(store: &ReadOnlyStore, id: &EntityId) -> Result<Option<Belief>, BeliefError> {
    match fetch_raw(store, id)? {
        Some(mut record) => {
            record.evidence = evidence_for_belief(store, &record.id)?;
            Ok(Some(record))
        }
        None => Ok(None),
    }
}

// --- read surface ----------------------------------------------------------------

/// Fetch one belief by id (FULL record incl. evidence). `audience`
/// `None` = GM view (no filtering); `Some(audience)` hides `gm`-tagged
/// beliefs ([`Visibility::visible_to_audience`]; threads `get_thread`
/// precedent — the layer FILTERS, never deletes). Absent id =
/// `Ok(None)`.
pub fn get_belief(
    store: &ReadOnlyStore,
    id: &EntityId,
    audience: Option<Visibility>,
) -> Result<Option<Belief>, BeliefError> {
    let Some(record) = fetch_full(store, id)? else {
        return Ok(None);
    };
    if audience.is_some_and(|aud| !record.visibility.visible_to_audience(aud)) {
        return Ok(None);
    }
    Ok(Some(record))
}

/// List beliefs ordered by belief_id (deterministic), audience-
/// filtered like [`get_belief`] (threads `list_threads` precedent).
/// Full records incl. evidence (D5: T6 `belief_query` consumes them
/// without a second query path).
pub fn list_beliefs(
    store: &ReadOnlyStore,
    audience: Option<Visibility>,
) -> Result<Vec<Belief>, BeliefError> {
    let rows = store.query(
        &format!("SELECT {BELIEF_SELECT_COLUMNS} FROM beliefs ORDER BY belief_id"),
        &[],
    )?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let mut record = parse_belief_row(row)?;
        if audience.is_some_and(|aud| !record.visibility.visible_to_audience(aud)) {
            continue;
        }
        record.evidence = evidence_for_belief(store, &record.id)?;
        out.push(record);
    }
    Ok(out)
}

/// Read one belief's evidence history in `(seq)` order (D3), with each
/// citation's OWN provenance tag (§1.5). Strict parse: a corrupt
/// provenance cell refuses as [`BeliefError::BadEvidence`] naming the
/// raw token — the read-side firing site for bad provenance (the write
/// API takes a typed [`Provenance`], so bad tokens are unrepresentable
/// at write; risk 5 — asserted via raw SQL seed, T2 QA deviation-4
/// precedent). Missing/non-integer cells refuse as store-level data
/// bugs ([`crate::store::StoreError::Sql`]).
pub fn evidence_for_belief(
    store: &ReadOnlyStore,
    belief_id: &EntityId,
) -> Result<Vec<BeliefEvidenceLink>, BeliefError> {
    let rows = store.query(
        &format!(
            "SELECT {EVIDENCE_SELECT_COLUMNS} FROM belief_evidence \
             WHERE belief_id = ? ORDER BY seq"
        ),
        &[Value::Text(belief_id.as_str().to_string())],
    )?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let seq = int(&row, 0, "seq")?;
        let pass_id = text(&row, 1, "pass_id")?;
        let step_seq = int(&row, 2, "step_seq")?;
        let provenance_raw = text(&row, 3, "provenance")?;
        let provenance =
            Provenance::parse(&provenance_raw).map_err(|_| BeliefError::BadEvidence {
                raw: provenance_raw.clone(),
            })?;
        out.push(BeliefEvidenceLink {
            seq,
            pass_id,
            step_seq,
            provenance,
        });
    }
    Ok(out)
}

// --- believed-by query views (D5: resolve over belief RECORDS) ----------------------

/// "Who/what believes X" (D5; §5.3 L911-913): fetch live belief rows,
/// Rust-filter on parsed `subject` equality (SQL-filter +
/// Rust-payload-filter precedent, threads progress.rs; fetch-then-filter
/// scale precedent threads INFO-2 — brief risk 4). Works for ANY anchor
/// incl. `rel.edge.*` — the §4.2 believed-by set resolved per §5.3 over
/// belief RECORDS, never the §4.2 `believed_by` JSON (D4/T3-b: the JSON
/// is never the resolution source; no sync mechanism by design — sync
/// belongs to the §9 W-tool path). Retired rows are invisible
/// (retirement deletes). Full records incl. evidence, deterministic
/// belief_id order, audience-filtered like [`list_beliefs`].
pub fn beliefs_about_subject(
    store: &ReadOnlyStore,
    subject: &BeliefSubject,
    audience: Option<Visibility>,
) -> Result<Vec<Belief>, BeliefError> {
    let rows = store.query(
        &format!("SELECT {BELIEF_SELECT_COLUMNS} FROM beliefs ORDER BY belief_id"),
        &[],
    )?;
    let mut out = Vec::new();
    for row in rows {
        let mut record = parse_belief_row(row)?;
        if record.subject != *subject {
            continue;
        }
        if audience.is_some_and(|aud| !record.visibility.visible_to_audience(aud)) {
            continue;
        }
        record.evidence = evidence_for_belief(store, &record.id)?;
        out.push(record);
    }
    Ok(out)
}

/// "What does holder H believe" (D5): `WHERE holder = ?`, domain-
/// checked `char`/`org` ([`BeliefError::BadHolder`] otherwise — org-level
/// beliefs first-class, §5.3 L897-899). Full records incl. evidence,
/// deterministic belief_id order, audience-filtered like
/// [`list_beliefs`]. Retired rows invisible (retirement deletes).
pub fn beliefs_held_by_holder(
    store: &ReadOnlyStore,
    holder: &EntityId,
    audience: Option<Visibility>,
) -> Result<Vec<Belief>, BeliefError> {
    if !matches!(holder.domain(), "char" | "org") {
        return Err(BeliefError::BadHolder {
            raw: holder.as_str().to_string(),
        });
    }
    let rows = store.query(
        &format!("SELECT {BELIEF_SELECT_COLUMNS} FROM beliefs WHERE holder = ? ORDER BY belief_id"),
        &[Value::Text(holder.as_str().to_string())],
    )?;
    let mut out = Vec::new();
    for row in rows {
        let mut record = parse_belief_row(row)?;
        if audience.is_some_and(|aud| !record.visibility.visible_to_audience(aud)) {
            continue;
        }
        record.evidence = evidence_for_belief(store, &record.id)?;
        out.push(record);
    }
    Ok(out)
}
