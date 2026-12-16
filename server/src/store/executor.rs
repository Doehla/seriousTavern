//! DoltLite effect executor: the T2 runner's store plug-in (§9.2).
//!
//! Lifecycle contract:
//!
//! - The first [`Effect::StoreWrite`] of a pass opens the staged SQL
//!   transaction ([`Store::begin`]); every write applies inside it.
//! - Any executor error aborts the transaction (best effort) before
//!   returning `Err` — a failed pass never reaches a barrier, so nothing
//!   commits (§1.5 "failed pass never commits").
//! - [`EffectExecutor::restore`] (the T3 hook, wired into `flow::recover()`)
//!   discards stale staged writes and rewinds the working set to the pass's
//!   checkpoint ref, so replay starts from the checkpoint (§9.2).
//! - Committing is NOT the executor's job: the caller drives the checkpoint
//!   barrier ([`Store::checkpoint`]) when a pass succeeds (T4+ wiring).

use crate::flow::{Effect, EffectExecutor, FlowError};
use crate::store::refs::{RefError, RefName};
use crate::store::{Store, StoreError, StoreWrite, WriteOp};

/// Store-backed [`EffectExecutor`] (single-writer: one executor per store,
/// mirroring the [`Store`] contract).
pub struct DoltStoreExecutor<'a> {
    store: &'a Store,
    /// True while the pass's staged SQL transaction is open.
    in_txn: bool,
}

impl<'a> DoltStoreExecutor<'a> {
    /// Wrap an open store. The caller owns transaction lifecycle through
    /// this executor (begin lazily, abort on failure); the store itself is
    /// only borrowed.
    pub fn new(store: &'a Store) -> Self {
        DoltStoreExecutor {
            store,
            in_txn: false,
        }
    }

    /// The underlying store (checkpoint barriers, ref ops, queries).
    pub fn store(&self) -> &'a Store {
        self.store
    }

    /// Best-effort abort of the open transaction, then build the effect
    /// error. The abort result is ignored: if the transaction was already
    /// gone (e.g. committed elsewhere), the pass still failed at the step.
    fn fail(&mut self, pass_id: &str, step_seq: usize, message: String) -> FlowError {
        if self.in_txn {
            let _ = self.store.abort();
            self.in_txn = false;
        }
        FlowError::Effect {
            pass_id: pass_id.to_string(),
            step_seq,
            message,
        }
    }
}

/// Parse an `Effect::StoreWrite` payload (OQ-5 shape `{table, op, row}`,
/// `op ∈ {insert, delete}`) into a [`StoreWrite`].
fn parse_write(payload: &serde_json::Value) -> Result<StoreWrite, String> {
    let obj = payload
        .as_object()
        .ok_or_else(|| "StoreWrite payload must be a JSON object".to_string())?;
    let table = obj
        .get("table")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "StoreWrite payload missing `table`".to_string())?;
    let op = match obj.get("op").and_then(|v| v.as_str()) {
        Some("insert") => WriteOp::Insert,
        Some("delete") => WriteOp::Delete,
        _ => return Err("StoreWrite payload `op` must be \"insert\" or \"delete\"".to_string()),
    };
    let row = obj
        .get("row")
        .cloned()
        .ok_or_else(|| "StoreWrite payload missing `row`".to_string())?;
    Ok(StoreWrite {
        table: table.to_string(),
        op,
        row,
    })
}

impl EffectExecutor for DoltStoreExecutor<'_> {
    fn execute(
        &mut self,
        pass_id: &str,
        step_seq: usize,
        effect: &Effect,
    ) -> Result<(), FlowError> {
        match effect {
            Effect::StoreWrite(payload) => {
                let write = parse_write(payload).map_err(|e| self.fail(pass_id, step_seq, e))?;
                if !self.in_txn {
                    self.store
                        .begin()
                        .map_err(|e| self.fail(pass_id, step_seq, e.to_string()))?;
                    self.in_txn = true;
                }
                self.store
                    .apply_write(&write)
                    .map_err(|e| self.fail(pass_id, step_seq, e.to_string()))?;
                Ok(())
            }
            // OQ-6: T6's executor owns asset emission; the store refuses it.
            Effect::EmitAsset(payload) => Err(self.fail(
                pass_id,
                step_seq,
                format!("asset emission not supported by the store executor: {payload}"),
            )),
            // T9b (0010 §3.7): the runner routes RequestApproval through
            // the executor BEFORE its pause check (runner.rs:137-155) —
            // the store has nothing to write. No-op: the Paused outcome
            // that follows IS the signal (A1: notify, not gate); a
            // refused effect here would turn the notify into a failure.
            Effect::RequestApproval { .. } => Ok(()),
            // The runner routes only these three variants (T2 §2);
            // ModelCall is collected, never executed (Phase 1).
            other => Err(self.fail(
                pass_id,
                step_seq,
                format!("effect not routed to the store executor: {other:?}"),
            )),
        }
    }

    fn restore(&mut self, pass_id: &str) -> Result<(), FlowError> {
        let effect_err = |e: StoreError| FlowError::Effect {
            pass_id: pass_id.to_string(),
            step_seq: usize::MAX,
            message: e.to_string(),
        };
        // Discard stale staged writes from the failed attempt (if any are
        // still open — a stage error leaves the executor's txn untouched).
        if self.in_txn {
            self.store.abort().map_err(effect_err)?;
            self.in_txn = false;
        }
        // Rewind to the pass's checkpoint ref when it exists. No checkpoint
        // yet (the pass failed before its first barrier) ⇒ nothing to
        // restore; replay proceeds on the current state.
        let name = RefName::checkpoint(pass_id);
        match self.store.resolve(&name) {
            Ok(_) => self.store.rewind(&name).map_err(effect_err),
            Err(StoreError::Ref(RefError::Unknown(_))) => Ok(()),
            Err(e) => Err(effect_err(e)),
        }
    }
}
