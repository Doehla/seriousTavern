//! Profile registry + role→profile resolution (game_system.md §6.7;
//! task 0004 T3). A `Registry` wraps a validated [`LlmConfig`] and
//! resolves a [`Role`] to the ordered candidate profiles a caller
//! should try: the wired profile first, then its fallback chain.

use std::collections::BTreeSet;
use std::fmt;

use serde::Serialize;

use crate::llm::config::{LlmConfig, LlmConfigError, Profile, Role};

/// Named errors for role→profile resolution (hand-rolled, repo
/// convention — no thiserror).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResolveError {
    /// Role has no wiring in `[roles]`.
    UnknownRole(Role),
    /// A profile reference (wiring or fallback) names no known profile.
    UnknownProfile { field: String, name: String },
    /// Following a fallback chain revisits a profile; `chain` is the
    /// walked path, ending with the repeated profile name.
    FallbackCycle { chain: Vec<String> },
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownRole(role) => {
                write!(f, "role {} has no wired profile", role.key())
            }
            Self::UnknownProfile { field, name } => {
                write!(f, "{field}: unknown profile {name:?}")
            }
            Self::FallbackCycle { chain } => {
                write!(f, "fallback cycle: {}", chain.join(" -> "))
            }
        }
    }
}

impl std::error::Error for ResolveError {}

/// A validated LLM config plus resolution helpers (T3). Thin wrapper:
/// owns the [`LlmConfig`] and hands out borrowed, ordered candidate
/// chains for role→profile lookups.
#[derive(Debug, Clone)]
pub struct Registry {
    config: LlmConfig,
}

impl Registry {
    /// Wrap a validated config. Callers should build it via
    /// `LlmConfig::load` (which validates); `new` re-validates so a
    /// hand-built config can't smuggle dangling references past T2.
    pub fn new(config: LlmConfig) -> Result<Self, LlmConfigError> {
        config.validate()?;
        Ok(Self { config })
    }

    /// The underlying config (profiles + role wiring).
    pub fn config(&self) -> &LlmConfig {
        &self.config
    }

    /// Look up one profile by name.
    pub fn profile(&self, name: &str) -> Result<&Profile, ResolveError> {
        self.config
            .profiles
            .get(name)
            .ok_or_else(|| ResolveError::UnknownProfile {
                field: "profiles".to_string(),
                name: name.to_string(),
            })
    }

    /// Ordered candidate profiles for `role`: the wired profile first,
    /// then fallback names in declaration order (deduplicated by first
    /// occurrence). Cycle-checked while walking — a revisit yields
    /// [`ResolveError::FallbackCycle`] carrying the walked path.
    pub fn chain(&self, role: Role) -> Result<Vec<&Profile>, ResolveError> {
        let wired = self
            .config
            .roles
            .get(&role)
            .ok_or(ResolveError::UnknownRole(role))?;
        let mut chain: Vec<&Profile> = Vec::new();
        let mut walked: Vec<String> = Vec::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut on_path: BTreeSet<String> = BTreeSet::new();
        self.walk(wired, &mut chain, &mut walked, &mut seen, &mut on_path)?;
        Ok(chain)
    }

    /// Depth-first walk of one profile's fallback chain, appending
    /// unseen profiles to `chain` and recording every visited name.
    ///
    /// `seen` deduplicates by first occurrence (a shared fallback
    /// reachable twice is emitted once — diamond graphs are acyclic,
    /// not cycles); `on_path` tracks only the current recursion branch
    /// for true cycle detection. The `UnknownProfile` branch is
    /// defensive: [`crate::llm::LlmConfig::validate`] (run by
    /// `Registry::new`) already rejects dangling fallback references.
    fn walk<'a>(
        &'a self,
        start: &str,
        chain: &mut Vec<&'a Profile>,
        walked: &mut Vec<String>,
        seen: &mut BTreeSet<String>,
        on_path: &mut BTreeSet<String>,
    ) -> Result<(), ResolveError> {
        let profile =
            self.config
                .profiles
                .get(start)
                .ok_or_else(|| ResolveError::UnknownProfile {
                    field: "fallback".to_string(),
                    name: start.to_string(),
                })?;
        if on_path.contains(start) {
            walked.push(start.to_string());
            return Err(ResolveError::FallbackCycle {
                chain: walked.clone(),
            });
        }
        if seen.contains(start) {
            // Emitted on another branch — acyclic sharing, dedup.
            return Ok(());
        }
        on_path.insert(start.to_string());
        walked.push(start.to_string());
        chain.push(profile);
        for next in &profile.fallback {
            self.walk(next, chain, walked, seen, on_path)?;
        }
        on_path.remove(start);
        seen.insert(start.to_string());
        Ok(())
    }
}
