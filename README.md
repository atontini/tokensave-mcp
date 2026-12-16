# TokenSave MCP

The MCP server, agent hooks and project registry shared by the
[TokenSave CLI](https://github.com/tokensave-dev/tokensave-cli) and the native
agent plugins in
[tokensave-plugins](https://github.com/tokensave-dev/tokensave-plugins).

## Project status

> **Under development.** The code was extracted from the TokenSave CLI 8.0.0-rc.2,
> where it lived under `src/mcp/`, `src/hooks.rs`, `src/global_db.rs` and
> `src/vulnerability/`. Its history is in the CLI repository. The public API is
> not yet stable.

## Scope

The engine (indexing, graph queries, context assembly) is
[`tokensave-core`](https://crates.io/crates/tokensave-core). This crate adds:

- `mcp`: the MCP protocol over stdio, the tool definitions and handlers.
- `hooks`: the agent hook decisions (search guidance, native-search fallback).
- `global_db`: the cross-project registry and savings ledger
  (`~/.tokensave/global.db`).
- `vulnerability`: the dependency vulnerability reachability report.
- `serve`: the stdio server startup that `tokensave serve` runs (project
  resolution and its fallbacks, the server registry, the run loop).

Engine modules are re-exported under their `tokensave-core` paths.

## Serving MCP over stdio

`serve::run` resolves the project to serve, then runs the server until the
client leaves. It tries an explicit path, the project that owns the working
directory, the main checkout of a linked worktree, the projects registered in
the global database, and the roots of the MCP `initialize` request. When none
resolves, the server starts with no default project and tool calls pass
`graph_root`.

```rust,ignore
use tokensave_mcp::serve::{self, DefaultServeHost, ServeOptions};

let result = serve::run(ServeOptions::default(), &DefaultServeHost).await;
// Exit instead of dropping the Tokio runtime: see the `serve::run` docs.
std::process::exit(if result.is_ok() { 0 } else { 1 });
```

`DefaultServeHost` serves existing indexes only and never initializes a
repository on its own. A host that does more (the CLI's `auto_init`) implements
`serve::ServeHost`. An agent can still create and update an index on request
with the `tokensave_init` and `tokensave_sync` tools, inside the served project,
the client's roots or the host's `ServeHost::lifecycle_roots`.

## Host services

Anything that reaches the network or depends on an application feature goes
through `host_services::HostServices`: savings telemetry, release checks,
online OSV lookups, the `tokensave monitor` feed and Caveman detection. A host
registers its implementation once at startup:

```rust,ignore
tokensave_mcp::host_services::install(Box::new(MyHostServices));
```

A process that registers none gets `NoHostServices`: every network-backed
behaviour is off, so this crate never reaches the network on its own.

## Documentation

The [wiki](https://github.com/tokensave-dev/tokensave-mcp/wiki) documents this
crate for hosts, plugin authors and contributors: architecture, serving,
tools, hooks, the global registry, host services, and the release process.
Its source is [`docs/wiki/`](docs/wiki/README.md); the wiki is regenerated
from it on every push to `main`, so edit those files, not the wiki.

User documentation for the behavior this crate implements lives in the
TokenSave CLI user guide, published as the [CLI wiki](https://github.com/tokensave-dev/tokensave-cli/wiki):

- [MCP Tools](https://github.com/tokensave-dev/tokensave-cli/blob/master/docs/guide/MCP-TOOLS.md): the tools, their arguments and input
  schemas, tool listing and graph selection.
- [Agent Integrations](https://github.com/tokensave-dev/tokensave-cli/blob/master/docs/guide/AGENT-INTEGRATIONS.md): hook guidance and the
  native-search fallback, as installed by the CLI.
- [Token Tracking and Cost](https://github.com/tokensave-dev/tokensave-cli/blob/master/docs/guide/TOKEN-TRACKING.md): the savings ledger in
  `~/.tokensave/global.db`.

Do not add user guide pages to this repository's wiki: they belong in the CLI
guide.

## Installation

```toml
[dependencies]
tokensave-mcp = "0.1"
```

Language support is selected by the final binary, which enables
`tokensave-core` language features (`lite`, `medium`, `full` or `lang-*`).

## Development

```sh
cargo test
cargo clippy --all-targets
cargo fmt --check
```

Standalone builds compile only the `tokensave-core` lite languages. The CLI
patches `libsql` with a vendored copy (#704); standalone builds use the
registry release.

## License

MIT (see [LICENSE](LICENSE)). The code was extracted from the MIT-licensed
TokenSave CLI, whose license and copyright notice it keeps.
