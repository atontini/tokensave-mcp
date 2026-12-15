use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::Semaphore;

use crate::verify::{Diagnostic, Report};

const MAX_DIAGNOSTICS: usize = 20;
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(10);

// Verification performs synchronous SQLite and filesystem work. Keep at most
// one worker active, including after a client stops waiting for it.
static VERIFICATION_SLOT: Semaphore = Semaphore::const_new(1);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Options {
    pub(super) project_root: Option<PathBuf>,
}

pub(super) async fn run(root: PathBuf) -> Value {
    let report = match VERIFICATION_SLOT.try_acquire() {
        Ok(slot) => {
            let runtime = tokio::runtime::Handle::current();
            let project = root.clone();
            let worker = tokio::task::spawn_blocking(move || {
                let _slot = slot;
                runtime.block_on(inspect(&project))
            });
            match tokio::time::timeout(RESPONSE_TIMEOUT, worker).await {
                Ok(Ok(report)) => report,
                Ok(Err(_)) => incomplete("VERIFY_FAILED", "Retry the check and review the server log."),
                Err(_) => incomplete(
                    "VERIFY_TIMEOUT",
                    "Verification exceeded the MCP response deadline. Retry after it finishes or use the CLI verify command.",
                ),
            }
        }
        Err(_) => incomplete(
            "VERIFY_BUSY",
            "Retry after the running verification finishes.",
        ),
    };
    response(&root, report)
}

async fn inspect(root: &Path) -> Report {
    if crate::tokensave::sync_in_progress(root) {
        return sync_in_progress();
    }

    // Core validates per-branch paths. For a legacy index, also ensure a
    // symlink cannot redirect verification outside the configured state dir.
    let state = crate::config::get_tokensave_dir(root);
    if !state.join("branch-meta.json").exists() {
        if let (Ok(state_dir), Ok(database)) = (
            state.canonicalize(),
            state.join("tokensave.db").canonicalize(),
        ) {
            if !database.starts_with(&state_dir) {
                return incomplete(
                    "DATABASE_PATH_OUTSIDE_STATE",
                    "Restore the database within the project's configured TokenSave state directory.",
                );
            }
        }
    }

    let report = crate::verify::verify(root, false, false).await;
    if crate::tokensave::sync_in_progress(root) {
        return sync_in_progress();
    }
    report
}

fn sync_in_progress() -> Report {
    incomplete(
        "SYNC_IN_PROGRESS",
        "Retry verification when the project's index synchronization finishes.",
    )
}

fn incomplete(code: &'static str, action: &'static str) -> Report {
    Report {
        findings: 1,
        diagnostics: vec![Diagnostic {
            code,
            severity: "error",
            entity: "index".to_owned(),
            action,
            repair_status: "not_attempted",
        }],
        ..Report::default()
    }
}

fn response(root: &Path, mut report: Report) -> Value {
    report.omitted += report.diagnostics.len().saturating_sub(MAX_DIAGNOSTICS) as u64;
    report.diagnostics.truncate(MAX_DIAGNOSTICS);
    let summary = json!({
        "project_root": root.to_string_lossy(),
        "exit_code": report.exit_code(),
        "report": report,
    });
    json!({
        "content": [{ "type": "text", "text": summary.to_string() }],
        "structuredContent": summary
    })
}
