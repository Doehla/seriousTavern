//! §1.6 visibility layer: re-exported from the shared crate (task
//! 0015-T0b). The former read-side duplication is gone —
//! `serious-tavern-shared` is the single source. This shim keeps every
//! `crate::shared::visibility::...` path stable (0011 self-containedness:
//! mcp still never depends on the server crate).

pub use serious_tavern_shared::visibility::Visibility;
