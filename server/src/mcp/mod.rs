//! Harness MCP host seam (task 0011).
//!
//! - [`config`]: the `mcp-servers.toml` loader — opt-in per-domain
//!   server registry; load/validate + file discovery. The spawn
//!   manager (T6) consumes the resolved config; no spawning yet.

pub mod config;

pub use config::{
    MCP_CONFIG_ENV, MCP_CONFIG_FILE_NAME, McpConfigError, McpDomain, McpServerEntry,
    McpServersConfig,
};
