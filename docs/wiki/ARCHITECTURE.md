# Architecture

`tokensave-mcp` is a library. It has no `main`: a host calls into it to serve
MCP over stdio, to answer an agent hook, or to read the cross-project
registry.

## Modules

| Module | Purpose |
|---|---|
| `serve` | Stdio server startup: project resolution, server registry, run loop. See [Serving over stdio](SERVING.md). |
| `mcp::server` | `McpServer`: JSON-RPC dispatch, `initialize` instructions, `tools/list`, `tools/call`, resources. |
| `mcp::tools` | Tool definitions (`definitions.rs`), handlers (`handlers/`), savings accounting (`accounting.rs`). See [MCP Server and Tools](MCP-SERVER.md). |
| `mcp::transport` | JSON-RPC 2.0 message types and the stdio transport. |
| `mcp::roots` | Choosing a project from the client's `roots/list` answer. |
| `mcp::graph_scope` | `graph_root` / `graph_branch` selection and multi-root federation. |
| `mcp::fs_watch` | Opt-in filesystem watcher that feeds the incremental sync. |
| `mcp::index_completeness` | Tracks an automatic sync that declined to finish, so answers say the graph is partial. |
| `hooks` | `PreToolUse` decisions for Claude Code, Codex, Cursor, Kiro, Factory Droid, Antigravity and Pi. See [Agent Hooks](AGENT-HOOKS.md). |
| `global_db` | `~/.tokensave/global.db`: project registry, savings ledger, cost turns. See [Global Registry](GLOBAL-REGISTRY.md). |
| `vulnerability` | Dependency advisory triage against the call index. See [Vulnerability Report](VULNERABILITY-REPORT.md). |
| `host_services` | The `HostServices` trait and its offline default. See [Host Services](HOST-SERVICES.md). |

Engine modules (`db`, `graph`, `context`, `sync`, `tokensave`, `config` and
others) are re-exported from `tokensave-core` under their original paths, so
`tokensave_mcp::db` is the same module as `tokensave_core::db`. The crate also
exports `VERSION` and `index_needs_rebuild`, which decides from the schema
state whether a project must be fully reindexed on its first MCP call.

## Life of a tool call

```mermaid
sequenceDiagram
    participant Agent as MCP client
    participant Server as McpServer
    participant Scope as graph_scope / roots
    participant Core as tokensave-core
    participant Ledger as GlobalDb

    Agent->>Server: tools/call {name, arguments}
    Server->>Server: refuse a disabled area or a drifted selector-less tool
    Server->>Scope: resolve graph_root, graph_branch or client roots
    Scope-->>Server: one or more TokenSave graphs
    Server->>Core: staleness check (at most every 30 s), incremental sync
    Server->>Core: handle_* runs the query
    Core-->>Server: result
    Server-->>Agent: tool result (with partial-index notice when needed)
    Server-)Ledger: record savings in the background
```

## Where a change belongs

| Change | Repository |
|---|---|
| MCP server, tool definitions and handlers, `roots/list`, filesystem watcher | tokensave-mcp |
| Hook decisions, native-search fallback, per-agent hook responses | tokensave-mcp |
| Registry and savings ledger, vulnerability reachability report | tokensave-mcp |
| The `HostServices` contract | tokensave-mcp |
| Indexing, extraction, resolution, database layer, graph queries, context assembly | [tokensave-core](https://github.com/tokensave-dev/tokensave-core) |
| `tokensave` commands, installers, hook registration, receipts, the `HostServices` implementation, packaging | [tokensave-cli](https://github.com/tokensave-dev/tokensave-cli) |

Never patch engine logic here, even as a workaround: fix it in tokensave-core,
publish it, then bump the exact core version. This crate must not depend on
the CLI or assume the CLI is its only host. See
[AGENTS.md](../../AGENTS.md) for the full rules.
