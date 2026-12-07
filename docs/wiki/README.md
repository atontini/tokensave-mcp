# TokenSave MCP Wiki

This wiki documents the `tokensave-mcp` crate for the people who build on it
or change it: hosts that embed the server (the TokenSave CLI, the native agent
plugins) and contributors to this repository.

It does not replace the user guide. How to install TokenSave, which tools an
agent sees and how to configure them is documented in the
[TokenSave CLI wiki](https://github.com/tokensave-dev/tokensave-cli/wiki).

## What this crate is

`tokensave-mcp` sits between the engine and its hosts:

```mermaid
flowchart LR
    core["tokensave-core<br/>indexing, graph queries,<br/>context assembly"]
    mcp["tokensave-mcp<br/>MCP server, agent hooks,<br/>registry, vulnerability report"]
    cli["tokensave CLI"]
    plugins["native agent plugins"]
    core --> mcp
    mcp --> cli
    mcp --> plugins
```

The layering is one-way. Engine logic belongs in tokensave-core, and CLI
commands, installers and network clients belong in tokensave-cli. See
[Architecture](ARCHITECTURE.md#where-a-change-belongs).

## Pages

<!-- wiki-sidebar:start -->
- [Architecture](ARCHITECTURE.md): modules, layering and the life of a tool call.
- [Serving over stdio](SERVING.md): `serve::run`, project resolution and the `ServeHost` contract.
- [MCP Server and Tools](MCP-SERVER.md): protocol methods, tool definitions, toolsets, areas and schema rules.
- [Agent Hooks](AGENT-HOOKS.md): search guidance, the native-search fallback and per-agent adapters.
- [Global Registry](GLOBAL-REGISTRY.md): `~/.tokensave/global.db`, project registration and the savings ledger.
- [Vulnerability Report](VULNERABILITY-REPORT.md): dependency advisories checked against the call graph.
- [Host Services](HOST-SERVICES.md): the contract for network access and host features.
- [Development and Releases](DEVELOPMENT.md): building, testing, CI and publishing to crates.io.
<!-- wiki-sidebar:end -->

<!-- wiki:omit-start -->
These pages are the source of the
[GitHub wiki](https://github.com/tokensave-dev/tokensave-mcp/wiki). Edit them
here in a pull request; the wiki is regenerated on every push to `main`.
<!-- wiki:omit-end -->
