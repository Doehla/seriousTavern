//! Shared read-side modules (0011-T2), kept so this crate stays
//! self-contained (no server-crate dependency — the standalone MCP server
//! crates build on it alone). Task 0015-T0b migrated the read-side
//! duplication into `serious-tavern-shared`: visibility, the calendar
//! pure core (`calendar_core`), and the event types (`events`) are now
//! thin re-export shims + named leftovers (store-seam entanglement);
//! `chronicle`/`manifest` are recorded full leftovers; `ids` is the
//! task-0015-T0 grammar shim; `search`/`steer` are mcp-local read
//! surfaces.

pub mod calendar_core;
pub mod chronicle;
pub mod events;
pub mod ids;
pub mod manifest;
pub mod search;
pub mod steer;
pub mod visibility;
