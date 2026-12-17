//! Multi-day batch driver (0010-T3): skip/catch-up windows as per-day
//! commit units over the T1/T2 seams — no new pass-id family (§1).
//!
//! # One batch driver, two tiers (§2)
//!
//! 1. **Per-day commit unit** (loop over `d`): journaled Simulation call
//!    keyed `(sim_tick_d<d>, 3)`; two day-fact rows — `sim.day_start`
//!    (step 2) + `sim.summary` (step 5); tier-1 promotion;
//!    `advance_day(1)`; `store.checkpoint` barrier — as ONE atomic unit
//!    (the tick.rs:566-576 precedent, re-expressed here, not extracted).
//!    The stage set is a two-stage PURE pass `[collect, summarize]`
//!    reusing the tick's row shape — NOT the 7-stage `tick_pass` (the
//!    tick's step-4/6 rows are per-tick artifacts, not day facts). Rows
//!    keep the tick's PINNED step constants (2/5) even though the pass
//!    indexes its stages 0/1 — the ids are hardcoded in the row builder,
//!    never derived from the stage index.
//! 2. **Window sweep** — once, after the last day's barrier: TWO named
//!    PURE bookkeeping stages (0010-T6 §3.5/§4.3) under a WINDOW-scoped
//!    pass id `sim_sweep_d<start>_d<end>`, each emitting ONE chronicle
//!    row (steps 1/2), committed as ONE plain commit (no save ref — the
//!    per-day refs remain the recovery anchors).
//!
//! # Model-call count
//!
//! Exactly ONE journaled Simulation call per simulated day, ZERO on
//! rerun (Reinject, wiring.rs:140-144 — content-hash identity). Sweep:
//! zero — bookkeeping is pure stages (AC4).
//!
//! # Calendar ownership + rerun anchor (§3/§4)
//!
//! The driver owns the calendar across the window: per day, first run
//! (`current + 1 == d`) advances, replay (`current == d`) does not, else
//! the named [`SimulationError::DayGap`]. Reruns anchor on the REF
//! REGISTRY (not the calendar): probe `list_refs` ONCE, test per-day
//! expected names by string membership (no lexicographic day parsing —
//! `sim-tick-d10` sorts before `sim-tick-d2`); resume = last committed
//! day + 1, clamped to the window; a fully committed window is a no-op
//! success. Per-day atomicity: the staged txn aborts on error and the
//! barrier commits rows + promotion + advance as one unit.

use std::collections::{BTreeMap, BTreeSet};

use crate::arcs::list_arcs;
use crate::assembly::{AssembledPrompt, AssemblyInputs};
use crate::calendar::{Date, advance_day, get_current_day};
use crate::campaign::sha256_hex;
use crate::characters::list_characters;
use crate::chronicle::{
    ChronicleRecord, Provenance, RecordFilter, Visibility, append_effect, query,
};
use crate::compaction::{CompactionContext, promote_turn_summary, summary_id_for};
use crate::flow::{Effect, FlowError, Journal, ModelCallEffect, Outcome, Pass, Stage, run};
use crate::ids::EntityId;
use crate::llm::{LlmClient, Registry, Role};
use crate::orgs::list_orgs;
use crate::pipeline::{
    JournaledCall, PipelineCommitExecutor, PipelineError, assemble_phase, exec_journaled_call,
    resolve_role_profile,
};
use crate::prompt_config::resolve;
use crate::store::refs::RefKind;
use crate::store::{
    CheckpointInfo, EventRecord, Store, executor::DoltStoreExecutor, list_events_scheduled_between,
};
use crate::threads::progress::parse_progress_payload;
use crate::threads::{
    ObjectiveCondition, ThreadStatus, deadline_status, list_threads, thread_clock,
};
use doltlite::Value;

use super::bookkeeping::{
    bookkeeping_effective_day, bookkeeping_t8_preloads, bookkeeping_window_preloads,
    derive_window_activity, drift_insert_effects, plan_t8_fold, propagation_insert_effects,
};
use super::tick::{T9SeamInputs, approval_reason, pc_attended_events};
use super::{
    ArcSummary, BOOKKEEPING_CONSISTENCY_STAGE, BOOKKEEPING_DEADLINES_STAGE,
    BOOKKEEPING_DRIFT_STAGE, BOOKKEEPING_OBLIGATIONS_STAGE, BOOKKEEPING_PLOT_REVIEW_STAGE,
    BOOKKEEPING_PROPAGATION_STAGE, BOOKKEEPING_RESOURCE_DRIFT_STAGE, BookkeepingInput,
    BookkeepingT8Preloads, BookkeepingWindowPreloads, ConsistencyInput, DriftInput, LodInputs,
    LodManifest, PlotReviewInput, PropagationInput, ResourceDriftInput, ScheduleInspectInput,
    SimulationError, ThreadState, ThreadSummary, ValidationGate, ValidationGateExecutor,
    WindowIncrement, anchored_entities, day_checkpoint_ref, fidelity_directives,
    merge_routed_items, plan_consistency, plan_deadlines_clocks, plan_drift, plan_lod,
    plan_obligations, plan_plot_review, plan_propagation, plan_resource_drift,
    plan_schedule_adjustments, protected_event_ids, schedule_preloads, tick_pass_id,
};

/// Pass name for the two-stage per-day pass (informational; journaled
/// identity keys on the day's `sim_tick_d<day>` pass id + step seq).
const DAY_PASS_NAME: &str = "batch_day";

/// Pass name for the window-sweep pass (informational; §5 step
/// name `window_sweep`). The sweep's chronicle rows key on the
/// window-scoped pass id [`sweep_pass_id`], never this name.
const SWEEP_PASS_NAME: &str = "window_sweep";

/// Scope segment every batch chronicle row carries (§1.2 grammar) — the
/// tick's scope: a batched day carries the same row shape as the same day
/// ticked by [`super::run_day_tick`].
const BATCH_SCOPE: &str = "simulation";

/// The chronicle rtype carrying thread-progress increments — mirrors
/// the private `PROGRESS_RTYPE` in threads/progress.rs verbatim (rtype
/// strings are plain constants, §3.5; the bookkeeping window pre-read
/// filters on it exactly).
const PROGRESS_RTYPE: &str = "thread.progress";

// Stage names (two-stage per-day pass, §2.1; step_seq = index in the
// stages vector — the ROW step constants below are separate).
const COLLECT_STAGE: &str = "collect";
const SUMMARIZE_STAGE: &str = "summarize";

/// The sweep's two pinned row step constants (0010-T6 §3.5 — one
/// row per step, pinned like the day unit's 2/5): the deadlines/clocks
/// report at step 1, the obligations report at step 2, both under the
/// window-scoped pass id [`sweep_pass_id`].
const SWEEP_DEADLINES_STEP: usize = 1;
const SWEEP_OBLIGATIONS_STEP: usize = 2;

/// The T7 sweep's two pinned row step constants (0010-T7 §3.5/§4.3 —
/// one row per step, registered AFTER the T6 pair): the propagation
/// report at step 3, the drift report at step 4, both under the
/// window-scoped pass id [`sweep_pass_id`].
const SWEEP_PROPAGATION_STEP: usize = 3;
const SWEEP_DRIFT_STEP: usize = 4;

/// The T8 sweep's three pinned row step constants (0010-T8 §4.3 —
/// one row per step, registered AFTER the T7 pair): the resource-drift
/// report at step 5, the plot-review report at step 6, the consistency
/// report at step 7, all under the window-scoped pass id
/// [`sweep_pass_id`]. B1: these stages emit REPORT ROWS ONLY — zero
/// domain writes (the planned deltas/assessments/flags are §7.2-routed
/// INPUTS; T9/GM disposition owns the writes).
const SWEEP_RESOURCE_DRIFT_STEP: usize = 5;
const SWEEP_PLOT_REVIEW_STEP: usize = 6;
const SWEEP_CONSISTENCY_STEP: usize = 7;

/// The T9 sweep's pinned row step constant (0010-T9b §7a — the seam's
/// ONE row, registered AFTER the T8 trio): the schedule-adjustment
/// report at step 8, under the window-scoped pass id [`sweep_pass_id`].
/// A1: REPORT ROW ONLY — zero domain writes (flag/propose-only; the
/// conditional `RequestApproval` is a pass-time notify signal, never a
/// gate — §1e). ⚠ ROW numbering ≠ runner stage index here (the row is
/// `#8` at runner index 7 — the 1-based row constants vs the 0-based
/// `Pass::stages` vector; a Paused outcome reports resume_step = 7).
const SWEEP_SCHEDULE_STEP: usize = 8;

/// Stage name for the sweep's T9 schedule-adjustment seam stage
/// (0010-T9b §7a): defined HERE (not mod.rs/bookkeeping.rs — the seam
/// owns its own name; additive-only discipline).
const SWEEP_SCHEDULE_STAGE: &str = "sweep.schedule";

// Step_seqs (journal keys + chronicle ids `{pass_id}#{step_seq}`) — the
// tick's PINNED constants (tick.rs:80-84 re-expressed): a batched day's
// rows carry the same step ids the same day would have under a normal
// tick, regardless of the two-stage pass's stage indices.
const COLLECT_STEP: usize = 2;
const SIMULATE_STEP: usize = 3;
const SUMMARIZE_STEP: usize = 5;

// --- context & report (§6) -----------------------------------------------------

/// Caller-constructible context for ONE batched day (§2.1). The tick's
/// [`super::TickContext`] shape minus the per-tick artifacts (future
/// events / flag horizon): a batched day is day facts only. [`super::StageFn`]
/// is PURE — every store/LLM read happens driver-side and rides the
/// context; stages only transform and emit effects.
#[derive(Clone)]
pub struct BatchContext<'a> {
    /// Validated `sim_tick_d<day>` (T1 pass_id.rs).
    pub pass_id: String,
    /// Calendar day pre-simulation (`day - 1`).
    pub day_before: i64,
    /// The simulated calendar day.
    pub day_after: i64,
    /// Stage reads for the T6-T8 bookkeeping; T3 stages consume only the
    /// pre-reads below (the tick.rs:100-101 seam precedent).
    pub store: &'a Store,
    /// PC identity, pass-injected (T1 OQ-1 defers persistence).
    pub pc: EntityId,
    /// Pre-read `[day_before, day_after]` (store/event.rs:750).
    pub day_events: Vec<EventRecord>,
    /// Pre-read open-thread bookkeeping state (§3.5 window): per open
    /// thread the clock view, the deadline status AT `day_after`, and
    /// the deadline's effective day — the `plan_*` inputs (tick.rs
    /// block 4b mirror; the reports are pure over this state).
    pub bookkeeping_threads: Vec<ThreadState>,
    /// Pre-read `thread.progress` increments inside the window
    /// `[day_before, day_after]` INCLUSIVE both ends (day_range),
    /// grouped per thread (tick.rs block 4b mirror).
    pub window_increments: Vec<WindowIncrement>,
    /// The chronicle keys (`pass_id`, `step_seq`) referenced by open
    /// threads' `ObjectiveCondition::Chronicle` objectives that EXIST
    /// in the store (targeted-existence pre-filter; the planner checks
    /// satisfaction against this set — tick.rs block 4b mirror).
    pub chronicle_keys: BTreeSet<(String, i64)>,
    /// Player-agreed event ids (protected category 1) — the planner
    /// exempts them from auto-completion (mutation needs approval).
    pub player_agreed_events: BTreeSet<EntityId>,
    /// The journaled Simulation call's output (driver pre-fetched).
    pub simulated_output: String,
    /// T7 seam preloads (0010-T7 §4.1/§4.2): the bookkeeping window's
    /// chronicle records (ALL rtypes), the GM-view edge list, and the
    /// convergence skip sets — read driver-side by the SHARED
    /// [`bookkeeping_window_preloads`] helper (tick driver, day-unit
    /// driver, and sweep share it verbatim — B2 byte-identity). The
    /// day-unit window is the single simulated day `[day_after,
    /// day_after]`; the sweep window is `[start, end]`.
    pub t7: BookkeepingWindowPreloads,
    /// T8 seam preloads (0010-T8 §4.1/§4.2): the resource side (owned
    /// inventory + catalog + orgs), the plot side (arcs + characters),
    /// and the consistency side (events over the window+upcoming
    /// horizon + the merged dangling report) — read driver-side by the
    /// SHARED [`bookkeeping_t8_preloads`] helper (tick driver, day-unit
    /// driver, and sweep share it verbatim — B2 byte-identity). The
    /// T8 stages emit REPORT ROWS ONLY (B1: zero domain writes).
    pub t8: BookkeepingT8Preloads,
    /// T9 seam inputs (0010-T9b §1g): the schedule-inspection preloads
    /// plus the PC-attended set and the merged routed items — computed
    /// driver-side pre-pass (stage purity); `sweep_schedule_stage`
    /// runs the PURE planner over them and serializes the report into
    /// its ONE row (§1c: flag/propose-only, zero domain writes). T9 is
    /// SWEEP-ONLY (§7a): the day-unit carries an EMPTY shape carrier
    /// (`batch_day_pass` has no T9 stage — its rows re-express the
    /// tick's pinned step ids).
    pub t9: T9SeamInputs,
}

/// One simulated day's outcome in a batch run — mirrors [`super::TickReport`]
/// at day granularity (§6).
#[derive(Clone, PartialEq, Debug)]
pub struct BatchDayReport {
    /// The day's pass id (`sim_tick_d<day>`).
    pub pass_id: String,
    /// The simulated calendar day.
    pub day: i64,
    /// The day's checkpoint barrier output (§4): commit pointer, content
    /// hashes, deterministic ref.
    pub checkpoint: CheckpointInfo,
    /// This day's chronicle row ids (`{pass_id}#{step}` at steps 2/5) —
    /// also the tier-1 promotion's sources.
    pub chronicle_ids: Vec<String>,
    /// The journaled Simulation call's output verbatim (a rerun Reinjects
    /// the recorded output at zero transport).
    pub simulated_output: String,
    /// True when `promote_turn_summary` wrote a tier-1 row (a re-run
    /// skips on the content-hash gate ⇒ false).
    pub promoted: bool,
    /// The day's LOD manifest (0010-T5): per-entity fidelity decisions
    /// in salience order. A RETURN value only — NO new chronicle rows
    /// (batched days pin steps 2/5, §2.1; `sim.report` is per-tick).
    pub manifest: LodManifest,
}

/// The batch report (§6): the window the caller requested, one entry per
/// day THIS invocation simulated, and the sweep. Mirrors
/// [`super::TickReport`] at window granularity.
#[derive(Clone, PartialEq, Debug)]
pub struct BatchReport {
    /// Inclusive window start (caller-supplied).
    pub start_day: i64,
    /// Inclusive window end (caller-supplied).
    pub end_day: i64,
    /// One entry per day simulated in this invocation, ascending. A rerun
    /// that skipped committed days lists only the days it ran; a fully
    /// committed window lists none (no-op success).
    pub days: Vec<BatchDayReport>,
    /// The window sweep ran (§2.2) — the two named pure bookkeeping
    /// stages (0010-T6) under the window-scoped pass id, zero model
    /// calls. A re-run whose sweep rows were already committed (the
    /// re-run guard) still reports `true`: the sweep ran as a no-op.
    pub sweep_ran: bool,
}

// --- error helpers (§5; the tick.rs:143-148 driver_error pattern) ---------------

/// Driver-level named failure at the given step. `PipelineError` is
/// closed (0009-T4 D4), so calendar/store/compaction failures ride the
/// flow-spine shape with their Display text. Step names (§5):
/// `skip_window` (window validation/anchor) / `day_unit` (per-day unit) /
/// `window_sweep` (sweep stage).
fn driver_error(step: &'static str, message: String) -> PipelineError {
    PipelineError::StageFailed(FlowError::StageFailed { step, message })
}

/// A stage-level named failure at the given step.
fn stage_error(step: &'static str, message: String) -> FlowError {
    FlowError::StageFailed { step, message }
}

/// The in-game date for `day`, named on failure (negative day, etc.).
fn date_of(day: i64) -> Result<Date, PipelineError> {
    Date::try_from_day_number(day)
        .map_err(|e| driver_error("day_unit", format!("day {day} is not a valid date: {e}")))
}

/// Render the assembled prompt for the journaled call: the non-empty
/// layer-section texts joined by blank lines (the tick.rs:164-172
/// re-expression — same rendering, so the same content-hash identity:
/// a batched day's journaled record is interchangeable with a ticked
/// day's).
fn render_prompt(assembled: &AssembledPrompt) -> String {
    assembled
        .sections
        .iter()
        .map(|section| section.text.as_str())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

// --- stages (§2.1; step_seq = index in the pass vector, ROW step ids are
// the pinned constants below) ----------------------------------------------------

/// Build one chronicle row effect for a batched day (the one-row-per-step
/// constraint; the tick.rs:203-222 re-expression — the row carries a
/// PINNED step constant, not the pass stage index). Validation runs
/// inside [`append_effect`]; a rejected record is a named stage failure.
fn batch_row_effect(
    ctx: &BatchContext<'_>,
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
        scope: BATCH_SCOPE.to_string(),
        rtype: rtype.to_string(),
        payload,
        visibility: Visibility::Gm,
        provenance,
    };
    append_effect(&record).map_err(|e| stage_error(step, format!("chronicle row: {e}")))
}

/// Stage 0 — collect: the day boundary + its event window (the tick's
/// collect row shape: rtype `sim.day_start`, payload
/// `{day_before, day_after, event_ids, bookkeeping}`, provenance
/// Authored, day = `day_after`, chronicle step constant
/// [`COLLECT_STEP`]). The T6-T8 deterministic-delta passes consume this
/// boundary record (seam). The `bookkeeping` key (0010-T6 §3.5, T5
/// manifest precedent — no new stage, no step renumbering) folds the
/// itemized reports under the shared pure planners on the
/// driver-preloaded inputs: the T6 pair (`deadlines_clocks`/`obligations`)
/// plus the T7 pair (`propagation`/`drift`, 0010-T7 §4.2 — additive
/// keys) — the tick's collect fold verbatim (B2: a
/// batched day's `sim.day_start` row is byte-identical to the same day
/// ticked by [`super::run_day_tick`], pinned by the identity test).
fn collect_stage<'a>(ctx: &BatchContext<'a>) -> Result<(BatchContext<'a>, Vec<Effect>), FlowError> {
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
    // `[day_after, day_after]` — pinned IDENTICAL in the tick driver so
    // the B2 byte-identity holds. B1: the T8 reports are REPORT-ONLY
    // inputs — NO insert effects ride this stage for them (T9/GM
    // disposition owns the domain writes). B4: the plot review's T6
    // inputs are the SAME report values computed above (the shared
    // [`plan_t8_fold`] takes them by reference — no second derivation).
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
    // `day_after = day_before + 1`) — pinned IDENTICAL in the tick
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
    let effect = batch_row_effect(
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

/// Stage 1 — summarize: the daily summary (the tick's summarize row
/// shape: rtype `sim.summary`, payload `{daily_summary}` = the model
/// output VERBATIM, provenance Simulated, chronicle step constant
/// [`SUMMARIZE_STEP`]). The tier-1 PROMOTION itself is driver-owned
/// after the pass via `promote_turn_summary` (content-hash idempotent;
/// sources are this day's `{pass_id}#{step}` row ids).
fn summarize_stage<'a>(
    ctx: &BatchContext<'a>,
) -> Result<(BatchContext<'a>, Vec<Effect>), FlowError> {
    let payload = serde_json::json!({
        "daily_summary": ctx.simulated_output,
    });
    let effect = batch_row_effect(
        ctx,
        SUMMARIZE_STEP,
        "sim.summary",
        payload,
        Provenance::Simulated,
        SUMMARIZE_STAGE,
    )?;
    Ok((ctx.clone(), vec![effect]))
}

/// Assemble the two-stage per-day pass (§2.1): `[collect, summarize]` —
/// NOT the 7-stage `tick_pass` (the tick's step-4/6 rows `sim.flag` /
/// `sim.report` are per-tick artifacts, not day facts). Window-level
/// flags are T9's; the WINDOW-LEVEL report (the multi-day sweep's
/// report artifact — the window analogue of the tick report) is
/// DEFERRED to Phase 7 UI per the 0010-T13 F1 ruling: T13 filled the
/// TICK-level report's data layer only (awareness digest collected,
/// recorded, visibility-tagged; surfacing/formatting comes with the
/// UI). Later tickets split/insert stage bodies without reworking this
/// builder (T5 LOD, T6-T8 bookkeeping — the tick.rs:345-349 precedent).
pub fn batch_day_pass<'a>() -> Pass<BatchContext<'a>> {
    Pass {
        name: DAY_PASS_NAME,
        stages: vec![
            Stage {
                name: COLLECT_STAGE,
                run: collect_stage,
            },
            Stage {
                name: SUMMARIZE_STAGE,
                run: summarize_stage,
            },
        ],
    }
}

/// Sweep stage 1 — deadlines/clocks (0010-T6 §3.5): the PURE
/// `plan_deadlines_clocks` report over the window-scoped preloads, ONE
/// chronicle row (rtype `sim.bookkeeping_deadlines_clocks`, step
/// [`SWEEP_DEADLINES_STEP`]), provenance Authored, day = `day_after`
/// (= the window end — the status computation's reference day). The
/// payload pins the window bounds + the report (the shape B3b asserts).
/// The rtype is the design's `sim.bookkeeping.deadlines_clocks` with
/// the second dot folded to an underscore: the chronicle rtype grammar
/// (chronicle/record.rs `valid_rtype`, 0008-T2-R1) admits EXACTLY ONE
/// dot, so the two-dot form fails record validation.
fn sweep_deadlines_stage<'a>(
    ctx: &BatchContext<'a>,
) -> Result<(BatchContext<'a>, Vec<Effect>), FlowError> {
    let input = BookkeepingInput {
        day_before: ctx.day_before,
        day_after: ctx.day_after,
        // Shape invariant carrier only (§3.2): no sweep stage reads it
        // (the planners consume the derived full-log projections +
        // `chronicle_keys`), and the sweep pre-reads no day events —
        // the window is not a day (§4.3).
        event_ids: &[],
        threads: &ctx.bookkeeping_threads,
        window_increments: &ctx.window_increments,
        chronicle_keys: &ctx.chronicle_keys,
        player_agreed_events: &ctx.player_agreed_events,
    };
    let report = serde_json::to_value(plan_deadlines_clocks(&input)).map_err(|e| {
        stage_error(
            BOOKKEEPING_DEADLINES_STAGE,
            format!("bookkeeping report: {e}"),
        )
    })?;
    let payload = serde_json::json!({
        "day_before": ctx.day_before,
        "day_after": ctx.day_after,
        "deadlines_clocks": report,
    });
    let effect = batch_row_effect(
        ctx,
        SWEEP_DEADLINES_STEP,
        "sim.bookkeeping_deadlines_clocks",
        payload,
        Provenance::Authored,
        BOOKKEEPING_DEADLINES_STAGE,
    )?;
    Ok((ctx.clone(), vec![effect]))
}

/// Sweep stage 2 — obligations (0010-T6 §3.5/§3.6): the PURE
/// `plan_obligations` report over the same window-scoped preloads, ONE
/// chronicle row (rtype `sim.bookkeeping_obligations` — the design's
/// two-dot form folded per [`sweep_deadlines_stage`], step
/// [`SWEEP_OBLIGATIONS_STEP`]), provenance Authored.
fn sweep_obligations_stage<'a>(
    ctx: &BatchContext<'a>,
) -> Result<(BatchContext<'a>, Vec<Effect>), FlowError> {
    let input = BookkeepingInput {
        day_before: ctx.day_before,
        day_after: ctx.day_after,
        // Shape invariant carrier only — see [`sweep_deadlines_stage`].
        event_ids: &[],
        threads: &ctx.bookkeeping_threads,
        window_increments: &ctx.window_increments,
        chronicle_keys: &ctx.chronicle_keys,
        player_agreed_events: &ctx.player_agreed_events,
    };
    let report = serde_json::to_value(plan_obligations(&input)).map_err(|e| {
        stage_error(
            BOOKKEEPING_OBLIGATIONS_STAGE,
            format!("bookkeeping report: {e}"),
        )
    })?;
    let payload = serde_json::json!({
        "day_before": ctx.day_before,
        "day_after": ctx.day_after,
        "obligations": report,
    });
    let effect = batch_row_effect(
        ctx,
        SWEEP_OBLIGATIONS_STEP,
        "sim.bookkeeping_obligations",
        payload,
        Provenance::Authored,
        BOOKKEEPING_OBLIGATIONS_STAGE,
    )?;
    Ok((ctx.clone(), vec![effect]))
}

/// Sweep stage 3 — propagation (0010-T7 §3.5/§4.3): the PURE
/// `plan_propagation` report over the window preloads, ONE chronicle
/// row (rtype `sim.bookkeeping_propagation`, single-dot grammar, step
/// [`SWEEP_PROPAGATION_STEP`]), provenance **Simulated** (§3.5: the
/// T7 report rows pin Simulated — a DELIBERATE divergence from T6's
/// Authored, flagged in the seam report), day = `day_after` (= the
/// window end). Payload pins the window bounds + the report. Effects =
/// `[row] ++ [belief/evidence inserts sorted by target PK]` (§3.6).
fn sweep_propagation_stage<'a>(
    ctx: &BatchContext<'a>,
) -> Result<(BatchContext<'a>, Vec<Effect>), FlowError> {
    let report = plan_propagation(&PropagationInput {
        window_records: &ctx.t7.window_records,
        edges: &ctx.t7.edges,
        existing: &ctx.t7.existing,
        pc: &ctx.pc,
    });
    let payload = serde_json::json!({
        "day_before": ctx.day_before,
        "day_after": ctx.day_after,
        "window": [ctx.day_before, ctx.day_after],
        "propagation": report,
    });
    let effect = batch_row_effect(
        ctx,
        SWEEP_PROPAGATION_STEP,
        "sim.bookkeeping_propagation",
        payload,
        Provenance::Simulated,
        BOOKKEEPING_PROPAGATION_STAGE,
    )?;
    let mut effects = vec![effect];
    effects.extend(propagation_insert_effects(&report));
    Ok((ctx.clone(), effects))
}

/// Sweep stage 4 — drift (0010-T7 §3.5/§4.3): the PURE `plan_drift`
/// report over the window preloads (window = the whole sweep window;
/// `day_after` = the window end stamps the evolution entries), ONE
/// chronicle row (rtype `sim.bookkeeping_drift`, step
/// [`SWEEP_DRIFT_STEP`]), provenance Simulated (the §3.5 T7 pin — see
/// [`sweep_propagation_stage`]). Player-adjacent edges are PROPOSALS
/// only — NO evolution write, NO `RequestApproval` (T9/T13's; the
/// sweep's LAST effect, §4.3). Effects = `[row] ++ [evolution inserts
/// sorted by target PK]` (§3.6).
fn sweep_drift_stage<'a>(
    ctx: &BatchContext<'a>,
) -> Result<(BatchContext<'a>, Vec<Effect>), FlowError> {
    let window_scopes: BTreeSet<String> = ctx
        .t7
        .window_records
        .iter()
        .map(|record| record.scope.clone())
        .collect();
    let report = plan_drift(&DriftInput {
        edges: &ctx.t7.edges,
        window_scopes: &window_scopes,
        existing_evolution: &ctx.t7.existing_evolution,
        existing_drift: &ctx.t7.existing_drift,
        pc: &ctx.pc,
        day_after: ctx.day_after,
    });
    let payload = serde_json::json!({
        "day_before": ctx.day_before,
        "day_after": ctx.day_after,
        "window": [ctx.day_before, ctx.day_after],
        "drift": report,
    });
    let effect = batch_row_effect(
        ctx,
        SWEEP_DRIFT_STEP,
        "sim.bookkeeping_drift",
        payload,
        Provenance::Simulated,
        BOOKKEEPING_DRIFT_STAGE,
    )?;
    let mut effects = vec![effect];
    effects.extend(drift_insert_effects(&report));
    Ok((ctx.clone(), effects))
}

/// Sweep stage 5 — resource drift (0010-T8 §4.3): the PURE
/// `plan_resource_drift` report over the T8 preloads (window = the
/// whole sweep window), ONE chronicle row (rtype
/// `sim.bookkeeping_resource_drift` — single-dot grammar per
/// [`sweep_deadlines_stage`], step [`SWEEP_RESOURCE_DRIFT_STEP`]),
/// provenance Simulated (the §3.5 T7/T8 pin — see
/// [`sweep_propagation_stage`]), day = `day_after` (= the window end).
/// B1: REPORT ROW ONLY — zero domain writes, NO insert effects (the
/// planned deltas are §7.2-routed INPUTS; T9/GM disposition owns the
/// writes).
fn sweep_resource_drift_stage<'a>(
    ctx: &BatchContext<'a>,
) -> Result<(BatchContext<'a>, Vec<Effect>), FlowError> {
    let report = plan_resource_drift(&ResourceDriftInput {
        owned_items: &ctx.t8.owned_items,
        catalog: &ctx.t8.catalog,
        orgs: &ctx.t8.orgs,
        window: (ctx.day_before, ctx.day_after),
    });
    let payload = serde_json::json!({
        "day_before": ctx.day_before,
        "day_after": ctx.day_after,
        "window": [ctx.day_before, ctx.day_after],
        "resource_drift": report,
    });
    let effect = batch_row_effect(
        ctx,
        SWEEP_RESOURCE_DRIFT_STEP,
        "sim.bookkeeping_resource_drift",
        payload,
        Provenance::Simulated,
        BOOKKEEPING_RESOURCE_DRIFT_STAGE,
    )?;
    Ok((ctx.clone(), vec![effect]))
}

/// Sweep stage 6 — plot review (0010-T8 §4.3): the PURE
/// `plan_plot_review` report over the T8 preloads + the T6 report
/// values, ONE chronicle row (rtype `sim.bookkeeping_plot_review`,
/// step [`SWEEP_PLOT_REVIEW_STEP`]), provenance Simulated, day =
/// `day_after`. B4 (CODER PINNED): the plot review's T6 inputs are
/// RECOMPUTED from the SAME context preloads inside this stage — the
/// planners are pure and deterministic, so the recomputed values are
/// byte-identical to steps 1/2's reports (the brief §4.1's "pass the
/// same values" intent; steps 1/2 serialize inline without exposing
/// their values). B1: REPORT ROW ONLY — zero domain writes.
fn sweep_plot_review_stage<'a>(
    ctx: &BatchContext<'a>,
) -> Result<(BatchContext<'a>, Vec<Effect>), FlowError> {
    let input = BookkeepingInput {
        day_before: ctx.day_before,
        day_after: ctx.day_after,
        // Shape invariant carrier only — see [`sweep_deadlines_stage`].
        event_ids: &[],
        threads: &ctx.bookkeeping_threads,
        window_increments: &ctx.window_increments,
        chronicle_keys: &ctx.chronicle_keys,
        player_agreed_events: &ctx.player_agreed_events,
    };
    let deadline_report = plan_deadlines_clocks(&input);
    let obligation_report = plan_obligations(&input);
    let window_activity =
        derive_window_activity(&ctx.t8.events, &ctx.t7.window_records, &ctx.t8.arcs);
    let report = plan_plot_review(&PlotReviewInput {
        deadline_report: &deadline_report,
        obligation_report: &obligation_report,
        threads: &ctx.bookkeeping_threads,
        arcs: &ctx.t8.arcs,
        window_activity: &window_activity,
        pc: &ctx.pc,
        window: (ctx.day_before, ctx.day_after),
        events: &ctx.t8.events,
    });
    let payload = serde_json::json!({
        "day_before": ctx.day_before,
        "day_after": ctx.day_after,
        "window": [ctx.day_before, ctx.day_after],
        "plot_review": report,
    });
    let effect = batch_row_effect(
        ctx,
        SWEEP_PLOT_REVIEW_STEP,
        "sim.bookkeeping_plot_review",
        payload,
        Provenance::Simulated,
        BOOKKEEPING_PLOT_REVIEW_STAGE,
    )?;
    Ok((ctx.clone(), vec![effect]))
}

/// Sweep stage 7 — consistency (0010-T8 §4.3): the PURE
/// `plan_consistency` report over the T8 preloads (events over the
/// window+upcoming horizon + the merged dangling report — the pinned
/// relevance horizon lives in [`bookkeeping_t8_preloads`]), ONE
/// chronicle row (rtype `sim.bookkeeping_consistency`, step
/// [`SWEEP_CONSISTENCY_STEP`]), provenance Simulated, day =
/// `day_after`. B1: REPORT ROW ONLY — zero domain writes (the flagged
/// inconsistencies are §7.2-routed INPUTS for GM disposition).
fn sweep_consistency_stage<'a>(
    ctx: &BatchContext<'a>,
) -> Result<(BatchContext<'a>, Vec<Effect>), FlowError> {
    let report = plan_consistency(&ConsistencyInput {
        events: &ctx.t8.events,
        arcs: &ctx.t8.arcs,
        characters: &ctx.t8.characters,
        dangling: &ctx.t8.dangling,
        window: (ctx.day_before, ctx.day_after),
    });
    let payload = serde_json::json!({
        "day_before": ctx.day_before,
        "day_after": ctx.day_after,
        "window": [ctx.day_before, ctx.day_after],
        "consistency": report,
    });
    let effect = batch_row_effect(
        ctx,
        SWEEP_CONSISTENCY_STEP,
        "sim.bookkeeping_consistency",
        payload,
        Provenance::Simulated,
        BOOKKEEPING_CONSISTENCY_STAGE,
    )?;
    Ok((ctx.clone(), vec![effect]))
}

/// Sweep stage 8 — the T9 schedule-adjustment seam (0010-T9b §1b/§1c):
/// the PURE `plan_schedule_adjustments` report over the driver-preloaded
/// T9 inputs (§1g), ONE chronicle row (rtype `sim.flag` — the tick's
/// reconcile rtype, step [`SWEEP_SCHEDULE_STEP`]), provenance Authored
/// (the T2 placeholder's provenance — brief §4.2), day = `day_after`
/// (= the window end). The payload is the report VERBATIM — the SAME
/// serde shape as the tick's reconcile row (A4), NOT the wrapped
/// `{day_before, day_after, ...}` bookkeeping shape. A7 passthrough:
/// the planner leaves `routed` EMPTY — the driver folded the merged
/// items (§1g); the stage injects them verbatim.
///
/// `RequestApproval` rides LAST iff a player-facing item is pending
/// (§1e — [`approval_reason`], shared with the tick's reconcile stage
/// verbatim): flags/proposals carry `player_facing`, routed items
/// `player_adjacent`. A1: notify, not gate — the runner pauses after
/// the effect (§3a) and the named Paused driver error terminates the
/// invocation; apply is caller-driven (`apply_schedule_adjustment`).
/// ZERO domain writes either way (the flags/proposals/routed ride the
/// one row's payload — §1c).
fn sweep_schedule_stage<'a>(
    ctx: &BatchContext<'a>,
) -> Result<(BatchContext<'a>, Vec<Effect>), FlowError> {
    let t9 = &ctx.t9;
    let input = ScheduleInspectInput {
        events: &t9.events,
        owned_items: &t9.owned_items,
        catalog: &t9.catalog,
        protected: &t9.protected,
        pc_attended: &t9.pc_attended,
        // §1g window-granular mirror: the sweep's window is the whole
        // sweep window; `day` = the window end (the sweep rows' day —
        // the status computation's reference day, the sweep_deadlines_
        // stage precedent).
        window: (ctx.day_before, ctx.day_after),
        day: ctx.day_after,
    };
    let mut report = plan_schedule_adjustments(&input);
    report.routed = t9.routed.clone();
    let payload = serde_json::to_value(&report)
        .map_err(|e| stage_error(SWEEP_SCHEDULE_STAGE, format!("schedule report: {e}")))?;
    let effect = batch_row_effect(
        ctx,
        SWEEP_SCHEDULE_STEP,
        "sim.flag",
        payload,
        Provenance::Authored,
        SWEEP_SCHEDULE_STAGE,
    )?;
    let mut effects = vec![effect];
    // §1e: notify iff a player-facing item is pending — ALWAYS the LAST
    // effect (the runner pauses immediately after it; trailing effects
    // in the step drop — flow/effect.rs:29-36).
    if let Some(reason) = approval_reason(&report) {
        effects.push(Effect::RequestApproval { reason });
    }
    Ok((ctx.clone(), effects))
}

/// Assemble the window-sweep pass (§2.2/§3.5): the named pure
/// bookkeeping stages — deadlines/clocks (step 1), obligations (step
/// 2), the T7 pair propagation (step 3) + drift (step 4), the T8 trio
/// resource drift (step 5) + plot review (step 6) + consistency (step
/// 7), and the T9 schedule-adjustment seam (step 8, LAST) — keyed on
/// the window-scoped pass id. The T9 stage's conditional
/// `RequestApproval` (player-facing item pending — §1e) rides its
/// effects LAST (`RequestApproval`, flow/effect.rs:29-36); a paused
/// window returns the named Paused error exactly as the tick's Paused
/// arm (tick.rs:1071-1082 — the S1b cite; the old tick.rs:546-548
/// cite drifted when the T9 wiring landed).
pub fn window_sweep_pass<'a>() -> Pass<BatchContext<'a>> {
    Pass {
        name: SWEEP_PASS_NAME,
        stages: vec![
            Stage {
                name: BOOKKEEPING_DEADLINES_STAGE,
                run: sweep_deadlines_stage,
            },
            Stage {
                name: BOOKKEEPING_OBLIGATIONS_STAGE,
                run: sweep_obligations_stage,
            },
            Stage {
                name: BOOKKEEPING_PROPAGATION_STAGE,
                run: sweep_propagation_stage,
            },
            Stage {
                name: BOOKKEEPING_DRIFT_STAGE,
                run: sweep_drift_stage,
            },
            Stage {
                name: BOOKKEEPING_RESOURCE_DRIFT_STAGE,
                run: sweep_resource_drift_stage,
            },
            Stage {
                name: BOOKKEEPING_PLOT_REVIEW_STAGE,
                run: sweep_plot_review_stage,
            },
            Stage {
                name: BOOKKEEPING_CONSISTENCY_STAGE,
                run: sweep_consistency_stage,
            },
            Stage {
                name: SWEEP_SCHEDULE_STAGE,
                run: sweep_schedule_stage,
            },
        ],
    }
}

// --- driver (§3/§4; the §9 spine mirrors run_day_tick) ---------------------------

/// The window run's shared context (driver-internal; the public surface
/// is [`run_skip_window`]). Profile resolution happens ONCE before the
/// loop (fail-fast: an unresolvable role refuses before any transport).
struct WindowRun<'a> {
    store: &'a Store,
    client: &'a LlmClient,
    journal: &'a Journal,
    registry: &'a Registry,
    config_name: &'a str,
    pc: &'a EntityId,
    rules: &'a str,
    pc_state: &'a str,
    profile_id: String,
    model: String,
}

/// The committed simulation checkpoint ref names, probed ONCE (§4:
/// registry-probe anchor — string membership, never lexicographic day
/// parsing; `list_refs` orders by name, so `sim-tick-d10` sorts before
/// `sim-tick-d2`).
fn committed_checkpoint_names(store: &Store) -> Result<Vec<String>, PipelineError> {
    let refs = store
        .list_refs(Some(RefKind::Checkpoint))
        .map_err(|e| driver_error("skip_window", format!("checkpoint registry probe: {e}")))?;
    Ok(refs
        .iter()
        .map(|handle| handle.name.as_str().to_string())
        .collect())
}

/// Whether day `d` is committed: its deterministic checkpoint ref
/// (T1 [`day_checkpoint_ref`]) is a member of the probed name set
/// (string membership — no ref/day parsing).
fn day_committed(committed: &[String], day: i64) -> Result<bool, PipelineError> {
    let expected = day_checkpoint_ref(day)
        .map_err(|e| driver_error("skip_window", format!("checkpoint ref for day {day}: {e}")))?;
    Ok(committed.iter().any(|name| name == expected.as_str()))
}

/// Derive the rerun anchor (§4): last committed day + 1, clamped to
/// `[start, end]`; committed days are NOT re-run. `Ok((resume_day,
/// true))` marks a fully committed window (a no-op rerun: zero days to
/// simulate); `Ok((start, false))` a nothing-committed window.
fn resume_anchor(store: &Store, start: i64, end: i64) -> Result<(i64, bool), PipelineError> {
    let committed = committed_checkpoint_names(store)?;
    let mut last_committed: Option<i64> = None;
    for day in start..=end {
        if day_committed(&committed, day)? {
            last_committed = Some(day);
        }
    }
    match last_committed {
        None => Ok((start, false)),
        Some(last) if last >= end => Ok((end, true)),
        // `last < end` ⇒ `last + 1 <= end`: no overflow in this branch.
        Some(last) => Ok((last + 1, false)),
    }
}

/// Window validation (§3): `end_day ≥ start_day`; the start is adjacent
/// (`start == current + 1`) or in a replay range (`start ≤ current ≤
/// end`); a non-adjacent forward start is the named DayGap (the
/// chronicle stays contiguous). Returns the current calendar day.
fn validate_window(store: &Store, start: i64, end: i64) -> Result<i64, PipelineError> {
    if end < start {
        return Err(driver_error(
            "skip_window",
            format!("window [{start}, {end}] is empty: end day must be ≥ start day"),
        ));
    }
    if start < 0 {
        return Err(driver_error(
            "skip_window",
            format!("window start day {start} is negative"),
        ));
    }
    let current = get_current_day(store)
        .map_err(|e| driver_error("skip_window", format!("calendar state: {e}")))?
        .ok_or_else(|| {
            driver_error(
                "skip_window",
                "play state is uninitialized; call init_play_state first".to_string(),
            )
        })?;
    // Adjacent first run, or a replay range anchored at the calendar.
    if current.checked_add(1) != Some(start) && !(start..=end).contains(&current) {
        return Err(driver_error(
            "skip_window",
            SimulationError::DayGap {
                current,
                target: start,
            }
            .to_string(),
        ));
    }
    Ok(current)
}

/// Per-day calendar ownership (§3, the tick.rs:437-449 discipline
/// computed from the anchor): first run (`current + 1 == d`) ADVANCES;
/// replay (`current == d`) does NOT; else the named DayGap.
fn day_ownership(current: i64, day: i64) -> Result<bool, PipelineError> {
    if current.checked_add(1) == Some(day) {
        Ok(true)
    } else if current == day {
        Ok(false)
    } else {
        Err(driver_error(
            "day_unit",
            SimulationError::DayGap {
                current,
                target: day,
            }
            .to_string(),
        ))
    }
}

/// One per-day commit unit (§2.1/§4, the tick.rs:511-576 sequence
/// re-expressed — not extracted): profile-bound journaled Simulation call
/// keyed `(sim_tick_d<d>, 3)` → two-stage pass → tier-1 promotion →
/// `advance_day(1)` → `store.checkpoint` barrier — as ONE atomic unit
/// (the staged txn opens on the first StoreWrite and the barrier commits
/// it; a mid-day failure aborts and never commits a partial day). The
/// barrier runs ONLY on `Outcome::Success`.
async fn run_day_unit(run: &WindowRun<'_>, day: i64) -> Result<BatchDayReport, PipelineError> {
    let pass_id =
        tick_pass_id(day).map_err(|e| driver_error("day_unit", format!("pass id: {e}")))?;

    // 1. Calendar ownership (§3): first run advances, replay does not.
    let current = get_current_day(run.store)
        .map_err(|e| driver_error("day_unit", format!("calendar state: {e}")))?
        .ok_or_else(|| {
            driver_error(
                "day_unit",
                "play state is uninitialized; call init_play_state first".to_string(),
            )
        })?;
    let advance = day_ownership(current, day)?;
    // First run: `day_before == current == day - 1`; replay: the tick's
    // discipline pins `day_before = day_after - 1` (tick.rs:440) — both
    // branches agree.
    let day_before = day
        .checked_sub(1)
        .ok_or_else(|| driver_error("day_unit", format!("day {day} has no predecessor")))?;

    // 1b. LOD planning (0010-T5 §4): build the same world snapshot the
    //     tick driver builds, resolve the Simulation template
    //     (content_hash binding + budget), and plan the day BEFORE
    //     assembly — the per-entity fidelity directives fold into the
    //     `rules` slot VALUE (OQ-1 option (a), adjudicated 2026-12-14),
    //     so the journaled call sees the folded prompt. Every read is a
    //     deterministic DAL window (ORDER BY id); deadline statuses are
    //     computed against the INJECTED day (no wall clock).
    let template = resolve(run.store, run.config_name, Role::Simulation)
        .map_err(|e| driver_error("day_unit", format!("prompt-template resolution: {e}")))?;
    let characters = list_characters(run.store, None, None)
        .map_err(|e| driver_error("day_unit", format!("character pre-read: {e}")))?
        .into_iter()
        .map(|character| character.id)
        .collect();
    let orgs = list_orgs(run.store, None)
        .map_err(|e| driver_error("day_unit", format!("org pre-read: {e}")))?
        .into_iter()
        .map(|org| org.id)
        .collect();
    let mut threads = Vec::new();
    for thread in list_threads(run.store, None)
        .map_err(|e| driver_error("day_unit", format!("thread pre-read: {e}")))?
    {
        let clock = thread_clock(run.store, &thread.id)
            .map_err(|e| driver_error("day_unit", format!("thread clock: {e}")))?;
        let deadline = deadline_status(run.store, &thread.id, day)
            .map_err(|e| driver_error("day_unit", format!("deadline status: {e}")))?;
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
    let arcs = list_arcs(run.store, None)
        .map_err(|e| driver_error("day_unit", format!("arc pre-read: {e}")))?
        .into_iter()
        .map(|arc| ArcSummary {
            id: arc.id,
            status: arc.status,
        })
        .collect();
    // Hoisted for B2: ONE protected pre-read shared by the LOD inputs
    // and the bookkeeping context — the tick.rs block-4b "no second
    // query" discipline (the tick re-expresses its T5-era inline LOD
    // call; here the single read binds once and rides both consumers.
    // Pure deterministic read with no write between the consumers, so
    // the read point is immaterial).
    let protected = protected_event_ids(run.store)
        .map_err(|e| driver_error("day_unit", format!("protected-event pre-read: {e}")))?;
    // T12 anchoring (P5: one resolver, two consumers — the LOD planner
    // and the validation gate share ONE anchored_entities output).
    let anchored_set = anchored_entities(run.store, run.pc, day)
        .map_err(|e| driver_error("day_unit", format!("anchoring pre-read: {e}")))?;
    let lod_inputs = LodInputs {
        pc: run.pc.clone(),
        day,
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
        player_agreed: protected.iter().cloned().collect(),
    };
    let lod_plan = plan_lod(&lod_inputs, &template.simulation_budget);
    let directives = fidelity_directives(&lod_plan);

    // 2. Assembly (writes NOTHING — wiring.rs:448-449). The Simulation
    //    template fills `[rules, calendar_date, pc_state]`;
    //    `calendar_date` fills automatically from `inputs.day`.
    let mut slot_values = BTreeMap::new();
    // OQ-1 option (a): the LOD fidelity directives fold into the rules
    // slot VALUE — appended after the existing rules text, only when
    // non-empty. Zero config/vocab change (SLOT_VOCABULARY stays
    // closed — the T2 D-5 guardrail).
    let mut rules_slot = run.rules.to_string();
    if !directives.is_empty() {
        if !rules_slot.is_empty() && !rules_slot.ends_with('\n') {
            rules_slot.push('\n');
        }
        rules_slot.push_str(&directives);
    }
    slot_values.insert("rules".to_string(), rules_slot);
    slot_values.insert("pc_state".to_string(), run.pc_state.to_string());
    let assembled = assemble_phase(
        run.store,
        &pass_id,
        AssemblyInputs {
            config_name: run.config_name.to_string(),
            role: Role::Simulation,
            audience: Visibility::Gm,
            day,
            scope: None,
            slot_values,
            queued_tracker: None,
            authoritative: Vec::new(),
            recall_items: Vec::new(),
        },
    )?;

    // 3. Pre-read (deterministic DAL window, store/event.rs:750). The
    //    tick's future-event/protected pre-reads are NOT repeated: the
    //    reconcile flag row is a per-tick artifact (§2.1).
    let day_before_date = date_of(day_before)?;
    let day_after_date = date_of(day)?;
    let day_events = list_events_scheduled_between(run.store, day_before_date, day_after_date)
        .map_err(|e| driver_error("day_unit", format!("day-event pre-read: {e}")))?;

    // 3b. Bookkeeping pre-reads (0010-T6 §4.2 B2, T5 block-2b
    //    precedent): driver-owned and impure — the pass body stays pure
    //    (§2: store reads ride the context). ONE state per OPEN thread
    //    (`list_threads` order: by id — deterministic): full-log clock
    //    projection + deadline status (vs the simulated day) + the
    //    effective deadline day; the `[day_before, day_after]` INCLUSIVE
    //    `thread.progress` window (the boundary convention MIRRORS the
    //    day_events preload exactly, store/event.rs:746-768 — pinned by
    //    the tick's seam boundary test); the existing-chronicle key set
    //    for referenced objective conditions (targeted ordered queries);
    //    and the cat-1 protected set — the hoisted pre-read above (no
    //    second query). The tick.rs block-4b mirror: B2 folds the
    //    IDENTICAL `bookkeeping` payload into the `sim.day_start` row
    //    (byte-identity vs `run_day_tick`, pinned by the identity test).
    let mut bookkeeping_threads = Vec::new();
    for thread in list_threads(run.store, None)
        .map_err(|e| driver_error("day_unit", format!("thread pre-read: {e}")))?
    {
        if thread.status != ThreadStatus::Open {
            continue;
        }
        let clock = thread_clock(run.store, &thread.id)
            .map_err(|e| driver_error("day_unit", format!("thread clock: {e}")))?;
        let deadline = deadline_status(run.store, &thread.id, day)
            .map_err(|e| driver_error("day_unit", format!("deadline status: {e}")))?;
        let deadline_effective_day = bookkeeping_effective_day(run.store, "day_unit", &thread)?;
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
        run.store,
        &RecordFilter {
            day_range: Some((day_before, day)),
            rtype: Some(PROGRESS_RTYPE.to_string()),
            ..Default::default()
        },
        None,
    )
    .map_err(|e| driver_error("day_unit", format!("progress-window pre-read: {e}")))?;
    let mut window_map: BTreeMap<EntityId, WindowIncrement> = BTreeMap::new();
    for row in progress_rows {
        let increment = parse_progress_payload(&row.payload)
            .map_err(|e| driver_error("day_unit", format!("progress-window payload: {e}")))?;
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
    let window_increments = window_map.into_values().collect();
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
        let rows = run
            .store
            .query(
                "SELECT id FROM chronicle WHERE pass_id = ? AND step_seq = ?",
                &[Value::Text(pass_id.clone()), Value::Integer(*step_seq)],
            )
            .map_err(|e| driver_error("day_unit", format!("chronicle-key pre-read: {e}")))?;
        if !rows.is_empty() {
            chronicle_keys.insert((pass_id.clone(), *step_seq));
        }
    }

    // 4. ONE journaled call (driver-side, step_seq 3 — the single-run
    //    design). Replay identity keys on content hashes, never commit
    //    hashes (game_system.md:1428-1429): a rerun Reinjects the
    //    recorded output verbatim with ZERO transport calls.
    let prompt = render_prompt(&assembled);
    let call = ModelCallEffect {
        profile_id: run.profile_id.clone(),
        input_hash: sha256_hex(prompt.as_bytes()),
        model: run.model.clone(),
    };
    let simulated_output = exec_journaled_call(
        run.journal,
        run.client,
        run.registry,
        &JournaledCall {
            pass_id: &pass_id,
            step_seq: SIMULATE_STEP,
            role: Role::Simulation,
            prompt: &prompt,
            call: &call,
        },
    )
    .await?;

    // 5. Run the two-stage pass ONCE with `simulated_output` fixed
    //    (single-run — the tick.rs:525-549 precedent). The executor never
    //    rides the context: a fresh DoltStoreExecutor +
    //    PipelineCommitExecutor wraps the store per pass run, so the
    //    day's staged txn opens here and the barrier below commits it.
    // T7 seam preloads (0010-T7 §4.1/§4.2): the SHARED window
    // pre-read helper over the single simulated day `[day, day]` —
    // the same helper the tick driver and the sweep use (B2
    // byte-identity). Driver-side, pre-pass: the window reflects the
    // committed log; this day's rows land at the barrier below.
    let t7 = bookkeeping_window_preloads(run.store, "day_unit", (day, day), &pass_id)?;
    // T8 seam preloads (0010-T8 §4.1/§4.2): the SHARED T8 pre-read
    // helper over the single simulated day `[day, day]` — the same
    // helper the tick driver and the sweep use (B2 byte-identity).
    let t8 = bookkeeping_t8_preloads(run.store, "day_unit", (day, day))?;
    let ctx = BatchContext {
        pass_id: pass_id.clone(),
        day_before,
        day_after: day,
        store: run.store,
        pc: run.pc.clone(),
        day_events,
        bookkeeping_threads,
        window_increments,
        chronicle_keys,
        player_agreed_events: protected,
        simulated_output: simulated_output.clone(),
        t7,
        t8,
        // T9 is SWEEP-ONLY (§7a): `batch_day_pass` has no T9 stage, so
        // the day unit rides an EMPTY shape carrier (no pre-pass — the
        // inputs would have no consumer; the two-stage day pass
        // re-expresses the tick's pinned step ids).
        t9: T9SeamInputs {
            events: Vec::new(),
            owned_items: Vec::new(),
            catalog: Vec::new(),
            protected: BTreeSet::new(),
            pc_attended: BTreeSet::new(),
            routed: Vec::new(),
        },
    };
    // T12 S2: the validation gate wraps the commit executor (F2a:
    // gated writes never reach the pipeline's state commit).
    let gate = ValidationGate::preload(run.store, anchored_set.clone(), day)
        .map_err(|e| driver_error("day_unit", format!("anchoring gate preload: {e}")))?;
    let mut dolt = DoltStoreExecutor::new(run.store);
    let commit = PipelineCommitExecutor::new(&mut dolt);
    let mut executor = ValidationGateExecutor::new(commit, gate);
    // Fully-qualified: the local `run` binding shadows the imported flow
    // spine within this function.
    match crate::flow::run(&batch_day_pass(), &pass_id, ctx, &mut executor) {
        Outcome::Success { .. } => {}
        Outcome::Failed(f) => return Err(PipelineError::StageFailed(f.error)),
        // Unreachable in T3 (no RequestApproval emitted — §2.2; T9 is
        // SWEEP-ONLY, §7a — `batch_day_pass` never grows a T9 stage);
        // named rather than unwritten (the tick's named-Paused arm
        // precedent — tick.rs:1071-1082; the old tick.rs:546-548 cite
        // drifted when the T9 wiring landed).
        Outcome::Paused { resume_step, .. } => {
            return Err(driver_error(
                "day_unit",
                format!("pass paused at step {resume_step}"),
            ));
        }
    }

    // 6. Tier-1 promotion (driver-owned, AFTER the pass). The summary
    //    text is the simulation output verbatim; the sources are this
    //    day's chronicle row ids (steps 2/5 — the day facts). A FRESH
    //    CompactionContext per day (the wired-turn precedent); the
    //    content-hash gate makes a re-run skip (⇒ `promoted: false`).
    let chronicle_ids = vec![
        summary_id_for(&pass_id, COLLECT_STEP),
        summary_id_for(&pass_id, SUMMARIZE_STEP),
    ];
    let mut cctx = CompactionContext::new(run.store, &pass_id, day);
    let compaction = promote_turn_summary(&mut cctx, &simulated_output, &chronicle_ids)
        .await
        .map_err(|e| driver_error("day_unit", format!("summary promotion: {e}")))?;

    // 7. Calendar advance + the checkpoint barrier (§4). The advance is
    //    conditional (a replay must not advance twice); the barrier runs
    //    on EVERY Success so the day's chronicle rows, the tier-1 summary
    //    row, and the (conditional) advance commit as ONE atomic day
    //    unit. A failed stage returned above and never reaches this
    //    barrier — a mid-window failure loses only the failed day.
    if advance {
        advance_day(run.store, 1)
            .map_err(|e| driver_error("day_unit", format!("calendar advance: {e}")))?;
    }
    let checkpoint = run
        .store
        .checkpoint(&pass_id, &format!("day tick {pass_id}"))
        .map_err(|e| driver_error("day_unit", format!("checkpoint barrier: {e}")))?;

    Ok(BatchDayReport {
        pass_id,
        day,
        checkpoint,
        chronicle_ids,
        simulated_output,
        promoted: compaction.promoted > 0,
        manifest: lod_plan.manifest,
    })
}

/// The sweep's window-scoped pass id (0010-T6 §3.5/§4.3):
/// `sim_sweep_d<start>_d<end>` — grammar-safe (`^[a-z][a-z0-9_]*$`,
/// the pass_id.rs discipline), INJECTIVE (decimal day numbers, no
/// padding; `validate_window` guarantees `start >= 0`), window-scoped
/// so distinct windows never collide, and IDENTICAL across re-runs of
/// the same window so the upsert keys never move (idempotent rows).
fn sweep_pass_id(start: i64, end: i64) -> String {
    format!("sim_sweep_d{start}_d{end}")
}

/// Re-run guard (§4.3, T7 extension 0010-T7 §3.6 + T8 extension
/// 0010-T8 §4.3 + T9 extension 0010-T9b §7b): true when ALL EIGHT
/// sweep rows of the window-scoped pass (T6 steps 1/2 + T7 steps 3/4 +
/// T8 steps 5/6/7 + T9 step 8) already exist — the sweep already ran
/// for this window. A re-run would replay IDENTICAL upserts, which
/// leave the dolt working tree clean and make the plain commit below
/// fail ("nothing to commit, working tree clean" — proven empirically
/// against doltlite); the guard turns a committed-window re-run into a
/// no-op success, mirroring the day-unit resume-anchor philosophy. A
/// PARTIAL failure (a row leaked into the working set before a failed
/// barrier) is NOT guarded: the incomplete set re-runs, the upserts
/// rewrite the rows, the commit sees the change and converges.
fn sweep_rows_committed(store: &Store, pass_id: &str) -> Result<bool, PipelineError> {
    let rows = store
        .query(
            "SELECT step_seq FROM chronicle WHERE pass_id = ?",
            &[Value::Text(pass_id.to_string())],
        )
        .map_err(|e| driver_error("window_sweep", format!("sweep re-run probe: {e}")))?;
    let steps: BTreeSet<i64> = rows
        .iter()
        .filter_map(|row| row.get(0).and_then(|v| v.as_i64()))
        .collect();
    Ok(steps.contains(&(SWEEP_DEADLINES_STEP as i64))
        && steps.contains(&(SWEEP_OBLIGATIONS_STEP as i64))
        && steps.contains(&(SWEEP_PROPAGATION_STEP as i64))
        && steps.contains(&(SWEEP_DRIFT_STEP as i64))
        && steps.contains(&(SWEEP_RESOURCE_DRIFT_STEP as i64))
        && steps.contains(&(SWEEP_PLOT_REVIEW_STEP as i64))
        && steps.contains(&(SWEEP_CONSISTENCY_STEP as i64))
        && steps.contains(&(SWEEP_SCHEDULE_STEP as i64)))
}

/// The window-scoped bookkeeping preloads (§4.3; the
/// [`window_bookkeeping_preloads`] bundle — a named shape, not a bare
/// tuple).
struct SweepPreloads {
    threads: Vec<ThreadState>,
    increments: Vec<WindowIncrement>,
    chronicle_keys: BTreeSet<(String, i64)>,
    player_agreed_events: BTreeSet<EntityId>,
    /// T7 seam preloads (0010-T7 §4.1/§4.3): the shared window
    /// pre-reads for the `[start, end]` sweep window.
    t7: BookkeepingWindowPreloads,
    /// T8 seam preloads (0010-T8 §4.1/§4.3): the shared T8 pre-reads
    /// (items/orgs/arcs/characters/events/dangling) for the
    /// `[start, end]` sweep window — read by the SHARED
    /// [`bookkeeping_t8_preloads`] helper (tick + day-unit drivers
    /// share it verbatim — B2 byte-identity).
    t8: BookkeepingT8Preloads,
}

/// Window-scoped bookkeeping preloads (§4.3 — the day-unit 3b block
/// re-expressed at window granularity): ONE state per OPEN thread
/// (`list_threads` order: by id — deterministic): full-log clock
/// projection + deadline status computed against the WINDOW END + the
/// effective deadline day; the `[start, end]` INCLUSIVE `thread.progress`
/// window; the existing-chronicle key set for referenced objective
/// conditions (targeted ordered queries); and the cat-1 protected set.
/// Driver-owned and impure — the sweep stages stay PURE over the
/// context (§2: store reads ride the context).
fn window_bookkeeping_preloads(
    store: &Store,
    start: i64,
    end: i64,
) -> Result<SweepPreloads, PipelineError> {
    let mut bookkeeping_threads = Vec::new();
    for thread in list_threads(store, None)
        .map_err(|e| driver_error("window_sweep", format!("thread pre-read: {e}")))?
    {
        if thread.status != ThreadStatus::Open {
            continue;
        }
        let clock = thread_clock(store, &thread.id)
            .map_err(|e| driver_error("window_sweep", format!("thread clock: {e}")))?;
        let deadline = deadline_status(store, &thread.id, end)
            .map_err(|e| driver_error("window_sweep", format!("deadline status: {e}")))?;
        let deadline_effective_day = bookkeeping_effective_day(store, "window_sweep", &thread)?;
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
            day_range: Some((start, end)),
            rtype: Some(PROGRESS_RTYPE.to_string()),
            ..Default::default()
        },
        None,
    )
    .map_err(|e| driver_error("window_sweep", format!("progress-window pre-read: {e}")))?;
    let mut window_map: BTreeMap<EntityId, WindowIncrement> = BTreeMap::new();
    for row in progress_rows {
        let increment = parse_progress_payload(&row.payload)
            .map_err(|e| driver_error("window_sweep", format!("progress-window payload: {e}")))?;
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
    let window_increments = window_map.into_values().collect();
    // Chronicle keys referenced by open threads' objective conditions —
    // existence-checked with targeted ordered queries (the log is
    // authoritative; §3.3 completion liveness source).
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
            .map_err(|e| driver_error("window_sweep", format!("chronicle-key pre-read: {e}")))?;
        if !rows.is_empty() {
            chronicle_keys.insert((pass_id.clone(), *step_seq));
        }
    }
    let player_agreed_events = protected_event_ids(store)
        .map_err(|e| driver_error("window_sweep", format!("protected-event pre-read: {e}")))?;
    // T7 seam preloads (0010-T7 §4.1/§4.3): the SHARED window
    // pre-read helper over `[start, end]` — the same helper the tick
    // and day-unit drivers use (B2 byte-identity).
    let t7 = bookkeeping_window_preloads(
        store,
        "window_sweep",
        (start, end),
        &sweep_pass_id(start, end),
    )?;
    // T8 seam preloads (0010-T8 §4.1/§4.3): the SHARED T8 pre-read
    // helper over `[start, end]` — the same helper the tick and
    // day-unit drivers use (B2 byte-identity).
    let t8 = bookkeeping_t8_preloads(store, "window_sweep", (start, end))?;
    Ok(SweepPreloads {
        threads: bookkeeping_threads,
        increments: window_increments,
        chronicle_keys,
        player_agreed_events,
        t7,
        t8,
    })
}

/// Run the window sweep once (§2.2/§3.5, 0010-T6 §4.3, 0010-T7 §3.5,
/// 0010-T8 §4.3, 0010-T9b §7a): the EIGHT named pure bookkeeping
/// stages under the window-scoped pass id `sim_sweep_d<start>_d<end>`,
/// each emitting ONE chronicle row (steps 1-8 — step 8 is the T9
/// schedule-adjustment seam), then ONE plain commit. The sweep context
/// is WINDOW-scoped: `day_before`/`day_after` carry the window bounds
/// and the deadline statuses are computed against the WINDOW END. Zero
/// model calls — the stages are pure (AC4); the T9 seam's inputs ride
/// the driver-computed context (§1g).
fn run_window_sweep(
    store: &Store,
    pc: &EntityId,
    start: i64,
    end: i64,
) -> Result<(), PipelineError> {
    let pass_id = sweep_pass_id(start, end);

    // Re-run guard: all rows already committed ⇒ no-op success (the
    // guard's doc pins why the commit must stay off this path).
    if sweep_rows_committed(store, &pass_id)? {
        return Ok(());
    }

    // Window-scoped bookkeeping preloads (§4.3). The sweep pre-reads
    // no day events — `day_events` stays empty (the window is not a
    // day; the stages' `event_ids` input is the empty shape carrier).
    let preloads = window_bookkeeping_preloads(store, start, end)?;
    // T9 seam inputs (0010-T9b §1g option (a)): driver-precomputed
    // schedule-inspection preloads + the PC-attended set (§2c binding —
    // the tick driver's fn reused verbatim) + the merged routed
    // passthrough items — stage purity keeps sweep_schedule_stage pure
    // over the context. The routed inputs REPLAY the PURE T6/T7/T8
    // plan calls over the SAME preloads/window (pinned option:
    // duplicate pure computation — outputs byte-identical to the
    // stage-local reports of steps 1/2/4/6; the tick driver's pre-pass
    // is the wiring template, window-granular).
    let schedule = schedule_preloads(store, (start, end))
        .map_err(|e| driver_error("window_sweep", format!("schedule pre-read: {e}")))?;
    let pc_attended = pc_attended_events(store, pc)
        .map_err(|e| driver_error("window_sweep", format!("pc-attended arc read: {e}")))?;
    let bk_input = BookkeepingInput {
        day_before: start,
        day_after: end,
        // Shape invariant carrier only — identical to the sweep stages
        // (§3.2: the sweep pre-reads no day events).
        event_ids: &[],
        threads: &preloads.threads,
        window_increments: &preloads.increments,
        chronicle_keys: &preloads.chronicle_keys,
        player_agreed_events: &preloads.player_agreed_events,
    };
    let deadlines_clocks_report = plan_deadlines_clocks(&bk_input);
    let obligations_report = plan_obligations(&bk_input);
    let t8_fold = plan_t8_fold(
        &preloads.t8,
        &preloads.t7.window_records,
        &preloads.threads,
        pc,
        (start, end),
        &deadlines_clocks_report,
        &obligations_report,
    );
    let window_scopes: BTreeSet<String> = preloads
        .t7
        .window_records
        .iter()
        .map(|record| record.scope.clone())
        .collect();
    let drift = plan_drift(&DriftInput {
        edges: &preloads.t7.edges,
        window_scopes: &window_scopes,
        existing_evolution: &preloads.t7.existing_evolution,
        existing_drift: &preloads.t7.existing_drift,
        pc,
        day_after: end,
    });
    let routed = merge_routed_items(
        &t8_fold.consistency.flags,
        &obligations_report.items,
        &deadlines_clocks_report.items,
        &drift.proposals,
        &t8_fold.plot_review.assessments,
    );
    let ctx = BatchContext {
        pass_id: pass_id.clone(),
        day_before: start,
        day_after: end,
        store,
        pc: pc.clone(),
        day_events: Vec::new(),
        bookkeeping_threads: preloads.threads,
        window_increments: preloads.increments,
        chronicle_keys: preloads.chronicle_keys,
        player_agreed_events: preloads.player_agreed_events,
        simulated_output: String::new(),
        t7: preloads.t7,
        t8: preloads.t8,
        t9: T9SeamInputs {
            events: schedule.events,
            owned_items: schedule.owned_items,
            catalog: schedule.catalog,
            protected: schedule.protected,
            pc_attended,
            routed,
        },
    };
    // A fresh executor pair per pass run (the day-unit precedent): the
    // chronicle upserts ride the connection; the barrier below versions
    // them into dolt history.
    // T12 S2: the validation gate wraps the commit executor (F2a). The
    // sweep gate preloads the window-END day with a fresh
    // anchored_entities read (documented coarseness: interior days are
    // out of scope; P5: the same resolver the LOD planner would use).
    let anchored_set = anchored_entities(store, pc, end)
        .map_err(|e| driver_error("window_sweep", format!("anchoring pre-read: {e}")))?;
    let gate = ValidationGate::preload(store, anchored_set, end)
        .map_err(|e| driver_error("window_sweep", format!("anchoring gate preload: {e}")))?;
    let mut dolt = DoltStoreExecutor::new(store);
    let commit = PipelineCommitExecutor::new(&mut dolt);
    let mut executor = ValidationGateExecutor::new(commit, gate);
    match run(&window_sweep_pass(), &pass_id, ctx, &mut executor) {
        Outcome::Success { .. } => {}
        Outcome::Failed(f) => return Err(PipelineError::StageFailed(f.error)),
        // T9b (0010-T9b §1e/§3a): REACHABLE since the T9 stage (step 8,
        // runner index 7 — ⚠ resume_step is the RUNNER index here, the
        // row is `#8`) can emit RequestApproval (a player-facing item
        // pending — §1e). The named Paused error terminates the
        // invocation: pause = signal, not gate (§3b pinned — the commit
        // barrier below never runs: no dolt versioning, no sweep ref;
        // re-invocation is idempotent and apply is caller-driven). NB:
        // pre-pause chronicle rows remain visible WHEN the wiring upsert
        // path autocommits them — i.e. when no open absorbing txn exists
        // (wiring.rs; §3b correction in the T9b findings); in a day-fold
        // world that emits domain inserts the rows stay working-set-only
        // until the txn resolves. Both behaviors are pinned in the
        // t7/t8 seam tests.
        Outcome::Paused { resume_step, .. } => {
            return Err(driver_error(
                "window_sweep",
                format!("sweep paused at step {resume_step}"),
            ));
        }
    }

    // Commit point (§4.3): a PLAIN commit — dolt_add -A + dolt_commit,
    // NO save ref (the per-day refs remain the recovery anchors, AC2;
    // the sweep exposes no CheckpointInfo surface). Reached ONLY on
    // Success: a failed stage returned above and never reaches this
    // barrier — a failed sweep commits nothing. (Edge class shared with
    // the day unit: if both upserts landed in the working set but this
    // barrier failed, the rows ride the working set until the next
    // barrier — the guard then sees the complete set and skips, which
    // converges either way.)
    store
        .commit(&format!("window sweep {pass_id}"))
        .map_err(|e| driver_error("window_sweep", format!("sweep commit barrier: {e}")))?;
    Ok(())
}

/// Skip/catch-up window driver (0010-T3, §2-§6): ONE invocation IS "one
/// batched pass per window" (the T2 pause precedent — driver-level
/// orchestration semantics). Every simulated day carries the identical
/// ids/refs/journal keys the same day would have under
/// [`super::run_day_tick`] (no collisions — rows upsert on identical
/// ids): day-scoped pass id `sim_tick_d<d>` from the T1 builder, journaled
/// observation `(sim_tick_d<d>, 3)`, chronicle rows `#2`/`#5`, tier-1
/// summary, `save.checkpoint.sim-tick-d<d>` ref.
///
/// Sequence: window validation (§3) → profile resolution (ONCE, before
/// any transport) → registry-probe rerun anchor (§4 — committed days are
/// NOT re-run; a fully committed window is a no-op success) → per-day
/// commit units ascending (§2.1, each ONE atomic unit) → the window
/// sweep (§2.2, once per invocation; its own re-run guard) → the
/// calendar post-condition (§3: after the window, the calendar sits at
/// `end_day`).
///
/// # Errors
///
/// Named failures only (closed [`PipelineError`]):
/// [`PipelineError::StageFailed`] at step `skip_window` (window
/// validation, registry probe, resume anchor, post-condition), `day_unit`
/// (per-day commit unit — including the named
/// [`SimulationError::DayGap`] ownership refusals), or `window_sweep`
/// (the sweep stages + their commit barrier); [`PipelineError::ProfileUnresolved`] before
/// any transport; [`PipelineError::ReInvokeExhausted`] from the journaled
/// call's bounded re-invoke path.
// 10 params per the §4 driver surface (the run_day_tick precedent: the
// threads/arcs dal `too_many_arguments` allow).
#[allow(clippy::too_many_arguments)]
pub async fn run_skip_window(
    store: &Store,
    client: &LlmClient,
    journal: &Journal,
    registry: &Registry,
    start_day: i64,
    end_day: i64,
    config_name: &str,
    pc: &EntityId,
    rules: &str,
    pc_state: &str,
) -> Result<BatchReport, PipelineError> {
    // 1. Window validation (§3) + the calendar anchor.
    validate_window(store, start_day, end_day)?;

    // 2. Profile resolution BEFORE any transport (named ProfileUnresolved
    //    refusal, never a silent fallback — the tick.rs:451-453
    //    precedent), resolved ONCE for the whole window.
    let (profile_id, model) = resolve_role_profile(store, registry, config_name, Role::Simulation)?;

    // 3. Rerun anchor (§4): probe the ref registry ONCE; committed days
    //    are NOT re-run (a mid-window failure loses only the failed day).
    let (resume_day, fully_committed) = resume_anchor(store, start_day, end_day)?;

    let run = WindowRun {
        store,
        client,
        journal,
        registry,
        config_name,
        pc,
        rules,
        pc_state,
        profile_id,
        model,
    };

    // 4. Per-day commit units (§2.1/§4), ascending. Each is ONE atomic
    //    unit (rows + promotion + advance + barrier); the barrier runs
    //    only on Success, so a failed stage never commits a partial day.
    let mut days = Vec::new();
    if !fully_committed {
        for day in resume_day..=end_day {
            days.push(run_day_unit(&run, day).await?);
        }
    }

    // 5. Window sweep (§2.2): once per invocation, after the last day's
    //    barrier (or immediately for a no-op rerun) — the two named pure
    //    bookkeeping stages (0010-T6) under the window-scoped pass id,
    //    with their own re-run guard (a committed window re-runs as a
    //    no-op); T9/T13 approvals would land as its LAST effect.
    run_window_sweep(store, pc, start_day, end_day)?;

    // 6. Post-condition (§3): the calendar sits at `end_day` — every day
    //    of the window committed (fresh runs advanced; replays
    //    re-anchored). A mismatch names the divergence rather than
    //    returning a window whose calendar drifted.
    let final_day = get_current_day(store)
        .map_err(|e| driver_error("skip_window", format!("calendar state: {e}")))?
        .ok_or_else(|| driver_error("skip_window", "play state vanished mid-window".to_string()))?;
    if final_day != end_day {
        return Err(driver_error(
            "skip_window",
            format!("window ended with calendar at day {final_day}, expected {end_day}"),
        ));
    }

    Ok(BatchReport {
        start_day,
        end_day,
        days,
        sweep_ran: true,
    })
}
