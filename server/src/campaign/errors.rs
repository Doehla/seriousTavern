//! [`CampaignError`]: the named campaign failure modes (§1.3–1.4). Plus the
//! small shared helpers (io_err, valid_segment, sha256_hex) the other
//! campaign files lean on.

use std::fmt;
use std::path::PathBuf;

use sha2::{Digest, Sha256};

use crate::chronicle::{self};
use crate::flow::FlowError;
use crate::ids::IdError;
use crate::store::StoreError;

// --- errors -------------------------------------------------------------------

/// Every failure mode of the campaign layer. Stage functions wrap these into
/// [`FlowError::StageFailed`]; the driver converts back for its callers.
#[derive(Debug)]
pub enum CampaignError {
    /// Filesystem failure at `path`.
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// Input or baseline content invalid (grammar, empty fields, bad JSON).
    Invalid(String),
    /// Entity id outside the §1.2 grammar.
    Id(IdError),
    /// Store-layer failure (DDL, manifest, checkpoint, effect write).
    Store(StoreError),
    /// Chronicle append/validation failure.
    Chronicle(chronicle::ChronicleError),
    /// Flow-runner failure (stage or effect application).
    Flow(FlowError),
    /// Game-pack failure (T9: the selected pack failed to load/validate).
    Game(crate::game::GameError),
    /// Rule-module failure during pack materialization (T9).
    Rules(crate::rules::RulesError),
    /// Calendar failure during pack materialization or selection check (T9).
    CalendarState(crate::calendar::CalendarStateError),
    /// Item-catalog gate refused baseline content at materialization (T8).
    Items(crate::items::ItemError),
    /// Character gate refused baseline content at materialization (T8).
    Characters(crate::characters::CharacterError),
    /// Org gate refused baseline content at materialization (T8).
    Orgs(crate::orgs::OrgError),
    /// Prompt-config failure during creation-time materialization (T2,
    /// §6.2 — the default-template rows are part of the creation pass).
    PromptConfig(crate::prompt_config::PromptConfigError),
}

impl fmt::Display for CampaignError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(f, "io error at {}: {source}", path.display())
            }
            Self::Invalid(m) => write!(f, "invalid input: {m}"),
            Self::Id(e) => write!(f, "invalid id: {e}"),
            Self::Store(e) => write!(f, "store error: {e}"),
            Self::Chronicle(e) => write!(f, "chronicle error: {e}"),
            Self::Flow(e) => write!(f, "flow error: {e}"),
            Self::Game(e) => write!(f, "game pack error: {e}"),
            Self::Rules(e) => write!(f, "rule error: {e}"),
            Self::CalendarState(e) => write!(f, "calendar error: {e}"),
            Self::Items(e) => write!(f, "item catalog error: {e}"),
            Self::Characters(e) => write!(f, "character error: {e}"),
            Self::Orgs(e) => write!(f, "org error: {e}"),
            Self::PromptConfig(e) => write!(f, "prompt config error: {e}"),
        }
    }
}

impl std::error::Error for CampaignError {}

pub(super) fn io_err(path: impl Into<PathBuf>, source: std::io::Error) -> CampaignError {
    CampaignError::Io {
        path: path.into(),
        source,
    }
}

/// §1.2 word-segment grammar (`^[a-z][a-z0-9_]*$`) for single-segment ids
/// (campaign ids, selection values, entity kinds). Mirrors the store's and
/// chronicle's ident guards without pulling a regex dependency.
pub(super) fn valid_segment(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() => {}
        _ => return false,
    }
    s.chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// sha256 of `bytes`, lowercase hex (OQ-3: content-hash keying for
/// immutable asset/journal files; no hex crate — hand-rolled).
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        out.push(char::from_digit((b >> 4) as u32, 16).expect("nibble"));
        out.push(char::from_digit((b & 0xf) as u32, 16).expect("nibble"));
    }
    out
}
