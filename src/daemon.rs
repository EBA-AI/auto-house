use std::collections::VecDeque;
use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::cache::{
    AppConfig, MemoryCache, load_config, pid_path, runtime_dir, save_config, socket_path,
    tcp_endpoint_path,
};
use crate::callgraph::ProjectCallGraph;
use crate::change::{ChangeRequest, execute_change};
use crate::final_audit::{step_final_audit_with_cache, step_global_sweep_with_cache};
use crate::model::{
    BuildReport, ChangeReport, FinalStepReport, GlobalStepReport, ProjectScanResult, RefsReport,
    SeeAndTreeReport, SeeReport, TreeReport,
};
use crate::refs::build_refs_report;
use crate::scanner::{
    scan_project, scan_project_with_parsed, scan_project_with_parsed_and_digest,
};
use crate::see::build_see_bundle;
use crate::tidy::execute_build_project;

/// Default idle duration before daemon releases memory and terminates itself: 45 minutes.
pub const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 45 * 60;
const MAX_IPC_FRAME_BYTES: usize = 512 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
pub enum DaemonRequest {
    Ping,
    Scan {
        target_path: String,
    },
    Tree {
        target_path: String,
    },
    See {
        target_path: String,
        queries: Vec<String>,
        show_all: bool,
    },
    SeeAndTree {
        target_path: String,
        queries: Vec<String>,
        show_all: bool,
    },
    Refs {
        target_path: String,
        queries: Vec<String>,
    },
    FinalStep {
        target_path: String,
        #[serde(default)]
        reset: bool,
    },
    GlobalStep {
        target_path: String,
        #[serde(default)]
        goal: Option<String>,
        #[serde(default)]
        reset: bool,
    },
    Change {
        req: Box<ChangeRequest>,
    },
    Build {
        target_path: String,
        check_only: bool,
        #[serde(default)]
        confirm_push: bool,
    },
    ActivityFeed,
    FlushCache,
    SetMemory {
        max_memory_mb: usize,
    },
    Status,
    Shutdown,
}

#[derive(Debug, Serialize, Deserialize)]
struct IpcEnvelope {
    token: Option<String>,
    request: DaemonRequest,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum DaemonResponse {
    Pong {
        version: String,
    },
    ScanResult(ProjectScanResult),
    TreeResult(TreeReport),
    SeeResult(SeeReport),
    SeeAndTreeResult(SeeAndTreeReport),
    RefsResult(RefsReport),
    FinalStepResult(FinalStepReport),
    GlobalStepResult(GlobalStepReport),
    ChangeResult(ChangeReport),
    BuildResult(BuildReport),
    ActivityFeedResult {
        daemon: DaemonStatus,
        events: Vec<ActivityEvent>,
    },
    Status(DaemonStatus),
    ShuttingDown,
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityEvent {
    pub id: u64,
    /// `"elements"`, `"tree"`, `"see"`, `"refs"`, `"change"`, or `"build"`
    pub kind: String,
    /// `"running"`, `"done"`, or `"error"`
    pub status: String,
    pub title: String,
    pub detail: String,
    pub duration_ms: u64,
    pub timestamp_unix_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub running: bool,
    pub pid: Option<u32>,
    pub used_bytes: usize,
    pub used_mb: f64,
    pub max_memory_mb: usize,
    pub cached_files: usize,
    pub total_evictions: u64,
    pub idle_seconds: u64,
    pub idle_timeout_seconds: u64,
    pub remaining_seconds_before_exit: u64,
    pub socket_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TcpEndpointInfo {
    port: u16,
    token: String,
    pid: u32,
}

struct ActivityTracker {
    last_active: Instant,
    active_requests: usize,
    shutdown_requested: bool,
    next_event_id: u64,
    recent_events: VecDeque<ActivityEvent>,
}

/// Uses loopback TCP + session token on Windows (or when `AH_IPC_TCP=1` is set in cross-platform tests),
/// and Unix Domain Sockets on macOS / Linux.
fn use_tcp_ipc() -> bool {
    if cfg!(windows) {
        return true;
    }
    std::env::var("AH_IPC_TCP").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn current_endpoint_label() -> String {
    if use_tcp_ipc() {
        if let Ok(ep) = read_tcp_endpoint() {
            return format!("tcp://127.0.0.1:{}", ep.port);
        }
        tcp_endpoint_path().to_string_lossy().to_string()
    } else {
        socket_path().to_string_lossy().to_string()
    }
}

/// Resolves the configured idle timeout (defaults to 45 minutes; overridable via `AH_IDLE_TIMEOUT_SECS` for testing).
pub fn configured_idle_timeout_secs(cli_override: Option<u64>) -> u64 {
    if let Some(secs) = cli_override {
        return secs.max(1);
    }
    if let Ok(raw) = std::env::var("AH_IDLE_TIMEOUT_SECS")
        && let Ok(secs) = raw.trim().parse::<u64>()
    {
        return secs.max(1);
    }
    DEFAULT_IDLE_TIMEOUT_SECS
}

/// Runs a project scan through the resident memory cache daemon (spawning it automatically if not running).
pub fn scan_via_daemon(target_path: &Path) -> Result<ProjectScanResult> {
    ensure_daemon_running()?;
    let path_str = target_path.to_string_lossy().to_string();
    match send_request(DaemonRequest::Scan {
        target_path: path_str,
    })? {
        DaemonResponse::ScanResult(res) => Ok(res),
        DaemonResponse::Error { message } => bail!("{message}"),
        other => bail!("Unexpected daemon response: {other:?}"),
    }
}

/// Builds the full-project call-flow topology tree (`-t` / `--tree`) via the resident cache daemon.
pub fn tree_via_daemon(target_path: &Path) -> Result<TreeReport> {
    ensure_daemon_running()?;
    let path_str = target_path.to_string_lossy().to_string();
    match send_request(DaemonRequest::Tree {
        target_path: path_str,
    })? {
        DaemonResponse::TreeResult(res) => Ok(res),
        DaemonResponse::Error { message } => bail!("{message}"),
        other => bail!("Unexpected daemon response: {other:?}"),
    }
}

/// Inspects specific target source (`-s` / `--see` + optional `-a` / `--all`) via the resident cache daemon.
pub fn see_via_daemon(
    target_path: &Path,
    queries: Vec<String>,
    show_all: bool,
) -> Result<SeeReport> {
    ensure_daemon_running()?;
    let path_str = target_path.to_string_lossy().to_string();
    match send_request(DaemonRequest::See {
        target_path: path_str,
        queries,
        show_all,
    })? {
        DaemonResponse::SeeResult(res) => Ok(res),
        DaemonResponse::Error { message } => bail!("{message}"),
        other => bail!("Unexpected daemon response: {other:?}"),
    }
}

/// Inspects specific target source AND its upstream-to-downstream call tree (`-st` / `-sat`) via the resident cache daemon.
pub fn see_and_tree_via_daemon(
    target_path: &Path,
    queries: Vec<String>,
    show_all: bool,
) -> Result<SeeAndTreeReport> {
    ensure_daemon_running()?;
    let path_str = target_path.to_string_lossy().to_string();
    match send_request(DaemonRequest::SeeAndTree {
        target_path: path_str,
        queries,
        show_all,
    })? {
        DaemonResponse::SeeAndTreeResult(res) => Ok(res),
        DaemonResponse::Error { message } => bail!("{message}"),
        other => bail!("Unexpected daemon response: {other:?}"),
    }
}

/// Inspects exact symbol/call-site references (`-r` / `--refs`) across the project via the resident cache daemon.
pub fn refs_via_daemon(target_path: &Path, queries: Vec<String>) -> Result<RefsReport> {
    ensure_daemon_running()?;
    let path_str = target_path.to_string_lossy().to_string();
    match send_request(DaemonRequest::Refs {
        target_path: path_str,
        queries,
    })? {
        DaemonResponse::RefsResult(res) => Ok(res),
        DaemonResponse::Error { message } => bail!("{message}"),
        other => bail!("Unexpected daemon response: {other:?}"),
    }
}

pub fn execute_refs_local(
    target_path: &Path,
    queries: &[String],
    cache: &Mutex<MemoryCache>,
) -> Result<RefsReport> {
    let (scan, parsed_files) = scan_project_with_parsed(target_path, cache)?;
    build_refs_report(&scan, &parsed_files, queries)
}

/// Advances the `-f` / `--final` sequential full-project audit cursor via the resident SHA-256 memory cache daemon.
pub fn final_step_via_daemon(target_path: &Path, reset: bool) -> Result<FinalStepReport> {
    ensure_daemon_running()?;
    let path_str = target_path.to_string_lossy().to_string();
    match send_request(DaemonRequest::FinalStep {
        target_path: path_str,
        reset,
    })? {
        DaemonResponse::FinalStepResult(res) => Ok(res),
        DaemonResponse::Error { message } => bail!("{message}"),
        other => bail!("Unexpected daemon response: {other:?}"),
    }
}

/// Advances the goal-focused `ah_global` sequential full-project sweep cursor via the resident SHA-256 memory cache daemon.
pub fn global_step_via_daemon(
    target_path: &Path,
    goal: Option<String>,
    reset: bool,
) -> Result<GlobalStepReport> {
    ensure_daemon_running()?;
    let path_str = target_path.to_string_lossy().to_string();
    match send_request(DaemonRequest::GlobalStep {
        target_path: path_str,
        goal,
        reset,
    })? {
        DaemonResponse::GlobalStepResult(res) => Ok(res),
        DaemonResponse::Error { message } => bail!("{message}"),
        other => bail!("Unexpected daemon response: {other:?}"),
    }
}

/// Executes `-c` / `--change` (`init`, `pkg`, `script`, `add`, `edit`) via the resident cache daemon.
pub fn change_via_daemon(req: ChangeRequest) -> Result<ChangeReport> {
    ensure_daemon_running()?;
    match send_request(DaemonRequest::Change { req: Box::new(req) })? {
        DaemonResponse::ChangeResult(res) => Ok(res),
        DaemonResponse::Error { message } => bail!("{message}"),
        other => bail!("Unexpected daemon response: {other:?}"),
    }
}

pub fn execute_change_local(
    req: &ChangeRequest,
    cache: &Mutex<MemoryCache>,
) -> Result<ChangeReport> {
    execute_change(req, cache)
}

/// Executes `-b` / `--build` (AST spacing format + gate check + wheel packaging + Git release stage/push).
pub fn build_via_daemon(
    target_path: &Path,
    check_only: bool,
    confirm_push: bool,
) -> Result<BuildReport> {
    let cfg = load_config();
    let local_cache = Mutex::new(MemoryCache::new(cfg.max_memory_mb));
    let res = execute_build_project(target_path, check_only, confirm_push, &local_cache)?;
    if !res.formatted_files.is_empty() {
        flush_daemon_cache_if_running();
    }
    Ok(res)
}

pub fn execute_build_local(
    target_path: &Path,
    check_only: bool,
    confirm_push: bool,
    cache: &Mutex<MemoryCache>,
) -> Result<BuildReport> {
    execute_build_project(target_path, check_only, confirm_push, cache)
}

/// Queries live daemon status + recent AI command activity feed without spawning a new daemon if stopped.
pub fn query_activity_feed() -> Result<(DaemonStatus, Vec<ActivityEvent>)> {
    if is_daemon_reachable() {
        match send_request(DaemonRequest::ActivityFeed)? {
            DaemonResponse::ActivityFeedResult { daemon, events } => return Ok((daemon, events)),
            DaemonResponse::Error { message } => bail!("{message}"),
            other => bail!("Unexpected daemon response: {other:?}"),
        }
    }
    Ok((query_daemon_status()?, Vec::new()))
}

/// Flushes cached AST entries in the background daemon (if running) after an undo/rollback alters files on disk.
pub fn flush_daemon_cache_if_running() {
    if is_daemon_reachable() {
        let _ = send_request(DaemonRequest::FlushCache);
    }
}

fn resolve_or_build_callgraph(
    scan: &ProjectScanResult,
    parsed_files: &std::collections::BTreeMap<String, Arc<crate::model::ParsedFileData>>,
    tree_digest: [u8; 32],
    cache: &Mutex<MemoryCache>,
) -> Arc<ProjectCallGraph> {
    if let Ok(guard) = cache.lock()
        && let Some(cached_graph) = guard.get_callgraph_if_fresh(&scan.project_root, &tree_digest)
    {
        return cached_graph;
    }
    let graph = Arc::new(ProjectCallGraph::build(scan, parsed_files));
    if let Ok(mut guard) = cache.lock() {
        guard.insert_callgraph(scan.project_root.clone(), tree_digest, Arc::clone(&graph));
    }
    graph
}

pub fn execute_tree_local(target_path: &Path, cache: &Mutex<MemoryCache>) -> Result<TreeReport> {
    let t0 = Instant::now();
    let (scan, parsed_files, tree_digest) = scan_project_with_parsed_and_digest(target_path, cache)?;
    let graph = resolve_or_build_callgraph(&scan, &parsed_files, tree_digest, cache);
    let mut report = graph.build_global_tree_report();
    report.summary.cache_hits = scan.summary.cache_hits;
    report.summary.cache_misses = scan.summary.cache_misses;
    report.summary.scan_duration_ms = t0.elapsed().as_millis() as u64;
    Ok(report)
}

pub fn execute_see_local(
    target_path: &Path,
    queries: &[String],
    show_all: bool,
    cache: &Mutex<MemoryCache>,
) -> Result<SeeReport> {
    let scan = scan_project(target_path, cache)?;
    let bundle = build_see_bundle(&scan, queries, show_all)?;
    Ok(bundle.report)
}

pub fn execute_see_and_tree_local(
    target_path: &Path,
    queries: &[String],
    show_all: bool,
    cache: &Mutex<MemoryCache>,
) -> Result<SeeAndTreeReport> {
    let t0 = Instant::now();
    let (scan, parsed_files, tree_digest) = scan_project_with_parsed_and_digest(target_path, cache)?;
    let bundle = build_see_bundle(&scan, queries, show_all)?;
    let graph = resolve_or_build_callgraph(&scan, &parsed_files, tree_digest, cache);
    let mut tree = graph.build_targeted_tree_report(&bundle.target_match_keys);
    tree.cache_hits = scan.summary.cache_hits;
    tree.cache_misses = scan.summary.cache_misses;
    tree.scan_duration_ms = t0.elapsed().as_millis() as u64;
    Ok(SeeAndTreeReport {
        project_root: scan.project_root,
        show_all,
        see: bundle.report.targets,
        tree,
    })
}

/// Persists the new memory budget (MB) to disk AND updates the running daemon live if active.
pub fn update_memory_limit(max_memory_mb: usize) -> Result<DaemonStatus> {
    if max_memory_mb == 0 {
        bail!("Memory limit must be at least 1 MB");
    }
    save_config(&AppConfig { max_memory_mb })?;

    if is_daemon_reachable() {
        match send_request(DaemonRequest::SetMemory { max_memory_mb })? {
            DaemonResponse::Status(status) => return Ok(status),
            DaemonResponse::Error { message } => bail!("{message}"),
            other => bail!("Unexpected daemon response: {other:?}"),
        }
    }

    let idle_timeout = configured_idle_timeout_secs(None);
    Ok(DaemonStatus {
        running: false,
        pid: None,
        used_bytes: 0,
        used_mb: 0.0,
        max_memory_mb,
        cached_files: 0,
        total_evictions: 0,
        idle_seconds: 0,
        idle_timeout_seconds: idle_timeout,
        remaining_seconds_before_exit: 0,
        socket_path: current_endpoint_label(),
    })
}

/// Queries current background cache daemon status without spawning a new daemon if stopped.
pub fn query_daemon_status() -> Result<DaemonStatus> {
    if is_daemon_reachable() {
        match send_request(DaemonRequest::Status)? {
            DaemonResponse::Status(status) => return Ok(status),
            DaemonResponse::Error { message } => bail!("{message}"),
            other => bail!("Unexpected daemon response: {other:?}"),
        }
    }

    let cfg = load_config();
    let idle_timeout = configured_idle_timeout_secs(None);
    Ok(DaemonStatus {
        running: false,
        pid: None,
        used_bytes: 0,
        used_mb: 0.0,
        max_memory_mb: cfg.max_memory_mb,
        cached_files: 0,
        total_evictions: 0,
        idle_seconds: 0,
        idle_timeout_seconds: idle_timeout,
        remaining_seconds_before_exit: 0,
        socket_path: current_endpoint_label(),
    })
}

/// Instructs the running daemon (if any) to immediately release memory and shut down.
pub fn stop_daemon() -> Result<bool> {
    if !is_daemon_reachable() {
        cleanup_daemon_files();
        return Ok(false);
    }
    let _ = send_request(DaemonRequest::Shutdown)?;
    let deadline = Instant::now() + Duration::from_secs(2);
    while endpoint_artifact_exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(15));
    }
    Ok(true)
}

fn endpoint_artifact_exists() -> bool {
    if use_tcp_ipc() {
        tcp_endpoint_path().exists()
    } else {
        socket_path().exists()
    }
}

fn is_daemon_reachable() -> bool {
    if !endpoint_artifact_exists() {
        return false;
    }
    matches!(
        send_request(DaemonRequest::Ping),
        Ok(DaemonResponse::Pong { version }) if version == env!("CARGO_PKG_VERSION")
    )
}

fn ensure_daemon_running() -> Result<()> {
    if is_daemon_reachable() {
        return Ok(());
    }
    // If an older-version daemon is still listening, ask it to shut down cleanly before replacing it.
    if endpoint_artifact_exists() {
        let _ = send_request(DaemonRequest::Shutdown);
        let wait_until = Instant::now() + Duration::from_millis(500);
        while endpoint_artifact_exists() && Instant::now() < wait_until {
            thread::sleep(Duration::from_millis(15));
        }
    }

    let dir = runtime_dir();
    fs::create_dir_all(&dir)
        .with_context(|| format!("Failed to create runtime dir {}", dir.display()))?;

    cleanup_daemon_files();

    let exe = std::env::current_exe().context("Failed to locate current `ah` binary")?;
    let idle_secs = configured_idle_timeout_secs(None);

    let mut cmd = Command::new(exe);
    cmd.arg("--daemon")
        .arg("--idle-timeout-secs")
        .arg(idle_secs.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    configure_detached_command(&mut cmd);

    cmd.spawn()
        .context("Failed to spawn background `ah` cache daemon")?;

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if is_daemon_reachable() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(15));
    }

    bail!(
        "Timed out waiting for background cache daemon to start in {}",
        runtime_dir().display()
    )
}

#[cfg(unix)]
fn configure_detached_command(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    // Detach into its own Unix session so closing terminal or parent shell pipes never blocks or kills it.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
}

#[cfg(windows)]
fn configure_detached_command(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    // Note: Win32 ignores CREATE_NO_WINDOW if combined with DETACHED_PROCESS;
    // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP runs headless without flashing a console window.
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
}

fn send_request(request: DaemonRequest) -> Result<DaemonResponse> {
    if use_tcp_ipc() {
        let ep = read_tcp_endpoint()?;
        let mut stream = TcpStream::connect(("127.0.0.1", ep.port))
            .with_context(|| format!("Failed to connect to daemon TCP port {}", ep.port))?;
        let _ = stream.set_nodelay(true);
        stream.set_read_timeout(Some(Duration::from_secs(120)))?;
        stream.set_write_timeout(Some(Duration::from_secs(30)))?;

        let env = IpcEnvelope {
            token: Some(ep.token),
            request,
        };
        write_frame(&mut stream, &env)?;
        return read_frame(&mut stream);
    }

    #[cfg(unix)]
    {
        use std::os::unix::net::UnixStream;
        let sock = socket_path();
        let mut stream = UnixStream::connect(&sock)
            .with_context(|| format!("Failed to connect to daemon socket {}", sock.display()))?;
        stream.set_read_timeout(Some(Duration::from_secs(120)))?;
        stream.set_write_timeout(Some(Duration::from_secs(30)))?;

        let env = IpcEnvelope {
            token: None,
            request,
        };
        write_frame(&mut stream, &env)?;
        read_frame(&mut stream)
    }

    #[cfg(not(unix))]
    {
        bail!("Unix socket IPC is unavailable on this platform")
    }
}

/// Entrypoint of the background cache daemon process (`ah --daemon`).
pub fn run_daemon_server(idle_timeout_secs: u64) -> Result<()> {
    let dir = runtime_dir();
    fs::create_dir_all(&dir)
        .with_context(|| format!("Failed to create runtime dir {}", dir.display()))?;

    if is_daemon_reachable() {
        return Ok(());
    }
    cleanup_daemon_files();

    let pid = std::process::id();
    let _ = fs::write(pid_path(), pid.to_string());

    let cfg = load_config();
    let cache = Arc::new(Mutex::new(MemoryCache::new(cfg.max_memory_mb)));
    let idle_timeout = Duration::from_secs(idle_timeout_secs.max(1));

    let tracker = Arc::new((
        Mutex::new(ActivityTracker {
            last_active: Instant::now(),
            active_requests: 0,
            shutdown_requested: false,
            next_event_id: 1,
            recent_events: VecDeque::with_capacity(48),
        }),
        Condvar::new(),
    ));

    spawn_idle_watchdog(Arc::clone(&cache), Arc::clone(&tracker), idle_timeout);

    if use_tcp_ipc() {
        return run_tcp_accept_loop(idle_timeout_secs, pid, cache, tracker);
    }

    #[cfg(unix)]
    {
        run_unix_accept_loop(idle_timeout_secs, cache, tracker)
    }

    #[cfg(not(unix))]
    {
        bail!("Unix socket IPC is unavailable on this platform")
    }
}

fn spawn_idle_watchdog(
    cache_ref: Arc<Mutex<MemoryCache>>,
    tracker_ref: Arc<(Mutex<ActivityTracker>, Condvar)>,
    idle_timeout: Duration,
) {
    thread::spawn(move || {
        let (lock, cvar) = &*tracker_ref;
        let mut guard = lock.lock().unwrap();
        loop {
            if guard.shutdown_requested {
                break;
            }
            if guard.active_requests == 0 {
                let elapsed = guard.last_active.elapsed();
                if elapsed >= idle_timeout {
                    break;
                }
                let wait_for = idle_timeout.saturating_sub(elapsed);
                let (new_guard, _) = cvar.wait_timeout(guard, wait_for).unwrap();
                guard = new_guard;
            } else {
                guard = cvar.wait(guard).unwrap();
            }
        }
        drop(guard);

        // Release all cached AST structures before terminating process.
        if let Ok(mut c) = cache_ref.lock() {
            c.clear();
        }
        cleanup_daemon_files();
        thread::sleep(Duration::from_millis(20));
        std::process::exit(0);
    });
}

fn run_tcp_accept_loop(
    idle_timeout_secs: u64,
    pid: u32,
    cache: Arc<Mutex<MemoryCache>>,
    tracker: Arc<(Mutex<ActivityTracker>, Condvar)>,
) -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .context("Failed to bind loopback TCP listener on 127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let token = generate_session_token();

    let ep_info = TcpEndpointInfo {
        port,
        token: token.clone(),
        pid,
    };
    let ep_path = tcp_endpoint_path();
    fs::write(&ep_path, serde_json::to_vec_pretty(&ep_info)?)
        .with_context(|| format!("Failed to write endpoint metadata {}", ep_path.display()))?;
    restrict_owner_permissions(&ep_path);

    let endpoint_label = format!("tcp://127.0.0.1:{port}");
    let expected_token = Arc::new(Some(token));

    for incoming in listener.incoming() {
        let Ok(stream) = incoming else {
            continue;
        };
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(120)));
        let cache_ref = Arc::clone(&cache);
        let tracker_ref = Arc::clone(&tracker);
        let label = endpoint_label.clone();
        let tok_ref = Arc::clone(&expected_token);

        thread::spawn(move || {
            handle_client_stream(
                stream,
                tok_ref.as_deref(),
                idle_timeout_secs,
                &label,
                &cache_ref,
                &tracker_ref,
            );
        });
    }

    Ok(())
}

#[cfg(unix)]
fn run_unix_accept_loop(
    idle_timeout_secs: u64,
    cache: Arc<Mutex<MemoryCache>>,
    tracker: Arc<(Mutex<ActivityTracker>, Condvar)>,
) -> Result<()> {
    use std::os::unix::net::UnixListener;

    let sock = socket_path();
    let listener = UnixListener::bind(&sock)
        .with_context(|| format!("Failed to bind Unix socket {}", sock.display()))?;
    restrict_owner_permissions(&sock);
    let sock_str = sock.to_string_lossy().to_string();

    for incoming in listener.incoming() {
        let Ok(stream) = incoming else {
            continue;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(120)));
        let cache_ref = Arc::clone(&cache);
        let tracker_ref = Arc::clone(&tracker);
        let label = sock_str.clone();

        thread::spawn(move || {
            handle_client_stream(
                stream,
                None,
                idle_timeout_secs,
                &label,
                &cache_ref,
                &tracker_ref,
            );
        });
    }

    Ok(())
}

fn handle_client_stream<S: Read + Write>(
    mut stream: S,
    expected_token: Option<&str>,
    idle_timeout_secs: u64,
    endpoint_label: &str,
    cache_ref: &Arc<Mutex<MemoryCache>>,
    tracker_ref: &Arc<(Mutex<ActivityTracker>, Condvar)>,
) {
    let (lock, cvar) = &**tracker_ref;
    {
        let mut g = lock.lock().unwrap();
        g.active_requests += 1;
    }

    let env_res: Result<IpcEnvelope> = read_frame(&mut stream);
    let mut should_shutdown = false;
    let mut should_touch_activity = false;

    let response = match env_res {
        Ok(env) => {
            if let Some(expected) = expected_token
                && env.token.as_deref() != Some(expected)
            {
                DaemonResponse::Error {
                    message: "IPC authentication token mismatch".to_string(),
                }
            } else {
                let is_passive_poll = matches!(
                    env.request,
                    DaemonRequest::ActivityFeed | DaemonRequest::Status | DaemonRequest::Ping
                );
                if !is_passive_poll {
                    should_touch_activity = true;
                    lock.lock().unwrap().last_active = Instant::now();
                }
                process_daemon_request(
                    env.request,
                    idle_timeout_secs,
                    endpoint_label,
                    cache_ref,
                    lock,
                    &mut should_shutdown,
                )
            }
        }
        Err(err) => DaemonResponse::Error {
            message: format!("IPC decode error: {err:#}"),
        },
    };

    let _ = write_frame(&mut stream, &response);
    let _ = stream.flush();

    {
        let mut g = lock.lock().unwrap();
        g.active_requests = g.active_requests.saturating_sub(1);
        if should_touch_activity {
            g.last_active = Instant::now();
        }
        if should_shutdown {
            g.shutdown_requested = true;
        }
        cvar.notify_all();
    }
}

fn process_daemon_request(
    request: DaemonRequest,
    idle_timeout_secs: u64,
    endpoint_label: &str,
    cache_ref: &Arc<Mutex<MemoryCache>>,
    lock: &Mutex<ActivityTracker>,
    should_shutdown: &mut bool,
) -> DaemonResponse {
    match request {
        DaemonRequest::Ping => DaemonResponse::Pong {
            version: env!("CARGO_PKG_VERSION").to_string(),
        },
        DaemonRequest::Scan { target_path } => {
            let t0 = Instant::now();
            let ev_id = push_activity_start(
                lock,
                "elements",
                "Scan project elements ( -e )",
                &target_path,
            );
            match scan_project(Path::new(&target_path), cache_ref) {
                Ok(scan_res) => {
                    finish_activity(
                        lock,
                        ev_id,
                        true,
                        t0.elapsed().as_millis() as u64,
                        &format!(
                            "{} mods · {} classes · {} funcs/methods",
                            scan_res.summary.module_count,
                            scan_res.summary.class_count,
                            scan_res.summary.function_count + scan_res.summary.method_count
                        ),
                    );
                    DaemonResponse::ScanResult(scan_res)
                }
                Err(err) => {
                    let msg = format!("{err:#}");
                    finish_activity(lock, ev_id, false, t0.elapsed().as_millis() as u64, &msg);
                    DaemonResponse::Error { message: msg }
                }
            }
        }
        DaemonRequest::Tree { target_path } => {
            let t0 = Instant::now();
            let ev_id = push_activity_start(
                lock,
                "tree",
                "Build call topology tree ( -t )",
                &target_path,
            );
            match execute_tree_local(Path::new(&target_path), cache_ref) {
                Ok(tree_res) => {
                    finish_activity(
                        lock,
                        ev_id,
                        true,
                        t0.elapsed().as_millis() as u64,
                        &format!(
                            "{} roots · {} nodes · {} edges",
                            tree_res.summary.root_count,
                            tree_res.summary.active_node_count,
                            tree_res.summary.edge_count
                        ),
                    );
                    DaemonResponse::TreeResult(tree_res)
                }
                Err(err) => {
                    let msg = format!("{err:#}");
                    finish_activity(lock, ev_id, false, t0.elapsed().as_millis() as u64, &msg);
                    DaemonResponse::Error { message: msg }
                }
            }
        }
        DaemonRequest::See {
            target_path,
            queries,
            show_all,
        } => {
            let t0 = Instant::now();
            let q_lbl = queries.join(", ");
            let ev_id = push_activity_start(
                lock,
                "see",
                if show_all {
                    "Inspect full target source ( -sa )"
                } else {
                    "Inspect target source ( -s )"
                },
                &q_lbl,
            );
            match execute_see_local(Path::new(&target_path), &queries, show_all, cache_ref) {
                Ok(see_res) => {
                    finish_activity(lock, ev_id, true, t0.elapsed().as_millis() as u64, &q_lbl);
                    DaemonResponse::SeeResult(see_res)
                }
                Err(err) => {
                    let msg = format!("{err:#}");
                    finish_activity(lock, ev_id, false, t0.elapsed().as_millis() as u64, &msg);
                    DaemonResponse::Error { message: msg }
                }
            }
        }
        DaemonRequest::SeeAndTree {
            target_path,
            queries,
            show_all,
        } => {
            let t0 = Instant::now();
            let q_lbl = queries.join(", ");
            let ev_id = push_activity_start(
                lock,
                "see",
                "Inspect target source & call tree ( -st )",
                &q_lbl,
            );
            match execute_see_and_tree_local(Path::new(&target_path), &queries, show_all, cache_ref)
            {
                Ok(res) => {
                    finish_activity(lock, ev_id, true, t0.elapsed().as_millis() as u64, &q_lbl);
                    DaemonResponse::SeeAndTreeResult(res)
                }
                Err(err) => {
                    let msg = format!("{err:#}");
                    finish_activity(lock, ev_id, false, t0.elapsed().as_millis() as u64, &msg);
                    DaemonResponse::Error { message: msg }
                }
            }
        }
        DaemonRequest::Refs {
            target_path,
            queries,
        } => {
            let t0 = Instant::now();
            let q_lbl = queries.join(", ");
            let ev_id = push_activity_start(
                lock,
                "refs",
                "Locate exact symbol references ( -r )",
                &q_lbl,
            );
            match execute_refs_local(Path::new(&target_path), &queries, cache_ref) {
                Ok(res) => {
                    finish_activity(
                        lock,
                        ev_id,
                        true,
                        t0.elapsed().as_millis() as u64,
                        &format!("{q_lbl} · {} refs", res.summary.total_refs),
                    );
                    DaemonResponse::RefsResult(res)
                }
                Err(err) => {
                    let msg = format!("{err:#}");
                    finish_activity(lock, ev_id, false, t0.elapsed().as_millis() as u64, &msg);
                    DaemonResponse::Error { message: msg }
                }
            }
        }
        DaemonRequest::FinalStep { target_path, reset } => {
            let t0 = Instant::now();
            let ev_id = push_activity_start(
                lock,
                "final",
                "Sequential project audit step ( -f )",
                &target_path,
            );
            match step_final_audit_with_cache(Path::new(&target_path), reset, cache_ref) {
                Ok(res) => {
                    finish_activity(
                        lock,
                        ev_id,
                        true,
                        t0.elapsed().as_millis() as u64,
                        &format!(
                            "pass #{} · {}/{} {} ( part {}/{} )",
                            res.cycle_number,
                            res.file_index,
                            res.total_files,
                            res.file_path,
                            res.part_index,
                            res.total_parts
                        ),
                    );
                    DaemonResponse::FinalStepResult(res)
                }
                Err(err) => {
                    let msg = format!("{err:#}");
                    finish_activity(lock, ev_id, false, t0.elapsed().as_millis() as u64, &msg);
                    DaemonResponse::Error { message: msg }
                }
            }
        }
        DaemonRequest::GlobalStep {
            target_path,
            goal,
            reset,
        } => {
            let t0 = Instant::now();
            let ev_id = push_activity_start(
                lock,
                "global",
                "Goal-focused project sweep step ( ah_global )",
                &target_path,
            );
            match step_global_sweep_with_cache(
                Path::new(&target_path),
                goal.as_deref(),
                reset,
                cache_ref,
            ) {
                Ok(res) => {
                    finish_activity(
                        lock,
                        ev_id,
                        true,
                        t0.elapsed().as_millis() as u64,
                        &format!(
                            "sweep #{} · {}/{} {} ( part {}/{} )",
                            res.cycle_number,
                            res.file_index,
                            res.total_files,
                            res.file_path,
                            res.part_index,
                            res.total_parts
                        ),
                    );
                    DaemonResponse::GlobalStepResult(res)
                }
                Err(err) => {
                    let msg = format!("{err:#}");
                    finish_activity(lock, ev_id, false, t0.elapsed().as_millis() as u64, &msg);
                    DaemonResponse::Error { message: msg }
                }
            }
        }
        DaemonRequest::Change { req } => {
            let t0 = Instant::now();
            let detail_in = format!(
                "{} {}",
                req.action,
                req.target
                    .as_deref()
                    .or(req.file_path.as_deref())
                    .unwrap_or(&req.project_path)
            );
            let ev_id = push_activity_start(
                lock,
                "change",
                "Apply scoped code change ( -c )",
                &detail_in,
            );
            match execute_change_local(&req, cache_ref) {
                Ok(res) => {
                    finish_activity(
                        lock,
                        ev_id,
                        true,
                        t0.elapsed().as_millis() as u64,
                        &format!(
                            "{} {} ( +{} / -{} )",
                            res.action, res.file_path, res.added_lines, res.removed_lines
                        ),
                    );
                    DaemonResponse::ChangeResult(res)
                }
                Err(err) => {
                    let msg = format!("{err:#}");
                    finish_activity(lock, ev_id, false, t0.elapsed().as_millis() as u64, &msg);
                    DaemonResponse::Error { message: msg }
                }
            }
        }
        DaemonRequest::Build {
            target_path,
            check_only,
            confirm_push,
        } => {
            let t0 = Instant::now();
            let ev_id = push_activity_start(
                lock,
                "build",
                if confirm_push {
                    "Confirm & push Git release ( -y )"
                } else if check_only {
                    "Format spacing & run gate check ( -b )"
                } else {
                    "Format spacing & build package ( -b )"
                },
                &target_path,
            );
            match execute_build_local(Path::new(&target_path), check_only, confirm_push, cache_ref)
            {
                Ok(res) => {
                    finish_activity(
                        lock,
                        ev_id,
                        true,
                        t0.elapsed().as_millis() as u64,
                        &format!(
                            "checked {} files · formatted {} files",
                            res.checked_files,
                            res.formatted_files.len()
                        ),
                    );
                    DaemonResponse::BuildResult(res)
                }
                Err(err) => {
                    let msg = format!("{err:#}");
                    finish_activity(lock, ev_id, false, t0.elapsed().as_millis() as u64, &msg);
                    DaemonResponse::Error { message: msg }
                }
            }
        }
        DaemonRequest::ActivityFeed => {
            let (idle_secs, events) = {
                let g = lock.lock().unwrap();
                (
                    g.last_active.elapsed().as_secs(),
                    g.recent_events.iter().cloned().collect(),
                )
            };
            match cache_ref.lock() {
                Ok(c) => {
                    let stats = c.stats();
                    DaemonResponse::ActivityFeedResult {
                        daemon: build_status(&stats, idle_secs, idle_timeout_secs, endpoint_label),
                        events,
                    }
                }
                Err(_) => DaemonResponse::Error {
                    message: "Cache mutex poisoned".to_string(),
                },
            }
        }
        DaemonRequest::FlushCache => {
            if let Ok(mut c) = cache_ref.lock() {
                c.clear();
                let stats = c.stats();
                let idle_secs = lock.lock().unwrap().last_active.elapsed().as_secs();
                DaemonResponse::Status(build_status(
                    &stats,
                    idle_secs,
                    idle_timeout_secs,
                    endpoint_label,
                ))
            } else {
                DaemonResponse::Error {
                    message: "Cache mutex poisoned".to_string(),
                }
            }
        }
        DaemonRequest::SetMemory { max_memory_mb } => {
            let res = cache_ref
                .lock()
                .map_err(|_| anyhow::anyhow!("Cache mutex poisoned"))
                .and_then(|mut c| c.set_max_memory_mb(max_memory_mb));
            match res {
                Ok(stats) => DaemonResponse::Status(build_status(
                    &stats,
                    0,
                    idle_timeout_secs,
                    endpoint_label,
                )),
                Err(err) => DaemonResponse::Error {
                    message: format!("{err:#}"),
                },
            }
        }
        DaemonRequest::Status => {
            let idle_secs = lock.lock().unwrap().last_active.elapsed().as_secs();
            match cache_ref.lock() {
                Ok(c) => {
                    let stats = c.stats();
                    DaemonResponse::Status(build_status(
                        &stats,
                        idle_secs,
                        idle_timeout_secs,
                        endpoint_label,
                    ))
                }
                Err(_) => DaemonResponse::Error {
                    message: "Cache mutex poisoned".to_string(),
                },
            }
        }
        DaemonRequest::Shutdown => {
            *should_shutdown = true;
            DaemonResponse::ShuttingDown
        }
    }
}

fn push_activity_start(
    lock: &Mutex<ActivityTracker>,
    kind: &str,
    title: &str,
    detail: &str,
) -> u64 {
    let mut g = lock.lock().unwrap();
    let id = g.next_event_id;
    g.next_event_id += 1;
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    g.recent_events.push_front(ActivityEvent {
        id,
        kind: kind.to_string(),
        status: "running".to_string(),
        title: title.to_string(),
        detail: detail.to_string(),
        duration_ms: 0,
        timestamp_unix_ms: now_ms,
    });
    while g.recent_events.len() > 40 {
        g.recent_events.pop_back();
    }
    id
}

fn finish_activity(
    lock: &Mutex<ActivityTracker>,
    event_id: u64,
    ok: bool,
    duration_ms: u64,
    detail: &str,
) {
    let mut g = lock.lock().unwrap();
    if let Some(ev) = g.recent_events.iter_mut().find(|e| e.id == event_id) {
        ev.status = if ok { "done" } else { "error" }.to_string();
        ev.duration_ms = duration_ms;
        ev.detail = detail.chars().take(120).collect();
    }
}

fn read_tcp_endpoint() -> Result<TcpEndpointInfo> {
    let path = tcp_endpoint_path();
    let raw = fs::read_to_string(&path)
        .with_context(|| format!("Failed to read TCP endpoint file {}", path.display()))?;
    let info: TcpEndpointInfo = serde_json::from_str(&raw)
        .with_context(|| format!("Corrupt TCP endpoint metadata in {}", path.display()))?;
    Ok(info)
}

/// Generates a 128-bit hex session token derived from OS-seeded `RandomState` entropy + SHA-256.
fn generate_session_token() -> String {
    let mut hasher = Sha256::new();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    hasher.update(nanos.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());

    for seed_idx in 0..4u64 {
        let rs = RandomState::new();
        let mut h = rs.build_hasher();
        h.write_u64(seed_idx);
        hasher.update(h.finish().to_le_bytes());
    }

    let digest = hasher.finalize();
    let mut out = String::with_capacity(32);
    for byte in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn restrict_owner_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

fn build_status(
    stats: &crate::cache::CacheStats,
    idle_secs: u64,
    idle_timeout_secs: u64,
    endpoint_label: &str,
) -> DaemonStatus {
    let used_mb = (stats.used_bytes as f64) / (1024.0 * 1024.0);
    DaemonStatus {
        running: true,
        pid: Some(std::process::id()),
        used_bytes: stats.used_bytes,
        used_mb: (used_mb * 1000.0).round() / 1000.0,
        max_memory_mb: stats.max_memory_mb,
        cached_files: stats.cached_files,
        total_evictions: stats.total_evictions,
        idle_seconds: idle_secs,
        idle_timeout_seconds: idle_timeout_secs,
        remaining_seconds_before_exit: idle_timeout_secs.saturating_sub(idle_secs),
        socket_path: endpoint_label.to_string(),
    }
}

fn cleanup_daemon_files() {
    let _ = fs::remove_file(socket_path());
    let _ = fs::remove_file(tcp_endpoint_path());
    let _ = fs::remove_file(pid_path());
}

fn write_frame<W: Write, T: Serialize>(writer: &mut W, payload: &T) -> Result<()> {
    let bytes = serde_json::to_vec(payload)?;
    if bytes.len() > MAX_IPC_FRAME_BYTES {
        bail!(
            "IPC payload exceeds maximum frame size ( {} bytes )",
            bytes.len()
        );
    }
    let len = (bytes.len() as u64).to_be_bytes();
    writer.write_all(&len)?;
    writer.write_all(&bytes)?;
    Ok(())
}

fn read_frame<R: Read, T: for<'de> Deserialize<'de>>(reader: &mut R) -> Result<T> {
    let mut len_buf = [0u8; 8];
    reader.read_exact(&mut len_buf)?;
    let raw_len = u64::from_be_bytes(len_buf);
    let Ok(len) = usize::try_from(raw_len) else {
        bail!("IPC frame length {raw_len} exceeds platform address space");
    };
    if len > MAX_IPC_FRAME_BYTES {
        bail!("IPC frame length {len} exceeds safety limit");
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf)?;
    let decoded = serde_json::from_slice(&buf)?;
    Ok(decoded)
}
