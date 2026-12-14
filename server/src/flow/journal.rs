//! Journal sidecar: NDJSON per-pass sidecar I/O, replay decisions, and the
//! bad-observation vocabulary (§9.2 item 3; 0009-T1, resolved OQ L2240–45).
//!
//! Format (0009-T1 D1): one append-only file per pass — `<pass_id>.jsonl`
//! under the shared journal root (`SharedRoots.journal`, §1.3) — holding one
//! JSON object per line. Per-pass names (not content-hash keying) keep a
//! stable file identity so superseded sidecars can be pruned (§9.2 OQ
//! L2243); `pass_id` is caller-contracted to the §1.2 word-segment grammar.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::effect::ModelCallEffect;

// --- journal record shape (§9.2 item 3) ------------------------------------------

/// Journal record shape (§9.2 item 3): one per model observation — an
/// append-only NDJSON line in the pass's sidecar (`<pass_id>.jsonl`) under
/// the shared journal root (§1.3; 0009-T1 D1). The runner appends these and
/// re-injects recorded outputs on replay instead of re-invoking models.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JournalRecord {
    /// Pass id the observation belongs to.
    pub pass_id: String,
    /// 0-based step index of the call.
    pub step_seq: usize,
    /// Profile that served the call.
    pub profile_id: String,
    /// Hash of the call input.
    pub input_hash: String,
    /// Recorded model output.
    pub output: serde_json::Value,
    /// Model identifier.
    pub model: String,
    /// Deterministic timestamp string (Phase 5 supply).
    pub timestamp: String,
}

/// Stub: always None in Phase 1 (no journal I/O); Phase 5 returns recorded
/// outputs for replay re-injection (§9.2 item 3).
pub fn journal_lookup(_pass_id: &str, _step_seq: usize) -> Option<JournalRecord> {
    None
}

// --- journal sidecar I/O (0009-T1) ------------------------------------------------

/// Every failure mode of journal I/O, hand-rolled (precedents [`FlowError`],
/// [`crate::store::StoreError`]; no thiserror).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalError {
    /// Filesystem failure at `path` (reason = deterministic io message).
    Io { path: String, reason: String },
    /// A sidecar line is not a usable record: unparseable JSON or a
    /// missing/wrong-typed required field. `line` is the 1-based file line.
    Corrupt {
        path: String,
        line: usize,
        reason: String,
    },
    /// Pass id outside the §1.2 word-segment grammar (filename safety).
    InvalidPassId { pass_id: String },
}

impl fmt::Display for JournalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, reason } => write!(f, "journal io error at {path}: {reason}"),
            Self::Corrupt { path, line, reason } => {
                write!(f, "corrupt journal record at {path} line {line}: {reason}")
            }
            Self::InvalidPassId { pass_id } => {
                write!(f, "pass id `{pass_id}` outside the word-segment grammar")
            }
        }
    }
}

impl std::error::Error for JournalError {}

/// §1.2 word-segment grammar (`^[a-z][a-z0-9_]*$`) for pass ids, which name
/// sidecar files. Mirrors the campaign's `valid_segment` guard (bootstrap
/// precedent) without a regex dependency or a cross-module import.
fn valid_pass_id(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() => {}
        _ => return false,
    }
    s.chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Deterministic timestamp supply (0009-T1 D5): no clock inside I/O — the
/// clock is injected at construction and callers stamp `JournalRecord`
/// timestamps via [`Journal::timestamp`]. Prod default formats
/// `SystemTime::now()` (epoch millis, rules/dal precedent); tests inject a
/// fixed string (0009-D4).
type Clock = Arc<dyn Fn() -> String + Send + Sync + 'static>;

/// Append-only NDJSON journal sidecars: one file per pass (`<pass_id>.jsonl`
/// under the journal root), one record per line (0009-T1 D1). Writes never
/// rewrite history; superseded sidecars are pruned at file granularity
/// ([`Journal::prune_superseded`], [`Journal::remove_pass`] — OQ L2243).
pub struct Journal {
    root: PathBuf,
    clock: Clock,
}

impl Journal {
    /// Prod handle: wall-clock timestamps ([`SystemTime`], epoch millis).
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            clock: Arc::new(wall_clock_stamp),
        }
    }

    /// Test/deterministic handle: inject a fixed timestamp source (D5).
    pub fn with_clock<F>(root: &Path, clock: F) -> Self
    where
        F: Fn() -> String + Send + Sync + 'static,
    {
        Self {
            root: root.to_path_buf(),
            clock: Arc::new(clock),
        }
    }

    /// Current timestamp string from the injected clock (D5): callers stamp
    /// records with this before [`Journal::append`]; I/O itself never reads
    /// the clock, so re-injected records are never re-stamped.
    pub fn timestamp(&self) -> String {
        (self.clock)()
    }

    /// Append one record as a new NDJSON line to `<pass_id>.jsonl`
    /// (append-only: never rewrites existing lines). The journal root is
    /// created on demand (idempotent, like `ensure_shared_roots`).
    pub fn append(&self, rec: &JournalRecord) -> Result<(), JournalError> {
        let path = self.sidecar_path(&rec.pass_id)?;
        if let Err(e) = fs::create_dir_all(&self.root) {
            return Err(io_err(&self.root, e));
        }
        // Serialization of the closed `JournalRecord` shape (fixed field
        // types, brief D2) cannot fail; the wrap keeps the error vocabulary
        // closed (`Io`) — an unreachable arm, not a second error variant.
        let mut line = serde_json::to_string(rec)
            .map_err(|e| io_err(&path, std::io::Error::other(e.to_string())))?;
        line.push('\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| io_err(&path, e))?;
        file.write_all(line.as_bytes())
            .map_err(|e| io_err(&path, e))
    }

    /// The recorded observation for `(pass_id, step_seq)`, if any (D2).
    ///
    /// Last-valid-wins (D4): corrupt lines are skipped, so the last VALID
    /// record for the step wins — a re-invoke's fresh record supersedes the
    /// bad one it replaces without any in-place deletion. If no valid record
    /// exists for the step but the sidecar holds corrupt lines, the
    /// corruption is surfaced as [`JournalError::Corrupt`] (the caller
    /// discards and re-invokes); a truly absent step is `Ok(None)`.
    /// Trailing partial lines (crash mid-write) are ignored.
    pub fn lookup(
        &self,
        pass_id: &str,
        step_seq: usize,
    ) -> Result<Option<JournalRecord>, JournalError> {
        let path = self.sidecar_path(pass_id)?;
        if !path.exists() {
            return Ok(None);
        }
        let text = fs::read_to_string(&path).map_err(|e| io_err(&path, e))?;
        let mut found: Option<JournalRecord> = None;
        let mut corrupt: Option<(usize, String)> = None;
        for (idx, line) in parse_lines(&text) {
            match serde_json::from_str::<JournalRecord>(line) {
                Ok(rec) if rec.pass_id == pass_id && rec.step_seq == step_seq => {
                    found = Some(rec); // last valid wins
                    corrupt = None; // a valid record supersedes earlier corruption
                }
                Ok(_) => {} // other pass/step: not our key
                Err(e) => corrupt = Some((idx + 1, e.to_string())),
            }
        }
        match (found, corrupt) {
            (Some(rec), _) => Ok(Some(rec)),
            (None, Some((line, reason))) => Err(JournalError::Corrupt {
                path: path.display().to_string(),
                line,
                reason,
            }),
            (None, None) => Ok(None),
        }
    }

    /// All VALID records of one pass, in file order; corrupt lines and
    /// trailing partial lines are skipped (inspection is lenient — D4
    /// discard). Absent sidecar = empty vec.
    pub fn load_pass(&self, pass_id: &str) -> Result<Vec<JournalRecord>, JournalError> {
        let path = self.sidecar_path(pass_id)?;
        if !path.exists() {
            return Ok(Vec::new());
        }
        let text = fs::read_to_string(&path).map_err(|e| io_err(&path, e))?;
        Ok(parse_lines(&text)
            .filter_map(|(_, line)| serde_json::from_str::<JournalRecord>(line).ok())
            .filter(|rec| rec.pass_id == pass_id)
            .collect())
    }

    /// Delete a pass's sidecar (prune-when-superseded hook, D6). `false`
    /// when the sidecar is absent; the predicate-free counterpart of
    /// [`Journal::prune_superseded`].
    pub fn remove_pass(&self, pass_id: &str) -> Result<bool, JournalError> {
        let path = self.sidecar_path(pass_id)?;
        if !path.exists() {
            return Ok(false);
        }
        fs::remove_file(&path).map_err(|e| io_err(&path, e))?;
        Ok(true)
    }

    /// Delete every sidecar the caller predicate marks superseded (D6):
    /// the predicate is caller policy — no scheduler here (OQ L2243).
    /// Only valid-grammar `.jsonl` sidecars are considered; stray files in
    /// the root are left alone. Returns the removed pass ids, sorted
    /// (deterministic).
    pub fn prune_superseded(
        &self,
        is_superseded: impl Fn(&str) -> bool,
    ) -> Result<Vec<String>, JournalError> {
        if !self.root.exists() {
            return Ok(Vec::new());
        }
        let entries = fs::read_dir(&self.root).map_err(|e| io_err(&self.root, e))?;
        let mut removed = Vec::new();
        // Scan collects (name, is_file): a DIRECTORY named `<valid>.jsonl`
        // is skipped — pruning targets sidecar files only, and `remove_file`
        // on a directory would abort the scan mid-way with partial removal.
        // Genuine I/O errors on real sidecar files still propagate below.
        let mut entries_by_name: Vec<(String, bool)> = entries
            .filter_map(|e| {
                let entry = e.ok()?;
                let name = entry.file_name().to_string_lossy().into_owned();
                let is_file = entry.file_type().map(|t| t.is_file()).unwrap_or(false);
                Some((name, is_file))
            })
            .collect();
        entries_by_name.sort(); // deterministic scan order
        for (name, is_file) in entries_by_name {
            let Some(stem) = name.strip_suffix(".jsonl") else {
                continue;
            };
            if !is_file || !valid_pass_id(stem) || !is_superseded(stem) {
                continue;
            }
            let path = self.root.join(&name);
            fs::remove_file(&path).map_err(|e| io_err(&path, e))?;
            removed.push(stem.to_string());
        }
        Ok(removed)
    }

    /// `<root>/<pass_id>.jsonl`, rejecting pass ids outside the grammar
    /// (filename safety, A2 caller contract).
    fn sidecar_path(&self, pass_id: &str) -> Result<PathBuf, JournalError> {
        if !valid_pass_id(pass_id) {
            return Err(JournalError::InvalidPassId {
                pass_id: pass_id.to_string(),
            });
        }
        Ok(self.root.join(format!("{pass_id}.jsonl")))
    }
}

/// Wall-clock timestamp: epoch millis as TEXT (rules/dal precedent — opaque
/// bookkeeping; tests inject a fixed clock instead, D5).
fn wall_clock_stamp() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().to_string())
        .unwrap_or_else(|_| "0".to_string())
}

/// Filesystem error → [`JournalError::Io`] with a deterministic reason.
fn io_err(path: &Path, e: std::io::Error) -> JournalError {
    JournalError::Io {
        path: path.display().to_string(),
        reason: e.to_string(),
    }
}

/// Split NDJSON content into `(0-based line index, trimmed line)` pairs.
/// The final unterminated non-empty line is a trailing partial (crash
/// mid-write, D4) and is dropped; blank lines are dropped.
fn parse_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let count = text.lines().count();
    let trailing = !text.is_empty() && !text.ends_with('\n');
    text.lines().enumerate().filter_map(move |(idx, line)| {
        let trimmed = line.trim();
        if trimmed.is_empty() || (trailing && idx + 1 == count) {
            None // blank filler or trailing partial line
        } else {
            Some((idx, trimmed))
        }
    })
}

// --- replay decisions (0009-T1 D3/D4) --------------------------------------------

/// Why a recorded observation cannot be re-injected (D3/D4 vocabulary):
/// stale input hash, corrupt sidecar, or no record at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadReason {
    /// The recorded `input_hash` differs from the current call's.
    Stale,
    /// The sidecar holds an unparseable/invalid record for the step.
    Corrupt,
    /// No record exists for `(pass_id, step_seq)`.
    Absent,
}

/// Pure replay decision at the ModelCall hook (D3): a hit whose
/// `input_hash` matches the call re-injects verbatim — even if the recorded
/// output is semantically bad (§9.2 L2118–2121) — with no live call and no
/// new append (idempotent). Mismatch re-invokes with [`BadReason::Stale`]
/// (replay identity keys on content); absence re-invokes with
/// [`BadReason::Absent`]. [`BadReason::Corrupt`] never reaches this pure
/// fn — corrupt sidecars surface as [`JournalError::Corrupt`] from
/// [`Journal::lookup`], which callers map to `ReInvoke(Corrupt)` directly.
pub fn replay_decision(record: Option<&JournalRecord>, call: &ModelCallEffect) -> ReplayDecision {
    match record {
        None => ReplayDecision::ReInvoke(BadReason::Absent),
        Some(rec) if rec.input_hash == call.input_hash => ReplayDecision::Reinject,
        Some(_) => ReplayDecision::ReInvoke(BadReason::Stale),
    }
}

/// Outcome of the replay decision (D3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayDecision {
    /// Reuse the recorded output verbatim: no live call, no new append.
    Reinject,
    /// Re-invoke the model and append a fresh record for the same
    /// `(pass_id, step_seq)` (the fresh record supersedes — last-write-wins).
    ReInvoke(BadReason),
}

/// Whether a discarded bad observation is load-bearing (D4/A5): an
/// observation whose discard invalidates committed downstream state (a
/// checkpoint ref at step > step_seq, or replay via `recover()` with
/// committed writes) warrants a GM corrective event. The flow layer lacks
/// commit state, so `committed_downstream` is caller-supplied (checkpoint-ref
/// detection is the first heuristic); default false ⇒ silent discard +
/// re-invoke.
pub fn load_bearing(bad: bool, committed_downstream: bool) -> bool {
    bad && committed_downstream
}

/// How a discarded observation is dispositioned (D4 vocabulary): a
/// load-bearing discard raises a GM corrective event; otherwise it is a
/// silent discard + re-invoke. Emission wired T4/T8.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GmDisposition {
    /// Load-bearing: the GM is corrected (chronicle event).
    GmCorrective,
    /// Not load-bearing: silent discard + re-invoke.
    DiscardReinvoke,
}

/// One discarded bad observation (D4): the caller maps this (via
/// [`gm_disposition`]) to a chronicle event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscardedObservation {
    /// Pass the discarded observation belonged to.
    pub pass_id: String,
    /// 0-based step index of the discarded observation.
    pub step_seq: usize,
    /// Why the observation was discarded.
    pub reason: BadReason,
    /// Whether committed downstream state makes it load-bearing.
    pub load_bearing: bool,
}

/// Pure mapping from a discarded observation to its disposition (D4).
pub fn gm_disposition(obs: &DiscardedObservation) -> GmDisposition {
    if obs.load_bearing {
        GmDisposition::GmCorrective
    } else {
        GmDisposition::DiscardReinvoke
    }
}
