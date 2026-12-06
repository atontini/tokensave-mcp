#![deny(clippy::all)]
#![warn(clippy::pedantic)]
#![deny(clippy::unwrap_used)]
#![deny(clippy::expect_used)]
#![allow(clippy::module_name_repetitions)]
#![allow(clippy::missing_errors_doc)]
#![allow(clippy::missing_panics_doc)]
#![allow(clippy::cast_possible_truncation)]
#![allow(clippy::cast_sign_loss)]
#![allow(clippy::cast_precision_loss)]
#![allow(clippy::cast_possible_wrap)]
#![allow(clippy::too_many_lines)]
#![allow(clippy::must_use_candidate)]
#![allow(clippy::struct_excessive_bools)]
#![allow(clippy::similar_names)]
#![allow(clippy::wildcard_imports)]

//! The MCP server, agent hooks and project registry shared by the `tokensave`
//! CLI and the native agent plugins.
//!
//! Engine modules come from `tokensave-core` and are re-exported under their
//! original paths, so `crate::db::…` keeps resolving to the one engine
//! implementation. Application services (network access, activity feeds) are
//! supplied by the host through [`host_services`].

pub use tokensave_core::blame_engine;
pub use tokensave_core::branch;
pub use tokensave_core::branch_meta;
pub use tokensave_core::cancel;
pub use tokensave_core::config;
pub use tokensave_core::context;
pub use tokensave_core::cpu;
pub use tokensave_core::db;
pub use tokensave_core::db_integrity;
#[doc(hidden)]
pub use tokensave_core::debug_log;
pub use tokensave_core::derive_table;
pub use tokensave_core::diagnose;
pub use tokensave_core::diagnostics;
pub use tokensave_core::docs;
pub use tokensave_core::dotnet;
pub use tokensave_core::edge_audit;
pub use tokensave_core::errors;
pub use tokensave_core::extraction;
pub use tokensave_core::extraction_worker;
pub use tokensave_core::global_benchmark;
pub use tokensave_core::go_import;
pub use tokensave_core::graph;
pub use tokensave_core::graphify;
pub use tokensave_core::grep_annotate;
pub use tokensave_core::hardware;
pub use tokensave_core::host;
pub use tokensave_core::integrity;
pub use tokensave_core::language_detection;
pub use tokensave_core::memory;
pub use tokensave_core::memstats;
pub use tokensave_core::okf;
pub use tokensave_core::profile;
pub use tokensave_core::project_manifest;
pub use tokensave_core::quality_diff;
pub use tokensave_core::redundancy;
pub use tokensave_core::resolution;
pub use tokensave_core::runtime_telemetry;
pub use tokensave_core::scip;
pub use tokensave_core::search_fallback;
pub use tokensave_core::servers;
pub use tokensave_core::state_dir;
pub use tokensave_core::sync;
pub use tokensave_core::text;
pub use tokensave_core::tokensave;
pub use tokensave_core::types;
pub use tokensave_core::user_config;
pub use tokensave_core::verify;
pub use tokensave_core::worktree;

/// This crate's version, for host diagnostics.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod global_db;
pub mod hooks;
pub mod host_services;
pub mod mcp;
pub mod serve;
pub mod vulnerability;

/// Returns true when a project must be fully reindexed on the first MCP call.
///
/// Reindexing is schema-driven (#1319): it runs when the project database
/// schema is older than this build's (`schema_outdated`), or when the project
/// records no parseable `last_indexed_version` (created before the marker
/// existed), so the latest columns are backfilled. A release-version bump,
/// including a major one such as 7.x to 8.0.0, does not force a reindex when
/// the schema is compatible.
///
/// # Examples
///
/// ```
/// use tokensave_mcp::index_needs_rebuild;
/// assert!(!index_needs_rebuild("7.19.0", false));
/// assert!(index_needs_rebuild("7.19.0", true));
/// assert!(index_needs_rebuild("", false));
/// ```
pub fn index_needs_rebuild(last_indexed_version: &str, schema_outdated: bool) -> bool {
    schema_outdated || host::parse_version(last_indexed_version).is_none()
}

/// Guards the sandbox home that `.cargo/config.toml` gives every test process.
///
/// The suite opens the global registry and tokensave-core records memory
/// samples under the home directory, so a run outside the sandbox writes the
/// developer's real `~/.tokensave/`. This test fails instead.
#[cfg(test)]
mod home_isolation_tests {
    use std::path::{Path, PathBuf};

    fn sandbox_home() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-home")
    }

    #[test]
    fn test_run_uses_the_sandbox_home() {
        let sandbox = sandbox_home();
        for var in ["HOME", "USERPROFILE"] {
            let value = std::env::var_os(var).map(PathBuf::from);
            assert_eq!(
                value.as_deref(),
                Some(sandbox.as_path()),
                "{var} must point at the sandbox home set in .cargo/config.toml; \
                 run the tests with cargo from this repository",
            );
        }
        assert_eq!(crate::host::home_dir().as_deref(), Some(sandbox.as_path()));
        let global_db = crate::global_db::global_db_path();
        assert!(
            global_db
                .as_deref()
                .is_some_and(|path| path.starts_with(&sandbox)),
            "global registry resolves outside the sandbox: {global_db:?}",
        );
    }
}
