//! Shared bootstrap (§1.3–1.4, 0003 T3: shared DB + baseline on
//! main): [`SharedRoots`]/[`ensure_shared_roots`], [`bootstrap`], and
//! the shared asset/journal writers.

use std::fs;
use std::path::{Path, PathBuf};

use super::baseline::Baseline;
use super::errors::{CampaignError, io_err, sha256_hex, valid_segment};
use super::manifest::{manifest_get, set_manifest};
use crate::store::Store;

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
