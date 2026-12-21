//! Store schema DDL - single-source (task 0015-T0c).
//!
//! Every `CREATE TABLE` / `CREATE INDEX` statement the project applies is
//! declared EXACTLY ONCE here - inside a per-statement `macro_rules!`
//! literal aliased by a primitive const (`<table>_TABLE` /
//! `<index>_INDEX`, no trailing `;`) - with the historical server group
//! consts (`*_TABLE_DDL`) assembled from them at compile time.
//! (`concat!` accepts literals only, hence the macro layer; see ddl.rs.)
//!
//! Dependency direction: server -> shared <- mcp/common
//! (docs/architecture.md). The server is the single writer - its 21 DAL
//! DDL consts are re-export shims of the group consts below (call sites
//! unchanged); the MCP crates consume the schema read-only (mcp/common
//! test support seeds `FULL_DDL`). `mcp` never depends on the server
//! crate. No new dependencies: pure `&str` consts, `macro_rules!`
//! literals, and `concat!`.
//!
//! Invariants the whole convergence model rests on (task 0006 OQ-2 ruling
//! B): every statement is `IF NOT EXISTS`, and the server re-runs the
//! full ensure chain on every create AND open, so store files created
//! before a table/index existed converge without a migration framework.
//! The `chronicle_day_scope_type` index is deliberately referenced twice
//! by the server group layer (bootstrap batch + `CHRONICLE_INDEX_DDL`
//! convergence re-run) - ONE primitive const, two use sites, no duplicate
//! text.
//!
//! Canonical application order = the server's store open order
//! (`ddl::APPLICATION_ORDER`); zero FOREIGN KEY constraints exist and
//! every statement is idempotent, so order is semantically inert today
//! but FK-safe if FKs are ever introduced. `FULL_DDL` flattens that
//! order for the readers' single `execute_batch` seed.

mod ddl;
pub use ddl::*;

#[cfg(test)]
mod tests;
