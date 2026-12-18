# Development and Releases

## Build and test

```sh
cargo test
cargo clippy --all-targets
cargo fmt --check
```

- The toolchain is pinned in `rust-toolchain.toml`; the MSRV is in
  `Cargo.toml` (`rust-version`).
- Standalone builds compile only the tokensave-core `lite` languages. The
  final binary (CLI or plugin) selects `lite`, `medium`, `full` or `lang-*`.
- `.cargo/config.toml` points `HOME` and `USERPROFILE` at `target/test-home`,
  so tests never write your real `~/.tokensave/`. Run tests with cargo from
  this repository.
- The `test-transport` feature adds test-only server constructors and an
  in-memory transport, used by the hosts' integration tests. CI runs with
  `--all-features`.
- Library code avoids `unwrap` and `expect` (denied by clippy) and reports
  broken invariants through `Result` or `Option`.

## Continuous integration

`.github/workflows/ci.yml` runs tests on Linux, macOS and Windows, plus format
and Clippy checks. Every run also audits `Cargo.lock` with RustSec, failing on
vulnerable, unsound or yanked dependencies. `CI OK` is the single required check.

A `changes` job first runs `.github/scripts/non-code-only.sh`. When a change
touches no code, the test and lint jobs are skipped. The audit still runs. A
change touches no code when every changed file is one of:

- Markdown outside `src/`, `tests/`, `build/`, `vendor/`, `examples/`,
  `benchmarks/` and `scripts/`;
- anything in `docs/` or `assets/`, `LICENSE*`, issue and PR templates,
  `CODEOWNERS`;
- `Cargo.toml` and `Cargo.lock` together, when they differ only by the
  package version bump.

Any other file, including a dependency bump or a workflow change, runs
everything. The same script runs in tokensave-core and tokensave-cli.

The `Documentation` workflow checks the links of this wiki on pull requests
and republishes it on pushes to `main`.

## Releases

crates.io is the only release channel.

```mermaid
sequenceDiagram
    participant Fix as Fix PRs
    participant Rel as Release PR
    participant Main as main
    participant Crates as crates.io
    participant CLI as tokensave-cli

    Fix->>Main: merge changes
    Rel->>Main: "chore: release X.Y.Z" bumps Cargo.toml and Cargo.lock
    Main->>Crates: cargo publish --locked
    Main->>Main: optional tag vX.Y.Z
    CLI->>Crates: pin tokensave-mcp = "=X.Y.Z"
```

1. Open a `chore: release X.Y.Z` pull request that bumps the version in
   `Cargo.toml` and `Cargo.lock`. Check it with
   `cargo publish --dry-run --locked`.
2. After it merges, run `cargo publish --locked` from that commit on `main`.
3. Optionally tag the commit `vX.Y.Z`. Publish no binaries, archives or
   `.crate` files on GitHub.
4. Consumers pin the exact crates.io version. A git or path dependency is
   allowed only as a temporary `[patch.crates-io]` in an unmerged pull
   request.

Releases are `0.x` while the API is unstable: a minor bump may break it.

## Changes across repositories

1. Land the lower layer first, with its tests: tokensave-core, then this
   crate, then the CLI.
2. Publish it, then bump the exact version and lockfile in the next layer.
3. Open one pull request per repository and link them.
4. Track a cross-repository change in a single tokensave-cli issue and
   reference it here as `Refs tokensave-dev/tokensave-cli#N`.

Commit messages and pull request titles follow
[Conventional Commits](https://www.conventionalcommits.org/). Push branches to
your fork, never to a branch in a `tokensave-dev` repository.

A user-visible change or a release also needs a blog issue on
[tokensave.dev](https://github.com/tokensave-dev/tokensave-dev.github.io);
see the [announcement policy](../agent-guidance/releases.md#announcing-changes).
