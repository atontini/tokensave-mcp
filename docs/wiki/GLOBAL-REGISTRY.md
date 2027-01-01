# Global Registry

`global_db` manages the user-level database at `~/.tokensave/global.db`
(`global_db_path()`). It is shared by every project and every host on the
machine.

| Table | Content |
|---|---|
| `projects` | One row per indexed project: its database path and cumulative tokens saved. |
| `savings_ledger` | One row per recorded tool call, for totals, daily history and per-tool breakdowns. |
| `turns` | Agent turns imported by the CLI's session accounting: model, token counts, cost in USD, category and tools used. |
| `parse_offsets` | Last complete byte offset, file modification time and whether Claude calls have been registered through this offset. |
| `claude_tool_calls` | One row per Claude tool-use ID scoped to a project and session. Stores a digest, the issuing message ID and the credited result size. |
| `meta` | Database metadata. |

## Uses

- **Project discovery.** `serve` matches the working directory against
  registered projects, and the server lists sibling projects so tools can pass
  `graph_root` (see [Serving over stdio](SERVING.md#project-resolution)).
- **Savings.** The server opens one `GlobalDb` and reuses it for the
  per-call accounting task; it records each call with `record_savings`.
  `sum_savings`, `savings_history` and `savings_by_tool` back the CLI's
  reports and return zeros or empty lists on a read error. Use
  `try_savings_history` and `try_savings_by_tool` when an unreadable ledger
  must not look empty.
- **Cleanup.** `delete_projects` is best-effort. `try_delete_projects` returns
  the write error with the number of rows already deleted.
- **Cost.** `insert_turn` and the per-agent `upsert_*_turn` functions store
  turns. Hosts can use `usage_history` for bounded UTC buckets, provider and
  model totals, and recorded savings-ledger calls by tool. The report keeps
  estimated costs and provider-reported costs in separate fields.
  `usage_history_excluding` leaves out the turns of the named providers from
  every aggregate.
  `read_nav_turns` reads the tools and result sizes of Claude Code turns without
  creating or migrating the database, and reports a failed read. Prefer it to
  `nav_turns_since`, which returns an empty list, when that must not look like
  no recorded turns.
- **Claude transcript replay.** Use `claude_cursor` to check the offset and
  timestamp. When a legacy transcript changes, read its prefix once to
  register earlier calls. Pass assistant records to `record_claude_turn`
  and results to `record_claude_tool_result`. A trigger credits the turn
  in the same statement that marks the result processed. Existing aggregate
  sizes remain a lower bound while rebuilding from distinct calls. After a
  successful scan, save the last complete position with `set_claude_cursor`.
  A failed scan can retry from the previous cursor. If an older client changes
  the offset or timestamp, the next scan must backfill the prefix again.

Project keys go through `normalize_project_key`, so every spelling of one
directory shares a row: relative forms and trailing separators are resolved,
symlinks followed, and on Windows the verbatim `\\?\` prefix is stripped and the drive
letter upper-cased.

## Rules

- Savings are best-effort. A write failure is reported, never fatal to a tool
  call.
- Set `TOKENSAVE_EPHEMERAL_PROJECT=1` for a process that must not register
  its project, such as a throwaway benchmark index
  (`project_registration_enabled()`).
- Tests never touch the real file. `.cargo/config.toml` points `HOME` and
  `USERPROFILE` at `target/test-home`, and `home_isolation_tests` fails if
  that sandbox is not in effect.

The user-facing view of this data is
[Token Tracking and Cost](https://github.com/tokensave-dev/tokensave-cli/blob/master/docs/guide/TOKEN-TRACKING.md).
