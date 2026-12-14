//! The beliefs DAL (§5.3, task 0008-T3): DDL, belief CRUD with the
//! write-time gate chain (grammar first, liveness last — arcs
//! create_arc precedent), the insert-only `belief_evidence` side
//! table (D3: append-only history, [`append_belief_evidence`] is the
//! ONLY writer — no UPDATE/DELETE over the table anywhere in this
//! module), the believed-by query views (D5: resolve over belief
//! RECORDS, never the §4.2 `believed_by` JSON pointer — the JSON is
//! never the resolution source, no sync mechanism by design,
//! tension T3-b), retirement via tombstone (§1.8), and the two-pass
//! load-time dangling report (§1.2). Free functions over `&Store`
//! (characters/dal.rs style) — this module owns ALL belief SQL; the
//! store layer only calls [`ensure_tables`] for lifecycle convergence.
//!
//! Truth-vs-belief split (§5.3 L908-910): no truth column — `subject`
//! is a REFERENCE (truth lives in the referenced record; belief lives
//! in the holder record), so false belief stays possible and nothing
//! about the world is duplicated into the belief row.

use crate::chronicle::{Provenance, provenance_to_text};
use crate::ids::{self, EntityId, IdIndex};
use crate::store::Store;
use crate::tombstone;
use crate::visibility::Visibility;
use doltlite::{Row, Value};

use super::error::BeliefError;
use super::types::{Belief, BeliefEvidenceLink, BeliefStance, BeliefSubject};

// --- DDL (additive only; existing tables untouched) --------------------------------

/// Belief tables (task 0008-T3). Idempotent (`IF NOT EXISTS`), re-run
/// on every create/open by [`ensure_tables`] (arcs/dal.rs:32
/// precedent). No evidence column (D3 side table), no derived columns
/// (0008-D3).
pub const BELIEFS_TABLE_DDL: [&str; 1] = ["CREATE TABLE IF NOT EXISTS beliefs (
        belief_id TEXT PRIMARY KEY,
        subject TEXT NOT NULL,
        holder TEXT NOT NULL,
        stance TEXT NOT NULL,
        scope_anchor TEXT,
        visibility TEXT NOT NULL
    )"];

/// The insert-only evidence side table (D3): one row = one chronicle
/// ref `(pass_id, step_seq)` + its OWN provenance tag (§5.3
/// L902-905). Order = `(belief_id, seq)` PK; `seq` from the edges
/// `next_seq` pattern. NO FK (house rule; enforcement = write-time
/// gates + strict parse, not referential integrity). Append-only by
/// construction: this module never issues UPDATE/DELETE against it
/// (grep-level guarantee, asserted by test) — retirement deletes the
/// belief row and leaves evidence rows orphaned (the `edge_evolution`
/// precedent: [`crate::edges::retire_edge`] never touches its child
/// table either).
pub const BELIEF_EVIDENCE_TABLE_DDL: [&str; 1] = ["CREATE TABLE IF NOT EXISTS belief_evidence (
        belief_id TEXT NOT NULL,
        seq INTEGER NOT NULL,
        pass_id TEXT NOT NULL,
        step_seq INTEGER NOT NULL,
        provenance TEXT NOT NULL,
        PRIMARY KEY (belief_id, seq)
    )"];

/// Column lists shared by every SELECT (row indices are positional).
const BELIEF_SELECT_COLUMNS: &str = "belief_id, subject, holder, stance, scope_anchor, visibility";
const EVIDENCE_SELECT_COLUMNS: &str = "seq, pass_id, step_seq, provenance";

/// Create/upgrade the belief tables (idempotent DDL; store/db.rs calls
/// this on every create/open — threads lifecycle precedent).
pub fn ensure_tables(store: &Store) -> Result<(), BeliefError> {
    for stmt in BELIEFS_TABLE_DDL
        .iter()
        .chain(BELIEF_EVIDENCE_TABLE_DDL.iter())
    {
        store.query(stmt, &[])?;
    }
    Ok(())
}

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

/// Strict id parse for the dangling-report live set (threads
/// `parse_id_cell` precedent): corrupt cells refuse as a store-level
/// data bug naming the column.
fn parse_id_cell(raw: &str, column: &str) -> Result<EntityId, BeliefError> {
    EntityId::parse(raw).map_err(|_| {
        BeliefError::Store(crate::store::StoreError::Sql(format!(
            "belief row column `{column}` is not a valid id: `{raw}`"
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
fn fetch_raw(store: &Store, id: &EntityId) -> Result<Option<Belief>, BeliefError> {
    let rows = store.query(
        &format!("SELECT {BELIEF_SELECT_COLUMNS} FROM beliefs WHERE belief_id = ?"),
        &[Value::Text(id.as_str().to_string())],
    )?;
    rows.into_iter().next().map(parse_belief_row).transpose()
}

/// Fetch one belief as a FULL record (evidence attached, D5). Absent
/// id = `Ok(None)`.
fn fetch_full(store: &Store, id: &EntityId) -> Result<Option<Belief>, BeliefError> {
    match fetch_raw(store, id)? {
        Some(mut record) => {
            record.evidence = evidence_for_belief(store, &record.id)?;
            Ok(Some(record))
        }
        None => Ok(None),
    }
}

/// Whether a belief row exists (duplicate guard input; retire unknown-row
/// guard; characters `character_exists` precedent).
fn belief_exists(store: &Store, id: &EntityId) -> Result<bool, BeliefError> {
    let rows = store.query(
        "SELECT belief_id FROM beliefs WHERE belief_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

// --- liveness helpers (per-module private; the edges/threads
// `character_live` pattern — no shared helper) -------------------------------------

/// Whether an `edge.*` subject anchor resolves to a LIVE `edges` row
/// (D1; the §4.2 believed-by set resolved per §5.3).
fn edge_live(store: &Store, id: &EntityId) -> Result<bool, BeliefError> {
    let rows = store.query(
        "SELECT id FROM edges WHERE id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Whether a `char.*` anchor resolves to a LIVE character row (holder
/// gate + subject gate; edges `character_live` precedent).
fn char_live(store: &Store, id: &EntityId) -> Result<bool, BeliefError> {
    let rows = store.query(
        "SELECT id FROM characters WHERE id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Whether an `org.*` anchor resolves to a LIVE org row (holder gate
/// + subject gate; org-level beliefs first-class, §5.3).
fn org_live(store: &Store, id: &EntityId) -> Result<bool, BeliefError> {
    let rows = store.query(
        "SELECT org_id FROM orgs WHERE org_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Whether an `item.*` subject anchor resolves to a LIVE item_catalog
/// row (items/dal.rs:158 precedent).
fn item_live(store: &Store, id: &EntityId) -> Result<bool, BeliefError> {
    let rows = store.query(
        "SELECT catalog_id FROM item_catalog WHERE catalog_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Whether a `rep.*` subject anchor resolves to a LIVE `rep` row (the
/// T4 flip of tension T3-a; per-module private existence copy — orgs
/// `catalog_live` precedent: modules own their ref resolution, the
/// reputation module owns rep CRUD).
fn rep_live(store: &Store, id: &EntityId) -> Result<bool, BeliefError> {
    let rows = store.query(
        "SELECT rep_id FROM rep WHERE rep_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Chronicle record existence by `(pass_id, step_seq)` PK pair (the
/// derived id `{pass_id}#{step_seq}` is not an `EntityId`, so the pair
/// is queried directly — arcs `chronicle_live` precedent).
fn chronicle_live(store: &Store, pass_id: &str, step_seq: i64) -> Result<bool, BeliefError> {
    let rows = store.query(
        "SELECT id FROM chronicle WHERE pass_id = ? AND step_seq = ?",
        &[Value::Text(pass_id.to_string()), Value::Integer(step_seq)],
    )?;
    Ok(!rows.is_empty())
}

// --- validation gates (grammar first, liveness last) ----------------------------

/// Liveness-or-error helper for the id-carrying subject anchors
/// (D1): the named [`BeliefError::UnknownSubject`] refusal.
fn require_live(id: &EntityId, anchor: &EntityId, live: bool) -> Result<(), BeliefError> {
    if live {
        Ok(())
    } else {
        Err(BeliefError::UnknownSubject {
            id: id.as_str().to_string(),
            raw: anchor.as_str().to_string(),
        })
    }
}

/// Gate one subject anchor (D1). Shape is TYPED — [`BeliefSubject`]
/// is the strict-JSON enum — so only LIVENESS runs at the write
/// boundary:
///
/// * `chronicle` — the `(pass_id, step_seq)` PK pair must exist
///   ([`BeliefError::UnknownChronicleSubject`]). The write-time gate
///   IS the enforcement: the derived row id is not an `EntityId`, so
///   the pair is excluded from the dangling report (tension T3-e).
/// * `edge`/`char`/`org`/`item` — the anchor id must resolve to a
///   LIVE row ([`BeliefError::UnknownSubject`]).
/// * `rep` — LIVENESS-GATED since the T4 flip of tension T3-a: the
///   anchor must resolve to a LIVE `rep` row; unknown vs retired are
///   named distinctly ([`BeliefError::UnknownRepSubject`] /
///   [`BeliefError::RetiredRepSubject`] — tombstone beats absence,
///   §1.2), and rep refs PARTICIPATE in the dangling report.
/// * `pred` — GRAMMAR-ONLY at T3: NO liveness gate (the pred table
///   lands T8/T9 — tension T3-f). T8-T9 FLIP: add the gate + dangling
///   participation (threads `ObjectiveCondition::Pred` pattern).
fn gate_subject(store: &Store, id: &EntityId, subject: &BeliefSubject) -> Result<(), BeliefError> {
    match subject {
        BeliefSubject::Chronicle { pass_id, step_seq } => {
            if chronicle_live(store, pass_id, *step_seq)? {
                Ok(())
            } else {
                Err(BeliefError::UnknownChronicleSubject {
                    pass_id: pass_id.clone(),
                    step_seq: *step_seq,
                })
            }
        }
        BeliefSubject::Edge(anchor) => require_live(id, anchor, edge_live(store, anchor)?),
        BeliefSubject::Char(anchor) => require_live(id, anchor, char_live(store, anchor)?),
        BeliefSubject::Org(anchor) => require_live(id, anchor, org_live(store, anchor)?),
        BeliefSubject::Item(anchor) => require_live(id, anchor, item_live(store, anchor)?),
        // T4 flip (tension T3-a): rep refs are liveness-gated vs the
        // `rep` table; unknown vs retired named distinctly (tombstone
        // beats absence — §1.2; the reputation module's own gate
        // split). `pred` stays grammar-only (tension T3-f).
        BeliefSubject::Rep(anchor) => {
            if rep_live(store, anchor)? {
                return Ok(());
            }
            let tombstoned = tombstone::get(store, anchor).map_err(|e| match e {
                crate::tombstone::TombstoneError::Store(e) => BeliefError::Store(e),
                crate::tombstone::TombstoneError::Id(e) => BeliefError::Id(e),
            })?;
            if tombstoned.is_some() {
                Err(BeliefError::RetiredRepSubject {
                    id: id.as_str().to_string(),
                    raw: anchor.as_str().to_string(),
                })
            } else {
                Err(BeliefError::UnknownRepSubject {
                    id: id.as_str().to_string(),
                    raw: anchor.as_str().to_string(),
                })
            }
        }
        BeliefSubject::Pred(_) => Ok(()),
    }
}

/// Gate one holder (D2): `char`/`org` domain grammar first (org-level
/// beliefs first-class — domain check only, no second mechanism), then
/// liveness vs the named domain's table (threads `giver` gate
/// precedent).
fn gate_holder(store: &Store, id: &EntityId, holder: &EntityId) -> Result<(), BeliefError> {
    if !matches!(holder.domain(), "char" | "org") {
        return Err(BeliefError::BadHolder {
            raw: holder.as_str().to_string(),
        });
    }
    let live = if holder.domain() == "char" {
        char_live(store, holder)?
    } else {
        org_live(store, holder)?
    };
    require_live(id, holder, live).map_err(|_| BeliefError::UnknownHolder {
        id: id.as_str().to_string(),
        raw: holder.as_str().to_string(),
    })
}

/// Gate one `scope_anchor` (D2): `scope.*` grammar first, then
/// liveness via [`Store::get_scope_instance`] (edges create_edge
/// precedent — strict on grammar, tolerant on existence).
fn gate_scope(store: &Store, id: &EntityId, scope: &EntityId) -> Result<(), BeliefError> {
    if scope.domain() != "scope" {
        return Err(BeliefError::BadScopeAnchor {
            raw: scope.as_str().to_string(),
        });
    }
    if store.get_scope_instance(scope.as_str())?.is_none() {
        return Err(BeliefError::UnknownScopeAnchor {
            id: id.as_str().to_string(),
            raw: scope.as_str().to_string(),
        });
    }
    Ok(())
}

// --- create surface --------------------------------------------------------------

/// Create one belief (§5.3; ids assigned by the caller — this module
/// validates, never generates). Validation order (deterministic; D6):
/// id domain → duplicate guard → subject liveness (shape is typed —
/// bad shapes unrepresentable at the write boundary) → holder domain +
/// liveness → scope liveness. `stance` is FROZEN at creation (D2:
/// typed parameter; [`update_belief`] never writes the column);
/// evidence starts empty (D3: [`append_belief_evidence`] is the ONLY
/// writer).
pub fn create_belief(
    store: &Store,
    id: &EntityId,
    subject: &BeliefSubject,
    holder: &EntityId,
    stance: BeliefStance,
    scope_anchor: Option<&EntityId>,
    visibility: Visibility,
) -> Result<Belief, BeliefError> {
    if id.domain() != "belief" {
        return Err(BeliefError::BadBeliefId {
            raw: id.as_str().to_string(),
        });
    }
    if belief_exists(store, id)? {
        return Err(BeliefError::DuplicateBelief {
            id: id.as_str().to_string(),
        });
    }
    gate_subject(store, id, subject)?;
    gate_holder(store, id, holder)?;
    if let Some(scope) = scope_anchor {
        gate_scope(store, id, scope)?;
    }
    store.query(
        "INSERT INTO beliefs (belief_id, subject, holder, stance, scope_anchor, visibility) \
         VALUES (?, ?, ?, ?, ?, ?)",
        &[
            Value::Text(id.as_str().to_string()),
            Value::Text(subject.to_json().to_string()),
            Value::Text(holder.as_str().to_string()),
            Value::Text(stance.as_str().to_string()),
            scope_anchor
                .map(|s| Value::Text(s.as_str().to_string()))
                .unwrap_or(Value::Null),
            Value::Text(visibility.as_text().to_string()),
        ],
    )?;
    // A fresh belief has no evidence rows by construction (D3).
    Ok(Belief {
        id: id.clone(),
        subject: subject.clone(),
        holder: holder.clone(),
        stance,
        scope_anchor: scope_anchor.cloned(),
        visibility,
        evidence: Vec::new(),
    })
}

// --- read surface ----------------------------------------------------------------

/// Fetch one belief by id (FULL record incl. evidence). `audience`
/// `None` = GM view (no filtering); `Some(audience)` hides `gm`-tagged
/// beliefs ([`Visibility::visible_to_audience`]; threads `get_thread`
/// precedent — the layer FILTERS, never deletes). Absent id =
/// `Ok(None)`.
pub fn get_belief(
    store: &Store,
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
    store: &Store,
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

// --- update surface -----------------------------------------------------------------

/// Update a belief's mutable fields (§5.3). Patch semantics (threads
/// `update_thread` precedent): `None` leaves a field UNCHANGED; `Some`
/// replaces it; `scope_anchor` uses the `Option<Option<&EntityId>>`
/// encoding — `Some(None)` clears the anchor, `Some(Some(anchor))`
/// replaces it (arcs `update_arc` precedent).
///
/// NO stance parameter and NO evidence parameter: `stance` is FROZEN
/// at creation (D2 — the column+enum ARE the typed seam for future §9
/// mutators), and the update surface physically cannot reach
/// `belief_evidence` (D3 "never edits" enforcement). Every patched
/// field re-runs its FULL write gate (subject/holder/scope liveness);
/// visibility is typed (no parse gate). Unknown id refuses with
/// [`BeliefError::UnknownBelief`].
pub fn update_belief(
    store: &Store,
    id: &EntityId,
    subject: Option<BeliefSubject>,
    holder: Option<&EntityId>,
    scope_anchor: Option<Option<&EntityId>>,
    visibility: Option<Visibility>,
) -> Result<Belief, BeliefError> {
    // Fetch-mutable pattern (threads precedent): absent rows refuse
    // with the named UnknownBelief error.
    if fetch_raw(store, id)?.is_none() {
        return Err(BeliefError::UnknownBelief {
            id: id.as_str().to_string(),
        });
    }
    if let Some(subject) = &subject {
        gate_subject(store, id, subject)?;
    }
    if let Some(holder) = holder {
        gate_holder(store, id, holder)?;
    }
    if let Some(Some(scope)) = scope_anchor {
        gate_scope(store, id, scope)?;
    }
    if let Some(subject) = &subject {
        store.query(
            "UPDATE beliefs SET subject = ? WHERE belief_id = ?",
            &[
                Value::Text(subject.to_json().to_string()),
                Value::Text(id.as_str().to_string()),
            ],
        )?;
    }
    if let Some(holder) = holder {
        store.query(
            "UPDATE beliefs SET holder = ? WHERE belief_id = ?",
            &[
                Value::Text(holder.as_str().to_string()),
                Value::Text(id.as_str().to_string()),
            ],
        )?;
    }
    if let Some(scope_anchor) = scope_anchor {
        // Some(None) clears the anchor to NULL; Some(Some(anchor))
        // sets it (gated above).
        store.query(
            "UPDATE beliefs SET scope_anchor = ? WHERE belief_id = ?",
            &[
                scope_anchor
                    .map(|s| Value::Text(s.as_str().to_string()))
                    .unwrap_or(Value::Null),
                Value::Text(id.as_str().to_string()),
            ],
        )?;
    }
    if let Some(visibility) = visibility {
        store.query(
            "UPDATE beliefs SET visibility = ? WHERE belief_id = ?",
            &[
                Value::Text(visibility.as_text().to_string()),
                Value::Text(id.as_str().to_string()),
            ],
        )?;
    }
    fetch_full(store, id)?.ok_or_else(|| BeliefError::UnknownBelief {
        id: id.as_str().to_string(),
    })
}

// --- retirement ---------------------------------------------------------------------

/// Fixed tombstone reason for belief retirement (see [`retire_belief`]).
const RETIRE_REASON: &str = "belief retired";

/// Retire a belief: hard DELETE + tombstone (arcs `retire_arc` /
/// threads `retire_thread` precedent; retirement semantics: the
/// tombstoned id reports as `retired`, unlike a silent delete which
/// would report `missing`). Unknown id refuses with
/// [`BeliefError::UnknownBelief`] and mints NO tombstone — otherwise a
/// ref to a never-existent id would misclassify Retired instead of
/// Missing (§1.2; retired ≠ missing).
///
/// Evidence rows are NOT deleted: `belief_evidence` is insert-only
/// (D3 grep-level guarantee — no UPDATE/DELETE over it anywhere in
/// this module), so retirement orphans them exactly like
/// [`crate::edges::retire_edge`] orphans `edge_evolution` rows.
pub fn retire_belief(store: &Store, id: &EntityId) -> Result<(), BeliefError> {
    if !belief_exists(store, id)? {
        return Err(BeliefError::UnknownBelief {
            id: id.as_str().to_string(),
        });
    }
    store.query(
        "DELETE FROM beliefs WHERE belief_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    tombstone::add(store, id, RETIRE_REASON).map_err(|e| match e {
        crate::tombstone::TombstoneError::Store(e) => BeliefError::Store(e),
        crate::tombstone::TombstoneError::Id(e) => BeliefError::Id(e),
    })?;
    Ok(())
}

// --- evidence (D3: insert-only side table; append is the ONLY writer) --------------

/// Next append slot within a belief's evidence history (edges
/// `next_seq` precedent: `COALESCE(MAX(seq), 0)` then +1).
fn next_evidence_seq(store: &Store, belief_id: &EntityId) -> Result<i64, BeliefError> {
    let rows = store.query(
        "SELECT COALESCE(MAX(seq), 0) FROM belief_evidence WHERE belief_id = ?",
        &[Value::Text(belief_id.as_str().to_string())],
    )?;
    let row = rows.first().ok_or_else(|| {
        BeliefError::Store(crate::store::StoreError::Sql(
            "belief_evidence MAX(seq) query returned no row".to_string(),
        ))
    })?;
    Ok(int(row, 0, "seq")? + 1)
}

/// Append one evidence citation to a belief's insert-only history
/// (D3; §5.3 L902-905 "new evidence appends records or links, never
/// edits old ones"). THE ONLY WRITER over `belief_evidence`: this
/// module never issues UPDATE/DELETE against the table (grep-level
/// guarantee, asserted by test), and [`update_belief`] takes NO
/// evidence parameter — the update surface physically cannot reach it.
///
/// Gates (D3): unknown belief refuses ([`BeliefError::UnknownBelief`]);
/// the chronicle `(pass_id, step_seq)` pair must be live
/// ([`BeliefError::UnknownChronicleEvidence`]). Provenance is TYPED
/// ([`Provenance`]) — bad tokens are unrepresentable at the write
/// boundary; the read-side firing site is [`evidence_for_belief`]
/// (risk 5). Duplicate citations are ALLOWED (spec silent; tension
/// T3-d): re-appending the same `(pass_id, step_seq)` mints a new
/// `seq` slot, history order stable.
pub fn append_belief_evidence(
    store: &Store,
    belief_id: &EntityId,
    pass_id: &str,
    step_seq: i64,
    provenance: Provenance,
) -> Result<BeliefEvidenceLink, BeliefError> {
    if !belief_exists(store, belief_id)? {
        return Err(BeliefError::UnknownBelief {
            id: belief_id.as_str().to_string(),
        });
    }
    if !chronicle_live(store, pass_id, step_seq)? {
        return Err(BeliefError::UnknownChronicleEvidence {
            pass_id: pass_id.to_string(),
            step_seq,
        });
    }
    let seq = next_evidence_seq(store, belief_id)?;
    store.query(
        "INSERT INTO belief_evidence (belief_id, seq, pass_id, step_seq, provenance) \
         VALUES (?, ?, ?, ?, ?)",
        &[
            Value::Text(belief_id.as_str().to_string()),
            Value::Integer(seq),
            Value::Text(pass_id.to_string()),
            Value::Integer(step_seq),
            Value::Text(provenance_to_text(provenance).to_string()),
        ],
    )?;
    Ok(BeliefEvidenceLink {
        seq,
        pass_id: pass_id.to_string(),
        step_seq,
        provenance,
    })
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
    store: &Store,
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
    store: &Store,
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
    store: &Store,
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

// --- two-pass load-time dangling report (§1.2/§1.8) ---------------------------------

/// Pass-1 live-id set: characters ∪ orgs ∪ edges ∪ item_catalog ∪ rep
/// — the domains belief refs point at (holder `char.*`/`org.*`;
/// subject `edge.*`/`char.*`/`org.*`/`item.*`/`rep.*` — the rep
/// domain joined with the T4 flip of tension T3-a). Corrupt rows
/// refuse loudly; duplicate ids are impossible (PKs) —
/// [`crate::ids::index_ids`] would name one as a data bug.
fn live_ref_ids(store: &Store) -> Result<IdIndex, BeliefError> {
    let mut ids: Vec<EntityId> = Vec::new();
    for row in store.query("SELECT id FROM characters ORDER BY id", &[])? {
        ids.push(parse_id_cell(&text(&row, 0, "id")?, "characters.id")?);
    }
    for row in store.query("SELECT org_id FROM orgs ORDER BY org_id", &[])? {
        ids.push(parse_id_cell(&text(&row, 0, "org_id")?, "orgs.org_id")?);
    }
    for row in store.query("SELECT id FROM edges ORDER BY id", &[])? {
        ids.push(parse_id_cell(&text(&row, 0, "id")?, "edges.id")?);
    }
    for row in store.query(
        "SELECT catalog_id FROM item_catalog ORDER BY catalog_id",
        &[],
    )? {
        ids.push(parse_id_cell(
            &text(&row, 0, "catalog_id")?,
            "item_catalog.catalog_id",
        )?);
    }
    for row in store.query("SELECT rep_id FROM rep ORDER BY rep_id", &[])? {
        ids.push(parse_id_cell(&text(&row, 0, "rep_id")?, "rep.rep_id")?);
    }
    Ok(ids::index_ids(ids.iter())?)
}

/// Pass-1 live set + pass-2 report (threads/edges `dangling_report`
/// precedent): for every belief row, refs = `holder` + subject refs of
/// the LIVE kinds (`edge`/`char`/`org`/`item`/`rep` —
/// [`BeliefSubject::anchored_id`]; `rep` joined with the T4 flip of
/// tension T3-a); resolved against the union live id set and the
/// tombstone index — retired ≠ missing
/// ([`crate::ids::find_dangling`]).
///
/// EXCLUDED (named loudly — tensions T3-e/T3-f, deliberate):
///
/// * subject `chronicle` `(pass_id, step_seq)` pairs — the derived
///   record id `{pass_id}#{step_seq}` is NOT an `EntityId`, and the
///   shared report entry type carries `EntityId`s (tension T3-e).
///   Enforcement lives at WRITE time instead: [`create_belief`]/
///   [`update_belief`] gate every chronicle pair against the `chronicle`
///   PK ([`BeliefError::UnknownChronicleSubject`]), and chronicle is
///   append-only (no retirement), so a stored Missing pair is already
///   impossible.
/// * subject `pred.*` — GRAMMAR-ONLY at T3: no predicate table until
///   T8/T9 (tension T3-f; arcs pred-skip precedent). T8/T9 FLIP
///   likewise. (Rep refs were EXCLUDED at T3 too — tension T3-a — and
///   PARTICIPATE since the T4 flip: liveness-gated at write AND
///   classified here.)
/// * `scope_anchor` — liveness-gated at WRITE via
///   [`Store::get_scope_instance`], and scope instances have no
///   retirement channel, so a stored scope ref is always
///   live-or-refused-at-write (edges reports `scope_ref` only because
///   scope refs are write-UNgated there).
///
/// Non-fatal: data stays readable alongside the report; corrupt cells
/// refuse loudly.
pub fn dangling_report(store: &Store) -> Result<crate::ids::DanglingReport, BeliefError> {
    let live = live_ref_ids(store)?;
    let mut refs: Vec<EntityId> = Vec::new();
    for row in store.query(
        "SELECT holder, subject FROM beliefs ORDER BY belief_id",
        &[],
    )? {
        let holder_raw = text(&row, 0, "holder")?;
        refs.push(
            EntityId::parse(&holder_raw).map_err(|_| BeliefError::BadHolder {
                raw: holder_raw.clone(),
            })?,
        );
        let subject = parse_subject_cell(&text(&row, 1, "subject")?)?;
        // Only the live-kind anchors classify; chronicle/pred are
        // excluded, named above (T3-e/T3-f; rep participates since T4).
        if let Some(anchor) = subject.anchored_id() {
            refs.push(anchor.clone());
        }
    }
    let tombstoned = tombstone::index(store).map_err(|e| match e {
        crate::tombstone::TombstoneError::Store(e) => BeliefError::Store(e),
        crate::tombstone::TombstoneError::Id(e) => BeliefError::Id(e),
    })?;
    Ok(ids::find_dangling(refs.iter(), &live, &tombstoned))
}
