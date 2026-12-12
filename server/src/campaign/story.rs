//! Story creation flow (§1.3–1.4, 0003-T4: branch → validate →
//! apply): the one §9 pass that cuts a story branch, validates it,
//! applies the manifest + chronicle opening, and cleans up on
//! failure.

use std::path::Path;
use std::sync::Arc;

use serde_json::json;

use super::bootstrap::{BootstrapInfo, bootstrap};
use super::creation::CreationInput;
use super::errors::CampaignError;
use super::manifest::{manifest_get, set_manifest};
use crate::chronicle::{self, ChronicleRecord, Provenance};
use crate::flow::{Effect, EffectExecutor, FlowError};
use crate::store::executor::DoltStoreExecutor;
use crate::store::{CheckpointInfo, Store, refs::RefName};
use crate::visibility::Visibility;

/// Fixed pass id for campaign creation (OQ-5): the opening record is always
/// `create#0`, and the pass name doubles as the opening checkpoint ref id.
pub const CREATION_PASS_ID: &str = "create";

// --- story creation flow (0003-T4: branch → validate → apply) -------------------

/// Build the chronicle opening record as a store-write effect: pass id
/// `create`, step 0 → record `create#0`, player-facing (the start message is
/// what the player reads), authored provenance (§1.5/§1.6). The baseline
/// version comes from the store's inherited manifest row (the branch was cut
/// from a bootstrapped main), not from a file — no baseline path exists.
fn opening_event(input: &CreationInput, baseline_version: u32) -> Result<Effect, CampaignError> {
    let record = ChronicleRecord {
        pass_id: CREATION_PASS_ID.to_string(),
        step_seq: 0,
        day: 0,
        scope: "core".to_string(),
        rtype: "opening".to_string(),
        payload: json!({
            "start_message": input.start_message,
            "story_id": input.story_id,
            "baseline_version": baseline_version,
        }),
        visibility: Visibility::Player,
        provenance: Provenance::Authored,
    };
    chronicle::append_effect(&record).map_err(CampaignError::Chronicle)
}

/// Mutable state threaded through the creation pass stages (§9 pass shape).
/// `store` is None until branch_stage opens it; `baseline` carries the
/// bootstrap provenance (main head commit = the branch point).
struct CreationContext {
    input: CreationInput,
    baseline: BootstrapInfo,
    store: Option<Arc<Store>>,
    /// Set once the story-scoped checkpoint tag exists (tags are GLOBAL,
    /// so cleanup must delete it explicitly when the branch dies).
    tag_created: bool,
}

/// Hand-rolled creation stage shape: mutable context in, effects out.
type CreationStage = fn(&mut CreationContext) -> Result<Vec<Effect>, FlowError>;

/// Named stage failure (§9.1): the step name is stable, the message carries
/// the underlying error.
fn stage_failed(step: &'static str, e: CampaignError) -> FlowError {
    FlowError::StageFailed {
        step,
        message: e.to_string(),
    }
}

/// Stage 1 — branch (§1.4 order: branch → validate → apply). Opens the shared
/// store, ensures HEAD is `main`, pre-checks the story id for duplicates
/// (named error; the engine would refuse later as a generic SQL error — the
/// check must run BEFORE create_story_branch, hence here, not validate_stage;
/// see design doc OQ-T4-1), then cuts the story branch.
fn branch_stage(ctx: &mut CreationContext) -> Result<Vec<Effect>, FlowError> {
    let step = "branch";
    let opened = Store::open(&ctx.baseline.db_path)
        .map_err(|e| stage_failed(step, CampaignError::Store(e)))?;
    let store = Arc::new(opened);
    // HEAD must be main before branching. checkout is idempotent; a dirty
    // tree carries over to the target branch (T2 semantics) — the documented
    // precondition is that callers commit before switching branches.
    store
        .checkout("main")
        .map_err(|e| stage_failed(step, CampaignError::Store(e)))?;
    let branches = store
        .list_story_branches()
        .map_err(|e| stage_failed(step, CampaignError::Store(e)))?;
    if branches.iter().any(|b| b.name == ctx.input.story_id) {
        return Err(stage_failed(
            step,
            CampaignError::Invalid(format!("story `{}` already exists", ctx.input.story_id)),
        ));
    }
    store
        .create_story_branch(&ctx.input.story_id)
        .map_err(|e| stage_failed(step, CampaignError::Store(e)))?;
    ctx.store = Some(store);
    Ok(Vec::new())
}

/// Stage 2 — validate. Pure checks, no writes (§1.4: every input validated
/// before story manifest rows are written and the branch committed). Input
/// grammar via `CreationInput::validate`; then the baseline provenance rows
/// must be present on the branch (inherited from main's bootstrap commit —
/// absence means the store was not bootstrapped).
fn validate_stage(ctx: &mut CreationContext) -> Result<Vec<Effect>, FlowError> {
    let step = "validate";
    ctx.input.validate().map_err(|e| stage_failed(step, e))?;
    let store = ctx
        .store
        .as_deref()
        .ok_or_else(|| stage_failed(step, CampaignError::Invalid("store not open".into())))?;
    for key in ["baseline.version", "baseline.content_hash"] {
        if manifest_get(store, key)
            .map_err(|e| stage_failed(step, e))?
            .is_none()
        {
            return Err(stage_failed(
                step,
                CampaignError::Invalid(format!("store not bootstrapped: missing `{key}`")),
            ));
        }
    }
    Ok(Vec::new())
}

/// Stage 3 — apply. Writes the per-story manifest rows ON the story branch
/// (§1.3: identity, selections, branch-point provenance; the baseline rows
/// are inherited from main, not rewritten) and emits the chronicle opening
/// effect. Old `campaign.*` rows are gone; main keeps only bootstrap rows.
fn apply_stage(ctx: &mut CreationContext) -> Result<Vec<Effect>, FlowError> {
    let step = "apply";
    let store = ctx
        .store
        .as_deref()
        .ok_or_else(|| stage_failed(step, CampaignError::Invalid("store not open".into())))?;
    let baseline_version = manifest_get(store, "baseline.version")
        .map_err(|e| stage_failed(step, e))?
        .and_then(|v| v.parse::<u32>().ok())
        .ok_or_else(|| {
            stage_failed(
                step,
                CampaignError::Invalid("baseline.version invalid".into()),
            )
        })?;
    set_manifest(store, "story.id", &ctx.input.story_id).map_err(|e| stage_failed(step, e))?;
    set_manifest(store, "story.name", &ctx.input.name).map_err(|e| stage_failed(step, e))?;
    for (field, value) in ctx.input.selections.iter() {
        set_manifest(store, &format!("selections.{field}"), value)
            .map_err(|e| stage_failed(step, e))?;
    }
    // Provenance (§1.3): the main head commit this branch was cut from.
    set_manifest(store, "story.branch_point", &ctx.baseline.commit_hash)
        .map_err(|e| stage_failed(step, e))?;
    Ok(vec![
        opening_event(&ctx.input, baseline_version).map_err(|e| stage_failed(step, e))?,
    ])
}

/// Composite pass id for story-scoped checkpoint refs.
///
/// dolt tags are GLOBAL across branches (spike 2026-12-12), so a bare
/// `create` pass id would collide across stories; scoping by story id makes
/// refs unique. Injectivity: story ids are kebab-case (dashes allowed, §1.2);
/// pass ids are fixed constants WITHOUT dashes (`create`). Given composite
/// X, the split is at the LAST dash (pass side dash-free), so distinct
/// (story, pass) pairs map to distinct tags; `RefName::checkpoint`'s
/// sanitizer only maps non-alphanumerics to `-`, preserving the argument.
fn composite_pass_id(story_id: &str) -> String {
    format!("{story_id}-{CREATION_PASS_ID}")
}

/// Result of a successful story creation.
pub struct CreatedStory {
    pub story_id: String,
    /// Store checked out on the story branch.
    pub store: Arc<Store>,
    /// Main head commit hash at creation (§1.3 provenance; also the
    /// `story.branch_point` manifest row).
    pub branch_point: String,
    /// Story-scoped opening checkpoint (commit + refs).
    pub checkpoint: CheckpointInfo,
}

/// Apply one stage's effects through the store executor (§9.2 recovery
/// point: on failure, restore aborts stale staged writes and rewinds the
/// working set). Committing is NOT the executor's job — the driver drives
/// the checkpoint barrier on success ([`finish_pass`]).
fn apply_effects(ctx: &mut CreationContext, effects: Vec<Effect>) -> Result<(), CampaignError> {
    if effects.is_empty() {
        return Ok(());
    }
    let store = ctx
        .store
        .as_deref()
        .ok_or(CampaignError::Invalid("store not open".into()))?;
    let mut executor = DoltStoreExecutor::new(store);
    for (step_seq, effect) in effects.into_iter().enumerate() {
        if let Err(e) = executor.execute(CREATION_PASS_ID, step_seq, &effect) {
            let _ = executor.restore(CREATION_PASS_ID);
            return Err(CampaignError::Flow(e));
        }
    }
    Ok(())
}

/// Best-effort cleanup after a failed pass: discard uncommitted work on the
/// story branch (so a dirty tree cannot carry onto main at checkout), check
/// out main, delete the branch, then delete the story-scoped checkpoint tag
/// (tags are GLOBAL, so they survive branch deletion — leaving one behind
/// would make a recreate of the same story id reuse a dead-branch commit).
/// Order matters: dolt refuses to delete the CURRENT branch (spike-proven).
/// Never masks the original error.
fn cleanup_branch(ctx: &mut CreationContext) {
    let Some(store) = ctx.store.as_deref() else {
        return;
    };
    // Hard-reset to the branch point first, discarding any uncommitted
    // story-branch work. The hash comes from `dolt_branches()` (hex);
    // validated before literal interpolation (SQL style rule).
    let hash = &ctx.baseline.commit_hash;
    if !hash.is_empty() && hash.chars().all(|c| c.is_ascii_hexdigit()) {
        let _ = store.query(&format!("SELECT dolt_reset('--hard', '{hash}')"), &[]);
    }
    let _ = store.checkout("main");
    let _ = store.delete_story_branch(&ctx.input.story_id);
    if ctx.tag_created {
        // RefName::checkpoint's sanitizer preserves the composite id
        // (kebab-case + dash-free pass id), so the name is grammar-safe for
        // literal interpolation (SQL style rule).
        let tag = RefName::checkpoint(&composite_pass_id(&ctx.input.story_id));
        let _ = store.query(&format!("SELECT dolt_tag('-d', '{}')", tag.as_str()), &[]);
        ctx.tag_created = false;
    }
}

/// Post-pass barrier (§9.4): commit + tag the opening state under the
/// story-scoped pass id, then record the ref-index row on the story branch
/// (§1.3: ref-index rows are scoped to the checked-out branch). Two commits:
/// the checkpoint commit carries manifest + chronicle state; the ref-index
/// row embeds that commit's hash, so it cannot be in the same commit — a
/// follow-up commit keeps the tree clean at rest.
fn finish_pass(ctx: &mut CreationContext) -> Result<CreatedStory, CampaignError> {
    let store = ctx
        .store
        .as_deref()
        .ok_or(CampaignError::Invalid("store not open".into()))?;
    let pass_id = composite_pass_id(&ctx.input.story_id);
    let checkpoint = store
        .checkpoint(&pass_id, "story creation opening")
        .map_err(CampaignError::Store)?;
    // Tags are GLOBAL across branches: record that cleanup must delete it
    // (field-split borrow — `store` borrows `ctx.store` only).
    ctx.tag_created = true;
    let ref_index = json!({ checkpoint.ref_name.as_str(): checkpoint.commit_hash });
    set_manifest(store, "ref_index", &ref_index.to_string())?;
    store
        .commit(&format!("ref_index: {pass_id}"))
        .map_err(CampaignError::Store)?;
    Ok(CreatedStory {
        story_id: ctx.input.story_id.clone(),
        store: ctx
            .store
            .clone()
            .ok_or(CampaignError::Invalid("store not open".into()))?,
        branch_point: ctx.baseline.commit_hash.clone(),
        checkpoint,
    })
}

/// Create a story on the shared store (§1.3–1.4): bootstrap first
/// (idempotent — first run creates the shared DB and commits the baseline to
/// main; repeat runs verify version/content-hash), then one creation pass
/// (branch → validate → apply) with per-stage effects applied through the
/// store executor. Any failure after the branch exists cleans the branch up,
/// so a failed creation leaves NO phantom branch (story enumeration = branch
/// list; no registry table).
pub fn create_story(
    parent: &Path,
    baseline_dir: &Path,
    input: &CreationInput,
) -> Result<CreatedStory, CampaignError> {
    let info = bootstrap(parent, baseline_dir)?;
    let mut ctx = CreationContext {
        input: input.clone(),
        baseline: info,
        store: None,
        tag_created: false,
    };
    let stages: [(&str, CreationStage); 3] = [
        ("branch", branch_stage),
        ("validate", validate_stage),
        ("apply", apply_stage),
    ];
    let mut branched = false;
    for (name, stage) in stages {
        let effects = match stage(&mut ctx) {
            Ok(effects) => {
                if name == "branch" {
                    branched = true;
                }
                effects
            }
            Err(e) => {
                if branched {
                    cleanup_branch(&mut ctx);
                }
                return Err(CampaignError::Flow(e));
            }
        };
        if let Err(e) = apply_effects(&mut ctx, effects) {
            if branched {
                cleanup_branch(&mut ctx);
            }
            return Err(e);
        }
    }
    match finish_pass(&mut ctx) {
        Ok(created) => Ok(created),
        Err(e) => {
            if branched {
                cleanup_branch(&mut ctx);
            }
            Err(e)
        }
    }
}
