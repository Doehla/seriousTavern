//! MCP server host config (`mcp-servers.toml`; task 0011 T5).
//!
//! Opt-in registry of the game-domain MCP servers the harness may
//! spawn. Mirrors the models.toml pattern (llm/config.rs): layered
//! locate (CLI > `ST_` env > exe dir), missing file = all servers
//! disabled, invalid file = fatal at startup. Presence of a server
//! entry is the opt-in; there is no save-back (config is hand-edited).

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::cli::CliOverrides;

/// Default config file name, looked for beside the executable.
pub const MCP_CONFIG_FILE_NAME: &str = "mcp-servers.toml";

/// Env var overriding the config file location (below CLI flags).
pub const MCP_CONFIG_ENV: &str = "ST_MCP_CONFIG";

/// The 8 game domains served as standalone MCP servers. Unknown server
/// names in the config are parse errors — the `[roles]` precedent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McpDomain {
    Calendar,
    Rules,
    Characters,
    Edges,
    Orgs,
    Items,
    Narrative,
    Lore,
}

impl McpDomain {
    /// Stable lowercase handle used in config keys and error messages.
    /// Mirrors the serde naming; the exhaustive match makes adding a
    /// variant without a handle a compile error (the integration tests
    /// pin both sides to the same lowercase handles).
    pub fn key(&self) -> String {
        match self {
            Self::Calendar => "calendar",
            Self::Rules => "rules",
            Self::Characters => "characters",
            Self::Edges => "edges",
            Self::Orgs => "orgs",
            Self::Items => "items",
            Self::Narrative => "narrative",
            Self::Lore => "lore",
        }
        .to_string()
    }
}

/// serde default for `enabled`: an entry present in the config is an
/// opt-in, so it is enabled unless explicitly disabled.
fn default_enabled() -> bool {
    true
}

/// One configured MCP server entry.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerEntry {
    /// Whether the harness spawns this server (default: true).
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Binary path override (release escape hatch). The default locate
    /// — exe-dir sibling `mcp-<domain>` — is the spawn manager's job
    /// (T6); the config only carries the override.
    #[serde(default)]
    pub path: Option<PathBuf>,
}

/// Parsed `mcp-servers.toml`: the per-domain server registry. Presence
/// = opt-in per server; missing file = all disabled (the loader treats
/// `Io(NotFound)` as "disabled" at the call site).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct McpServersConfig {
    /// Configured servers, keyed by domain.
    pub servers: BTreeMap<McpDomain, McpServerEntry>,
}

/// Named errors for the MCP config layer (hand-rolled, per repo
/// convention — no thiserror). No serialize variant: there is no
/// save-back. The Io variant preserves the `io::Error` kind so the
/// caller can tell `NotFound` (missing = disabled) from other failures
/// (fatal), mirroring how main.rs consumes `LlmConfigError`.
#[derive(Debug)]
pub enum McpConfigError {
    /// Filesystem failure reading the config file.
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// TOML parse failure (syntax, unknown field, unknown server name).
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
    /// Structural validation failure with a field path.
    Validation { field: String, message: String },
}

impl fmt::Display for McpConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(f, "mcp config file {}: {source}", path.display())
            }
            Self::Parse { path, source } => {
                write!(f, "parsing {}: {source}", path.display())
            }
            Self::Validation { field, message } => {
                write!(f, "invalid mcp config at {field}: {message}")
            }
        }
    }
}

impl std::error::Error for McpConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Parse { source, .. } => Some(source),
            Self::Validation { .. } => None,
        }
    }
}

impl McpServersConfig {
    /// Resolve the config file location with layered precedence:
    /// CLI `--mcp-config` > env `ST_MCP_CONFIG` > `mcp-servers.toml`
    /// beside the executable. The env closure is injected so tests can
    /// supply variables without touching the process environment
    /// (mirrors `LlmConfig::locate`).
    pub fn locate(
        cli: &CliOverrides,
        env: &dyn Fn(&str) -> Result<String, std::env::VarError>,
    ) -> PathBuf {
        if let Some(path) = &cli.mcp_config {
            return path.clone();
        }
        if let Ok(value) = env(MCP_CONFIG_ENV)
            && !value.trim().is_empty()
        {
            return PathBuf::from(value.trim());
        }
        let dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|p| p.to_path_buf()))
            .unwrap_or_default();
        dir.join(MCP_CONFIG_FILE_NAME)
    }

    /// Read + parse + validate the config file at `path`.
    pub fn load(path: &Path) -> Result<Self, McpConfigError> {
        let contents = std::fs::read_to_string(path).map_err(|source| McpConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let config: Self = toml::from_str(&contents).map_err(|source| McpConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
        config.validate()?;
        Ok(config)
    }

    /// Structural validation (T5 scope: shape only — OQ-3 adjudicated,
    /// no store-existence checks here). Rule: a per-entry `path`
    /// override, if present, must be absolute — relative paths resolve
    /// unpredictably against a spawned child's working directory (the
    /// default exe-dir-sibling locate is T6's concern, and always
    /// absolute by construction).
    pub fn validate(&self) -> Result<(), McpConfigError> {
        for (domain, entry) in &self.servers {
            if let Some(path) = &entry.path
                && !path.is_absolute()
            {
                return Err(McpConfigError::Validation {
                    field: format!("servers.{}.path", domain.key()),
                    message: format!("must be an absolute path, got {:?}", path),
                });
            }
        }
        Ok(())
    }
}
