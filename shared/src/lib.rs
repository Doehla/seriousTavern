//! `serious-tavern-shared` — code shared by the server crate and the MCP
//! crates (task 0015): the §1.2 id grammar and canonical JSON-Schema id
//! pattern constants (ids), the canonical store DDL (schema), and the
//! read-side modules migrated out of both trees (calendar, events,
//! visibility). Dependency direction: server → shared ← mcp/common;
//! `mcp` never depends on the server crate (0011 invariant,
//! docs/architecture.md).

pub mod calendar;
pub mod events;
pub mod ids;
pub mod schema;
pub mod visibility;
