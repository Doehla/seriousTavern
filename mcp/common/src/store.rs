//! [`ReadOnlyStore`]: the read-only store view the MCP query paths run
//! over (0011-T2) — hardcoded `READ_ONLY` open, no DDL convergence, no
//! write surface. The harness owns the only writable [`Store`](the
//! server crate's); MCP servers see last-committed state only.

use std::fmt;
use std::path::Path;

use doltlite::{Connection, OpenFlags, Value};

/// Read-only store failure mode — message-only mapping (the server
/// store's `StoreError::Sql` convention: engine message preserved for
/// diagnostics, no code suffix).
#[derive(Debug)]
pub enum StoreError {
    /// SQL/engine failure (message preserved for diagnostics).
    Sql(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Sql(msg) => write!(f, "sql error: {msg}"),
        }
    }
}

impl std::error::Error for StoreError {}

/// A read-only view over a campaign store file.
///
/// The open hardcodes doltlite's `OpenFlags::READ_ONLY` plus the same
/// busy timeout the writer uses (cross-process guard mirroring the
/// server's `Store::connect`); there is no DDL convergence step and no
/// write method — writes at the engine level fail fast (`readonly
/// database`), and a missing path is a named error (no `CREATE` flag by
/// design). Readers never contend with the writer: snapshot-isolated
/// queries see each new commit on the next autocommit read (0011 spike).
pub struct ReadOnlyStore {
    conn: Connection,
}

impl ReadOnlyStore {
    /// Open the store file at `path` read-only. Fails with a named error
    /// (leaving the filesystem untouched) when the path does not exist —
    /// the store must already have been created by the writer.
    pub fn open(path: &Path) -> Result<ReadOnlyStore, StoreError> {
        let conn = Connection::open_with_flags(path, OpenFlags::READ_ONLY)
            .map_err(|e| StoreError::Sql(e.message))?;
        conn.busy_timeout(5_000)
            .map_err(|e| StoreError::Sql(e.message))?;
        Ok(ReadOnlyStore { conn })
    }

    /// Read-only passthrough: one SELECT with bound params. The only
    /// query channel — the view exposes no write surface.
    pub fn query(&self, sql: &str, params: &[Value]) -> Result<Vec<doltlite::Row>, StoreError> {
        self.conn
            .query(sql, params)
            .map_err(|e| StoreError::Sql(e.message))
    }

    /// The underlying connection — read-only by construction (the engine
    /// refuses writes). Exposed so tests can prove write rejection at the
    /// engine level and future transports can run dolt-specific reads.
    pub fn connection(&self) -> &Connection {
        &self.conn
    }
}
