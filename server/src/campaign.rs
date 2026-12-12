//! Story creation on the shared store (§1.3–1.4, task 0003).
//!
//! One version-controlled database (`stories.doltlite`) holds the baseline on
//! `main` (bootstrap) and every story as a branch cut from it. Creation is one
//! §9 pass (branch → validate → apply) whose apply step writes per-story
//! manifest rows and seeds the chronicle opening record (`create#0`) on the
//! story branch. Failed passes clean up their branch (story identity = branch;
//! no registry table).

// `Store` wraps doltlite's single-writer connection (Send, not Sync);
// wrapping it in `Arc` is deliberate so the creation driver can hand the
// store out while keeping ownership — the store is moved, never shared
// across threads.
#![allow(clippy::arc_with_non_send_sync)]

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::chronicle::{self, ChronicleRecord, Provenance};
use crate::flow::{Effect, EffectExecutor, FlowError};
use crate::ids::{EntityId, IdError};
use crate::store::executor::DoltStoreExecutor;
use crate::store::{CheckpointInfo, Store, StoreError, refs::RefName};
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
    /// Parse + validate baseline JSON already read into memory. The content
    /// hash covers exactly these bytes, so callers that also persist the raw
    /// text must parse from the same string they hash (single-read rule).
    pub fn parse(raw: &str) -> Result<Baseline, CampaignError> {
        let file: BaselineFile = serde_json::from_str(raw)
            .map_err(|e| CampaignError::Invalid(format!("baseline JSON: {e}")))?;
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
            content_hash: sha256_hex(raw.as_bytes()),
            entities: file.entities,
            opening: file.opening,
            default_selections: file.default_selections,
        })
    }
}

// --- creation input (0003-T4: story on the shared store) ------------------------

/// Caller-supplied story-creation request. The baseline lives on `main`
/// (bootstrap committed it, §1.3), so the input carries no baseline path —
/// creation validates against the store's baseline manifest rows.
#[derive(Debug, Clone)]
pub struct CreationInput {
    /// Story id: §1.2 kebab-case slug (store story-name rules); doubles as
    /// the story branch name (story identity = branch, no registry table).
    pub story_id: String,
    /// Human-readable story name (manifest `story.name`).
    pub name: String,
    /// Module selections; each value must be a non-empty word segment
    /// (§1.2 word grammar — selection values are not branch names, so they
    /// do not follow the store's kebab-case story-name rules).
    pub selections: Selections,
    /// Opening narration for `create#0`; must be non-empty.
    pub start_message: String,
}

impl CreationInput {
    /// §1.4: every input check happens BEFORE story manifest rows are
    /// written and the branch is committed. Story ids go through the
    /// store's story-name validator (single source of truth); selection
    /// values use the word-segment grammar.
    fn validate(&self) -> Result<(), CampaignError> {
        crate::store::validate_story_name(&self.story_id)
            .map_err(|e| CampaignError::Invalid(e.to_string()))?;
        if self.name.trim().is_empty() {
            return Err(CampaignError::Invalid("story name is empty".into()));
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

// --- shared bootstrap (0003 T3: shared DB + baseline on main) --------------------

/// The shared-root layout (parent = shared root): one version-controlled DB
/// plus the shared content-hash-keyed presentation roots (§1.3). Replaces
/// the per-campaign folder layout — nothing is copied per story.
#[derive(Debug, Clone)]
pub struct SharedRoots {
    /// `<parent>` — the shared root itself.
    pub root: PathBuf,
    /// `<parent>/stories.doltlite` — the one shared database.
    pub db_path: PathBuf,
    /// `<parent>/assets` — content-hash-keyed presentation assets (OQ-3).
    pub assets: PathBuf,
    /// `<parent>/journal` — content-hash-keyed pass-journal sidecars (§9.2).
    pub journal: PathBuf,
}

/// Compute the shared-root layout and create the root directories (idempotent).
pub fn ensure_shared_roots(parent: &Path) -> Result<SharedRoots, CampaignError> {
    let roots = SharedRoots {
        root: parent.to_path_buf(),
        db_path: parent.join("stories.doltlite"),
        assets: parent.join("assets"),
        journal: parent.join("journal"),
    };
    for dir in [&roots.root, &roots.assets, &roots.journal] {
        fs::create_dir_all(dir).map_err(|e| io_err(dir, e))?;
    }
    Ok(roots)
}

/// Outcome of a shared-store bootstrap: where the DB lives, which baseline it
/// carries, and the `main` commit holding it.
#[derive(Debug)]
pub struct BootstrapInfo {
    pub db_path: PathBuf,
    pub baseline_version: u32,
    pub baseline_content_hash: String,
    /// The `main` commit carrying the baseline (the bootstrap commit, or the
    /// existing head when re-bootstrapping an already-bootstrapped store).
    pub commit_hash: String,
}

/// Campaign-layer table DDL (via the query escape hatch, like manifest rows):
/// the immutable baseline content, committed to `main` once (§1.3).
const BASELINE_TABLE_DDL: &str =
    "CREATE TABLE IF NOT EXISTS baseline (key TEXT PRIMARY KEY, value TEXT NOT NULL)";

/// Bootstrap the shared store from a baseline folder (§1.3): the folder holds
/// `baseline.json` (+ optional `assets/`, ingested into the shared asset root
/// by content hash). First run creates the DB and commits the baseline to
/// `main`; repeat runs verify the committed baseline matches the folder
/// (mismatch = error — the registration mechanism is future work).
pub fn bootstrap(parent: &Path, baseline_dir: &Path) -> Result<BootstrapInfo, CampaignError> {
    let baseline_file = baseline_dir.join("baseline.json");
    // Single read: parse and the persisted content row come from the same
    // string, so the committed hash can never pair with different bytes.
    let raw_text = fs::read_to_string(&baseline_file).map_err(|e| io_err(&baseline_file, e))?;
    let baseline = Baseline::parse(&raw_text)?;
    let roots = ensure_shared_roots(parent)?;
    ingest_baseline_assets(baseline_dir, &roots)?;
    // Zero-byte leftovers (crashed create) stay creatable — mirror
    // `Store::create`'s content guard.
    let has_db = fs::metadata(&roots.db_path)
        .map(|m| m.len() > 0)
        .unwrap_or(false);
    let store = if has_db {
        let s = Store::open(&roots.db_path).map_err(CampaignError::Store)?;
        match verify_bootstrapped(&s, &baseline, &raw_text)? {
            VerifyOutcome::Matches => s,
            VerifyOutcome::Mismatch(msg) => return Err(CampaignError::Invalid(msg)),
            VerifyOutcome::Leftover => {
                // A crashed bootstrap left a DB with no committed baseline
                // rows; nothing durable was committed, so recreating loses
                // nothing (T6 no-partial-state standard).
                drop(s);
                let _ = fs::remove_file(&roots.db_path);
                create_bootstrapped_store(&roots, &baseline, &raw_text)?
            }
        }
    } else {
        match create_bootstrapped_store(&roots, &baseline, &raw_text) {
            Ok(s) => s,
            Err(e) => {
                // Never leave a partially bootstrapped DB behind.
                let _ = fs::remove_file(&roots.db_path);
                return Err(e);
            }
        }
    };
    let commit_hash = main_head(&store)?;
    Ok(BootstrapInfo {
        db_path: roots.db_path,
        baseline_version: baseline.version,
        baseline_content_hash: baseline.content_hash,
        commit_hash,
    })
}

/// Outcome of verifying an existing shared store against a baseline folder.
enum VerifyOutcome {
    /// The store carries exactly this baseline.
    Matches,
    /// The store has no baseline rows at all — a crashed-bootstrap leftover;
    /// safe to delete and recreate (nothing was durably committed).
    Leftover,
    /// The store carries a *different* baseline (the registration mechanism
    /// that updates `main` is future work).
    Mismatch(String),
}

/// Verify an existing shared store against the baseline folder. Missing
/// provenance rows mean no bootstrap commit ever landed (crash leftover);
/// present-but-different rows mean a genuine baseline change.
fn verify_bootstrapped(
    store: &Store,
    baseline: &Baseline,
    raw_text: &str,
) -> Result<VerifyOutcome, CampaignError> {
    let version = manifest_get(store, "baseline.version")?;
    let hash = manifest_get(store, "baseline.content_hash")?;
    let (Some(version), Some(hash)) = (version, hash) else {
        return Ok(VerifyOutcome::Leftover);
    };
    if version != baseline.version.to_string() {
        return Ok(VerifyOutcome::Mismatch(format!(
            "baseline mismatch: store carries version {version}, folder has {}",
            baseline.version
        )));
    }
    if hash != baseline.content_hash {
        return Ok(VerifyOutcome::Mismatch(format!(
            "baseline mismatch: store carries content hash {hash}, folder has {}",
            baseline.content_hash
        )));
    }
    let rows = store
        .query("SELECT value FROM baseline WHERE key = 'content'", &[])
        .map_err(CampaignError::Store)?;
    let stored = rows.first().and_then(|r| r.get(0)).and_then(|v| v.as_str());
    match stored {
        None => Ok(VerifyOutcome::Leftover),
        Some(stored) if stored != raw_text => Ok(VerifyOutcome::Mismatch(
            "baseline mismatch: stored baseline content differs from folder".into(),
        )),
        Some(_) => Ok(VerifyOutcome::Matches),
    }
}

/// Create the shared DB and commit the baseline to `main` (first bootstrap,
/// or recovery from a crashed-bootstrap leftover).
fn create_bootstrapped_store(
    roots: &SharedRoots,
    baseline: &Baseline,
    raw_text: &str,
) -> Result<Store, CampaignError> {
    let s = Store::create(&roots.db_path).map_err(CampaignError::Store)?;
    s.query(BASELINE_TABLE_DDL, &[])
        .map_err(CampaignError::Store)?;
    set_manifest(&s, "baseline.version", &baseline.version.to_string())?;
    set_manifest(&s, "baseline.content_hash", &baseline.content_hash)?;
    s.query(
        "INSERT OR REPLACE INTO baseline (key, value) VALUES ('content', ?)",
        &[doltlite::Value::Text(raw_text.to_string())],
    )
    .map_err(CampaignError::Store)?;
    s.commit(&format!("bootstrap: baseline v{}", baseline.version))
        .map_err(CampaignError::Store)?;
    Ok(s)
}

/// The `main` branch head hash (bootstrap returns it as provenance).
fn main_head(store: &Store) -> Result<String, CampaignError> {
    let rows = store
        .query("SELECT hash FROM dolt_branches() WHERE name = 'main'", &[])
        .map_err(CampaignError::Store)?;
    rows.first()
        .and_then(|r| r.get(0))
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| CampaignError::Invalid("main branch not found after bootstrap".into()))
}

/// Ingest a baseline folder's `assets/` into the shared asset root by content
/// hash (identical bytes dedupe). Absent `assets/` is a no-op.
fn ingest_baseline_assets(baseline_dir: &Path, roots: &SharedRoots) -> Result<(), CampaignError> {
    let asset_dir = baseline_dir.join("assets");
    if !asset_dir.exists() {
        return Ok(());
    }
    let entries = fs::read_dir(&asset_dir).map_err(|e| io_err(&asset_dir, e))?;
    for entry in entries {
        let entry = entry.map_err(|e| io_err(&asset_dir, e))?;
        let path = entry.path();
        let ext = path.extension().and_then(|e| e.to_str()).ok_or_else(|| {
            CampaignError::Invalid(format!(
                "baseline asset `{}` has no extension",
                path.display()
            ))
        })?;
        let bytes = fs::read(&path).map_err(|e| io_err(&path, e))?;
        write_content_file(&roots.assets, ext, &bytes)?;
    }
    Ok(())
}

/// Write `bytes` into `dir` as `<sha256>.<ext>` (content-addressed). An
/// existing file with that name is kept as-is and its name returned —
/// identical bytes dedupe across stories (hash equality ⇒ content equality).
pub fn write_content_file(dir: &Path, ext: &str, bytes: &[u8]) -> Result<String, CampaignError> {
    let ext = ext.trim_start_matches('.');
    if !valid_segment(ext) {
        return Err(CampaignError::Invalid(format!(
            "asset extension `{ext}` outside grammar"
        )));
    }
    let name = format!("{}.{}", sha256_hex(bytes), ext);
    let path = dir.join(&name);
    if path.exists() {
        return Ok(name);
    }
    fs::write(&path, bytes).map_err(|e| io_err(dir, e))?;
    Ok(name)
}

/// Write a presentation asset into the shared asset root (dedupe by content
/// hash; §1.3 shared presentation roots).
pub fn write_shared_asset(
    roots: &SharedRoots,
    ext: &str,
    bytes: &[u8],
) -> Result<String, CampaignError> {
    write_content_file(&roots.assets, ext, bytes)
}

/// Write a pass-journal sidecar into the shared journal root (dedupe by
/// content hash). The `jsonl` extension is provisional — Phase 5 wires
/// journal I/O (§9.2 item 3 is a stub until then).
pub fn write_shared_journal(roots: &SharedRoots, bytes: &[u8]) -> Result<String, CampaignError> {
    write_content_file(&roots.journal, "jsonl", bytes)
}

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
