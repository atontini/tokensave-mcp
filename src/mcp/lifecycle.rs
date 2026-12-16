//! Project lifecycle tools: `tokensave_init`, `tokensave_sync` and
//! `tokensave_gain` (tokensave-dev/tokensave-mcp#40).
//!
//! They give an MCP host the lifecycle operations that used to need the
//! `tokensave` CLI: create an index, update it, and report the savings ledger.
//! Everything runs in process through the engine API of tokensave-core and the
//! global registry of this crate; no CLI binary or subprocess is involved.
//!
//! The server resolves a lifecycle target before it requires a graph, so
//! `tokensave_init` works on a server with no default project and an empty
//! registry. `graph_root` and `graph_branch` keep their read-only meaning:
//! these tools take a `path` of their own, and only `tokensave_gain` reads.
//!
//! A write (`init`, `sync`) must target an authorized location: the served
//! project, a root the MCP client reported through `roots/list`, or a root the
//! host allowed with [`ServeHost::lifecycle_roots`](crate::serve::ServeHost::lifecycle_roots).

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::Semaphore;

use crate::errors::TokenSaveError;
use crate::global_db::GlobalDb;
use crate::tokensave::TokenSave;

/// Name of the tool that initializes and indexes a project.
pub(crate) const INIT_TOOL: &str = "tokensave_init";
/// Name of the tool that synchronizes a project's index.
pub(crate) const SYNC_TOOL: &str = "tokensave_sync";
/// Name of the tool that reports the savings ledger.
pub(crate) const GAIN_TOOL: &str = "tokensave_gain";

/// The tools this module answers.
pub(crate) const TOOLS: &[&str] = &[INIT_TOOL, SYNC_TOOL, GAIN_TOOL];

/// The tool area that lists the lifecycle tools.
pub(crate) const AREA: &str = "lifecycle";

/// Skipped paths reported by a sync before the list is truncated.
const MAX_SKIPPED_PATHS: usize = 50;
/// Skipped extensions reported by an index or a sync.
const MAX_SKIPPED_EXTENSIONS: usize = 20;
const SECONDS_PER_DAY: u64 = 86_400;

/// One lifecycle write at a time per server. Indexing is CPU- and
/// IO-bound and holds the project's sync lock, so a second request would only
/// wait for the lock or fight the first one for the CPU. The detached task
/// holds the permit, so it is released when the work ends, not when a client
/// stops waiting.
pub(crate) type Slot = std::sync::Arc<Semaphore>;

/// A new, free [`Slot`].
pub(crate) fn new_slot() -> Slot {
    std::sync::Arc::new(Semaphore::new(1))
}

/// Arguments of `tokensave_init`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InitOptions {
    pub(crate) path: Option<PathBuf>,
    #[serde(default)]
    pub(crate) skip_folders: Vec<String>,
    #[serde(default)]
    pub(crate) allow_non_git: bool,
    #[serde(default = "default_true")]
    pub(crate) git_exclude: bool,
}

/// Arguments of `tokensave_sync`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SyncOptions {
    pub(crate) path: Option<PathBuf>,
    #[serde(default)]
    pub(crate) force: bool,
    #[serde(default)]
    pub(crate) skip_folders: Vec<String>,
}

/// Arguments of `tokensave_gain`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GainOptions {
    pub(crate) path: Option<PathBuf>,
    #[serde(default)]
    pub(crate) all: bool,
    #[serde(default)]
    pub(crate) range: Option<String>,
    #[serde(default)]
    pub(crate) group_by: Option<String>,
}

fn default_true() -> bool {
    true
}

/// A lifecycle failure the agent can act on: a stable code, what happened and
/// what to do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Failure {
    pub(crate) code: &'static str,
    pub(crate) message: String,
    pub(crate) action: String,
}

impl Failure {
    pub(crate) fn new(
        code: &'static str,
        message: impl Into<String>,
        action: impl Into<String>,
    ) -> Self {
        Self {
            code,
            message: message.into(),
            action: action.into(),
        }
    }

    /// The tool result for this failure: `isError`, with the failure in
    /// `structuredContent` and as JSON text.
    pub(crate) fn into_result(self) -> Value {
        let body = json!({
            "error": {
                "code": self.code,
                "message": self.message,
                "action": self.action,
            }
        });
        json!({
            "content": [{ "type": "text", "text": body.to_string() }],
            "structuredContent": body,
            "isError": true
        })
    }
}

/// A successful tool result with `summary` in `structuredContent` and as JSON
/// text.
pub(crate) fn success(summary: Value) -> Value {
    let text = summary.to_string();
    let mut result = serde_json::Map::new();
    result.insert("content".into(), json!([{ "type": "text", "text": text }]));
    result.insert("structuredContent".into(), summary);
    Value::Object(result)
}

/// The locations a lifecycle write may target, canonicalized.
#[derive(Debug, Clone, Default)]
pub(crate) struct Authorization {
    roots: Vec<PathBuf>,
}

impl Authorization {
    /// Builds the authorization from the served root, the client's roots and
    /// the host's roots. A root that cannot be canonicalized is dropped: it
    /// does not exist, so nothing below it can be written either.
    pub(crate) fn new<'a>(roots: impl IntoIterator<Item = &'a Path>) -> Self {
        let mut canonical: Vec<PathBuf> = roots
            .into_iter()
            .filter(|root| root.is_absolute())
            .filter_map(|root| dunce::canonicalize(root).ok())
            .collect();
        canonical.sort();
        canonical.dedup();
        Self { roots: canonical }
    }

    /// Whether `target` may be initialized: it lies in an authorized root, or
    /// it is the git working tree that contains one (a client that opened
    /// `repo/src` may index `repo`, but not the folders above `repo`).
    pub(crate) fn permits_init(&self, target: &Path) -> bool {
        self.roots.iter().any(|root| {
            target.starts_with(root)
                || (root.starts_with(target) && nearest_git_root(root).as_deref() == Some(target))
        })
    }

    /// Whether the index of the initialized project at `project` may be
    /// updated: the project lies in an authorized root, or it is the project
    /// that owns one.
    pub(crate) fn permits_project(&self, project: &Path) -> bool {
        self.roots
            .iter()
            .any(|root| project.starts_with(root) || root.starts_with(project))
    }

    /// The failure of a write outside every authorized root.
    pub(crate) fn refusal(&self, target: &Path) -> Failure {
        let allowed = if self.roots.is_empty() {
            "none: this server has no default project, the client reported no roots and the \
             host allowed none"
                .to_string()
        } else {
            self.roots
                .iter()
                .map(|root| root.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
        Failure::new(
            "UNAUTHORIZED_TARGET",
            format!(
                "'{}' is outside the locations this server may write. Authorized roots: {allowed}.",
                target.display()
            ),
            "Open the project as a workspace folder of the MCP client, start the server inside \
             it, or ask the user to run `tokensave init` or `tokensave sync` there.",
        )
    }
}

/// The nearest ancestor of `path` (itself included) with a `.git` entry.
fn nearest_git_root(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|dir| dir.join(".git").exists())
        .map(Path::to_path_buf)
}

/// Canonicalizes an explicit `path` argument: absolute, existing, a directory.
pub(crate) fn canonical_dir(path: &Path, argument: &str) -> Result<PathBuf, Failure> {
    if !path.is_absolute() {
        return Err(Failure::new(
            "INVALID_PATH",
            format!(
                "{argument} must be an absolute path, got '{}'",
                path.display()
            ),
            format!("Pass the absolute path of the project directory as {argument}."),
        ));
    }
    let canonical = dunce::canonicalize(path).map_err(|error| {
        Failure::new(
            "INVALID_PATH",
            format!("'{}' could not be resolved: {error}", path.display()),
            "Check that the directory exists and is readable.",
        )
    })?;
    if !canonical.is_dir() {
        return Err(Failure::new(
            "INVALID_PATH",
            format!("'{}' is not a directory", canonical.display()),
            format!("Pass a project directory as {argument}."),
        ));
    }
    Ok(canonical)
}

/// What `tokensave_init` does with a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InitTarget {
    /// Create and index a project at this root.
    Create(PathBuf),
    /// The directory already belongs to the initialized project at this root.
    Existing(PathBuf),
}

impl InitTarget {
    pub(crate) fn root(&self) -> &Path {
        match self {
            Self::Create(root) | Self::Existing(root) => root,
        }
    }
}

/// The init target for `dir`, a canonical directory.
///
/// `explicit` is a `path` the caller named: it is used as given unless it lies
/// in an initialized project, which is reported instead of nesting a second
/// index in it. A directory from the client's roots moves up to its git
/// working tree root, as `tokensave init` does for its working directory.
pub(crate) fn init_target(dir: &Path, explicit: bool) -> InitTarget {
    use crate::config::ProjectDiscovery;
    match crate::config::discover_project(dir) {
        ProjectDiscovery::Initialized(root) => InitTarget::Existing(canonical_or_self(root)),
        ProjectDiscovery::Incomplete(root) => InitTarget::Create(canonical_or_self(root)),
        ProjectDiscovery::Uninitialized { git_root } => {
            let root = if explicit {
                dir.to_path_buf()
            } else {
                git_root.unwrap_or_else(|| dir.to_path_buf())
            };
            InitTarget::Create(canonical_or_self(root))
        }
    }
}

pub(crate) fn canonical_or_self(path: PathBuf) -> PathBuf {
    dunce::canonicalize(&path).unwrap_or(path)
}

/// Picks the one target that every candidate agrees on, or explains why there
/// is none.
pub(crate) fn single_target<T: PartialEq + Clone>(
    candidates: &[T],
    describe: impl Fn(&T) -> String,
    tool: &str,
) -> Result<T, Failure> {
    let mut distinct: Vec<T> = Vec::new();
    for candidate in candidates {
        if !distinct.contains(candidate) {
            distinct.push(candidate.clone());
        }
    }
    match distinct.as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(Failure::new(
            "NO_TARGET",
            format!(
                "{tool} was called without path, and this server has no default project and no \
                 client root to use."
            ),
            "Pass path with the absolute path of the project.",
        )),
        several => Err(Failure::new(
            "AMBIGUOUS_TARGET",
            format!(
                "{tool} was called without path, and the client's roots name several projects: {}.",
                several.iter().map(&describe).collect::<Vec<_>>().join(", ")
            ),
            "Pass path with the one to use.",
        )),
    }
}

/// Maps an engine error to a failure. Lock contention gets its own code: the
/// call can simply be retried.
fn engine_failure(operation: &str, root: &Path, error: &TokenSaveError) -> Failure {
    match error {
        TokenSaveError::SyncLock { .. }
        | TokenSaveError::AutoSyncLock { .. }
        | TokenSaveError::BranchLock { .. } => Failure::new(
            "INDEX_BUSY",
            format!("Another process is indexing '{}': {error}", root.display()),
            format!("Retry {operation} once the running index or sync finishes."),
        ),
        TokenSaveError::Config { message } => Failure::new(
            "CONFIG_ERROR",
            format!("{operation} failed for '{}': {message}", root.display()),
            "Fix the project's .tokensave configuration, then retry.",
        ),
        error => Failure::new(
            "INDEX_FAILED",
            format!("{operation} failed for '{}': {error}", root.display()),
            "Retry once. If it fails again, call tokensave_sync with force: true, or ask the \
             user to run `tokensave sync --force`.",
        ),
    }
}

fn busy() -> Failure {
    Failure::new(
        "LIFECYCLE_BUSY",
        "Another tokensave_init or tokensave_sync call of this server is still running.",
        "Retry after it finishes.",
    )
}

/// Registers `cg` in the global registry, like the CLI does after an index or
/// a sync. Returns whether the project is registered afterwards.
async fn register(global_db: Option<&GlobalDb>, cg: &TokenSave) -> bool {
    if !crate::global_db::project_registration_enabled() {
        return false;
    }
    let tokens = cg.get_tokens_saved().await.unwrap_or(0);
    let opened;
    let db = if let Some(db) = global_db {
        db
    } else {
        let Some(db) = GlobalDb::open().await else {
            return false;
        };
        opened = db;
        &opened
    };
    db.upsert(cg.project_root(), tokens).await;
    let key = crate::global_db::normalize_project_key(cg.project_root());
    db.list_project_paths().await.contains(&key)
}

fn skipped_extensions(extensions: &[(String, usize)]) -> Value {
    extensions
        .iter()
        .take(MAX_SKIPPED_EXTENSIONS)
        .map(|(extension, files)| json!({ "extension": extension, "files": files }))
        .collect()
}

/// How `tokensave_init` handled the git exclusion of `.tokensave/`.
fn apply_git_exclude(root: &Path, requested: bool) -> &'static str {
    if !requested {
        return "skipped";
    }
    if !crate::config::project_state_is_in_repo(root) || !crate::config::is_inside_git_repo(root) {
        return "not_applicable";
    }
    if crate::config::is_in_gitignore(root) {
        return "already_excluded";
    }
    if crate::config::add_to_git_info_exclude(root) {
        "added"
    } else {
        "failed"
    }
}

/// Initializes and indexes `root`, which is not initialized yet.
pub(crate) async fn run_init(
    root: PathBuf,
    options: &InitOptions,
    global_db: Option<std::sync::Arc<GlobalDb>>,
    slot: &Slot,
) -> Result<Value, Failure> {
    if !options.allow_non_git && !crate::config::is_inside_git_repo(&root) {
        return Err(Failure::new(
            "NON_GIT_TARGET",
            crate::config::non_git_scan_warning(&root),
            "Initialize a git working tree instead, or pass allow_non_git: true after the user \
             confirms that this directory should be indexed.",
        ));
    }
    let Ok(permit) = std::sync::Arc::clone(slot).try_acquire_owned() else {
        return Err(busy());
    };
    let skip_folders = options.skip_folders.clone();
    let git_exclude = options.git_exclude;
    // Detached so a client that stops waiting cannot drop the index part-way
    // through its database writes.
    let task = tokio::spawn(async move {
        let _permit = permit;
        let mut cg = TokenSave::init(&root)
            .await
            .map_err(|error| engine_failure("tokensave_init", &root, &error))?;
        let git_exclude = apply_git_exclude(&root, git_exclude);
        cg.add_skip_folders(&skip_folders);
        let result = cg
            .index_all()
            .await
            .map_err(|error| engine_failure("tokensave_init", &root, &error))?;
        let registered = register(global_db.as_deref(), &cg).await;
        let warnings: Vec<String> = cg.warn_skipped_hidden_dirs().into_iter().collect();
        Ok(json!({
            "status": "initialized",
            "project_root": root.to_string_lossy(),
            "files": result.file_count,
            "nodes": result.node_count,
            "edges": result.edge_count,
            "duration_ms": result.duration_ms,
            "skipped_extensions": skipped_extensions(&result.skipped_extensions),
            "git_exclude": git_exclude,
            "registered": registered,
            "warnings": warnings,
        }))
    });
    task.await.unwrap_or_else(|error| {
        Err(Failure::new(
            "INDEX_FAILED",
            format!("tokensave_init stopped unexpectedly: {error}"),
            "Retry once, then check the server log.",
        ))
    })
}

/// Updates the index of the initialized project at `root`.
pub(crate) async fn run_sync(
    root: PathBuf,
    options: &SyncOptions,
    global_db: Option<std::sync::Arc<GlobalDb>>,
    slot: &Slot,
) -> Result<Value, Failure> {
    let Ok(permit) = std::sync::Arc::clone(slot).try_acquire_owned() else {
        return Err(busy());
    };
    let skip_folders = options.skip_folders.clone();
    let force = options.force;
    let task = tokio::spawn(async move {
        let _permit = permit;
        let opened = if force {
            TokenSave::open_rebuilding_failed_migration(&root).await
        } else {
            TokenSave::open(&root).await
        };
        let mut cg = opened.map_err(|error| engine_failure("tokensave_sync", &root, &error))?;
        cg.add_skip_folders(&skip_folders);
        let mut summary = if force {
            let result = cg
                .index_all()
                .await
                .map_err(|error| engine_failure("tokensave_sync", &root, &error))?;
            json!({
                "mode": "full",
                "files": result.file_count,
                "nodes": result.node_count,
                "edges": result.edge_count,
                "duration_ms": result.duration_ms,
                "skipped_extensions": skipped_extensions(&result.skipped_extensions),
            })
        } else {
            let result = cg
                .sync()
                .await
                .map_err(|error| engine_failure("tokensave_sync", &root, &error))?;
            let skipped_paths: Vec<Value> = result
                .skipped_paths
                .iter()
                .take(MAX_SKIPPED_PATHS)
                .map(|(path, reason)| json!({ "path": path, "reason": reason }))
                .collect();
            json!({
                "mode": "incremental",
                "files_added": result.files_added,
                "files_modified": result.files_modified,
                "files_removed": result.files_removed,
                "duration_ms": result.duration_ms,
                "skipped_paths": skipped_paths,
                "skipped_paths_total": result.skipped_paths.len(),
                "skipped_extensions": skipped_extensions(&result.skipped_extensions),
            })
        };
        let registered = register(global_db.as_deref(), &cg).await;
        let warnings: Vec<String> = cg.warn_skipped_hidden_dirs().into_iter().collect();
        if let Some(object) = summary.as_object_mut() {
            object.insert("status".into(), json!("synced"));
            object.insert("project_root".into(), json!(root.to_string_lossy()));
            object.insert(
                "branch".into(),
                json!(cg.serving_branch().map(str::to_owned)),
            );
            object.insert("registered".into(), json!(registered));
            object.insert("warnings".into(), json!(warnings));
        }
        Ok(summary)
    });
    task.await.unwrap_or_else(|error| {
        Err(Failure::new(
            "INDEX_FAILED",
            format!("tokensave_sync stopped unexpectedly: {error}"),
            "Retry once, then check the server log.",
        ))
    })
}

/// The ranges `tokensave_gain` accepts, as `tokensave gain --range` does.
pub(crate) const RANGES: &[&str] = &["today", "7d", "30d", "month", "all"];
/// The default range, as `tokensave gain`'s.
pub(crate) const DEFAULT_RANGE: &str = "30d";
/// The groupings `tokensave_gain` accepts.
pub(crate) const GROUPINGS: &[&str] = &["total", "day", "tool"];

/// The start (UNIX seconds, UTC) of `range` at `now`, or `None` for an
/// unknown range.
pub(crate) fn range_start(range: &str, now: u64) -> Option<u64> {
    match range {
        "today" => Some(now - now % SECONDS_PER_DAY),
        "7d" => Some(now.saturating_sub(7 * SECONDS_PER_DAY)),
        "30d" => Some(now.saturating_sub(30 * SECONDS_PER_DAY)),
        "month" => {
            let days = now / SECONDS_PER_DAY;
            let day_of_month = day_of_month(days);
            Some((days - (day_of_month - 1)) * SECONDS_PER_DAY)
        }
        "all" => Some(0),
        _ => None,
    }
}

/// Day of the month (1-31) of `days` since 1970-01-01 (Hinnant's
/// civil-from-days algorithm).
fn day_of_month(days: u64) -> u64 {
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    doy - (153 * mp + 2) / 5 + 1
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Validates the range and grouping of `options`.
pub(crate) fn gain_selection(options: &GainOptions) -> Result<(String, String), Failure> {
    let range = options
        .range
        .clone()
        .unwrap_or_else(|| DEFAULT_RANGE.to_string());
    if !RANGES.contains(&range.as_str()) {
        return Err(Failure::new(
            "INVALID_ARGUMENT",
            format!("unknown range '{range}'"),
            format!("Pass range as one of: {}.", RANGES.join(", ")),
        ));
    }
    let group_by = options
        .group_by
        .clone()
        .unwrap_or_else(|| "total".to_string());
    if !GROUPINGS.contains(&group_by.as_str()) {
        return Err(Failure::new(
            "INVALID_ARGUMENT",
            format!("unknown group_by '{group_by}'"),
            format!("Pass group_by as one of: {}.", GROUPINGS.join(", ")),
        ));
    }
    Ok((range, group_by))
}

/// Reports the savings ledger for `project` (all projects when `None`).
pub(crate) async fn run_gain(
    db: &GlobalDb,
    project: Option<&Path>,
    range: &str,
    group_by: &str,
) -> Value {
    let since = range_start(range, now_secs()).unwrap_or(0) as i64;
    let key = project.map(crate::global_db::normalize_project_key);
    let host = crate::host_services::get();
    let total = db.sum_savings(key.as_deref(), since).await;
    let mut summary = json!({
        "range": range,
        "since": since,
        "project": key.clone().map_or(Value::String("ALL".into()), Value::String),
        "group_by": group_by,
        "saved_tokens": total.saved_tokens,
        "calls": total.calls,
    });
    let usd = host.estimate_usd_saved(total.saved_tokens);
    let Some(object) = summary.as_object_mut() else {
        return success(summary);
    };
    if let Some(usd) = usd {
        object.insert("usd".into(), json!(usd));
    }
    match group_by {
        "day" => {
            let days: Vec<Value> = db
                .savings_history(key.as_deref(), since)
                .await
                .into_iter()
                .map(|day| {
                    let mut row = json!({
                        "day": day.day,
                        "saved_tokens": day.saved_tokens,
                        "calls": day.calls,
                    });
                    if let (Some(usd), Some(row)) = (
                        host.estimate_usd_saved(day.saved_tokens),
                        row.as_object_mut(),
                    ) {
                        row.insert("usd".into(), json!(usd));
                    }
                    row
                })
                .collect();
            object.insert("days".into(), Value::Array(days));
        }
        "tool" => {
            let tools = db.savings_by_tool(key.as_deref(), since).await;
            object.insert("tools".into(), json!(tools));
        }
        _ => {}
    }
    success(summary)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn ranges_match_the_cli() {
        // 2026-12-16T13:20:00Z
        let now = 1_797_379_200 + 13 * 3600 + 20 * 60;
        assert_eq!(range_start("all", now), Some(0));
        assert_eq!(range_start("today", now), Some(1_797_379_200));
        assert_eq!(range_start("7d", now), Some(now - 7 * SECONDS_PER_DAY));
        assert_eq!(range_start("30d", now), Some(now - 30 * SECONDS_PER_DAY));
        // 2026-12-01T00:00:00Z
        assert_eq!(range_start("month", now), Some(1_796_083_200));
        assert_eq!(range_start("year", now), None);
    }

    #[test]
    fn day_of_month_handles_month_and_leap_boundaries() {
        assert_eq!(day_of_month(0), 1); // 1970-01-01
        assert_eq!(day_of_month(59), 1); // 1970-03-01
        assert_eq!(day_of_month(11_016), 29); // 2000-02-29
        assert_eq!(day_of_month(11_017), 1); // 2000-03-01
    }

    #[test]
    fn gain_selection_validates_its_enums() {
        let defaults = gain_selection(&GainOptions::default()).unwrap();
        assert_eq!(defaults, ("30d".to_string(), "total".to_string()));
        let bad_range = GainOptions {
            range: Some("year".into()),
            ..GainOptions::default()
        };
        assert_eq!(
            gain_selection(&bad_range).unwrap_err().code,
            "INVALID_ARGUMENT"
        );
        let bad_group = GainOptions {
            group_by: Some("agent".into()),
            ..GainOptions::default()
        };
        assert_eq!(
            gain_selection(&bad_group).unwrap_err().code,
            "INVALID_ARGUMENT"
        );
    }

    #[test]
    fn writes_stay_inside_authorized_roots() {
        let parent = tempfile::tempdir().unwrap();
        let repo = dunce::canonicalize(parent.path()).unwrap().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("src/inner")).unwrap();
        let outside = dunce::canonicalize(parent.path()).unwrap();

        let auth = Authorization::new([repo.join("src").as_path()]);
        assert!(auth.permits_init(&repo.join("src")));
        assert!(auth.permits_init(&repo.join("src/inner")));
        // The git working tree that contains the root may be indexed.
        assert!(auth.permits_init(&repo));
        // Folders above it may not.
        assert!(!auth.permits_init(&outside));

        assert!(auth.permits_project(&repo));
        assert!(auth.permits_project(&repo.join("src/inner")));
        let sibling = outside.join("other");
        std::fs::create_dir_all(&sibling).unwrap();
        assert!(!auth.permits_project(&sibling));

        let nobody = Authorization::new(std::iter::empty());
        assert!(!nobody.permits_init(&repo));
        assert_eq!(nobody.refusal(&repo).code, "UNAUTHORIZED_TARGET");
    }

    #[test]
    fn relative_and_missing_paths_are_invalid() {
        assert_eq!(
            canonical_dir(Path::new("relative/dir"), "path")
                .unwrap_err()
                .code,
            "INVALID_PATH"
        );
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        assert_eq!(
            canonical_dir(&missing, "path").unwrap_err().code,
            "INVALID_PATH"
        );
        let file = dir.path().join("file");
        std::fs::write(&file, "x").unwrap();
        assert_eq!(
            canonical_dir(&file, "path").unwrap_err().code,
            "INVALID_PATH"
        );
    }

    #[test]
    fn single_target_rejects_ambiguity() {
        let describe = |s: &String| s.clone();
        assert_eq!(
            single_target(&["a".to_string(), "a".to_string()], describe, INIT_TOOL).unwrap(),
            "a"
        );
        assert_eq!(
            single_target::<String>(&[], describe, INIT_TOOL)
                .unwrap_err()
                .code,
            "NO_TARGET"
        );
        assert_eq!(
            single_target(&["a".to_string(), "b".to_string()], describe, INIT_TOOL)
                .unwrap_err()
                .code,
            "AMBIGUOUS_TARGET"
        );
    }

    #[test]
    fn options_reject_unknown_fields() {
        assert!(serde_json::from_value::<InitOptions>(json!({"graph_root": "/x"})).is_err());
        let init: InitOptions = serde_json::from_value(json!({})).unwrap();
        assert!(init.git_exclude);
        assert!(!init.allow_non_git);
        assert!(serde_json::from_value::<SyncOptions>(json!({"force": "yes"})).is_err());
    }
}
