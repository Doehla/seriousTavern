# MCP servers

The game-domain MCP servers: eight standalone [Model Context
Protocol](https://modelcontextprotocol.io) binaries, one per game domain,
plus the shared `common` library crate they all build on.

Each server exposes its domain's **read-only fetch tools** (pure queries
over the campaign store — no side effects) and is served over **stdio**
using [`rmcp`](https://crates.io/crates/rmcp). The harness spawns
configured servers as child processes at startup; any MCP-compatible
client can also drive them directly (see
[Using the servers outside the harness](#using-the-servers-outside-the-harness)).

Servers are **opt-in and mix-and-match**: enable only the domains you
want. Nothing spawns unless you configure it.

## The servers

| Crate directory | Binary         | Domain     | Tools                                        |
| --------------- | -------------- | ---------- | -------------------------------------------- |
| `calendar/`     | `mcp-calendar` | Calendar   | `calendar_read_date`, `event_list_for_day`, `event_history_query`, `event_schedule_inspect` |
| `rules/`        | `mcp-rules`    | Rules      | `rule_fetch_applicable`                      |
| `characters/`   | `mcp-characters` | Characters | `char_query`, `tracker_read`               |
| `edges/`        | `mcp-edges`    | Edges      | `edge_query`                                 |
| `orgs/`         | `mcp-orgs`     | Orgs       | `org_query`                                  |
| `items/`        | `mcp-items`    | Items      | `inventory_query`                            |
| `narrative/`    | `mcp-narrative` | Narrative  | `arc_query`, `thread_query`, `belief_query`, `rep_query` |
| `lore/`         | `mcp-lore`     | Lore       | `lore_query`                                 |

That is the complete 15-tool catalog; the order and exact names are
pinned by a test in `common/src/lib.rs` (the 15-name invariant) — renames
must track the catalog.

The shared library crate `common/` (`mcp-common`) holds the query
implementations, the tool catalogs, the `McpError` seam, and the
read-only store view (`ReadOnlyStore`) they query over. It never depends
on the server crate, so the server binaries stay standalone.

## Building

The `mcp/*` crates are workspace members (root `Cargo.toml`), so a
normal workspace build produces every binary:

```sh
cargo build --release                 # builds everything, incl. mcp-* binaries
cargo build --release -p mcp-calendar # or one server
```

Binaries land in the repo-root `target/release/` (e.g.
`target/release/mcp-calendar`).

## The binary contract

Every server takes exactly one argument:

```text
mcp-<domain> --store <path>
```

- `--store` is **required**: the campaign store file (doltlite) to serve
  read-only. The server opens it read-only and fails fast if it cannot.
- The server speaks MCP over **stdio** (stdout = protocol frames,
  stderr = logs) and runs until its stdin closes or it is killed.
- Unknown arguments are errors; there are no other flags.

## Wiring the servers into the harness

The harness reads an opt-in registry, `mcp-servers.toml`.

### Locating the config file

Resolution precedence (highest first):

1. CLI flag `--mcp-config <path>`
2. Environment variable `ST_MCP_CONFIG`
3. `mcp-servers.toml` beside the harness executable

A **missing** file means all servers disabled (no spawn, zero behavior
change). An **invalid** file (bad TOML, unknown server name, unknown
field) is fatal at startup — exit code 2.

### Config format

```toml
# Enable a server with defaults: the harness spawns
# `mcp-<domain>` from beside its own executable.
[servers.calendar]

# Opt a server out without deleting the entry:
[servers.lore]
enabled = false

# Override the binary location (release escape hatch). The path, when
# present, MUST be absolute — relative paths resolve unpredictably
# against a spawned child's working directory.
[servers.rules]
path = "/opt/serious-tavern/mcp-rules"
```

Rules:

- Server keys are the eight lowercase domain names: `calendar`, `rules`,
  `characters`, `edges`, `orgs`, `items`, `narrative`, `lore`. Unknown
  names are parse errors.
- An entry's **presence is the opt-in**; `enabled` defaults to `true`.
- `path` overrides where the harness finds the binary. The default
  locate is the exe-dir sibling: `mcp-<domain>` beside the harness
  executable.

### What the harness does at startup

1. Loads the config (fatal on invalid; "all disabled" on missing).
2. Spawns every **enabled** server as `mcp-<domain> --store <store>` —
   but only when a store path is configured for the harness itself
   (CLI `--store` > env `ST_STORE_PATH`; with no store path, configured
   servers are logged and not spawned).
3. Runs the MCP `initialize` handshake against each child (bounded).
4. Logs the outcome, e.g. `mcp: spawned 3 of 3 configured server(s)`.

Spawning is **best effort**: per-server failures are logged to stderr and
never fatal — healthy children keep running, and the harness's own exit
codes are unchanged. Children are torn down gracefully when the harness
shuts down.

### Verifying

Run a server by hand to smoke-test the binary and store:

```sh
./target/release/mcp-calendar --store /path/to/campaign.doltlite
```

It will sit waiting for MCP frames on stdin (that is correct behavior —
stdio servers are driven by a client, not a terminal). Each crate also
carries a stdio e2e test that spawns the real binary, and the harness
prints spawn results at startup; check those logs when a server seems
missing.

## Using the servers outside the harness

Because the servers are standard stdio MCP servers, any MCP client can
use them directly — launch the binary with `--store <path>` and speak
MCP over its stdin/stdout. This is how you can attach individual domain
servers to an external agent or model tooling without the harness at
all: pick the domains you want, point the client at the binaries, and
the model gets that domain's read-only fetch tools.

## Current state of model-facing wiring (in the harness)

The harness-side seam is complete but intentionally **not yet exposed to
models**: `McpServerManager` (in `server/src/mcp/manager.rs`) lists
tools (`list_all_tools`) and dispatches calls (`call_tool`) in-process,
and the manager is held for the process lifetime — but there is no HTTP
route or agent loop consuming it yet (task 0011 was seam-only by design).
To make the tools reachable by a model through the harness, the next
step is exposing that seam (e.g. an HTTP endpoint that lists/aggregates
the children's tools and forwards `call_tool` dispatches) and wiring it
into the agent loop. Until then, the direct-stdio route above is the way
to use these servers with a model.