# Agent Hooks

The `hooks` module decides, before an agent runs a search or delegates
exploration, whether to steer it to TokenSave tools. The CLI installs and
registers the hooks; this crate holds the decisions. User-facing behavior is
described in
[Agent Integrations](https://github.com/tokensave-dev/tokensave-cli/blob/master/docs/guide/AGENT-INTEGRATIONS.md).

## Entry points

Each agent has a process entry point that reads the event from stdin and
answers in that agent's format, and a pure `evaluate_*_with_env` function
that tests call with an explicit `HookEnv`.

| Agent | Entry point | Answer |
|---|---|---|
| Claude Code, Cursor | `hook_pre_tool_use` | JSON on stdout. Cursor gets an explicit `permission` field; an empty answer would fail closed. |
| Codex | `hook_pre_tool_use_codex` | JSON on stdout, one answer per call (see below). |
| Antigravity | `hook_pre_tool_use_antigravity` | `{"decision": "allow"}` or `{"decision": "deny", "reason": ...}`. |
| Kiro | `hook_kiro_pre_tool_use` | Exit code. |
| Factory Droid | `hook_droid_pre_tool_use` | Exit code. |
| Pi | `hook_pi_pre_tool_use` | Exit code. |

All of them share `evaluate_hook_decision_core`, so the classification is the
same for every agent; only delivery differs.

## Decision flow

```mermaid
flowchart TD
    ev([PreToolUse event]) --> idx{working directory in<br/>an indexed project?}
    idx -- no --> allow([allow])
    idx -- yes --> opt{TOKENSAVE_DISABLE_GREP_HOOK=1?}
    opt -- yes --> allow
    opt -- no --> kind{tool call}
    kind -- "Explore agent or<br/>exploration prompt" --> redirect([redirect to tokensave tools])
    kind -- "grep / rg / find / Grep" --> shape{one identifier,<br/>code target?}
    shape -- no --> allow
    shape -- yes --> sym{symbol defined<br/>in the index?}
    sym -- no --> allow
    sym -- yes --> fb{native-search<br/>fallback granted?}
    fb -- yes --> allow
    fb -- no --> redirect
```

- `HookEnv` captures all process state (index, opt-out, project root, session
  working directory, session id), so the decision is a pure function of the
  event and the environment.
- `classify_bash_search` parses shell searches (`grep`, `rg`, `git grep`,
  `find`). Regex sweeps, long patterns, literal text and non-code targets stay
  native.
- A search is redirected only when the index defines the symbol it looks
  for. Keywords, version strings and prose pass through. An index that cannot
  be opened fails closed and keeps the redirect.
- PowerShell `Select-String` is advisory only: the hook may add a
  `tokensave_search` suggestion but never blocks.

## Native-search fallback

When a TokenSave query for a symbol fails, is unsupported or finds nothing,
the next native search for that symbol is allowed once. The grant is scoped to
the agent session and consumed on use, so the following search is steered to
TokenSave again. Repeated provider failures open a cooldown in which native
searches pass. State that cannot be read leaves the normal policy in force.

## Codex: one answer per call

Codex runs every matching `PreToolUse` handler, so a hook registered both in
`$CODEX_HOME/hooks.json` and in `.codex/hooks.json` runs twice. The first
process to create a claim file for the event's `session_id` and `tool_use_id`
answers; the other returns Codex's neutral response. Claims fail open: missing
ids or a filesystem error let the process answer.
