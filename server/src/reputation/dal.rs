//! The reputation DAL (§5.4, task 0008-T4): DDL, rep CRUD with the
//! write-time gate chain (grammar first, liveness last — beliefs/dal.rs
//! precedent), pair uniqueness (D1: one LIVE record per holder+faction,
//! write-time enforced — house rule: no FK/DB constraint, tension T4-d),
//! retirement via tombstone (§1.8), the derived standing projection
//! (D3/D4: `rep.standing` chronicle deltas summed honestly — NO
//! rep_delta table, NO standing column; threads/progress.rs pattern:
//! whole-view refusal on corrupt payload, unclamped sums, no date
//! param), and the two-pass load-time dangling report (§1.2). Free
//! functions over `&Store` (beliefs/dal.rs style) — this module owns
//! ALL rep SQL; the store layer only calls [`ensure_tables`] for
//! lifecycle convergence.
//!
//! Standing is DERIVED, never stored (0008-D3; §5.4 L945-947 "no
//! hidden counter the log cannot explain"): the schema honors the rule
//! by having no standing/score/value column (the DDL-const test proves
//! it); [`standing_of`] sums the delta history from the chronicle.

use crate::chronicle::Provenance;
use crate::ids::{self, EntityId, IdIndex};
use crate::store::Store;
use crate::tombstone;
use crate::visibility::Visibility;
use doltlite::{Row, Value};

use super::error::RepError;
use super::types::{Rep, StandingDelta, StandingSegment, StandingView};

// --- DDL (additive only; existing tables untouched) --------------------------------

/// The rep table (task 0008-T4). Idempotent (`IF NOT EXISTS`), re-run
/// on every create/open by [`ensure_tables`] (beliefs/dal.rs precedent).
/// NO standing column — standing is derived, never stored (0008-D3;
/// the DDL-const test proves the absence of standing/score/value).
pub const REP_TABLE_DDL: [&str; 1] = ["CREATE TABLE IF NOT EXISTS rep (
        rep_id TEXT PRIMARY KEY,
        holder TEXT NOT NULL,
        faction TEXT NOT NULL,
        visibility TEXT NOT NULL
    )"];

/// Column list shared by every SELECT (row indices are positional).
const REP_SELECT_COLUMNS: &str = "rep_id, holder, faction, visibility";

/// Create/upgrade the rep table (idempotent DDL; store/db.rs calls
/// this on every create/open — beliefs lifecycle precedent).
pub fn ensure_tables(store: &Store) -> Result<(), RepError> {
    for stmt in REP_TABLE_DDL.iter() {
        store.query(stmt, &[])?;
    }
    Ok(())
}

// --- row helpers (strict parse; corrupt cells refuse loudly) ----------------------

fn text(row: &Row, idx: usize, column: &str) -> Result<String, RepError> {
    row.get(idx)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| {
            RepError::Store(crate::store::StoreError::Sql(format!(
                "rep row missing `{column}` cell"
            )))
        })
}

/// Strict id parse for the dangling-report live set (beliefs
/// `parse_id_cell` precedent): corrupt cells refuse as a store-level
/// data bug naming the column.
fn parse_id_cell(raw: &str, column: &str) -> Result<EntityId, RepError> {
    EntityId::parse(raw).map_err(|_| {
        RepError::Store(crate::store::StoreError::Sql(format!(
            "rep row column `{column}` is not a valid id: `{raw}`"
        )))
    })
}

/// Parse one stored rep row. Every corrupt cell refuses with its
/// NAMED error (the cell's domain error verbatim — beliefs
/// `parse_belief_row` precedent).
fn parse_rep_row(row: Row) -> Result<Rep, RepError> {
    let id_raw = text(&row, 0, "rep_id")?;
    let id = EntityId::parse(&id_raw).map_err(|_| RepError::BadRepId { raw: id_raw })?;
    let holder_raw = text(&row, 1, "holder")?;
    let holder =
        EntityId::parse(&holder_raw).map_err(|_| RepError::InvalidHolder { raw: holder_raw })?;
    let faction_raw = text(&row, 2, "faction")?;
    let faction =
        EntityId::parse(&faction_raw).map_err(|_| RepError::InvalidFaction { raw: faction_raw })?;
    let visibility_raw = text(&row, 3, "visibility")?;
    let visibility = Visibility::parse(&visibility_raw).ok_or_else(|| RepError::BadVisibility {
        raw: visibility_raw.clone(),
    })?;
    Ok(Rep {
        id,
        holder,
        faction,
        visibility,
    })
}

/// Fetch one rep row. Absent id = `Ok(None)` (beliefs `fetch_raw`
/// precedent).
fn fetch_raw(store: &Store, id: &EntityId) -> Result<Option<Rep>, RepError> {
    let rows = store.query(
        &format!("SELECT {REP_SELECT_COLUMNS} FROM rep WHERE rep_id = ?"),
        &[Value::Text(id.as_str().to_string())],
    )?;
    rows.into_iter().next().map(parse_rep_row).transpose()
}

/// Whether a rep row exists (duplicate guard input; retire unknown-row
/// guard; beliefs `belief_exists` precedent).
fn rep_exists(store: &Store, id: &EntityId) -> Result<bool, RepError> {
    let rows = store.query(
        "SELECT rep_id FROM rep WHERE rep_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

// --- liveness helpers (per-module private; the beliefs/edges
// `character_live` pattern — no shared helper) -------------------------------------

/// Whether a `char.*` anchor resolves to a LIVE character row (holder
/// gate; beliefs `char_live` precedent).
fn char_live(store: &Store, id: &EntityId) -> Result<bool, RepError> {
    let rows = store.query(
        "SELECT id FROM characters WHERE id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Whether an `org.*` anchor resolves to a LIVE org row (holder gate
/// + faction gate; beliefs `org_live` precedent).
fn org_live(store: &Store, id: &EntityId) -> Result<bool, RepError> {
    let rows = store.query(
        "SELECT org_id FROM orgs WHERE org_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// Tombstone lookup with error mapping (the retirement channel: a
/// dead anchor that is TOMBSTONED refuses as retired, named
/// distinctly from unknown — D1, retired ≠ missing §1.2/§1.8).
fn is_tombstoned(store: &Store, id: &EntityId) -> Result<bool, RepError> {
    tombstone::get(store, id)
        .map(|reason| reason.is_some())
        .map_err(|e| match e {
            tombstone::TombstoneError::Store(e) => RepError::Store(e),
            tombstone::TombstoneError::Id(e) => RepError::Id(e),
        })
}

// --- validation gates (grammar first, liveness last) ----------------------------

/// Gate one holder (D1): `char`/`org` domain grammar first, then
/// liveness vs the named domain's table, then the unknown/retired
/// split (named distinctly — D1; beliefs `gate_holder` precedent).
fn gate_holder(store: &Store, id: &EntityId, holder: &EntityId) -> Result<(), RepError> {
    if !matches!(holder.domain(), "char" | "org") {
        return Err(RepError::InvalidHolder {
            raw: holder.as_str().to_string(),
        });
    }
    let live = if holder.domain() == "char" {
        char_live(store, holder)?
    } else {
        org_live(store, holder)?
    };
    if live {
        return Ok(());
    }
    if is_tombstoned(store, holder)? {
        Err(RepError::RetiredHolder {
            id: id.as_str().to_string(),
            raw: holder.as_str().to_string(),
        })
    } else {
        Err(RepError::UnknownHolder {
            id: id.as_str().to_string(),
            raw: holder.as_str().to_string(),
        })
    }
}

/// Gate one faction (D1): `org` domain grammar first (the viewing
/// faction), then liveness vs `orgs`, then the unknown/retired split
/// (named distinctly — D1).
fn gate_faction(store: &Store, id: &EntityId, faction: &EntityId) -> Result<(), RepError> {
    if faction.domain() != "org" {
        return Err(RepError::InvalidFaction {
            raw: faction.as_str().to_string(),
        });
    }
    if org_live(store, faction)? {
        return Ok(());
    }
    if is_tombstoned(store, faction)? {
        Err(RepError::RetiredFaction {
            id: id.as_str().to_string(),
            raw: faction.as_str().to_string(),
        })
    } else {
        Err(RepError::UnknownFaction {
            id: id.as_str().to_string(),
            raw: faction.as_str().to_string(),
        })
    }
}

// --- create surface --------------------------------------------------------------

/// Create one rep record (§5.4; ids assigned by the caller — this
/// module validates, never generates). Validation order
/// (deterministic; beliefs `create_belief` precedent): id domain →
/// duplicate guard → holder grammar + liveness → faction grammar +
/// liveness → pair uniqueness (D1: one LIVE record per holder+faction;
/// retired pairs never block — tombstones are not queried here, so a
/// retired-pair re-record takes a FRESH slug per §1.2).
pub fn create_rep(
    store: &Store,
    id: &EntityId,
    holder: &EntityId,
    faction: &EntityId,
    visibility: Visibility,
) -> Result<Rep, RepError> {
    if id.domain() != "rep" {
        return Err(RepError::BadRepId {
            raw: id.as_str().to_string(),
        });
    }
    if rep_exists(store, id)? {
        return Err(RepError::DuplicateRep {
            id: id.as_str().to_string(),
        });
    }
    gate_holder(store, id, holder)?;
    gate_faction(store, id, faction)?;
    if pair_live(store, holder, faction)? {
        return Err(RepError::PairTaken {
            holder: holder.as_str().to_string(),
            faction: faction.as_str().to_string(),
        });
    }
    store.query(
        "INSERT INTO rep (rep_id, holder, faction, visibility) VALUES (?, ?, ?, ?)",
        &[
            Value::Text(id.as_str().to_string()),
            Value::Text(holder.as_str().to_string()),
            Value::Text(faction.as_str().to_string()),
            Value::Text(visibility.as_text().to_string()),
        ],
    )?;
    Ok(Rep {
        id: id.clone(),
        holder: holder.clone(),
        faction: faction.clone(),
        visibility,
    })
}

/// Whether a LIVE rep record already exists for the (holder, faction)
/// pair (D1 pair uniqueness — write-time query over live rows;
/// tombstones never block, tension T4-d).
fn pair_live(store: &Store, holder: &EntityId, faction: &EntityId) -> Result<bool, RepError> {
    let rows = store.query(
        "SELECT rep_id FROM rep WHERE holder = ? AND faction = ?",
        &[
            Value::Text(holder.as_str().to_string()),
            Value::Text(faction.as_str().to_string()),
        ],
    )?;
    Ok(!rows.is_empty())
}

// --- read surface ----------------------------------------------------------------

/// Fetch one rep by id. `audience` `None` = GM view (no filtering);
/// `Some(audience)` hides `gm`-tagged reps
/// ([`Visibility::visible_to_audience`]; beliefs `get_belief`
/// precedent — the layer FILTERS, never deletes). Absent id =
/// `Ok(None)` (retired rows are deleted — the dangling report
/// classifies retired ≠ missing).
pub fn get_rep(
    store: &Store,
    id: &EntityId,
    audience: Option<Visibility>,
) -> Result<Option<Rep>, RepError> {
    let Some(record) = fetch_raw(store, id)? else {
        return Ok(None);
    };
    if audience.is_some_and(|aud| !record.visibility.visible_to_audience(aud)) {
        return Ok(None);
    }
    Ok(Some(record))
}

/// List the live reps of one faction, ordered by rep_id
/// (deterministic), audience-filtered like [`get_rep`] (§5.4
/// L968-971; T6 consumes this + [`standing_of`] as cohesion inputs —
/// the visibility column + filter exist now so T6 adds no schema).
pub fn list_by_faction(
    store: &Store,
    faction: &EntityId,
    audience: Option<Visibility>,
) -> Result<Vec<Rep>, RepError> {
    list_filtered(store, "faction", faction, audience)
}

/// List the live reps of one holder, ordered by rep_id (deterministic),
/// audience-filtered like [`get_rep`] (§5.4 L968-971).
pub fn list_by_holder(
    store: &Store,
    holder: &EntityId,
    audience: Option<Visibility>,
) -> Result<Vec<Rep>, RepError> {
    list_filtered(store, "holder", holder, audience)
}

/// Shared ordered + audience-filtered list over one column (the two
/// list views differ only in the WHERE column — both are stored
/// `char.*`/`org.*` ids from the write gates).
fn list_filtered(
    store: &Store,
    column: &str,
    target: &EntityId,
    audience: Option<Visibility>,
) -> Result<Vec<Rep>, RepError> {
    let rows = store.query(
        &format!("SELECT {REP_SELECT_COLUMNS} FROM rep WHERE {column} = ? ORDER BY rep_id"),
        &[Value::Text(target.as_str().to_string())],
    )?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let record = parse_rep_row(row)?;
        if audience.is_some_and(|aud| !record.visibility.visible_to_audience(aud)) {
            continue;
        }
        out.push(record);
    }
    Ok(out)
}

// --- retirement (§1.8: tombstone + row delete; history survives in chronicle) -----

/// The retirement reason recorded on rep tombstones.
const RETIRE_REASON: &str = "rep retired";

/// Retire one rep record: DELETE the row + mint the tombstone
/// (beliefs `retire_belief` precedent). The delta history SURVIVES in
/// the chronicle (append-only — "no hidden counter the log cannot
/// explain", §5.4 L972-975); retired rows are deleted, so
/// [`get_rep`]/the list views drop them and [`standing_of`] refuses
/// [`RepError::RetiredRep`] (retired ≠ missing). Unknown id refuses
/// [`RepError::UnknownRep`] and mints NO tombstone — otherwise a ref
/// to a never-existent id would misclassify Retired instead of
/// Missing (§1.2).
pub fn retire_rep(store: &Store, id: &EntityId) -> Result<(), RepError> {
    if !rep_exists(store, id)? {
        return Err(RepError::UnknownRep {
            id: id.as_str().to_string(),
        });
    }
    store.query(
        "DELETE FROM rep WHERE rep_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    tombstone::add(store, id, RETIRE_REASON).map_err(|e| match e {
        tombstone::TombstoneError::Store(e) => RepError::Store(e),
        tombstone::TombstoneError::Id(e) => RepError::Id(e),
    })?;
    Ok(())
}

// --- standing projection (D3/D4: derived from the chronicle, NO rep_delta table) -----

/// The chronicle rtype that carries reputation deltas (D4: convention
/// over a grammar-only rtype — no type registry, 0008-D4; threads
/// `thread.progress` precedent).
const DELTA_RTYPE: &str = "rep.standing";

/// Chronicle record existence by `(pass_id, step_seq)` PK pair (the
/// derived id `{pass_id}#{step_seq}` is not an `EntityId`, so the pair
/// is queried directly — beliefs `chronicle_live` precedent).
fn chronicle_live(store: &Store, pass_id: &str, step_seq: i64) -> Result<bool, RepError> {
    let rows = store.query(
        "SELECT id FROM chronicle WHERE pass_id = ? AND step_seq = ?",
        &[Value::Text(pass_id.to_string()), Value::Integer(step_seq)],
    )?;
    Ok(!rows.is_empty())
}

/// Strict JSON parse of one `rep.standing` payload (§5.4 L948-952;
/// D4): `{"rep":"rep.<kind>.<slug>","delta":<nonzero integer>,
/// "evidence":{"pass_id":<string>,"step_seq":<integer>},
/// "provenance":<observed|simulated|authored>}`. Extra keys are
/// tolerated (T1 INFO-3; beliefs subject precedent). EVERY shape
/// failure — not an object, missing/wrong-typed `rep` (must parse as
/// a `rep.*` id), `delta` (must be a nonzero integer — zero explains
/// nothing; negative is a compensating correction, "never rewriting
/// the log"), `evidence` (the causing chronicle record — MANDATORY),
/// or `provenance` (must parse as a [`Provenance`]) — refuses as
/// [`RepError::BadDeltaPayload`] carrying the raw payload (threads
/// `parse_progress_payload` precedent; 0008-D4 fail-loud).
fn bad_delta_payload(value: &serde_json::Value) -> RepError {
    RepError::BadDeltaPayload {
        raw: value.to_string(),
    }
}

fn parse_delta_payload(value: &serde_json::Value) -> Result<StandingDelta, RepError> {
    let bad = || bad_delta_payload(value);
    let obj = value.as_object().ok_or_else(bad)?;
    let rep_raw = obj.get("rep").and_then(|v| v.as_str()).ok_or_else(bad)?;
    let rep = EntityId::parse(rep_raw).map_err(|_| bad())?;
    if rep.domain() != "rep" {
        return Err(bad());
    }
    let delta = obj.get("delta").and_then(|v| v.as_i64()).ok_or_else(bad)?;
    if delta == 0 {
        return Err(bad());
    }
    let evidence = obj
        .get("evidence")
        .and_then(|v| v.as_object())
        .ok_or_else(bad)?;
    let pass_id = evidence
        .get("pass_id")
        .and_then(|v| v.as_str())
        .ok_or_else(bad)?
        .to_string();
    let step_seq = evidence
        .get("step_seq")
        .and_then(|v| v.as_i64())
        .ok_or_else(bad)?;
    let provenance_raw = obj
        .get("provenance")
        .and_then(|v| v.as_str())
        .ok_or_else(bad)?;
    let provenance = Provenance::parse(provenance_raw).map_err(|_| bad())?;
    Ok(StandingDelta {
        rep,
        delta,
        pass_id,
        step_seq,
        provenance,
    })
}

/// The derived standing projection for one rep record (D3: standing
/// is DERIVED — summed from `rep.standing` chronicle records, never
/// stored). `standing` sums the rep's deltas HONESTLY — no clamping
/// at 0 (compensating corrections must survive; tension T4-c) and NO
/// date parameter (the whole log, deterministic `(pass_id, step_seq)`
/// order); `segments` carries every matching delta's provenance
/// (threads `thread_clock` precedent).
///
/// The evidence `(pass_id, step_seq)` of every MATCHING delta must
/// exist in the `chronicle` table (the causing record — D1;
/// [`RepError::UnknownDeltaEvidence`]). A malformed payload ANYWHERE
/// in the log refuses the WHOLE projection with its named error —
/// never silently under-count (0008-D4); a corrupt row's missing
/// cells refuse as a store-level data bug. Retired reps have no
/// standing view (the row is deleted — [`RepError::RetiredRep`]);
/// unknown ids refuse [`RepError::UnknownRep`].
pub fn standing_of(store: &Store, id: &EntityId) -> Result<StandingView, RepError> {
    if fetch_raw(store, id)?.is_none() {
        return if is_tombstoned(store, id)? {
            Err(RepError::RetiredRep {
                id: id.as_str().to_string(),
            })
        } else {
            Err(RepError::UnknownRep {
                id: id.as_str().to_string(),
            })
        };
    }
    let rows = store.query(
        "SELECT pass_id, step_seq, payload FROM chronicle \
         WHERE type = ? ORDER BY pass_id, step_seq",
        &[Value::Text(DELTA_RTYPE.to_string())],
    )?;
    let mut standing: i64 = 0;
    let mut segments: Vec<StandingSegment> = Vec::new();
    for row in rows {
        let pass_id = text(&row, 0, "pass_id")?;
        let step_seq = row.get(1).and_then(|v| v.as_i64()).ok_or_else(|| {
            RepError::Store(crate::store::StoreError::Sql(
                "chronicle row missing `step_seq` cell".to_string(),
            ))
        })?;
        let payload_raw = text(&row, 2, "payload")?;
        let payload: serde_json::Value =
            serde_json::from_str(&payload_raw).map_err(|_| RepError::BadDeltaPayload {
                raw: payload_raw.clone(),
            })?;
        let delta = parse_delta_payload(&payload)?;
        if delta.rep != *id {
            continue;
        }
        if !chronicle_live(store, &delta.pass_id, delta.step_seq)? {
            // The CAUSING record is absent — the delta explains
            // nothing the log cannot explain (fail-loud, D4). Note
            // this is the payload's evidence pair, NOT the delta
            // row's own PK (which exists by construction).
            return Err(RepError::UnknownDeltaEvidence {
                pass_id: delta.pass_id,
                step_seq: delta.step_seq,
            });
        }
        standing += delta.delta;
        segments.push(StandingSegment {
            pass_id,
            step_seq,
            delta: delta.delta,
            provenance: delta.provenance,
        });
    }
    Ok(StandingView { standing, segments })
}

// --- two-pass load-time dangling report (§1.2/§1.8) ---------------------------------

/// Pass-1 live-id set: characters ∪ orgs — the domains rep refs point
/// at (holder `char.*`/`org.*`; faction `org.*`). Corrupt rows refuse
/// loudly; duplicate ids are impossible (PKs) —
/// [`crate::ids::index_ids`] would name one as a data bug.
fn live_ref_ids(store: &Store) -> Result<IdIndex, RepError> {
    let mut ids: Vec<EntityId> = Vec::new();
    for row in store.query("SELECT id FROM characters ORDER BY id", &[])? {
        ids.push(parse_id_cell(&text(&row, 0, "id")?, "characters.id")?);
    }
    for row in store.query("SELECT org_id FROM orgs ORDER BY org_id", &[])? {
        ids.push(parse_id_cell(&text(&row, 0, "org_id")?, "orgs.org_id")?);
    }
    Ok(ids::index_ids(ids.iter())?)
}

/// Pass-1 live set + pass-2 report (beliefs `dangling_report`
/// precedent): for every rep row, refs = `holder` + `faction`,
/// resolved against the union live id set and the tombstone index —
/// retired ≠ missing ([`crate::ids::find_dangling`]). Both refs are
/// liveness-gated at WRITE, so a stored dead ref means a raw-seeded
/// corrupt row (the corruption fixtures); the report classifies it
/// instead of refusing (non-fatal: data stays readable alongside the
/// report). Corrupt id cells refuse loudly.
pub fn dangling_report(store: &Store) -> Result<crate::ids::DanglingReport, RepError> {
    let live = live_ref_ids(store)?;
    let mut refs: Vec<EntityId> = Vec::new();
    for row in store.query(
        "SELECT rep_id, holder, faction FROM rep ORDER BY rep_id",
        &[],
    )? {
        let holder_raw = text(&row, 1, "holder")?;
        refs.push(
            EntityId::parse(&holder_raw).map_err(|_| RepError::InvalidHolder {
                raw: holder_raw.clone(),
            })?,
        );
        let faction_raw = text(&row, 2, "faction")?;
        refs.push(
            EntityId::parse(&faction_raw).map_err(|_| RepError::InvalidFaction {
                raw: faction_raw.clone(),
            })?,
        );
    }
    let tombstoned = tombstone::index(store).map_err(|e| match e {
        tombstone::TombstoneError::Store(e) => RepError::Store(e),
        tombstone::TombstoneError::Id(e) => RepError::Id(e),
    })?;
    Ok(ids::find_dangling(refs.iter(), &live, &tombstoned))
}
