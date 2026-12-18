//! Rule record types (§3.2): [`RuleKind`], [`Provenance`], [`RuleModule`],
//! [`RuleEntry`], and the strict row-parsing helpers (corrupt rows refuse
//! loudly — scope/lore row-helper precedent).

use crate::shared::ids::EntityId;

// --- enums (bare lowercase TEXT in storage; parse/as_str helpers) ------------

/// Rule entry kind (§3.2): the three registered kinds under the `rule`
/// domain. Mirrors the [`crate::ids`] grammar-only kind rule: the kind
/// segment of an entry id IS the entry's kind (derived, never positional).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum RuleKind {
    /// `rule.check.*` — dice rolls, skill checks, opposed rolls.
    Check,
    /// `rule.tracker.*` — tracked stats that feed checks.
    Tracker,
    /// `rule.procedure.*` — ordered resolution steps for conflicts.
    Procedure,
}

impl RuleKind {
    /// Parse the stored TEXT form (`check`/`tracker`/`procedure`); `None`
    /// for unknown strings (callers own strictness — LoreTier pattern).
    pub fn parse(raw: &str) -> Option<RuleKind> {
        match raw {
            "check" => Some(RuleKind::Check),
            "tracker" => Some(RuleKind::Tracker),
            "procedure" => Some(RuleKind::Procedure),
            _ => None,
        }
    }

    /// The stored TEXT form (bare lowercase).
    pub fn as_str(self) -> &'static str {
        match self {
            RuleKind::Check => "check",
            RuleKind::Tracker => "tracker",
            RuleKind::Procedure => "procedure",
        }
    }
}

/// Content provenance (§3.2/§1.3): baseline material vs campaign-authored
/// extension — the two remain distinguishable. Baseline materialization
/// itself lands with T8/T9; this module stores and validates the marker.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Provenance {
    /// Shipped with the baseline (materialized by the campaign baseline).
    Baseline,
    /// Campaign-authored extension (§3.2: same grammar, campaign origin).
    Campaign,
}

impl Provenance {
    /// Parse the stored TEXT form (`baseline`/`campaign`); `None` for
    /// unknown strings.
    pub fn parse(raw: &str) -> Option<Provenance> {
        match raw {
            "baseline" => Some(Provenance::Baseline),
            "campaign" => Some(Provenance::Campaign),
            _ => None,
        }
    }

    /// The stored TEXT form (bare lowercase).
    pub fn as_str(self) -> &'static str {
        match self {
            Provenance::Baseline => "baseline",
            Provenance::Campaign => "campaign",
        }
    }
}

// --- record types -------------------------------------------------------------

/// One rule module (§3.2): a `rule.module.<slug>` id (PK), human-readable
/// label, JSON body (module data), provenance, creation stamp.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RuleModule {
    /// The module's `rule.module.*` id (§1.2 validated newtype).
    pub module_id: EntityId,
    /// Human-readable label (declared data, free text).
    pub label: String,
    /// Module body as JSON (parsed form; stored as JSON text).
    pub body: serde_json::Value,
    /// Baseline vs campaign origin (§3.2).
    pub provenance: Provenance,
    /// Creation stamp (epoch milliseconds as TEXT; opaque bookkeeping).
    pub created_at: String,
}

/// One rule entry (§3.2): a `rule.check.*`/`rule.tracker.*`/
/// `rule.procedure.*` id (PK), its module reference (the membership
/// field — never positional), derived kind, stable-id refs (the
/// dangling-policy subject), JSON body, provenance, creation stamp.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RuleEntry {
    /// The entry's `rule.<kind>.*` id (§1.2 validated newtype).
    pub entry_id: EntityId,
    /// The module this entry belongs to (§3.2 membership referencing
    /// field — data, never positional order).
    pub module_id: EntityId,
    /// The entry kind, derived from the id's kind segment at insert.
    pub kind: RuleKind,
    /// Stable `rule.*` ids this entry references (§3.2); subject of the
    /// two-pass dangling-ID policy.
    pub refs: Vec<EntityId>,
    /// Entry body as JSON (parsed form; stored as JSON text).
    pub body: serde_json::Value,
    /// Baseline vs campaign origin (§3.2).
    pub provenance: Provenance,
    /// Creation stamp (epoch milliseconds as TEXT; opaque bookkeeping).
    pub created_at: String,
}
