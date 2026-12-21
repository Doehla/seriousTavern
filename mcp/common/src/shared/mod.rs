//! Shared read-side duplications of the server crate's pure/domain
//! helpers (0011-T2): the §1.6 visibility layer,
//! the §1.5 chronicle read surface, and the manifest read. Duplicated
//! minimally so this crate stays self-contained (no server-crate
//! dependency — the standalone MCP server crates build on it alone).
//! Message-construction sites are byte-identical to the server's.

pub mod calendar_core;
pub mod chronicle;
pub mod events;
pub mod ids;
pub mod manifest;
pub mod search;
pub mod steer;
pub mod visibility;
