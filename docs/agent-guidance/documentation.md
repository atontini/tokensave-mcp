# Documentation

Read with the [repository guidance](../../AGENTS.md). Apply every section relevant to the task. Paths shown in code and commands are relative to the repository root.

## Developer wiki

`docs/wiki/` is the source of this repository's
[GitHub wiki](https://github.com/tokensave-dev/tokensave-mcp/wiki), which
documents the crate for hosts, plugin authors and contributors. The
`Documentation` workflow regenerates the wiki on every push to `main`; never
edit the wiki directly.

- When a change alters what a wiki page states (a module, a public API, a
  protocol method, a tool rule, the CI or the release process), update that
  page in the same pull request.
- A new page needs a `# Title` and an entry in the sidebar block of
  `docs/wiki/README.md`. Run `python3 scripts/wiki/sync_wiki.py check` before
  pushing.
- User documentation stays in the CLI guide; link to it instead of copying it.
