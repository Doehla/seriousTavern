//! Harness MCP host seam (task 0011).
//!
//! - [`config`]: the `mcp-servers.toml` loader — opt-in per-domain
//!   server registry; load/validate + file discovery. The spawn
//!   manager consumes the resolved config.
//! - [`manager`]: the T6 spawn seam — spawns the configured servers as
//!   child processes (`mcp-<domain> --store <path>`), runs the MCP
//!   initialize handshake, and exposes the aggregated tool listing +
//!   call-dispatch passthrough. Children die with the harness.

pub mod config;
pub mod manager;

pub use config::{
    MCP_CONFIG_ENV, MCP_CONFIG_FILE_NAME, McpConfigError, McpDomain, McpServerEntry,
    McpServersConfig,
};
pub use manager::{McpManagerError, McpServerManager, McpSpawnError, RunningChild, ToolListing};
