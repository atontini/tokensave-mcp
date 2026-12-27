# MCP Server and Tools

`McpServer` speaks JSON-RPC 2.0 over stdio. Every tool name starts with
`tokensave_`. The user-facing tool reference is
[MCP Tools](https://github.com/tokensave-dev/tokensave-cli/blob/master/docs/guide/MCP-TOOLS.md)
in the CLI guide. This page covers how the server builds and serves them.

## Protocol methods

| Method | Answer |
|---|---|
| `initialize` | Server info, capabilities and the session instructions (core toolset map, graph-selector rules, sibling projects, optional Caveman paragraph). |
| `notifications/initialized` | Accepted, no answer. |
| `notifications/roots/list_changed` | Enables per-call workspace routing for read-only graph queries without an explicit selector. |
| `tools/list` | The tools for the active toolset (see below). |
| `tools/call` | Runs a tool. |
| `resources/list`, `resources/read` | `tokensave://status`, `tokensave://files`, `tokensave://overview`, `tokensave://branches`, `tokensave://schema`. |
| `ping`, `logging/setLevel` | Empty result. |

The server sends `notifications/tools/list_changed` when `tokensave_more`
reveals an area. During a call it may send a `roots/list` request to the
client (see [Serving over stdio](SERVING.md#project-resolution)).

## Where tools live

| File | Content |
|---|---|
| `src/mcp/tools/definitions.rs` | One `def_*` function per tool: name, title, description, input schema, annotations and `_meta`. `get_tool_definitions()` is the full list. |
| `src/mcp/tools/handlers/` | One `handle_*` function per tool, grouped by topic (`graph.rs`, `analysis.rs`, `git.rs`, `edit.rs`, `memory.rs`, `health.rs`, `dependencies/` and others). |
| `src/mcp/tools/accounting.rs` | The savings baseline policy of each tool. |

Definition helpers add metadata that the server acts on:

| Helper | `_meta` key | Effect |
|---|---|---|
| `def_always_load` | `anthropic/alwaysLoad` | Clients that support deferred schemas load `tokensave_search`, `tokensave_context` and `tokensave_callers` up front. |
| `graph_scoped` | `tokensave/graphScoped` | Adds `graph_root` and `graph_branch` so the tool can query another indexed project. |
| `local_graph_no_selectors` | `tokensave/localGraphNoSelectors` | Read-only tool on the served graph without selectors. Refused once the served branch has drifted from the working tree. |
| `hidden` | `tokensave/hidden` | Alias kept callable but never listed. |

`tool_capability` classifies each tool as `ReadOnly` or `SideEffecting`. A
tool with no entry is unclassified and cannot be auto-approved.

## Toolsets and areas

```mermaid
flowchart LR
    list[tools/list] --> ts{toolset}
    ts -- Full --> all[every listed tool]
    ts -- "Core (default)" --> core[CORE_TOOLS + tokensave_more]
    core -- "tokensave_more {area}" --> more[core + revealed areas]
```

The core toolset lists `CORE_TOOLS`: `tokensave_context`, `tokensave_search`,
`tokensave_status`, `tokensave_read`, `tokensave_body`, `tokensave_files`,
`tokensave_callers`, `tokensave_callees`, `tokensave_impact`,
`tokensave_str_replace` and `tokensave_multi_str_replace`. Every always-load
tool must be in it.

`tokensave_more` reveals one area of `TOOL_AREAS` at a time, or `all`:

| Area | Content |
|---|---|
| `analysis` | Quality metrics and audits, index verification, dependencies, vulnerability reachability. |
| `edit` | Symbol and line edits, ast-grep rewrite, rename. |
| `git` | Commit, PR, diff, blame, log, changelog, affected tests, tracked branches. |
| `memory` | Session notes and recorded decisions. |
| `lifecycle` | Project initialization, index sync and savings reporting. |
| `navigate` | Every other tool. It is the catch-all, so a new tool is reachable without editing `TOOL_AREAS`. |

The user setting `disabled_tool_areas` removes an area entirely: its tools are
not listed, `tokensave_more` does not offer it, and a call gets
`disabled_area_message`. Fixed text that names a tool of another area is
registered in `CROSS_AREA_REFERENCES` with a replacement, so an agent is never
sent to a tool it cannot list.

## Graph selection

`graph_root` takes an absolute project root, so one server can answer for any
indexed project. `tokensave_search` and `tokensave_files` also accept an array
of roots and merge results by rank. Roots that are worktrees of a repository
already named are collapsed, and the response says which. Whole-graph
analyses reject an array, because the union of two graphs is not a bigger
answer. `graph_branch` selects a tracked branch within `graph_root`.

For `tokensave_callees`, `path_include` filters caller paths by substring
before capping `symbol` matches. Callees can be in any file. An explicit
`node_id` selects the caller directly.

## Index verification

Discover `tokensave_verify` through the `analysis` area of `tokensave_more` or
a full tool listing. Call it with `{}` to verify the default project or the
single project selected from MCP client roots. Pass an absolute `project_root`
to name the served project or one registered with TokenSave, including a
registered project whose index cannot be opened. The verifier checks the
index for the project's current checkout.

The tool returns `project_root`, `exit_code`, and `report` in
`structuredContent` and as JSON in the text content. The exit codes match the
CLI quick verify command: `0` for a clean check, `1` for a completed check with
findings, and `2` for an incomplete check. The report includes the number of
files checked, findings, omitted diagnostics, and up to 20 diagnostics with
remediation steps.

Verification uses the same read-only quick checks as the CLI: database
health, graph consistency, and source modification times. An active sync
produces a retry diagnostic. The server runs one verification worker at a
time and returns a timeout diagnostic if the check takes more than 10 seconds.
The worker releases its slot when the database check finishes.

## Lifecycle tools

`tokensave_init`, `tokensave_sync` and `tokensave_gain` (`lifecycle` area)
let a host create, update and report on an index without the CLI. They call
the tokensave-core engine and the global registry in process and never start a
subprocess. The server handles them before graph selection, the branch lease
and automatic freshness work, so `tokensave_init` runs on a server with no
default project and an empty registry. That server also lists
`tokensave_init` in `tools/list` and names it in the `initialize` instructions
before any area is revealed.

Each tool takes its own `path`, not `graph_root`: graph selectors stay
read-only, and passing one is an invalid-params error. Without `path` a tool
uses the default project, or else the single target that the client's roots
(`roots/list`) name. Several targets give `AMBIGUOUS_TARGET`, none gives
`NO_TARGET`.

Writes are authorized against canonical paths. `tokensave_init` may create an
index inside the served project, a client root or a directory from
`ServeHost::lifecycle_roots`, or at the git working tree root that contains one
of them. `tokensave_sync` may update a project that lies in one of those roots
or that owns one. Anything else gives `UNAUTHORIZED_TARGET` and writes nothing.

- `tokensave_init` reports an initialized project, or a directory inside one,
  as `already_initialized` instead of rebuilding it or nesting an index. It
  refuses a directory outside a git working tree (`NON_GIT_TARGET`) unless
  `allow_non_git` is set, adds `.tokensave/` to `.git/info/exclude` unless
  `git_exclude` is false, indexes, and registers the project.
- `tokensave_sync` opens the index of the checked-out branch and syncs it
  incrementally, or rebuilds it with `force` like `tokensave sync --force`.
  It refreshes the server's file token map when it syncs the served project.
- `tokensave_gain` reads the savings ledger like `tokensave gain`: `range`
  (`today`, `7d`, `30d`, `month`, `all`; default `30d`), `group_by` (`total`,
  `day`, `tool`) and `all` for every project. The US dollar figure comes from
  `HostServices::estimate_usd_saved` and is left out without it.

Results are JSON in `structuredContent` and in the text content. A failure is
an `isError` result with `error.code`, `error.message` and `error.action`;
`INDEX_BUSY` (another process holds the sync lock) and `LIFECYCLE_BUSY` (this
server runs another init or sync) can be retried. The work runs in a detached
task, so a client that stops waiting does not interrupt the database writes.

## Schema rules

Tool schemas are sent to the model and, for some clients, cached in the
prompt prefix. Tests in `definitions.rs` and `server.rs` enforce these rules:

- **Plain objects at the top level.** An input schema is `{"type": "object", ...}`
  with no top-level `anyOf`, `allOf`, `oneOf`, `enum`, `const` or `not`. Some
  providers reject the whole request otherwise. Validate argument
  combinations in the handler. (`tool_input_schemas_are_plain_objects_at_the_top_level`)
- **No union `type`.** Use `anyOf` inside a property instead of
  `"type": ["string", "array"]`; Gemini rejects union types.
- **Stable text.** Descriptions are constants. Never put graph state (node
  counts, budgets) in a description: a changed byte invalidates the client's
  prompt cache. Volatile data goes in tool results. (`context_description_carries_no_call_budget`)
- **Byte budgets.** Tool descriptions, the graph-selector instructions and the
  always-load footprint have byte budgets. A test fails when a change exceeds
  one; raise it only with a reason in the pull request.
- **Drift classification.** Every tool is classified for branch drift, and the
  graph-scoped set must match its canonical list.

## Adding a tool

1. Write `def_<name>` in `definitions.rs` and add it to `get_tool_definitions()`,
   wrapped in `graph_scoped(...)` if it can query another project.
2. Write `handle_<name>` in the matching `handlers/` file and add it to the
   dispatch.
3. Classify it in `tool_capability`, and in the drift lists the tests name.
4. Add it to an area in `TOOL_AREAS`, or leave it in `navigate`.
5. Give it a baseline policy in `accounting.rs`.
6. Run `cargo test`: the schema, area, drift and budget tests catch the rest.

If the tool needs engine work, land that in tokensave-core first.

## Savings accounting

Each call records the tokens it saved compared with reading the files it
touched. `accounting.rs` caps the baseline to what the tool actually returned,
so a tool that returns a few symbol names is not credited with the full
weight of every file it touched. Request and schema overhead count on the cost
side. The server records the result in the [Global Registry](GLOBAL-REGISTRY.md)
in a background task.
