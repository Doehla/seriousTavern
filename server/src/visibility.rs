//! Visibility layer (§1.6): re-exported from the shared crate (task
//! 0015-T0b). The former read-side duplication of the visibility tag is
//! gone — `serious-tavern-shared` is the single source. This shim keeps
//! every `crate::visibility::...` path stable (code_rust.md re-export
//! rule; `server/tests/` pins `serious_tavern::visibility::Visibility`).

pub use serious_tavern_shared::visibility::Visibility;
