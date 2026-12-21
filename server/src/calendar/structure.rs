//! §3.4 calendar structure declarations (`CalendarStructure` + the decl
//! types): re-exported from the shared crate (task 0015-T0b). The former
//! read-side duplication is gone — `serious-tavern-shared` is the single
//! source. This shim keeps every `crate::calendar::structure::...` path
//! stable (code_rust.md re-export rule).

pub use serious_tavern_shared::calendar::{CalendarStructure, EpochDecl, FestivalDecl, MonthDecl};
