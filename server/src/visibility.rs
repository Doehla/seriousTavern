//! Visibility layer (§1.6): the cross-cutting visibility tag shared by
//! chronicle events and (future) entity records.
//!
//! Model:
//!
//! * Every record carries a [`Visibility`] tag — GM-only vs player-facing.
//!   **Nothing is secret by omission** (§1.1): hidden content is present
//!   and tagged, never absent — the layer FILTERS, it never deletes.
//! * Consumers (hidden events, secret lore, belief disclosure, post-tick
//!   reports — §5, §7.1) filter derived state and reports through the tag
//!   rather than storing parallel secret copies.
//! * Declaration order IS the restriction order: `Gm < Player`. The
//!   derived [`Ord`] backs the audience-ceiling semantics
//!   ([`Visibility::visible_to_audience`], and the chronicle query
//!   filter's `visibility >= ?` clause).
//!
//! Error-free by design: [`Visibility::parse`] returns [`Option`]; callers
//! own strictness (chronicle maps `None` to its `InvalidVisibility`).

use serde::{Deserialize, Serialize};

/// Visibility tier (§1.6): what a record is allowed to surface to.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    /// Game-master only.
    Gm,
    /// Player-facing.
    Player,
}

impl Visibility {
    /// Parse the stored TEXT form — the bare lowercase form written by
    /// [`Visibility::as_text`] (NOT JSON-quoted). `None` for unknown
    /// strings; the shared layer carries no error type (see module docs).
    pub fn parse(raw: &str) -> Option<Visibility> {
        match raw {
            "gm" => Some(Visibility::Gm),
            "player" => Some(Visibility::Player),
            _ => None,
        }
    }

    /// The stored TEXT form (bare lowercase; matches the serde rename).
    /// INVARIANT: the TEXT forms must sort in the same order as the enum
    /// (`"gm" < "player"`) — the chronicle query filter compares them with
    /// SQL `visibility >= ?`, which relies on this ordering.
    pub fn as_text(self) -> &'static str {
        match self {
            Visibility::Gm => "gm",
            Visibility::Player => "player",
        }
    }

    /// THE visibility predicate (§1.6 consumers): this record's tag is
    /// visible to `audience` iff it is at least as public as the audience
    /// (`self >= audience` under the `Gm < Player` restriction order).
    /// Player audience sees player-facing records only; GM sees all.
    pub fn visible_to_audience(self, audience: Visibility) -> bool {
        self >= audience
    }
}
