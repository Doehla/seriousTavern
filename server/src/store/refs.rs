//! Save-ref grammar: `save.checkpoint.<slug>` / `save.tag.<slug>` /
//! `save.branch.<slug>` (§1.7 ref grammar over the §1.2 ID grammar).
//!
//! Refs are pure values here — parsing and validation need no DB, so the
//! grammar is unit-testable in isolation. The store layer maps kinds onto
//! DoltLite primitives: checkpoint/tag → native tags (immutable pointers),
//! branch → native branch (movable what-if fork).

use std::fmt;

use crate::ids::{EntityId, IdError};

/// Which native DoltLite primitive backs a ref (§3 mapping table).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, PartialOrd, Ord)]
pub enum RefKind {
    /// `save.checkpoint.*` — immutable replay anchor, native tag.
    Checkpoint,
    /// `save.tag.*` — user save, native tag.
    Tag,
    /// `save.branch.*` — what-if fork, native branch (movable).
    Branch,
}

impl RefKind {
    /// Stable string form (registry storage).
    pub fn as_str(&self) -> &'static str {
        match self {
            RefKind::Checkpoint => "checkpoint",
            RefKind::Tag => "tag",
            RefKind::Branch => "branch",
        }
    }

    /// Parse the stable string form; `None` if not a ref kind.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "checkpoint" => Some(RefKind::Checkpoint),
            "tag" => Some(RefKind::Tag),
            "branch" => Some(RefKind::Branch),
            _ => None,
        }
    }
}

impl fmt::Display for RefKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A validated full native ref name, e.g. `save.tag.my-save`.
///
/// Construction goes through [`RefName::parse`] (or [`RefName::checkpoint`],
/// which sanitizes deterministically), so every `RefName` satisfies the §1.2
/// grammar plus the native rules below.
#[derive(Clone, PartialEq, Eq, Debug, Hash, PartialOrd, Ord)]
pub struct RefName(String);

impl RefName {
    /// Parse and validate a full ref name.
    ///
    /// Layers: §1.2 grammar via [`EntityId::parse`] (three dot-separated
    /// segments, `save` domain required), kind restricted to
    /// checkpoint/tag/branch, then native rules:
    ///
    /// - the slug must not be commit-hash shaped (exactly 40 lowercase hex
    ///   chars) — refs carry human slugs, hashes are content-identity
    ///   territory (§4);
    /// - structural violations (wrong segment count, empty segments, trailing
    ///   dots, `..`) fail in the §1.2 layer with named reasons.
    pub fn parse(raw: &str) -> Result<Self, RefError> {
        let id = EntityId::parse(raw).map_err(RefError::Malformed)?;
        if id.domain() != "save" {
            return Err(RefError::BadDomain {
                raw: raw.to_string(),
                domain: id.domain().to_string(),
            });
        }
        let kind = RefKind::parse(id.kind()).ok_or_else(|| RefError::BadKind {
            raw: raw.to_string(),
            kind: id.kind().to_string(),
        })?;
        if is_commit_hash_shaped(id.slug()) {
            return Err(RefError::HashShapedSlug {
                raw: raw.to_string(),
            });
        }
        debug_assert!(RefKind::parse(kind.as_str()).is_some());
        Ok(RefName(id.as_str().to_string()))
    }

    /// Deterministic checkpoint ref name for a pass id (§9.1: the slug is
    /// derived from the pass id, so replays resolve the same ref).
    ///
    /// Sanitization is total and deterministic: lowercase; every non-alphanumeric
    /// char becomes `-`; runs of `-` collapse; leading/trailing `-` trim; empty
    /// result becomes `pass`; a leading digit is prefixed with `p-`; a
    /// commit-hash-shaped result is prefixed with `p-` (native rule).
    pub fn checkpoint(pass_id: &str) -> RefName {
        let mut slug = String::new();
        for ch in pass_id.chars() {
            if ch.is_ascii_alphanumeric() {
                slug.push(ch.to_ascii_lowercase());
            } else {
                slug.push('-');
            }
        }
        // Collapse runs of '-' and trim ends.
        let mut collapsed = String::with_capacity(slug.len());
        let mut prev_dash = true; // start "trimmed"
        for ch in slug.chars() {
            if ch == '-' {
                if !prev_dash {
                    collapsed.push('-');
                    prev_dash = true;
                }
            } else {
                collapsed.push(ch);
                prev_dash = false;
            }
        }
        let mut slug = collapsed;
        // Collapse trims leading dashes; trim a trailing one too (totality).
        if slug.ends_with('-') {
            slug.pop();
        }
        if slug.is_empty() {
            slug.push_str("pass");
        }
        if slug.starts_with(|c: char| c.is_ascii_digit()) || is_commit_hash_shaped(&slug) {
            slug = format!("p-{slug}");
        }
        // `p-` prefix guarantees a leading letter and breaks hash shape; the
        // sanitizer output otherwise satisfies the §1.2 slug grammar exactly.
        RefName(format!("save.checkpoint.{slug}"))
    }

    /// The full native name as a string.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The ref kind (checkpoint/tag/branch).
    pub fn kind(&self) -> RefKind {
        // Invariant: every RefName was parsed with a known kind.
        RefKind::parse(self.0.split('.').nth(1).unwrap_or("tag")).unwrap_or(RefKind::Tag)
    }

    /// The slug segment (third dot-separated segment).
    pub fn slug(&self) -> &str {
        self.0.split('.').nth(2).unwrap_or("")
    }
}

impl fmt::Display for RefName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A resolved ref: name + kind + slug + the commit hash it points at.
/// Returned by the store layer's ref operations; commit hashes are opaque
/// pointers here (§4 — never identity).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RefHandle {
    /// Full native name (e.g. `save.checkpoint.pass-1`).
    pub name: RefName,
    /// Native primitive kind.
    pub kind: RefKind,
    /// Slug segment.
    pub slug: String,
    /// The commit hash this ref points at (opaque pointer).
    pub commit_hash: String,
}

/// Why a ref name was refused — named reasons per §1.2/§1.7.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum RefError {
    /// §1.2 grammar violation (carries the underlying named reason).
    Malformed(IdError),
    /// Not a `save.*` ref (wrong domain).
    BadDomain { raw: String, domain: String },
    /// `save.` domain but not checkpoint/tag/branch.
    BadKind { raw: String, kind: String },
    /// Slug is exactly 40 lowercase hex chars (commit-hash shaped).
    HashShapedSlug { raw: String },
    /// Resolving a ref that does not exist (store layer).
    Unknown(String),
    /// Anchoring a ref where the native primitive requires HEAD, but the
    /// supplied handle points elsewhere (store layer guard).
    NotHead { want: String, got: String },
}

impl fmt::Display for RefError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RefError::Malformed(e) => write!(f, "malformed ref: {e}"),
            RefError::BadDomain { raw, domain } => {
                write!(f, "ref `{raw}`: domain `{domain}` is not `save`")
            }
            RefError::BadKind { raw, kind } => {
                write!(f, "ref `{raw}`: kind `{kind}` is not checkpoint/tag/branch")
            }
            RefError::HashShapedSlug { raw } => {
                write!(f, "ref `{raw}`: slug is commit-hash shaped (40 hex chars)")
            }
            RefError::Unknown(name) => write!(f, "unknown ref `{name}`"),
            RefError::NotHead { want, got } => {
                write!(
                    f,
                    "ref anchor must be current HEAD (want {want}, got {got})"
                )
            }
        }
    }
}

impl std::error::Error for RefError {}

/// Exactly 40 lowercase hex chars = a Git/Dolt commit hash shape. Refs carry
/// human slugs; commit hashes never masquerade as identity (§4).
pub(crate) fn is_commit_hash_shaped(s: &str) -> bool {
    // Exactly [0-9a-f]{40}: hex digit, uppercase excluded (digits are hex
    // too — `is_ascii_lowercase` alone would wrongly reject them).
    s.len() == 40
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_all_three_kinds() {
        for raw in [
            "save.checkpoint.pass-1",
            "save.tag.my-save",
            "save.branch.fork-2",
            "save.checkpoint.a",
            "save.tag.x1",
            "save.branch.b",
        ] {
            assert!(RefName::parse(raw).is_ok(), "{raw}");
        }
    }

    #[test]
    fn parse_rejects_wrong_domain_kind_and_grammar() {
        // Wrong domain.
        assert!(matches!(
            RefName::parse("char.foo.bar"),
            Err(RefError::BadDomain { .. })
        ));
        // Right domain, wrong kind.
        assert!(matches!(
            RefName::parse("save.item.sword-1"),
            Err(RefError::BadKind { .. })
        ));
        // §1.2 grammar violations (trailing dot, empty segments, `..`).
        assert!(RefName::parse("save.tag.").is_err());
        assert!(RefName::parse("save.tag..x").is_err());
        assert!(RefName::parse(".save.tag.x").is_err());
        assert!(RefName::parse("save.tag.x.").is_err());
        // Case sensitivity (grammar is lowercase-only).
        assert!(RefName::parse("Save.tag.x").is_err());
        // Empty input.
        assert!(RefName::parse("").is_err());
    }

    #[test]
    fn parse_rejects_commit_hash_shaped_slugs() {
        // Exactly 40 lowercase hex chars (12 + 16 + 10 + 2).
        let hash = "a1b2c3d4e5f60123456789abcdef0123456789ab";
        assert_eq!(hash.len(), 40);
        assert!(matches!(
            RefName::parse(&format!("save.tag.{hash}")),
            Err(RefError::HashShapedSlug { .. })
        ));
        // 39 or 41 chars is fine (hash shape requires exactly 40).
        assert!(RefName::parse("save.tag.a1b2c3d4e5f60123456789abcdef0123456789a").is_ok());
        assert!(RefName::parse(&format!("save.tag.{hash}a")).is_ok());
    }

    #[test]
    fn checkpoint_ref_names_are_deterministic_and_valid() {
        let long = "x".repeat(50);
        let weird = [
            "pass-8",
            "Pass_8!",
            "",
            "p",
            "9-lives",
            "a b\tc",
            long.as_str(),
        ];
        for id in weird {
            let a = RefName::checkpoint(id);
            let b = RefName::checkpoint(id);
            assert_eq!(a, b, "determinism for {id:?}");
            // Round-trips through the validator (invariant of the sanitizer).
            assert!(
                RefName::parse(a.as_str()).is_ok(),
                "sanitized ref must be valid: {}",
                a.as_str()
            );
            assert_eq!(a.kind(), RefKind::Checkpoint);
        }
        // Known-stable derivations.
        assert_eq!(
            RefName::checkpoint("pass-8").as_str(),
            "save.checkpoint.pass-8"
        );
        assert_eq!(RefName::checkpoint("").as_str(), "save.checkpoint.pass");
        assert_eq!(RefName::checkpoint("9x").as_str(), "save.checkpoint.p-9x");
    }

    #[test]
    fn kind_parsing_round_trips() {
        for k in [RefKind::Checkpoint, RefKind::Tag, RefKind::Branch] {
            assert_eq!(RefKind::parse(k.as_str()), Some(k));
        }
        assert_eq!(RefKind::parse("nope"), None);
    }
}
