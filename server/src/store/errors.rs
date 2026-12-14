//! [`StoreError`]: the named store failure modes (§1.7/§1.8),
//! including the ref-error conversion.

use crate::store::refs::RefError;
use std::fmt;

use super::format::FORMAT_VERSION;
use super::lore::LoreError;
use super::scope::ScopeError;
use crate::arcs::ArcError;
use crate::beliefs::BeliefError;
use crate::calendar::CalendarStateError;
use crate::characters::CharacterError;
use crate::edges::EdgeError;
use crate::items::ItemError;
use crate::memory::MemoryError;
use crate::orgs::OrgError;
use crate::prompt_config::PromptConfigError;
use crate::reputation::RepError;
use crate::rules::RulesError;
use crate::store::event::EventError;
use crate::threads::ThreadError;

// --- errors --------------------------------------------------------------------

/// Store-layer failures, hand-rolled (ids.rs convention; no thiserror).
#[derive(Debug)]
pub enum StoreError {
    /// The file is not a DoltLite file (bad magic, too short, or unreadable
    /// as one) — stock SQLite files included.
    NotDoltLiteFile { path: String },
    /// Format version != [`FORMAT_VERSION`] (named reason, §1.8): too-new
    /// files are refused, never partially loaded.
    FormatVersionRefused { found: u32 },
    /// Bootstrap schema version newer than this reader supports (§1.8).
    SchemaTooNew { found: u32 },
    /// Ref grammar/validation/lookup failure.
    Ref(RefError),
    /// Scope-hierarchy declaration/query failure (§3.3): named variants for
    /// unknown parent kinds/kind cycles/unknown parent instances/undeclared
    /// kinds/malformed ids (task 0006-T3).
    Scope(ScopeError),
    /// Two-tier lore failure (§3.1): named variants for malformed ids/
    /// bad domain/undeclared kinds/unknown tiers/unknown scope anchors/
    /// duplicate records/unknown records/static-immutability violations
    /// (task 0006-T4).
    Lore(LoreError),
    /// Rule-repository failure (§3.2): named variants for malformed ids/
    /// duplicate ids/bad kind/unknown module/bad provenance/invalid body
    /// (task 0006-T5). Boxed: `RulesError` wraps `StoreError` back, so an
    /// unboxed cycle would be infinitely sized.
    Rules(Box<RulesError>),
    /// Event failure (§3.5/§3.6): named variants for malformed ids/bad
    /// domain/duplicate events/unknown scope anchors/contradictory flags/
    /// bad windows/bad quantities/bad ref domains/bad dates/invalid
    /// bodies (task 0006-T6). Boxed for the same cycle reason as Rules.
    Events(Box<EventError>),
    /// Calendar-state failure (§3.4): named variants for malformed ids/
    /// duplicate declarations/corrupt structure blobs/uninitialized play
    /// state/bad days/no advance/bad ref domains/unknown events/missing
    /// or undeclared manifest selections (task 0006-T7). Boxed for the
    /// same cycle reason as Rules/Events.
    Calendar(Box<CalendarStateError>),
    /// Character-record failure (§4.1): named variants for malformed ids/
    /// bad domain/bad kind/duplicate characters/invalid body or secrets/
    /// bad visibility/bad stat keys/unknown characters/immutable-baseline
    /// violations/unknown or non-baseline archetypes/unknown locations
    /// (task 0007-T2). Boxed for the same cycle reason as
    /// Rules/Events/Calendar.
    Character(Box<CharacterError>),
    /// Relationship-edge failure (§4.2): named variants for malformed
    /// ids/bad domain/bad kind segment/bad endpoint/unknown endpoint/
    /// bad kind grammar/bad visibility/duplicate edges/unknown edges/
    /// no-change updates/bad scope refs/unknown scope instances/bad
    /// belief refs/invalid witness lists (task 0007-T3). Boxed for the
    /// same cycle reason as Rules/Events/Calendar/Character.
    Edge(Box<EdgeError>),
    /// Organization-record failure (§4.3): named variants for malformed
    /// ids/bad domain/bad kind/empty label/duplicate orgs/unknown or
    /// non-baseline archetypes/bad visibility/bad structure or membership
    /// blobs/unknown char members/bad or unknown scope refs/bad cohesion
    /// inputs/bad stock refs or qty/bad rep refs/unknown conflict edges
    /// or pressure events or pressure scopes/empty cohesion level/
    /// unknown orgs/immutable-baseline violations/no-change updates
    /// (task 0007-T4). Boxed for the same cycle reason as
    /// Rules/Events/Calendar/Character/Edge.
    Org(Box<OrgError>),
    /// Item-record failure (§4.4): named variants for malformed ids/bad
    /// domain/bad kind/empty name/duplicate catalog or owned items/
    /// unknown catalog refs/bad resclass refs/unknown owners/bad or
    /// unknown scope refs/bad qty/unknown items/no-change updates/
    /// immutable-baseline violations/invalid provenance or properties
    /// (task 0007-T5). Boxed for the same cycle reason as
    /// Rules/Events/Calendar/Character/Edge/Org.
    Item(Box<ItemError>),
    /// Arc-record failure (§5.1, task 0008-T1): named variants for bad
    /// arc ids/empty stakes/bad or unknown stake refs (scope/org/char;
    /// `pred.*` grammar-only)/bad or unknown participant refs/bad
    /// linked-event JSON or unknown event/chronicle refs/bad or unknown
    /// scope anchors/bad chapter refs (grammar-only seam)/unknown arcs/
    /// bad visibility or status TEXT (0008-D1-D3). Boxed for the same
    /// cycle reason as Rules/Events/Calendar/Character/Edge/Org/Item.
    Arc(Box<ArcError>),
    /// Thread-record failure (§5.2, task 0008-T2): named variants for
    /// bad thread ids/empty objectives/bad or unknown objective
    /// conditions (chronicle PK pairs; `pred.*` grammar-only)/bad or
    /// unknown giver/participant refs/bad clock size/bad or conflicting
    /// or unknown deadlines/bad visibility or status TEXT/unknown
    /// threads/bad thread-progress payloads (0008-D1-D5). Boxed for the
    /// same cycle reason as Rules/Events/Calendar/Character/Edge/Org/Item/Arc.
    Thread(Box<ThreadError>),
    /// Belief-record failure (§5.3, task 0008-T3): named variants for
    /// bad belief ids/bad or unanchored subjects (chronicle PK pairs;
    /// `rep`/`pred` grammar-only)/bad or unknown holder refs/bad stance
    /// or visibility TEXT/duplicate or unknown beliefs/bad evidence
    /// payloads/unknown evidence chronicle pairs (0008-D1-D6). Boxed for
    /// the same cycle reason as Rules/Events/Calendar/Character/Edge/Org/
    /// Item/Arc/Thread.
    Belief(Box<BeliefError>),
    /// Reputation-record failure (§5.4, task 0008-T4): named variants for
    /// bad rep ids/duplicate or unknown reps (retired named distinctly)/
    /// bad or unknown holder refs (char.*/org.*)/bad or unknown faction refs
    /// (org.*)/pair-taken (one live record per holder+faction)/bad visibility
    /// TEXT/bad rep.standing payloads/unknown delta evidence chronicle pairs
    /// (0008-D1-D5). Boxed for the same cycle reason as Rules/Events/
    /// Calendar/Character/Edge/Org/Item/Arc/Thread/Belief.
    Rep(Box<RepError>),
    /// Prompt-config failure during store-lifecycle table convergence
    /// (§6.2, task 0009-T2): DDL execution over `prompt_configs`. Boxed
    /// for the same cycle reason as Rules/Events/Calendar/Character/
    /// Edge/Org/Item/Arc/Thread/Belief/Rep.
    PromptConfig(Box<PromptConfigError>),
    /// Runtime-memory failure during store-lifecycle table convergence
    /// (§6.3, task 0009-T3): DDL execution over the memory tables, plus
    /// named §6.3 read/write refusals (dim mismatch, corrupt cells) that
    /// ride the store layer. Boxed for the same cycle reason as Rules/
    /// Events/Calendar/Character/Edge/Org/Item/Arc/Thread/Belief/Rep/
    /// PromptConfig (MemoryError wraps StoreError).
    Memory(Box<MemoryError>),
    /// Story-branch name rejected by validation (named reason, §1.8):
    /// not a §1.2 kebab-case slug, reserved (`main`), in the `save.`
    /// registry-ref namespace, or commit-hash shaped.
    BadStoryName { raw: String },
    /// SQL/engine failure (message preserved for diagnostics).
    Sql(String),
    /// Filesystem failure (probe/lock paths).
    Io(std::io::Error),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::NotDoltLiteFile { path } => {
                write!(f, "`{path}` is not a DoltLite file")
            }
            StoreError::FormatVersionRefused { found } => write!(
                f,
                "DoltLite format version {found} refused: this build speaks exactly {FORMAT_VERSION}"
            ),
            StoreError::SchemaTooNew { found } => write!(
                f,
                "campaign schema version {found} is newer than this reader supports"
            ),
            StoreError::Ref(e) => write!(f, "ref error: {e}"),
            StoreError::Scope(e) => write!(f, "scope error: {e}"),
            StoreError::Lore(e) => write!(f, "lore error: {e}"),
            StoreError::Rules(e) => write!(f, "rule error: {e}"),
            StoreError::Events(e) => write!(f, "event error: {e}"),
            StoreError::Calendar(e) => write!(f, "calendar error: {e}"),
            StoreError::Character(e) => write!(f, "character error: {e}"),
            StoreError::Edge(e) => write!(f, "edge error: {e}"),
            StoreError::Org(e) => write!(f, "org error: {e}"),
            StoreError::Item(e) => write!(f, "item error: {e}"),
            StoreError::Arc(e) => write!(f, "arc error: {e}"),
            StoreError::Thread(e) => write!(f, "thread error: {e}"),
            StoreError::Belief(e) => write!(f, "belief error: {e}"),
            StoreError::Rep(e) => write!(f, "rep error: {e}"),
            StoreError::PromptConfig(e) => write!(f, "prompt config error: {e}"),
            StoreError::Memory(e) => write!(f, "memory error: {e}"),
            StoreError::BadStoryName { raw } => {
                write!(f, "invalid story-branch name `{raw}`")
            }
            StoreError::Sql(msg) => write!(f, "sql error: {msg}"),
            StoreError::Io(e) => write!(f, "io error: {e}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<RefError> for StoreError {
    fn from(e: RefError) -> Self {
        StoreError::Ref(e)
    }
}

impl From<ScopeError> for StoreError {
    fn from(e: ScopeError) -> Self {
        StoreError::Scope(e)
    }
}

impl From<LoreError> for StoreError {
    fn from(e: LoreError) -> Self {
        StoreError::Lore(e)
    }
}

impl From<RulesError> for StoreError {
    fn from(e: RulesError) -> Self {
        StoreError::Rules(Box::new(e))
    }
}

impl From<EventError> for StoreError {
    fn from(e: EventError) -> Self {
        StoreError::Events(Box::new(e))
    }
}

impl From<CalendarStateError> for StoreError {
    fn from(e: CalendarStateError) -> Self {
        StoreError::Calendar(Box::new(e))
    }
}

impl From<CharacterError> for StoreError {
    fn from(e: CharacterError) -> Self {
        StoreError::Character(Box::new(e))
    }
}

impl From<EdgeError> for StoreError {
    fn from(e: EdgeError) -> Self {
        StoreError::Edge(Box::new(e))
    }
}

impl From<OrgError> for StoreError {
    fn from(e: OrgError) -> Self {
        StoreError::Org(Box::new(e))
    }
}

impl From<ItemError> for StoreError {
    fn from(e: ItemError) -> Self {
        StoreError::Item(Box::new(e))
    }
}

impl From<ArcError> for StoreError {
    fn from(e: ArcError) -> Self {
        StoreError::Arc(Box::new(e))
    }
}

impl From<ThreadError> for StoreError {
    fn from(e: ThreadError) -> Self {
        StoreError::Thread(Box::new(e))
    }
}

impl From<BeliefError> for StoreError {
    fn from(e: BeliefError) -> Self {
        StoreError::Belief(Box::new(e))
    }
}

impl From<RepError> for StoreError {
    fn from(e: RepError) -> Self {
        StoreError::Rep(Box::new(e))
    }
}

impl From<PromptConfigError> for StoreError {
    fn from(e: PromptConfigError) -> Self {
        StoreError::PromptConfig(Box::new(e))
    }
}

impl From<MemoryError> for StoreError {
    fn from(e: MemoryError) -> Self {
        StoreError::Memory(Box::new(e))
    }
}
