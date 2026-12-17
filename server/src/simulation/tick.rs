//! Day-rollover tick driver (0010-T2): the seven-stage single-day pass
//! (§7.1: detect → pause → collect → simulate → reconcile → summarize →
//! emit) and its [`run_day_tick`] driver on the §9 spine, mirroring the
//! `run_wired_turn` driver shape (pipeline/wiring.rs:513-578).
//!
//! # Single-run design
//!
//! The driver owns everything impure — day ownership, profile
//! resolution, assembly, pre-reads, and the ONE journaled Simulation
//! call — so the pass itself is pure: [`StageFn`] stages transform the
//! [`TickContext`] and emit effects only (§2: every store/LLM read
//! rides the context). The journaled call executes driver-side at
//! step_seq 3 BEFORE the pass; the pass consumes the fixed output.
//!
//! # One chronicle row per step (HARD CONSTRAINT)
//!
//! A record's id derives `{pass_id}#{step_seq}` and the pipeline
//! executor upserts `INSERT OR REPLACE` on it, so a second row from
//! one stage would REPLACE the first. Every writing stage emits AT
//! MOST ONE row (steps 2/4/5/6); multi-row output needs multi-step
//! passes (T3).
//!
//! # Checkpoint barrier
//!
//! ONE barrier per simulated day ([`Store::checkpoint`]) at driver
//! step 8: after the pass returns Success, after `promote_turn_summary`,
//! and after the conditional `advance_day` — the pass's chronicle rows,
//! the tier-1 summary row, and the calendar advance commit as one
//! atomic day unit (§5). A failed stage never reaches the barrier.
//!
//! # Idempotency (re-run of the same pass id)
//!
//! (a) the calendar advance is skipped (replay); (b) the journaled
//! call Reinjects with zero transport calls; (c) chronicle rows are
//! replaced on `{pass_id}#{step_seq}`; (d) `promote_turn_summary`
//! skips on the content-hash gate; (e) `ensure_checkpoint` resolves
//! first ⇒ the same deterministic ref.

use std::collections::{BTreeMap, BTreeSet};

use crate::arcs::{ArcError, ArcStatus, LinkedEventRef, list_arcs};
use crate::assembly::{AssembledPrompt, AssemblyInputs};
use crate::beliefs::{Belief, beliefs_held_by_holder};
use crate::calendar::{Date, advance_day, get_current_day};
use crate::campaign::sha256_hex;
use crate::characters::list_characters;
use crate::chronicle::{
    ChronicleRecord, Provenance, RecordFilter, Visibility, append_effect, query,
};
use crate::compaction::{CompactionContext, promote_turn_summary, summary_id_for};
use crate::flow::{Effect, FlowError, Journal, ModelCallEffect, Outcome, Pass, Stage, run};
use crate::ids::EntityId;
use crate::items::{CatalogItem, OwnedItem};
use crate::llm::{LlmClient, Registry, Role};
use crate::orgs::list_orgs;
use crate::pipeline::{
    JournaledCall, PipelineCommitExecutor, PipelineError, assemble_phase, exec_journaled_call,
    resolve_role_profile, valid_pass_id,
};
use crate::prompt_config::resolve;
use crate::store::{
    CheckpointInfo, EventRecord, Store, executor::DoltStoreExecutor, list_events_scheduled_between,
};
use crate::threads::progress::parse_progress_payload;
use crate::threads::{
    ObjectiveCondition, ThreadStatus, deadline_status, list_threads, thread_clock,
};
use doltlite::Value;

use super::bookkeeping::{
    BookkeepingT8Preloads, BookkeepingWindowPreloads, bookkeeping_effective_day,
    bookkeeping_t8_preloads, bookkeeping_window_preloads, drift_insert_effects, plan_t8_fold,
    propagation_insert_effects,
};
use super::report::build_awareness_digest;
use super::{
    ArcSummary, BookkeepingInput, DriftInput, LodInputs, LodManifest, LodPlan, PropagationInput,
    ROUTED_APPLY_STEP, RoutedApplyRequest, RoutedItem, ScheduleAdjustmentReport,
    ScheduleInspectInput, SimulationError, ThreadState, ThreadSummary, ValidationGate,
    ValidationGateExecutor, WindowIncrement, anchored_entities, apply_routed_items,
    fidelity_directives, merge_routed_items, parse_tick_pass_id, plan_deadlines_clocks, plan_drift,
    plan_lod, plan_obligations, plan_propagation, plan_schedule_adjustments, protected_event_ids,
    schedule_preloads,
};

/// The future-window horizon (§2): the `future_events` preload spans
/// `[day_after+1, day_after+FLAG_HORIZON]`. T9b note: the reconcile
/// stage NO LONGER consumes it — the T9 planner rides its own pinned
/// horizon (`SCHEDULE_EVENT_HORIZON_DAYS`, schedule.rs — same value,
/// protected events INCLUDED); the preload/field stay (zero-API-removal
/// discipline, §1g). T4-style config may later own it.
const FLAG_HORIZON: i64 = 7;

/// Pass name (informational; event ids come from pass_id + step_seq).
const PASS_NAME: &str = "tick";

/// Scope segment every tick chronicle row carries (§1.2 grammar).
const TICK_SCOPE: &str = "simulation";

/// The chronicle rtype carrying thread-progress increments — mirrors
/// the private `PROGRESS_RTYPE` in threads/progress.rs verbatim (rtype
/// strings are plain constants, §3.5; the bookkeeping window pre-read
/// filters on it exactly).
const PROGRESS_RTYPE: &str = "thread.progress";

// Stage names (§7.1 fixed order; step_seq = index in the stages vector).
const DETECT_STAGE: &str = "detect";
const PAUSE_STAGE: &str = "pause";
const COLLECT_STAGE: &str = "collect";
const SIMULATE_STAGE: &str = "simulate";
const RECONCILE_STAGE: &str = "reconcile";
const SUMMARIZE_STAGE: &str = "summarize";
const EMIT_STAGE: &str = "emit";

// Step_seqs (journal keys + chronicle ids `{pass_id}#{step_seq}`).
const COLLECT_STEP: usize = 2;
const SIMULATE_STEP: usize = 3;
const RECONCILE_STEP: usize = 4;
const SUMMARIZE_STEP: usize = 5;
const EMIT_STEP: usize = 6;

/// The T9 seam inputs (0010-T9b §1g): driver-precomputed
/// schedule-inspection data riding the context so `reconcile_stage`
/// stays PURE (§2: every store read happens driver-side). The routed
/// passthrough items fold T8 consistency flags + T6 obligation/deadline
/// items + T7 drift proposals + T8 plot assessments through the SHARED
/// [`merge_routed_items`] helper (A7: flags/disposition-tracked only —
/// T13 owns apply; the sweep seam MUST wire the merge identically).
#[derive(Clone)]
pub struct T9SeamInputs {
    /// The schedule-inspection event set — the T8-pinned relevance
    /// horizon (`[window.0, window.1 + 7]`), protected events INCLUDED
    /// (the planner needs them for R1/R2 detection + player-facing
    /// marking). NOT [`TickContext::future_events`]: that preload
    /// excludes protected events and starts at `day_after+1`.
    pub events: Vec<EventRecord>,
    /// `item_owned` rows (the R3 quantity source; DAL order).
    pub owned_items: Vec<OwnedItem>,
    /// `item_catalog` rows (the resclass aggregation-key source).
    pub catalog: Vec<CatalogItem>,
    /// The protected event ids (A1 notify set — the schedule preload's
    /// read; identical to `player_agreed_events` but the planner takes
    /// it from the inspect input).
    pub protected: BTreeSet<EntityId>,
    /// The PC-attended event ids (§2c binding: events linked to ACTIVE
    /// arcs the PC participates in — a COARSE PROXY for attendance;
    /// scene-tracker presence is the T12 refinement, lod.rs:128).
    pub pc_attended: BTreeSet<EntityId>,
    /// The merged routed passthrough items, sorted by
    /// (source, source_ref, subject) — [`merge_routed_items`].
    pub routed: Vec<RoutedItem>,
}

/// The T13 seam inputs (0010-T13 §0): the driver-preloaded awareness
/// inputs the emit stage folds into its digest — the same option-(a)
/// pattern as [`T9SeamInputs`] (stage purity: every store read happens
/// driver-side; [`emit_stage`] stays PURE over the context).
#[derive(Clone)]
pub struct T13SeamInputs {
    /// The PC's belief set, driver-preloaded via
    /// `beliefs_held_by_holder(store, pc, None)` — UNFILTERED audience:
    /// the GM report row carries EVERY item tagged (§1.1 present-and-
    /// tagged, never absent); player readers filter at read time
    /// (`digest_items_for_audience`). An empty set is FINE (a PC with
    /// no beliefs ⇒ an empty digest, never an error — T-b).
    pub pc_beliefs: Vec<Belief>,
    /// Cited anchoring-conflict trace refs (`{pass_id}#{step_seq}` or
    /// the `#anchoring`-suffixed conflict-row ids). Production passes
    /// EMPTY: the tick path cannot MINT anchoring conflicts —
    /// `simulate_stage` emits ZERO chronicle rows and the validation
    /// gate fires only on simulated chronicle INSERTs whose payload
    /// carries `asserted_facts` (produced in-tree by tests only). Tests
    /// inject refs through this seam (T-h); the digest CITES them
    /// (GM-tagged, F9-lite), never duplicates them.
    pub conflict_refs: Vec<String>,
}

// --- context & report (§2/§4) ----------------------------------------------------

/// Caller-constructible context for ONE day-tick pass (§7.1). StageFn is
/// PURE (flow/stage.rs:9) — every store/LLM read happens in the driver and
/// rides the context; stages only transform and emit effects.
#[derive(Clone)]
pub struct TickContext<'a> {
    /// Validated `sim_tick_d<day>` (T1 pass_id.rs).
    pub pass_id: String,
    /// Calendar day pre-rollover (calendar/state.rs:148).
    pub day_before: i64,
    /// `day_before + 1` — injected into every downstream pass-injected
    /// param (ticket:123-125).
    pub day_after: i64,
    /// Stage reads for the T6-T8 bookkeeping; T2 stages consume only the
    /// pre-reads below.
    pub store: &'a Store,
    /// PC identity, pass-injected (T1 OQ-1 defers persistence).
    pub pc: EntityId,
    /// Pre-read `[day_before, day_after]` (store/event.rs:750).
    pub day_events: Vec<EventRecord>,
    /// Pre-read `[day_after+1, day_after+FLAG_HORIZON]`, protected
    /// category 1 (player-agreed) events already excluded driver-side
    /// (§3 reconcile: mutation needs approval, never a silent flag).
    pub future_events: Vec<EventRecord>,
    /// The journaled Simulation call's output (driver pre-fetched).
    pub simulated_output: String,
    /// The day's LOD plan (0010-T5): tier assignment + itemized
    /// manifest, computed driver-side BEFORE the pass; `emit_stage`
    /// serializes the manifest into the EMIT row's `steps` slot.
    pub lod_plan: LodPlan,
    /// Bookkeeping pre-reads (0010-T6 §4.1 B1): one state per OPEN
    /// thread — full-log clock projection + deadline status (vs
    /// `day_after`) + the effective deadline day. Driver-owned (the
    /// pass body stays pure); `list_threads` window order (by id).
    pub bookkeeping_threads: Vec<ThreadState>,
    /// Window `thread.progress` increments — the `[day_before,
    /// day_after]` INCLUSIVE window (the day-boundary convention
    /// mirrors the `day_events` preload exactly,
    /// store/event.rs:746-768). Rides the shared §3.2 contract; the
    /// T6 planners read the full-log projection instead (the log is
    /// authoritative, §5.2:863-866).
    pub window_increments: Vec<WindowIncrement>,
    /// EXISTING `(pass_id, step_seq)` chronicle keys for every
    /// chronicle-type objective condition referenced by an open thread
    /// (liveness source for the §3.3 completion check — the log is
    /// authoritative, §5.2:863-866).
    pub chronicle_keys: BTreeSet<(String, i64)>,
    /// Protected cat-1 set (player-agreed event ids) — the
    /// protected-deadline marker source (§3.3). Reuses the driver's
    /// existing protected pre-read (no second query, §4.1).
    pub player_agreed_events: BTreeSet<EntityId>,
    /// T7 seam preloads (0010-T7 §4.1/§4.2): the bookkeeping window's
    /// chronicle records (ALL rtypes), the GM-view edge list, and the
    /// convergence skip sets — read driver-side by the SHARED
    /// [`bookkeeping_window_preloads`] helper (day-unit driver, sweep,
    /// and this driver share it verbatim — B2 byte-identity). The
    /// window is the single simulated day `[day_after, day_after]`.
    pub t7: BookkeepingWindowPreloads,
    /// T8 seam preloads (0010-T8 §4.1/§4.2): the resource side (owned
    /// inventory + catalog + orgs), the plot side (arcs + characters),
    /// and the consistency side (events over the window+upcoming
    /// horizon + the merged dangling report) — read driver-side by the
    /// SHARED [`bookkeeping_t8_preloads`] helper (day-unit driver and
    /// sweep share it verbatim — B2 byte-identity). The T8 fold emits
    /// REPORT-ONLY payload keys (B1: zero domain writes).
    pub t8: BookkeepingT8Preloads,
    /// T9 seam inputs (0010-T9b §1g): the schedule-inspection
    /// preloads + the PC-attended set + the merged routed items —
    /// computed driver-side pre-pass (stage purity); `reconcile_stage`
    /// runs the PURE planner over them and serializes the report into
    /// its ONE row (§1b/§1c: flag/propose-only, zero domain writes).
    pub t9: T9SeamInputs,
    /// T13 awareness seam inputs (0010-T13 §0): the driver-preloaded PC
    /// belief set + cited anchoring-conflict refs — `emit_stage` folds
    /// them into the `sim.report` row's `digest_items`/`awareness` keys
    /// (additive: the phase-1-5 APIs stay untouched, AC11).
    pub t13: T13SeamInputs,
}

/// The phase-7 report as a RETURN value alongside the `sim.report` row
/// (§3); T5 extends it with manifest items.
#[derive(Clone, PartialEq, Debug)]
pub struct TickReport {
    /// The tick's pass id (`sim_tick_d<day>`).
    pub pass_id: String,
    /// Calendar day pre-rollover.
    pub day_before: i64,
    /// The simulated day (`day_before + 1`).
    pub day_after: i64,
    /// The checkpoint barrier output (§5): commit pointer, content
    /// hashes, deterministic ref.
    pub checkpoint: CheckpointInfo,
    /// This tick's chronicle row ids (`{pass_id}#{step}` at steps
    /// 2/4/5/6) — also the tier-1 promotion's sources.
    pub chronicle_ids: Vec<String>,
    /// The journaled Simulation call's output verbatim.
    pub simulated_output: String,
    /// True when `promote_turn_summary` wrote a tier-1 row (a re-run
    /// skips on the content-hash gate ⇒ false).
    pub promoted: bool,
    /// The day's LOD manifest (0010-T5): per-entity fidelity decisions
    /// in salience order — the same manifest that rides the EMIT row's
    /// `steps` slot (the manifest replaces the static stage-name list).
    pub manifest: LodManifest,
    /// The routed items DEFERRED by the post-pass routed apply
    /// (0010-T13 F2): subjects whose routed id touched a PROTECTED
    /// entity — never silently written (AC10's approval surface: the
    /// mid-pass `approval_reason` covers player-adjacent routed items;
    /// the deferral rides the report as DATA per the F1 disposition —
    /// window-level UI surfacing is Phase 7). Empty when nothing was
    /// routed or nothing was protected.
    pub routed_deferred: Vec<String>,
}

// --- error helpers (§9.1 named failures) -----------------------------------------

/// Driver-level named failure at the `day_tick` step. `PipelineError` is
/// closed (0009-T4 D4), so calendar/store/compaction failures ride the
/// flow-spine shape with their Display text.
fn driver_error(message: String) -> PipelineError {
    PipelineError::StageFailed(FlowError::StageFailed {
        step: "day_tick",
        message,
    })
}

/// A stage-level named failure at the given step.
fn stage_error(step: &'static str, message: String) -> FlowError {
    FlowError::StageFailed { step, message }
}

/// The in-game date for `day`, named on failure (negative day, etc.).
fn date_of(day: i64) -> Result<Date, PipelineError> {
    Date::try_from_day_number(day)
        .map_err(|e| driver_error(format!("day {day} is not a valid date: {e}")))
}

/// Render the assembled prompt for the journaled call: the non-empty
/// layer-section texts joined by blank lines (strict `is_empty` filter —
/// empty layers contribute nothing).
fn render_prompt(assembled: &AssembledPrompt) -> String {
    assembled
        .sections
        .iter()
        .map(|section| section.text.as_str())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

// --- stages (§3; step_seq = index in the pass vector) ---------------------------

/// 0 — detect: rollover detection is the pause trigger, not a record
/// (game_system.md:1398-1403). No effects; the driver pre-read the days,
/// the stage pins the invariant (defensive: the driver validates too).
fn detect_stage<'a>(ctx: &TickContext<'a>) -> Result<(TickContext<'a>, Vec<Effect>), FlowError> {
    if ctx.day_after <= ctx.day_before {
        return Err(stage_error(
            DETECT_STAGE,
            format!(
                "day_after {} is not after day_before {}",
                ctx.day_after, ctx.day_before
            ),
        ));
    }
    Ok((ctx.clone(), Vec::new()))
}

/// 1 — pause: a PURE MARKER in T2 (§4.1: the pause is driver-level
/// orchestration semantics that temporally precedes the tick pass). No
/// effects. T9b note: the first RequestApproval does NOT land here —
/// the reconcile stage emits it as ITS last effect (§1e/§1c; the pause
/// is a driver-level signal, not a stage marker).
fn pause_stage<'a>(ctx: &TickContext<'a>) -> Result<(TickContext<'a>, Vec<Effect>), FlowError> {
    Ok((ctx.clone(), Vec::new()))
}

/// Build one chronicle row effect for a tick stage (the one-row-per-step
/// constraint, §3). Validation runs inside [`append_effect`]; a rejected
/// record is a named stage failure.
fn tick_row_effect(
    ctx: &TickContext<'_>,
    step_seq: usize,
    rtype: &str,
    payload: serde_json::Value,
    provenance: Provenance,
    step: &'static str,
) -> Result<Effect, FlowError> {
    let record = ChronicleRecord {
        pass_id: ctx.pass_id.clone(),
        step_seq,
        day: ctx.day_after,
        scope: TICK_SCOPE.to_string(),
        rtype: rtype.to_string(),
        payload,
        visibility: Visibility::Gm,
        provenance,
    };
    append_effect(&record).map_err(|e| stage_error(step, format!("chronicle row: {e}")))
}

/// 2 — collect: the day boundary + its event window. ONE row — rtype
/// `sim.day_start`, payload `{day_before, day_after, event_ids,
/// bookkeeping}`, provenance Authored (§6: derived deterministically
/// from stored data, no model), day = `day_after`. The T6-T8
/// deterministic-delta passes consume this boundary record (seam, §3).
/// The `bookkeeping` key (0010-T6 §3.5, T5 manifest precedent — no new
/// stage, no step renumbering) folds the itemized reports under the
/// shared pure planners on the driver-preloaded inputs: the T6 pair
/// (`deadlines_clocks`/`obligations`) plus the T7 pair
/// (`propagation`/`drift`, 0010-T7 §4.2 — additive keys).
fn collect_stage<'a>(ctx: &TickContext<'a>) -> Result<(TickContext<'a>, Vec<Effect>), FlowError> {
    let event_ids = ctx
        .day_events
        .iter()
        .map(|event| event.event_id.as_str().to_string())
        .collect::<Vec<_>>();
    // §3.2 shared input contract: the window events ride the shape
    // (built from the `day_events` pre-read); the T6 checks consume the
    // derived full-log projections + `chronicle_keys`, so the slice is
    // an invariant carrier, not a stage read.
    let window_event_ids = ctx
        .day_events
        .iter()
        .map(|event| event.event_id.clone())
        .collect::<Vec<_>>();
    let input = BookkeepingInput {
        day_before: ctx.day_before,
        day_after: ctx.day_after,
        event_ids: &window_event_ids,
        threads: &ctx.bookkeeping_threads,
        window_increments: &ctx.window_increments,
        chronicle_keys: &ctx.chronicle_keys,
        player_agreed_events: &ctx.player_agreed_events,
    };
    let deadlines_clocks_report = plan_deadlines_clocks(&input);
    let obligations_report = plan_obligations(&input);
    // T8 seam (0010-T8 §4.2): the SAME `bookkeeping` key grows
    // `resource_drift`/`plot_review`/`consistency` (additive — no new
    // stage, no step renumbering). Window = the single simulated day
    // `[day_after, day_after]` — pinned IDENTICAL in the day-unit
    // driver so the B2 byte-identity holds. B1: the T8 reports are
    // REPORT-ONLY inputs — NO insert effects ride this stage for them
    // (T9/GM disposition owns the domain writes). B4: the plot
    // review's T6 inputs are the SAME report values computed above
    // (the shared [`plan_t8_fold`] takes them by reference — no second
    // derivation).
    let t8_fold = plan_t8_fold(
        &ctx.t8,
        &ctx.t7.window_records,
        &ctx.bookkeeping_threads,
        &ctx.pc,
        (ctx.day_after, ctx.day_after),
        &deadlines_clocks_report,
        &obligations_report,
    );
    let deadlines_clocks = serde_json::to_value(&deadlines_clocks_report)
        .map_err(|e| stage_error(COLLECT_STAGE, format!("bookkeeping report: {e}")))?;
    let obligations = serde_json::to_value(&obligations_report)
        .map_err(|e| stage_error(COLLECT_STAGE, format!("bookkeeping report: {e}")))?;
    // T7 seam (0010-T7 §4.2): the SAME `bookkeeping` key grows
    // `propagation`/`drift` (additive — no new stage, no step
    // renumbering). Window = the single simulated day `[day_after,
    // day_after]` (§4.2's `[day_before+1, day_after]` collapses since
    // `day_after = day_before + 1`) — pinned IDENTICAL in the day-unit
    // driver so the B2 byte-identity holds. The planned appends
    // materialize as effect-channel inserts from the SAME stage (§3.6:
    // they stage in the pass txn and commit at the checkpoint barrier).
    let window_scopes: BTreeSet<String> = ctx
        .t7
        .window_records
        .iter()
        .map(|record| record.scope.clone())
        .collect();
    let propagation = plan_propagation(&PropagationInput {
        window_records: &ctx.t7.window_records,
        edges: &ctx.t7.edges,
        existing: &ctx.t7.existing,
        pc: &ctx.pc,
    });
    let drift = plan_drift(&DriftInput {
        edges: &ctx.t7.edges,
        window_scopes: &window_scopes,
        existing_evolution: &ctx.t7.existing_evolution,
        existing_drift: &ctx.t7.existing_drift,
        pc: &ctx.pc,
        day_after: ctx.day_after,
    });
    let propagation_json = serde_json::to_value(&propagation)
        .map_err(|e| stage_error(COLLECT_STAGE, format!("bookkeeping report: {e}")))?;
    let drift_json = serde_json::to_value(&drift)
        .map_err(|e| stage_error(COLLECT_STAGE, format!("bookkeeping report: {e}")))?;
    let resource_drift_json = serde_json::to_value(&t8_fold.resource_drift)
        .map_err(|e| stage_error(COLLECT_STAGE, format!("bookkeeping report: {e}")))?;
    let plot_review_json = serde_json::to_value(&t8_fold.plot_review)
        .map_err(|e| stage_error(COLLECT_STAGE, format!("bookkeeping report: {e}")))?;
    let consistency_json = serde_json::to_value(&t8_fold.consistency)
        .map_err(|e| stage_error(COLLECT_STAGE, format!("bookkeeping report: {e}")))?;
    let payload = serde_json::json!({
        "day_before": ctx.day_before,
        "day_after": ctx.day_after,
        "event_ids": event_ids,
        "bookkeeping": {
            "deadlines_clocks": deadlines_clocks,
            "obligations": obligations,
            "propagation": propagation_json,
            "drift": drift_json,
            "resource_drift": resource_drift_json,
            "plot_review": plot_review_json,
            "consistency": consistency_json,
        },
    });
    let effect = tick_row_effect(
        ctx,
        COLLECT_STEP,
        "sim.day_start",
        payload,
        Provenance::Authored,
        COLLECT_STAGE,
    )?;
    let mut effects = vec![effect];
    effects.extend(propagation_insert_effects(&propagation));
    effects.extend(drift_insert_effects(&drift));
    Ok((ctx.clone(), effects))
}

/// 3 — simulate: consumes the driver pre-fetched `simulated_output`
/// (the ONE journaled call, §4). No effects — the journal record
/// `{pass_id, step_seq, profile_id, input_hash, output, model}` keyed at
/// step 3 IS the audit trail (flow/journal.rs:28-43). Defensive: empty
/// output is a named stage failure (pipeline summary-stage precedent,
/// wiring.rs:555-557).
fn simulate_stage<'a>(ctx: &TickContext<'a>) -> Result<(TickContext<'a>, Vec<Effect>), FlowError> {
    if ctx.simulated_output.trim().is_empty() {
        return Err(stage_error(
            SIMULATE_STAGE,
            "simulation output is empty".to_string(),
        ));
    }
    Ok((ctx.clone(), Vec::new()))
}

/// 4 — reconcile: the schedule-adjustment seam (0010-T9b §1b/§1c).
/// ONE row — rtype `sim.flag` (T2's rtype; placeholder payload → the
/// report payload, §3.7 forced pin), provenance Authored, day =
/// `day_after`. The driver-preloaded T9 inputs (§1g) feed the PURE
/// planner; the report is FLAG/PROPOSE-ONLY (A1: notify, not gate —
/// ZERO domain writes; apply is caller-driven via
/// `apply_schedule_adjustment`). `RequestApproval` rides LAST iff a
/// player-facing item is pending (§1e): the runner pauses after it
/// (effects following it in the step drop — flow/effect.rs:29-36).
fn reconcile_stage<'a>(ctx: &TickContext<'a>) -> Result<(TickContext<'a>, Vec<Effect>), FlowError> {
    let t9 = &ctx.t9;
    let input = ScheduleInspectInput {
        events: &t9.events,
        owned_items: &t9.owned_items,
        catalog: &t9.catalog,
        protected: &t9.protected,
        pc_attended: &t9.pc_attended,
        // §1g: the tick's PINNED window is the single simulated day.
        window: (ctx.day_after, ctx.day_after),
        day: ctx.day_after,
    };
    let mut report = plan_schedule_adjustments(&input);
    // A7 passthrough: the planner leaves `routed` EMPTY — the driver
    // folded the merged items (§1g); the stage injects them verbatim.
    report.routed = t9.routed.clone();
    let payload = serde_json::to_value(&report)
        .map_err(|e| stage_error(RECONCILE_STAGE, format!("schedule report: {e}")))?;
    let effect = tick_row_effect(
        ctx,
        RECONCILE_STEP,
        "sim.flag",
        payload,
        Provenance::Authored,
        RECONCILE_STAGE,
    )?;
    let mut effects = vec![effect];
    // §1e: notify iff a player-facing item is pending — flags/proposals
    // carry `player_facing`, routed items `player_adjacent` (the T9a
    // markings; membership is NOT re-derived here). ALWAYS the LAST
    // effect (the runner pauses immediately after it).
    if let Some(reason) = approval_reason(&report) {
        effects.push(Effect::RequestApproval { reason });
    }
    Ok((ctx.clone(), effects))
}

/// The §1e notify reason: a deterministic static template naming the
/// affected ids (sorted, deduped — BTreeSet iteration; no wall clock,
/// no model). `None` when NO player-facing item is pending (⇒ no
/// RequestApproval ⇒ no pause). `pub(crate)` (0010-T9b S2): the sweep's
/// T9 stage reuses THIS fn verbatim — tick + sweep wire the §1e rule
/// identically (brief §4.1 "driver calls it identically").
pub(crate) fn approval_reason(report: &ScheduleAdjustmentReport) -> Option<String> {
    let mut ids: BTreeSet<String> = BTreeSet::new();
    for flag in &report.flags {
        if flag.player_facing {
            ids.insert(flag.target.clone());
        }
    }
    for proposal in &report.proposals {
        if proposal.player_facing {
            ids.insert(proposal.target.clone());
        }
    }
    for item in &report.routed {
        if item.player_adjacent {
            ids.insert(item.subject.clone());
        }
    }
    if ids.is_empty() {
        return None;
    }
    Some(format!(
        "player-facing schedule adjustments pending approval: {}",
        ids.into_iter().collect::<Vec<_>>().join(", ")
    ))
}

/// The PC-attended event set (§2c binding): events linked to any
/// ACTIVE arc the PC participates in. Arc participation is a COARSE
/// PROXY (membership ≠ scheduled attendance on a day) — the recorded
/// binding; scene-tracker presence is the T12 refinement (lod.rs:128).
/// `list_arcs(None)` is DAL-deterministic (ORDER BY id); the set
/// dedupes. Status filter CHOICE: `Active` only (Proposed = not yet
/// live; Resolved/Abandoned = past storylines) — recorded per §2c.
/// `pub(crate)` (0010-T9b S2): the sweep driver reuses THIS binding
/// verbatim — tick + sweep share the recorded §2c source.
pub(crate) fn pc_attended_events(
    store: &Store,
    pc: &EntityId,
) -> Result<BTreeSet<EntityId>, ArcError> {
    let mut attended = BTreeSet::new();
    for arc in list_arcs(store, None)? {
        if arc.status != ArcStatus::Active || !arc.participants.contains(pc) {
            continue;
        }
        for reference in &arc.linked_events {
            if let LinkedEventRef::Event(id) = reference {
                attended.insert(id.clone());
            }
        }
    }
    Ok(attended)
}

/// 5 — summarize: the daily summary. ONE row — rtype `sim.summary`,
/// payload `{daily_summary}` = the model output VERBATIM, provenance
/// Simulated (§6). The tier-1 PROMOTION itself is driver-owned after the
/// pass via `promote_turn_summary` (content-hash idempotent; sources are
/// this tick's `{pass_id}#{step}` row ids).
fn summarize_stage<'a>(ctx: &TickContext<'a>) -> Result<(TickContext<'a>, Vec<Effect>), FlowError> {
    let payload = serde_json::json!({
        "daily_summary": ctx.simulated_output,
    });
    let effect = tick_row_effect(
        ctx,
        SUMMARIZE_STEP,
        "sim.summary",
        payload,
        Provenance::Simulated,
        SUMMARIZE_STAGE,
    )?;
    Ok((ctx.clone(), vec![effect]))
}

/// 6 — emit: the GM-side report. ONE row — rtype `sim.report`, payload
/// `{steps, digest_items, awareness}`, visibility Gm (§3), provenance
/// Simulated. `steps` is the T5 manifest-items slot (the manifest
/// replaces the static stage-name list). `digest_items`/`awareness` are
/// the T13 awareness digest ([`build_awareness_digest`]): the
/// driver-preloaded PC beliefs + cited anchoring-conflict refs folded
/// into visibility-tagged chronicle-trace citations. The row carries
/// the FULL (GM-audience) item set — player readers filter at read time
/// via `digest_items_for_audience` (§1.1 present-and-tagged, never
/// absent; AC9).
fn emit_stage<'a>(ctx: &TickContext<'a>) -> Result<(TickContext<'a>, Vec<Effect>), FlowError> {
    let digest =
        build_awareness_digest(&ctx.t13.pc_beliefs, &ctx.t13.conflict_refs, Visibility::Gm);
    let payload = serde_json::json!({
        "steps": ctx.lod_plan.manifest,
        "digest_items": digest.items,
        "awareness": digest.awareness,
    });
    let effect = tick_row_effect(
        ctx,
        EMIT_STEP,
        "sim.report",
        payload,
        Provenance::Simulated,
        EMIT_STAGE,
    )?;
    Ok((ctx.clone(), vec![effect]))
}

/// Assemble the tick pass (§3): stage order pins the §7.1 user-confirmed
/// ordering (detection first, game_system.md:1397-1399); `step_seq` =
/// index in the stages vector. Later tickets split/insert stage bodies
/// without reworking this builder (T5 LOD, T6-T8 bookkeeping, T9
/// reconcile, T12 anchoring).
pub fn tick_pass<'a>() -> Pass<TickContext<'a>> {
    Pass {
        name: PASS_NAME,
        stages: vec![
            Stage {
                name: DETECT_STAGE,
                run: detect_stage,
            },
            Stage {
                name: PAUSE_STAGE,
                run: pause_stage,
            },
            Stage {
                name: COLLECT_STAGE,
                run: collect_stage,
            },
            Stage {
                name: SIMULATE_STAGE,
                run: simulate_stage,
            },
            Stage {
                name: RECONCILE_STAGE,
                run: reconcile_stage,
            },
            Stage {
                name: SUMMARIZE_STAGE,
                run: summarize_stage,
            },
            Stage {
                name: EMIT_STAGE,
                run: emit_stage,
            },
        ],
    }
}

// --- driver (§4; the §9 spine mirrors run_wired_turn) ----------------------------

/// One simulated in-game day (§7.1). Day-OWNING: reads calendar_state,
/// advances it, injects the new day into every pass-injected param.
///
/// Driver sequence (§4, order forced by data deps): validate + day
/// ownership → profile resolution BEFORE any transport → assembly →
/// pre-reads → the ONE journaled Simulation call (step_seq 3) → run the
/// pass ONCE → promote the tier-1 summary → the checkpoint barrier
/// (§5 — reached ONLY on `Outcome::Success`, so a failed stage never
/// commits). Re-run of the same pass id is idempotent: the advance is
/// skipped, the journaled call Reinjects (zero transport), chronicle rows
/// replace on `{pass_id}#{step_seq}`, promotion skips on the content-hash
/// gate, and `ensure_checkpoint` resolves the same deterministic ref.
///
/// # Errors
///
/// Named failures only (closed [`PipelineError`]):
/// [`PipelineError::PassIdInvalid`] for a malformed pass id;
/// [`PipelineError::StageFailed`] for a day gap (carrying the
/// [`SimulationError::DayGap`] text), uninitialized play state, profile
/// resolution, assembly/pre-read failures, pass failure or pause,
/// promotion, the calendar advance, or the barrier.
// 9 params per the §4 driver surface (brief-pinned signature); the
// threads/arcs dal `too_many_arguments` precedent.
#[allow(clippy::too_many_arguments)]
pub async fn run_day_tick(
    store: &Store,
    client: &LlmClient,
    journal: &Journal,
    registry: &Registry,
    pass_id: &str,
    config_name: &str,
    pc: &EntityId,
    rules: &str,
    pc_state: &str,
) -> Result<TickReport, PipelineError> {
    // 1. Validate + day ownership (§4 step 1).
    if !valid_pass_id(pass_id) {
        return Err(PipelineError::PassIdInvalid(pass_id.to_string()));
    }
    let day_after = parse_tick_pass_id(pass_id)
        .map_err(|_| PipelineError::PassIdInvalid(pass_id.to_string()))?;
    let current = get_current_day(store)
        .map_err(|e| driver_error(format!("calendar state: {e}")))?
        .ok_or_else(|| {
            driver_error("play state is uninitialized; call init_play_state first".to_string())
        })?;
    // First run (`current + 1 == day`) advances; a replay (calendar
    // already at the tick's day) does NOT advance twice. Catch-up
    // windows are T3's (game_system.md:1435-1441).
    let (day_before, advance) = if current.checked_add(1) == Some(day_after) {
        (current, true)
    } else if current == day_after {
        (day_after - 1, false)
    } else {
        return Err(driver_error(
            SimulationError::DayGap {
                current,
                target: day_after,
            }
            .to_string(),
        ));
    };

    // 2. Profile resolution BEFORE any transport (named ProfileUnresolved
    //    refusal, never a silent fallback — wiring.rs:536-537 pattern).
    let (profile_id, model) = resolve_role_profile(store, registry, config_name, Role::Simulation)?;

    // 2b. LOD planning (0010-T5 §4): build the world snapshot, resolve
    //     the Simulation template (content_hash binding + budget), and
    //     plan the day BEFORE assembly — the per-entity fidelity
    //     directives fold into the `rules` slot VALUE (OQ-1 option (a),
    //     adjudicated 2026-12-14), so the journaled call sees the
    //     folded prompt. Every read is a deterministic DAL window
    //     (ORDER BY id); deadline statuses are computed against the
    //     INJECTED day (no wall clock).
    let template = resolve(store, config_name, Role::Simulation)
        .map_err(|e| driver_error(format!("prompt-template resolution: {e}")))?;
    let characters = list_characters(store, None, None)
        .map_err(|e| driver_error(format!("character pre-read: {e}")))?
        .into_iter()
        .map(|character| character.id)
        .collect();
    let orgs = list_orgs(store, None)
        .map_err(|e| driver_error(format!("org pre-read: {e}")))?
        .into_iter()
        .map(|org| org.id)
        .collect();
    let mut threads = Vec::new();
    for thread in
        list_threads(store, None).map_err(|e| driver_error(format!("thread pre-read: {e}")))?
    {
        let clock = thread_clock(store, &thread.id)
            .map_err(|e| driver_error(format!("thread clock: {e}")))?;
        let deadline = deadline_status(store, &thread.id, day_after)
            .map_err(|e| driver_error(format!("deadline status: {e}")))?;
        // Open obligation (§7.5:1656-1658): Open AND carrying objective
        // conditions (folded driver-side per lod.rs ThreadSummary).
        let open_objectives = thread.status == ThreadStatus::Open && !thread.objective.is_empty();
        threads.push(ThreadSummary {
            id: thread.id,
            participants: thread.participants,
            status: thread.status,
            clock_filled: clock.filled,
            clock_size: clock.size,
            open_objectives,
            deadline,
        });
    }
    let arcs = list_arcs(store, None)
        .map_err(|e| driver_error(format!("arc pre-read: {e}")))?
        .into_iter()
        .map(|arc| ArcSummary {
            id: arc.id,
            status: arc.status,
        })
        .collect();
    // T12 anchoring (P5: one resolver, two consumers — the LOD planner
    // and the validation gate share ONE anchored_entities output).
    let anchored_set = anchored_entities(store, pc, day_after)
        .map_err(|e| driver_error(format!("anchoring pre-read: {e}")))?;
    let lod_inputs = LodInputs {
        pc: pc.clone(),
        day: day_after,
        profile_binding: template.content_hash.clone(),
        characters,
        orgs,
        threads,
        arcs,
        // T12 anchoring (lod.rs LodInputs.anchored): the §7.6:1687-1689
        // anchored set, derived per the §8.1 ruling from existing
        // PC-incident data + the day's scene-tracker presence (P5: one
        // resolver, two consumers — the validation gate consumes the
        // same fn's output).
        anchored: anchored_set.iter().cloned().collect(),
        player_agreed: protected_event_ids(store)
            .map_err(|e| driver_error(format!("protected-event pre-read: {e}")))?
            .into_iter()
            .collect(),
    };
    let lod_plan = plan_lod(&lod_inputs, &template.simulation_budget);
    let directives = fidelity_directives(&lod_plan);

    // 3. Assembly (writes NOTHING — wiring.rs:448-449). The Simulation
    //    template fills `[rules, calendar_date, pc_state]`;
    //    `calendar_date` fills automatically from `inputs.day`.
    let mut slot_values = BTreeMap::new();
    // OQ-1 option (a): the LOD fidelity directives fold into the rules
    // slot VALUE — appended after the existing rules text, only when
    // non-empty. Zero config/vocab change (SLOT_VOCABULARY stays
    // closed — the T2 D-5 guardrail).
    let mut rules_slot = rules.to_string();
    if !directives.is_empty() {
        if !rules_slot.is_empty() && !rules_slot.ends_with('\n') {
            rules_slot.push('\n');
        }
        rules_slot.push_str(&directives);
    }
    slot_values.insert("rules".to_string(), rules_slot);
    slot_values.insert("pc_state".to_string(), pc_state.to_string());
    let assembled = assemble_phase(
        store,
        pass_id,
        AssemblyInputs {
            config_name: config_name.to_string(),
            role: Role::Simulation,
            audience: Visibility::Gm,
            day: day_after,
            scope: None,
            slot_values,
            queued_tracker: None,
            authoritative: Vec::new(),
            recall_items: Vec::new(),
        },
    )?;

    // 4. Pre-reads (deterministic DAL windows, store/event.rs:750). The
    //    protected cat-1 exclusion is DRIVER-side (§2: T2 stages consume
    //    only the pre-reads — stage purity): player-agreed events never
    //    land in the reconcile flag list (mutation needs approval).
    let day_before_date = date_of(day_before)?;
    let day_after_date = date_of(day_after)?;
    let next_day = day_after
        .checked_add(1)
        .ok_or_else(|| driver_error(format!("day {day_after} has no successor")))?;
    let horizon_day = day_after.checked_add(FLAG_HORIZON).ok_or_else(|| {
        driver_error(format!(
            "future-window horizon overflows past day {day_after}"
        ))
    })?;
    let next_day_date = date_of(next_day)?;
    let horizon_date = date_of(horizon_day)?;
    let day_events = list_events_scheduled_between(store, day_before_date, day_after_date)
        .map_err(|e| driver_error(format!("day-event pre-read: {e}")))?;
    let mut future_events = list_events_scheduled_between(store, next_day_date, horizon_date)
        .map_err(|e| driver_error(format!("future-event pre-read: {e}")))?;
    let protected = protected_event_ids(store)
        .map_err(|e| driver_error(format!("protected-event pre-read: {e}")))?;
    future_events.retain(|event| !protected.contains(&event.event_id));

    // 4b. Bookkeeping pre-reads (0010-T6 §4.1 B1, T5 block-2b
    //    precedent): driver-owned and impure — the pass body stays pure
    //    (§2: store reads ride the context). ONE state per OPEN thread
    //    (`list_threads` order: by id — deterministic): full-log clock
    //    projection + deadline status (vs `day_after`) + the effective
    //    deadline day; the `[day_before, day_after]` INCLUSIVE
    //    `thread.progress` window (the boundary convention MIRRORS the
    //    day_events preload exactly, store/event.rs:746-768 — pinned by
    //    the seam boundary test); the existing-chronicle key set for
    //    referenced objective conditions (targeted ordered queries);
    //    and the cat-1 protected set — reusing the pre-read above (no
    //    second query).
    let mut bookkeeping_threads = Vec::new();
    for thread in
        list_threads(store, None).map_err(|e| driver_error(format!("thread pre-read: {e}")))?
    {
        if thread.status != ThreadStatus::Open {
            continue;
        }
        let clock = thread_clock(store, &thread.id)
            .map_err(|e| driver_error(format!("thread clock: {e}")))?;
        let deadline = deadline_status(store, &thread.id, day_after)
            .map_err(|e| driver_error(format!("deadline status: {e}")))?;
        let deadline_effective_day = bookkeeping_effective_day(store, "day_tick", &thread)?;
        bookkeeping_threads.push(ThreadState {
            thread,
            clock,
            deadline,
            deadline_effective_day,
        });
    }
    // The window's progress increments, grouped per thread in log order
    // (query() ORDER BY day, pass_id, step_seq — deterministic; the
    // shared strict parser refuses corrupt payloads, never skips).
    let progress_rows = query(
        store,
        &RecordFilter {
            day_range: Some((day_before, day_after)),
            rtype: Some(PROGRESS_RTYPE.to_string()),
            ..Default::default()
        },
        None,
    )
    .map_err(|e| driver_error(format!("progress-window pre-read: {e}")))?;
    let mut window_map: BTreeMap<EntityId, WindowIncrement> = BTreeMap::new();
    for row in progress_rows {
        let increment = parse_progress_payload(&row.payload)
            .map_err(|e| driver_error(format!("progress-window payload: {e}")))?;
        let entry = window_map
            .entry(increment.thread.clone())
            .or_insert_with(|| WindowIncrement {
                thread: increment.thread.clone(),
                net_segments: 0,
                record_ids: Vec::new(),
            });
        entry.net_segments += increment.segments;
        entry
            .record_ids
            .push(format!("{}#{}", row.pass_id, row.step_seq));
    }
    let window_increments: Vec<WindowIncrement> = window_map.into_values().collect();
    // Chronicle keys referenced by open threads' objective conditions —
    // existence-checked with targeted ordered queries (the log is
    // authoritative, §5.2:863-866; §3.3 completion liveness source).
    let mut referenced: BTreeSet<(String, i64)> = BTreeSet::new();
    for state in &bookkeeping_threads {
        for condition in &state.thread.objective {
            if let ObjectiveCondition::Chronicle { pass_id, step_seq } = condition {
                referenced.insert((pass_id.clone(), *step_seq));
            }
        }
    }
    let mut chronicle_keys: BTreeSet<(String, i64)> = BTreeSet::new();
    for (pass_id, step_seq) in &referenced {
        let rows = store
            .query(
                "SELECT id FROM chronicle WHERE pass_id = ? AND step_seq = ?",
                &[Value::Text(pass_id.clone()), Value::Integer(*step_seq)],
            )
            .map_err(|e| driver_error(format!("chronicle-key pre-read: {e}")))?;
        if !rows.is_empty() {
            chronicle_keys.insert((pass_id.clone(), *step_seq));
        }
    }

    // 5. ONE journaled call (driver-side, step_seq 3 — the single-run
    //    design, §4). Replay identity keys on content hashes, never commit
    //    hashes (game_system.md:1428-1429): Reinject returns the recorded
    //    output verbatim with ZERO transport calls.
    let prompt = render_prompt(&assembled);
    let call = ModelCallEffect {
        profile_id,
        input_hash: sha256_hex(prompt.as_bytes()),
        model,
    };
    let simulated_output = exec_journaled_call(
        journal,
        client,
        registry,
        &JournaledCall {
            pass_id,
            step_seq: SIMULATE_STEP,
            role: Role::Simulation,
            prompt: &prompt,
            call: &call,
        },
    )
    .await?;

    // 6. Run the pass ONCE with `simulated_output` fixed (single-run, not
    //    the turn pipeline's two-run shape — §4). The executor never rides
    //    the context: a fresh DoltStoreExecutor + PipelineCommitExecutor
    //    wraps the store per pass run (wiring.rs:546-547 pattern).
    // The report's manifest rides a clone: `lod_plan` moves into the
    // context (the emit stage needs it) and the pass run consumes the
    // context.
    let manifest = lod_plan.manifest.clone();
    // T7 seam preloads (0010-T7 §4.1/§4.2): the SHARED window pre-read
    // helper over the single simulated day `[day_after, day_after]` —
    // the same helper the day-unit driver and the sweep use (B2
    // byte-identity). Driver-side, pre-pass: the window reflects the
    // committed log; this tick's rows land at the checkpoint barrier.
    let t7 = bookkeeping_window_preloads(store, "day_tick", (day_after, day_after), pass_id)
        .map_err(|e| driver_error(format!("bookkeeping pre-read: {e}")))?;
    // T8 seam preloads (0010-T8 §4.1/§4.2): the SHARED T8 pre-read
    // helper over the single simulated day `[day_after, day_after]` —
    // the same helper the day-unit driver and the sweep use (B2
    // byte-identity). Driver-side, pre-pass: the inputs reflect the
    // committed state; this tick's rows land at the checkpoint barrier.
    let t8 = bookkeeping_t8_preloads(store, "day_tick", (day_after, day_after))
        .map_err(|e| driver_error(format!("bookkeeping pre-read: {e}")))?;
    // T9 seam inputs (0010-T9b §1g option (a)): driver-precomputed
    // schedule-inspection preloads + the PC-attended set (§2c) + the
    // merged routed passthrough items — stage purity keeps reconcile
    // pure over the context. The routed inputs REPLAY collect_stage's
    // PURE T6/T7/T8 plan calls over the SAME preloads/window (pinned
    // option: duplicate pure computation — outputs byte-identical).
    let schedule = schedule_preloads(store, (day_after, day_after))
        .map_err(|e| driver_error(format!("schedule pre-read: {e}")))?;
    let pc_attended = pc_attended_events(store, pc)
        .map_err(|e| driver_error(format!("pc-attended arc read: {e}")))?;
    let window_event_ids: Vec<EntityId> = day_events
        .iter()
        .map(|event| event.event_id.clone())
        .collect();
    let bk_input = BookkeepingInput {
        day_before,
        day_after,
        event_ids: &window_event_ids,
        threads: &bookkeeping_threads,
        window_increments: &window_increments,
        chronicle_keys: &chronicle_keys,
        player_agreed_events: &protected,
    };
    let deadlines_clocks_report = plan_deadlines_clocks(&bk_input);
    let obligations_report = plan_obligations(&bk_input);
    let t8_fold = plan_t8_fold(
        &t8,
        &t7.window_records,
        &bookkeeping_threads,
        pc,
        (day_after, day_after),
        &deadlines_clocks_report,
        &obligations_report,
    );
    let window_scopes: BTreeSet<String> = t7
        .window_records
        .iter()
        .map(|record| record.scope.clone())
        .collect();
    let drift = plan_drift(&DriftInput {
        edges: &t7.edges,
        window_scopes: &window_scopes,
        existing_evolution: &t7.existing_evolution,
        existing_drift: &t7.existing_drift,
        pc,
        day_after,
    });
    let routed = merge_routed_items(
        &t8_fold.consistency.flags,
        &obligations_report.items,
        &deadlines_clocks_report.items,
        &drift.proposals,
        &t8_fold.plot_review.assessments,
    );
    // T13 awareness preload (0010-T13 §0): the PC's belief set —
    // UNFILTERED audience (the GM report row carries every item tagged,
    // §1.1 present-and-tagged; player readers filter at read time). A
    // non `char`/`org` PC domain fails HERE, named (BadHolder
    // passthrough — T-b); an empty belief set is fine (empty digest).
    let pc_beliefs = beliefs_held_by_holder(store, pc, None)
        .map_err(|e| driver_error(format!("pc-belief pre-read: {e}")))?;
    // T13 F2: capture the routed items + the protected id set for the
    // post-pass routed apply — the context moves into `run`, and the
    // apply is driver-owned post-pass work that runs ONLY on Success
    // (the Paused/Failed arms return above — §9.2 item 2).
    let routed_for_apply = routed.clone();
    let protected_for_apply = protected.clone();
    let ctx = TickContext {
        pass_id: pass_id.to_string(),
        day_before,
        day_after,
        store,
        pc: pc.clone(),
        day_events,
        future_events,
        simulated_output: simulated_output.clone(),
        lod_plan,
        bookkeeping_threads,
        window_increments,
        chronicle_keys,
        player_agreed_events: protected,
        t7,
        t8,
        t9: T9SeamInputs {
            events: schedule.events,
            owned_items: schedule.owned_items,
            catalog: schedule.catalog,
            protected: schedule.protected,
            pc_attended,
            routed,
        },
        // T13: production passes NO conflict refs — the tick path cannot
        // mint anchoring conflicts (the validation gate fires only on
        // simulated chronicle INSERTs carrying `asserted_facts`, and
        // `simulate_stage` emits zero chronicle rows); tests inject
        // refs through this seam (T-h).
        t13: T13SeamInputs {
            pc_beliefs,
            conflict_refs: Vec::new(),
        },
    };
    // T12 S2: the validation gate wraps the commit executor (F2a:
    // gated writes never reach the pipeline's state commit).
    let gate = ValidationGate::preload(store, anchored_set.clone(), day_after)
        .map_err(|e| driver_error(format!("anchoring gate preload: {e}")))?;
    let mut dolt = DoltStoreExecutor::new(store);
    let commit = PipelineCommitExecutor::new(&mut dolt);
    let mut executor = ValidationGateExecutor::new(commit, gate);
    // The pass runs; the Success arm additionally performs the T13 F2
    // post-pass routed apply — the match yields the deferred subjects
    // (the Failed/Paused arms return before any apply, §9.2 item 2).
    let routed_deferred = match run(&tick_pass(), pass_id, ctx, &mut executor) {
        Outcome::Success { .. } => {
            // T13 F2 post-pass routed apply (BEFORE the tier-1
            // promotion): the merged routed items commit as ONE unit —
            // revalidated against live state, protected targets DEFER
            // to the approval surface (never a silent write, AC10).
            let request = RoutedApplyRequest {
                pass_id: pass_id.to_string(),
                step_seq: ROUTED_APPLY_STEP,
                day: day_after,
                provenance: Provenance::Authored,
                items: routed_for_apply,
                protected: protected_for_apply,
            };
            let outcome = apply_routed_items(store, &request)
                .map_err(|e| driver_error(format!("routed apply: {e}")))?;
            outcome.deferred
        }
        Outcome::Failed(f) => return Err(PipelineError::StageFailed(f.error)),
        // T9b: REACHABLE since the reconcile stage can emit
        // RequestApproval (player-facing items pending — §1e). The
        // named Paused error terminates the invocation: pause = signal,
        // not gate (§3b pinned — the checkpoint barrier below never
        // runs: no versioning commit, no checkpoint ref, no calendar
        // advance; re-invocation is idempotent and apply is
        // caller-driven). NB: pre-pause chronicle rows remain visible
        // WHEN the wiring upsert path autocommits them — i.e. when no
        // open absorbing txn exists (wiring.rs; §3b correction in the
        // T9b findings); in a day-fold world that emits domain inserts
        // the rows stay working-set-only until the txn resolves. Both
        // behaviors are pinned in the t7/t8 seam tests.
        Outcome::Paused { resume_step, .. } => {
            return Err(driver_error(format!("pass paused at step {resume_step}")));
        }
    };

    // 7. Tier-1 promotion (driver-owned, AFTER the pass). The summary text
    //    is the simulation output verbatim; the sources are this tick's
    //    chronicle row ids. Content-hash idempotent: a re-run skips (⇒
    //    `promoted: false`).
    let chronicle_ids = vec![
        summary_id_for(pass_id, COLLECT_STEP),
        summary_id_for(pass_id, RECONCILE_STEP),
        summary_id_for(pass_id, SUMMARIZE_STEP),
        summary_id_for(pass_id, EMIT_STEP),
    ];
    let mut cctx = CompactionContext::new(store, pass_id, day_after);
    let compaction = promote_turn_summary(&mut cctx, &simulated_output, &chronicle_ids)
        .await
        .map_err(|e| driver_error(format!("summary promotion: {e}")))?;

    // 8. Calendar advance + the checkpoint barrier (§5). The advance is
    //    conditional (a replay must not advance twice); the barrier runs on
    //    EVERY Success so the pass's chronicle rows, the tier-1 summary row,
    //    and the (conditional) advance commit as ONE atomic day unit. A
    //    failed stage returned above and never reaches this barrier.
    if advance {
        advance_day(store, 1).map_err(|e| driver_error(format!("calendar advance: {e}")))?;
    }
    let checkpoint = store
        .checkpoint(pass_id, &format!("day tick {pass_id}"))
        .map_err(|e| driver_error(format!("checkpoint barrier: {e}")))?;

    Ok(TickReport {
        pass_id: pass_id.to_string(),
        day_before,
        day_after,
        checkpoint,
        chronicle_ids,
        simulated_output,
        promoted: compaction.promoted > 0,
        manifest,
        routed_deferred,
    })
}
