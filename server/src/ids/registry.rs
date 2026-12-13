//! Domain registration (§1.2): the builtin domain set and the
//! immutable [`DomainRegistry`] (clone-on-write `register`).

use std::collections::BTreeSet;

use super::errors::{IdError, MalformedReason};
use super::identity::{EntityId, is_word_segment};

// --- registration ----------------------------------------------------------

/// The 20 registered §1.2 domains (built-in baseline set).
///
/// `cal`, `pred`, `resclass` added for Phase 2 (§3): calendar records,
/// state predicates, resource classes (task 0006-T1). `rel` added for
/// Phase 3 (§4): typed relationship edges (task 0007-T1).
pub const BUILTIN_DOMAINS: [&str; 20] = [
    "char", "org", "item", "lore", "loc", "scope", "rule", "event", "arc", "thread", "belief",
    "rep", "chapter", "prompt", "profile", "save", "cal", "pred", "resclass", "rel",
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
    /// Registry pre-loaded with the 20 §1.2 built-in domains.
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
