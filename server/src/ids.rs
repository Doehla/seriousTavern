//! Stable namespaced entity IDs: grammar, registration, uniqueness, and
//! dangling-reference resolution (docs/game_system.md §1.2, §1.8).
//!
//! Library-first module: pure in-memory logic, no I/O, no new dependencies.
//! Validation is a parse-vs-validate split — [`EntityId::parse`] checks the
//! grammar only (registration-independent), [`DomainRegistry::validate`]
//! layers the registration check on a parsed id.

use std::collections::BTreeSet;
use std::fmt;

// --- identity -------------------------------------------------------------

/// Validated `<domain>.<kind>.<slug>` id (§1.2); canonical string newtype.
///
/// Ids are immutable once assigned and stable across campaign
/// materialization (§1.2). Ordering is lexicographic over the raw string,
/// which gives deterministic sorting in reports and error payloads.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EntityId(String);

impl EntityId {
    /// Parse + grammar-validate only; registration-independent (chronicle
    /// and refs may parse ids without a registry; §1.2 validation rules).
    pub fn parse(raw: &str) -> Result<Self, IdError> {
        let segments: Vec<&str> = raw.split('.').collect();
        if segments.len() != 3 {
            return Err(IdError::malformed(raw, MalformedReason::WrongSegmentCount));
        }
        if segments.iter().any(|segment| segment.is_empty()) {
            return Err(IdError::malformed(raw, MalformedReason::EmptySegment));
        }
        if !is_word_segment(segments[0]) {
            return Err(IdError::malformed(raw, MalformedReason::BadDomainSegment));
        }
        if !is_word_segment(segments[1]) {
            return Err(IdError::malformed(raw, MalformedReason::BadKindSegment));
        }
        if !is_slug_segment(segments[2]) {
            return Err(IdError::malformed(raw, MalformedReason::BadSlugSegment));
        }
        Ok(Self(raw.to_string()))
    }

    /// The canonical string form of the id.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The domain segment (re-splits the stored string).
    pub fn domain(&self) -> &str {
        self.segment(0)
    }

    /// The kind segment (re-splits the stored string).
    pub fn kind(&self) -> &str {
        self.segment(1)
    }

    /// The slug segment (re-splits the stored string).
    pub fn slug(&self) -> &str {
        self.segment(2)
    }

    /// Re-splits the stored string; parse guarantees three non-empty
    /// segments, so the index is always in range.
    fn segment(&self, index: usize) -> &str {
        self.0.split('.').nth(index).unwrap_or_default()
    }
}

impl fmt::Display for EntityId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Mirrors `^[a-z][a-z0-9_]*$` — the domain/kind segment grammar (§1.2).
/// ASCII-only char classes ⇒ uppercase, unicode, whitespace fail by
/// construction; underscore is legal here but not in slugs.
fn is_word_segment(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) if first.is_ascii_lowercase() => {
            chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        }
        _ => false,
    }
}

/// Mirrors `^[a-z][a-z0-9]*(-[a-z0-9]+)*$` — the kebab-case slug grammar
/// (§1.2). Hyphen-split with no empty parts (kills leading/trailing/
/// consecutive hyphens); the first part is a word segment minus underscore,
/// later parts are `[a-z0-9]+` and may start with a digit.
pub(crate) fn is_slug_segment(s: &str) -> bool {
    let mut parts = s.split('-');
    let Some(first) = parts.next() else {
        return false;
    };
    if !is_word_segment(first) || first.contains('_') {
        return false;
    }
    parts.all(|part| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    })
}

// --- errors (hand-rolled; minimal-deps house rule, docs/code_rust.md) -----

/// Why a raw id string failed grammar validation (§1.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MalformedReason {
    WrongSegmentCount,
    EmptySegment,
    BadDomainSegment,
    BadKindSegment,
    BadSlugSegment,
}

impl fmt::Display for MalformedReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::WrongSegmentCount => "expected exactly 3 dot-separated segments",
            Self::EmptySegment => "segment is empty",
            Self::BadDomainSegment => "invalid domain segment",
            Self::BadKindSegment => "invalid kind segment",
            Self::BadSlugSegment => "invalid slug segment",
        };
        f.write_str(message)
    }
}

impl std::error::Error for MalformedReason {}

/// Every way an id can be rejected or fail to resolve. Structured variants
/// let callers (and tests) assert on `reason`/named ids without string
/// matching; Display messages are deterministic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdError {
    /// Grammar failure; `raw` is the rejected string, verbatim.
    Malformed {
        raw: String,
        reason: MalformedReason,
    },
    /// The id's domain segment is not registered (§1.2 domains).
    UnregisteredDomain { domain: String },
    /// An id was assigned twice; the triple is unique per campaign store.
    DuplicateId { id: EntityId },
    /// Apply-time: refs that do not resolve against live ids, sorted and
    /// deduped (§1.2 dangling-ID policy; retired ids reject here too).
    UnresolvedRefs { missing: Vec<EntityId> },
}

impl IdError {
    fn malformed(raw: &str, reason: MalformedReason) -> Self {
        Self::Malformed {
            raw: raw.to_string(),
            reason,
        }
    }
}

impl fmt::Display for IdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed { raw, reason } => write!(f, "invalid id {raw:?}: {reason}"),
            Self::UnregisteredDomain { domain } => write!(f, "unregistered domain {domain:?}"),
            Self::DuplicateId { id } => write!(f, "duplicate id {id}"),
            Self::UnresolvedRefs { missing } => {
                let names: Vec<String> = missing.iter().map(ToString::to_string).collect();
                write!(f, "unresolved references: {}", names.join(", "))
            }
        }
    }
}

impl std::error::Error for IdError {}

// --- registration ----------------------------------------------------------

/// The 16 registered §1.2 domains (built-in baseline set).
pub const BUILTIN_DOMAINS: [&str; 16] = [
    "char", "org", "item", "lore", "loc", "scope", "rule", "event", "arc", "thread", "belief",
    "rep", "chapter", "prompt", "profile", "save",
];

/// Registered domain set; immutable — extension returns a new registry.
///
/// Kinds are grammar-only (open): the spec applies one regex to domain and
/// kind, but only domain has an enumerated registered set with "extensible
/// by registration" language (§1.2). Registering kinds would demand a
/// second registration lifecycle and couple every subsystem's kinds to this
/// module; adding kind registration later is purely additive (the registry
/// would gain a set), no rework.
///
/// "Existing domains are never repurposed" (§1.2) is a content rule, not
/// enforceable here — `register` is idempotent for already-known domains.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DomainRegistry(BTreeSet<String>);

impl DomainRegistry {
    /// Registry pre-loaded with the 16 §1.2 built-in domains.
    pub fn with_builtins() -> Self {
        Self(BUILTIN_DOMAINS.iter().map(|d| (*d).to_string()).collect())
    }

    /// Empty registry — intended for tests.
    pub fn empty() -> Self {
        Self(BTreeSet::new())
    }

    /// Grammar-checked extension; returns a new registry (immutable).
    /// Re-registering a known domain is a no-op (idempotent).
    pub fn register(&self, domain: &str) -> Result<Self, IdError> {
        if !is_word_segment(domain) {
            return Err(IdError::malformed(
                domain,
                MalformedReason::BadDomainSegment,
            ));
        }
        let mut next = self.clone();
        next.0.insert(domain.to_string());
        Ok(next)
    }

    /// Whether the domain is registered.
    pub fn contains(&self, domain: &str) -> bool {
        self.0.contains(domain)
    }

    /// Registration check of a parsed id's domain segment. Grammar is
    /// guaranteed by construction (ids only exist via `EntityId::parse`),
    /// so composing parse + validate covers grammar + registration (§1.2:
    /// "validation runs at authoring/creation time and again at apply time").
    pub fn validate(&self, id: &EntityId) -> Result<(), IdError> {
        let domain = id.domain();
        if self.contains(domain) {
            Ok(())
        } else {
            Err(IdError::UnregisteredDomain {
                domain: domain.to_string(),
            })
        }
    }
}

// --- uniqueness -------------------------------------------------------------

/// Set of assigned ids; immutable, insert is clone-on-write (Phase-1
/// volumes — O(n) per insert is fine at baseline entity-set sizes).
/// BTreeSet gives deterministic iteration for reports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdIndex(BTreeSet<EntityId>);

impl IdIndex {
    /// Clone-on-write insert; `Err(IdError::DuplicateId)` on collision —
    /// pure, no mutation at call sites (§1.2: the triple is unique per
    /// campaign store).
    pub fn insert(&self, id: &EntityId) -> Result<Self, IdError> {
        if self.0.contains(id) {
            return Err(IdError::DuplicateId { id: id.clone() });
        }
        let mut next = self.clone();
        next.0.insert(id.clone());
        Ok(next)
    }

    /// Whether the id is in the set.
    pub fn contains(&self, id: &EntityId) -> bool {
        self.0.contains(id)
    }

    /// Number of assigned ids.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the set is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Pure batch build; first duplicate (input order) aborts.
pub fn index_ids<'a>(ids: impl IntoIterator<Item = &'a EntityId>) -> Result<IdIndex, IdError> {
    let mut index = IdIndex::default();
    for id in ids {
        index = index.insert(id)?;
    }
    Ok(index)
}

// --- tombstone classification & two-pass resolve ---------------------------

/// Anything carrying a stable §1.2 id (T6 campaign entities implement this).
pub trait Identifiable {
    /// The entity's stable id.
    fn id(&self) -> &EntityId;
}

/// Outcome of classifying one reference against the live/tombstoned sets.
/// Declaration order defines sort order for reports (determinism).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RefStatus {
    Resolved,
    Retired,
    Missing,
}

impl fmt::Display for RefStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Resolved => "resolved",
            Self::Retired => "retired",
            Self::Missing => "missing",
        };
        f.write_str(label)
    }
}

/// Pure classification of one reference against live/tombstoned id sets.
/// Total/exhaustive: tombstoned ⇒ Retired (tombstone wins over live —
/// retired ids are never reused per §1.8, so overlap is a data bug, not a
/// silent drop); else live ⇒ Resolved; neither ⇒ Missing.
pub fn classify_ref(id: &EntityId, live: &IdIndex, tombstoned: &IdIndex) -> RefStatus {
    if tombstoned.contains(id) {
        RefStatus::Retired
    } else if live.contains(id) {
        RefStatus::Resolved
    } else {
        RefStatus::Missing
    }
}

/// Load-time report entry (never fatal): one per unresolved id.
/// `status` is Retired or Missing only (§1.2/§1.8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DanglingEntry {
    /// The unresolved referenced id.
    pub id: EntityId,
    /// Whether the id is retired (tombstoned) or missing.
    pub status: RefStatus,
}

/// Pass-2 result: unique unresolved ids, sorted by `(status, id)` for
/// determinism (BTreeSet ordering downstream; repeated runs are byte-equal).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DanglingReport {
    /// Unresolved entries, sorted by `(status, id)`.
    pub entries: Vec<DanglingEntry>,
}

impl DanglingReport {
    /// Whether the report has no unresolved ids.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Deterministic multi-line GM-facing text (ids named, one per line:
    /// `- <id>: <status>`). Empty reports render as the empty string.
    pub fn render(&self) -> String {
        let mut out = String::new();
        for entry in &self.entries {
            out.push_str(&format!("- {}: {}\n", entry.id, entry.status));
        }
        out
    }
}

/// Pass 2: resolve references against pass-1 outputs (load/rebuild time;
/// §1.2 two-pass resolve). Never panics on empty input. Entries cover
/// Retired/Missing only, deduped by id, sorted by `(status, id)` ⇒
/// deterministic report; never fatal, never silent.
pub fn find_dangling<'a>(
    refs: impl IntoIterator<Item = &'a EntityId>,
    live: &IdIndex,
    tombstoned: &IdIndex,
) -> DanglingReport {
    let mut entries: Vec<DanglingEntry> = refs
        .into_iter()
        .map(|id| (classify_ref(id, live, tombstoned), id))
        .filter(|(status, _)| matches!(status, RefStatus::Retired | RefStatus::Missing))
        .map(|(status, id)| DanglingEntry {
            id: id.clone(),
            status,
        })
        .collect();
    entries.sort_by(|a, b| a.status.cmp(&b.status).then_with(|| a.id.cmp(&b.id)));
    entries.dedup_by(|a, b| a.status == b.status && a.id == b.id);
    DanglingReport { entries }
}

/// Apply-time gate: every ref must resolve against live ids, else
/// `Err(IdError::UnresolvedRefs { missing })` naming them (sorted, deduped).
/// Retired ids also reject here — retired ids are never reused (§1.2/§1.8),
/// so anything not in `live` (resolved, retired, or missing) is unresolved.
pub fn check_apply_refs<'a>(
    refs: impl IntoIterator<Item = &'a EntityId>,
    live: &IdIndex,
) -> Result<(), IdError> {
    let mut missing: Vec<EntityId> = refs
        .into_iter()
        .filter(|id| !live.contains(id))
        .cloned()
        .collect();
    missing.sort();
    missing.dedup();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(IdError::UnresolvedRefs { missing })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(raw: &str) -> EntityId {
        EntityId::parse(raw).unwrap_or_else(|e| panic!("expected {raw:?} to parse: {e}"))
    }

    // 1. Valid ids parse: all §1.2 examples, kind with digit/underscore,
    //    and a slug whose later hyphen part starts with a digit.
    #[test]
    fn valid_ids_parse() {
        for raw in [
            "char.npc.jane-doe",
            "lore.item.silver-key",
            "item.catalog.ration",
            "event.scheduled.harvest-fair",
            "org.guild.thieves-market",
            "char.npc_2.x",          // kind with digit/underscore
            "item.catalog.ration-2", // later slug part starting with a digit
            "char.npc.jane-2nd",
        ] {
            assert_eq!(EntityId::parse(raw).unwrap().as_str(), raw);
        }
    }

    // 2. Invalid segment counts.
    #[test]
    fn wrong_segment_count_rejected() {
        for raw in ["", "a", "a.b", "a.b.c.d"] {
            assert_eq!(
                EntityId::parse(raw),
                Err(IdError::malformed(raw, MalformedReason::WrongSegmentCount)),
                "expected {raw:?} to be rejected",
            );
        }
    }

    // 3. Empty segments (leading/trailing/consecutive dots).
    #[test]
    fn empty_segments_rejected() {
        for raw in [".a.b", "a..b", "a.b."] {
            assert_eq!(
                EntityId::parse(raw),
                Err(IdError::malformed(raw, MalformedReason::EmptySegment)),
                "expected {raw:?} to be rejected",
            );
        }
        assert!(EntityId::parse("a.b.c").is_ok());
        // 4 segments with an interior empty part: the segment-count check
        // runs first, so this is rejected as WrongSegmentCount (§1.2 grammar).
        assert_eq!(
            EntityId::parse("a..b.c"),
            Err(IdError::malformed(
                "a..b.c",
                MalformedReason::WrongSegmentCount
            )),
            "expected \"a..b.c\" to be rejected",
        );
    }

    // 4. Domain/kind grammar: uppercase, digits-first, hyphen, whitespace,
    //    unicode all rejected; underscore legal.
    #[test]
    fn domain_and_kind_grammar() {
        for (raw, reason) in [
            ("Char.npc.x", MalformedReason::BadDomainSegment),
            ("1char.npc.x", MalformedReason::BadDomainSegment),
            ("n-pc.npc.x", MalformedReason::BadDomainSegment),
            ("ch ar.npc.x", MalformedReason::BadDomainSegment),
            ("café.npc.x", MalformedReason::BadDomainSegment),
            ("char.NPC.x", MalformedReason::BadKindSegment),
            ("char.1npc.x", MalformedReason::BadKindSegment),
            ("char.n-pc.x", MalformedReason::BadKindSegment),
            ("char.ch ar.x", MalformedReason::BadKindSegment),
            ("char.café.x", MalformedReason::BadKindSegment),
        ] {
            assert_eq!(EntityId::parse(raw), Err(IdError::malformed(raw, reason)));
        }
        assert!(EntityId::parse("char_x.npc_2.y").is_ok());
    }

    // 5. Slug kebab rules.
    #[test]
    fn slug_kebab_rules() {
        for raw in [
            "char.npc.jane--doe", // consecutive hyphens
            "char.npc.-jane",     // leading hyphen
            "char.npc.jane-",     // trailing hyphen
            "char.npc.Jane",      // uppercase
            "char.npc.jane_doe",  // underscore illegal in slug
            "char.npc.1jane",     // digit-start first part
            "char.npc.jañe",      // unicode
            "char.npc.ja-ne-",    // trailing hyphen after valid part
        ] {
            assert_eq!(
                EntityId::parse(raw),
                Err(IdError::malformed(raw, MalformedReason::BadSlugSegment)),
                "expected {raw:?} to be rejected",
            );
        }
        assert!(EntityId::parse("char.npc.jane-doe-2").is_ok());
        assert!(EntityId::parse("item.catalog.ration-2").is_ok());
    }

    // 6. Accessors round-trip.
    #[test]
    fn accessors_round_trip() {
        let parsed = id("org.guild.thieves-market");
        assert_eq!(parsed.as_str(), "org.guild.thieves-market");
        assert_eq!(parsed.domain(), "org");
        assert_eq!(parsed.kind(), "guild");
        assert_eq!(parsed.slug(), "thieves-market");
    }

    // 7. Registration: built-ins validate, unknown rejects, register extends.
    #[test]
    fn registration_semantics() {
        let registry = DomainRegistry::with_builtins();
        for domain in BUILTIN_DOMAINS {
            let parsed = id(&format!("{domain}.npc.x"));
            assert!(
                registry.validate(&parsed).is_ok(),
                "{domain} should validate"
            );
            assert!(registry.contains(domain));
        }
        // unknown domain ⇒ UnregisteredDomain
        let parsed = id("widget.part.x");
        assert_eq!(
            registry.validate(&parsed),
            Err(IdError::UnregisteredDomain {
                domain: "widget".to_string(),
            }),
        );
        // register is the extension API; extension is additive
        let extended = registry.register("widget").unwrap();
        assert!(extended.validate(&parsed).is_ok());
        for domain in BUILTIN_DOMAINS {
            assert!(extended.contains(domain));
        }
        // bad-grammar register rejected
        assert_eq!(
            registry.register("Wi dget"),
            Err(IdError::malformed(
                "Wi dget",
                MalformedReason::BadDomainSegment
            )),
        );
        // re-registering a known domain is a no-op (idempotent)
        assert!(registry.register("char").unwrap().contains("char"));
        // empty registry rejects everything
        let empty = DomainRegistry::empty();
        assert_eq!(
            empty.validate(&id("char.npc.x")),
            Err(IdError::UnregisteredDomain {
                domain: "char".to_string(),
            }),
        );
    }

    // 8. IdIndex: unique inserts, duplicate rejection, batch abort.
    #[test]
    fn id_index_uniqueness() {
        let a = id("char.npc.jane-doe");
        let b = id("char.npc.john-doe");
        let index = IdIndex::default();
        assert!(index.is_empty());
        let index = index.insert(&a).unwrap();
        assert_eq!(index.len(), 1);
        assert!(index.contains(&a));
        assert!(!index.contains(&b));
        let index = index.insert(&b).unwrap();
        assert_eq!(index.len(), 2);
        // duplicate ⇒ DuplicateId naming the id
        assert_eq!(
            index.insert(&a),
            Err(IdError::DuplicateId { id: a.clone() })
        );
        // index_ids aborts on first duplicate (input order)
        let batch = [a.clone(), b.clone(), a.clone()];
        assert_eq!(
            index_ids(batch.iter()),
            Err(IdError::DuplicateId { id: a.clone() }),
        );
        let one = [b.clone()];
        assert_eq!(index_ids(one.iter()).unwrap().len(), 1);
    }

    // 9. Classification: live/tombstoned/unknown, mixed report, tombstone-wins.
    #[test]
    fn classification_and_report() {
        let live_id = id("char.npc.alive");
        let tomb_id = id("char.npc.retired-one");
        let missing_id = id("char.npc.gone");
        let live = index_ids([&live_id]).unwrap();
        let tombstoned = index_ids([&tomb_id]).unwrap();
        assert_eq!(
            classify_ref(&live_id, &live, &tombstoned),
            RefStatus::Resolved
        );
        assert_eq!(
            classify_ref(&tomb_id, &live, &tombstoned),
            RefStatus::Retired
        );
        assert_eq!(
            classify_ref(&missing_id, &live, &tombstoned),
            RefStatus::Missing
        );
        // tombstone wins over live (overlap is a data bug, reported as retired)
        let overlap_live = index_ids([&live_id]).unwrap();
        let overlap_tomb = index_ids([&live_id]).unwrap();
        assert_eq!(
            classify_ref(&live_id, &overlap_live, &overlap_tomb),
            RefStatus::Retired,
        );
        // mixed set ⇒ report contains exactly the unresolved ids, correct status
        let refs = [&missing_id, &live_id, &tomb_id, &missing_id];
        let report = find_dangling(refs, &live, &tombstoned);
        assert_eq!(
            report.entries,
            vec![
                DanglingEntry {
                    id: tomb_id.clone(),
                    status: RefStatus::Retired,
                },
                DanglingEntry {
                    id: missing_id.clone(),
                    status: RefStatus::Missing,
                },
            ],
        );
        // empty input never panics; empty report renders empty
        let empty = find_dangling([], &live, &tombstoned);
        assert!(empty.is_empty());
        assert_eq!(empty.render(), "");
    }

    // 10. Apply-time gate: rejects everything not in the live set.
    #[test]
    fn apply_gate_rejects_unresolved() {
        let a = id("char.npc.alice");
        let b = id("char.npc.bob");
        let gone = id("char.npc.gone");
        let retired = id("char.npc.retired");
        let live = index_ids([&a]).unwrap();
        // all-resolved ⇒ Ok
        assert!(check_apply_refs([&a], &live).is_ok());
        // missing ids named in error, sorted, deduped across repeated refs;
        // retired ids reject at apply time too
        let refs = [&gone, &b, &gone, &retired];
        assert_eq!(
            check_apply_refs(refs, &live),
            Err(IdError::UnresolvedRefs {
                missing: vec![b.clone(), gone.clone(), retired.clone()],
            }),
        );
        // retired-only ref ⇒ rejected
        assert_eq!(
            check_apply_refs([&retired], &live),
            Err(IdError::UnresolvedRefs {
                missing: vec![retired.clone()],
            }),
        );
    }

    // 11. Determinism: shuffled input yields byte-equal output; repeated
    //     calls give equal errors/reports; APIs take/return ids only.
    #[test]
    fn determinism() {
        let a = id("char.npc.alice");
        let b = id("char.npc.bob");
        let tomb = id("item.catalog.old-rat");
        let gone = id("lore.item.ghost-key");
        let live = index_ids([&a, &b]).unwrap();
        let tombstoned = index_ids([&tomb]).unwrap();

        let forward = find_dangling([&tomb, &gone, &b], &live, &tombstoned);
        let shuffled = find_dangling([&gone, &b, &tomb], &live, &tombstoned);
        assert_eq!(forward, shuffled);
        assert_eq!(forward.render(), shuffled.render());
        // entries sorted by (status, id): retired before missing
        assert_eq!(
            forward
                .entries
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>(),
            vec![tomb.as_str(), gone.as_str()],
        );
        // render names every unresolved id and status, one line each
        assert_eq!(
            forward.render(),
            "- item.catalog.old-rat: retired\n- lore.item.ghost-key: missing\n",
        );
        // repeated calls give equal errors
        let refs = [&gone, &b, &gone];
        assert_eq!(check_apply_refs(refs, &live), check_apply_refs(refs, &live));
        // repeated parse failures give equal errors
        assert_eq!(EntityId::parse("bad..id"), EntityId::parse("bad..id"));
    }
}
