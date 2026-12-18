# TokenSave MCP agent guidance

This crate holds the MCP server and the host layer shared by the
[TokenSave CLI](https://github.com/tokensave-dev/tokensave-cli) and the native
agent plugins in [tokensave-plugins](https://github.com/tokensave-dev/tokensave-plugins).
Implement new features, bug fixes and regression tests for these elements here:

- the MCP server: stdio transport, protocol handling, tool definitions and
  handlers, `roots/list` project selection, the opt-in filesystem watcher and
  other server-side session behavior;
- agent hook decisions: search guidance, the native-search fallback and its
  grants, and the per-agent hook responses;
- the cross-project registry and savings ledger (`~/.tokensave/global.db`);
- the dependency vulnerability reachability report;
- the `HostServices` contract through which this layer reaches the network
  or host-only features.

Push branches to the contributor's fork, never to a branch in a
`tokensave-dev` repository, and write commit messages and pull request titles
as [Conventional Commits](https://www.conventionalcommits.org/).

## Engine work belongs in tokensave-core

The layering is one-way: [tokensave-core](https://github.com/tokensave-dev/tokensave-core),
then this crate, then its hosts. Indexing, extraction, resolution, the
database layer, graph queries and context assembly belong in tokensave-core.

- Do not add, copy or patch engine logic here, even as a temporary
  workaround. Fix it in tokensave-core and consume the fix through a new core
  release. Use core's public API from this crate.
- For a change that needs both, land the core change with its tests first,
  publish it, then update this crate's exact core version and lockfile.

## CLI work belongs in tokensave-cli

The TokenSave CLI consumes this crate as an exact crates.io dependency, and
so do the agent plugins. CLI elements stay in the CLI repository:

- the `tokensave` command line, including the `serve` command and its
  configuration;
- installing agent integrations, their rules, permissions and hook
  registration, and git hooks;
- session receipts and the rest of token accounting;
- the `HostServices` implementation: telemetry, release checks, online OSV
  lookups, the `tokensave monitor` feed and Caveman detection;
- upgrades, packaging, release workflows and distribution channels.

Rules:

- This crate must not depend on the CLI crate or assume that the CLI is its
  only host. Expose what a host needs through the public API or the
  `HostServices` contract, and implement the host side in the host.
- Without installed host services this crate makes no network access. Keep
  every network-backed or host-specific behavior behind `HostServices`, with
  an offline default in `NoHostServices`.
- For a change that crosses the boundary, land the change here with its
  tests first, publish it, then update the CLI's exact version and lockfile
  with CLI integration tests. Open one pull request per repository and link
  them to each other.
- Track an issue that covers more than one repository in tokensave-cli only.
  The tokensave-cli issue is the single source of truth for the change's
  scope, status, linked pull requests and summaries. Do not open a duplicate
  issue here; reference it from this repository's pull request as
  `Refs tokensave-dev/tokensave-cli#N`. Keep issues here for work that touches
  this crate only. tokensave-cli's `AGENTS.md` carries the same rule.
- When it is unclear whether a change belongs here, in tokensave-core or in
  tokensave-cli, ask the maintainer before implementing it.

## User documentation lives in tokensave-cli

The user guide for the behavior of this crate (MCP tools, their arguments and
input schemas, hook decisions, the savings ledger) is `docs/guide/` in
tokensave-cli, published as the [CLI wiki](https://github.com/tokensave-dev/tokensave-cli/wiki). This repository keeps only
API and developer documentation: `README.md`, rustdoc and the developer wiki
(see [Developer wiki](#developer-wiki)).

- Do not add user guide pages here, in the README or in the developer wiki.
  Link to the CLI guide instead.
- When a change here adds, removes or changes user-visible behavior, open a
  pull request in tokensave-cli that updates the affected `docs/guide/`
  pages, usually the one that updates the exact `tokensave-mcp` version. Link
  the two pull requests, and describe the user-visible change in this
  repository's pull request description so the CLI update can document it.

## Work on other repositories from their own checkout

When a task moves to tokensave-cli or tokensave-core and TokenSave is
installed, move the agent session to a local checkout of that repository
before exploring or editing its code, so TokenSave keeps serving the graph of
the code being changed. The MCP server, hooks and freshness checks of a
session started here cover this repository only.

- Start or switch the session in the other checkout (for example, a new
  agent session opened in that directory, or the agent's own worktree or
  project-switching feature). Clone the contributor's fork if no checkout
  exists.
- If the checkout has no index yet, initialize it with `tokensave init` there
  before relying on TokenSave tools.
- If the session cannot move, pass the checkout's absolute path as
  `graph_root` to the TokenSave tools instead, and say that the index of the
  other project is not kept fresh by this session's hooks.
- Return to this repository for the MCP side of a change that crosses the
  boundary. tokensave-cli's and tokensave-core's `AGENTS.md` carry the
  reverse rules.

## Build and test

```sh
cargo test
cargo clippy --all-targets
cargo fmt --check
cargo audit --deny unsound --deny yanked
```

CI requires the RustSec audit even when tests and lint are skipped for
documentation or a version-only change.

Standalone builds compile only the tokensave-core lite languages; the final
binary selects the language features. Library code avoids `unwrap` and
`expect`, and reports broken invariants through `Result` or `Option`.


## Task-specific guidance (mandatory when applicable)

Before planning or editing, read the relevant files below in full. Read all applicable files for cross-cutting tasks. These files are normative continuations of this AGENTS.md, not optional reference material. Paths in them are relative to the repository root. Do not rely on automatic discovery. Before changing agent guidance, inspect all of these files and preserve their rules. For unfamiliar tasks, read the architecture and testing guidance when present.

- [AGENTS-releases.md](AGENTS-releases.md): Version bumps, publishing, changelogs or announcements — Releases are published to crates.io only; Announcing changes.
- [AGENTS-documentation.md](AGENTS-documentation.md): Documentation, README, wiki, diagrams or installation changes — Developer wiki.
- [AGENTS-github.md](AGENTS-github.md): Issue, label, pull request or merge-related work — Organization-wide GitHub issue label colors.
