//! [`Store`]: the DoltLite-backed campaign store — one connection,
//! stage-then-commit barrier, refs table, manifest, and chronicle
//! access (single-writer contract in the module docs).

use crate::store::refs::{RefError, RefHandle, RefKind, RefName};
use doltlite::{Connection, Value};
use std::collections::BTreeMap;
use std::path::Path;

use super::errors::StoreError;
use super::format::FORMAT_VERSION;
use super::format::probe_format;
use super::stories::{StoryBranch, validate_story_name};
use super::writes::{
    CheckpointInfo, StoreWrite, WriteOp, is_engine_hash, json_to_value, text_at, valid_ident,
};

/// Bootstrap DDL: minimal §1.5/§1.8 shape (OQ-7). T4/T5/T6/T7 evolve their
/// tables; T3 creates, never queries beyond the schema-version row. The
/// schema version lives IN the manifest table (key-value) — no separate
/// `schema_version` table (OQ-7 refinement over design §2).
const BOOTSTRAP_DDL: &str = "
CREATE TABLE IF NOT EXISTS manifest (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS chronicle (
    id TEXT PRIMARY KEY,
    pass_id TEXT NOT NULL,
    step_seq INTEGER NOT NULL,
    day INTEGER NOT NULL,
    scope TEXT NOT NULL,
    type TEXT NOT NULL,
    payload TEXT NOT NULL,
    visibility TEXT NOT NULL,
    provenance TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS tombstone (
    id TEXT PRIMARY KEY,
    reason TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS save_refs (
    name TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    slug TEXT NOT NULL,
    pass_id TEXT,
    commit_hash TEXT NOT NULL,
    content_hashes TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS chronicle_day_scope_type ON chronicle (day, scope, type);
";

/// T4 convergence index (OQ-2): the `(day, scope, type)` recall access
/// pattern. Also part of [`BOOTSTRAP_DDL`]; [`Store::ensure_chronicle_index`]
/// re-runs it idempotently on every open/create so store files created
/// before the index existed converge without a migration framework.
const CHRONICLE_INDEX_DDL: &str =
    "CREATE INDEX IF NOT EXISTS chronicle_day_scope_type ON chronicle (day, scope, type)";

/// The campaign store: owns one DoltLite connection (single-writer, see the
/// module docs).
pub struct Store {
    // Crate-internal visibility: concern files add `impl Store` blocks and
    // need the raw connection for DDL convergence steps (scope.rs, T3).
    pub(super) conn: Connection,
}

impl Store {
    /// Open the connection with a busy timeout (cross-process writer guard).
    fn connect(path: &Path) -> Result<Store, StoreError> {
        let conn = Connection::open(path).map_err(|e| StoreError::Sql(e.message))?;
        conn.busy_timeout(5_000)
            .map_err(|e| StoreError::Sql(e.message))?;
        Ok(Store { conn })
    }

    /// v12 guard shared by create/open: refuse anything but an exact match.
    fn guard_format(path: &Path) -> Result<(), StoreError> {
        match probe_format(path) {
            Ok(info) if info.version == FORMAT_VERSION => Ok(()),
            Ok(info) => Err(StoreError::FormatVersionRefused {
                found: info.version,
            }),
            Err(e) => Err(e),
        }
    }

    /// Create (or idempotently re-open) a campaign store at `path`: v12
    /// guard, bootstrap DDL, schema version 1 (OQ-7).
    pub fn create(path: &Path) -> Result<Store, StoreError> {
        // Zero-byte leftovers (e.g. from a crashed create) stay creatable —
        // only files that actually carry content face the format guard.
        let has_content = path.exists()
            && std::fs::metadata(path)
                .map(|m| m.len() > 0)
                .unwrap_or(false);
        if has_content {
            Self::guard_format(path)?;
        }
        let store = Self::connect(path)?;
        store
            .conn
            .execute_batch(BOOTSTRAP_DDL)
            .map_err(|e| StoreError::Sql(e.message))?;
        store
            .conn
            .execute(
                "INSERT OR IGNORE INTO manifest (key, value) VALUES ('schema_version', '1')",
                &[],
            )
            .map_err(|e| StoreError::Sql(e.message))?;
        store.ensure_chronicle_index()?;
        store.ensure_scope_tables()?;
        store.ensure_lore_tables()?;
        crate::rules::ensure_tables(&store)?;
        crate::store::event::ensure_event_tables(&store)?;
        crate::calendar::ensure_tables(&store)?;
        crate::characters::ensure_tables(&store)?;
        crate::edges::ensure_tables(&store)?;
        crate::orgs::ensure_tables(&store)?;
        crate::items::ensure_tables(&store)?;
        crate::arcs::ensure_tables(&store)?;
        crate::threads::ensure_tables(&store)?;
        crate::beliefs::ensure_tables(&store)?;
        crate::reputation::ensure_tables(&store)?;
        crate::prompt_config::ensure_tables(&store)?;
        crate::memory::ensure_tables(&store)?;
        crate::simulation::ensure_disposition_tables(&store)?;
        crate::chapters::ensure_tables(&store)?;
        Ok(store)
    }

    /// Open an existing campaign store: v12 guard + schema-version check
    /// (`> SUPPORTED_SCHEMA_VERSION` refused with the named reason; never
    /// a partial load, §1.8).
    pub fn open(path: &Path) -> Result<Store, StoreError> {
        if !path.exists() {
            return Err(StoreError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("no store at `{}`", path.display()),
            )));
        }
        Self::guard_format(path)?;
        let store = Self::connect(path)?;
        let found = store.schema_version()?;
        if found > crate::migrations::SUPPORTED_SCHEMA_VERSION {
            return Err(StoreError::SchemaTooNew { found });
        }
        store.ensure_chronicle_index()?;
        store.ensure_scope_tables()?;
        store.ensure_lore_tables()?;
        crate::rules::ensure_tables(&store)?;
        crate::store::event::ensure_event_tables(&store)?;
        crate::calendar::ensure_tables(&store)?;
        crate::characters::ensure_tables(&store)?;
        crate::edges::ensure_tables(&store)?;
        crate::orgs::ensure_tables(&store)?;
        crate::items::ensure_tables(&store)?;
        crate::arcs::ensure_tables(&store)?;
        crate::threads::ensure_tables(&store)?;
        crate::beliefs::ensure_tables(&store)?;
        crate::reputation::ensure_tables(&store)?;
        crate::prompt_config::ensure_tables(&store)?;
        crate::memory::ensure_tables(&store)?;
        crate::simulation::ensure_disposition_tables(&store)?;
        crate::chapters::ensure_tables(&store)?;
        Ok(store)
    }

    /// Idempotent convergence step (OQ-2 ruling B): ensure the chronicle
    /// recall index exists, so stores created before it joined
    /// [`BOOTSTRAP_DDL`] converge on open without a migration framework.
    fn ensure_chronicle_index(&self) -> Result<(), StoreError> {
        self.conn
            .execute(CHRONICLE_INDEX_DDL, &[])
            .map(|_| ())
            .map_err(|e| StoreError::Sql(e.message))
    }

    /// Read the schema version from the manifest row (OQ-7).
    fn schema_version(&self) -> Result<u32, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT value FROM manifest WHERE key = 'schema_version'",
                &[],
            )
            .map_err(|e| StoreError::Sql(e.message))?;
        match row {
            Some(row) => {
                let raw = text_at(&row, 0)?;
                raw.parse::<u32>()
                    .map_err(|_| StoreError::Sql(format!("bad schema_version `{raw}`")))
            }
            None => Err(StoreError::Sql(
                "store not bootstrapped (no schema_version in manifest)".to_string(),
            )),
        }
    }

    /// Begin the staged SQL transaction (§9.2). Call before row effects;
    /// [`Store::checkpoint`] commits it at the barrier.
    pub fn begin(&self) -> Result<(), StoreError> {
        self.conn
            .execute("BEGIN", &[])
            .map(|_| ())
            .map_err(|e| StoreError::Sql(e.message))
    }

    /// Abort the staged transaction: ROLLBACK discards row edits AND
    /// `dolt_add` staging (spike-verified — R5 resolved, no reset fallback
    /// needed). Only valid after [`Store::begin`]; callers track transaction
    /// state (the flow executor does).
    pub fn abort(&self) -> Result<(), StoreError> {
        self.conn
            .execute("ROLLBACK", &[])
            .map(|_| ())
            .map_err(|e| StoreError::Sql(e.message))
    }

    /// Apply one staged row effect inside the open transaction.
    pub fn apply_write(&self, w: &StoreWrite) -> Result<(), StoreError> {
        if !valid_ident(&w.table) {
            return Err(StoreError::Sql(format!("bad table name `{}`", w.table)));
        }
        let obj = w
            .row
            .as_object()
            .ok_or_else(|| StoreError::Sql("row must be a JSON object".to_string()))?;
        if obj.is_empty() {
            return Err(StoreError::Sql("row must not be empty".to_string()));
        }
        let mut cols = Vec::new();
        let mut vals = Vec::new();
        for (k, v) in obj {
            if !valid_ident(k) {
                return Err(StoreError::Sql(format!("bad column name `{k}`")));
            }
            cols.push(k.clone());
            vals.push(json_to_value(v)?);
        }
        let placeholders = vec!["?"; vals.len()].join(", ");
        let sql = match w.op {
            WriteOp::Insert => format!(
                "INSERT INTO {} ({}) VALUES ({placeholders})",
                w.table,
                cols.join(", ")
            ),
            // Full-row match on every provided column. `IS ?` is SQLite's
            // NULL-safe equality — plain `= ?` never matches NULL columns,
            // which would silently no-op deletes of rows carrying nulls.
            WriteOp::Delete => format!(
                "DELETE FROM {} WHERE {}",
                w.table,
                cols.iter()
                    .map(|c| format!("{c} IS ?"))
                    .collect::<Vec<_>>()
                    .join(" AND ")
            ),
        };
        self.conn
            .execute(&sql, &vals)
            .map(|_| ())
            .map_err(|e| StoreError::Sql(e.message))
    }

    /// Read-only passthrough for concept modules (T4 chronicle queries):
    /// one SELECT with bound params. Writes go through [`Store::apply_write`]
    /// inside a staged transaction; this is the read channel only.
    pub fn query(&self, sql: &str, params: &[Value]) -> Result<Vec<doltlite::Row>, StoreError> {
        self.conn
            .query(sql, params)
            .map_err(|e| StoreError::Sql(e.message))
    }

    /// Current HEAD commit hash of the active branch (native refs point at
    /// HEAD; detached HEAD is out of Phase 1 scope).
    fn current_head_hash(&self) -> Result<String, StoreError> {
        let row = self
            .conn
            .query_row("SELECT active_branch()", &[])
            .map_err(|e| StoreError::Sql(e.message))?
            .ok_or_else(|| StoreError::Sql("active_branch() returned no row".to_string()))?;
        let branch = text_at(&row, 0)?;
        let row = self
            .conn
            .query_row(
                "SELECT hash FROM dolt_branches() WHERE name = ?",
                &[Value::Text(branch)],
            )
            .map_err(|e| StoreError::Sql(e.message))?
            .ok_or_else(|| StoreError::Sql("dolt_branches() returned no row".to_string()))?;
        text_at(&row, 0)
    }

    /// `dolt_hashof_table` for one table at one rev (identity primitive, §4).
    /// `rev` may be a commit hash, `HEAD`, or `WORKING`.
    pub fn table_content_hash(&self, table: &str, rev: &str) -> Result<String, StoreError> {
        if !valid_ident(table) {
            return Err(StoreError::Sql(format!("bad table name `{table}`")));
        }
        let row = self
            .conn
            .query_row(
                &format!("SELECT dolt_hashof_table('{table}', ?)"),
                &[Value::Text(rev.to_string())],
            )
            .map_err(|e| StoreError::Sql(e.message))?
            .ok_or_else(|| {
                StoreError::Sql(format!("dolt_hashof_table('{table}') returned no row"))
            })?;
        text_at(&row, 0)
    }

    // --- commits -------------------------------------------------------------------

    /// Stage everything (`dolt_add('-A')`) and commit (`dolt_commit`, durable
    /// on return, commits the open SQL txn and opens a new one); returns the
    /// new commit hash. No save-ref row: a plain commit (0003 T3 bootstrap
    /// commits the baseline to `main` without anchoring a save).
    pub fn commit(&self, message: &str) -> Result<String, StoreError> {
        self.conn
            .execute("SELECT dolt_add('-A')", &[])
            .map(|_| ())
            .map_err(|e| StoreError::Sql(e.message))?;
        text_at(
            &self
                .conn
                .query_row(
                    "SELECT dolt_commit('-m', ?)",
                    &[Value::Text(message.to_string())],
                )
                .map_err(|e| StoreError::Sql(e.message))?
                .ok_or_else(|| StoreError::Sql("dolt_commit returned no row".to_string()))?,
            0,
        )
    }

    // --- checkpoint barrier (§9.2) ------------------------------------------------

    /// The checkpoint barrier: stage everything (`dolt_add('-A')`), commit
    /// (`dolt_commit`, durable on return, commits the open SQL txn and opens
    /// a new one), anchor the pass's checkpoint ref, and record content
    /// hashes against the NEW commit rev (§4 — identity, never commit
    /// hashes).
    pub fn checkpoint(&self, pass_id: &str, message: &str) -> Result<CheckpointInfo, StoreError> {
        let commit_hash = self.commit(message)?;
        let handle = self.ensure_checkpoint(pass_id)?;
        // Identity: hash identity-bearing tables against the new commit rev.
        // Phase 1 carries exactly one: chronicle (T4 owns its queries).
        let mut content_hashes = BTreeMap::new();
        content_hashes.insert(
            "chronicle".to_string(),
            self.table_content_hash("chronicle", &commit_hash)?,
        );
        let hashes_json = serde_json::to_string(&content_hashes)
            .map_err(|e| StoreError::Sql(format!("serialize content hashes: {e}")))?;
        self.conn
            .execute(
                "UPDATE save_refs SET content_hashes = ? WHERE name = ?",
                &[
                    Value::Text(hashes_json),
                    Value::Text(handle.name.as_str().to_string()),
                ],
            )
            .map(|_| ())
            .map_err(|e| StoreError::Sql(e.message))?;
        Ok(CheckpointInfo {
            commit_hash,
            content_hashes,
            ref_name: handle.name,
        })
    }

    // --- refs (registry-authoritative listing; native refs = durable pointers) ---

    /// Resolve a registry row into a [`RefHandle`] (columns: name, kind,
    /// slug, commit_hash).
    fn ref_from_row(row: &doltlite::Row) -> Result<RefHandle, StoreError> {
        let name = RefName::parse(&text_at(row, 0)?).map_err(StoreError::Ref)?;
        let kind = RefKind::parse(&text_at(row, 1)?).ok_or_else(|| {
            StoreError::Sql(format!("bad ref kind in registry: {}", name.as_str()))
        })?;
        let slug = text_at(row, 2)?;
        let commit_hash = text_at(row, 3)?;
        Ok(RefHandle {
            name,
            kind,
            slug,
            commit_hash,
        })
    }

    /// Native tag hash for a tag name, or `None` if absent.
    fn native_tag_hash(&self, name: &str) -> Result<Option<String>, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT tag_hash FROM dolt_tags() WHERE tag_name = ?",
                &[Value::Text(name.to_string())],
            )
            .map_err(|e| StoreError::Sql(e.message))?;
        match row {
            Some(row) => Ok(Some(text_at(&row, 0)?)),
            None => Ok(None),
        }
    }

    /// Idempotently ensure the pass's checkpoint ref exists (§3: resolve
    /// first, create only if absent — replay-safe). CONTRACT: call at the
    /// checkpoint barrier AFTER `dolt_commit` — the native tag anchors the
    /// current HEAD, which is the pass's commit.
    pub fn ensure_checkpoint(&self, pass_id: &str) -> Result<RefHandle, StoreError> {
        let name = RefName::checkpoint(pass_id);
        let existing = self.native_tag_hash(name.as_str())?;
        let commit_hash = match existing {
            Some(hash) => hash,
            None => {
                // Grammar-validated name ⇒ literal interpolation is injection-safe.
                self.conn
                    .execute(&format!("SELECT dolt_tag('{}')", name.as_str()), &[])
                    .map(|_| ())
                    .map_err(|e| StoreError::Sql(e.message))?;
                self.native_tag_hash(name.as_str())?
                    .ok_or_else(|| StoreError::Sql("dolt_tag did not create the tag".into()))?
            }
        };
        // Registry row (authoritative for listing); insert if absent.
        let registered = self
            .conn
            .query_row(
                "SELECT name FROM save_refs WHERE name = ?",
                &[Value::Text(name.as_str().to_string())],
            )
            .map_err(|e| StoreError::Sql(e.message))?;
        if registered.is_none() {
            self.conn
                .execute(
                    "INSERT INTO save_refs (name, kind, slug, pass_id, commit_hash, content_hashes) \
                     VALUES (?, 'checkpoint', ?, ?, ?, '{}')",
                    &[
                        Value::Text(name.as_str().to_string()),
                        Value::Text(name.slug().to_string()),
                        Value::Text(pass_id.to_string()),
                        Value::Text(commit_hash.clone()),
                    ],
                )
                .map(|_| ())
                .map_err(|e| StoreError::Sql(e.message))?;
        }
        let slug = name.slug().to_string();
        Ok(RefHandle {
            name,
            kind: RefKind::Checkpoint,
            slug,
            commit_hash,
        })
    }

    /// Guard: native refs anchor HEAD, so `at` must be the current HEAD ref
    /// (after a checkpoint barrier it always is).
    fn guard_head(&self, at: &RefHandle) -> Result<(), StoreError> {
        let head = self.current_head_hash()?;
        if head != at.commit_hash {
            return Err(RefError::NotHead {
                want: at.commit_hash.clone(),
                got: head,
            }
            .into());
        }
        Ok(())
    }

    /// Create a user save tag (`save.tag.<slug>`) pointing at `at` (must be
    /// the current HEAD — see [`Store::guard_head`]).
    pub fn create_tag(&self, slug: &str, at: &RefHandle) -> Result<RefHandle, StoreError> {
        let name = RefName::parse(&format!("save.tag.{slug}"))?;
        self.guard_head(at)?;
        self.conn
            .execute(&format!("SELECT dolt_tag('{}')", name.as_str()), &[])
            .map(|_| ())
            .map_err(|e| StoreError::Sql(e.message))?;
        self.insert_ref_row(&name, RefKind::Tag, slug, None, &at.commit_hash)?;
        Ok(RefHandle {
            name,
            kind: RefKind::Tag,
            slug: slug.to_string(),
            commit_hash: at.commit_hash.clone(),
        })
    }

    /// Create a what-if fork branch (`save.branch.<slug>`) at `at` (must be
    /// the current HEAD). Branches are movable (§3: `dolt_branch -f` later).
    pub fn create_branch(&self, slug: &str, at: &RefHandle) -> Result<RefHandle, StoreError> {
        let name = RefName::parse(&format!("save.branch.{slug}"))?;
        self.guard_head(at)?;
        self.conn
            .execute(&format!("SELECT dolt_branch('{}')", name.as_str()), &[])
            .map(|_| ())
            .map_err(|e| StoreError::Sql(e.message))?;
        self.insert_ref_row(&name, RefKind::Branch, slug, None, &at.commit_hash)?;
        Ok(RefHandle {
            name,
            kind: RefKind::Branch,
            slug: slug.to_string(),
            commit_hash: at.commit_hash.clone(),
        })
    }

    /// Create a story branch at the current HEAD and switch to it
    /// (task 0003: starting a story = branch + checkout, no data copying).
    ///
    /// Preconditions: HEAD is the baseline branch (`main`) — the story
    /// creation flow (campaign.rs) guarantees the ordering; no open SQL
    /// transaction (cf. [`Store::rewind`]); caller checkpoints first —
    /// uncommitted changes are carried across checkouts, not refused.
    /// Engine refusals (branch already exists, bad start point) surface as
    /// [`StoreError::Sql`].
    pub fn create_story_branch(&self, slug: &str) -> Result<(), StoreError> {
        validate_story_name(slug)?;
        self.conn
            .execute(&format!("SELECT dolt_checkout('-b', '{}')", slug), &[])
            .map(|_| ())
            .map_err(|e| StoreError::Sql(e.message))
    }

    /// Delete a story branch (0003-T4: failed-creation cleanup).
    ///
    /// Engine rule: the CURRENT branch cannot be deleted (spike-proven) —
    /// callers must [`Store::checkout`] away first; the engine refusal
    /// surfaces as [`StoreError::Sql`].
    pub fn delete_story_branch(&self, slug: &str) -> Result<(), StoreError> {
        validate_story_name(slug)?;
        self.conn
            .execute(&format!("SELECT dolt_branch('-D', '{}')", slug), &[])
            .map(|_| ())
            .map_err(|e| StoreError::Sql(e.message))
    }

    /// Switch to an existing story branch or back to the baseline `main`
    /// (task 0003: switching stories = checkout; one active story,
    /// single-writer discipline).
    ///
    /// Same preconditions as [`Store::create_story_branch`]. `main` is
    /// accepted (switching back to the baseline for the next story);
    /// other names must pass [`validate_story_name`]. Engine refusals
    /// (active write statement, unresolved merge/revert, unknown branch)
    /// surface as [`StoreError::Sql`].
    pub fn checkout(&self, branch: &str) -> Result<(), StoreError> {
        if branch != "main" {
            validate_story_name(branch)?;
        }
        self.conn
            .execute(&format!("SELECT dolt_checkout('{}')", branch), &[])
            .map(|_| ())
            .map_err(|e| StoreError::Sql(e.message))
    }

    /// List story branches (task 0003 enumeration): every native branch
    /// except `main` and the `save.` registry-ref namespace, ordered by
    /// name (deterministic).
    pub fn list_story_branches(&self) -> Result<Vec<StoryBranch>, StoreError> {
        let rows = self
            .conn
            .query("SELECT name, hash FROM dolt_branches()", &[])
            .map_err(|e| StoreError::Sql(e.message))?;
        let mut stories: Vec<StoryBranch> = Vec::new();
        for row in &rows {
            let name = text_at(row, 0)?;
            if name == "main" || name.starts_with("save.") {
                continue;
            }
            stories.push(StoryBranch {
                name,
                commit_hash: text_at(row, 1)?,
            });
        }
        stories.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(stories)
    }

    /// Name of the branch currently checked out (task 0003: story
    /// identity = branch name).
    pub fn active_branch_name(&self) -> Result<String, StoreError> {
        let row = self
            .conn
            .query_row("SELECT active_branch()", &[])
            .map_err(|e| StoreError::Sql(e.message))?
            .ok_or_else(|| StoreError::Sql("active_branch() returned no row".to_string()))?;
        text_at(&row, 0)
    }

    /// Registry insert shared by tag/branch creation.
    fn insert_ref_row(
        &self,
        name: &RefName,
        kind: RefKind,
        slug: &str,
        pass_id: Option<&str>,
        commit_hash: &str,
    ) -> Result<(), StoreError> {
        self.conn
            .execute(
                "INSERT INTO save_refs (name, kind, slug, pass_id, commit_hash, content_hashes) \
                 VALUES (?, ?, ?, ?, ?, '{}')",
                &[
                    Value::Text(name.as_str().to_string()),
                    Value::Text(kind.as_str().to_string()),
                    Value::Text(slug.to_string()),
                    pass_id
                        .map(|p| Value::Text(p.to_string()))
                        .unwrap_or(Value::Null),
                    Value::Text(commit_hash.to_string()),
                ],
            )
            .map(|_| ())
            .map_err(|e| StoreError::Sql(e.message))
    }

    /// List registered refs (registry-authoritative), optionally filtered by
    /// kind, ordered by name (deterministic).
    pub fn list_refs(&self, kind: Option<RefKind>) -> Result<Vec<RefHandle>, StoreError> {
        let sql = match kind {
            Some(_) => {
                "SELECT name, kind, slug, commit_hash FROM save_refs WHERE kind = ? ORDER BY name"
            }
            None => "SELECT name, kind, slug, commit_hash FROM save_refs ORDER BY name",
        };
        let params: Vec<Value> = match kind {
            Some(k) => vec![Value::Text(k.as_str().to_string())],
            None => vec![],
        };
        let rows = self
            .conn
            .query(sql, &params)
            .map_err(|e| StoreError::Sql(e.message))?;
        rows.iter().map(Self::ref_from_row).collect()
    }

    /// Resolve one registered ref to its handle (registry-authoritative).
    pub fn resolve(&self, name: &RefName) -> Result<RefHandle, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT name, kind, slug, commit_hash FROM save_refs WHERE name = ?",
                &[Value::Text(name.as_str().to_string())],
            )
            .map_err(|e| StoreError::Sql(e.message))?;
        match row {
            Some(row) => Self::ref_from_row(&row),
            None => Err(StoreError::Ref(RefError::Unknown(
                name.as_str().to_string(),
            ))),
        }
    }

    /// Rewind the working set to a ref: truncate divergent state so the
    /// working set matches the ref's committed content exactly.
    ///
    /// Mechanics: resolve the ref (registry-authoritative), then
    /// `dolt_reset('--hard', <commit>)` (spike-verified) — discards working
    /// edits and staging, restoring the ref's content. PRECONDITION: no open
    /// SQL transaction (the flow executor aborts before rewinding).
    ///
    /// NOTE (design deviation, recorded in the working doc): the design
    /// sketched "checkout ref + truncate"; checkout is deferred to fork
    /// operations (T4+) because tag checkout detaches HEAD and branch
    /// checkout changes where future checkpoints land — rewind here is
    /// content-truncation only, which is what the restore hook needs.
    pub fn rewind(&self, to: &RefName) -> Result<(), StoreError> {
        let handle = self.resolve(to)?;
        // Defense in depth: only engine-shaped hashes (40 lowercase hex) are
        // interpolated into the dolt_reset statement, so even a poisoned
        // registry row cannot inject SQL.
        if !is_engine_hash(&handle.commit_hash) {
            return Err(StoreError::Sql(format!(
                "ref `{}` carries a non-engine commit hash",
                to.as_str()
            )));
        }
        self.conn
            .execute(
                &format!("SELECT dolt_reset('--hard', '{}')", handle.commit_hash),
                &[],
            )
            .map(|_| ())
            .map_err(|e| StoreError::Sql(e.message))
    }
}
