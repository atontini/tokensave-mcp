# Serving over stdio

`serve::run` is the server startup shared by `tokensave serve` and the native
agent plugins.

```rust,ignore
use tokensave_mcp::serve::{self, DefaultServeHost, ServeOptions};

let result = serve::run(ServeOptions::default(), &DefaultServeHost).await;
// Exit instead of dropping the Tokio runtime.
std::process::exit(if result.is_ok() { 0 } else { 1 });
```

Call `run` inside a multi-threaded Tokio runtime with I/O and time enabled.
After it returns, end the process with `std::process::exit`.
`tokio::io::stdin()` reads on a blocking thread that cannot be cancelled, so
dropping the runtime would wait forever while the client keeps stdin open.
`run` has already shut the server down, flushed stdout and left the server
registry.

## Options

| `ServeOptions` field | CLI flag | Effect |
|---|---|---|
| `path` | `--path` | Explicit project root. Never falls back: a folder without an index gets no default project. |
| `timings` | `--timings` | Report per-call timings. |
| `idle_timeout` | | Stop after this long without a request. |
| `watch` | `--watch` | Start the filesystem watcher even when the user configuration leaves it off. |

`TOKENSAVE_DISABLE_SERVER=true` turns the server off: `run` returns at once,
so the host exits cleanly and the client does not retry. The older
`DISABLE_TOKENSAVE=true` is honored only when the new variable is unset or not
`true`/`false`. `serve::disabled_by_env()` exposes the same check.

## Project resolution

```mermaid
flowchart TD
    start([serve::run]) --> explicit{ServeOptions.path set?}
    explicit -- yes --> opened{index there?}
    opened -- yes --> serve([serve that project])
    opened -- no --> none([no default project])
    explicit -- no --> cwd{project owns the working directory?<br/>ServeHost::open_implicit}
    cwd -- yes --> serve
    cwd -- no --> wt{linked worktree whose main<br/>checkout is indexed?}
    wt -- yes --> serve
    wt -- no --> reg{registered project in<br/>global.db matches cwd?}
    reg -- yes --> serve
    reg -- no --> roots{initialize roots name<br/>an indexed project?}
    roots -- yes --> serve
    roots -- no --> none
```

With no default project the server still starts. It lists the registered
projects in its instructions, and each tool call can pass `graph_root`. When
the client declared the `roots` capability, a call without `graph_root` asks
the client for `roots/list` while that call runs. The answer is never cached:
behind an MCP proxy, one server serves many clients and only the per-call
answer is known to belong to the caller.

A client with the `roots` capability can send `notifications/roots/list_changed`
when its workspace changes. Subsequent read-only graph calls without
`graph_root` use the caller's current roots even if the server opened a
project at startup. Unavailable, unindexed, empty, or ambiguous roots produce
recovery guidance. The client can retry after initializing the intended
project or call with an explicit `graph_root`. Clients that do not send
the notification can pass `graph_root` directly when changing projects.

When several registered projects match, the deepest project that contains the
working directory wins, then the shallowest project under it. Unrelated
matches are ambiguous and resolve to no default project.

## The ServeHost contract

`ServeHost` holds the steps that differ between hosts:

| Method | Default (`DefaultServeHost`) | CLI |
|---|---|---|
| `open_implicit(project_path)` | Opens an existing index only (`ensure_initialized`). | Initializes the repository when `auto_init` allows it. |
| `on_project_opened(root)` | Does nothing. | Warns about an index whose scope looks wrong. |
| `lifecycle_roots()` | None. | None. Directories where `tokensave_init` and `tokensave_sync` may write, besides the served project and the client's roots. |

An `open_implicit` error of kind `TokenSaveError::SyncLock` stops `serve`. Any
other error moves on to the next fallback.

## Filesystem watcher

The watcher is off by default. `filesystem_watch_enabled = true` in
`~/.tokensave/config.toml`, or `ServeOptions::watch`, turns it on. It uses
native notifications through the `notify` crate (kqueue on FreeBSD) and feeds
the existing incremental sync.

It never replaces the on-demand check: the startup catch-up sync and the 30 s
staleness check at the top of each `tools/call` keep running. Its resources
are bounded. A full event channel, or a batch past its path limit, drops
events and schedules a bounded reconciliation scan instead of growing a queue.
A tree with more directories than the watch limit is not watched at all.

## Partial indexes

An automatic sync refuses a stale set larger than `max_auto_sync_files`. The
server remembers that refusal (`mcp::index_completeness`) and reports it in
`tokensave_status` and on each tool response, until a later check finds the
index within the bound again.
