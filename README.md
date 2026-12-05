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

Engine modules are re-exported under their `tokensave-core` paths.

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
