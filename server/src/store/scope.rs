//! Scope hierarchy (§3.3): scope KINDS declared as data and scope
//! INSTANCES as records, stored as two additive tables in the campaign
//! store, with indexed queries. Task 0006-T3.
//!
//! # Model (§3.3)
//!
//! * **Scope kinds** are declared data: each campaign declares its scope
//!   kinds (e.g. plane → world → region → settlement → site) and labels;
//!   a kind references its parent kind by name (`parent_kind`, NULL =
//!   root). The hierarchy tree is data, never hard-coded.
//! * **Scope instances** are records with `scope.*` ids (§1.2 — e.g.
//!   `scope.plane.materi`, `scope.settlement.tharren`), each referencing
//!   its parent scope instance by id (`parent_instance`, NULL = root).
//!
//! # Resolved ambiguities (recorded per ticket)
//!
//! * **Descendant traversal follows instance parent refs, not the kind
//!   hierarchy.** §3.3 defines the only instance-level containment
//!   relation as the parent-instance ref; the kind hierarchy constrains
//!   what MAY be declared, not how a live instance tree nests (two
//!   regions of the same kind must not share one "everything in scope"
//!   result). The ticket's "per the declared kind hierarchy" is read as
//!   "data-driven, never positional" (§3.3: indexed lookups, never
//!   positional tree walks).
//! * **Traversal mechanics: bounded app-side walk over the indexed child
//!   list** (no recursive CTE — there is no recursive-CTE precedent in
//!   the codebase, and the instance graph is a forest by construction:
//!   instance ids are insert-only and parent refs are existence-checked
//!   at declaration, so no instance cycle can form). The walk carries a
//!   visited set as defence against corrupt data.
//! * **Declarations are insert-only** (§3.3: declarations are creation
//!   inputs). Re-declaring an existing kind/instance is refused with a
//!   named duplicate error (chronicle-append precedent).
//! * **Instance parent-kind compatibility is NOT enforced**: the named
//!   rejections cover unknown parents/cycles/undeclared kinds only; a
//!   parent instance is any existing instance (§3.3: instances reference
//!   their parent scope instance by ID).
//! * **Queries tolerate missing roots** (empty result); declarations are
//!   the strict side (named errors).
//!
//! Writes ride [`Store::apply_write`] (chronicle-append precedent);
//! reads go through [`Store::query`]. The scope tables converge on
//! create/open via [`Store::ensure_scope_tables`] — the additive
//! convergence pattern, no schema-version bump (OQ-2 ruling B).

use crate::ids::{EntityId, IdError, is_word_segment};
use doltlite::{Row, Value};
use std::collections::{BTreeSet, VecDeque};
use std::fmt;

use super::db::Store;
use super::errors::StoreError;
use super::writes::{StoreWrite, WriteOp, text_at};

// --- DDL (additive only; existing tables untouched) -------------------------

/// Scope-hierarchy tables + access-path indexes (task 0006-T3). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by
/// [`Store::ensure_scope_tables`] so stores created before the tables
/// existed converge without a migration framework (OQ-2 ruling B pattern).
pub(super) const SCOPE_TABLE_DDL: &str = "
CREATE TABLE IF NOT EXISTS scope_kinds (
    kind TEXT PRIMARY KEY,
    parent_kind TEXT,
    label TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS scope_instances (
    instance_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    parent_instance TEXT,
    label TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS scope_instances_kind ON scope_instances (kind);
CREATE INDEX IF NOT EXISTS scope_instances_parent ON scope_instances (parent_instance);
";

// --- errors (hand-rolled; minimal-deps house rule) ---------------------------

/// Why a scope declaration or query was refused — named reasons with
/// deterministic Display (ids/errors.rs + calendar/errors.rs convention).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ScopeError {
    /// §1.2 grammar failure on a scope instance id (carries the named
    /// underlying reason).
    Malformed(IdError),
    /// A scope instance id parsed but its domain segment is not `scope`
    /// (§1.2 registration check).
    BadDomain { raw: String, domain: String },
    /// A scope kind name violates the §1.2 word-segment grammar
    /// (`^[a-z][a-z0-9_]*$`).
    BadKindName { raw: String },
    /// A scope kind was declared twice (insert-only declarations).
    DuplicateKind { kind: String },
    /// A scope instance was assigned twice; `scope.*` ids are unique per
    /// campaign store (chronicle-append precedent).
    DuplicateInstance { instance_id: String },
    /// A kind declaration references a parent kind that was never declared.
    UnknownParentKind { kind: String, parent_kind: String },
    /// A kind declaration closes a loop in the kind hierarchy (self-parent
    /// or an ancestor chain that reaches the declared kind).
    KindCycle { kind: String, parent_kind: String },
    /// An instance declaration references a parent instance that does not
    /// exist.
    UnknownParentInstance {
        instance_id: String,
        parent_instance: String,
    },
    /// An instance declares a kind that was never declared.
    UndeclaredKind { instance_id: String, kind: String },
}

impl fmt::Display for ScopeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed(e) => write!(f, "malformed scope id: {e}"),
            Self::BadDomain { raw, domain } => {
                write!(f, "scope id `{raw}`: domain `{domain}` is not `scope`")
            }
            Self::BadKindName { raw } => write!(
                f,
                "invalid scope kind name `{raw}`: expected `^[a-z][a-z0-9_]*$`"
            ),
            Self::DuplicateKind { kind } => write!(f, "scope kind `{kind}` already declared"),
            Self::DuplicateInstance { instance_id } => {
                write!(f, "scope instance `{instance_id}` already declared")
            }
            Self::UnknownParentKind { kind, parent_kind } => write!(
                f,
                "scope kind `{kind}`: unknown parent kind `{parent_kind}`"
            ),
            Self::KindCycle { kind, parent_kind } => write!(
                f,
                "scope kind `{kind}`: parent kind `{parent_kind}` closes a cycle"
            ),
            Self::UnknownParentInstance {
                instance_id,
                parent_instance,
            } => write!(
                f,
                "scope instance `{instance_id}`: unknown parent instance `{parent_instance}`"
            ),
            Self::UndeclaredKind { instance_id, kind } => write!(
                f,
                "scope instance `{instance_id}`: kind `{kind}` is not declared"
            ),
        }
    }
}

impl std::error::Error for ScopeError {}

// --- record types ------------------------------------------------------------

/// One declared scope kind (§3.3): kind name (PK), optional parent-kind
/// ref (NULL = root), label.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ScopeKindDecl {
    /// Kind name — a §1.2 word segment (`^[a-z][a-z0-9_]*$`); occupies the
    /// kind segment of `scope.<kind>.<slug>` instance ids.
    pub kind: String,
    /// Parent kind name (NULL = root).
    pub parent_kind: Option<String>,
    /// Human-readable label (declared data, free text).
    pub label: String,
}

/// One declared scope instance (§3.3): a `scope.*` entity id (PK), its
/// declared kind, an optional parent-instance ref (NULL = root), label.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ScopeInstance {
    /// The instance's `scope.*` id (§1.2 validated newtype).
    pub id: EntityId,
    /// The declared kind this instance belongs to.
    pub kind: String,
    /// Parent instance id (NULL = root); the containment relation the
    /// descendant queries walk.
    pub parent: Option<EntityId>,
    /// Human-readable label (declared data, free text).
    pub label: String,
}

// --- row helpers -------------------------------------------------------------

/// Extract a TEXT-or-NULL column at `idx` (nullable parent refs;
/// `text_at` refuses NULL, so nullable columns get their own accessor).
fn opt_text(row: &Row, idx: usize) -> Result<Option<String>, StoreError> {
    match row.get(idx) {
        Some(Value::Text(s)) => Ok(Some(s.clone())),
        Some(Value::Null) | None => Ok(None),
        _ => Err(StoreError::Sql(format!(
            "expected text-or-null column #{idx}"
        ))),
    }
}

/// Rows written through the validation paths below always carry parseable
/// ids; an unparseable row id means corrupt data — refuse loudly.
fn parse_id(raw: &str, column: &str) -> Result<EntityId, StoreError> {
    EntityId::parse(raw).map_err(|e| {
        StoreError::Sql(format!(
            "scope row carries an unparseable {column} `{raw}`: {e}"
        ))
    })
}

fn kind_from_row(row: &Row) -> Result<ScopeKindDecl, StoreError> {
    Ok(ScopeKindDecl {
        kind: text_at(row, 0)?,
        parent_kind: opt_text(row, 1)?,
        label: text_at(row, 2)?,
    })
}

fn instance_from_row(row: &Row) -> Result<ScopeInstance, StoreError> {
    let id = parse_id(&text_at(row, 0)?, "instance id");
    let parent = opt_text(row, 2)?
        .map(|raw| parse_id(&raw, "parent instance ref"))
        .transpose()?;
    Ok(ScopeInstance {
        id: id?,
        kind: text_at(row, 1)?,
        parent,
        label: text_at(row, 3)?,
    })
}

/// Insert effects for the two scope tables (`apply_write` input; OQ-5
/// scalar rows only — `Option<&str>` serializes to null or text).
fn kind_insert(kind: &str, parent: Option<&str>, label: &str) -> StoreWrite {
    StoreWrite {
        table: "scope_kinds".to_string(),
        op: WriteOp::Insert,
        row: serde_json::json!({
            "kind": kind,
            "parent_kind": parent,
            "label": label,
        }),
    }
}

fn instance_insert(id: &str, kind: &str, parent: Option<&str>, label: &str) -> StoreWrite {
    StoreWrite {
        table: "scope_instances".to_string(),
        op: WriteOp::Insert,
        row: serde_json::json!({
            "instance_id": id,
            "kind": kind,
            "parent_instance": parent,
            "label": label,
        }),
    }
}
// --- Store surface ------------------------------------------------------------

impl Store {
    /// Idempotent convergence step (OQ-2 ruling B pattern, cf.
    /// [`Store::ensure_chronicle_index`]): ensure the scope tables exist,
    /// so stores created before task 0006-T3 converge on open without a
    /// migration framework. Additive DDL only — existing tables untouched.
    pub(super) fn ensure_scope_tables(&self) -> Result<(), StoreError> {
        self.conn
            .execute_batch(SCOPE_TABLE_DDL)
            .map_err(|e| StoreError::Sql(e.message))
    }

    /// Declared-kind existence (internal; declaration + query guards).
    fn kind_exists(&self, kind: &str) -> Result<bool, StoreError> {
        let rows = self.query(
            "SELECT kind FROM scope_kinds WHERE kind = ?",
            &[Value::Text(kind.to_string())],
        )?;
        Ok(!rows.is_empty())
    }

    /// Declared scope kind by name (NULL parent = root).
    pub fn get_scope_kind(&self, kind: &str) -> Result<Option<ScopeKindDecl>, StoreError> {
        let rows = self.query(
            "SELECT kind, parent_kind, label FROM scope_kinds WHERE kind = ?",
            &[Value::Text(kind.to_string())],
        )?;
        rows.first().map(kind_from_row).transpose()
    }

    /// Declare one scope kind (§3.3 declared data). Validation order
    /// (deterministic): duplicate → kind-name grammar → parent-name grammar
    /// → self-parent cycle → parent-kind existence → ancestor-chain cycle.
    /// The duplicate check comes first (a pure existence check with no
    /// ordering hazard) so re-declaring an existing kind always reports
    /// [`ScopeError::DuplicateKind`], never a parent-ref error.
    /// Insert-only: re-declaring an existing kind is refused.
    pub fn declare_scope_kind(
        &self,
        kind: &str,
        parent_kind: Option<&str>,
        label: &str,
    ) -> Result<(), StoreError> {
        if self.kind_exists(kind)? {
            return Err(ScopeError::DuplicateKind {
                kind: kind.to_string(),
            }
            .into());
        }
        if !is_word_segment(kind) {
            return Err(ScopeError::BadKindName {
                raw: kind.to_string(),
            }
            .into());
        }
        if let Some(parent) = parent_kind {
            if !is_word_segment(parent) {
                return Err(ScopeError::BadKindName {
                    raw: parent.to_string(),
                }
                .into());
            }
            // Self-parent is the degenerate cycle case — name it as such.
            if parent == kind {
                return Err(ScopeError::KindCycle {
                    kind: kind.to_string(),
                    parent_kind: parent.to_string(),
                }
                .into());
            }
            if !self.kind_exists(parent)? {
                return Err(ScopeError::UnknownParentKind {
                    kind: kind.to_string(),
                    parent_kind: parent.to_string(),
                }
                .into());
            }
            // Ancestor-chain walk: refuse a declaration that would close a
            // loop. Insert-only declarations cannot reach the new kind here,
            // so this also defends against corrupt pre-existing chains
            // (visited set ⇒ terminates on any data).
            let mut current = parent.to_string();
            let mut seen = vec![kind.to_string()];
            loop {
                if seen.contains(&current) {
                    return Err(ScopeError::KindCycle {
                        kind: kind.to_string(),
                        parent_kind: parent.to_string(),
                    }
                    .into());
                }
                seen.push(current.clone());
                let Some(next) = self.kind_parent(&current)? else {
                    break; // reached a root — chain is acyclic
                };
                current = next;
            }
        }
        self.apply_write(&kind_insert(kind, parent_kind, label))
    }

    /// One kind's parent-kind ref (NULL = root / undeclared).
    fn kind_parent(&self, kind: &str) -> Result<Option<String>, StoreError> {
        let rows = self.query(
            "SELECT parent_kind FROM scope_kinds WHERE kind = ?",
            &[Value::Text(kind.to_string())],
        )?;
        match rows.first() {
            Some(row) => Ok(opt_text(row, 0)?),
            None => Ok(None),
        }
    }
    /// Declare one scope instance (§3.3 record). Validation order
    /// (deterministic): id grammar → `scope` domain identity →
    /// duplicate → kind declared → parent-instance existence. Insert-only.
    pub fn declare_scope_instance(
        &self,
        instance_id: &str,
        kind: &str,
        parent_instance: Option<&str>,
        label: &str,
    ) -> Result<(), StoreError> {
        // §1.2 grammar + §3.3 domain identity: parse as an EntityId, then
        // require the domain to BE `scope`. Registration membership alone
        // is not enough — every builtin domain would pass
        // `DomainRegistry::validate`, and `scope` itself is builtin, so
        // the grammar check already subsumes registration here.
        let id = EntityId::parse(instance_id).map_err(ScopeError::Malformed)?;
        if id.domain() != "scope" {
            return Err(ScopeError::BadDomain {
                raw: instance_id.to_string(),
                domain: id.domain().to_string(),
            }
            .into());
        }
        if self.instance_exists(instance_id)? {
            return Err(ScopeError::DuplicateInstance {
                instance_id: instance_id.to_string(),
            }
            .into());
        }
        if !self.kind_exists(kind)? {
            return Err(ScopeError::UndeclaredKind {
                instance_id: instance_id.to_string(),
                kind: kind.to_string(),
            }
            .into());
        }
        // Parent refs are existence-checked, not grammar-checked: every
        // stored instance id parsed at declaration, so a non-parseable ref
        // simply cannot resolve (and `scope.*` ids are all parseable anyway).
        if let Some(parent) = parent_instance
            && !self.instance_exists(parent)?
        {
            return Err(ScopeError::UnknownParentInstance {
                instance_id: instance_id.to_string(),
                parent_instance: parent.to_string(),
            }
            .into());
        }
        self.apply_write(&instance_insert(instance_id, kind, parent_instance, label))
    }

    /// Instance existence (internal guard).
    fn instance_exists(&self, instance_id: &str) -> Result<bool, StoreError> {
        let rows = self.query(
            "SELECT instance_id FROM scope_instances WHERE instance_id = ?",
            &[Value::Text(instance_id.to_string())],
        )?;
        Ok(!rows.is_empty())
    }

    /// Get one scope instance by id. A malformed id is a named refusal
    /// (queries are strict on grammar, tolerant on existence — absent
    /// yields `Ok(None)`).
    pub fn get_scope_instance(
        &self,
        instance_id: &str,
    ) -> Result<Option<ScopeInstance>, StoreError> {
        let id = EntityId::parse(instance_id).map_err(ScopeError::Malformed)?;
        let rows = self.query(
            "SELECT instance_id, kind, parent_instance, label \
             FROM scope_instances WHERE instance_id = ?",
            &[Value::Text(id.as_str().to_string())],
        )?;
        rows.first().map(instance_from_row).transpose()
    }

    /// Direct children of one scope instance (indexed on
    /// `parent_instance`), ordered by instance id (deterministic).
    pub fn list_scope_children(
        &self,
        parent_instance: &str,
    ) -> Result<Vec<ScopeInstance>, StoreError> {
        let id = EntityId::parse(parent_instance).map_err(ScopeError::Malformed)?;
        let rows = self.query(
            "SELECT instance_id, kind, parent_instance, label \
             FROM scope_instances WHERE parent_instance = ? ORDER BY instance_id",
            &[Value::Text(id.as_str().to_string())],
        )?;
        rows.iter().map(instance_from_row).collect()
    }

    /// "Everything in scope X" (§3.3): X itself plus every descendant via
    /// the instance parent refs (bounded app-side walk over the indexed
    /// child list — see the module docs for the mechanics ruling). The
    /// result is ordered by instance id (deterministic). An unknown root
    /// yields an empty list (queries tolerate missing roots).
    pub fn list_scope_and_descendants(
        &self,
        scope: &str,
    ) -> Result<Vec<ScopeInstance>, StoreError> {
        let root = EntityId::parse(scope).map_err(ScopeError::Malformed)?;
        let mut out: Vec<ScopeInstance> = Vec::new();
        // X itself first (queries tolerate missing roots: absent → empty).
        if let Some(root_instance) = self.get_scope_instance(root.as_str())? {
            out.push(root_instance);
        }
        let mut seen = BTreeSet::from([root.as_str().to_string()]);
        let mut queue = VecDeque::from([root.as_str().to_string()]);
        while let Some(current) = queue.pop_front() {
            for child in self.list_scope_children(&current)? {
                // `insert` doubles as the visited check — defence against
                // corrupt parent cycles (terminates on any data).
                if !seen.insert(child.id.as_str().to_string()) {
                    continue;
                }
                queue.push_back(child.id.as_str().to_string());
                out.push(child);
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }

    /// Every instance of one declared kind (indexed on `kind`), ordered by
    /// instance id (deterministic).
    pub fn list_scope_by_kind(&self, kind: &str) -> Result<Vec<ScopeInstance>, StoreError> {
        let rows = self.query(
            "SELECT instance_id, kind, parent_instance, label \
             FROM scope_instances WHERE kind = ? ORDER BY instance_id",
            &[Value::Text(kind.to_string())],
        )?;
        rows.iter().map(instance_from_row).collect()
    }
}
