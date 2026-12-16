# MCP Server and Tools

`McpServer` speaks JSON-RPC 2.0 over stdio. Every tool name starts with
`tokensave_`. The user-facing tool reference is
[MCP Tools](https://github.com/tokensave-dev/tokensave-cli/blob/master/docs/guide/MCP-TOOLS.md)
in the CLI guide. This page covers how the server builds and serves them.

## Protocol methods

| Method | Answer |
|---|---|
| `initialize` | Server info, capabilities and the session instructions (core toolset map, graph-selector rules, sibling projects, optional Caveman paragraph). |
| `notifications/initialized`, `notifications/roots/list_changed` | Accepted, no answer. |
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
