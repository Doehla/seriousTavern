//! Named game-pack errors (task 0006-T8, §3 content source).
//! Hand-rolled per the minimal-deps house rule (docs/code_rust.md), in
//! the style of [`CalendarStateError`](crate::calendar::CalendarStateError).

use std::fmt;

/// Every way loading a game content pack can fail (§3 content source).
/// Hand-rolled per the minimal-deps house rule; Debug-only like its
/// siblings — the wrapped io::Error/IdError are neither Clone nor Eq.
/// Load-time dangling refs are NOT errors: they attach to the loaded
/// pack as a report (§1.2 load-time policy, never fatal).
#[derive(Debug)]
pub enum GameError {
    /// A pack file could not be read (missing on disk, not UTF-8, ...).
    Io {
        /// The pack-relative file name (e.g. `lore.json`).
        file: String,
        /// The underlying io failure.
        source: std::io::Error,
    },
    /// A pack file is not valid JSON for its wire shape.
    Json {
        /// The pack-relative file name.
        file: String,
        /// The raw file content (truncated by the caller if huge).
        raw: String,
    },
    /// A pack file parsed but a value is invalid: bad id grammar, wrong
    /// domain, negative day number, unknown tier/visibility/kind string,
    /// bad word segment, ... The message names the file and the value.
    Invalid {
        /// The pack-relative file name.
        file: String,
        /// The offending value (named for the GM-facing message).
        raw: String,
    },
    /// An id failed grammar/domain validation (store-free loader path;
    /// [`IdError`](crate::ids::IdError) carries the named reason).
    Id(crate::ids::IdError),
    /// The same id appears twice where uniqueness is required (within a
    /// file, or pack-wide across definition ids).
    Duplicate {
        /// The duplicated id.
        id: String,
    },
}

impl fmt::Display for GameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { file, source } => {
                write!(f, "cannot read pack file '{file}': {source}")
            }
            Self::Json { file, raw } => {
                write!(f, "pack file '{file}' is not valid JSON: {raw}")
            }
            Self::Invalid { file, raw } => {
                write!(f, "pack file '{file}' is invalid: {raw}")
            }
            Self::Id(e) => write!(f, "id error: {e}"),
            Self::Duplicate { id } => write!(f, "duplicate id '{id}'"),
        }
    }
}

impl std::error::Error for GameError {}

impl From<crate::ids::IdError> for GameError {
    fn from(e: crate::ids::IdError) -> Self {
        Self::Id(e)
    }
}
