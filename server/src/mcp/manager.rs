//! Harness MCP spawn + client seam (task 0011 T6).
//!
//! Spawns the configured game-domain MCP servers as child processes
//! (`mcp-<domain> --store <store-path>`), runs the MCP `initialize`
//! handshake, and exposes the aggregated tool seam:
//!
//! - [`McpServerManager::start`] — best-effort spawn: collects ALL
//!   per-server failures as named errors and keeps healthy children
//!   running (start never aborts; exit codes unchanged).
//! - [`McpServerManager::list_all_tools`] — per-child single-page
//!   listing, concat + domain-tagged; FAIL-FAST on the first per-child
//!   error (the best-effort adjudication was start-only — see the
//!   design block in the task doc).
//! - [`McpServerManager::call_tool`] — dispatch passthrough: the
//!   child's `CallToolResult` (isError + content) is returned VERBATIM;
//!   only transport/protocol failures become domain-tagged harness
//!   errors.
//!
//! Teardown is pure Drop: dropping the manager drops each
//! `RunningService`, whose Drop chain closes the transport and
//! gracefully shuts the child down (the rmcp #1653 child-shutdown fix
//! — why 3.16.0 is pinned). No manual kill code.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rmcp::model::{CallToolRequestParams, CallToolResult, Tool};
use rmcp::service::{ClientInitializeError, RunningService};
use rmcp::transport::TokioChildProcess;
use rmcp::{RoleClient, ServiceError, serve_client};

use crate::mcp::config::{McpDomain, McpServerEntry};

/// Spawn-handshake guard: rmcp's `serve_client` waits unboundedly, so
/// each `initialize` is wrapped in this timeout; on expiry the future
/// (and the transport) drops, tearing the child down. DELIBERATELY
/// UNTTESTED — a hanging fake would add wall-clock dependence; the
/// fakes respond immediately so it never fires in tests (accepted
/// limitation, design block 0011-T6).
const INIT_TIMEOUT: Duration = Duration::from_secs(5);

/// One spawned + initialized MCP server child.
pub struct RunningChild {
    domain: McpDomain,
    service: RunningService<RoleClient, ()>,
}

impl RunningChild {
    /// Wrap an already-connected child service. The production path
    /// spawns through [`McpServerManager::start`]; this constructor is
    /// the test seam for in-process fakes (a duplex transport cannot go
    /// through `TokioChildProcess`).
    pub fn new(domain: McpDomain, service: RunningService<RoleClient, ()>) -> Self {
        Self { domain, service }
    }

    /// The domain this child serves.
    pub fn domain(&self) -> McpDomain {
        self.domain
    }
}

/// Named spawn failures (hand-rolled, per repo convention — no
/// thiserror). Best-effort start collects these per server and keeps
/// going; they are never fatal (exit codes unchanged).
#[derive(Debug)]
pub enum McpSpawnError {
    /// The located binary is not a file (the default locate missed, or
    /// a `path` override points nowhere).
    BinaryMissing { domain: McpDomain, path: PathBuf },
    /// `TokioChildProcess::new` failed (exec-level failure).
    SpawnFailed {
        domain: McpDomain,
        source: std::io::Error,
    },
    /// The MCP `initialize` handshake failed.
    InitFailed {
        domain: McpDomain,
        // Boxed: ClientInitializeError is ~400B — inline it would
        // dwarf the other variants (clippy result_large_err).
        source: Box<ClientInitializeError>,
    },
    /// The `initialize` handshake exceeded [`INIT_TIMEOUT`].
    InitTimeout { domain: McpDomain },
}

impl fmt::Display for McpSpawnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BinaryMissing { domain, path } => write!(
                f,
                "mcp {}: binary not found at {}",
                domain.key(),
                path.display()
            ),
            Self::SpawnFailed { domain, source } => {
                write!(f, "mcp {}: spawn failed: {source}", domain.key())
            }
            Self::InitFailed { domain, source } => {
                write!(f, "mcp {}: initialize failed: {source}", domain.key())
            }
            Self::InitTimeout { domain } => write!(
                f,
                "mcp {}: initialize timed out after {}s",
                domain.key(),
                INIT_TIMEOUT.as_secs()
            ),
        }
    }
}

impl std::error::Error for McpSpawnError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::BinaryMissing { .. } => None,
            Self::SpawnFailed { source, .. } => Some(source),
            Self::InitFailed { source, .. } => Some(source),
            Self::InitTimeout { .. } => None,
        }
    }
}

/// Named errors on the aggregated-tool seam. Unknown domains (no child)
/// are harness errors; unknown TOOLS are not — the child answers with
/// its own is_error text, which passes through verbatim.
#[derive(Debug)]
pub enum McpManagerError {
    /// No child is running for the domain.
    UnknownDomain { domain: McpDomain },
    /// The child's `tools/list` failed (transport/protocol).
    ListFailed {
        domain: McpDomain,
        source: ServiceError,
    },
    /// The child's `tools/call` transport failed (transport/protocol).
    CallFailed {
        domain: McpDomain,
        source: ServiceError,
    },
}

impl fmt::Display for McpManagerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownDomain { domain } => {
                write!(f, "mcp {}: no running server", domain.key())
            }
            Self::ListFailed { domain, source } => {
                write!(f, "mcp {}: tool listing failed: {source}", domain.key())
            }
            Self::CallFailed { domain, source } => {
                write!(f, "mcp {}: tool call failed: {source}", domain.key())
            }
        }
    }
}

impl std::error::Error for McpManagerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::UnknownDomain { .. } => None,
            Self::ListFailed { source, .. } => Some(source),
            Self::CallFailed { source, .. } => Some(source),
        }
    }
}

/// One tool in the aggregated listing, tagged with the domain that
/// serves it. `Tool` is rmcp's type (non_exhaustive; read-only here).
#[derive(Debug, Clone)]
pub struct ToolListing {
    pub domain: McpDomain,
    pub tool: Tool,
}

/// The harness MCP host: the running children + the aggregated seam.
/// Owned by main.rs for the process lifetime (no HTTP route yet);
/// dropping it tears the children down through rmcp's Drop chain
/// (graceful, bounded per child).
pub struct McpServerManager {
    children: Vec<RunningChild>,
}

impl McpServerManager {
    /// Best-effort spawn of the configured servers.
    ///
    /// Store path absent => NO spawn (T5: absent => disabled; zero
    /// behavior change preserved) — the manager starts empty.
    /// Otherwise every enabled entry is spawned in order; per-server
    /// failures are COLLECTED (named, domain-tagged) and healthy
    /// children keep running — start never aborts.
    pub async fn start(
        entries: &BTreeMap<McpDomain, McpServerEntry>,
        store_path: Option<&Path>,
    ) -> (Self, Vec<McpSpawnError>) {
        let mut manager = Self::with_children(Vec::new());
        let mut errors = Vec::new();
        let Some(store_path) = store_path else {
            return (manager, errors);
        };
        for (domain, entry) in entries {
            if !entry.enabled {
                continue;
            }
            match spawn_child(*domain, entry, store_path).await {
                Ok(child) => manager.children.push(child),
                // Best effort: keep healthy children, report all
                // failures to the caller (which logs them).
                Err(err) => errors.push(err),
            }
        }
        (manager, errors)
    }

    /// Build a manager from already-connected children. The test seam
    /// for in-process fakes: a duplex transport bypasses
    /// `TokioChildProcess`, so the connected service is injected here
    /// instead of spawned.
    pub fn with_children(children: Vec<RunningChild>) -> Self {
        Self { children }
    }

    /// Number of running children.
    pub fn child_count(&self) -> usize {
        self.children.len()
    }

    /// Aggregated tool listing across all children, domain-tagged.
    ///
    /// Per-child single page only (`None` params): the domain catalogs
    /// are small and fixed; cursor-following is an accepted limitation
    /// (design block 0011-T6). FAIL-FAST on the first per-child error:
    /// the best-effort adjudication was start-only — a listing error is
    /// reported as a named, domain-tagged error rather than silently
    /// dropping a server's tools.
    pub async fn list_all_tools(&self) -> Result<Vec<ToolListing>, McpManagerError> {
        let mut tools = Vec::new();
        for child in &self.children {
            let page = child.service.list_tools(None).await.map_err(|source| {
                McpManagerError::ListFailed {
                    domain: child.domain,
                    source,
                }
            })?;
            tools.extend(page.tools.into_iter().map(|tool| ToolListing {
                domain: child.domain,
                tool,
            }));
        }
        Ok(tools)
    }

    /// Call-dispatch passthrough to the child serving `domain`.
    ///
    /// The child's `CallToolResult` (isError + content byte-for-byte)
    /// is returned VERBATIM — children emit McpError Display text via
    /// `CallToolResult::error`, and rmcp never pre-validates arguments
    /// (`get_tool` unoverridden), which is what makes verbatim
    /// passthrough both possible and necessary. Only transport/protocol
    /// failures become domain-tagged harness errors; an unknown domain
    /// (no child) is a named harness error; an unknown TOOL is NOT a
    /// harness error — the child answers with its own is_error text.
    pub async fn call_tool(
        &self,
        domain: McpDomain,
        params: CallToolRequestParams,
    ) -> Result<CallToolResult, McpManagerError> {
        let child = self
            .children
            .iter()
            .find(|child| child.domain == domain)
            .ok_or_else(|| McpManagerError::UnknownDomain { domain })?;
        child
            .service
            .call_tool(params)
            .await
            .map_err(|source| McpManagerError::CallFailed { domain, source })
    }
}

/// Locate + spawn + initialize one child.
async fn spawn_child(
    domain: McpDomain,
    entry: &McpServerEntry,
    store_path: &Path,
) -> Result<RunningChild, McpSpawnError> {
    let bin = binary_path(domain, entry);
    if !bin.is_file() {
        return Err(McpSpawnError::BinaryMissing { domain, path: bin });
    }
    // The child contract (T3): `--store <path>` required; the child
    // opens the store READ-ONLY (a missing/invalid path exits the child
    // with a named error — which surfaces here as InitFailed).
    // tokio's Command (not std's): process-wrap wraps the tokio flavor.
    // Built as an owned value — `arg` returns `&mut Self`, and
    // `TokioChildProcess::new` takes the command by value.
    let mut command = tokio::process::Command::new(&bin);
    command.arg("--store").arg(store_path);
    let transport = TokioChildProcess::new(command)
        .map_err(|source| McpSpawnError::SpawnFailed { domain, source })?;
    // Default client lifecycle: the legacy initialize handshake with
    // LATEST as the preferred version; children answer the newest
    // handshake version (2025-11-25) and the client accepts it (pinned
    // by the real-child integration test, design block 0011-T6 — not
    // assumed).
    let service = match tokio::time::timeout(INIT_TIMEOUT, serve_client((), transport)).await {
        Ok(Ok(service)) => service,
        Ok(Err(source)) => {
            return Err(McpSpawnError::InitFailed {
                domain,
                source: Box::new(source),
            });
        }
        Err(_) => return Err(McpSpawnError::InitTimeout { domain }),
    };
    Ok(RunningChild::new(domain, service))
}

/// Binary locate (T5 OQ-1 rule): the entry's `path` override, else the
/// exe-dir sibling `mcp-<domain>`.
fn binary_path(domain: McpDomain, entry: &McpServerEntry) -> PathBuf {
    if let Some(path) = &entry.path {
        return path.clone();
    }
    let dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    dir.join(format!("mcp-{}", domain.key()))
}
