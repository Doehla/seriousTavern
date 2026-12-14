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

use crate::flow::{
    BadReason, DiscardedObservation, Effect, EffectExecutor, FlowError, GmDisposition, Journal,
    JournalError, JournalRecord, ModelCallEffect, ReplayDecision, gm_disposition, load_bearing,
    replay_decision,
};
use crate::llm::{ChatMsg, LlmClient, Registry, Role};
use crate::pipeline::PipelineError;
use crate::store::executor::DoltStoreExecutor;
use doltlite::Value as DbValue;
use serde_json::Value as Json;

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

/// The chronicle DDL column order (store/db.rs BOOTSTRAP_DDL); the upsert
/// binds positionally against it.
const CHRONICLE_COLUMNS: &str =
    "id, pass_id, step_seq, day, scope, type, payload, visibility, provenance";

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
