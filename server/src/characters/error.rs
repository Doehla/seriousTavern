//! [`CharacterError`]: the named character-record failure modes
//! (§4.1/§1.2/§1.6). Hand-rolled enum + Display + `std::error::Error` +
//! conversions (rules/error.rs convention; minimal-deps house rule — no
//! thiserror). Every variant names the offending raw id/string verbatim
//! so callers (and tests) never string-match blindly.

use std::fmt;

use crate::ids::IdError;
use crate::store::StoreError;
use crate::tombstone::TombstoneError;

/// Why a character operation was refused — named reasons with
/// deterministic Display.
#[derive(Debug)]
pub enum CharacterError {
    /// The store layer failed.
    Store(StoreError),
    /// Id machinery failed — including the apply-time gate's
    /// [`IdError::UnresolvedRefs`], which names every missing id
    /// (sorted, deduped, §1.2).
    Id(IdError),
    /// An id text (from stored data) failed [`crate::ids::EntityId::parse`].
    MalformedId { raw: String },
    /// A character id's domain segment is not `char` (§4.1/§1.2).
    BadDomain { raw: String },
    /// A kind value violates the §1.2 word-segment grammar, or disagrees
    /// with the id's kind segment (§4.1: the kind IS the id's kind
    /// segment — rules `check_entry_id` precedent).
    BadKind { raw: String },
    /// Stored provenance text is neither `baseline` nor `campaign`
    /// (§4.1 two layers).
    BadProvenance { raw: String },
    /// A character id was assigned twice (PK collision, named up front).
    DuplicateCharacter { id: String },
    /// A body/JSON cell did not parse, or the body is not a JSON object
    /// (§4.1 field groups are top-level JSON keys).
    InvalidBody { raw: String },
    /// `body.secrets` violates the §4.1 shape (not an array, or an entry
    /// that is not an object with a string `text`).
    InvalidSecrets { raw: String },
    /// A secret's `visibility` string is not `gm`/`player` (§1.6;
    /// [`crate::visibility::Visibility::parse`]).
    BadVisibility { raw: String },
    /// A `stats` map key is not a `rule.tracker.*` id (§4.1 rule
    /// interlock: EntityId grammar + domain/kind check), or the map is
    /// not a JSON object of numbers.
    BadStatKey { raw: String },
    /// A `stats` value is not a JSON number (§4.1 stat state contract).
    BadStatValue { key: String, raw: String },
    /// A `status_flags` value is not a JSON array of strings (§4.1).
    BadStatusFlags { raw: String },
    /// A write/update targeted a row that does not exist.
    UnknownCharacter { id: String },
    /// A write/update targeted a baseline (immutable) row — baseline
    /// archetypes are content; edits go through the §9 pipeline proposal
    /// lifecycle (Phase 5+), never direct updates (§4.1).
    ImmutableBaseline { id: String },
    /// A campaign record's `archetype_ref` does not resolve to a live
    /// character row (read-time composition refusal — §4.1 layering).
    UnknownArchetype { id: String, archetype_ref: String },
    /// A create-time `archetype_ref` names a row whose provenance is not
    /// `baseline` (§4.1: campaign records reference BASELINE archetypes).
    NonBaselineArchetype { id: String, archetype_ref: String },
    /// An `update_state` location does not resolve to a live scope
    /// instance (§3.3 anchoring).
    UnknownLocation { id: String, location: String },
    /// A create-time `label` was the empty string (§4.1: every record
    /// carries a human-readable label; presence is enforced by the
    /// non-`Option` parameter + `NOT NULL` DDL, non-emptiness at
    /// runtime — checked FIRST in the create validation chain).
    EmptyLabel { id: String },
    /// An avatar/portrait assignment reference is not a valid content
    /// hash (§4.5/§4.6): exactly 64 chars of lowercase hex (sha256).
    /// `field` names the assignment field (`avatar`/`portrait`);
    /// `raw` names the offending string verbatim (grammar-only
    /// validation — no asset index table, T6 D2).
    BadAssetRef { field: String, raw: String },
    /// A `voice_refs` value violates the §4.6 grammar: not a JSON
    /// array of content hashes, or an element that is not a string, or
    /// a string that is not a valid 64-char lowercase hex hash. `raw`
    /// names the first offending element verbatim (or the whole value
    /// when it is not an array); `index` is the element's position
    /// (`None` for the whole-value case). Also the corrupt-row refusal
    /// for a stored `voice_refs` cell (T2 loud-row convention).
    BadVoiceRefs { raw: String, index: Option<usize> },
}

impl fmt::Display for CharacterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(e) => write!(f, "store error: {e}"),
            Self::Id(e) => write!(f, "id error: {e}"),
            Self::MalformedId { raw } => write!(f, "malformed character id `{raw}`"),
            Self::BadDomain { raw } => {
                write!(f, "character id `{raw}`: domain segment must be `char`")
            }
            Self::BadKind { raw } => write!(
                f,
                "character `{raw}`: kind must be a word segment \
                 and match the id's kind segment"
            ),
            Self::BadProvenance { raw } => write!(
                f,
                "unknown character provenance `{raw}`: expected `baseline` or `campaign`"
            ),
            Self::DuplicateCharacter { id } => {
                write!(f, "character `{id}` already exists")
            }
            Self::InvalidBody { raw } => write!(f, "invalid character body `{raw}`"),
            Self::InvalidSecrets { raw } => {
                write!(
                    f,
                    "invalid `secrets` field `{raw}`: expected an array of \
                           {{\"text\": string, \"visibility\": \"gm\"|\"player\"}} entries"
                )
            }
            Self::BadVisibility { raw } => write!(
                f,
                "invalid secret visibility `{raw}`: expected `gm` or `player`"
            ),
            Self::BadStatKey { raw } => write!(
                f,
                "invalid stat key `{raw}`: expected a `rule.tracker.*` id"
            ),
            Self::BadStatValue { key, raw } => {
                write!(
                    f,
                    "invalid stat value for `{key}`: `{raw}` is not a JSON number"
                )
            }
            Self::BadStatusFlags { raw } => write!(
                f,
                "invalid `status_flags` `{raw}`: expected a JSON array of strings"
            ),
            Self::UnknownCharacter { id } => write!(f, "unknown character `{id}`"),
            Self::ImmutableBaseline { id } => {
                write!(f, "character `{id}` is baseline content: immutable")
            }
            Self::UnknownArchetype { id, archetype_ref } => write!(
                f,
                "character `{id}` references unknown archetype `{archetype_ref}`"
            ),
            Self::NonBaselineArchetype { id, archetype_ref } => write!(
                f,
                "character `{id}`: archetype `{archetype_ref}` is not baseline content"
            ),
            Self::UnknownLocation { id, location } => write!(
                f,
                "character `{id}` references unknown scope location `{location}`"
            ),
            Self::EmptyLabel { id } => {
                write!(f, "character `{id}`: label must not be empty")
            }
            Self::BadAssetRef { field, raw } => write!(
                f,
                "invalid `{field}` asset reference `{raw}`: \
                 expected a 64-char lowercase hex content hash"
            ),
            Self::BadVoiceRefs { raw, index } => match index {
                Some(index) => write!(
                    f,
                    "invalid voice_refs element `{raw}` at index {index}: \
                     expected a 64-char lowercase hex content hash"
                ),
                None => write!(
                    f,
                    "invalid voice_refs `{raw}`: expected a JSON array of content hashes"
                ),
            },
        }
    }
}

impl std::error::Error for CharacterError {}

impl From<StoreError> for CharacterError {
    fn from(e: StoreError) -> Self {
        CharacterError::Store(e)
    }
}

impl From<IdError> for CharacterError {
    fn from(e: IdError) -> Self {
        CharacterError::Id(e)
    }
}

impl From<TombstoneError> for CharacterError {
    fn from(e: TombstoneError) -> Self {
        match e {
            TombstoneError::Store(e) => CharacterError::Store(e),
            TombstoneError::Id(e) => CharacterError::Id(e),
        }
    }
}
