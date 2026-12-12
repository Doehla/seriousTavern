//! T6 — campaign folder, manifest & creation pass (§1.3–1.4).
//!
//! Approved contract: docs/tasks/t6-design.md (task 0002). Materialization
//! copies the immutable baseline into a per-game campaign folder (§1.3);
//! creation is one §9 pass (validate → materialize → apply) whose apply step
//! seeds the chronicle opening record (`create#0`) atomically with folder +
//! store + manifest creation (OQ-5).

// `Store` wraps doltlite's single-writer connection (Send, not Sync);
// wrapping it in `Arc` is deliberate so the creation context can be cloned
// across stages (OQ-6) — the store is moved, never shared across threads.
#![allow(clippy::arc_with_non_send_sync)]

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::chronicle::{self, ChronicleRecord, Provenance};
use crate::flow::{Effect, EffectExecutor, FlowError};
use crate::ids::{EntityId, IdError};
use crate::store::{Store, StoreError};
use crate::visibility::Visibility;

/// Fixed pass id for campaign creation (OQ-5): the opening record is always
/// `create#0`, and the pass name doubles as the opening checkpoint ref id.
pub const CREATION_PASS_ID: &str = "create";

// --- errors -------------------------------------------------------------------

/// Every failure mode of the campaign layer. Stage functions wrap these into
/// [`FlowError::StageFailed`]; the driver converts back for its callers.
#[derive(Debug)]
pub enum CampaignError {
    /// Filesystem failure at `path`.
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// Input or baseline content invalid (grammar, empty fields, bad JSON).
    Invalid(String),
    /// Entity id outside the §1.2 grammar.
    Id(IdError),
    /// Store-layer failure (DDL, manifest, checkpoint, effect write).
    Store(StoreError),
    /// Chronicle append/validation failure.
    Chronicle(chronicle::ChronicleError),
    /// Flow-runner failure (stage or effect application).
    Flow(FlowError),
}

impl fmt::Display for CampaignError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(f, "io error at {}: {source}", path.display())
            }
            Self::Invalid(m) => write!(f, "invalid input: {m}"),
            Self::Id(e) => write!(f, "invalid id: {e}"),
            Self::Store(e) => write!(f, "store error: {e}"),
            Self::Chronicle(e) => write!(f, "chronicle error: {e}"),
            Self::Flow(e) => write!(f, "flow error: {e}"),
        }
    }
}

impl std::error::Error for CampaignError {}

fn io_err(path: impl Into<PathBuf>, source: std::io::Error) -> CampaignError {
    CampaignError::Io {
        path: path.into(),
        source,
    }
}

/// §1.2 word-segment grammar (`^[a-z][a-z0-9_]*$`) for single-segment ids
/// (campaign ids, selection values, entity kinds). Mirrors the store's and
/// chronicle's ident guards without pulling a regex dependency.
fn valid_segment(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() => {}
        _ => return false,
    }
    s.chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// sha256 of `bytes`, lowercase hex (OQ-3: content-hash keying for
/// immutable asset/journal files; no hex crate — hand-rolled).
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        out.push(char::from_digit((b >> 4) as u32, 16).expect("nibble"));
        out.push(char::from_digit((b & 0xf) as u32, 16).expect("nibble"));
    }
    out
}

// --- baseline (OQ-1: repo fixture, path-loaded) --------------------------------

/// One entity seeded from the baseline at materialization time.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaselineEntity {
    /// §1.2-grammar id (`domain.kind.slug`), validated on load.
    pub id: String,
    /// Entity kind segment; validated on load.
    pub kind: String,
    /// Entity payload; stored as copied baseline content (OQ-4: no entities
    /// table in Phase 1 — materialization is a file copy).
    pub payload: Value,
}

/// The baseline's opening narration (seeded into the chronicle as `create#0`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Opening {
    /// Opening message text; must be non-empty (validated on load).
    pub message: String,
    /// Optional tone hint for the opening.
    #[serde(default)]
    pub tone: Option<String>,
}

/// The four creation-time module selections (OQ-2 manifest keys).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selections {
    pub ruleset: String,
    pub prompt_config: String,
    pub calendar_module: String,
    pub scene_tracker: String,
}

/// Immutable baseline (campaign template) loaded from disk (§1.3).
pub struct Baseline {
    pub version: u32,
    /// sha256 (hex) of the baseline file's raw bytes — content identity.
    pub content_hash: String,
    pub entities: Vec<BaselineEntity>,
    pub opening: Opening,
    pub default_selections: Selections,
}

/// Wire shape of baseline.json; `content_hash` is computed, not stored.
/// Format tolerance (§1.8): unknown fields are skipped by serde's default
/// — do NOT add `deny_unknown_fields` (pinned by tests/migrations.rs).
#[derive(Deserialize)]
struct BaselineFile {
    version: u32,
    entities: Vec<BaselineEntity>,
    opening: Opening,
    default_selections: Selections,
}

impl Baseline {
    /// Load + validate a baseline file. Every check happens before anything
    /// is written anywhere (creation pass stage 1 depends on this).
    pub fn load(path: &Path) -> Result<Baseline, CampaignError> {
        let bytes = fs::read(path).map_err(|e| io_err(path, e))?;
        let file: BaselineFile = serde_json::from_slice(&bytes)
            .map_err(|e| CampaignError::Invalid(format!("{}: {e}", path.display())))?;
        for entity in &file.entities {
            EntityId::parse(&entity.id).map_err(CampaignError::Id)?;
            if !valid_segment(&entity.kind) {
                return Err(CampaignError::Invalid(format!(
                    "entity kind `{}` outside §1.2 grammar",
                    entity.kind
                )));
            }
        }
        if file.opening.message.trim().is_empty() {
            return Err(CampaignError::Invalid(
                "baseline opening message is empty".to_string(),
            ));
        }
        Ok(Baseline {
            version: file.version,
            content_hash: sha256_hex(&bytes),
            entities: file.entities,
            opening: file.opening,
            default_selections: file.default_selections,
        })
    }
}

// --- creation input & campaign folder -------------------------------------------

/// Caller-supplied creation request (OQ-5 stage 1 validates it fully).
#[derive(Debug, Clone)]
pub struct CreationInput {
    /// Campaign id: single §1.2 grammar segment; doubles as folder name.
    pub campaign_id: String,
    /// Human-readable campaign name (manifest `campaign.name`).
    pub name: String,
    /// Path to the baseline file to materialize from.
    pub baseline_path: PathBuf,
    /// Module selections; each value must be a non-empty grammar segment.
    pub selections: Selections,
    /// Opening narration for `create#0`; must be non-empty.
    pub start_message: String,
}

impl CreationInput {
    /// OQ-5 stage 1: every input check happens BEFORE any folder is created.
    fn validate(&self) -> Result<(), CampaignError> {
        if !valid_segment(&self.campaign_id) {
            return Err(CampaignError::Invalid(format!(
                "campaign id `{}` outside §1.2 grammar",
                self.campaign_id
            )));
        }
        if self.name.trim().is_empty() {
            return Err(CampaignError::Invalid("campaign name is empty".into()));
        }
        if self.start_message.trim().is_empty() {
            return Err(CampaignError::Invalid("start message is empty".into()));
        }
        for (field, value) in self.selections.iter() {
            if value.trim().is_empty() || !valid_segment(value) {
                return Err(CampaignError::Invalid(format!(
                    "selection `{field}` = `{value}` invalid"
                )));
            }
        }
        Ok(())
    }
}

impl Selections {
    /// (manifest key suffix, value) pairs in stable order.
    fn iter(&self) -> impl Iterator<Item = (&'static str, &str)> {
        [
            ("ruleset", self.ruleset.as_str()),
            ("prompt_config", self.prompt_config.as_str()),
            ("calendar_module", self.calendar_module.as_str()),
            ("scene_tracker", self.scene_tracker.as_str()),
        ]
        .into_iter()
    }
}

/// The materialized campaign folder layout (OQ-4).
#[derive(Debug, Clone)]
pub struct CampaignFolder {
    /// `<parent>/<campaign-id>` — the unit of materialization (§1.3).
    pub root: PathBuf,
    /// `<root>/<campaign-id>.doltlite` — the campaign store.
    pub store_path: PathBuf,
    /// `<root>/assets` — content-hash-keyed presentation assets (OQ-3).
    pub assets: PathBuf,
    /// `<root>/journal` — append-only pass-journal sidecars (§9.2).
    pub journal: PathBuf,
    /// `<root>/baseline` — copied baseline content (§1.3 materialization).
    pub baseline: PathBuf,
}

fn folder_layout(campaign_id: &str, parent: &Path) -> CampaignFolder {
    let root = parent.join(campaign_id);
    CampaignFolder {
        store_path: root.join(format!("{campaign_id}.doltlite")),
        root: root.clone(),
        assets: root.join("assets"),
        journal: root.join("journal"),
        baseline: root.join("baseline"),
    }
}

// --- materialization (OQ-4: file copies; OQ-5: validate-first) ------------------

/// Materialize `input` under `parent`: validate → create the folder tree →
/// copy the baseline → create the store → write manifest rows. Validate
/// happens first so invalid input never leaves a partial folder; any failure
/// after folder creation triggers best-effort cleanup of the whole folder.
pub fn materialize(input: &CreationInput, parent: &Path) -> Result<CampaignFolder, CampaignError> {
    input.validate()?;
    let baseline = Baseline::load(&input.baseline_path)?;
    let folder = folder_layout(&input.campaign_id, parent);
    for dir in [
        &folder.root,
        &folder.assets,
        &folder.journal,
        &folder.baseline,
    ] {
        fs::create_dir_all(dir).map_err(|e| io_err(dir, e))?;
    }
    if let Err(e) = finish_materialize(input, &baseline, &folder) {
        cleanup_folder(&folder);
        return Err(e);
    }
    Ok(folder)
}

fn finish_materialize(
    input: &CreationInput,
    baseline: &Baseline,
    folder: &CampaignFolder,
) -> Result<(), CampaignError> {
    // Copy the baseline dir into the campaign folder (§1.3: the campaign's
    // files become the single canonical record; OQ-4: byte-identical copies).
    let src = input
        .baseline_path
        .parent()
        .ok_or_else(|| CampaignError::Invalid("baseline has no parent dir".into()))?;
    let file_name = input
        .baseline_path
        .file_name()
        .ok_or_else(|| CampaignError::Invalid("baseline path has no file name".into()))?;
    copy_file(&src.join(file_name), &folder.baseline.join(file_name))?;
    // The campaign store: bootstrap DDL + schema_version row (T3).
    let store = Store::create(&folder.store_path).map_err(CampaignError::Store)?;
    set_manifest(&store, "campaign.id", &input.campaign_id)?;
    set_manifest(&store, "campaign.name", &input.name)?;
    set_manifest(&store, "baseline.version", &baseline.version.to_string())?;
    set_manifest(&store, "baseline.content_hash", &baseline.content_hash)?;
    for (field, value) in input.selections.iter() {
        set_manifest(&store, &format!("selections.{field}"), value)?;
    }
    Ok(())
}

fn copy_file(from: &Path, to: &Path) -> Result<(), CampaignError> {
    fs::copy(from, to).map_err(|e| io_err(to, e))?;
    Ok(())
}

/// Best-effort cleanup of a partially created campaign folder (OQ-5).
pub fn cleanup_folder(folder: &CampaignFolder) {
    let _ = fs::remove_dir_all(&folder.root);
}

// --- manifest (OQ-2: dotted keys in the store's key-value table) ---------------

/// Read one manifest row; `None` when the key is absent.
pub fn manifest_get(store: &Store, key: &str) -> Result<Option<String>, CampaignError> {
    let rows = store
        .query(
            "SELECT value FROM manifest WHERE key = ?",
            &[doltlite::Value::Text(key.to_string())],
        )
        .map_err(CampaignError::Store)?;
    match rows.first() {
        Some(row) => row
            .get(0)
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .map(Some)
            .ok_or_else(|| CampaignError::Invalid(format!("manifest `{key}` is not text"))),
        None => Ok(None),
    }
}

fn set_manifest(store: &Store, key: &str, value: &str) -> Result<(), CampaignError> {
    store
        .query(
            "INSERT OR REPLACE INTO manifest (key, value) VALUES (?, ?)",
            &[
                doltlite::Value::Text(key.to_string()),
                doltlite::Value::Text(value.to_string()),
            ],
        )
        .map_err(CampaignError::Store)?;
    Ok(())
}

// --- assets (OQ-3: content-hash-keyed files) -------------------------------------

/// Write `bytes` into `folder/assets` as `<hex-sha256>.<ext>` and return the
/// file name. Content-addressed: identical bytes land on the same name.
pub fn write_asset(
    folder: &CampaignFolder,
    ext: &str,
    bytes: &[u8],
) -> Result<String, CampaignError> {
    // Extensions are caller/GM-chosen: reject anything that is not a single
    // grammar segment (blocks `/`, `..`, empty) so the name cannot escape
    // the assets dir.
    let ext = ext.trim_start_matches('.');
    if !valid_segment(ext) {
        return Err(CampaignError::Invalid(format!(
            "asset extension `{ext}` outside grammar"
        )));
    }
    let name = format!("{}.{}", sha256_hex(bytes), ext);
    fs::write(folder.assets.join(&name), bytes).map_err(|e| io_err(&folder.assets, e))?;
    Ok(name)
}

// --- opening event (OQ-5: the apply stage's only effect) ------------------------

/// Build the chronicle opening record as a store-write effect: pass id
/// `create`, step 0 → record `create#0`, player-facing (the start message is
/// what the player reads), authored provenance (§1.5/§1.6).
pub fn opening_event(input: &CreationInput) -> Result<Effect, CampaignError> {
    let baseline = Baseline::load(&input.baseline_path)?;
    let record = ChronicleRecord {
        pass_id: CREATION_PASS_ID.to_string(),
        step_seq: 0,
        // Creation happens before the calendar starts; day is caller-supplied
        // everywhere else (OQ-7), fixed at 0 here for determinism.
        day: 0,
        scope: "core".to_string(),
        rtype: "opening".to_string(),
        payload: json!({
            "start_message": input.start_message,
            "campaign_id": input.campaign_id,
            "baseline_version": baseline.version,
        }),
        visibility: Visibility::Player,
        provenance: Provenance::Authored,
    };
    chronicle::append_effect(&record).map_err(CampaignError::Chronicle)
}

// --- creation context & pass stages (OQ-5/OQ-6) ----------------------------------

/// Threaded through the fn-pointer stages. The context owns the store
/// (behind an `Arc` so stages can carry it forward — `StageFn` takes `&C`
/// and returns an owned `C`, and the store is built mid-pass).
#[derive(Clone)]
pub struct CreationContext {
    pub input: CreationInput,
    pub parent: PathBuf,
    pub folder: Option<CampaignFolder>,
    pub store: Option<std::sync::Arc<Store>>,
    /// Manifest rows as written so far (key → value).
    pub manifest: BTreeMap<String, String>,
    pub applied: bool,
}

impl CreationContext {
    pub fn new(input: CreationInput, parent: PathBuf) -> Self {
        Self {
            input,
            parent,
            folder: None,
            store: None,
            manifest: BTreeMap::new(),
            applied: false,
        }
    }
}

fn stage_failed(step: &'static str, e: CampaignError) -> FlowError {
    FlowError::StageFailed {
        step,
        message: e.to_string(),
    }
}

/// Stage 1 (OQ-5): all input + baseline checks, before any folder exists.
pub fn validate_stage(ctx: &CreationContext) -> Result<(CreationContext, Vec<Effect>), FlowError> {
    ctx.input
        .validate()
        .and_then(|()| Baseline::load(&ctx.input.baseline_path).map(|_| ()))
        .map_err(|e| stage_failed("validate", e))?;
    Ok((ctx.clone(), vec![]))
}

/// Stage 2: folder tree + baseline copy + store + manifest rows.
pub fn materialize_stage(
    ctx: &CreationContext,
) -> Result<(CreationContext, Vec<Effect>), FlowError> {
    let folder =
        materialize(&ctx.input, &ctx.parent).map_err(|e| stage_failed("materialize", e))?;
    // From here the folder exists on disk: every failure path below must
    // clean it up before returning (OQ-5), since the driver only cleans via
    // `ctx.folder`, which is still `None` until this stage succeeds.
    let store = match Store::open(&folder.store_path) {
        Ok(s) => std::sync::Arc::new(s),
        Err(e) => {
            cleanup_folder(&folder);
            return Err(stage_failed("materialize", CampaignError::Store(e)));
        }
    };
    let rows = match store.query("SELECT key, value FROM manifest ORDER BY key", &[]) {
        Ok(r) => r,
        Err(e) => {
            cleanup_folder(&folder);
            return Err(stage_failed("materialize", CampaignError::Store(e)));
        }
    };
    let mut manifest = BTreeMap::new();
    for row in &rows {
        if let (Some(k), Some(v)) = (
            row.get(0).and_then(|x| x.as_str()),
            row.get(1).and_then(|x| x.as_str()),
        ) {
            manifest.insert(k.to_string(), v.to_string());
        }
    }
    let mut next = ctx.clone();
    next.folder = Some(folder);
    next.store = Some(store);
    next.manifest = manifest;
    Ok((next, vec![]))
}

/// Stage 3: emit the opening event; the driver applies it and checkpoints.
pub fn apply_stage(ctx: &CreationContext) -> Result<(CreationContext, Vec<Effect>), FlowError> {
    let effect = opening_event(&ctx.input).map_err(|e| stage_failed("apply", e))?;
    let mut next = ctx.clone();
    next.applied = true;
    Ok((next, vec![effect]))
}

// --- creation driver (OQ-5) -------------------------------------------------------

/// Result of a successful creation: folder, open store, opening checkpoint.
pub struct CreatedCampaign {
    pub folder: CampaignFolder,
    pub store: std::sync::Arc<Store>,
    /// The opening checkpoint; its ref is the future variant branch point.
    pub checkpoint: crate::store::CheckpointInfo,
}

/// Run the full creation pass (validate → materialize → apply) and the
/// opening checkpoint barrier + `ref_index` manifest row, atomically: any
/// failure after materialization cleans the folder (OQ-5).
///
/// `flow::run` is not used because it requires the effect executor up front,
/// while the store only exists after the materialize stage (OQ-6: the
/// executor is constructed per stage from `&ctx.store` instead).
pub fn create_campaign(
    input: &CreationInput,
    parent: &Path,
) -> Result<CreatedCampaign, CampaignError> {
    let mut ctx = CreationContext::new(input.clone(), parent.to_path_buf());
    for stage in [validate_stage, materialize_stage, apply_stage] {
        let (next, effects) = match stage(&ctx) {
            Ok(v) => v,
            Err(e) => {
                if let Some(folder) = &ctx.folder {
                    cleanup_folder(folder);
                }
                return Err(CampaignError::Flow(e));
            }
        };
        ctx = next;
        if !effects.is_empty() {
            apply_effects(&ctx, &effects)?;
        }
    }
    // Post-pass (checkpoint + ref_index): any failure here must also clean
    // the folder — creation is atomic up to and including the barrier.
    match finish_pass(&ctx) {
        Ok(created) => Ok(created),
        Err(e) => {
            if let Some(folder) = &ctx.folder {
                cleanup_folder(folder);
            }
            Err(e)
        }
    }
}

/// Post-pass tail: opening checkpoint barrier + `ref_index` manifest row.
fn finish_pass(ctx: &CreationContext) -> Result<CreatedCampaign, CampaignError> {
    let store = ctx
        .store
        .clone()
        .ok_or_else(|| CampaignError::Invalid("store missing after pass".into()))?;
    let checkpoint = store
        .checkpoint(CREATION_PASS_ID, "campaign creation opening")
        .map_err(CampaignError::Store)?;
    let ref_index = json!({ checkpoint.ref_name.as_str(): checkpoint.commit_hash });
    set_manifest(&store, "ref_index", &ref_index.to_string())?;
    let folder = ctx
        .folder
        .clone()
        .ok_or_else(|| CampaignError::Invalid("folder missing after pass".into()))?;
    Ok(CreatedCampaign {
        folder,
        store,
        checkpoint,
    })
}

/// Apply one stage's effects (OQ-6: executor per stage). On failure:
/// executor restore + best-effort folder cleanup, then error out.
fn apply_effects(ctx: &CreationContext, effects: &[Effect]) -> Result<(), CampaignError> {
    let store = ctx
        .store
        .clone()
        .ok_or_else(|| CampaignError::Invalid("store missing".into()))?;
    let mut executor = crate::store::executor::DoltStoreExecutor::new(&store);
    for (i, effect) in effects.iter().enumerate() {
        if let Err(e) = executor.execute(CREATION_PASS_ID, i, effect) {
            let _ = executor.restore(CREATION_PASS_ID);
            if let Some(folder) = &ctx.folder {
                cleanup_folder(folder);
            }
            return Err(CampaignError::Flow(e));
        }
    }
    Ok(())
}
