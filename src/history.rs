use std::collections::{BTreeMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::change::compute_unified_diff;
use crate::lang::clean_win_verbatim_path;
use crate::model::{
    DiffHunk, RoundEndReport, RoundFileEntry, RoundRecord, RoundsReport, UndoReport,
};

pub const MAX_RECORDED_ROUNDS: usize = 30;
const MAX_STORED_HUNK_LINES_PER_FILE: usize = 120;
const MAX_STORED_UDIFF_BYTES_PER_FILE: usize = 8192;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StagingState {
    /// Keyed by normalized absolute file path.
    #[serde(default)]
    entries: BTreeMap<String, StagedFileEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StagedFileEntry {
    abs_path: String,
    display_path: String,
    project_root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    conv_id: Option<String>,
    before_sha256: Option<String>,
    after_sha256: Option<String>,
    updated_unix_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PendingNativeState {
    #[serde(default)]
    files: BTreeMap<String, PendingNativeEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingNativeEntry {
    abs_path: String,
    display_path: String,
    project_root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    conv_id: Option<String>,
    before_sha256: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ActiveConvHints {
    /// Keyed by normalized project root path.
    #[serde(default)]
    roots: BTreeMap<String, ConvHintEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ConvHintEntry {
    conv_id: String,
    updated_unix_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RoundsIndex {
    next_seq: u64,
    /// Stored newest-first (`rounds[0]` is the latest sealed round), capped at `MAX_RECORDED_ROUNDS` (30).
    rounds: Vec<RoundRecord>,
}

impl Default for RoundsIndex {
    fn default() -> Self {
        Self {
            next_seq: 1,
            rounds: Vec::new(),
        }
    }
}

/// Permanent disk directory for the 30-round modification history inside `~/.autohouse/history`.
/// Honors `AH_DATA_DIR` / `AH_HOME` / `AH_RUNTIME_DIR` overrides for isolated testing,
/// and transparently migrates legacy `~/.autohouse/auto-house` data on first access.
pub fn persistent_data_dir() -> PathBuf {
    for env_key in ["AH_DATA_DIR", "AH_HOME", "AH_RUNTIME_DIR"] {
        if let Ok(v) = env::var(env_key)
            && !v.trim().is_empty()
        {
            return PathBuf::from(v.trim()).join("persistent");
        }
    }

    let home = crate::lang::autohouse_home_dir();
    let hist = home.join("history");
    let legacy = home.join("auto-house");
    if !hist.exists() && legacy.is_dir() {
        let _ = fs::rename(&legacy, &hist);
    }
    hist
}

fn rounds_root_dir() -> PathBuf {
    persistent_data_dir().join("rounds")
}

fn blobs_dir() -> PathBuf {
    rounds_root_dir().join("blobs")
}

fn staging_file_path() -> PathBuf {
    rounds_root_dir().join("staging").join("active.json")
}

fn pending_native_file_path() -> PathBuf {
    rounds_root_dir()
        .join("staging")
        .join("pending_native.json")
}

fn conv_hints_file_path() -> PathBuf {
    rounds_root_dir().join("staging").join("conv_hints.json")
}

fn index_file_path() -> PathBuf {
    rounds_root_dir().join("index.json")
}

static HISTORY_STATE_LOCK: Mutex<()> = Mutex::new(());

pub(crate) struct StateLockGuard {
    _file: Option<fs::File>,
    _mem: MutexGuard<'static, ()>,
}

#[cfg(unix)]
fn lock_os_file(file: &fs::File) {
    use std::os::unix::io::AsRawFd;
    unsafe {
        let _ = libc::flock(file.as_raw_fd(), libc::LOCK_EX);
    }
}

#[cfg(windows)]
fn lock_os_file(file: &fs::File) {
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        h_event: *mut std::ffi::c_void,
    }
    const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x0000_0002;
    unsafe extern "system" {
        fn LockFileEx(
            h_file: *mut std::ffi::c_void,
            dw_flags: u32,
            dw_reserved: u32,
            n_number_of_bytes_to_lock_low: u32,
            n_number_of_bytes_to_lock_high: u32,
            lp_overlapped: *mut Overlapped,
        ) -> i32;
    }
    let mut ov = Overlapped {
        internal: 0,
        internal_high: 0,
        offset: 0,
        offset_high: 0,
        h_event: std::ptr::null_mut(),
    };
    unsafe {
        let _ = LockFileEx(
            file.as_raw_handle() as *mut std::ffi::c_void,
            LOCKFILE_EXCLUSIVE_LOCK,
            0,
            1,
            0,
            &mut ov,
        );
    }
}

#[cfg(not(any(unix, windows)))]
fn lock_os_file(_file: &fs::File) {}

pub(crate) fn acquire_state_lock(
    mem_mutex: &'static Mutex<()>,
    lock_path: PathBuf,
) -> StateLockGuard {
    let mem_guard = mem_mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let file_opt = lock_path
        .parent()
        .and_then(|p| fs::create_dir_all(p).ok())
        .and_then(|()| {
            fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .open(&lock_path)
                .ok()
        });
    if let Some(ref f) = file_opt {
        lock_os_file(f);
    }
    StateLockGuard {
        _file: file_opt,
        _mem: mem_guard,
    }
}

fn lock_history_state() -> StateLockGuard {
    acquire_state_lock(&HISTORY_STATE_LOCK, rounds_root_dir().join(".history.lock"))
}

/// Records which Antigravity `conversationId` is actively mutating `project_root` right before an MCP tool runs.
pub fn register_active_conv_hint(conv_id: &str, project_root: &Path) {
    let cid = conv_id.trim();
    if cid.is_empty() {
        return;
    }
    let root_norm = normalize_abs_key(project_root);
    let now_ms = unix_now_ms();
    let _guard = lock_history_state();
    let mut hints = load_conv_hints();
    hints
        .roots
        .retain(|_, v| now_ms.saturating_sub(v.updated_unix_ms) <= 120_000);
    hints.roots.insert(
        root_norm,
        ConvHintEntry {
            conv_id: cid.to_string(),
            updated_unix_ms: now_ms,
        },
    );
    let _ = atomic_write_json(&conv_hints_file_path(), &hints);
}

fn resolve_implicit_conv_id(project_root: &Path) -> Option<String> {
    let root_norm = normalize_abs_key(project_root);
    let root_p = Path::new(&root_norm);
    let now_ms = unix_now_ms();
    let hints = load_conv_hints();

    let mut best: Option<(&str, usize, u64)> = None;
    for (hint_root, entry) in &hints.roots {
        if now_ms.saturating_sub(entry.updated_unix_ms) > 120_000 {
            continue;
        }
        let hp = Path::new(hint_root);
        if root_p.starts_with(hp) || hp.starts_with(root_p) {
            let depth = hint_root.len();
            let take = match best {
                None => true,
                Some((_, best_len, best_ts)) => {
                    entry.updated_unix_ms > best_ts
                        || (entry.updated_unix_ms == best_ts && depth > best_len)
                }
            };
            if take {
                best = Some((entry.conv_id.as_str(), depth, entry.updated_unix_ms));
            }
        }
    }
    if let Some((cid, _, _)) = best {
        return Some(cid.to_string());
    }

    if let Ok(explicit_test_cid) = env::var("AH_CONV_ID")
        && !explicit_test_cid.trim().is_empty()
    {
        return Some(explicit_test_cid.trim().to_string());
    }

    let is_isolated_env = env::var_os("AH_DATA_DIR").is_some()
        || env::var_os("AH_HOME").is_some()
        || env::var_os("AH_RUNTIME_DIR").is_some();
    if !is_isolated_env
        && let Ok(agy_cid) = env::var("ANTIGRAVITY_CONVERSATION_ID")
        && !agy_cid.trim().is_empty()
    {
        return Some(agy_cid.trim().to_string());
    }

    None
}

/// Records a file modification (`before_bytes` -> `after_bytes`) into the open round staging buffer.
/// Multiple modifications to the same file within one round automatically coalesce into `(first_before -> latest_after)`.
pub fn stage_file_mutation(
    project_root: &Path,
    abs_file: &Path,
    display_path: &str,
    before_bytes: Option<&[u8]>,
    after_bytes: Option<&[u8]>,
) -> Result<()> {
    let before_sha = match before_bytes {
        Some(b) => Some(store_blob(b)?),
        None => None,
    };
    let after_sha = match after_bytes {
        Some(b) => Some(store_blob(b)?),
        None => None,
    };
    let conv_id = resolve_implicit_conv_id(project_root);

    stage_file_hashes(
        project_root,
        abs_file,
        display_path,
        before_sha,
        after_sha,
        conv_id,
    )?;
    Ok(())
}

fn stage_file_hashes(
    project_root: &Path,
    abs_file: &Path,
    display_path: &str,
    before_sha: Option<String>,
    after_sha: Option<String>,
    conv_id: Option<String>,
) -> Result<bool> {
    let abs_norm = normalize_abs_key(abs_file);
    let root_norm = normalize_abs_key(project_root);
    let disp = if display_path.trim().is_empty() {
        abs_file
            .strip_prefix(project_root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| abs_norm.clone())
    } else {
        display_path.replace('\\', "/")
    };

    let (has_active_change, disk_mutated) = {
        let _guard = lock_history_state();
        let mut staging = load_staging();
        let now_ms = unix_now_ms();
        let mut active = false;
        let mut mutated = false;

        if let Some(existing) = staging.entries.get_mut(&abs_norm) {
            if existing.after_sha256 != after_sha {
                mutated = true;
            }
            existing.after_sha256 = after_sha;
            existing.updated_unix_ms = now_ms;
            if conv_id.is_some() {
                existing.conv_id = conv_id;
            }
            if existing.before_sha256 == existing.after_sha256 {
                staging.entries.remove(&abs_norm);
            } else {
                active = true;
            }
        } else if before_sha != after_sha {
            mutated = true;
            staging.entries.insert(
                abs_norm.clone(),
                StagedFileEntry {
                    abs_path: abs_norm,
                    display_path: disp.clone(),
                    project_root: root_norm.clone(),
                    conv_id,
                    before_sha256: before_sha,
                    after_sha256: after_sha,
                    updated_unix_ms: now_ms,
                },
            );
            active = true;
        }

        atomic_write_json(&staging_file_path(), &staging)?;
        (active, mutated)
    };
    if disk_mutated {
        crate::final_audit::notify_project_mutation(Path::new(&root_norm), &disp);
    }
    Ok(has_active_change)
}

/// Claims any unattributed (`conv_id: None`) staged entries under `project_root` for `conv_id`,
/// returning the total number of staged entries currently owned by `conv_id`.
pub fn claim_unowned_staged_for_project(conv_id: &str, project_root: &Path) -> usize {
    let cid = conv_id.trim();
    if cid.is_empty() {
        return 0;
    }
    let root_norm = normalize_abs_key(project_root);
    let root_p = Path::new(&root_norm);
    let _guard = lock_history_state();
    let mut staging = load_staging();
    let mut dirty = false;

    for entry in staging.entries.values_mut() {
        if entry.conv_id.is_none() {
            let ep = Path::new(&entry.project_root);
            let fp = Path::new(&entry.abs_path);
            if ep.starts_with(root_p) || root_p.starts_with(ep) || fp.starts_with(root_p) {
                entry.conv_id = Some(cid.to_string());
                dirty = true;
            }
        }
    }

    if dirty {
        let _ = atomic_write_json(&staging_file_path(), &staging);
    }

    staging
        .entries
        .values()
        .filter(|e| e.conv_id.as_deref() == Some(cid))
        .count()
}

pub fn pending_staged_count_for_conv(conv_id: &str) -> usize {
    let cid = conv_id.trim();
    if cid.is_empty() {
        return 0;
    }
    load_staging()
        .entries
        .values()
        .filter(|e| e.conv_id.as_deref() == Some(cid))
        .count()
}

pub fn pending_staged_count_for_root(project_root: &Path) -> usize {
    let root_norm = normalize_abs_key(project_root);
    let rp = Path::new(&root_norm);
    load_staging()
        .entries
        .values()
        .filter(|e| {
            let ep = Path::new(&e.project_root);
            let fp = Path::new(&e.abs_path);
            ep.starts_with(rp) || rp.starts_with(ep) || fp.starts_with(rp)
        })
        .count()
}

/// Captures a pre-edit snapshot before Antigravity executes a native `edit_file` / `write_file`
/// on an auxiliary non-`.py` file inside a Python project.
pub fn snapshot_pre_native_edit(target_file: &Path, py_project_root: &Path, conv_id: Option<&str>) {
    let abs_norm = normalize_abs_key(target_file);
    let root_norm = normalize_abs_key(py_project_root);
    let p_abs = PathBuf::from(&abs_norm);
    let before_sha = if p_abs.is_file() {
        fs::read(&p_abs).ok().and_then(|b| store_blob(&b).ok())
    } else {
        None
    };
    let disp = p_abs
        .strip_prefix(&root_norm)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| abs_norm.clone());

    let _guard = lock_history_state();
    let mut pending = load_pending_native();
    pending.files.insert(
        abs_norm.clone(),
        PendingNativeEntry {
            abs_path: abs_norm,
            display_path: disp,
            project_root: root_norm,
            conv_id: conv_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from),
            before_sha256: before_sha,
        },
    );
    let _ = atomic_write_json(&pending_native_file_path(), &pending);
}

/// Commits the post-edit disk state of a native `edit_file` / `write_file` into the active round staging buffer.
/// Returns `true` if the target file belonged to a tracked Python project and currently has a staged modification.
pub fn commit_post_native_edit(target_file: &Path, conv_id: Option<&str>) -> bool {
    let abs_norm = normalize_abs_key(target_file);
    let pre = {
        let _guard = lock_history_state();
        let mut pending = load_pending_native();
        let Some(entry) = pending.files.remove(&abs_norm) else {
            return false;
        };
        let _ = atomic_write_json(&pending_native_file_path(), &pending);
        entry
    };

    let p_abs = PathBuf::from(&pre.abs_path);
    let after_sha = if p_abs.is_file() {
        fs::read(&p_abs).ok().and_then(|b| store_blob(&b).ok())
    } else {
        None
    };

    let eff_conv = conv_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or(pre.conv_id);

    stage_file_hashes(
        Path::new(&pre.project_root),
        &p_abs,
        &pre.display_path,
        pre.before_sha256,
        after_sha,
        eff_conv,
    )
    .unwrap_or(false)
}

pub fn current_next_round_seq() -> u64 {
    load_index().next_seq
}

pub fn rounds_since_seq(min_seq_inclusive: u64) -> Vec<RoundRecord> {
    let idx = load_index();
    let mut out: Vec<RoundRecord> = idx
        .rounds
        .into_iter()
        .filter(|r| r.seq >= min_seq_inclusive)
        .collect();
    enrich_round_conv_titles(&mut out);
    out
}

pub fn rounds_for_conv_since_seq(conv_id: &str, min_seq_inclusive: u64) -> Vec<RoundRecord> {
    let cid = conv_id.trim();
    if cid.is_empty() {
        return Vec::new();
    }
    let idx = load_index();
    let mut out: Vec<RoundRecord> = idx
        .rounds
        .into_iter()
        .filter(|r| r.seq >= min_seq_inclusive && r.conv_id.as_deref() == Some(cid))
        .collect();
    enrich_round_conv_titles(&mut out);
    out
}

/// Seals all staged file modifications into a permanent `RoundRecord` (standalone CLI / MCP entrypoint),
/// running the full PEP / `@ah` / `ruff` / `basedpyright` quality gate on touched Python project roots first.
pub fn seal_active_round(note: Option<String>) -> Result<RoundEndReport> {
    seal_round_for_conv_inner(None, &[], note, true)
}

/// Seals staged file modifications for a specific Antigravity `conversationId`, running the quality gate first.
pub fn seal_round_for_conv(
    conv_id: Option<&str>,
    claim_roots: &[String],
    note: Option<String>,
) -> Result<RoundEndReport> {
    seal_round_for_conv_inner(conv_id, claim_roots, note, true)
}

/// Emergency safety-net seal (e.g. `USER_CANCELED` stop hook) that snapshots staged edits without running external gates.
pub fn seal_round_for_conv_emergency(
    conv_id: Option<&str>,
    note: Option<String>,
) -> Result<RoundEndReport> {
    seal_round_for_conv_inner(conv_id, &[], note, false)
}

fn entry_matches_conv(
    entry: &StagedFileEntry,
    cid_opt: Option<&str>,
    claim_roots: &[String],
) -> bool {
    match cid_opt {
        None => true,
        Some(cid) => {
            entry.conv_id.as_deref() == Some(cid)
                || (entry.conv_id.is_none()
                    && claim_roots
                        .iter()
                        .any(|r| Path::new(&entry.project_root).starts_with(Path::new(r))))
        }
    }
}

fn seal_round_for_conv_inner(
    conv_id: Option<&str>,
    claim_roots: &[String],
    note: Option<String>,
    enforce_quality_gate: bool,
) -> Result<RoundEndReport> {
    let cid_opt = conv_id.map(str::trim).filter(|s| !s.is_empty());

    let mut gate_formatted_files = Vec::new();
    let mut gate_ruff_status: Option<String> = None;
    let mut gate_basedpyright_status: Option<String> = None;
    let mut gate_git_healed = Vec::new();
    let mut gate_cohesion_hints = Vec::new();
    let mut gate_version_hints = Vec::new();
    let mut final_audit_roots_checked: Vec<PathBuf> = Vec::new();

    if enforce_quality_gate {
        let pre_staging = load_staging();
        let mut push_audit_root = |p: PathBuf| {
            let norm = normalize_abs_key(&p);
            let np = PathBuf::from(norm);
            if !final_audit_roots_checked.contains(&np) {
                final_audit_roots_checked.push(np);
            }
        };

        for entry in pre_staging.entries.values() {
            if entry_matches_conv(entry, cid_opt, claim_roots) {
                push_audit_root(PathBuf::from(&entry.project_root));
            }
        }
        for cr in claim_roots {
            if !cr.trim().is_empty() {
                push_audit_root(PathBuf::from(cr.trim()));
            }
        }
        if cid_opt.is_none() && pre_staging.entries.is_empty() {
            if let Ok(cwd) = std::env::current_dir() {
                push_audit_root(cwd);
            }
            for active_root in crate::final_audit::active_final_audit_roots() {
                push_audit_root(active_root);
            }
        }

        let mut py_roots_to_check: Vec<String> = Vec::new();
        for entry in pre_staging.entries.values() {
            if entry_matches_conv(entry, cid_opt, claim_roots) {
                let candidate = Path::new(&entry.project_root);
                if candidate.is_dir()
                    && let Some(py_root) = crate::lang::detect_managed_project_root(candidate)
                    && !py_roots_to_check.contains(&py_root)
                {
                    py_roots_to_check.push(py_root);
                }
            }
        }

        // If standalone `ah -n` is invoked inside a managed project directory with 0 matching staged files,
        // still run the project quality & shared-FS Git health gate on the current directory.
        if py_roots_to_check.is_empty()
            && cid_opt.is_none()
            && let Ok(cwd) = std::env::current_dir()
            && let Some(py_root) = crate::lang::detect_managed_project_root(&cwd)
        {
            py_roots_to_check.push(py_root);
        }

        for py_root in &py_roots_to_check {
            push_audit_root(PathBuf::from(py_root));
        }

        // Enforce optional `-f` / `--final` sequential audit lock BEFORE quality gates mutate spacing!
        for audit_root in &final_audit_roots_checked {
            crate::final_audit::verify_final_audit_gate(audit_root)?;
        }

        for py_root in &py_roots_to_check {
            if let Some(cid) = cid_opt {
                register_active_conv_hint(cid, Path::new(py_root));
            }
            let had_completed_final =
                crate::final_audit::has_active_final_audit_session(Path::new(py_root));
            let summary = crate::tidy::run_project_quality_gate(Path::new(py_root), None)?;
            if had_completed_final {
                crate::final_audit::refresh_completed_final_audit_snapshot(Path::new(py_root));
            }
            gate_formatted_files.extend(summary.formatted_files);
            gate_ruff_status = Some(summary.ruff_status);
            gate_basedpyright_status = Some(summary.basedpyright_status);
            for gh in summary.git_healed {
                if !gate_git_healed.contains(&gh) {
                    gate_git_healed.push(gh);
                }
            }
            for h in summary.cohesion_hints {
                if !gate_cohesion_hints.contains(&h) {
                    gate_cohesion_hints.push(h);
                }
            }
            if let Some(ver) = crate::tidy::read_project_version(Path::new(py_root)) {
                let v_hint = format!(
                    "{py_root}: current version is `{ver}` ( non-mandatory: decide whether a version update across `pyproject.toml`, `VERSION.md`, and `__init__.py` `__version__` is needed now, or leave unchanged if further user edits remain )"
                );
                if !gate_version_hints.contains(&v_hint) {
                    gate_version_hints.push(v_hint);
                }
            }
        }
    }

    let commit_guard = lock_history_state();
    let mut staging = load_staging();
    let mut index = load_index();

    let mut selected_entries: Vec<StagedFileEntry> = Vec::new();
    let mut retained_entries: BTreeMap<String, StagedFileEntry> = BTreeMap::new();

    for (k, entry) in staging.entries {
        if entry_matches_conv(&entry, cid_opt, claim_roots) {
            selected_entries.push(entry);
        } else {
            retained_entries.insert(k, entry);
        }
    }

    if selected_entries.is_empty() {
        let total_rounds = index.rounds.len();
        drop(commit_guard);
        if enforce_quality_gate {
            for r in &final_audit_roots_checked {
                crate::final_audit::clear_final_audit_session(r);
            }
        }
        return Ok(RoundEndReport {
            sealed: false,
            round: None,
            total_recorded_rounds: total_rounds,
            formatted_files: gate_formatted_files,
            ruff_status: gate_ruff_status,
            basedpyright_status: gate_basedpyright_status,
            git_healed: gate_git_healed,
            cohesion_hints: gate_cohesion_hints,
            version_hints: gate_version_hints,
        });
    }

    let mut file_entries = Vec::new();
    let mut total_added = 0usize;
    let mut total_removed = 0usize;
    let mut roots_seen: Vec<String> = Vec::new();
    let mut unique_convs: HashSet<String> = HashSet::new();

    let mut id_hasher = Sha256::new();
    let now_ms = unix_now_ms();
    id_hasher.update(index.next_seq.to_le_bytes());
    id_hasher.update(now_ms.to_le_bytes());

    for entry in &selected_entries {
        if let Some(c) = &entry.conv_id {
            unique_convs.insert(c.clone());
        }
        if entry.before_sha256 == entry.after_sha256 {
            continue;
        }
        let before_bytes = match &entry.before_sha256 {
            Some(sha) => Some(read_blob(sha)?),
            None => None,
        };
        let after_bytes = match &entry.after_sha256 {
            Some(sha) => Some(read_blob(sha)?),
            None => None,
        };

        if before_bytes == after_bytes {
            continue;
        }

        id_hasher.update(entry.abs_path.as_bytes());
        if let Some(s) = &entry.after_sha256 {
            id_hasher.update(s.as_bytes());
        }

        let status = match (&before_bytes, &after_bytes) {
            (None, Some(_)) => "created",
            (Some(_), None) => "deleted",
            _ => "modified",
        };

        let old_txt = before_bytes
            .as_deref()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default();
        let new_txt = after_bytes
            .as_deref()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default();

        let (added, removed, raw_hunks, raw_udiff) =
            compute_unified_diff(&old_txt, &new_txt, &entry.display_path, 2);

        total_added += added;
        total_removed += removed;
        if !roots_seen.contains(&entry.project_root) {
            roots_seen.push(entry.project_root.clone());
        }

        let capped_hunks = cap_diff_hunks(raw_hunks, MAX_STORED_HUNK_LINES_PER_FILE);
        let capped_udiff = cap_utf8_str(&raw_udiff, MAX_STORED_UDIFF_BYTES_PER_FILE);

        file_entries.push(RoundFileEntry {
            abs_path: entry.abs_path.clone(),
            display_path: entry.display_path.clone(),
            status: status.to_string(),
            before_sha256: entry.before_sha256.clone(),
            after_sha256: entry.after_sha256.clone(),
            added_lines: added,
            removed_lines: removed,
            unified_diff: capped_udiff,
            diff_hunks: capped_hunks,
        });
    }

    // Persist remaining unsealed entries from other conversations (never wipe sibling conversations!)
    staging.entries = retained_entries;
    let _ = atomic_write_json(&staging_file_path(), &staging);

    let mut pending = load_pending_native();
    match cid_opt {
        None => pending.files.clear(),
        Some(cid) => pending
            .files
            .retain(|_, p| p.conv_id.as_deref() != Some(cid)),
    }
    let _ = atomic_write_json(&pending_native_file_path(), &pending);

    if file_entries.is_empty() {
        let total_rounds = index.rounds.len();
        gc_orphan_blobs(&index, &staging);
        drop(commit_guard);
        if enforce_quality_gate {
            for r in &final_audit_roots_checked {
                crate::final_audit::clear_final_audit_session(r);
            }
        }
        return Ok(RoundEndReport {
            sealed: false,
            round: None,
            total_recorded_rounds: total_rounds,
            formatted_files: gate_formatted_files,
            ruff_status: gate_ruff_status,
            basedpyright_status: gate_basedpyright_status,
            git_healed: gate_git_healed,
            cohesion_hints: gate_cohesion_hints,
            version_hints: gate_version_hints,
        });
    }

    let seq = index.next_seq;
    index.next_seq += 1;
    let short_hex = hex_encode(&id_hasher.finalize())[..6].to_string();
    let round_id = format!("r{seq}-{short_hex}");
    let project_root = if roots_seen.len() == 1 {
        roots_seen.remove(0)
    } else {
        common_ancestor_display(&roots_seen)
    };

    let clean_note = note.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());

    let record_conv_id = cid_opt.map(String::from).or_else(|| {
        if unique_convs.len() == 1 {
            unique_convs.into_iter().next()
        } else {
            None
        }
    });

    let snapshot_conv_title = resolve_live_antigravity_title(record_conv_id.as_deref());
    let record = RoundRecord {
        seq,
        id: round_id,
        timestamp_unix_ms: now_ms,
        project_root,
        conv_id: record_conv_id,
        conv_title: snapshot_conv_title,
        note: clean_note,
        files_changed: file_entries.len(),
        added_lines: total_added,
        removed_lines: total_removed,
        files: file_entries,
    };

    index.rounds.insert(0, record.clone());
    if index.rounds.len() > MAX_RECORDED_ROUNDS {
        index.rounds.truncate(MAX_RECORDED_ROUNDS);
    }

    atomic_write_json(&index_file_path(), &index)?;
    let total_rounds = index.rounds.len();
    gc_orphan_blobs(&index, &staging);
    drop(commit_guard);
    if enforce_quality_gate {
        for r in &final_audit_roots_checked {
            crate::final_audit::clear_final_audit_session(r);
        }
        crate::final_audit::clear_final_audit_session(Path::new(&record.project_root));
    }

    let mut returned_record = [record];
    enrich_round_conv_titles(&mut returned_record);
    let [enriched_record] = returned_record;

    Ok(RoundEndReport {
        sealed: true,
        round: Some(enriched_record),
        total_recorded_rounds: total_rounds,
        formatted_files: gate_formatted_files,
        ruff_status: gate_ruff_status,
        basedpyright_status: gate_basedpyright_status,
        git_healed: gate_git_healed,
        cohesion_hints: gate_cohesion_hints,
        version_hints: gate_version_hints,
    })
}

pub fn list_rounds() -> RoundsReport {
    let mut index = load_index();
    let staging = load_staging();
    enrich_round_conv_titles(&mut index.rounds);
    RoundsReport {
        max_rounds: MAX_RECORDED_ROUNDS,
        pending_staged_files: staging.entries.len(),
        rounds: index.rounds,
    }
}

/// Time-travels the workspace back to the state immediately BEFORE `target_id` was executed,
/// reverting any open uncommitted changes plus all sealed rounds from newest back through `target_id`.
pub fn undo_to_round(target_id: &str, force: bool) -> Result<UndoReport> {
    let q = target_id.trim();
    if q.is_empty() {
        bail!("`-u` / `--undo` target ID cannot be empty");
    }

    let undo_guard = lock_history_state();
    let mut index = load_index();
    let staging = load_staging();

    if q.eq_ignore_ascii_case("staging") {
        if staging.entries.is_empty() {
            bail!("No uncommitted staged edits available to revert");
        }
        return revert_staging_only(staging, force, undo_guard);
    }

    if index.rounds.is_empty() {
        if !staging.entries.is_empty()
            && (q.eq_ignore_ascii_case("latest") || q.eq_ignore_ascii_case("last"))
        {
            return revert_staging_only(staging, force, undo_guard);
        }
        bail!("No recorded modification rounds available to undo");
    }

    let target_idx = resolve_round_position(&index.rounds, q)?;

    // Build chronological rollback plan from newest (`staging`, then `rounds[0]`, ..., `rounds[target_idx]`):
    // - `latest_expected_after` tracks the SHA-256 AutoHouse most recently wrote to disk for dirty checking.
    // - `earliest_before` tracks the exact pre-`target_id` SHA-256 each file must be restored to!
    let mut latest_expected_after: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
    let mut earliest_before: BTreeMap<String, (String, String, Option<String>)> = BTreeMap::new();

    for st in staging.entries.values() {
        latest_expected_after
            .entry(st.abs_path.clone())
            .or_insert_with(|| (st.display_path.clone(), st.after_sha256.clone()));
        earliest_before.insert(
            st.abs_path.clone(),
            (
                st.display_path.clone(),
                st.project_root.clone(),
                st.before_sha256.clone(),
            ),
        );
    }

    let mut undone_ids = Vec::with_capacity(target_idx + 1);
    for round in &index.rounds[..=target_idx] {
        undone_ids.push(round.id.clone());
        for f in &round.files {
            latest_expected_after
                .entry(f.abs_path.clone())
                .or_insert_with(|| (f.display_path.clone(), f.after_sha256.clone()));
            earliest_before.insert(
                f.abs_path.clone(),
                (
                    f.display_path.clone(),
                    round.project_root.clone(),
                    f.before_sha256.clone(),
                ),
            );
        }
    }

    // 1. Pre-flight dirty check (unless `--force`) so unrecorded manual user edits are protected!
    if !force {
        for (abs_p, (disp, expected_after)) in &latest_expected_after {
            let p = Path::new(abs_p);
            let actual_sha = if p.is_file() {
                let bytes = fs::read(p).with_context(|| {
                    format!("Failed to read `{}` during undo check", p.display())
                })?;
                Some(sha256_hex(&bytes))
            } else {
                None
            };
            if &actual_sha != expected_after {
                bail!(
                    "Undo aborted: `{disp}` ( `{abs_p}` ) has been modified outside AutoHouse since the last recorded round ( pass `--force` to overwrite )"
                );
            }
        }
    }

    // 2. Verify all required restoration blobs exist BEFORE mutating any file on disk!
    let mut restore_plan: Vec<(PathBuf, String, PathBuf, Option<Vec<u8>>)> =
        Vec::with_capacity(earliest_before.len());
    for (abs_p, (disp, proj_root, before_sha)) in earliest_before {
        let bytes_opt = match before_sha {
            Some(ref sha) => Some(read_blob(sha).with_context(|| {
                format!("Missing snapshot blob `{sha}` required to restore `{disp}`")
            })?),
            None => None,
        };
        restore_plan.push((
            PathBuf::from(abs_p),
            disp,
            PathBuf::from(proj_root),
            bytes_opt,
        ));
    }

    // 3. Apply atomic disk restoration / deletion
    let mut restored_files = Vec::new();
    let mut deleted_files = Vec::new();

    for (abs_path, disp, proj_root, target_bytes) in restore_plan {
        match target_bytes {
            Some(bytes) => {
                if let Some(parent) = abs_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                atomic_write_bytes(&abs_path, &bytes)?;
                restored_files.push(disp);
            }
            None => {
                if abs_path.is_file() {
                    fs::remove_file(&abs_path).with_context(|| {
                        format!("Failed to remove created file {}", abs_path.display())
                    })?;
                }
                prune_empty_parent_dirs(&abs_path, &proj_root);
                deleted_files.push(disp);
            }
        }
    }

    // 4. Prune undone rounds from `index.json`, clear staging, and GC orphaned blobs
    index.rounds.drain(..=target_idx);
    atomic_write_json(&index_file_path(), &index)?;
    let _ = atomic_write_json(&staging_file_path(), &StagingState::default());
    let _ = atomic_write_json(&pending_native_file_path(), &PendingNativeState::default());
    let remaining_rounds = index.rounds.len();
    gc_orphan_blobs(&index, &StagingState::default());
    drop(undo_guard);
    crate::final_audit::clear_all_final_audit_sessions();

    Ok(UndoReport {
        target_round_id: q.to_string(),
        undone_rounds: undone_ids,
        restored_files,
        deleted_files,
        remaining_rounds,
    })
}

fn revert_staging_only(
    staging: StagingState,
    force: bool,
    undo_guard: StateLockGuard,
) -> Result<UndoReport> {
    if !force {
        for st in staging.entries.values() {
            let p = Path::new(&st.abs_path);
            let actual_sha = if p.is_file() {
                let bytes = fs::read(p).with_context(|| {
                    format!("Failed to read `{}` during undo check", p.display())
                })?;
                Some(sha256_hex(&bytes))
            } else {
                None
            };
            if actual_sha != st.after_sha256 {
                bail!(
                    "Undo aborted: `{}` ( `{}` ) has been modified outside AutoHouse since the last staged edit ( pass `--force` to overwrite )",
                    st.display_path,
                    st.abs_path
                );
            }
        }
    }

    let mut restore_plan: Vec<(PathBuf, String, PathBuf, Option<Vec<u8>>)> =
        Vec::with_capacity(staging.entries.len());
    for st in staging.entries.values() {
        let bytes_opt = match &st.before_sha256 {
            Some(sha) => Some(read_blob(sha).with_context(|| {
                format!(
                    "Missing snapshot blob `{sha}` required to restore `{}`",
                    st.display_path
                )
            })?),
            None => None,
        };
        restore_plan.push((
            PathBuf::from(&st.abs_path),
            st.display_path.clone(),
            PathBuf::from(&st.project_root),
            bytes_opt,
        ));
    }

    let mut restored_files = Vec::new();
    let mut deleted_files = Vec::new();
    for (abs_path, disp, proj_root, target_bytes) in restore_plan {
        match target_bytes {
            Some(bytes) => {
                if let Some(parent) = abs_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                atomic_write_bytes(&abs_path, &bytes)?;
                restored_files.push(disp);
            }
            None => {
                if abs_path.is_file() {
                    fs::remove_file(&abs_path)?;
                }
                prune_empty_parent_dirs(&abs_path, &proj_root);
                deleted_files.push(disp);
            }
        }
    }
    let _ = atomic_write_json(&staging_file_path(), &StagingState::default());
    let _ = atomic_write_json(&pending_native_file_path(), &PendingNativeState::default());
    let idx = load_index();
    let remaining_rounds = idx.rounds.len();
    gc_orphan_blobs(&idx, &StagingState::default());
    drop(undo_guard);
    crate::final_audit::clear_all_final_audit_sessions();
    Ok(UndoReport {
        target_round_id: "staging".to_string(),
        undone_rounds: vec!["staging".to_string()],
        restored_files,
        deleted_files,
        remaining_rounds,
    })
}

fn resolve_round_position(rounds: &[RoundRecord], query: &str) -> Result<usize> {
    let q_low = query.trim().trim_start_matches('#').to_ascii_lowercase();
    if q_low == "latest" || q_low == "last" {
        return Ok(0);
    }

    // 1. Exact ID match (`r12-8f3a1c`)
    if let Some(pos) = rounds
        .iter()
        .position(|r| r.id.eq_ignore_ascii_case(&q_low))
    {
        return Ok(pos);
    }

    // 2. Numeric sequence match (`12` or `r12`)
    let num_cand = q_low.strip_prefix('r').unwrap_or(&q_low);
    if let Ok(seq_num) = num_cand.parse::<u64>()
        && let Some(pos) = rounds.iter().position(|r| r.seq == seq_num)
    {
        return Ok(pos);
    }

    // 3. Unique hash suffix/prefix match (`8f3a1c`)
    let suffix_matches: Vec<usize> = rounds
        .iter()
        .enumerate()
        .filter_map(|(idx, r)| {
            let hash_part = r.id.split_once('-').map(|(_, h)| h).unwrap_or(&r.id);
            if hash_part.eq_ignore_ascii_case(&q_low)
                || r.id.to_ascii_lowercase().starts_with(&q_low)
            {
                Some(idx)
            } else {
                None
            }
        })
        .collect();

    if suffix_matches.len() == 1 {
        return Ok(suffix_matches[0]);
    }
    if suffix_matches.len() > 1 {
        bail!(
            "Ambiguous round ID `{query}` matches multiple rounds; please specify full ID ( e.g. `{}` )",
            rounds[suffix_matches[0]].id
        );
    }

    bail!(
        "Round ID `{query}` not found in the 30-round modification history ( run `ah -u` to list available round IDs )"
    )
}

fn prune_empty_parent_dirs(file_path: &Path, stop_at_root: &Path) {
    let mut cur = file_path.parent();
    while let Some(dir) = cur {
        if dir == stop_at_root || !dir.starts_with(stop_at_root) {
            break;
        }
        let is_empty = fs::read_dir(dir)
            .ok()
            .is_some_and(|mut it| it.next().is_none());
        if is_empty {
            let _ = fs::remove_dir(dir);
            cur = dir.parent();
        } else {
            break;
        }
    }
}

fn store_blob(bytes: &[u8]) -> Result<String> {
    let hex = sha256_hex(bytes);
    let path = blobs_dir().join(&hex);
    if !path.is_file() {
        atomic_write_bytes(&path, bytes)?;
    }
    Ok(hex)
}

fn read_blob(sha_hex: &str) -> Result<Vec<u8>> {
    let path = blobs_dir().join(sha_hex);
    fs::read(&path).with_context(|| format!("Failed to read history blob {}", path.display()))
}

fn gc_orphan_blobs(index: &RoundsIndex, staging: &StagingState) {
    let b_dir = blobs_dir();
    if !b_dir.is_dir() {
        return;
    }

    let mut live: HashSet<&str> = HashSet::new();
    for r in &index.rounds {
        for f in &r.files {
            if let Some(s) = f.before_sha256.as_deref() {
                live.insert(s);
            }
            if let Some(s) = f.after_sha256.as_deref() {
                live.insert(s);
            }
        }
    }
    for st in staging.entries.values() {
        if let Some(s) = st.before_sha256.as_deref() {
            live.insert(s);
        }
        if let Some(s) = st.after_sha256.as_deref() {
            live.insert(s);
        }
    }
    let pending = load_pending_native();
    for p in pending.files.values() {
        if let Some(s) = p.before_sha256.as_deref() {
            live.insert(s);
        }
    }

    if let Ok(entries) = fs::read_dir(&b_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file()
                && let Some(name) = p.file_name().and_then(|s| s.to_str())
                && !name.contains(".tmp.")
                && !live.contains(name)
            {
                let _ = fs::remove_file(p);
            }
        }
    }
}

fn load_staging() -> StagingState {
    fs::read_to_string(staging_file_path())
        .ok()
        .and_then(|s| serde_json::from_str::<StagingState>(&s).ok())
        .unwrap_or_default()
}

fn load_pending_native() -> PendingNativeState {
    fs::read_to_string(pending_native_file_path())
        .ok()
        .and_then(|s| serde_json::from_str::<PendingNativeState>(&s).ok())
        .unwrap_or_default()
}

fn load_conv_hints() -> ActiveConvHints {
    fs::read_to_string(conv_hints_file_path())
        .ok()
        .and_then(|s| serde_json::from_str::<ActiveConvHints>(&s).ok())
        .unwrap_or_default()
}

fn load_index() -> RoundsIndex {
    fs::read_to_string(index_file_path())
        .ok()
        .and_then(|s| serde_json::from_str::<RoundsIndex>(&s).ok())
        .unwrap_or_default()
}

fn atomic_write_json<T: Serialize>(path: &Path, val: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(val)?;
    atomic_write_bytes(path, &bytes)
}

pub(crate) fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(1);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create directory {}", parent.display()))?;
    }
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("data");
    let tmp_path = path.with_file_name(format!(".{file_name}.tmp.{pid}.{nanos}.{seq}"));
    fs::write(&tmp_path, bytes)
        .with_context(|| format!("Failed to write temp file {}", tmp_path.display()))?;
    if cfg!(windows) && path.exists() {
        let _ = fs::remove_file(path);
    }
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err).with_context(|| {
            format!(
                "Failed to atomically rename {} -> {}",
                tmp_path.display(),
                path.display()
            )
        });
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex_encode(&digest)
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn cap_diff_hunks(hunks: Vec<DiffHunk>, max_lines: usize) -> Vec<DiffHunk> {
    let mut budget = max_lines;
    let mut out = Vec::new();
    for mut h in hunks {
        if budget == 0 {
            break;
        }
        if h.lines.len() > budget {
            h.lines.truncate(budget);
        }
        budget = budget.saturating_sub(h.lines.len());
        out.push(h);
    }
    out
}

fn cap_utf8_str(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut cut = max_bytes;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}\n... ( diff truncated )", &s[..cut])
}

fn common_ancestor_display(roots: &[String]) -> String {
    let Some(first) = roots.first() else {
        return ".".to_string();
    };
    let mut cur = PathBuf::from(first);
    for other in &roots[1..] {
        let op = Path::new(other);
        while !op.starts_with(&cur) {
            if let Some(p) = cur.parent() {
                cur = p.to_path_buf();
            } else {
                return first.clone();
            }
        }
    }
    clean_win_verbatim_path(&cur)
}

fn normalize_abs_key(path: &Path) -> String {
    crate::lang::normalize_path_preserving_tail(path)
}

fn antigravity_data_dir() -> Option<PathBuf> {
    if let Ok(v) = env::var("AH_ANTIGRAVITY_DIR")
        && !v.trim().is_empty()
    {
        return Some(PathBuf::from(v.trim()));
    }
    crate::lang::user_home_dir().map(|h| h.join(".gemini").join("antigravity"))
}

fn is_safe_conv_id(cid: &str) -> bool {
    !cid.is_empty()
        && cid.len() <= 128
        && cid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Order-independent fast metadata signature over Antigravity's conversation title files
/// (`annotations/*.pbtxt` + `agyhub_summaries_proto.pb`) so `MON Console` delta polling
/// detects live conversation renames immediately with ~0.0% idle CPU.
pub fn antigravity_conv_titles_sig() -> (u64, u64) {
    fn stamp_of(p: &Path) -> (u64, u64) {
        let Ok(m) = fs::metadata(p) else {
            return (0, 0);
        };
        let mtime = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        (m.len(), mtime)
    }

    fn mix64(mut x: u64) -> u64 {
        x ^= x >> 30;
        x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x ^= x >> 27;
        x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }

    let Some(agy_dir) = antigravity_data_dir() else {
        return (0, 0);
    };

    let pb_st = stamp_of(&agy_dir.join("agyhub_summaries_proto.pb"));
    let ann_dir = agy_dir.join("annotations");
    let ann_dir_st = stamp_of(&ann_dir);

    let mut count_and_bytes = pb_st.0.wrapping_add(ann_dir_st.0);
    let mut hash_sum = mix64(pb_st.0 ^ pb_st.1).wrapping_add(mix64(ann_dir_st.1));

    if let Ok(rd) = fs::read_dir(&ann_dir) {
        for entry in rd.flatten().take(512) {
            let name = entry.file_name();
            let name_bytes = name.to_string_lossy();
            if !name_bytes.ends_with(".pbtxt") {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let len = meta.len();
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let mut fnv: u64 = 0xcbf2_9ce4_8422_2325;
            for &b in name_bytes.as_bytes() {
                fnv ^= u64::from(b);
                fnv = fnv.wrapping_mul(0x0100_0000_01b3);
            }
            count_and_bytes = count_and_bytes.wrapping_add(len).wrapping_add(1);
            hash_sum = hash_sum.wrapping_add(mix64(fnv ^ len.rotate_left(17) ^ mtime));
        }
    }

    (count_and_bytes, hash_sum)
}

fn resolve_live_antigravity_title(conv_id: Option<&str>) -> Option<String> {
    let cid = conv_id?.trim();
    if !is_safe_conv_id(cid) || cid.eq_ignore_ascii_case("default") {
        return None;
    }
    let agy_dir = antigravity_data_dir()?;
    if let Some(custom) = read_custom_pbtxt_title(&agy_dir, cid) {
        return Some(custom);
    }
    let summaries = load_agyhub_summaries(&agy_dir);
    summaries.get(cid).cloned()
}

fn enrich_round_conv_titles(rounds: &mut [RoundRecord]) {
    if rounds.is_empty() {
        return;
    }
    let agy_dir = antigravity_data_dir();
    let mut memo: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut summaries_cache: Option<BTreeMap<String, String>> = None;

    for r in rounds {
        let Some(raw_cid) = r
            .conv_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            if r.conv_title
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
            {
                r.conv_title = Some("CLI".to_string());
            }
            continue;
        };

        if raw_cid.eq_ignore_ascii_case("default") {
            if r.conv_title
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
            {
                r.conv_title = Some("CLI".to_string());
            }
            continue;
        }

        let live_opt = if let Some(cached) = memo.get(raw_cid) {
            cached.clone()
        } else {
            let resolved = agy_dir.as_deref().and_then(|dir| {
                if !is_safe_conv_id(raw_cid) {
                    return None;
                }
                if let Some(t) = read_custom_pbtxt_title(dir, raw_cid) {
                    return Some(t);
                }
                let map = summaries_cache.get_or_insert_with(|| load_agyhub_summaries(dir));
                map.get(raw_cid).cloned()
            });
            memo.insert(raw_cid.to_string(), resolved.clone());
            resolved
        };

        if let Some(live_title) = live_opt {
            r.conv_title = Some(live_title);
        } else {
            let has_real_snapshot = r
                .conv_title
                .as_deref()
                .map(str::trim)
                .is_some_and(|s| !s.is_empty() && !s.starts_with('#') && s != "CLI");
            if !has_real_snapshot {
                let short: String = raw_cid.chars().take(6).collect();
                r.conv_title = Some(format!("#{short}"));
            }
        }
    }
}

fn read_custom_pbtxt_title(agy_dir: &Path, cid: &str) -> Option<String> {
    let pbtxt_path = agy_dir.join("annotations").join(format!("{cid}.pbtxt"));
    let meta = fs::metadata(&pbtxt_path).ok()?;
    if !meta.is_file() || meta.len() > 512 * 1024 {
        return None;
    }
    let bytes = fs::read(&pbtxt_path).ok()?;
    parse_pbtxt_title(&bytes)
}

fn normalize_single_line_title(raw: &str) -> Option<String> {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        None
    } else {
        Some(collapsed)
    }
}

fn parse_pbtxt_title(bytes: &[u8]) -> Option<String> {
    let mut i = 0usize;
    let mut brace_depth = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'"' | b'\'' => {
                let _ = consume_pbtxt_quoted(bytes, &mut i);
            }
            b'{' => {
                brace_depth += 1;
                i += 1;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                i += 1;
            }
            b't' if brace_depth == 0
                && (i == 0 || !is_pbtxt_ident_byte(bytes[i - 1]))
                && bytes.get(i..i + 5) == Some(b"title") =>
            {
                let mut j = i + 5;
                if j < bytes.len() && is_pbtxt_ident_byte(bytes[j]) {
                    i = j;
                    continue;
                }
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if bytes.get(j) == Some(&b':') {
                    j += 1;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if matches!(bytes.get(j), Some(b'"' | b'\'')) {
                        let raw = consume_pbtxt_quoted(bytes, &mut j)?;
                        let decoded = String::from_utf8_lossy(&raw);
                        return normalize_single_line_title(&decoded);
                    }
                }
                i = j;
            }
            _ => {
                i += 1;
            }
        }
    }
    None
}

fn is_pbtxt_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn consume_pbtxt_quoted(bytes: &[u8], pos: &mut usize) -> Option<Vec<u8>> {
    let quote = *bytes.get(*pos)?;
    *pos += 1;
    let mut out = Vec::new();
    while *pos < bytes.len() {
        let b = bytes[*pos];
        *pos += 1;
        if b == quote {
            return Some(out);
        }
        if b != b'\\' {
            out.push(b);
            continue;
        }
        let esc = *bytes.get(*pos)?;
        *pos += 1;
        match esc {
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'\\' => out.push(b'\\'),
            b'"' => out.push(b'"'),
            b'\'' => out.push(b'\''),
            b'0'..=b'7' => {
                let mut val = u16::from(esc - b'0');
                for _ in 0..2 {
                    if let Some(&d @ b'0'..=b'7') = bytes.get(*pos) {
                        val = val * 8 + u16::from(d - b'0');
                        *pos += 1;
                    } else {
                        break;
                    }
                }
                out.push((val & 0xff) as u8);
            }
            b'x' | b'X' => {
                let mut val = 0u8;
                let mut digits = 0usize;
                while digits < 2 {
                    if let Some(h) = bytes.get(*pos).and_then(|c| (*c as char).to_digit(16)) {
                        val = (val << 4) | (h as u8);
                        *pos += 1;
                        digits += 1;
                    } else {
                        break;
                    }
                }
                if digits > 0 {
                    out.push(val);
                } else {
                    out.push(esc);
                }
            }
            other => out.push(other),
        }
    }
    None
}

fn load_agyhub_summaries(agy_dir: &Path) -> BTreeMap<String, String> {
    let pb_path = agy_dir.join("agyhub_summaries_proto.pb");
    let Ok(meta) = fs::metadata(&pb_path) else {
        return BTreeMap::new();
    };
    if !meta.is_file() || meta.len() > 16 * 1024 * 1024 {
        return BTreeMap::new();
    }
    let Ok(bytes) = fs::read(&pb_path) else {
        return BTreeMap::new();
    };
    parse_agyhub_summaries_pb(&bytes)
}

fn read_pb_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    while shift < 64 {
        let b = *buf.get(*pos)?;
        *pos += 1;
        val |= u64::from(b & 0x7f) << shift;
        if (b & 0x80) == 0 {
            return Some(val);
        }
        shift += 7;
    }
    None
}

fn read_pb_len_bytes<'a>(buf: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    let len = usize::try_from(read_pb_varint(buf, pos)?).ok()?;
    let end = pos.checked_add(len)?;
    let slice = buf.get(*pos..end)?;
    *pos = end;
    Some(slice)
}

fn skip_pb_field(buf: &[u8], wire_type: u64, pos: &mut usize) -> bool {
    match wire_type {
        0 => read_pb_varint(buf, pos).is_some(),
        1 => {
            if let Some(end) = pos.checked_add(8)
                && end <= buf.len()
            {
                *pos = end;
                true
            } else {
                false
            }
        }
        2 => read_pb_len_bytes(buf, pos).is_some(),
        5 => {
            if let Some(end) = pos.checked_add(4)
                && end <= buf.len()
            {
                *pos = end;
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

fn parse_summary_submsg_title(sub: &[u8]) -> Option<String> {
    let mut pos = 0usize;
    while pos < sub.len() {
        let tag = read_pb_varint(sub, &mut pos)?;
        let (field, wire) = (tag >> 3, tag & 7);
        if field == 1 && wire == 2 {
            let raw = read_pb_len_bytes(sub, &mut pos)?;
            let s = std::str::from_utf8(raw).ok()?;
            return normalize_single_line_title(s);
        } else if !skip_pb_field(sub, wire, &mut pos) {
            break;
        }
    }
    None
}

fn parse_agyhub_summaries_pb(buf: &[u8]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut pos = 0usize;
    while pos < buf.len() {
        let Some(tag) = read_pb_varint(buf, &mut pos) else {
            break;
        };
        let (field, wire) = (tag >> 3, tag & 7);
        if field == 1 && wire == 2 {
            let Some(entry_buf) = read_pb_len_bytes(buf, &mut pos) else {
                break;
            };
            let mut epos = 0usize;
            let mut key_cid: Option<String> = None;
            let mut val_title: Option<String> = None;
            while epos < entry_buf.len() {
                let Some(etag) = read_pb_varint(entry_buf, &mut epos) else {
                    break;
                };
                let (efield, ewire) = (etag >> 3, etag & 7);
                if efield == 1 && ewire == 2 {
                    let Some(kb) = read_pb_len_bytes(entry_buf, &mut epos) else {
                        break;
                    };
                    if let Ok(ks) = std::str::from_utf8(kb) {
                        let trimmed = ks.trim();
                        if !trimmed.is_empty() {
                            key_cid = Some(trimmed.to_string());
                        }
                    }
                } else if efield == 2 && ewire == 2 {
                    let Some(vb) = read_pb_len_bytes(entry_buf, &mut epos) else {
                        break;
                    };
                    val_title = parse_summary_submsg_title(vb);
                } else if !skip_pb_field(entry_buf, ewire, &mut epos) {
                    break;
                }
            }
            if let (Some(cid), Some(title)) = (key_cid, val_title) {
                out.insert(cid, title);
            }
        } else if !skip_pb_field(buf, wire, &mut pos) {
            break;
        }
    }
    out
}
