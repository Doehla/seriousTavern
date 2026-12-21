//! §1.2 id grammar: re-exported from the shared crate (task 0015-T0).
//! The former read-side duplication of the server's ids grammar is gone —
//! `serious-tavern-shared` is the single source. This shim keeps every
//! `crate::shared::ids::...` path stable (0011 self-containedness: mcp
//! still never depends on the server crate).

pub use serious_tavern_shared::ids::{ENTITY_ID_PATTERN, EntityId, IdError, MalformedReason};
