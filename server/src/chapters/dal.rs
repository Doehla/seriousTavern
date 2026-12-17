//! The chapters DAL (task 0010-T10): DDL, the open/close lifecycle,
//! and the get reader. Free functions over `&Store` (arcs/dal.rs
//! style) — this module owns ALL chapter SQL; the store layer only
//! calls [`ensure_tables`] for lifecycle convergence.
//!
//! Lifecycle (A4-A6): [`open_chapter`] / [`close_chapter`] each write
//! the chapters row AND one chronicle event (`chapter.open` /
//! `chapter.close`, provenance Authored, visibility Gm, scope
//! `chapter`) inside ONE transaction (T9 apply precedent: begin →
//! writes → commit; abort on any failure). Addressing
//! (`pass_id`/`step_seq`) is caller-provided; the chronicle row day
//! is the boundary day (derived, not supplied — A5), so events are
//! self-consistent with the table boundaries.
//!
//! Ids: the `chapter` domain is a registered built-in (ids registry);
//! duplicates ride the shared id machinery (`IdError::DuplicateId` —
//! create_arc precedent). Status is DERIVED: `close_day NULL` = open
//! (no status column).

use crate::chronicle::{self, ChronicleRecord, Provenance, RecordFilter};
use crate::ids::{EntityId, IdError};
use crate::store::{Store, StoreError, StoreWrite, WriteOp};
use crate::visibility::Visibility;
use doltlite::{Row, Value};

use super::error::ChapterError;
use super::types::{Chapter, ChapterRange};

// --- DDL (additive only; existing tables untouched) --------------------------

/// The `chapters` table statement (task 0010-T10, §1). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by [`ensure_tables`]
/// (arcs/dal.rs precedent). One statement per entry — the public query
/// channel prepares a single statement per call. NO status column —
/// status is DERIVED from `close_day IS NULL` (NULL = open).
pub(super) const CHAPTERS_TABLE_DDL: [&str; 1] = [
    "CREATE TABLE IF NOT EXISTS chapters (chapter_id TEXT PRIMARY KEY, open_day INTEGER NOT NULL, close_day INTEGER)",
];

/// Column list shared by every full-row SELECT (row indices are
/// positional — must match the DDL column order).
const SELECT_COLUMNS: &str = "chapter_id, open_day, close_day";

/// The chronicle scope for chapter events (A5: fixed word segment —
/// passes the §1.2 `valid_segment` grammar).
const CHAPTER_SCOPE: &str = "chapter";

/// The lifecycle rtypes (A5 — grammar valid per record.rs
/// `valid_rtype`: exactly one dot separating two word segments).
const OPEN_RTYPE: &str = "chapter.open";
pub(crate) const CLOSE_RTYPE: &str = "chapter.close";

/// Ensure the `chapters` table exists (store lifecycle convergence).
/// `Result<(), StoreError>` — the T9 `ensure_disposition_tables`
/// shape: the store's ensure lists consume it directly, so no
/// module-error → `StoreError` conversion is needed for wiring.
pub fn ensure_tables(store: &Store) -> Result<(), StoreError> {
    for statement in CHAPTERS_TABLE_DDL {
        store.query(statement, &[])?;
    }
    Ok(())
}

// --- row helpers (strict; corrupt rows refuse loudly) -------------------------

/// Text cell at `idx` (missing/typed-wrong cell = corrupt row — refuse
/// loudly, arcs/threads row-helper precedent).
fn text(row: &Row, idx: usize, column: &str) -> Result<String, ChapterError> {
    row.get(idx)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| {
            ChapterError::Store(StoreError::Sql(format!(
                "chapter row missing `{column}` cell"
            )))
        })
}

/// Integer cell at `idx` (`open_day`; same corruption contract).
fn int(row: &Row, idx: usize, column: &str) -> Result<i64, ChapterError> {
    row.get(idx).and_then(|v| v.as_i64()).ok_or_else(|| {
        ChapterError::Store(StoreError::Sql(format!(
            "chapter row missing `{column}` cell"
        )))
    })
}

/// Optional integer-or-null cell (`close_day`; NULL = open — the
/// derived-status contract; present-but-not-integer is a corrupt row —
/// items `opt_text` precedent).
fn opt_int(row: &Row, idx: usize, column: &str) -> Result<Option<i64>, ChapterError> {
    match row.get(idx) {
        // SQL NULL (= open chapter) or absent cell.
        Some(Value::Null) | None => Ok(None),
        // Anything else must be an integer day; corrupt cells refuse
        // loudly via `int`'s contract.
        Some(_) => Ok(Some(int(row, idx, column)?)),
    }
}

/// Map one SELECT row (in [`SELECT_COLUMNS`] order) into a
/// [`Chapter`] (strict — corrupt cells refuse loudly). The stored id
/// re-parses as an [`EntityId`] (written through this DAL, so a parse
/// failure = corrupt row — refuse loudly).
fn parse_chapter_row(row: &Row) -> Result<Chapter, ChapterError> {
    let chapter_id = text(row, 0, "chapter_id")?;
    let open_day = int(row, 1, "open_day")?;
    let close_day = opt_int(row, 2, "close_day")?;
    let chapter_id =
        EntityId::parse(&chapter_id).map_err(|_| ChapterError::BadChapterId { raw: chapter_id })?;
    Ok(Chapter {
        chapter_id,
        open_day,
        close_day,
    })
}

// --- read surface ----------------------------------------------------------------

/// Fetch one chapter by id; `None` = no such row (unknown ids are a
/// named refusal on the WRITE surface — [`close_chapter`; the reader
/// stays `Option`-shaped per the brief). Strict parse.
pub fn get_chapter(store: &Store, id: &EntityId) -> Result<Option<Chapter>, ChapterError> {
    let rows = store.query(
        &format!("SELECT {SELECT_COLUMNS} FROM chapters WHERE chapter_id = ?"),
        &[Value::Text(id.as_str().to_string())],
    )?;
    match rows.first() {
        Some(row) => parse_chapter_row(row).map(Some),
        None => Ok(None),
    }
}

/// Does the chapter row exist? (duplicate-id guard input — A3).
fn chapter_exists(store: &Store, id: &EntityId) -> Result<bool, ChapterError> {
    let rows = store.query(
        "SELECT chapter_id FROM chapters WHERE chapter_id = ?",
        &[Value::Text(id.as_str().to_string())],
    )?;
    Ok(!rows.is_empty())
}

/// The id of the open chapter, if any (the at-most-one-open guard
/// input — A4-ii; `close_day IS NULL` is the derived open status).
fn open_chapter_id(store: &Store) -> Result<Option<EntityId>, ChapterError> {
    // Narrow + bounded read (review NIT-1): only the guard's input is
    // needed, so a corrupt second open row can never surface as a
    // row-corruption error instead of `OpenChapterExists`.
    let rows = store.query(
        "SELECT chapter_id FROM chapters WHERE close_day IS NULL LIMIT 1",
        &[],
    )?;
    match rows.first() {
        Some(row) => {
            let raw = text(row, 0, "chapter_id")?;
            let chapter_id =
                EntityId::parse(&raw).map_err(|_| ChapterError::BadChapterId { raw })?;
            Ok(Some(chapter_id))
        }
        None => Ok(None),
    }
}

// --- lifecycle (A4-A6) ----------------------------------------------------------------

/// Open a chapter (A4-A6): the domain gate + duplicate-id guard
/// (create_arc precedent — dups ride the shared id machinery) + the
/// at-most-one-open guard, then ONE transaction: the chapters row
/// (`close_day` NULL = open) + the `chapter.open` chronicle event
/// (day = `open_day`, payload `{chapter_id}`) ⇒ commit. Any mid-unit
/// failure aborts (no partial lifecycle) and returns the named error.
/// Days are caller-supplied i64 (A4-iv: no wall clock anywhere).
pub fn open_chapter(
    store: &Store,
    id: &EntityId,
    open_day: i64,
    pass_id: &str,
    step_seq: usize,
) -> Result<Chapter, ChapterError> {
    if id.domain() != "chapter" {
        return Err(ChapterError::BadChapterId {
            raw: id.as_str().to_string(),
        });
    }
    if chapter_exists(store, id)? {
        // Duplicate ids ride the shared id machinery (A3):
        // IdError::DuplicateId names the clashing id verbatim.
        return Err(IdError::DuplicateId { id: id.clone() }.into());
    }
    if let Some(open_id) = open_chapter_id(store)? {
        return Err(ChapterError::OpenChapterExists {
            id: open_id.as_str().to_string(),
        });
    }
    store.begin()?;
    // Run the unit; ANY failure rolls the whole thing back (best-effort
    // ROLLBACK — the named error is what the caller sees; T9 apply
    // precedent).
    let result = run_open_unit(store, id, open_day, pass_id, step_seq);
    if result.is_err() {
        let _ = store.abort();
    }
    result?;
    store.commit(&commit_message(OPEN_RTYPE, id, pass_id, step_seq))?;
    Ok(Chapter {
        chapter_id: id.clone(),
        open_day,
        close_day: None,
    })
}

/// The transaction body (open): the chapters row + the ONE chronicle
/// event (A6). Any failure rolls the whole unit back.
fn run_open_unit(
    store: &Store,
    id: &EntityId,
    open_day: i64,
    pass_id: &str,
    step_seq: usize,
) -> Result<(), ChapterError> {
    store.apply_write(&StoreWrite {
        table: "chapters".to_string(),
        op: WriteOp::Insert,
        row: serde_json::json!({
            "chapter_id": id.as_str(),
            "open_day": open_day,
            "close_day": serde_json::Value::Null,
        }),
    })?;
    append_chapter_record(
        store,
        OPEN_RTYPE,
        id,
        open_day,
        serde_json::json!({ "chapter_id": id.as_str() }),
        pass_id,
        step_seq,
    )
}

/// Close a chapter (A4-A6): guards — unknown id (A4-iii), already
/// closed (A4-i), `close_day >= open_day` (A2) — then ONE
/// transaction: the chapters row UPDATE + the `chapter.close`
/// chronicle event (day = `close_day`, payload
/// `{chapter_id, range: {from, to}}`) ⇒ commit. Any mid-unit failure
/// aborts (no partial lifecycle) and returns the named error.
///
/// T11 split (A7): the guard half ([`guard_close`]) and the staged
/// write half ([`stage_close_row`] + [`stage_close_event`]) are
/// exposed crate-internally so the close pipeline (close.rs) can
/// drive them inside its OWN transaction; this public fn keeps the
/// identical one-txn self-committing semantics (all 11 T10 tests
/// stay green verbatim).
pub fn close_chapter(
    store: &Store,
    id: &EntityId,
    close_day: i64,
    pass_id: &str,
    step_seq: usize,
) -> Result<Chapter, ChapterError> {
    let current = guard_close(store, id, close_day)?;
    store.begin()?;
    let result = stage_close_row(store, id, close_day).and_then(|()| {
        stage_close_event(store, id, current.open_day, close_day, pass_id, step_seq)
    });
    if result.is_err() {
        let _ = store.abort();
    }
    result?;
    store.commit(&commit_message(CLOSE_RTYPE, id, pass_id, step_seq))?;
    Ok(Chapter {
        chapter_id: id.clone(),
        open_day: current.open_day,
        close_day: Some(close_day),
    })
}

/// The close guards (T11 pipeline step (a) — READ-ONLY, zero writes):
/// the domain gate, the unknown-row refusal (A4-iii), the
/// already-closed refusal (A4-i), and the range check (A2:
/// `close_day >= open_day`; equality pins a single-day chapter — the
/// T10 guard semantics, unchanged). Returns the stored row on
/// success — the pipeline needs `open_day` for the distill window and
/// the close-event payload.
pub(crate) fn guard_close(
    store: &Store,
    id: &EntityId,
    close_day: i64,
) -> Result<Chapter, ChapterError> {
    if id.domain() != "chapter" {
        return Err(ChapterError::BadChapterId {
            raw: id.as_str().to_string(),
        });
    }
    let current = get_chapter(store, id)?.ok_or_else(|| ChapterError::UnknownChapter {
        id: id.as_str().to_string(),
    })?;
    if current.close_day.is_some() {
        return Err(ChapterError::ChapterAlreadyClosed {
            id: id.as_str().to_string(),
        });
    }
    if close_day < current.open_day {
        return Err(ChapterError::InvalidChapterRange {
            from: current.open_day,
            to: close_day,
        });
    }
    Ok(current)
}

/// Stage the chapters row UPDATE (`close_day` fixed) inside the
/// caller's OPEN staged txn (T11 pipeline step (c); the T10
/// `run_close_unit` first half — identical SQL). The caller owns the
/// transaction: [`crate::store::Store::begin`] before, barrier or
/// abort after.
pub(crate) fn stage_close_row(
    store: &Store,
    id: &EntityId,
    close_day: i64,
) -> Result<(), ChapterError> {
    store.query(
        "UPDATE chapters SET close_day = ? WHERE chapter_id = ?",
        &[
            Value::Integer(close_day),
            Value::Text(id.as_str().to_string()),
        ],
    )?;
    Ok(())
}

/// Stage the ONE `chapter.close` chronicle event (A6) inside the
/// caller's OPEN staged txn (T11 pipeline step (c); the T10
/// `run_close_unit` second half — identical record shape: day =
/// `close_day`, payload `{chapter_id, range: {from, to}}`).
pub(crate) fn stage_close_event(
    store: &Store,
    id: &EntityId,
    open_day: i64,
    close_day: i64,
    pass_id: &str,
    step_seq: usize,
) -> Result<(), ChapterError> {
    append_chapter_record(
        store,
        CLOSE_RTYPE,
        id,
        close_day,
        serde_json::json!({
            "chapter_id": id.as_str(),
            "range": { "from": open_day, "to": close_day },
        }),
        pass_id,
        step_seq,
    )
}

// --- chronicle event helpers (A5) ----------------------------------------------------------------

/// Build + append the ONE lifecycle chronicle record: rtype
/// `chapter.open`/`chapter.close`, provenance Authored (player/GM
/// actions), visibility Gm, scope `chapter`, row day = the boundary
/// day (derived, not supplied — A5). Chronicle duplicate-id
/// protection rides [`chronicle::append`]'s pre-check (append.rs
/// pattern — the atomicity test's REAL failure channel); refusals
/// flatten into [`ChapterError::Store`] with the message verbatim
/// (threads `append_thread_progress` error-mapping precedent —
/// fail-loud, never silent).
fn append_chapter_record(
    store: &Store,
    rtype: &str,
    id: &EntityId,
    day: i64,
    payload: serde_json::Value,
    pass_id: &str,
    step_seq: usize,
) -> Result<(), ChapterError> {
    let record = ChronicleRecord {
        pass_id: pass_id.to_string(),
        step_seq,
        day,
        scope: CHAPTER_SCOPE.to_string(),
        rtype: rtype.to_string(),
        payload,
        visibility: Visibility::Gm,
        provenance: Provenance::Authored,
    };
    chronicle::append(store, &record).map_err(|e| match e {
        chronicle::ChronicleError::Store(e) => ChapterError::Store(e),
        other => ChapterError::Store(StoreError::Sql(format!(
            "chronicle refused chapter lifecycle append for `{}`: {other}",
            id.as_str()
        ))),
    })
}

/// The commit message (A6): derives from addressing + chapter id
/// ALONE — deterministic, no wall clock (T9 `commit_message`
/// precedent). Crate-internal reuse: the close pipeline (close.rs)
/// anchors its barrier message on the SAME format, so the T10
/// lifecycle commit and the T11 checkpoint barrier stay
/// indistinguishable to any consumer that reads commit messages.
pub(crate) fn commit_message(rtype: &str, id: &EntityId, pass_id: &str, step_seq: usize) -> String {
    format!("{rtype} {} {}#{}", id.as_str(), pass_id, step_seq)
}

// --- range-query surface (A7) ----------------------------------------------------------------

/// Query a CLOSED chapter's range (A7 — the T11 distillation
/// primitive): domain gate + unknown refusal (the named-error surface,
/// fail-loud), then the fixed window `[open_day, close_day]`
/// INCLUSIVE. An OPEN chapter refuses with the named
/// [`ChapterError::ChapterStillOpen`] — bounds are fixed only at close;
/// pre-close inspection uses the raw query APIs. The result carries the
/// chronicle records whose `day` falls in the window
/// ([`RecordFilter::day_range`] — inclusive; recall order
/// `(day, pass_id, step_seq)`) and the event beats whose
/// `scheduled_date` falls in the window ([`scheduled_event_ids`]).
/// Both boundary days are IN (pinned by test).
pub fn chapter_range(store: &Store, id: &EntityId) -> Result<ChapterRange, ChapterError> {
    if id.domain() != "chapter" {
        return Err(ChapterError::BadChapterId {
            raw: id.as_str().to_string(),
        });
    }
    let chapter = get_chapter(store, id)?.ok_or_else(|| ChapterError::UnknownChapter {
        id: id.as_str().to_string(),
    })?;
    let to = match chapter.close_day {
        Some(day) => day,
        None => {
            return Err(ChapterError::ChapterStillOpen {
                id: id.as_str().to_string(),
            });
        }
    };
    let from = chapter.open_day;
    // Chronicle refusals flatten into `ChapterError::Store` with the
    // message verbatim (this module's `append_chapter_record` error-
    // mapping precedent — fail-loud, never silent).
    let records = chronicle::query(
        store,
        &RecordFilter {
            day_range: Some((from, to)),
            ..Default::default()
        },
        None,
    )
    .map_err(|e| match e {
        chronicle::ChronicleError::Store(e) => ChapterError::Store(e),
        other => ChapterError::Store(StoreError::Sql(format!(
            "chronicle refused chapter range query: {other}"
        ))),
    })?;
    let event_ids = scheduled_event_ids(store, from, to)?;
    Ok(ChapterRange {
        chapter_id: id.clone(),
        from,
        to,
        records,
        event_ids,
    })
}

/// Event beats with `scheduled_date` in `[from, to]` INCLUSIVE — the
/// store/event.rs `list_events_scheduled_between` BETWEEN pattern
/// (`scheduled_date BETWEEN ? AND ? ORDER BY scheduled_date,
/// event_id`), queried directly so the range stays caller-supplied i64
/// end-to-end (A4-iv: no wall clock, no calendar round-trip; a stored
/// `scheduled_date` is always a non-negative day number, so an
/// all-negative window matches nothing and the raw BETWEEN answers
/// correctly). Cross-module `events` read precedent: arcs/threads
/// `event_live`. Stored event ids re-parse (written through the event
/// module, so a parse failure = corrupt row — refuse loudly).
fn scheduled_event_ids(store: &Store, from: i64, to: i64) -> Result<Vec<EntityId>, ChapterError> {
    let rows = store.query(
        "SELECT event_id FROM events WHERE scheduled_date BETWEEN ? AND ? \
         ORDER BY scheduled_date, event_id",
        &[Value::Integer(from), Value::Integer(to)],
    )?;
    let mut event_ids = Vec::new();
    for row in &rows {
        let raw = text(row, 0, "event_id")?;
        let event_id = EntityId::parse(&raw).map_err(|_| {
            ChapterError::Store(StoreError::Sql(format!(
                "corrupt event row: event_id `{raw}` fails to parse"
            )))
        })?;
        event_ids.push(event_id);
    }
    Ok(event_ids)
}
