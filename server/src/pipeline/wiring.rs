//! T8a wiring core (0009-T8 D1/D3/D5): the generalized journal-aware exec
//! helper + the pipeline commit executor. T8b composes the full-turn
//! orchestrator (promote_turn_summary, recall write-path, assembly,
//! narration) on top of these two seams.
//!
//! The generalized helper preserves T4's verified contracts exactly
//! (pipeline/mod.rs, run_turn_pipeline — signature stable, behavior
//! unchanged):
//!
//! - **F1 Corrupt→absent** (T4 review F1; journal.rs:339-341 caller
//!   contract): only [`JournalError::Corrupt`] maps to "no record" ⇒
//!   ReInvoke(Absent) — the bounded machinery supersedes the bad line;
//!   Io / InvalidPassId stay hard failures.
//! - **Bounded re-invoke** (A4): a live failure retries exactly once; the
//!   second failure is the named failure ([`PipelineError::ReInvokeExhausted`]
//!   — D5). The T4 driver keeps its own mapping to
//!   [`PipelineError::ModelCall`] (pinned by
//!   `bounded_retry_second_failure_is_named`).
//! - **Reinject**: a hash-matched record re-enters verbatim — zero
//!   transport calls, no append (idempotent).
//!
//! The commit executor implements the D3/OQ-1 ruling: chronicle records
//! committed on the PIPELINE-EXECUTOR path use `INSERT OR REPLACE` keyed
//! `{pass_id}#{step_seq}` (repo precedent: prompt_config/dal.rs
//! `set_override`, calendar/state.rs `init_play_state`), so re-running the
//! SAME pass id against the SAME store replaces its rows instead of
//! colliding on the PK. Scope guard: the pipeline executor's commit path
//! ONLY — the general chronicle DAL (`chronicle::append`, OQ-5
//! duplicate-hard-error) is untouched.
//!
//! T8b adds the wired-turn orchestrator ([`run_wired_turn`]) on top:
//! recall → assembly → pipeline → turn-end compaction promotion, one
//! turn per call.
//!
//! V1 disposition — the assembly `audience` field is INERT in this
//! harness: no D-item defines a tagged-audience input source yet, and
//! `AssemblyInputs.audience` defaults to `Visibility::Gm` (the widest
//! lens — sees everything). The wired turn passes it through untouched
//! and deliberately does NOT filter assembled sections by audience;
//! audience-scoped rendering lands when a tagged input source does.

use crate::assembly::{
    ASSEMBLE_STAGE, AssembledPrompt, AssemblyContext, AssemblyInputs, RecallItem,
};
use crate::chronicle::{ChronicleRecord, Provenance, Visibility, append_effect};
use crate::compaction::{
    CompactionContext, CompactionReport, compression_check_tiers, promote_turn_summary,
    summary_id_for,
};
use crate::flow::{
    BadReason, DiscardedObservation, Effect, EffectExecutor, FlowError, GmDisposition, Journal,
    JournalError, JournalRecord, ModelCallEffect, Outcome, ReplayDecision, gm_disposition,
    load_bearing, replay_decision, run,
};
use crate::llm::{ChatMsg, LlmClient, Registry, Role};
use crate::pipeline::{
    CallSpec, PipelineError, TurnContext, TurnResult, run_turn_pipeline, summary::SUMMARY_STEP_SEQ,
    tracker::TRACKER_STEP_SEQ,
};
use crate::prompt_config;
use crate::recall::{RecallContext, recall_pass};
use crate::store::{Store, executor::DoltStoreExecutor};
use doltlite::Value as DbValue;
use serde_json::{Value as Json, json};

// --- error mapping (§9.1 named failures; mirrors pipeline/mod.rs) ----------

/// Journal I/O failure as a named-step failure (the pipeline error
/// vocabulary is closed; journal errors ride the executor-style shape).
fn journal_error(pass_id: &str, step_seq: usize, e: JournalError) -> PipelineError {
    PipelineError::StageFailed(FlowError::Effect {
        pass_id: pass_id.to_string(),
        step_seq,
        message: format!("journal error: {e}"),
    })
}

/// A stage-level failure at a named step.
fn stage_error(pass_id: &str, step_seq: usize, message: &str) -> PipelineError {
    PipelineError::StageFailed(FlowError::Effect {
        pass_id: pass_id.to_string(),
        step_seq,
        message: message.to_string(),
    })
}

// --- generalized journal-aware exec (D1; T4 contracts preserved) -----------

/// One journaled model call the generalized exec helper executes or replays
/// (T8b supplies one per stage: summary, tracker, narration, ...). The
/// bindings (`call`) are what a fresh journal record carries on re-invoke:
/// `{pass_id, step_seq, profile_id, input_hash, output, model}` (t4-brief
/// D5; gs:1356-1358; AC8) so replay reproduces the exact model.
pub struct JournaledCall<'a> {
    /// Pass identity the observation belongs to (grammar validated
    /// upstream by the caller — [`crate::pipeline::valid_pass_id`]).
    pub pass_id: &'a str,
    /// 0-based step index within the pass (journal lookup key half).
    pub step_seq: usize,
    /// The LLM role serving the call (profile resolution keys on it).
    pub role: Role,
    /// The prompt text for a live call (re-invoke only; Reinject ignores it).
    pub prompt: &'a str,
    /// The recorded call bindings (profile/model/input hash).
    pub call: &'a ModelCallEffect,
}

/// The generalized journal-aware exec helper (D1, F6 generalization of the
/// T4 driver-finalize pattern): lookup → replay decision → Reinject
/// (cached output verbatim, zero transport calls) or ReInvoke (profile
/// resolution, then bounded 1 retry → named failure) + fresh append
/// (last-write-wins supersedes).
///
/// Error vocabulary (D5):
/// - [`PipelineError::ProfileUnresolved`] — the role's chain (template
///   binding aside; `LlmConfig.roles` + fallbacks through
///   [`Registry::chain`]) resolves no profile. Resolution is an effect:
///   the failure is named BEFORE any transport call, never a silent
///   fallback (gs:1361-1363). Reinject never resolves (no live call).
/// - [`PipelineError::ReInvokeExhausted`] — the bounded re-invoke path
///   exhausted its single retry (A4; D5).
/// - [`PipelineError::StageFailed`] — journal I/O (other than Corrupt) or
///   a malformed recorded output.
pub async fn exec_journaled_call(
    journal: &Journal,
    client: &LlmClient,
    registry: &Registry,
    spec: &JournaledCall<'_>,
) -> Result<String, PipelineError> {
    // F1 (T4 review; journal.rs:339-341): a Corrupt lookup means the
    // sidecar holds no VALID record for the step (last-valid-wins — any
    // valid record supersedes corruption), so treat it as absent and take
    // the bounded ReInvoke path: re-invoke + append supersedes the bad
    // line (§9.2 discard + re-invoke). Io / InvalidPassId hard-fail.
    let record = match journal.lookup(spec.pass_id, spec.step_seq) {
        Ok(record) => record,
        Err(JournalError::Corrupt { .. }) => None,
        Err(e) => return Err(journal_error(spec.pass_id, spec.step_seq, e)),
    };
    match replay_decision(record.as_ref(), spec.call) {
        ReplayDecision::Reinject => {
            // Reuse the recorded output verbatim — no live call, no append
            // (idempotent; §9.2 L2118-2121: a hash match re-injects even
            // when the recorded output is semantically bad).
            record
                .and_then(|r| r.output.as_str().map(str::to_string))
                .ok_or_else(|| {
                    stage_error(
                        spec.pass_id,
                        spec.step_seq,
                        "journal record output is not a string",
                    )
                })
        }
        ReplayDecision::ReInvoke(_) => {
            // Resolution is an effect (D1/D5): an unresolvable role is a
            // named ProfileUnresolved failure, never a silent fallback and
            // never burned through the bounded retry path.
            let unresolved = match registry.chain(spec.role) {
                Ok(profiles) => profiles.is_empty(),
                Err(_) => true,
            };
            if unresolved {
                return Err(PipelineError::ProfileUnresolved { role: spec.role });
            }
            let text = invoke_bounded_general(client, spec).await?;
            // Fresh record supersedes (last-write-wins); bindings pin the
            // exact model so replay reproduces it (AC8).
            journal
                .append(&JournalRecord {
                    pass_id: spec.pass_id.to_string(),
                    step_seq: spec.step_seq,
                    profile_id: spec.call.profile_id.clone(),
                    input_hash: spec.call.input_hash.clone(),
                    output: Json::String(text.clone()),
                    model: spec.call.model.clone(),
                    timestamp: journal.timestamp(),
                })
                .map_err(|e| journal_error(spec.pass_id, spec.step_seq, e))?;
            Ok(text)
        }
    }
}

/// The generalized bounded re-invoke path (A4): a live failure retries
/// exactly once; the second failure is the NAMED failure
/// ([`PipelineError::ReInvokeExhausted`], D5) — never looped. (The T4
/// driver's own bounded path keeps mapping its second failure to
/// [`PipelineError::ModelCall`] — pinned separately.)
async fn invoke_bounded_general(
    client: &LlmClient,
    spec: &JournaledCall<'_>,
) -> Result<String, PipelineError> {
    let msgs = [ChatMsg::user(spec.prompt)];
    match client.chat(spec.role, &msgs).await {
        Ok(text) => Ok(text),
        // Bounded 1 retry (A4): the second failure is named, not looped.
        Err(_) => client
            .chat(spec.role, &msgs)
            .await
            .map_err(|_| PipelineError::ReInvokeExhausted),
    }
}

// --- pipeline commit executor (D3/OQ-1 ruling: chronicle upsert) -----------

/// The chronicle DDL column order — the single source is the shared
/// schema module's `CHRONICLE_COLUMNS` (beside `BOOTSTRAP_DDL`, 0016-T3);
/// the upsert binds positionally against it.
const CHRONICLE_COLUMNS: &str = serious_tavern_shared::schema::CHRONICLE_COLUMNS;

/// Pipeline-aware [`EffectExecutor`] (D3/OQ-1 ruling, A1): chronicle rows
/// committed on the PIPELINE-EXECUTOR path use `INSERT OR REPLACE` keyed
/// `{pass_id}#{step_seq}` — a re-run of the SAME pass id against the SAME
/// store replaces its rows instead of colliding on the PK (re-run
/// idempotent; what §9 recovery requires: restore checkpoint → re-execute).
/// Precedent: prompt_config/dal.rs `set_override` + calendar/state.rs
/// `init_play_state` (raw `INSERT OR REPLACE` through `Store::query`).
///
/// Scope guard (D3): ONLY the pipeline executor's commit path — the general
/// chronicle DAL (`chronicle::append`, OQ-5 duplicate-hard-error) and every
/// other store consumer are untouched. Every other effect (non-chronicle
/// store writes, asset emission, approvals) and `restore` delegate to the
/// wrapped store executor unchanged.
pub struct PipelineCommitExecutor<'a, 'b> {
    inner: &'a mut DoltStoreExecutor<'b>,
}

impl<'a, 'b> PipelineCommitExecutor<'a, 'b> {
    /// Wrap an open store executor (single-writer: one executor per store,
    /// mirroring [`DoltStoreExecutor`]).
    pub fn new(inner: &'a mut DoltStoreExecutor<'b>) -> Self {
        Self { inner }
    }

    /// One chronicle row as `INSERT OR REPLACE` (the OQ-1 upsert). The row
    /// shape is the OQ-5 payload the stage emitted via
    /// [`crate::chronicle::append_effect`] (`{table, op, row}`); a
    /// malformed row is a named effect failure, never silent. The write
    /// rides the same connection as the staged transaction, so an open
    /// pass transaction (if any) absorbs it and a caller-driven checkpoint
    /// barrier commits it like any other pass write.
    fn upsert_chronicle(
        &self,
        pass_id: &str,
        step_seq: usize,
        payload: &Json,
    ) -> Result<(), FlowError> {
        let effect_err = |message: String| FlowError::Effect {
            pass_id: pass_id.to_string(),
            step_seq,
            message,
        };
        let row = payload
            .get("row")
            .and_then(|v| v.as_object())
            .ok_or_else(|| effect_err("chronicle upsert: StoreWrite row missing".to_string()))?;
        let text = |col: &str| -> Result<String, FlowError> {
            row.get(col)
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .ok_or_else(|| {
                    effect_err(format!(
                        "chronicle upsert: column `{col}` missing or not text"
                    ))
                })
        };
        let int = |col: &str| -> Result<i64, FlowError> {
            row.get(col).and_then(|v| v.as_i64()).ok_or_else(|| {
                effect_err(format!(
                    "chronicle upsert: column `{col}` missing or not integer"
                ))
            })
        };
        let params = [
            DbValue::Text(text("id")?),
            DbValue::Text(text("pass_id")?),
            DbValue::Integer(int("step_seq")?),
            DbValue::Integer(int("day")?),
            DbValue::Text(text("scope")?),
            DbValue::Text(text("type")?),
            DbValue::Text(text("payload")?),
            DbValue::Text(text("visibility")?),
            DbValue::Text(text("provenance")?),
        ];
        let sql = format!(
            "INSERT OR REPLACE INTO chronicle ({CHRONICLE_COLUMNS}) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)"
        );
        self.inner
            .store()
            .query(&sql, &params)
            .map_err(|e| effect_err(format!("chronicle upsert failed: {e}")))?;
        Ok(())
    }
}

impl EffectExecutor for PipelineCommitExecutor<'_, '_> {
    fn execute(
        &mut self,
        pass_id: &str,
        step_seq: usize,
        effect: &Effect,
    ) -> Result<(), FlowError> {
        if let Effect::StoreWrite(payload) = effect {
            let table = payload.get("table").and_then(|v| v.as_str());
            let op = payload.get("op").and_then(|v| v.as_str());
            if table == Some("chronicle") && op == Some("insert") {
                return self.upsert_chronicle(pass_id, step_seq, payload);
            }
        }
        self.inner.execute(pass_id, step_seq, effect)
    }

    fn restore(&mut self, pass_id: &str) -> Result<(), FlowError> {
        // The wrapped executor owns the txn lifecycle + checkpoint-ref rewind
        // (§9.2); the upsert path opens no transaction of its own.
        self.inner.restore(pass_id)
    }
}

// --- A5 gm predicate seam (D4) ------------------------------------------------

/// A5 predicate (D4; T1 A5, 0009:337-338): whether a discarded observation
/// counts as pipeline-bad and is subject to load-bearing gm analysis.
/// Pipeline-emitted observations use the TRUE predicate — their discard runs
/// through [`load_bearing`] + [`gm_disposition`], and a load-bearing discard
/// raises a GM corrective chronicle event via the EXISTING executor (no new
/// Effect variant; effect.rs closed set). Foreign observations keep the
/// DEFAULT false — silent discard + re-invoke, never GM-corrective.
pub const fn pipeline_bad_obs_predicate(pipeline_emitted: bool) -> bool {
    pipeline_emitted
}

/// D4 disposition of a discarded observation at the §9 seam (T8b's
/// generalized finalize calls this in its bad-obs branch): A5 predicate →
/// [`load_bearing`] (journal.rs:367-369) → [`gm_disposition`]
/// (journal.rs:397-403). `GmCorrective` ⇒ emit the GM corrective chronicle
/// event through the existing executor; `DiscardReinvoke` ⇒ silent discard +
/// re-invoke under the same bounded-1-retry cap (journal.rs:371-380).
pub fn gm_disposition_for_discard(
    pass_id: &str,
    step_seq: usize,
    reason: BadReason,
    pipeline_emitted: bool,
    committed_downstream: bool,
) -> GmDisposition {
    gm_disposition(&DiscardedObservation {
        pass_id: pass_id.to_string(),
        step_seq,
        reason,
        load_bearing: load_bearing(
            pipeline_bad_obs_predicate(pipeline_emitted),
            committed_downstream,
        ),
    })
}

// --- T8b wired-turn orchestrator (0009-T8 D1: full-turn composition) ---------

/// The template-binding leg of [`resolve_role_profile`]: an override
/// that names a profile the registry knows. `None` ⇒ not this leg.
fn template_binding(
    store: &Store,
    registry: &Registry,
    config_name: &str,
    role: Role,
) -> Option<(String, String)> {
    let template = prompt_config::resolve(store, config_name, role).ok()?;
    let name = template.profile.as_deref()?;
    let profile = registry.profile(name).ok()?;
    Some((name.to_string(), profile.model.clone()))
}

/// The role-wiring leg of [`resolve_role_profile`]: §6.7 role → wired
/// profile name + chain-head model. `None` ⇒ the role is unwired.
fn role_wiring(registry: &Registry, role: Role) -> Option<(String, String)> {
    let chain = registry.chain(role).ok()?;
    let head = chain.first()?;
    let name = registry.config().roles.get(&role)?;
    Some((name.clone(), head.model.clone()))
}

/// Resolve one role to its `(profile name, model)` pair (T8b, §6.7):
/// the template binding wins (`prompt_config::resolve` →
/// `template.profile` → registry lookup), else the role wiring
/// (`Registry::chain` first hit + the wired profile name). Unresolvable
/// through BOTH paths ⇒ the named refusal
/// [`PipelineError::ProfileUnresolved`] — raised BEFORE any transport
/// call (the wired turn resolves once and builds BOTH pipeline call
/// specs from the single resolved role).
pub fn resolve_role_profile(
    store: &Store,
    registry: &Registry,
    config_name: &str,
    role: Role,
) -> Result<(String, String), PipelineError> {
    // 1. template binding (a prompt_config override names the profile)
    if let Some(bound) = template_binding(store, registry, config_name, role) {
        return Ok(bound);
    }
    // 2. role wiring (§6.7: role → profile name → chain head model)
    if let Some(wired) = role_wiring(registry, role) {
        return Ok(wired);
    }
    Err(PipelineError::ProfileUnresolved { role })
}

/// The recall phase (T8b): runs the recall pass with the REAL
/// compression hook ([`compression_check_tiers`] — `RecallContext::new`
/// defaults to the noop) and adapts the ranked output into
/// assembly-shaped [`RecallItem`]s (`unit.kind`/`unit.id` flatten to
/// `unit_kind`/`id`; the bucket is not part of the assembly contract).
/// The pass emits no effects (V2-safe).
pub fn recall_phase(
    store: &Store,
    pass_id: &str,
    day: i64,
    scope: Option<&str>,
) -> Result<Vec<RecallItem>, PipelineError> {
    let mut ctx = RecallContext::new(store, pass_id, day);
    ctx.current_scope = scope.map(str::to_string);
    ctx.compression_check = compression_check_tiers;
    let mut executor = DoltStoreExecutor::new(store);
    match run(&recall_pass(), pass_id, ctx, &mut executor) {
        Outcome::Success { context, .. } => Ok(context
            .ranked
            .into_iter()
            .map(|item| RecallItem {
                unit_kind: item.unit.kind,
                id: item.unit.id,
                score: item.score,
                provenance: item.provenance,
            })
            .collect()),
        Outcome::Failed(f) => Err(PipelineError::StageFailed(f.error.clone())),
        Outcome::Paused { resume_step, .. } => {
            Err(PipelineError::StageFailed(FlowError::StageFailed {
                step: "recall",
                message: format!("pass paused at step {resume_step}"),
            }))
        }
    }
}

/// The assembly phase (T8b): runs the assembly pass; a failed pass
/// names the `assemble` step (§9.1, [`ASSEMBLE_STAGE`]). The pass
/// writes NOTHING — the prompt/manifest ride the context, no effects
/// (V2; pinned by the store-invariance test).
pub fn assemble_phase(
    store: &Store,
    pass_id: &str,
    inputs: AssemblyInputs,
) -> Result<AssembledPrompt, PipelineError> {
    let mut executor = DoltStoreExecutor::new(store);
    let ctx = AssemblyContext {
        store,
        inputs,
        assembled: None,
    };
    match run(
        &crate::assembly::assemble_pass(),
        pass_id,
        ctx,
        &mut executor,
    ) {
        Outcome::Success { context, .. } => context
            .assembled
            .ok_or_else(|| stage_error(pass_id, 0, "assembly stage filled no prompt")),
        Outcome::Failed(f) => Err(PipelineError::StageFailed(f.error.clone())),
        Outcome::Paused { resume_step, .. } => {
            Err(PipelineError::StageFailed(FlowError::StageFailed {
                step: ASSEMBLE_STAGE,
                message: format!("pass paused at step {resume_step}"),
            }))
        }
    }
}

/// The wired turn's output bundle (T8b): the pipeline result + the
/// recall items that fed assembly + the assembled prompt + the
/// turn-end compaction report.
pub struct WiredTurnReport {
    /// The pipeline result (summary / tracker / next-turn handoff).
    pub turn: TurnResult,
    /// What recall supplied to the assembly phase (adapted ranked
    /// items; empty when the recall surface is empty).
    pub recall_items: Vec<RecallItem>,
    /// The assembled prompt (sections + manifest) for this turn.
    pub assembled: AssembledPrompt,
    /// The turn-end `promote_turn_summary` report — exactly ONE
    /// promotion call per turn; the watermark stays driver-owned
    /// (untouched here).
    pub compaction: CompactionReport,
}

/// The wired-turn entry (T8b, D1): composes recall → assembly →
/// pipeline → turn-end compaction for ONE turn. Execution order is
/// forced by data deps: recall is prompt-independent and feeds
/// assembly's `recall_items`; the pipeline is the ONLY writer
/// (chronicle via [`PipelineCommitExecutor`], INSERT OR REPLACE
/// keyed `{pass_id}#{step_seq}`); the turn-end promotion lifts the
/// turn's VERBATIM summary into tier memory with the turn's chronicle
/// ids (`{pass_id}#0`, `{pass_id}#1`) through a FRESH
/// [`CompactionContext`] per pass — the watermark (`watermark_day`)
/// is driver-owned and never advanced here.
///
/// A5: the bad-obs branch of the finalize seam
/// ([`finalize_discarded_observation`]) consumes dispositions with
/// `pipeline_emitted = true`. V1: `inputs.audience` is inert (module
/// doc). V2: the assembly phase writes nothing (store-invariance
/// pin). Role resolution is a named refusal BEFORE any transport.
pub async fn run_wired_turn(
    store: &Store,
    client: &LlmClient,
    journal: &Journal,
    registry: &Registry,
    pass_id: &str,
    mut inputs: AssemblyInputs,
    transcript: Vec<ChatMsg>,
) -> Result<WiredTurnReport, PipelineError> {
    // Capture the resolution scalars before `inputs` moves into assembly.
    let config_name = inputs.config_name.clone();
    let role = inputs.role;
    let day = inputs.day;
    let scope = inputs.scope.clone();

    // 1. recall (prompt-independent; the real compression hook lives
    // inside `recall_phase` — the context default is the noop).
    let recall_items = recall_phase(store, pass_id, day, scope.as_deref())?;

    // 2. assembly (V2-safe: no writes; recall items ride the inputs).
    inputs.recall_items = recall_items.clone();
    let assembled = assemble_phase(store, pass_id, inputs)?;

    // 3. role → profile (named refusal before any transport call).
    let (profile_id, model) = resolve_role_profile(store, registry, &config_name, role)?;
    let summary_call = CallSpec {
        profile_id: profile_id.clone(),
        model: model.clone(),
    };
    let tracker_call = CallSpec { profile_id, model };

    // 4. pipeline — the only writer (T8a contracts unchanged).
    let tctx = TurnContext::new(pass_id, day, transcript, summary_call, tracker_call);
    let mut dolt = DoltStoreExecutor::new(store);
    let mut executor = PipelineCommitExecutor::new(&mut dolt);
    let turn = run_turn_pipeline(tctx, client, journal, &mut executor).await?;

    // 5. turn-end compaction: ONE promotion call per turn, VERBATIM
    // summary + the turn's chronicle ids. The empty-summary refusal is
    // defensive (the pipeline's summary stage rejects empty output
    // first); a compaction failure names its step rather than
    // widening the closed error vocabulary.
    if turn.summary.trim().is_empty() {
        return Err(PipelineError::SummaryEmpty);
    }
    let mut cctx = CompactionContext::new(store, pass_id, day);
    let chronicle_ids = vec![
        summary_id_for(pass_id, SUMMARY_STEP_SEQ),
        summary_id_for(pass_id, TRACKER_STEP_SEQ),
    ];
    let compaction = promote_turn_summary(&mut cctx, &turn.summary, &chronicle_ids)
        .await
        .map_err(|e| {
            PipelineError::StageFailed(FlowError::StageFailed {
                step: "compact_turn",
                message: e.to_string(),
            })
        })?;

    Ok(WiredTurnReport {
        turn,
        recall_items,
        assembled,
        compaction,
    })
}

/// A5/D4 finalize seam (T8b): consume the disposition of ONE discarded
/// pipeline observation. The wired turn only ever discards its OWN
/// pipeline observations, so `pipeline_emitted` is pinned TRUE here
/// ([`pipeline_bad_obs_predicate`] → [`load_bearing`] →
/// [`gm_disposition`], via [`gm_disposition_for_discard`]). A
/// load-bearing discard ([`GmDisposition::GmCorrective`]) raises a GM
/// corrective chronicle event through the EXISTING executor — no new
/// Effect variant ([`append_effect`] rides `Effect::StoreWrite`, the
/// closed set); `DiscardReinvoke` is silent (the journal machinery
/// owns the bounded re-invoke under the same 1-retry cap).
pub fn finalize_discarded_observation(
    store: &Store,
    pass_id: &str,
    day: i64,
    step_seq: usize,
    reason: BadReason,
    committed_downstream: bool,
) -> Result<GmDisposition, PipelineError> {
    let disposition =
        gm_disposition_for_discard(pass_id, step_seq, reason, true, committed_downstream);
    if disposition == GmDisposition::GmCorrective {
        let reason_token = match reason {
            BadReason::Stale => "stale",
            BadReason::Corrupt => "corrupt",
            BadReason::Absent => "absent",
        };
        let record = ChronicleRecord {
            pass_id: pass_id.to_string(),
            step_seq,
            day,
            scope: "turn".to_string(),
            rtype: "gm_corrective".to_string(),
            payload: json!({ "reason": reason_token, "step_seq": step_seq }),
            visibility: Visibility::Gm,
            provenance: Provenance::Observed,
        };
        let effect = append_effect(&record)
            .map_err(|e| stage_error(pass_id, step_seq, &format!("gm corrective: {e}")))?;
        let mut executor = DoltStoreExecutor::new(store);
        executor
            .execute(pass_id, step_seq, &effect)
            .map_err(PipelineError::StageFailed)?;
    }
    Ok(disposition)
}
