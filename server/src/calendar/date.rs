//! §3.4 module-relative date types (`Date`, `Ymd`): re-exported from the
//! shared crate (task 0015-T0b). The former read-side duplication is gone
//! — `serious-tavern-shared` is the single source. This shim keeps every
//! `crate::calendar::date::...` path stable (code_rust.md re-export
//! rule).

pub use serious_tavern_shared::calendar::{Date, Ymd};
