//! The stdio MCP server startup shared by every host (`tokensave serve` and
//! the native agent plugins).
//!
//! [`run`] resolves the project to serve, opens its index, starts the server
//! and runs it until the client leaves, the idle timeout passes or a signal
//! arrives. Project resolution tries, in order:
//!
//! 1. an explicit [`ServeOptions::path`], which never falls back: a folder
//!    without an index gets no default project (#606);
//! 2. the project that owns the working directory, opened through
//!    [`ServeHost::open_implicit`];
//! 3. the main checkout of a linked worktree, when it opts into sharing;
//! 4. outside Git checkouts, the projects registered in the global database,
//!    matched against the working directory;
//! 5. the roots of the MCP `initialize` request, peeked from stdin and
//!    replayed to the server.
//!
//! When nothing resolves, the server starts with no default project and lists
//! the registered projects, so tool calls can still pass `graph_root`.
//!
//! The steps that differ between hosts sit behind [`ServeHost`]. The
//! [`DefaultServeHost`] opens existing indexes only: it never initializes or
//! indexes a repository.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use crate::debug_log::Level;
use crate::errors::{Result, TokenSaveError};
use crate::mcp::transport::{StdioReader, StdioWriter};
use crate::mcp::{McpReader, McpServer, McpTransport, StdioTransport};
use crate::tokensave::TokenSave;

/// Turns the server off when set to `true` (checked before [`LEGACY_DISABLE_ENV`]).
pub const DISABLE_ENV: &str = "TOKENSAVE_DISABLE_SERVER";
/// The older spelling of [`DISABLE_ENV`] (#19), used only when it is unset or
/// not `true`/`false`.
pub const LEGACY_DISABLE_ENV: &str = "DISABLE_TOKENSAVE";
/// Prefix of the diagnostics `serve` writes to stderr.
const LOG_PREFIX: &str = "[tokensave]";
/// How often the orphaned-parent watcher checks the parent process. Slow on
/// purpose: an orphan wastes memory until it is noticed, which is a
/// minute-scale problem, and this polls for the entire life of every server.
#[cfg(unix)]
const ORPHAN_POLL: Duration = Duration::from_secs(30);

/// Command-line choices of a `serve` run.
#[derive(Debug, Clone, Default)]
pub struct ServeOptions {
    /// An explicit project root (`--path`). Without an index there, the server
    /// gets no default project instead of a fallback.
    pub path: Option<String>,
    /// Report per-call timings (`--timings`).
    pub timings: bool,
    /// Stop after this long without a request.
    pub idle_timeout: Option<Duration>,
    /// Start the filesystem watcher even when the user configuration leaves it
    /// off (`--watch`, #937).
    pub watch: bool,
}

/// A boxed future returned by [`ServeHost`] methods, so the trait stays
/// usable as `&dyn ServeHost`.
pub type HostFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The `serve` steps that differ between hosts.
pub trait ServeHost: Send + Sync {
    /// Opens the project discovered from the working directory, before any
    /// fallback runs. `project_path` is the discovered project root, or the
    /// working directory when no project owns it.
    ///
    /// The default opens an existing index only ([`ensure_initialized`]). The
    /// CLI overrides it to initialize a repository when `auto_init` allows it
    /// (#876). An error of kind [`TokenSaveError::SyncLock`] stops `serve`;
    /// any other error moves on to the fallbacks.
    fn open_implicit<'a>(&'a self, project_path: &'a Path) -> HostFuture<'a, Result<TokenSave>> {
        Box::pin(ensure_initialized(project_path))
    }

    /// Called once a project is open, before the server starts. The CLI warns
    /// here about an index whose scope looks wrong. The default does nothing.
    fn on_project_opened(&self, _project_root: &Path) {}

    /// Directories where the lifecycle tools (`tokensave_init`,
    /// `tokensave_sync`) may write, besides the served project and the MCP
    /// client's roots. A host that manages its own workspace, such as a
    /// standalone integration with no `roots` capability, names it here. The
    /// default allows none.
    fn lifecycle_roots(&self) -> Vec<PathBuf> {
        Vec::new()
    }
}

/// The [`ServeHost`] defaults: serve existing indexes, never create one.
#[derive(Debug, Clone, Copy, Default)]
pub struct DefaultServeHost;

impl ServeHost for DefaultServeHost {}

/// Whether the environment turns the server off ([`DISABLE_ENV`], then
/// [`LEGACY_DISABLE_ENV`]). A host checks it before [`run`], which also checks
/// it and returns at once.
pub fn disabled_by_env() -> bool {
    server_disabled_from_env(
        std::env::var(DISABLE_ENV).ok().as_deref(),
        std::env::var(LEGACY_DISABLE_ENV).ok().as_deref(),
    )
}

fn server_disabled_from_env(canonical: Option<&str>, legacy: Option<&str>) -> bool {
    match canonical {
        Some("true") => true,
        Some("false") => false,
        Some(_) | None => legacy == Some("true"),
    }
}

/// Runs the stdio MCP server until the client leaves, the idle timeout passes
/// or a signal arrives, then shuts it down.
///
/// Returns at once when [`disabled_by_env`] is true, so the host exits
/// cleanly and does not retry. Call it inside a multi-threaded Tokio runtime
/// with I/O and time enabled.
///
/// After it returns, end the process with [`std::process::exit`] instead of
/// dropping the runtime: `tokio::io::stdin()` reads on a blocking thread that
/// cannot be cancelled, so dropping the runtime would wait for a read that
/// never completes while the client keeps stdin open (#450/#436). `run` has
/// already shut the server down, flushed the profiler and stdout, and taken
/// the process out of the server registry.
pub async fn run(options: ServeOptions, host: &dyn ServeHost) -> Result<()> {
    if disabled_by_env() {
        return Ok(());
    }
    let original_cwd = std::env::current_dir().ok();
    // An explicit path is a deliberate choice of project root (possibly a
    // different repository than the working directory, #201); only
    // discovered roots get the fallbacks.
    let explicit_path = options.path.is_some();
    // What the host actually launched, kept apart from what was resolved: a
    // process lister shows only the former, and the server registry has to be
    // readable against both (#421).
    let path_for_registry = options.path.clone();
    let project_path = crate::config::resolve_path_with_discovery(options.path.clone());
    // The first stdin line, when a fallback read it to look for `initialize`
    // roots. It is replayed so the server still answers it.
    let mut peeked_line: Option<String> = None;
    // The registered projects, loaded at most once and only when discovery
    // fails: every fallback and a server with no default project read the same
    // list (#606).
    let mut registered: Option<Vec<RegisteredProject>> = None;
    // Split before resolving: the MCP-roots fallback peeks the first line
    // through the server's own reader, so requests the client sent right
    // after `initialize` stay buffered for the server instead of being lost.
    // The server reads the next request while it is still answering the
    // previous one, hence two halves (#685).
    let (mut reader, writer) = StdioTransport::new().split();

    let opened = if explicit_path {
        ensure_initialized(&project_path).await
    } else {
        host.open_implicit(&project_path).await
    };
    let cg = match opened {
        Ok(cg) => Some(cg),
        Err(error @ TokenSaveError::SyncLock { .. }) if !explicit_path => return Err(error),
        // An explicit path names the project to serve. A folder without an
        // index gets no default project rather than whichever registered
        // project a fallback would pick (#606).
        Err(_) if explicit_path => None,
        Err(_) => {
            let mut fallback = original_cwd
                .as_deref()
                .and_then(crate::worktree::shared_index_root);
            if fallback.is_none() {
                let projects = registered.insert(load_registered_projects().await);
                fallback = original_cwd
                    .as_deref()
                    .and_then(|cwd| resolve_serve_from_global_db(projects, cwd));
                if fallback.is_none() {
                    fallback =
                        resolve_serve_from_mcp_roots(&mut reader, &mut peeked_line, projects).await;
                }
            }
            match fallback {
                Some(path) => Some(ensure_initialized(&path).await?),
                None => None,
            }
        }
    };
    let profiler = match cg.as_ref() {
        Some(cg) => crate::profile::Profiler::start_for_project(cg.project_root()),
        None => crate::profile::Profiler::start_from_environment(),
    };

    let Some(cg) = cg else {
        // No project resolved (#606). Serve with no default project: tool
        // calls can still reach every registered project through
        // `graph_root`.
        eprintln!(
            "{LOG_PREFIX} no TokenSave index found at '{}'; serving with no default project \
             — run `tokensave init` or call tokensave_init in the intended checkout, or pass \
             graph_root explicitly",
            project_path.display()
        );
        let registered = match registered {
            Some(registered) => registered,
            None => load_registered_projects().await,
        };
        let registered = registered
            .iter()
            .map(|project| project.path().to_string_lossy().into_owned())
            .collect();
        // No index is open, so the per-project startup below does not apply:
        // no host callback, memory baseline or server registry entry.
        crate::cancel::install_signal_handlers();
        watch_for_orphaning();
        let server = McpServer::new_without_project(registered).await;
        apply_disabled_tool_areas(&server);
        server.set_lifecycle_roots(host.lifecycle_roots());
        let served = Box::pin(run_mcp_server(
            &server,
            &options,
            reader,
            writer,
            peeked_line,
        ))
        .await;
        finish(profiler);
        return served;
    };

    // Set the shutdown flag the instant a signal arrives, rather than only
    // when the run loop next looks: its own signal stream is polled only while
    // it waits for a request, so a signal during a long sync would otherwise
    // wait for that sync (#450).
    crate::cancel::install_signal_handlers();
    watch_for_orphaning();
    host.on_project_opened(cg.project_root());

    // Memory instrumentation (#253): mark this process as a long-lived MCP
    // server and take a baseline sample.
    crate::memstats::init("serve", cg.project_root());
    crate::memstats::record("start");

    // Record which server holds which index, now that the index is open
    // (#421). Most servers carry no project in argv, because the host supplies
    // it through the working directory, the global database or MCP roots.
    crate::servers::register(
        cg.project_root(),
        &cg.db_path(),
        path_for_registry.as_deref(),
    );

    let scope_prefix = original_cwd.and_then(|cwd| {
        let root = cg
            .project_root()
            .canonicalize()
            .unwrap_or_else(|_| cg.project_root().to_path_buf());
        let cwd = cwd.canonicalize().unwrap_or(cwd);
        // A shared index is scoped to the corresponding directory in its
        // checkout. The physical nested-worktree directory is excluded from
        // the main index by design.
        let counterpart = (!explicit_path && cg.get_config().share_with_worktrees)
            .then(|| crate::worktree::main_checkout_counterpart(&cwd))
            .flatten()
            .filter(|path| path.starts_with(&root));
        scope_prefix(counterpart.as_deref().unwrap_or(&cwd), &root)
    });
    let server = if explicit_path {
        McpServer::new_explicit_root(cg, scope_prefix).await
    } else {
        McpServer::new(cg, scope_prefix).await
    };
    apply_disabled_tool_areas(&server);
    server.set_lifecycle_roots(host.lifecycle_roots());
    // Opt-in filesystem watcher (#937): off unless the user configuration or
    // the option turns it on, beside the on-demand staleness check.
    let user_config = crate::user_config::UserConfig::load();
    if options.watch || user_config.filesystem_watch_enabled {
        server.start_filesystem_watch(crate::mcp::fs_watch::WatchSettings::from_debounce_setting(
            &user_config.watcher_debounce,
        ));
    }
    let served = Box::pin(run_mcp_server(
        &server,
        &options,
        reader,
        writer,
        peeked_line,
    ))
    .await;
    // A hard kill skips this; the registry reaps dead entries on startup and
    // on read.
    crate::servers::unregister();
    finish(profiler);
    served
}

/// The working directory relative to the project root, when the server starts
/// in a subdirectory, so results default to that part of the project.
fn scope_prefix(cwd: &Path, project_root: &Path) -> Option<String> {
    cwd.strip_prefix(project_root)
        .ok()
        .filter(|relative| !relative.as_os_str().is_empty())
        .map(|relative| relative.to_string_lossy().into_owned())
}

/// Runs the server on stdio, then shuts it down.
async fn run_mcp_server(
    server: &Arc<McpServer>,
    options: &ServeOptions,
    reader: StdioReader,
    mut writer: StdioWriter,
    peeked_line: Option<String>,
) -> Result<()> {
    server.set_timings_enabled(options.timings);
    if let Some(line) = peeked_line {
        Box::pin(server.handle_and_write(&line, &mut writer)).await;
    }
    // Boxed, as every await on the server's large request future.
    Box::pin(server.run_with_halves(reader, writer, options.idle_timeout)).await?;
    server.shutdown().await;
    Ok(())
}

/// Flushes what `process::exit` would skip: the profiler, the shutdown log
/// event and stdout. A response written just before a signal must still reach
/// the client.
fn finish(profiler: Option<crate::profile::Profiler>) {
    use std::io::Write;
    if let Some(profiler) = profiler {
        profiler.shutdown();
    }
    crate::debug_log::event(
        crate::debug_log::Level::Info,
        "mcp",
        "shutdown",
        || serde_json::json!({ "success": true }),
    );
    let _ = std::io::stdout().flush();
}

/// Hides the tool areas that `disabled_tool_areas` in the user configuration
/// names, and warns about each name that is not a tool area.
fn apply_disabled_tool_areas(server: &McpServer) {
    let unknown =
        server.set_disabled_tool_areas(&crate::user_config::disabled_tool_areas_setting());
    if !unknown.is_empty() {
        eprintln!(
            "{LOG_PREFIX} `{}` in the user configuration names no tool area: {}",
            crate::mcp::tools::DISABLED_TOOL_AREAS_SETTING,
            unknown.join(", ")
        );
    }
}

/// Exits when the process that launched the server is gone (#450).
///
/// A server whose host died keeps its index mapped and answers nothing,
/// because stdin never reaches EOF once the parent's end of the pipe is
/// inherited elsewhere. A reparented process is unambiguous on Unix: its
/// parent becomes PID 1 (or a subreaper), never the PID it started with.
#[cfg(unix)]
fn watch_for_orphaning() {
    let original = std::os::unix::process::parent_id();
    // A server started by PID 1 (a launchd or systemd unit) has no parent to
    // lose, and would otherwise exit on its first check.
    if original <= 1 {
        return;
    }
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(ORPHAN_POLL).await;
            if std::os::unix::process::parent_id() != original {
                eprintln!("{LOG_PREFIX} parent process {original} is gone; shutting down");
                crate::cancel::request();
                return;
            }
        }
    });
}

/// No reparenting signal to watch for off Unix.
#[cfg(not(unix))]
fn watch_for_orphaning() {}

/// Opens an existing project, or tells the user to run `tokensave init` first.
pub async fn ensure_initialized(project_path: &Path) -> Result<TokenSave> {
    if TokenSave::is_initialized(project_path) {
        return TokenSave::open(project_path).await;
    }
    Err(TokenSaveError::Config {
        message: format!(
            "no TokenSave index found at '{}' — run 'tokensave init' first",
            project_path.display()
        ),
    })
}

/// A project registered in the global database whose index still exists.
struct RegisteredProject {
    /// The path as the global database recorded it.
    path: PathBuf,
    /// The path canonicalized once at load, `None` if that failed.
    canonical: Option<PathBuf>,
}

impl RegisteredProject {
    fn path(&self) -> &Path {
        &self.path
    }
}

/// Loads the registered projects whose index still exists, probing each one's
/// directory exactly once, all of them concurrently.
///
/// Startup consults this list up to three times when no project resolves. A
/// path on a slow or unreachable volume (a disconnected network share, a WSL
/// path that boots its VM, a sleeping external drive) costs seconds per probe,
/// so probing once, in parallel, bounds startup at the slowest single path
/// (#606).
async fn load_registered_projects() -> Vec<RegisteredProject> {
    let Some(gdb) = crate::global_db::GlobalDb::open().await else {
        eprintln!("{LOG_PREFIX} could not open the global project registry at startup");
        return Vec::new();
    };
    let mut paths = gdb.list_project_paths().await;
    drop(gdb);
    paths.sort();
    paths.dedup();
    let probes: Vec<_> = paths
        .into_iter()
        .map(|path| tokio::task::spawn_blocking(move || probe_registered_project(path)))
        .collect();
    let mut registered = Vec::with_capacity(probes.len());
    for probe in probes {
        if let Ok(Some(project)) = probe.await {
            registered.push(project);
        }
    }
    registered
}

/// Probes one registered path: `None` once its index is gone from disk, or
/// when the path is the home directory and its "index" is a stray database in
/// the global state directory (#1152). Such a registration would otherwise be
/// an ancestor of every working directory and win the global-database
/// fallback.
fn probe_registered_project(path: String) -> Option<RegisteredProject> {
    let path = PathBuf::from(path);
    if !crate::config::holds_project_index(&path) {
        return None;
    }
    let canonical = path.canonicalize().ok();
    Some(RegisteredProject { path, canonical })
}

/// Fallback: picks the registered project that best matches the working
/// directory. A project that contains it wins over one below it; among
/// several, the most specific path wins. Several unrelated projects are
/// ambiguous and resolve nothing.
fn resolve_serve_from_global_db(registered: &[RegisteredProject], cwd: &Path) -> Option<PathBuf> {
    // Registration is a convenience when the launcher has no checkout.
    // It must not bypass checkout isolation or the host's auto-init policy.
    if crate::worktree::CheckoutIdentity::resolve(cwd).is_some() {
        return None;
    }
    let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let selected = select_registered_project(registered, &cwd);
    if selected.is_none() && registered.len() > 1 {
        eprintln!("Multiple tokensave projects found — pass -p <path> to select one:");
        for project in registered {
            eprintln!("  {}", project.path.display());
        }
    }
    selected
}

/// The registered project to serve from `cwd` (already canonicalized), if
/// one is unambiguous. See [`resolve_serve_from_global_db`] for the rule.
fn select_registered_project(registered: &[RegisteredProject], cwd: &Path) -> Option<PathBuf> {
    if let [only] = registered {
        return Some(only.path.clone());
    }

    // The working directory is inside a project: the deepest one wins.
    let ancestor = registered
        .iter()
        .filter_map(|project| {
            let canonical = project.canonical.as_ref()?;
            cwd.starts_with(canonical)
                .then(|| (canonical.components().count(), &project.path))
        })
        .max_by_key(|(depth, _)| *depth);
    if let Some((_, best)) = ancestor {
        return Some(best.clone());
    }

    // A project is under the working directory: the shallowest one wins.
    registered
        .iter()
        .filter_map(|project| {
            let canonical = project.canonical.as_ref()?;
            canonical
                .starts_with(cwd)
                .then(|| (canonical.components().count(), &project.path))
        })
        .min_by_key(|(depth, _)| *depth)
        .map(|(_, best)| best.clone())
}

/// Last fallback: reads the first stdin line, the MCP `initialize` request,
/// and serves the first of its `roots` that is a registered project or lies
/// inside an indexed one. The line is read through the server's own `reader`
/// and stored in `out`, so the caller can replay it to the server.
async fn resolve_serve_from_mcp_roots(
    reader: &mut impl McpReader,
    out: &mut Option<String>,
    registered: &[RegisteredProject],
) -> Option<PathBuf> {
    // The first non-empty line, which should be the `initialize` request.
    let line = loop {
        match reader.read_line().await {
            Ok(Some(line)) if !line.trim().is_empty() => break line.trim().to_string(),
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => return None,
        }
    };
    let parsed: Option<serde_json::Value> = serde_json::from_str(&line).ok();
    *out = Some(line);
    let parsed = parsed?;
    let roots = parsed.pointer("/params/roots").and_then(|v| v.as_array())?;
    for root in roots {
        let uri = root.get("uri").and_then(|v| v.as_str()).unwrap_or_default();
        let Some(root_path) = crate::mcp::roots::root_uri_to_path(uri) else {
            log_root_choice(Level::Debug, "root_skipped", uri);
            continue;
        };
        if let Some(hit) = find_registered_project(registered, &root_path) {
            log_root_choice(Level::Info, "root_registered", &hit.to_string_lossy());
            return Some(hit);
        }
        if let Some(discovered) = crate::mcp::roots::discover_project_for_root(&root_path) {
            log_root_choice(
                Level::Info,
                "root_discovered",
                &discovered.to_string_lossy(),
            );
            return Some(discovered);
        }
    }
    None
}

/// Records which MCP root the last fallback skipped or chose.
fn log_root_choice(level: Level, event: &'static str, path: &str) {
    crate::debug_log::event(
        level,
        "serve",
        event,
        || serde_json::json!({ "path": path }),
    );
}

/// Finds the registered project that names the same directory as `root_path`.
///
/// Compares canonically as well as literally, so `D:\Dev\app` and
/// `D:/Dev/app` match. A path that cannot be canonicalized (it does not
/// exist) is still compared literally. Returns the registered spelling, so
/// later comparisons keep working against what the global database recorded.
fn find_registered_project(registered: &[RegisteredProject], root_path: &Path) -> Option<PathBuf> {
    let canonical_root = root_path.canonicalize().ok();
    registered
        .iter()
        .find(|project| {
            project.path == root_path
                || match (project.canonical.as_ref(), canonical_root.as_ref()) {
                    (Some(a), Some(b)) => a == b,
                    _ => false,
                }
        })
        .map(|project| project.path.clone())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::{
        find_registered_project, probe_registered_project, scope_prefix, select_registered_project,
        server_disabled_from_env, RegisteredProject,
    };
    use std::path::{Path, PathBuf};

    fn registered(paths: Vec<String>) -> Vec<RegisteredProject> {
        paths
            .into_iter()
            .map(|path| {
                let path = PathBuf::from(path);
                let canonical = path.canonicalize().ok();
                RegisteredProject { path, canonical }
            })
            .collect()
    }

    /// A project directory with an index file, as `probe_registered_project`
    /// sees one.
    fn indexed(dir: &Path) -> String {
        let state = crate::config::get_tokensave_dir(dir);
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(state.join("tokensave.db"), b"").unwrap();
        dir.to_string_lossy().into_owned()
    }

    #[test]
    fn canonical_server_disable_env_controls_serve() {
        assert!(server_disabled_from_env(Some("true"), None));
        assert!(!server_disabled_from_env(Some("false"), None));
        assert!(!server_disabled_from_env(None, None));
    }

    #[test]
    fn legacy_server_disable_env_remains_compatible() {
        assert!(server_disabled_from_env(None, Some("true")));
        assert!(!server_disabled_from_env(None, Some("false")));
        assert!(!server_disabled_from_env(None, Some("1")));
    }

    #[test]
    fn canonical_server_disable_env_has_precedence() {
        assert!(server_disabled_from_env(Some("true"), Some("false")));
        assert!(!server_disabled_from_env(Some("false"), Some("true")));
        assert!(server_disabled_from_env(Some("TRUE"), Some("true")));
        assert!(server_disabled_from_env(Some("1"), Some("true")));
        assert!(server_disabled_from_env(Some(""), Some("true")));
    }

    #[test]
    fn scope_prefix_is_the_subdirectory_below_the_root() {
        let root = Path::new("/work/repo");
        let expected = Path::new("src").join("mcp");
        assert_eq!(
            scope_prefix(&root.join("src").join("mcp"), root),
            Some(expected.to_string_lossy().into_owned())
        );
    }

    #[test]
    fn scope_prefix_is_none_at_the_root_or_outside_it() {
        let root = Path::new("/work/repo");
        assert_eq!(scope_prefix(root, root), None);
        assert_eq!(scope_prefix(Path::new("/elsewhere"), root), None);
    }

    #[test]
    fn registered_match_literal_even_when_the_path_does_not_exist() {
        // Canonicalization fails on a missing path; the literal comparison
        // must still hold on its own.
        let tmp = tempfile::TempDir::new().unwrap();
        let missing = tmp.path().join("missing");
        assert!(!missing.exists());
        let projects = registered(vec![missing.to_string_lossy().into_owned()]);
        assert_eq!(find_registered_project(&projects, &missing), Some(missing));
    }

    #[test]
    fn registered_match_via_canonicalization_returns_the_registered_spelling() {
        // `project/../project` names the same directory as `project`; only
        // canonicalization can equate the two spellings.
        let tmp = tempfile::TempDir::new().unwrap();
        let project = tmp.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let projects = registered(vec![project.to_string_lossy().into_owned()]);
        let alias = project.join("..").join("project");
        assert_ne!(alias.as_path(), project.as_path());
        assert_eq!(
            find_registered_project(&projects, &alias),
            Some(project.clone())
        );
    }

    #[test]
    fn registered_mismatch_between_two_existing_directories() {
        let tmp = tempfile::TempDir::new().unwrap();
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        let projects = registered(vec![a.to_string_lossy().into_owned()]);
        assert_eq!(find_registered_project(&projects, &b), None);
    }

    #[test]
    fn probe_drops_a_registered_project_whose_index_is_gone() {
        let tmp = tempfile::TempDir::new().unwrap();
        let kept = indexed(&tmp.path().join("kept"));
        let gone = tmp.path().join("gone").to_string_lossy().into_owned();
        assert!(probe_registered_project(kept).is_some());
        assert!(probe_registered_project(gone).is_none());
    }

    #[test]
    fn selection_prefers_the_deepest_project_containing_cwd() {
        let tmp = tempfile::TempDir::new().unwrap();
        let outer = tmp.path().join("outer");
        let inner = outer.join("inner");
        let projects = registered(vec![indexed(&outer), indexed(&inner)]);
        let cwd = inner.join("src");
        std::fs::create_dir_all(&cwd).unwrap();
        let cwd = cwd.canonicalize().unwrap();
        assert_eq!(select_registered_project(&projects, &cwd), Some(inner));
    }

    #[test]
    fn selection_falls_back_to_the_shallowest_project_under_cwd() {
        let tmp = tempfile::TempDir::new().unwrap();
        let near = tmp.path().join("near");
        let far = tmp.path().join("a").join("b").join("far");
        let projects = registered(vec![indexed(&far), indexed(&near)]);
        let cwd = tmp.path().canonicalize().unwrap();
        assert_eq!(select_registered_project(&projects, &cwd), Some(near));
    }

    #[test]
    fn selection_is_ambiguous_for_unrelated_projects_and_trivial_for_one() {
        let tmp = tempfile::TempDir::new().unwrap();
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let outside = outside.canonicalize().unwrap();
        let both = registered(vec![indexed(&a), indexed(&b)]);
        assert_eq!(select_registered_project(&both, &outside), None);
        let one = registered(vec![a.to_string_lossy().into_owned()]);
        assert_eq!(select_registered_project(&one, &outside), Some(a));
    }
}
