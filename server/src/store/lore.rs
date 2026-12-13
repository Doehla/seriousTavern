//! Two-tier lore (§3.1): static and evolving lore records stored as
//! additive tables in the campaign store, with indexed queries and a
//! store-level static-immutability guard. Task 0006-T4.
//!
//! # Model (§3.1)
//!
//! * **Lore kinds** are declared data (insert-only, named duplicate
//!   refusal): kind name PK + label. Lore records reference a declared
//!   kind; an undeclared kind is a named error. Kinds such as
//!   `entry`/`item`/`topic` are registered per baseline — the baseline
//!   content wiring itself lands with T8/T9, this module is the store
//!   surface only.
//! * **Lore records** carry `lore.*` ids (§1.2), a kind ref, a tier
//!   marker (`static` | `evolving`), a scope anchor (§3.3 — must
//!   reference an existing scope instance), a visibility tag (§1.6),
//!   body/payload (JSON text), and a label.
//! * **Visibility** mirrors the chronicle representation exactly: the
//!   shared [`Visibility`] tag stored as bare lowercase TEXT
//!   (`as_text`/`parse`), never a second encoding. Secret lore is
//!   present + GM-tagged, never absent (§1.1/§1.6).
//! * **Static immutability**: static-tier rows are immutable after
//!   materialization — the update path refuses them with a named error;
//!   evolving rows update freely. Creating static rows is allowed (the
//!   baseline materialization that produces them is T9). This guard is
//!   the store-level enforcement point for §3.1; the §1.1
//!   request → validate → apply proposal machinery does not exist yet,
//!   so static edits cannot flow through it.
//!
//! Writes ride [`Store::apply_write`] (update = delete+insert, OQ-5);
//! reads go through [`Store::query`]. The tables converge on
//! create/open via [`Store::ensure_lore_tables`] — the additive
//! convergence pattern, no schema-version bump (OQ-2 ruling B).

use crate::ids::{EntityId, IdError, is_word_segment};
use crate::visibility::Visibility;
use doltlite::{Row, Value};
use std::fmt;

use super::db::Store;
use super::errors::StoreError;
use super::writes::{StoreWrite, WriteOp, text_at};

// --- DDL (additive only; existing tables untouched) -------------------------

/// Lore tables + access-path indexes (task 0006-T4). Idempotent
/// (`IF NOT EXISTS`), re-run on every create/open by
/// [`Store::ensure_lore_tables`] (OQ-2 ruling B pattern).
pub(super) const LORE_TABLE_DDL: &str = "
CREATE TABLE IF NOT EXISTS lore_kinds (
    kind TEXT PRIMARY KEY,
    label TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS lore_records (
    lore_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    tier TEXT NOT NULL,
    scope_anchor TEXT NOT NULL,
    visibility TEXT NOT NULL,
    body TEXT NOT NULL,
    label TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS lore_records_tier ON lore_records (tier);
CREATE INDEX IF NOT EXISTS lore_records_scope ON lore_records (scope_anchor);
";

// --- errors (hand-rolled; minimal-deps house rule) ---------------------------

/// Why a lore declaration/query/update was refused — named reasons with
/// deterministic Display (scope/errors convention).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum LoreError {
    /// §1.2 grammar failure on a lore id (carries the named underlying
    /// reason).
    Malformed(IdError),
    /// A lore id parsed but its domain segment is not `lore` (identity
    /// check — NOT registry membership; every builtin domain would pass
    /// `DomainRegistry::validate`).
    BadDomain { raw: String, domain: String },
    /// A lore kind name violates the §1.2 word-segment grammar
    /// (`^[a-z][a-z0-9_]*$` — underscores allowed, unlike id slugs).
    BadKindName { raw: String },
    /// A lore kind was declared twice (insert-only declarations).
    DuplicateKind { kind: String },
    /// A lore record references a kind that was never declared.
    UndeclaredKind { lore_id: String, kind: String },
    /// Tier text is neither `static` nor `evolving` (§3.1).
    BadTier { raw: String },
    /// A record's scope anchor does not reference an existing scope
    /// instance (§3.3).
    UnknownScopeAnchor { lore_id: String, scope: String },
    /// A lore record id was assigned twice; `lore.*` ids are unique per
    /// campaign store (chronicle-append precedent).
    DuplicateRecord { lore_id: String },
    /// An update targets a lore record that does not exist.
    UnknownRecord { lore_id: String },
    /// Static-immutability guard (§3.1): a static-tier row was mutated.
    StaticImmutable { lore_id: String },
}

impl fmt::Display for LoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed(e) => write!(f, "malformed lore id: {e}"),
            Self::BadDomain { raw, domain } => {
                write!(f, "lore id `{raw}`: domain `{domain}` is not `lore`")
            }
            Self::BadKindName { raw } => write!(
                f,
                "invalid lore kind name `{raw}`: expected `^[a-z][a-z0-9_]*$`"
            ),
            Self::DuplicateKind { kind } => {
                write!(f, "lore kind `{kind}` already declared")
            }
            Self::UndeclaredKind { lore_id, kind } => {
                write!(f, "lore `{lore_id}`: kind `{kind}` is not declared")
            }
            Self::BadTier { raw } => write!(
                f,
                "unknown lore tier `{raw}`: expected `static` or `evolving`"
            ),
            Self::UnknownScopeAnchor { lore_id, scope } => {
                write!(f, "lore `{lore_id}`: unknown scope anchor `{scope}`")
            }
            Self::DuplicateRecord { lore_id } => {
                write!(f, "lore record `{lore_id}` already exists")
            }
            Self::UnknownRecord { lore_id } => {
                write!(f, "lore record `{lore_id}` does not exist")
            }
            Self::StaticImmutable { lore_id } => write!(
                f,
                "lore record `{lore_id}` is static-tier: immutable after materialization"
            ),
        }
    }
}

impl std::error::Error for LoreError {}

// --- record types ------------------------------------------------------------

/// Runtime tier marker (§3.1): static = the universe's fixed points
/// (immutable after materialization), evolving = what play changes.
/// Mirrors the [`Visibility`] representation pattern: bare lowercase
/// TEXT in storage, typed here, parse/serialize helpers.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum LoreTier {
    /// Fixed-point tier — immutable after materialization (§3.1).
    Static,
    /// Campaign-mutable tier — edits flow through play (§3.1).
    Evolving,
}

impl LoreTier {
    /// Parse the stored TEXT form (`static`/`evolving`); `None` for
    /// unknown strings (callers own strictness — cf. [`Visibility`]).
    pub fn parse(raw: &str) -> Option<LoreTier> {
        match raw {
            "static" => Some(LoreTier::Static),
            "evolving" => Some(LoreTier::Evolving),
            _ => None,
        }
    }

    /// The stored TEXT form (bare lowercase).
    pub fn as_text(self) -> &'static str {
        match self {
            LoreTier::Static => "static",
            LoreTier::Evolving => "evolving",
        }
    }
}

/// One lore record (§3.1): a `lore.*` entity id (PK), its declared kind,
/// tier marker, scope anchor, visibility tag, body/payload (JSON), label.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct LoreRecord {
    /// The record's `lore.*` id (§1.2 validated newtype).
    pub id: EntityId,
    /// The declared lore kind this record belongs to.
    pub kind: String,
    /// Tier marker (§3.1); static rows are immutable (update guard).
    pub tier: LoreTier,
    /// Scope anchor (§3.3): the id of an existing scope instance the lore
    /// is anchored to.
    pub scope_anchor: EntityId,
    /// Visibility tag (§1.6) — secret lore is present + GM-tagged.
    pub visibility: Visibility,
    /// Body/payload as JSON (parsed form; stored as JSON text).
    pub body: serde_json::Value,
    /// Human-readable label (free text).
    pub label: String,
}

// --- row helpers -------------------------------------------------------------

/// One declared lore kind (§3.1): kind name (PK) + human-readable label.
/// Mirrors the scope-kind declaration shape minus the parent hierarchy
/// (lore kinds are flat; §3.1 registers them per baseline).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct LoreKindDecl {
    /// Kind name — a §1.2 word segment (`^[a-z][a-z0-9_]*$`; underscores
    /// allowed here, unlike id slugs).
    pub kind: String,
    /// Human-readable label (declared data, free text).
    pub label: String,
}

/// Rows written through the validation paths below always carry parseable
/// ids/JSON; an unparseable row means corrupt data — refuse loudly
/// (scope row-helper precedent).
fn parse_id(raw: &str, column: &str) -> Result<EntityId, StoreError> {
    EntityId::parse(raw).map_err(|e| {
        StoreError::Sql(format!(
            "lore row carries an unparseable {column} `{raw}`: {e}"
        ))
    })
}

fn record_from_row(row: &Row) -> Result<LoreRecord, StoreError> {
    let id_text = text_at(row, 0)?;
    let id = parse_id(&id_text, "lore id")?;
    let anchor = parse_id(&text_at(row, 3)?, "scope anchor")?;
    let tier_text = text_at(row, 2)?;
    let tier = LoreTier::parse(&tier_text).ok_or_else(|| {
        StoreError::Sql(format!("lore row carries an unknown tier `{tier_text}`"))
    })?;
    let vis_text = text_at(row, 4)?;
    let visibility = Visibility::parse(&vis_text).ok_or_else(|| {
        StoreError::Sql(format!(
            "lore row carries an unknown visibility `{vis_text}`"
        ))
    })?;
    let body_text = text_at(row, 5)?;
    let body: serde_json::Value = serde_json::from_str(&body_text)
        .map_err(|e| StoreError::Sql(format!("lore row carries invalid body JSON: {e}")))?;
    Ok(LoreRecord {
        id,
        kind: text_at(row, 1)?,
        tier,
        scope_anchor: anchor,
        visibility,
        body,
        label: text_at(row, 6)?,
    })
}

/// Insert effect for one lore record. The body travels as JSON TEXT
/// (OQ-5 scalar rows only — nested JSON is serialized into a string
/// column, never a nested row value).
fn record_insert(record: &LoreRecord) -> StoreWrite {
    StoreWrite {
        table: "lore_records".to_string(),
        op: WriteOp::Insert,
        row: serde_json::json!({
            "lore_id": record.id.as_str(),
            "kind": record.kind,
            "tier": record.tier.as_text(),
            "scope_anchor": record.scope_anchor.as_str(),
            "visibility": record.visibility.as_text(),
            "body": record.body.to_string(),
            "label": record.label,
        }),
    }
}

/// Delete effect by primary key (OQ-5: update = delete+insert;
/// `WriteOp::Delete` matches every provided column, and `lore_id` is the
/// PK — a one-column delete targets exactly one row and sidesteps any
/// stored-JSON byte-shape mismatch on the body column).
fn record_delete(lore_id: &str) -> StoreWrite {
    StoreWrite {
        table: "lore_records".to_string(),
        op: WriteOp::Delete,
        row: serde_json::json!({ "lore_id": lore_id }),
    }
}

// --- Store surface ------------------------------------------------------------

impl Store {
    /// Idempotent convergence step (OQ-2 ruling B pattern, cf.
    /// [`Store::ensure_scope_tables`]): ensure the lore tables exist, so
    /// stores created before task 0006-T4 converge on open without a
    /// migration framework. Additive DDL only — existing tables untouched.
    pub(super) fn ensure_lore_tables(&self) -> Result<(), StoreError> {
        self.conn
            .execute_batch(LORE_TABLE_DDL)
            .map_err(|e| StoreError::Sql(e.message))
    }

    /// Declared-lore-kind existence (internal; record guard).
    fn lore_kind_exists(&self, kind: &str) -> Result<bool, StoreError> {
        let rows = self.query(
            "SELECT kind FROM lore_kinds WHERE kind = ?",
            &[Value::Text(kind.to_string())],
        )?;
        Ok(!rows.is_empty())
    }

    /// Declared lore kind by name.
    pub fn get_lore_kind(&self, kind: &str) -> Result<Option<LoreKindDecl>, StoreError> {
        let rows = self.query(
            "SELECT kind, label FROM lore_kinds WHERE kind = ?",
            &[Value::Text(kind.to_string())],
        )?;
        rows.first()
            .map(|row| {
                Ok(LoreKindDecl {
                    kind: text_at(row, 0)?,
                    label: text_at(row, 1)?,
                })
            })
            .transpose()
    }

    /// Declare one lore kind (§3.1 declared data; insert-only). Validation
    /// order (deterministic): duplicate → kind-name grammar. Kinds such as
    /// `entry`/`item`/`topic` are registered per baseline; the baseline
    /// content wiring lands with T8/T9 — this is the store surface only.
    pub fn declare_lore_kind(&self, kind: &str, label: &str) -> Result<(), StoreError> {
        if self.lore_kind_exists(kind)? {
            return Err(LoreError::DuplicateKind {
                kind: kind.to_string(),
            }
            .into());
        }
        if !is_word_segment(kind) {
            return Err(LoreError::BadKindName {
                raw: kind.to_string(),
            }
            .into());
        }
        self.apply_write(&StoreWrite {
            table: "lore_kinds".to_string(),
            op: WriteOp::Insert,
            row: serde_json::json!({ "kind": kind, "label": label }),
        })
    }

    /// Lore-record existence (internal guard; create duplicate check).
    fn lore_record_exists(&self, lore_id: &str) -> Result<bool, StoreError> {
        let rows = self.query(
            "SELECT lore_id FROM lore_records WHERE lore_id = ?",
            &[Value::Text(lore_id.to_string())],
        )?;
        Ok(!rows.is_empty())
    }

    /// Scope-instance existence (internal guard; the anchor check — the
    /// scope layer is the source of truth, §3.3).
    fn scope_instance_exists(&self, instance_id: &str) -> Result<bool, StoreError> {
        let rows = self.query(
            "SELECT instance_id FROM scope_instances WHERE instance_id = ?",
            &[Value::Text(instance_id.to_string())],
        )?;
        Ok(!rows.is_empty())
    }

    /// Create one lore record (§3.1). Validation order (deterministic,
    /// scope-instance precedent): id grammar → `lore` domain identity →
    /// duplicate → tier grammar → kind declared → scope-anchor existence.
    /// Creating static-tier rows is allowed — the immutability guard bites
    /// on UPDATE only (the baseline materialization producing them is T9).
    ///
    /// Type asymmetry (review NIT-1, intentional): `tier` arrives as `&str`
    /// so baseline data strings get a named [`LoreError::BadTier`] refusal,
    /// while `visibility` is the typed enum shared with the chronicle.
    #[allow(clippy::too_many_arguments)]
    pub fn create_lore_record(
        &self,
        lore_id: &str,
        kind: &str,
        tier: &str,
        scope_anchor: &str,
        visibility: Visibility,
        body: &serde_json::Value,
        label: &str,
    ) -> Result<(), StoreError> {
        // §1.2 grammar + §3.1 domain identity: parse as an EntityId, then
        // require the domain to BE `lore` (identity check, NOT registry
        // membership — T3 review defect; every builtin domain passes
        // `DomainRegistry::validate`).
        let id = EntityId::parse(lore_id).map_err(LoreError::Malformed)?;
        if id.domain() != "lore" {
            return Err(LoreError::BadDomain {
                raw: lore_id.to_string(),
                domain: id.domain().to_string(),
            }
            .into());
        }
        if self.lore_record_exists(lore_id)? {
            return Err(LoreError::DuplicateRecord {
                lore_id: lore_id.to_string(),
            }
            .into());
        }
        let tier_parsed = LoreTier::parse(tier).ok_or_else(|| LoreError::BadTier {
            raw: tier.to_string(),
        })?;
        if !self.lore_kind_exists(kind)? {
            return Err(LoreError::UndeclaredKind {
                lore_id: lore_id.to_string(),
                kind: kind.to_string(),
            }
            .into());
        }
        // Anchor refs are existence-checked, not grammar-checked: a
        // malformed anchor simply cannot match a stored scope instance id
        // (all stored ids parsed at declaration) → UnknownScopeAnchor.
        if !self.scope_instance_exists(scope_anchor)? {
            return Err(LoreError::UnknownScopeAnchor {
                lore_id: lore_id.to_string(),
                scope: scope_anchor.to_string(),
            }
            .into());
        }
        let anchor = EntityId::parse(scope_anchor).map_err(|e| {
            StoreError::Sql(format!(
                "scope anchor `{scope_anchor}` vanished from the grammar: {e}"
            ))
        })?;
        self.apply_write(&record_insert(&LoreRecord {
            id,
            kind: kind.to_string(),
            tier: tier_parsed,
            scope_anchor: anchor,
            visibility,
            body: body.clone(),
            label: label.to_string(),
        }))
    }

    /// Update one lore record in place (OQ-5: delete-by-PK + insert).
    /// The **static-immutability guard** (§3.1): a static-tier row is
    /// refused with [`LoreError::StaticImmutable`] — the store-level
    /// enforcement point for "changed only by deliberate GM-directed
    /// edits … never by ordinary play" (§3.1); the §1.1 proposal
    /// machinery it would eventually ride does not exist yet. Evolving
    /// rows update freely, including a tier change TO `static` (which
    /// freezes them). The guard precedes new-field validation: a static
    /// row refuses ANY mutation, whatever the payload's validity.
    /// Validation order for evolving rows: id grammar → `lore` domain →
    /// existence → tier → kind declared → scope-anchor existence.
    #[allow(clippy::too_many_arguments)]
    pub fn update_lore_record(
        &self,
        lore_id: &str,
        kind: &str,
        tier: &str,
        scope_anchor: &str,
        visibility: Visibility,
        body: &serde_json::Value,
        label: &str,
    ) -> Result<(), StoreError> {
        let id = EntityId::parse(lore_id).map_err(LoreError::Malformed)?;
        if id.domain() != "lore" {
            return Err(LoreError::BadDomain {
                raw: lore_id.to_string(),
                domain: id.domain().to_string(),
            }
            .into());
        }
        let existing = self
            .get_lore_record(lore_id)?
            .ok_or_else(|| LoreError::UnknownRecord {
                lore_id: lore_id.to_string(),
            })?;
        if existing.tier == LoreTier::Static {
            return Err(LoreError::StaticImmutable {
                lore_id: lore_id.to_string(),
            }
            .into());
        }
        let tier_parsed = LoreTier::parse(tier).ok_or_else(|| LoreError::BadTier {
            raw: tier.to_string(),
        })?;
        if !self.lore_kind_exists(kind)? {
            return Err(LoreError::UndeclaredKind {
                lore_id: lore_id.to_string(),
                kind: kind.to_string(),
            }
            .into());
        }
        if !self.scope_instance_exists(scope_anchor)? {
            return Err(LoreError::UnknownScopeAnchor {
                lore_id: lore_id.to_string(),
                scope: scope_anchor.to_string(),
            }
            .into());
        }
        let anchor = EntityId::parse(scope_anchor).map_err(|e| {
            StoreError::Sql(format!(
                "scope anchor `{scope_anchor}` vanished from the grammar: {e}"
            ))
        })?;
        // Delete + insert, both pre-validated: the delete matches exactly
        // one row (PK) and the insert reuses it, so no ordering hazard
        // remains between the two effects.
        self.apply_write(&record_delete(id.as_str()))?;
        self.apply_write(&record_insert(&LoreRecord {
            id,
            kind: kind.to_string(),
            tier: tier_parsed,
            scope_anchor: anchor,
            visibility,
            body: body.clone(),
            label: label.to_string(),
        }))
    }

    /// Get one lore record by id. A malformed id is a named refusal
    /// (queries are strict on grammar, tolerant on existence — absent
    /// yields `Ok(None)`).
    pub fn get_lore_record(&self, lore_id: &str) -> Result<Option<LoreRecord>, StoreError> {
        let id = EntityId::parse(lore_id).map_err(LoreError::Malformed)?;
        let rows = self.query(
            "SELECT lore_id, kind, tier, scope_anchor, visibility, body, label \
             FROM lore_records WHERE lore_id = ?",
            &[Value::Text(id.as_str().to_string())],
        )?;
        rows.first().map(record_from_row).transpose()
    }

    /// Lore records anchored at one scope instance (§3.3 exact anchor;
    /// indexed on `scope_anchor`), ordered by lore id (deterministic).
    /// An unknown anchor yields an empty list (queries tolerate missing
    /// roots — scope read-pattern precedent).
    pub fn list_lore_by_scope(&self, scope_anchor: &str) -> Result<Vec<LoreRecord>, StoreError> {
        let rows = self.query(
            "SELECT lore_id, kind, tier, scope_anchor, visibility, body, label \
             FROM lore_records WHERE scope_anchor = ? ORDER BY lore_id",
            &[Value::Text(scope_anchor.to_string())],
        )?;
        rows.iter().map(record_from_row).collect()
    }

    /// Lore records of one tier (§3.1; indexed on `tier`), ordered by lore
    /// id (deterministic).
    pub fn list_lore_by_tier(&self, tier: LoreTier) -> Result<Vec<LoreRecord>, StoreError> {
        let rows = self.query(
            "SELECT lore_id, kind, tier, scope_anchor, visibility, body, label \
             FROM lore_records WHERE tier = ? ORDER BY lore_id",
            &[Value::Text(tier.as_text().to_string())],
        )?;
        rows.iter().map(record_from_row).collect()
    }

    /// Lore records carrying exactly one visibility tag (§1.6), ordered by
    /// lore id (deterministic). Secret-lore query: GM-tagged records are
    /// PRESENT and retrieved by their tag — never absent, never a parallel
    /// secret copy; player-facing records coexist alongside.
    pub fn list_lore_by_visibility(
        &self,
        visibility: Visibility,
    ) -> Result<Vec<LoreRecord>, StoreError> {
        let rows = self.query(
            "SELECT lore_id, kind, tier, scope_anchor, visibility, body, label \
             FROM lore_records WHERE visibility = ? ORDER BY lore_id",
            &[Value::Text(visibility.as_text().to_string())],
        )?;
        rows.iter().map(record_from_row).collect()
    }
}
