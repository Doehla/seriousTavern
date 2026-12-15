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
//! 2. **Window sweep** — once, after the last day's barrier: a PURE
//!    marker stage (the T2 `pause_stage` precedent, tick.rs:192-198);
//!    T6-T8 plug pure bookkeeping stages in HERE, once per window.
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

use std::collections::BTreeMap;

use crate::arcs::list_arcs;
use crate::assembly::{AssembledPrompt, AssemblyInputs};
use crate::calendar::{Date, advance_day, get_current_day};
use crate::campaign::sha256_hex;
use crate::characters::list_characters;
use crate::chronicle::{ChronicleRecord, Provenance, Visibility, append_effect};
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
use crate::threads::{ThreadStatus, deadline_status, list_threads, thread_clock};

use super::{
    ArcSummary, LodInputs, LodManifest, SimulationError, ThreadSummary, day_checkpoint_ref,
    fidelity_directives, plan_lod, protected_event_ids, tick_pass_id,
};

/// Pass name for the two-stage per-day pass (informational; journaled
/// identity keys on the day's `sim_tick_d<day>` pass id + step seq).
const DAY_PASS_NAME: &str = "batch_day";

/// Pass name for the window-sweep marker pass (informational; §5 step
/// name `window_sweep`).
const SWEEP_PASS_NAME: &str = "window_sweep";

/// Scope segment every batch chronicle row carries (§1.2 grammar) — the
/// tick's scope: a batched day carries the same row shape as the same day
/// ticked by [`super::run_day_tick`].
const BATCH_SCOPE: &str = "simulation";

// Stage names (two-stage per-day pass, §2.1; step_seq = index in the
// stages vector — the ROW step constants below are separate).
const COLLECT_STAGE: &str = "collect";
const SUMMARIZE_STAGE: &str = "summarize";

/// The window-sweep marker stage (§2.2): a PURE marker in T3; T6-T8 plug
/// pure bookkeeping stages in here, once per window.
const SWEEP_STAGE: &str = "window_sweep";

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
    /// The journaled Simulation call's output (driver pre-fetched).
    pub simulated_output: String,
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
/// day THIS invocation simulated, and the sweep marker. Mirrors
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
    /// The window-sweep marker ran (§2.2) — a PURE stage in T3 (no
    /// effects, zero model calls); T6-T8 bookkeeping lands here, once per
    /// window.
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
/// `{day_before, day_after, event_ids}`, provenance Authored, day =
/// `day_after`, chronicle step constant [`COLLECT_STEP`]). The
/// T6-T8 deterministic-delta passes consume this boundary record (seam).
fn collect_stage<'a>(ctx: &BatchContext<'a>) -> Result<(BatchContext<'a>, Vec<Effect>), FlowError> {
    let event_ids = ctx
        .day_events
        .iter()
        .map(|event| event.event_id.as_str().to_string())
        .collect::<Vec<_>>();
    let payload = serde_json::json!({
        "day_before": ctx.day_before,
        "day_after": ctx.day_after,
        "event_ids": event_ids,
    });
    let effect = batch_row_effect(
        ctx,
        COLLECT_STEP,
        "sim.day_start",
        payload,
        Provenance::Authored,
        COLLECT_STAGE,
    )?;
    Ok((ctx.clone(), vec![effect]))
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
/// `sim.report` are per-tick artifacts, not day facts; the window-level
/// flag/report belongs to T9 / later digest tickets). Later tickets
/// split/insert stage bodies without reworking this builder (T5 LOD,
/// T6-T8 bookkeeping — the tick.rs:345-349 precedent).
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

/// The window-sweep marker stage (§2.2): a PURE MARKER in T3 (the T2
/// `pause_stage` precedent, tick.rs:192-198) — no effects, zero model
/// calls. T6-T8 plug pure bookkeeping stages in HERE, once per window;
/// T9 approvals + T13 chapter-close confirmation land as the sweep's
/// LAST effect (`RequestApproval`, flow/effect.rs:29-36) — a paused
/// window returns the named Paused error exactly as tick.rs:546-548.
fn sweep_stage<'a>(ctx: &BatchContext<'a>) -> Result<(BatchContext<'a>, Vec<Effect>), FlowError> {
    Ok((ctx.clone(), Vec::new()))
}

/// Assemble the window-sweep pass (§2.2): a single pure marker stage.
pub fn window_sweep_pass<'a>() -> Pass<BatchContext<'a>> {
    Pass {
        name: SWEEP_PASS_NAME,
        stages: vec![Stage {
            name: SWEEP_STAGE,
            run: sweep_stage,
        }],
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
    let lod_inputs = LodInputs {
        pc: run.pc.clone(),
        day,
        profile_binding: template.content_hash.clone(),
        characters,
        orgs,
        threads,
        arcs,
        // The anchoring resolver does not exist yet (T12 owns it); the
        // seam stays empty in T5 (lod.rs LodInputs.anchored).
        anchored: Vec::new(),
        player_agreed: protected_event_ids(run.store)
            .map_err(|e| driver_error("day_unit", format!("protected-event pre-read: {e}")))?
            .into_iter()
            .collect(),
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
    let ctx = BatchContext {
        pass_id: pass_id.clone(),
        day_before,
        day_after: day,
        store: run.store,
        pc: run.pc.clone(),
        day_events,
        simulated_output: simulated_output.clone(),
    };
    let mut dolt = DoltStoreExecutor::new(run.store);
    let mut executor = PipelineCommitExecutor::new(&mut dolt);
    // Fully-qualified: the local `run` binding shadows the imported flow
    // spine within this function.
    match crate::flow::run(&batch_day_pass(), &pass_id, ctx, &mut executor) {
        Outcome::Success { .. } => {}
        Outcome::Failed(f) => return Err(PipelineError::StageFailed(f.error)),
        // Unreachable in T3 (no RequestApproval emitted — §2.2); named
        // rather than unwritten (the tick.rs:546-548 precedent).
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

/// Run the window-sweep marker stage once (§2.2): a pure stage in T3 —
/// zero model calls, zero effects (the T2 `pause_stage` precedent). The
/// sweep context is WINDOW-scoped: `day_before`/`day_after` carry the
/// window bounds for the T6-T8 bookkeeping seams; the sweep's own commit
/// point is deferred until those stages add rows (T3's sweep is
/// effect-free, so no barrier is needed here).
fn run_window_sweep(
    store: &Store,
    pc: &EntityId,
    start: i64,
    end: i64,
) -> Result<(), PipelineError> {
    let ctx = BatchContext {
        pass_id: SWEEP_PASS_NAME.to_string(),
        day_before: start,
        day_after: end,
        store,
        pc: pc.clone(),
        day_events: Vec::new(),
        simulated_output: String::new(),
    };
    let mut dolt = DoltStoreExecutor::new(store);
    let mut executor = PipelineCommitExecutor::new(&mut dolt);
    match run(&window_sweep_pass(), SWEEP_PASS_NAME, ctx, &mut executor) {
        Outcome::Success { .. } => Ok(()),
        Outcome::Failed(f) => Err(PipelineError::StageFailed(f.error)),
        // Unreachable in T3 (the marker stage emits no RequestApproval);
        // named rather than unwritten (the tick.rs:546-548 precedent —
        // T9/T13 approvals land as the sweep's LAST effect).
        Outcome::Paused { resume_step, .. } => Err(driver_error(
            "window_sweep",
            format!("sweep paused at step {resume_step}"),
        )),
    }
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
/// sweep marker (§2.2, once per invocation) → the calendar post-condition
/// (§3: after the window, the calendar sits at `end_day`).
///
/// # Errors
///
/// Named failures only (closed [`PipelineError`]):
/// [`PipelineError::StageFailed`] at step `skip_window` (window
/// validation, registry probe, resume anchor, post-condition), `day_unit`
/// (per-day commit unit — including the named
/// [`SimulationError::DayGap`] ownership refusals), or `window_sweep`
/// (the sweep marker stage); [`PipelineError::ProfileUnresolved`] before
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
    //    barrier (or immediately for a no-op rerun) — a pure marker in
    //    T3; T6-T8 bookkeeping lands here, T9/T13 as its LAST effect.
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
