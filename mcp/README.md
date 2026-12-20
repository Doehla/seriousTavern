# MCP servers

The game-domain MCP servers: eight standalone [Model Context
Protocol](https://modelcontextprotocol.io) binaries, one per game domain,
plus the shared `common` library crate they all build on.

Each server exposes its domain's **read-only fetch tools** (pure queries
over the campaign store — no side effects) and is served over **stdio**
using [`rmcp`](https://crates.io/crates/rmcp). External MCP clients
launch the servers directly (see [Using the servers](#using-the-servers));
the harness hosts no MCP servers.

Servers are **mix-and-match**: run only the domains you want — each is
an independent binary wired through your MCP client's configuration.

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

## Using the servers

There is no harness registry and no hosting: any external MCP client
launches each server directly over stdio, per the binary contract above.
Pick the domains you want, point your client's MCP configuration at the
binaries, and the model gets those domains' read-only fetch tools.

- The campaign store is opened **READ-ONLY** (`ReadOnlyStore` in
  `mcp/common`), so the harness/writer keeps single-writer ownership —
  MCP servers never write the store.
- Each server is a plain stdio process owned by its client: it dies with
  its client, not with the harness (the harness never launches it).

To smoke-test a binary and store by hand:

```sh
./target/release/mcp-calendar --store /path/to/campaign.doltlite
```

It will sit waiting for MCP frames on stdin (that is correct behavior —
stdio servers are driven by a client, not a terminal). Each crate also
carries a stdio e2e test that spawns the real binary.

## Current state of model-facing wiring

Models attach to the binaries through their MCP client configuration —
the direct-stdio route above is the way these servers reach a model.
The harness hosts no agent loop and no MCP seam: task 0014 removed the
in-harness tool path, and a story-driven one is re-planned under task
0013.