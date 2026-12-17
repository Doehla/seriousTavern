//! Close-suggestion driver (task 0010-T11, A2 + session 4b): the
//! harness-callable driver that turns the PURE seam candidates
//! ([`super::seams`]) into `chapter.suggest` chronicle rows + a
//! deterministic approval reason — WITHOUT ever closing the chapter.
//!
//! # What this is (and is not)
//!
//! A2 (brief §2.2/§2.3, T9 notify-not-gate precedent): detection is
//! PURE over injected snapshots; THIS module is the driver work the
//! seams doc defers here — it reads the window's chronicle records
//! from the store, runs the three pure seam fns, and emits ONE
//! chronicle row per candidate (rtype [`SUGGEST_RTYPE`], payload =
//! the candidate report verbatim — the T9 reconcile-row shape). The
//! chapter STAYS OPEN: a suggestion never closes anything; close
//! happens only by re-entering [`super::close::close_chapter_pipeline`]
//! (the approval-confirmed re-entry — close.rs's documented seam).
//!
//! # T9 mirroring (tick.rs reconcile_stage :489-524)
//!
//! - ONE row per candidate: rtype `chapter.suggest` (one dot — the
//!   record.rs `valid_rtype` grammar allows at most ONE dot; the F2
//!   example; `chapter.close.suggestion` would be INVALID), scope
//!   `chapter`, `Visibility::Gm`, `Provenance::Authored`, day = the
//!   CALLER-SUPPLIED day (no wall clock — mutator convention).
//! - The payload is the candidate report VERBATIM (serde shape):
//!   `{chapter_id, window:{from,to}, trigger, entities, record_ids,
//!   days}` — the T9 "report verbatim, not wrapped" ruling.
//! - Approval: the deterministic reason ([`suggestion_approval_reason`])
//!   is `None` iff nothing fired (⇒ no approval request — T9's
//!   `approval_reason` None rule) and names the fired candidates
//!   otherwise. `Effect::RequestApproval` rides LAST after all rows —
//!   but this driver is HARNESS-CALLABLE (no flow-stage wrapper — the
//!   mutator/`apply_schedule_adjustment` class), so it RETURNS the
//!   reason instead of pushing an effect; a future pass hook attaches
//!   `Effect::RequestApproval { reason }` as its LAST effect (the
//!   tick/sweep stage shape — flow/effect.rs:29-36 drops trailing
//!   effects after it). Recorded divergence: no pass hook exists yet
//!   non-invasively; the driver ships harness-callable per the brief.
//!
//! # Addressing + atomicity
//!
//! ONE committed unit (mutator/`apply_schedule_adjustment` precedent):
//! guards first (domain gate + unknown/closed refusal), then ONE txn —
//! all suggestion rows ⇒ commit; ANY mid-unit failure aborts (zero
//! rows, store byte-invariant — R3). Chronicle ids are `{pass_id}#
//! {step_seq}` and duplicates are a HARD error (chronicle/append.rs
//! OQ-5), so candidates get CONSECUTIVE step_seqs from the caller-
//! supplied base (base + canonical index — deterministic). Zero
//! candidates ⇒ zero writes (no txn opened at all).
//!
//! # Ordering
//!
//! Candidates are canonicalized with the SAME comparator as
//! [`super::seams`]' private `canonicalize` (first evidence day,
//! entities, record ids — stable sort): row order is a deterministic
//! function of the input evidence, never of snapshot ordering.

use crate::calendar::CalendarStructure;
use crate::chapters::dal::get_chapter;
use crate::chapters::error::ChapterError;
use crate::chapters::seams::{
    ArcSnapshot, DayWindow, SeamCandidate, SeamTrigger, ThreadSnapshot, arc_resolution,
    default_term_end_days, term_end_days, thread_clusters,
};
use crate::chronicle::{self, ChronicleRecord, Provenance, RecordFilter};
use crate::ids::EntityId;
use crate::store::{Store, StoreError};
use crate::visibility::Visibility;

// --- event identity (mutator ARC_STATUS_RTYPE style) --------------------------------

/// The close-suggestion rtype: ONE dot separating two word segments —
/// the record.rs `valid_rtype` grammar ceiling (the F2 example shape;
/// a second dot would be refused). Kept module-private like T10's;
/// tests query the literal `"chapter.suggest"`.
const SUGGEST_RTYPE: &str = "chapter.suggest";

/// The scope word for suggestion rows (T10 `chapter` precedent — a
/// §1.2 word segment; the rows belong to the chapter lifecycle).
const SUGGEST_SCOPE: &str = "chapter";

// --- input / output shapes ----------------------------------------------------------

/// The driver-preloaded inputs for [`detect_close_suggestions`] (the
/// `ScheduleInspectInput` precedent): the injected snapshots the PURE
/// seam fns consume. The driver does NO detection reads of its own —
/// detection is pure over these; the only store reads are the guard
/// (chapter row) and the window's chronicle records (the seam
/// evidence, which the pure fns filter further).
pub struct CloseSuggestionInput<'a> {
    /// Arc status snapshots (the caller maps `Arc` rows onto these —
    /// [`ArcSnapshot`]; injected, never store-read here).
    pub arcs: &'a [ArcSnapshot],
    /// Thread status snapshots (the caller maps `Thread` rows onto
    /// these — [`ThreadSnapshot`]).
    pub threads: &'a [ThreadSnapshot],
    /// The calendar structure for term-end detection (injected). The
    /// driver applies the D2 DEFAULT convention
    /// ([`default_term_end_days`] — "last festival of the calendar
    /// year", provisional until §9 pacing); a campaign override rides
    /// the pure [`crate::chapters::seams::term_end_days`] policy fn.
    pub calendar: &'a CalendarStructure,
    /// The OPEN chapter's day window `[open_day, current_day]`
    /// INCLUSIVE (the caller injects `current_day` — `close_day` is
    /// NULL; the seams doc's window contract).
    pub window: DayWindow,
}

/// The outcome of one successful detection run: the fired candidates
/// (canonical order — the SAME order as the emitted rows) and the
/// deterministic approval reason (a future pass hook attaches
/// `Effect::RequestApproval { reason }` LAST — see the module doc).
pub struct CloseSuggestionReport {
    /// The seam candidates that fired, canonicalized (empty when
    /// nothing fired — the run wrote zero rows).
    pub candidates: Vec<SeamCandidate>,
    /// `None` iff no candidate fired (⇒ no approval request — the
    /// T9 `approval_reason` None rule); `Some` names the fired
    /// candidates deterministically otherwise.
    pub approval_reason: Option<String>,
}

// --- approval reason (T9 approval_reason precedent — deterministic) ----------------

/// The §1e notify rule, mirrored: `None` when NO candidate fired (⇒
/// no `RequestApproval` ⇒ no pause); `Some` otherwise — a static
/// template naming the fired candidates in canonical order (tokens
/// `{trigger}:{entities|days}`; entities/days already canonical from
/// the seam fns — no wall clock, no model). A future pass hook feeds
/// this verbatim into `Effect::RequestApproval { reason }` (the tick/
/// sweep stages attach it as their LAST effect — flow/effect.rs:29-36).
pub fn suggestion_approval_reason(candidates: &[SeamCandidate]) -> Option<String> {
    if candidates.is_empty() {
        return None;
    }
    let tokens: Vec<String> = candidates.iter().map(candidate_token).collect();
    Some(format!(
        "chapter close suggestions pending approval: {}",
        tokens.join(", ")
    ))
}

/// One candidate's token for the approval reason: the trigger word +
/// `:` + the evidence ids (entities `+`-joined; term-end carries no
/// entity — its days are the evidence, `day`-prefixed).
fn candidate_token(candidate: &SeamCandidate) -> String {
    let trigger = trigger_token(candidate.trigger);
    match candidate.trigger {
        SeamTrigger::TermEnd => {
            let days: Vec<String> = candidate.days.iter().map(|d| d.to_string()).collect();
            format!("{trigger}:{}", days.join("+"))
        }
        SeamTrigger::ArcResolved | SeamTrigger::ThreadCluster => {
            let entities: Vec<&str> = candidate.entities.iter().map(EntityId::as_str).collect();
            format!("{trigger}:{}", entities.join("+"))
        }
    }
}

/// The trigger word for a seam kind (snake_case tokens — the payload +
/// approval-reason vocabulary; deterministic, pinned by tests).
fn trigger_token(trigger: SeamTrigger) -> &'static str {
    match trigger {
        SeamTrigger::ArcResolved => "arc_resolved",
        SeamTrigger::TermEnd => "term_end",
        SeamTrigger::ThreadCluster => "thread_cluster",
    }
}

// --- driver ------------------------------------------------------------------------

/// Run the three PURE seam detections ([`arc_resolution`],
/// [`thread_clusters`], [`term_end_days`] under the D2 default policy)
/// over the injected snapshots + the window's chronicle evidence, then
/// emit ONE `chapter.suggest` chronicle row per candidate — the
/// chapter STAYS OPEN (a suggestion never closes; close happens only
/// by re-entering [`super::close::close_chapter_pipeline`]).
///
/// Guards first (mutator precedent): unknown chapter ⇒
/// [`ChapterError::UnknownChapter`]; closed chapter ⇒
/// [`ChapterError::ChapterAlreadyClosed`]. The only store reads are
/// the guard + the window's chronicle records (the seam evidence —
/// recall order `day, pass_id, step_seq` from [`chronicle::query`]);
/// detection itself is pure over `input`. Candidates are canonicalized
/// (same comparator as seams' private `canonicalize`) and get
/// CONSECUTIVE step_seqs from `step_seq_base` (base + canonical
/// index — the derived-id duplicate channel is the unit's real
/// failure path). Zero candidates ⇒ zero writes (no txn opened).
///
/// Returns the fired candidates (canonical order — the row order) and
/// the deterministic approval reason ([`suggestion_approval_reason`];
/// `None` iff nothing fired). A future pass hook attaches
/// `Effect::RequestApproval { reason }` as its LAST effect — see the
/// module doc's divergence record.
pub fn detect_close_suggestions(
    store: &Store,
    chapter_id: &EntityId,
    day: i64,
    pass_id: &str,
    step_seq_base: usize,
    input: &CloseSuggestionInput<'_>,
) -> Result<CloseSuggestionReport, ChapterError> {
    // Guards first (T10 close_chapter guard precedent — named
    // refusals, fail-loud).
    let chapter = get_chapter(store, chapter_id)?.ok_or_else(|| ChapterError::UnknownChapter {
        id: chapter_id.as_str().to_string(),
    })?;
    if !chapter.is_open() {
        return Err(ChapterError::ChapterAlreadyClosed {
            id: chapter_id.as_str().to_string(),
        });
    }

    // The seam evidence: the window's chronicle records (the pure fns
    // filter further by rtype/payload/day; INCLUSIVE boundaries).
    let records = chronicle::query(
        store,
        &RecordFilter {
            day_range: Some((input.window.from, input.window.to)),
            ..Default::default()
        },
        None,
    )
    .map_err(|e| match e {
        chronicle::ChronicleError::Store(e) => ChapterError::Store(e),
        other => ChapterError::Store(StoreError::Sql(format!(
            "chronicle query failed for close-suggestion evidence: {other}"
        ))),
    })?;

    // The three PURE detections; term-end carries no chronicle
    // evidence (days ARE the evidence), so the driver constructs its
    // candidate from the policy days (empty ⇒ no candidate).
    let mut candidates = arc_resolution(input.arcs, &records, input.window);
    candidates.extend(thread_clusters(input.threads, &records, input.window));
    let term_days = term_end_days(input.calendar, input.window, default_term_end_days);
    if !term_days.is_empty() {
        candidates.push(SeamCandidate {
            trigger: SeamTrigger::TermEnd,
            entities: Vec::new(),
            record_ids: Vec::new(),
            days: term_days,
        });
    }
    let candidates = canonicalize_candidates(candidates);

    // Zero candidates ⇒ zero writes: no txn opened, the store stays
    // byte-invariant, and the approval reason is `None` (the T9
    // None rule ⇒ no RequestApproval ⇒ no pause).
    let approval_reason = suggestion_approval_reason(&candidates);
    if candidates.is_empty() {
        return Ok(CloseSuggestionReport {
            candidates,
            approval_reason,
        });
    }

    // ONE committed unit (mutator precedent): begin → append every
    // row → ANY failure aborts (zero rows — R3 byte-invariance) →
    // commit. The duplicate-derived-id pre-check inside
    // [`chronicle::append`] is the real collision channel.
    store.begin()?;
    let result = run_suggest_unit(
        store,
        chapter_id,
        input.window,
        day,
        pass_id,
        step_seq_base,
        &candidates,
    );
    if result.is_err() {
        let _ = store.abort();
    }
    result?;
    store.commit(&commit_message(chapter_id, pass_id, step_seq_base))?;
    Ok(CloseSuggestionReport {
        candidates,
        approval_reason,
    })
}

/// The transaction body: ONE `chapter.suggest` row per candidate with
/// CONSECUTIVE step_seqs (`step_seq_base + index`). Any failure rolls
/// the whole unit back — the atomicity test drives this via the REAL
/// chronicle duplicate-id channel (mutator precedent).
fn run_suggest_unit(
    store: &Store,
    chapter_id: &EntityId,
    window: DayWindow,
    day: i64,
    pass_id: &str,
    step_seq_base: usize,
    candidates: &[SeamCandidate],
) -> Result<(), ChapterError> {
    for (index, candidate) in candidates.iter().enumerate() {
        append_suggest_record(
            store,
            chapter_id,
            window,
            day,
            pass_id,
            step_seq_base + index,
            candidate,
        )?;
    }
    Ok(())
}

/// Build + append ONE suggestion chronicle record (T9 reconcile-row
/// shape): rtype `chapter.suggest`, scope `chapter`, visibility Gm,
/// provenance Authored, day = the CALLER-SUPPLIED day (no wall clock
/// — mutator convention), payload = the candidate report VERBATIM
/// (`{chapter_id, window:{from,to}, trigger, entities, record_ids,
/// days}` — the T9 "report verbatim, not wrapped" ruling). Refusals
/// flatten into [`ChapterError::Store`] with the message verbatim
/// (fail-loud, never silent — mutator precedent).
fn append_suggest_record(
    store: &Store,
    chapter_id: &EntityId,
    window: DayWindow,
    day: i64,
    pass_id: &str,
    step_seq: usize,
    candidate: &SeamCandidate,
) -> Result<(), ChapterError> {
    let record = ChronicleRecord {
        pass_id: pass_id.to_string(),
        step_seq,
        day,
        scope: SUGGEST_SCOPE.to_string(),
        rtype: SUGGEST_RTYPE.to_string(),
        payload: suggest_payload(chapter_id, window, candidate),
        visibility: Visibility::Gm,
        provenance: Provenance::Authored,
    };
    chronicle::append(store, &record).map_err(|e| match e {
        chronicle::ChronicleError::Store(e) => ChapterError::Store(e),
        other => ChapterError::Store(StoreError::Sql(format!(
            "chronicle refused close-suggestion append for `{}`: {other}",
            chapter_id.as_str()
        ))),
    })
}

/// The candidate report payload, verbatim: the seam candidate's own
/// fields + the chapter id + the window (the T9 report-shape ruling —
/// nothing wrapped, nothing derived).
fn suggest_payload(
    chapter_id: &EntityId,
    window: DayWindow,
    candidate: &SeamCandidate,
) -> serde_json::Value {
    serde_json::json!({
        "chapter_id": chapter_id.as_str(),
        "window": { "from": window.from, "to": window.to },
        "trigger": trigger_token(candidate.trigger),
        "entities": candidate.entities.iter().map(EntityId::as_str).collect::<Vec<_>>(),
        "record_ids": candidate.record_ids,
        "days": candidate.days,
    })
}

/// Canonical candidate ordering — the SAME comparator as seams'
/// private `canonicalize` (first evidence day, entities, record ids;
/// stable sort): row order is a deterministic function of the input
/// evidence, never of snapshot ordering. Duplicated here (the seams fn
/// is module-private) so the seams core stays untouched; the
/// determinism pin covers the output.
fn canonicalize_candidates(mut candidates: Vec<SeamCandidate>) -> Vec<SeamCandidate> {
    candidates.sort_by(|a, b| {
        (
            a.days.first().copied().unwrap_or(i64::MAX),
            &a.entities,
            &a.record_ids,
        )
            .cmp(&(
                b.days.first().copied().unwrap_or(i64::MAX),
                &b.entities,
                &b.record_ids,
            ))
    });
    candidates
}

/// The commit message: derives from addressing + chapter id + the base
/// step ALONE — deterministic, no wall clock (mutator `commit_message`
/// precedent; the unit's identity is the chapter, the base is the
/// first row's step_seq).
fn commit_message(chapter_id: &EntityId, pass_id: &str, step_seq_base: usize) -> String {
    format!(
        "{SUGGEST_RTYPE} {} {}#{}",
        chapter_id.as_str(),
        pass_id,
        step_seq_base
    )
}
