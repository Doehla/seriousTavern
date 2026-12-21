//! [`ItemError`]: the named item-catalog/owned-inventory failure modes
//! (§4.4/§1.2/§3.3). Hand-rolled enum + Display + `std::error::Error` +
//! conversions (orgs/error.rs convention; minimal-deps house rule — no
//! thiserror). Every variant names the offending raw id/string verbatim
//! so callers (and tests) never string-match blindly.

use std::fmt;

use crate::ids::IdError;
use crate::store::StoreError;
use crate::tombstone::TombstoneError;

/// Why an item operation was refused — named reasons with deterministic
/// Display.
#[derive(Debug)]
pub enum ItemError {
    /// The store layer failed.
    Store(StoreError),
    /// Id machinery failed — including the tombstone layer's id errors
    /// (orgs `OrgError::Id` precedent).
    Id(IdError),
    /// An id text (from stored data) failed [`crate::ids::EntityId::parse`].
    MalformedId { raw: String },
    /// An item id's domain segment is not `item` (§4.4/§1.2).
    BadDomain { raw: String },
    /// An item id's kind segment disagrees with the table's id-prefix
    /// encoding (§4.4: catalog ids are `item.catalog.*`, owned ids are
    /// `item.owned.*` — characters/rules `check_entry_id` precedent).
    BadKind { raw: String },
    /// A create-time catalog `name` was the empty string (§4.4: every
    /// catalog entry carries a human-readable name; presence is enforced
    /// by the non-`Option` parameter + `NOT NULL` DDL, non-emptiness at
    /// runtime — checked FIRST in the create validation chain; T2
    /// NIT-1 lesson).
    EmptyName { id: String },
    /// A catalog id was assigned twice (PK collision, named up front).
    DuplicateCatalog { id: String },
    /// An owned id was assigned twice (PK collision, named up front).
    DuplicateOwned { id: String },
    /// An owned `catalog_ref` is not an `item.catalog.*` id OR does not
    /// resolve to a LIVE `item_catalog` row (§4.4/D1). SINGLE named
    /// error for both refusal cases (orgs `UnknownArchetype` precedent —
    /// a wrong-prefix ref can never resolve either).
    UnknownCatalogRef { id: String, catalog_ref: String },
    /// An owned `owner_id` is not a `char.*`/`org.*` id resolving to a
    /// LIVE character/org row (§4.4/D1 cross-module live lookups).
    /// SINGLE named error for both refusal cases (orgs
    /// `UnknownCharMember` precedent — a wrong-domain ref can never
    /// resolve either).
    UnknownOwner { id: String, owner: String },
    /// An owned `scope_ref` is not a `scope.*` id (§3.3; edges
    /// `BadScopeRef` precedent).
    BadScopeRef { raw: String },
    /// An owned `scope_ref` does not resolve to a LIVE scope instance
    /// (§3.3; edges `UnknownScopeRef` precedent).
    UnknownScopeRef { id: String, scope_ref: String },
    /// An owned `qty` is negative (§4.4/D1: integer ≥ 0 — 0 is valid
    /// data, an empty stack; negative refuses; integer-ness is
    /// type-enforced by `i64`).
    BadQty { raw: String },
    /// A catalog `resclass_ref` is not a `resclass.*` id (§4.4/D1:
    /// grammar-only seam — `resclass` is a registry-only domain with no
    /// record table at T5, like `pred`; the existence gate lands with
    /// the resclass tables, so only the domain grammar is checked).
    /// Deviation from the brief's expected variant list: the brief
    /// omits it, but D5.3 requires a NAMED refusal of non-`resclass`
    /// `resclass_ref` domains.
    BadResclassRef { raw: String },
    /// A write/update/retire targeted a catalog row that does not exist.
    UnknownCatalogItem { id: String },
    /// A write/update/retire targeted an owned row that does not exist.
    UnknownOwnedItem { id: String },
    /// An update call carried no changed field (edges `NoChange`
    /// precedent — named refusal, not a silent no-op).
    NoChange { id: String },
    /// An update targeted a baseline (immutable) catalog row — baseline
    /// entries are content; edits go through the §9 pipeline proposal
    /// lifecycle (Phase 5+), never direct updates (§4.4; orgs
    /// `ImmutableBaseline` precedent).
    ImmutableBaseline { id: String },
    /// A stored `provenance` cell is not `baseline`/`campaign`
    /// (corrupt row — loud refusal, raw-seed precedent).
    BadProvenance { raw: String },
    /// A stored `properties` cell is not valid JSON (corrupt row —
    /// loud refusal, raw-seed precedent; parse-strict per the
    /// characters JSON-blob pattern).
    BadProperties { raw: String },
}

impl fmt::Display for ItemError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(e) => write!(f, "store error: {e}"),
            Self::Id(e) => write!(f, "id error: {e}"),
            Self::MalformedId { raw } => write!(f, "malformed item id `{raw}`"),
            Self::BadDomain { raw } => {
                write!(f, "item id `{raw}`: domain segment must be `item`")
            }
            Self::BadKind { raw } => write!(
                f,
                "item `{raw}`: kind must be `catalog` (catalog entry) or \
                 `owned` (owned inventory)"
            ),
            Self::EmptyName { id } => {
                write!(f, "catalog item `{id}`: name must not be empty")
            }
            Self::DuplicateCatalog { id } => {
                write!(f, "catalog item `{id}` already exists")
            }
            Self::DuplicateOwned { id } => {
                write!(f, "owned item `{id}` already exists")
            }
            Self::UnknownCatalogRef { id, catalog_ref } => write!(
                f,
                "owned item `{id}` references unknown catalog item \
                 `{catalog_ref}` (must be an `item.catalog.*` id resolving \
                 to a live catalog row)"
            ),
            Self::UnknownOwner { id, owner } => write!(
                f,
                "owned item `{id}` references unknown owner `{owner}` \
                 (must be a live `char.*` or `org.*` id)"
            ),
            Self::BadScopeRef { raw } => {
                write!(f, "scope ref `{raw}`: domain segment must be `scope`")
            }
            Self::UnknownScopeRef { id, scope_ref } => write!(
                f,
                "owned item `{id}` references unknown scope instance `{scope_ref}`"
            ),
            Self::BadQty { raw } => {
                write!(f, "invalid item qty `{raw}`: expected an integer >= 0")
            }
            Self::BadResclassRef { raw } => {
                write!(f, "resclass ref `{raw}`: domain segment must be `resclass`")
            }
            Self::UnknownCatalogItem { id } => {
                write!(f, "unknown catalog item `{id}`")
            }
            Self::UnknownOwnedItem { id } => {
                write!(f, "unknown owned item `{id}`")
            }
            Self::NoChange { id } => {
                write!(f, "item `{id}`: update carried no changed field")
            }
            Self::ImmutableBaseline { id } => {
                write!(f, "catalog item `{id}` is baseline content: immutable")
            }
            Self::BadProvenance { raw } => {
                write!(
                    f,
                    "invalid item provenance `{raw}`: expected `baseline` or `campaign`"
                )
            }
            Self::BadProperties { raw } => {
                write!(f, "invalid item properties `{raw}`")
            }
        }
    }
}

impl std::error::Error for ItemError {}

impl From<StoreError> for ItemError {
    fn from(e: StoreError) -> Self {
        ItemError::Store(e)
    }
}

impl From<IdError> for ItemError {
    fn from(e: IdError) -> Self {
        ItemError::Id(e)
    }
}

impl From<TombstoneError> for ItemError {
    fn from(e: TombstoneError) -> Self {
        match e {
            TombstoneError::Store(e) => ItemError::Store(e),
            TombstoneError::Id(e) => ItemError::Id(e),
        }
    }
}
