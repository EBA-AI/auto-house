use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use anyhow::bail;
use ignore::WalkBuilder;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::cache::{CachedFinalFile, FinalFileSlice, MemoryCache, load_config};
use crate::history::{StateLockGuard, acquire_state_lock, atomic_write_bytes, persistent_data_dir};
use crate::lang::{
    clean_win_verbatim_path, detect_managed_project_root, normalize_path_preserving_tail,
};
use crate::model::{FinalStepReport, GlobalStepReport};

/// Maximum lines emitted per `-f` / `--final` step ( `780` code lines + header <= `785` lines, fitting in 1 800-line host read window ).
pub const FINAL_CHUNK_LINES: usize = 780;

/// Maximum UTF-8 bytes emitted per `-f` / `--final` step ( fits cleanly below 46,080-byte inline tool output caps ).
pub const FINAL_MAX_CHUNK_BYTES: usize = 40_000;

/// Single-line payload threshold ( 20,000 bytes with < 3% ASCII whitespace ) at which embedded minified vendor bundles
/// or encoded data URIs are summarized to prefix + suffix in `-f` output ( while raw un-elided SHA-256 remains enforced ).
const MINIFIED_SINGLE_LINE_ELIDE_BYTES: usize = 20_000;

/// Upper bound ( 2 MiB ) for individual readable text files included in `-f` sequential project audits.
const MAX_AUDITABLE_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Maximum size ( 16 KiB ) for `.svg` vector files included in `-f` audits so large exported vector paths do not waste tokens.
const MAX_AUDITABLE_SVG_BYTES: u64 = 16 * 1024;

pub const HIGH_TOKEN_WARNING_TEXT: &str = "Sequential full-project audit streams every project file from start to finish and consumes substantial context tokens ( in Antigravity or agent hosts, run inside 1 dedicated isolated Subagent ).";

pub const GLOBAL_SWEEP_WARNING_TEXT: &str = "Goal-focused full-project sweep streams every project file from start to finish and consumes substantial context tokens ( run inside 1 dedicated isolated Subagent; never locks or unlocks `-n` or `-b` ).";

const IGNORED_AUDIT_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "__pycache__",
    ".venv",
    "venv",
    "env",
    ".env",
    "virtualenv",
    "site-packages",
    "node_modules",
    ".tox",
    ".nox",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    ".hypothesis",
    ".eggs",
    "build",
    "dist",
    "dist-wheels",
    "target",
    "htmlcov",
    ".idea",
    ".vscode",
    ".cache",
    ".next",
    ".nuxt",
    ".turbo",
    ".parcel-cache",
    "coverage",
    "out",
    ".gradle",
];

const IGNORED_LOCKFILES: &[&str] = &[
    "Cargo.lock",
    "uv.lock",
    "poetry.lock",
    "Pipfile.lock",
    "pdm.lock",
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lock",
    "bun.lockb",
    "composer.lock",
    "Gemfile.lock",
];

const BINARY_EXTENSIONS: &[&str] = &[
    "pyc",
    "pyo",
    "pyd",
    "so",
    "dylib",
    "dll",
    "exe",
    "bin",
    "o",
    "a",
    "lib",
    "obj",
    "rlib",
    "rmeta",
    "whl",
    "tar",
    "gz",
    "tgz",
    "bz2",
    "xz",
    "zst",
    "zip",
    "7z",
    "rar",
    "png",
    "jpg",
    "jpeg",
    "gif",
    "webp",
    "ico",
    "bmp",
    "tiff",
    "pdf",
    "woff",
    "woff2",
    "ttf",
    "otf",
    "eot",
    "mp3",
    "mp4",
    "wav",
    "ogg",
    "webm",
    "mov",
    "avi",
    "sqlite",
    "sqlite3",
    "db",
    "db-shm",
    "db-wal",
    "parquet",
    "arrow",
    "onnx",
    "pt",
    "pth",
    "safetensors",
    "gguf",
    "class",
    "jar",
    "wasm",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinalAuditStatus {
    InProgress,
    CompletedClean,
    InvalidatedByEdit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinalPassMode {
    /// Fixed built-in clean-room full-project audit template ( Stage 1 initial pass, Stage 3 final sign-off, or CLI `ah -f` ).
    #[default]
    CleanRoom,
    /// Post-modification free-form pass where Main AI's custom `invoke_subagent` `Prompt` was preserved untouched ( Stage 2 ).
    /// Reaching `is_last_file: true` in `CustomReview` mode with zero subsequent edits requires 1 final `CleanRoom` pass!
    CustomReview,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubagentPassDecision {
    /// Pass #1 ( initial `-f` launch ): `PreToolUse` ALWAYS overwrites `Prompt` with the built-in clean-room template
    /// and informs Main AI why it was overwritten and that Pass #2+ will no longer overwrite custom prompts.
    InitialOverwriteCleanRoom {
        project_root: String,
        next_cycle: u32,
    },
    /// Pass #2+ when Main AI passed `@ah_final` / `@ah_final:<project_path>` ( promptless Clean-Room pass ):
    /// `PreToolUse` expands `@ah_final` into the built-in zero-bias template; completing with 0 edits unlocks `-n` / `-b`.
    ExpandPromptlessCleanRoom {
        project_root: String,
        next_cycle: u32,
        is_final_signoff: bool,
    },
    /// Pass #2+ when Main AI provided a custom `Prompt` ( never overwritten on any pass >= 2 ):
    /// completing with 0 edits requires 1 final promptless `@ah_final:<project_path>` pass before `-n` / `-b` unlocks.
    PreserveCustomPrompt {
        project_root: String,
        next_cycle: u32,
        changed_summary: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinalAuditFileMeta {
    pub rel_path: String,
    pub sha256_hex: String,
    pub total_lines: usize,
    pub total_parts: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FinalAuditSession {
    pub project_root: String,
    pub cycle_number: u32,
    pub status: FinalAuditStatus,
    #[serde(default)]
    pub pass_mode: FinalPassMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_spawn_mode: Option<FinalPassMode>,
    pub next_file_idx: usize,
    pub next_part_idx: usize,
    pub files: Vec<FinalAuditFileMeta>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invalidated_by: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub owner_conv_ids: BTreeSet<String>,
    pub started_unix_ms: u64,
    pub updated_unix_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct FinalAuditStore {
    #[serde(default)]
    sessions: BTreeMap<String, FinalAuditSession>,
}

#[derive(Debug, Clone)]
struct LoadedAuditableFile {
    meta: FinalAuditFileMeta,
    slices: Arc<CachedFinalFile>,
}

fn final_audits_file_path() -> PathBuf {
    persistent_data_dir().join("final_audits.json")
}

static FINAL_AUDIT_STATE_LOCK: Mutex<()> = Mutex::new(());

fn lock_final_audit_state() -> StateLockGuard {
    acquire_state_lock(
        &FINAL_AUDIT_STATE_LOCK,
        persistent_data_dir().join(".final_audit.lock"),
    )
}

/// Resolves `target_path` to its canonical project root directory:
/// - If inside a managed language project ( e.g. containing `pyproject.toml`, `requirements.txt`, etc. ), returns that managed root.
/// - Otherwise returns the canonical directory ( or parent directory when `target_path` is a file ).
pub fn resolve_final_project_root(target_path: &Path) -> Result<PathBuf> {
    if !target_path.exists() {
        bail!(
            "Target path `{}` does not exist for `-f` / `--final` audit",
            target_path.display()
        );
    }
    if let Some(managed) = detect_managed_project_root(target_path) {
        return Ok(PathBuf::from(managed));
    }
    let canon = fs::canonicalize(target_path).unwrap_or_else(|_| target_path.to_path_buf());
    let dir = if canon.is_file() {
        canon.parent().unwrap_or(Path::new(".")).to_path_buf()
    } else {
        canon
    };
    Ok(PathBuf::from(clean_win_verbatim_path(&dir)))
}

/// Advances the sequential full-project `-f` / `--final` audit cursor using a temporary local cache.
pub fn step_final_audit(target_path: &Path, reset: bool) -> Result<FinalStepReport> {
    let cfg = load_config();
    let local_cache = Mutex::new(MemoryCache::new(cfg.max_memory_mb));
    step_final_audit_with_cache(target_path, reset, &local_cache)
}

/// Advances the sequential full-project `-f` / `--final` audit cursor by one file ( or one `780`-line / `40 KB` slice )
/// backed by the shared SHA-256 LRU `MemoryCache`, locking `-n` and `-b` until `is_last_file == true`.
pub fn step_final_audit_with_cache(
    target_path: &Path,
    reset: bool,
    cache: &Mutex<MemoryCache>,
) -> Result<FinalStepReport> {
    let t0 = Instant::now();
    let project_root = resolve_final_project_root(target_path)?;
    let root_key = clean_win_verbatim_path(&project_root);
    let (live_files, cache_hits, cache_misses) =
        discover_auditable_project_files(&project_root, Some(cache))?;
    let scan_duration_ms = t0.elapsed().as_millis() as u64;
    if live_files.is_empty() {
        bail!(
            "No readable text or source files found under `{root_key}` for `-f` / `--final` sequential audit"
        );
    }

    let live_meta: Vec<FinalAuditFileMeta> = live_files.iter().map(|f| f.meta.clone()).collect();
    let _guard = lock_final_audit_state();
    let mut store = load_store();
    let now_ms = unix_now_ms();

    let (cycle_number, file_idx, part_idx, restarted_reason, started_ms, active_pass_mode) =
        match store.sessions.get(&root_key) {
            None => (1u32, 0usize, 0usize, None, now_ms, FinalPassMode::CleanRoom),
            Some(prev) => {
                if reset {
                    let mode = prev.pending_spawn_mode.unwrap_or(FinalPassMode::CleanRoom);
                    (
                        prev.cycle_number.saturating_add(1),
                        0,
                        0,
                        Some(
                            "explicit `--final-reset` requested; restarting from File 1"
                                .to_string(),
                        ),
                        now_ms,
                        mode,
                    )
                } else {
                    match prev.status {
                        FinalAuditStatus::InvalidatedByEdit => {
                            let diff_paths = merge_diff_paths(
                                &prev.invalidated_by,
                                &diff_snapshot_paths(&prev.files, &live_meta),
                            );
                            let reason = format!(
                                "project files changed since prior `-f` pass ( {} ); restarting full sequential audit from File 1",
                                summarize_paths(&diff_paths)
                            );
                            let mode = prev.pending_spawn_mode.unwrap_or(FinalPassMode::CleanRoom);
                            (
                                prev.cycle_number.saturating_add(1),
                                0,
                                0,
                                Some(reason),
                                now_ms,
                                mode,
                            )
                        }
                        FinalAuditStatus::CompletedClean => {
                            let diff_paths = diff_snapshot_paths(&prev.files, &live_meta);
                            if diff_paths.is_empty() {
                                if let Some(spawn_mode) = prev.pending_spawn_mode {
                                    let reason = if prev.pass_mode == FinalPassMode::CustomReview
                                        && spawn_mode == FinalPassMode::CleanRoom
                                    {
                                        "starting final Clean-Room confirmation pass from File 1 after clean targeted review"
                                            .to_string()
                                    } else {
                                        "starting fresh `-f` pass from File 1".to_string()
                                    };
                                    (
                                        prev.cycle_number.saturating_add(1),
                                        0,
                                        0,
                                        Some(reason),
                                        now_ms,
                                        spawn_mode,
                                    )
                                } else {
                                    // Idempotent completion: do NOT re-lock into Pass #(N+1) on accidental parallel overshoot!
                                    let last_idx = live_files.len() - 1;
                                    let last_file = &live_files[last_idx];
                                    let last_part_idx =
                                        last_file.slices.slices.len().saturating_sub(1);
                                    let last_slice = &last_file.slices.slices[last_part_idx];
                                    let total_steps: usize =
                                        live_meta.iter().map(|m| m.total_parts).sum();
                                    let gate_st = if prev.pass_mode == FinalPassMode::CustomReview {
                                        "awaiting_clean_room_signoff"
                                    } else {
                                        "unlocked_clean"
                                    };
                                    return Ok(FinalStepReport {
                                        project_root: root_key,
                                        cycle_number: prev.cycle_number,
                                        file_path: last_file.meta.rel_path.clone(),
                                        file_index: live_files.len(),
                                        total_files: live_files.len(),
                                        part_index: last_file.meta.total_parts,
                                        total_parts: last_file.meta.total_parts,
                                        start_line: last_slice.start_line,
                                        end_line: last_slice.end_line,
                                        file_total_lines: last_file.meta.total_lines,
                                        is_file_complete: true,
                                        is_last_file: true,
                                        completed_steps: total_steps,
                                        total_steps,
                                        remaining_files: 0,
                                        remaining_steps: 0,
                                        restarted_reason: Some(
                                            "current `-f` pass already reached `is_last_file: true` with zero subsequent edits ( pass `--final-reset` or `reset: true` to start a new pass from File 1 )".to_string(),
                                        ),
                                        gate_status: gate_st.to_string(),
                                        cache_hits,
                                        cache_misses,
                                        scan_duration_ms,
                                        high_token_warning: HIGH_TOKEN_WARNING_TEXT.to_string(),
                                        content: last_slice.content.clone(),
                                    });
                                }
                            } else {
                                let reason = format!(
                                    "project files changed after prior `-f` pass completed ( {} ); restarting full sequential audit from File 1",
                                    summarize_paths(&diff_paths)
                                );
                                let mode =
                                    prev.pending_spawn_mode.unwrap_or(FinalPassMode::CleanRoom);
                                (
                                    prev.cycle_number.saturating_add(1),
                                    0,
                                    0,
                                    Some(reason),
                                    now_ms,
                                    mode,
                                )
                            }
                        }
                        FinalAuditStatus::InProgress => {
                            let diff_paths = diff_snapshot_paths(&prev.files, &live_meta);
                            if !diff_paths.is_empty() {
                                let reason = format!(
                                    "project files changed mid-audit ( {} ); restarting full sequential audit from File 1",
                                    summarize_paths(&diff_paths)
                                );
                                let mode = prev.pending_spawn_mode.unwrap_or(prev.pass_mode);
                                (
                                    prev.cycle_number.saturating_add(1),
                                    0,
                                    0,
                                    Some(reason),
                                    now_ms,
                                    mode,
                                )
                            } else if let Some(spawn_mode) = prev.pending_spawn_mode {
                                (
                                    prev.cycle_number.saturating_add(1),
                                    0,
                                    0,
                                    Some(
                                        "starting newly spawned `-f` pass from File 1".to_string(),
                                    ),
                                    now_ms,
                                    spawn_mode,
                                )
                            } else if prev.next_file_idx >= live_files.len() {
                                let mode = prev.pending_spawn_mode.unwrap_or(prev.pass_mode);
                                (
                                    prev.cycle_number.saturating_add(1),
                                    0,
                                    0,
                                    Some(
                                        "cursor exceeded file count; restarting from File 1"
                                            .to_string(),
                                    ),
                                    now_ms,
                                    mode,
                                )
                            } else {
                                let clamped_part = prev.next_part_idx.min(
                                    live_files[prev.next_file_idx]
                                        .meta
                                        .total_parts
                                        .saturating_sub(1),
                                );
                                (
                                    prev.cycle_number,
                                    prev.next_file_idx,
                                    clamped_part,
                                    None,
                                    prev.started_unix_ms,
                                    prev.pass_mode,
                                )
                            }
                        }
                    }
                }
            }
        };

    let total_files = live_files.len();
    let cur = &live_files[file_idx];
    let file_total_lines = cur.meta.total_lines;
    let total_parts = cur.meta.total_parts;
    let cur_slice = &cur.slices.slices[part_idx.min(cur.slices.slices.len().saturating_sub(1))];
    let start_line = cur_slice.start_line;
    let end_line = cur_slice.end_line;
    let content = cur_slice.content.clone();

    let is_file_complete = (part_idx + 1) >= total_parts;
    let is_last_file = (file_idx + 1 == total_files) && is_file_complete;

    let total_steps: usize = live_meta.iter().map(|m| m.total_parts).sum();
    let completed_steps: usize = live_meta[..file_idx]
        .iter()
        .map(|m| m.total_parts)
        .sum::<usize>()
        + (part_idx + 1);
    let remaining_steps = total_steps.saturating_sub(completed_steps);
    let remaining_files = total_files.saturating_sub(file_idx + usize::from(is_file_complete));

    let (next_status, next_f_idx, next_p_idx, gate_status) = if is_last_file {
        let gs = if active_pass_mode == FinalPassMode::CustomReview {
            "awaiting_clean_room_signoff"
        } else {
            "unlocked_clean"
        };
        (
            FinalAuditStatus::CompletedClean,
            total_files,
            0,
            gs.to_string(),
        )
    } else if is_file_complete {
        (
            FinalAuditStatus::InProgress,
            file_idx + 1,
            0,
            "locked_in_progress".to_string(),
        )
    } else {
        (
            FinalAuditStatus::InProgress,
            file_idx,
            part_idx + 1,
            "locked_in_progress".to_string(),
        )
    };

    let prev_owners = store
        .sessions
        .get(&root_key)
        .map(|s| s.owner_conv_ids.clone())
        .unwrap_or_default();
    store.sessions.insert(
        root_key.clone(),
        FinalAuditSession {
            project_root: root_key.clone(),
            cycle_number,
            status: next_status,
            pass_mode: active_pass_mode,
            pending_spawn_mode: None,
            next_file_idx: next_f_idx,
            next_part_idx: next_p_idx,
            files: live_meta,
            invalidated_by: Vec::new(),
            owner_conv_ids: prev_owners,
            started_unix_ms: started_ms,
            updated_unix_ms: now_ms,
        },
    );
    save_store(&store)?;

    Ok(FinalStepReport {
        project_root: root_key,
        cycle_number,
        file_path: cur.meta.rel_path.clone(),
        file_index: file_idx + 1,
        total_files,
        part_index: part_idx + 1,
        total_parts,
        start_line,
        end_line,
        file_total_lines,
        is_file_complete,
        is_last_file,
        completed_steps,
        total_steps,
        remaining_files,
        remaining_steps,
        restarted_reason,
        gate_status,
        cache_hits,
        cache_misses,
        scan_duration_ms,
        high_token_warning: HIGH_TOKEN_WARNING_TEXT.to_string(),
        content,
    })
}

/// Registers one or more owning conversation IDs ( e.g. the audit Subagent and its Parent Main Conversation )
/// on any active `-f` session matching `project_root`.
pub fn register_final_audit_session_owners(project_root: &Path, conv_ids: &[&str]) {
    let _guard = lock_final_audit_state();
    let mut store = load_store();
    if store.sessions.is_empty() {
        return;
    }
    let target_norm = normalize_path_preserving_tail(project_root);
    let tp = Path::new(&target_norm);
    let mut dirty = false;
    for (sr, sess) in &mut store.sessions {
        let sp = Path::new(sr.as_str());
        if tp == sp {
            for cid in conv_ids {
                let trimmed = cid.trim();
                if !trimmed.is_empty()
                    && trimmed != "default"
                    && sess.owner_conv_ids.insert(trimmed.to_string())
                {
                    dirty = true;
                }
            }
        }
    }
    if dirty {
        let _ = save_store(&store);
    }
}

/// Immediately invalidates any active or completed `-f` session enclosing `display_path`
/// whenever a tracked file mutation is staged ( via `ah -c` or host `edit_file` / `write_file` ).
pub fn notify_project_mutation(project_root: &Path, display_path: &str) {
    let _guard = lock_final_audit_state();
    let mut store = load_store();
    if store.sessions.is_empty() {
        return;
    }

    let mut_root_norm = normalize_path_preserving_tail(project_root);
    let mut_root_p = Path::new(&mut_root_norm);
    let disp_clean = display_path.replace('\\', "/");
    let abs_mut_file = if Path::new(display_path).is_absolute() {
        PathBuf::from(normalize_path_preserving_tail(Path::new(display_path)))
    } else {
        PathBuf::from(normalize_path_preserving_tail(
            &mut_root_p.join(&disp_clean),
        ))
    };

    let now_ms = unix_now_ms();
    let mut dirty = false;

    for (sess_root, sess) in &mut store.sessions {
        let sr = Path::new(sess_root);
        if abs_mut_file.starts_with(sr) && abs_mut_file != sr {
            let rel_disp = abs_mut_file
                .strip_prefix(sr)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| disp_clean.clone());
            sess.status = FinalAuditStatus::InvalidatedByEdit;
            sess.pending_spawn_mode = None;
            sess.next_file_idx = 0;
            sess.next_part_idx = 0;
            sess.updated_unix_ms = now_ms;
            if !rel_disp.is_empty()
                && !sess.invalidated_by.contains(&rel_disp)
                && sess.invalidated_by.len() < 12
            {
                sess.invalidated_by.push(rel_disp);
            }
            dirty = true;
        }
    }

    if dirty {
        let _ = save_store(&store);
    }
}

/// File-scoped post-native-edit `-f` invalidator:
/// - Matches ONLY sessions where `target_file` physically resides inside `sess_root` ( never ancestor edits like `../NOTES.md` ).
/// - Verifies via live SHA-256 hashes that `target_file` is an auditable non-ignored file whose bytes actually diverged
///   from `sess.files` ( preventing ignored files like `target/foo.txt` or byte-identical saves from falsely invalidating `-f` ).
pub fn invalidate_final_audit_sessions_for_file(target_file: &Path) -> Vec<String> {
    let _guard = lock_final_audit_state();
    let mut store = load_store();
    if store.sessions.is_empty() {
        return Vec::new();
    }

    let abs_norm = normalize_path_preserving_tail(target_file);
    let abs_p = Path::new(&abs_norm);
    let now_ms = unix_now_ms();
    let mut dirty = false;
    let mut invalidated_roots = Vec::new();

    for (sess_root, sess) in &mut store.sessions {
        let sr = Path::new(sess_root.as_str());
        if !abs_p.starts_with(sr) || abs_p == sr || !sr.is_dir() {
            continue;
        }
        let Ok(rel) = abs_p.strip_prefix(sr) else {
            continue;
        };
        let rel_disp = rel.to_string_lossy().replace('\\', "/");
        if rel_disp.is_empty() {
            continue;
        }

        let Ok(live_meta) = discover_auditable_hashes_only(sr) else {
            continue;
        };
        let diff_paths = diff_snapshot_paths(&sess.files, &live_meta);
        let this_file_changed = diff_paths
            .iter()
            .any(|d| d.split(" [").next() == Some(rel_disp.as_str()));
        if !this_file_changed {
            continue;
        }

        let merged = merge_diff_paths(&sess.invalidated_by, &diff_paths);
        sess.status = FinalAuditStatus::InvalidatedByEdit;
        sess.pending_spawn_mode = None;
        sess.next_file_idx = 0;
        sess.next_part_idx = 0;
        sess.invalidated_by = merged.into_iter().take(12).collect();
        sess.updated_unix_ms = now_ms;
        dirty = true;
        invalidated_roots.push(sess_root.clone());
    }

    if dirty {
        let _ = save_store(&store);
    }
    invalidated_roots
}

/// Returns `true` if `project_root` ( or an enclosing/nested session root ) currently has an unsealed `-f` session.
pub fn has_active_final_audit_session(project_root: &Path) -> bool {
    let store = load_store();
    if store.sessions.is_empty() {
        return false;
    }
    let target_norm = normalize_path_preserving_tail(project_root);
    let tp = Path::new(&target_norm);
    store.sessions.keys().any(|sr| {
        let sp = Path::new(sr);
        tp.starts_with(sp) || sp.starts_with(tp)
    })
}

/// Returns `true` if `project_root` currently has an `InProgress` `-f` session that has not reached `is_last_file: true`.
pub fn is_final_audit_in_progress(project_root: &Path) -> bool {
    let store = load_store();
    if store.sessions.is_empty() {
        return false;
    }
    let target_norm = normalize_path_preserving_tail(project_root);
    let tp = Path::new(&target_norm);
    store.sessions.iter().any(|(sr, sess)| {
        let sp = Path::new(sr);
        (tp.starts_with(sp) || sp.starts_with(tp)) && sess.status == FinalAuditStatus::InProgress
    })
}

/// Returns all active ( unsealed ) `-f` session root strings that cover `probe_path` ( or lie inside `probe_path` ).
pub fn matching_active_final_audit_roots(probe_path: &Path) -> Vec<String> {
    let store = load_store();
    if store.sessions.is_empty() {
        return Vec::new();
    }
    let target_norm = normalize_path_preserving_tail(probe_path);
    let tp = Path::new(&target_norm);
    store
        .sessions
        .keys()
        .filter(|sr| {
            let sp = Path::new(sr.as_str());
            tp.starts_with(sp) || sp.starts_with(tp)
        })
        .cloned()
        .collect()
}

/// SHA-256 disk-diff fallback detector invoked after shell / Bash commands ( `run_command` ):
/// - Always flips any disk-diverged `-f` session to `InvalidatedByEdit` so its owning conversation and `-n` / `-b`
///   immediately see the modification.
/// - Only returns `affected_roots` belonging to `conv_id` ( via `owned_roots` or `sess.owner_conv_ids`, or unowned CLI
///   sessions that newly diverged during this command ), never hijacking a session owned by another conversation.
pub fn check_and_invalidate_changed_sessions_for_roots(
    conv_id: &str,
    owned_roots: &[String],
) -> Vec<String> {
    let _guard = lock_final_audit_state();
    let mut store = load_store();
    if store.sessions.is_empty() {
        return Vec::new();
    }

    let cid = conv_id.trim();
    let now_ms = unix_now_ms();
    let mut dirty = false;
    let mut affected_roots = Vec::new();

    for (key, sess) in &mut store.sessions {
        let sr_path = Path::new(key.as_str());
        if !sr_path.is_dir() {
            continue;
        }
        let is_owned = (!cid.is_empty() && sess.owner_conv_ids.contains(cid))
            || owned_roots.iter().any(|r| {
                let rp = Path::new(r.as_str());
                sr_path.starts_with(rp) || rp.starts_with(sr_path)
            });
        let owned_by_other = !sess.owner_conv_ids.is_empty() && !is_owned;
        let was_already_invalidated = sess.status == FinalAuditStatus::InvalidatedByEdit;

        if !is_owned && (owned_by_other || was_already_invalidated) {
            // Still invalidate on disk if `CompletedClean` / `InProgress` diverged so its true owner sees it,
            // without returning `key` to `conv_id`!
            if !was_already_invalidated
                && let Ok(live_meta) = discover_auditable_hashes_only(sr_path)
            {
                let diff_paths = diff_snapshot_paths(&sess.files, &live_meta);
                if !diff_paths.is_empty() {
                    let merged = merge_diff_paths(&sess.invalidated_by, &diff_paths);
                    sess.status = FinalAuditStatus::InvalidatedByEdit;
                    sess.pending_spawn_mode = None;
                    sess.next_file_idx = 0;
                    sess.next_part_idx = 0;
                    sess.invalidated_by = merged.into_iter().take(12).collect();
                    sess.updated_unix_ms = now_ms;
                    dirty = true;
                }
            }
            continue;
        }

        let Ok(live_meta) = discover_auditable_hashes_only(sr_path) else {
            continue;
        };
        let diff_paths = diff_snapshot_paths(&sess.files, &live_meta);
        if !diff_paths.is_empty() {
            let merged = merge_diff_paths(&sess.invalidated_by, &diff_paths);
            let next_inv: Vec<String> = merged.into_iter().take(12).collect();
            if sess.status != FinalAuditStatus::InvalidatedByEdit || sess.invalidated_by != next_inv
            {
                sess.status = FinalAuditStatus::InvalidatedByEdit;
                sess.pending_spawn_mode = None;
                sess.next_file_idx = 0;
                sess.next_part_idx = 0;
                sess.invalidated_by = next_inv;
                sess.updated_unix_ms = now_ms;
                dirty = true;
            }
            if is_owned || (sess.owner_conv_ids.is_empty() && !was_already_invalidated) {
                affected_roots.push(key.clone());
            }
        }
    }

    if dirty {
        let _ = save_store(&store);
    }
    affected_roots
}

/// Inspects and prepares the `-f` / `ah_final` Subagent Prompt policy right before Antigravity's
/// Main Conversation launches an `-f` Subagent:
/// - **Pass #1 ( Initial Clean-Room )**: no prior session -> **ALWAYS OVERWRITE** `Prompt` with the zero-bias template
///   and explain why, informing Main AI that Pass #2+ will never overwrite custom prompts.
/// - **Pass #2+ with Custom `Prompt` ( `!is_bare_sentinel` )**: **NEVER OVERWRITE** Main AI's custom `Prompt` on any
///   subsequent pass; arm `pending_spawn_mode = Some(CustomReview)` so 1 final promptless `@ah_final:<path>` pass is
///   required at the end to unlock `-n` and `-b`.
/// - **Pass #2+ Promptless ( `is_bare_sentinel`, i.e. `@ah_final` / `@ah_final:<path>` )**: expand `@ah_final` into the
///   built-in zero-bias Clean-Room template (`pending_spawn_mode = Some(CleanRoom)`), unlocking `-n` and `-b` directly
///   once `is_last_file: true` is reached with 0 edits.
pub fn prepare_subagent_final_pass(
    target_path: &Path,
    conv_id: &str,
    is_bare_sentinel: bool,
) -> Result<SubagentPassDecision> {
    let project_root = resolve_final_project_root(target_path)?;
    let root_key = clean_win_verbatim_path(&project_root);
    let _guard = lock_final_audit_state();
    let mut store = load_store();
    let now_ms = unix_now_ms();
    let cid = conv_id.trim();

    let Some(sess) = store.sessions.get_mut(&root_key) else {
        return Ok(SubagentPassDecision::InitialOverwriteCleanRoom {
            project_root: root_key,
            next_cycle: 1,
        });
    };

    if !cid.is_empty() && cid != "default" {
        sess.owner_conv_ids.insert(cid.to_string());
    }

    // Catch any unrecorded Bash / external / native disk modification before deciding pass metadata!
    if sess.status == FinalAuditStatus::CompletedClean
        && project_root.is_dir()
        && let Ok(live_meta) = discover_auditable_hashes_only(&project_root)
    {
        let diff_paths = diff_snapshot_paths(&sess.files, &live_meta);
        if !diff_paths.is_empty() {
            sess.status = FinalAuditStatus::InvalidatedByEdit;
            sess.pending_spawn_mode = None;
            sess.next_file_idx = 0;
            sess.next_part_idx = 0;
            sess.invalidated_by = diff_paths.into_iter().take(12).collect();
            sess.updated_unix_ms = now_ms;
        }
    }

    let next_cycle = sess.cycle_number.saturating_add(1);
    let decision = if is_bare_sentinel {
        let is_final_signoff = sess.pass_mode == FinalPassMode::CustomReview;
        sess.pending_spawn_mode = Some(FinalPassMode::CleanRoom);
        sess.updated_unix_ms = now_ms;
        SubagentPassDecision::ExpandPromptlessCleanRoom {
            project_root: root_key,
            next_cycle,
            is_final_signoff,
        }
    } else {
        let live_diff = project_root
            .is_dir()
            .then(|| discover_auditable_hashes_only(&project_root).ok())
            .flatten()
            .map(|live| diff_snapshot_paths(&sess.files, &live))
            .unwrap_or_default();
        let merged = if sess.status == FinalAuditStatus::InvalidatedByEdit {
            merge_diff_paths(&sess.invalidated_by, &live_diff)
        } else {
            live_diff
        };
        let changed_summary = (!merged.is_empty()).then(|| summarize_paths(&merged));
        sess.pending_spawn_mode = Some(FinalPassMode::CustomReview);
        sess.updated_unix_ms = now_ms;
        SubagentPassDecision::PreserveCustomPrompt {
            project_root: root_key,
            next_cycle,
            changed_summary,
        }
    };

    let _ = save_store(&store);
    Ok(decision)
}

/// Lists all project roots that currently hold an active ( unsealed ) `-f` session.
pub fn active_final_audit_roots() -> Vec<PathBuf> {
    load_store()
        .sessions
        .into_keys()
        .map(PathBuf::from)
        .collect()
}

/// Enforces the `-f` / `--final` gate before `-n` ( Round End / `@ah_round` ) or `-b` / `-y` ( Build / Release ):
/// - If no `-f` session is active for `project_root`, returns `Ok(())` immediately ( `-f` is optional ).
/// - If `-f` is `InProgress`, blocks `-n` / `-b` until `is_last_file: true` is reached.
/// - If `-f` was `InvalidatedByEdit`, or if live filesystem SHA-256 hashes diverged after `CompletedClean`
///   ( catching any `.py`, config, Markdown, or shell edit ), marks the session `InvalidatedByEdit` and blocks `-n` / `-b`.
pub fn verify_final_audit_gate(project_root: &Path) -> Result<()> {
    let _guard = lock_final_audit_state();
    let mut store = load_store();
    if store.sessions.is_empty() {
        return Ok(());
    }

    let target_norm = normalize_path_preserving_tail(project_root);
    let tp = Path::new(&target_norm);
    let matching_keys: Vec<String> = store
        .sessions
        .keys()
        .filter(|sr| {
            let sp = Path::new(sr.as_str());
            tp.starts_with(sp) || sp.starts_with(tp)
        })
        .cloned()
        .collect();

    if matching_keys.is_empty() {
        return Ok(());
    }

    for key in matching_keys {
        let Some(sess) = store.sessions.get_mut(&key) else {
            continue;
        };
        match sess.status {
            FinalAuditStatus::InProgress => {
                let done_files = sess.next_file_idx;
                let total_files = sess.files.len();
                let next_rel = sess
                    .files
                    .get(sess.next_file_idx)
                    .map(|f| f.rel_path.as_str())
                    .unwrap_or("<end>");
                let part_num = sess.next_part_idx + 1;
                let part_tot = sess
                    .files
                    .get(sess.next_file_idx)
                    .map_or(1, |f| f.total_parts);
                bail!(
                    "AutoHouse `-f` / `--final` sequential audit lock active on `{key}` ( pass #{}: {done_files}/{total_files} files completed; next slice is `{next_rel}` part {part_num}/{part_tot}; `is_last_file: true` has not been reached yet ). `-n` ( Round End ) and `-b` ( Build ) are forbidden until `-f` / `ah_final` finishes reading through the final file ( in Antigravity, delegate `ah_final` to 1 dedicated isolated Subagent ).",
                    sess.cycle_number
                );
            }
            FinalAuditStatus::InvalidatedByEdit => {
                let live_diff = Path::new(&key)
                    .is_dir()
                    .then(|| discover_auditable_hashes_only(Path::new(&key)).ok())
                    .flatten()
                    .map(|live| diff_snapshot_paths(&sess.files, &live))
                    .unwrap_or_default();
                let merged = merge_diff_paths(&sess.invalidated_by, &live_diff);
                let sentinel_json = serde_json::to_string(&format!("@ah_final:{key}"))
                    .unwrap_or_else(|_| format!("\"@ah_final:{key}\""));
                bail!(
                    "AutoHouse `-f` / `--final` audit invalidated on `{key}` because project files were modified after `-f` started or completed ( {} ). `-n` ( Round End ) and `-b` ( Build ) are LOCKED. Run a fresh full sequential `-f` / `ah_final` pass from File 1 through `is_last_file: true` ( in Antigravity, spawn 1 dedicated isolated Subagent via `invoke_subagent` with `TypeName: \"self\"` — [Prompt Policy: WILL NOT OVERWRITE] from Pass #2 onward AutoHouse never overwrites custom `Prompt`s; pass custom fix context if needed, noting that 1 final promptless `Prompt: {sentinel_json}` pass will be required afterward to unlock, OR pass `Prompt: {sentinel_json}` directly now to run a promptless Clean-Room pass and unlock in this pass ).",
                    summarize_paths(&merged)
                );
            }
            FinalAuditStatus::CompletedClean => {
                let sr_path = Path::new(&key);
                let sentinel_json = serde_json::to_string(&format!("@ah_final:{key}"))
                    .unwrap_or_else(|_| format!("\"@ah_final:{key}\""));
                if sr_path.is_dir() {
                    let live_meta = discover_auditable_hashes_only(sr_path)?;
                    let diff_paths = diff_snapshot_paths(&sess.files, &live_meta);
                    if !diff_paths.is_empty() {
                        sess.status = FinalAuditStatus::InvalidatedByEdit;
                        sess.pending_spawn_mode = None;
                        sess.next_file_idx = 0;
                        sess.next_part_idx = 0;
                        sess.invalidated_by = diff_paths.iter().take(12).cloned().collect();
                        sess.updated_unix_ms = unix_now_ms();
                        let summary = summarize_paths(&diff_paths);
                        let _ = save_store(&store);
                        bail!(
                            "AutoHouse `-f` / `--final` audit invalidated on `{key}` because project files were modified after `is_last_file: true` and before `-n` / `-b` ( {summary} ). `-n` ( Round End ) and `-b` ( Build ) are LOCKED. Run a fresh full sequential `-f` / `ah_final` pass from File 1 through `is_last_file: true` ( in Antigravity, spawn 1 dedicated isolated Subagent via `invoke_subagent` with `TypeName: \"self\"` — [Prompt Policy: WILL NOT OVERWRITE] from Pass #2 onward AutoHouse never overwrites custom `Prompt`s; pass custom fix context if needed, noting that 1 final promptless `Prompt: {sentinel_json}` pass will be required afterward to unlock, OR pass `Prompt: {sentinel_json}` directly now to run a promptless Clean-Room pass and unlock in this pass )."
                        );
                    }
                }
                if sess.pass_mode == FinalPassMode::CustomReview {
                    bail!(
                        "AutoHouse `-f` / `--final` custom-prompt review pass #{} completed cleanly on `{key}` with zero further edits. Because a custom `Prompt` was provided, 1 final promptless Clean-Room confirmation pass is required before `-n` ( Round End ) or `-b` ( Build ) unlocks ( or you may pass another custom `Prompt` if further targeted checks are needed — custom prompts are never overwritten from Pass #2 onward ). To run the final promptless Clean-Room pass and unlock `-n` / `-b`, spawn 1 dedicated isolated Subagent ( `invoke_subagent` with `TypeName: \"self\"` ) with `Prompt: {sentinel_json}`.",
                        sess.cycle_number
                    );
                }
            }
        }
    }

    Ok(())
}

/// Refreshes the stored SHA-256 snapshot of an already-verified `CompletedClean` session
/// right after AutoHouse's own internal `run_project_quality_gate` normalizes blank-line spacing during `ah -b`,
/// so step-2 `ah -y` or subsequent `ah -n` stays unlocked unless an actual post-build edit occurs.
pub fn refresh_completed_final_audit_snapshot(project_root: &Path) {
    let _guard = lock_final_audit_state();
    let mut store = load_store();
    if store.sessions.is_empty() {
        return;
    }

    let target_norm = normalize_path_preserving_tail(project_root);
    let tp = Path::new(&target_norm);
    let mut dirty = false;
    let now_ms = unix_now_ms();

    for (key, sess) in &mut store.sessions {
        let sp = Path::new(key.as_str());
        if sess.status == FinalAuditStatus::CompletedClean
            && sess.pass_mode == FinalPassMode::CleanRoom
            && (tp.starts_with(sp) || sp.starts_with(tp))
            && sp.is_dir()
            && let Ok(live_meta) = discover_auditable_meta_only(sp)
        {
            sess.next_file_idx = live_meta.len();
            sess.next_part_idx = 0;
            sess.files = live_meta;
            sess.invalidated_by.clear();
            sess.updated_unix_ms = now_ms;
            dirty = true;
        }
    }

    if dirty {
        let _ = save_store(&store);
    }
}

/// Clears any `-f` session covering `project_root` once `-n` seals the round ( or once standalone `-b` / `-y` completes with zero staged edits ).
pub fn clear_final_audit_session(project_root: &Path) {
    let _guard = lock_final_audit_state();
    let mut store = load_store();
    if store.sessions.is_empty() {
        return;
    }
    let target_norm = normalize_path_preserving_tail(project_root);
    let tp = Path::new(&target_norm);
    let before_len = store.sessions.len();
    store.sessions.retain(|sr, _| {
        let sp = Path::new(sr.as_str());
        !(tp.starts_with(sp) || sp.starts_with(tp))
    });
    if store.sessions.len() != before_len {
        let _ = save_store(&store);
    }
}

/// Retires already-`CompletedClean` sessions belonging to `conv_id` ( or unowned CLI sessions )
/// that have zero uncommitted staged round edits and still match disk when `conv_id` begins a brand-new user request turn,
/// without touching `CompletedClean` sessions owned by sibling active conversations.
pub fn clear_completed_clean_sessions_for_conv(
    conv_id: &str,
    prev_conv_final_roots: &BTreeSet<String>,
) {
    let _guard = lock_final_audit_state();
    let mut store = load_store();
    if store.sessions.is_empty() {
        return;
    }
    let cid = conv_id.trim();
    let before_len = store.sessions.len();
    store.sessions.retain(|sr, sess| {
        if sess.status != FinalAuditStatus::CompletedClean
            || sess.pass_mode != FinalPassMode::CleanRoom
        {
            return true;
        }
        let belongs_to_conv = prev_conv_final_roots.contains(sr)
            || (!cid.is_empty() && sess.owner_conv_ids.contains(cid))
            || sess.owner_conv_ids.is_empty();
        if !belongs_to_conv {
            return true;
        }
        let sp = Path::new(sr.as_str());
        if crate::history::pending_staged_count_for_root(sp) > 0 {
            return true;
        }
        if sp.is_dir()
            && let Ok(live_meta) = discover_auditable_hashes_only(sp)
            && !diff_snapshot_paths(&sess.files, &live_meta).is_empty()
        {
            return true;
        }
        false
    });
    if store.sessions.len() != before_len {
        let _ = save_store(&store);
    }
}

/// Clears all `-f` and `ah_global` sessions across workspace roots ( invoked after `ah -u` undo time-travel ).
pub fn clear_all_final_audit_sessions() {
    let _guard = lock_final_audit_state();
    let p = final_audits_file_path();
    if p.exists() {
        let _ = fs::remove_file(p);
    }
    let gp = global_sweeps_file_path();
    if gp.exists() {
        let _ = fs::remove_file(gp);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GlobalSweepSession {
    project_root: String,
    cycle_number: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    goal: Option<String>,
    in_progress: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_fresh_goal: Option<String>,
    next_file_idx: usize,
    next_part_idx: usize,
    files: Vec<FinalAuditFileMeta>,
    started_unix_ms: u64,
    updated_unix_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct GlobalSweepStore {
    #[serde(default)]
    sessions: BTreeMap<String, GlobalSweepSession>,
}

fn global_sweeps_file_path() -> PathBuf {
    persistent_data_dir().join("global_sweeps.json")
}

fn load_global_store() -> GlobalSweepStore {
    fs::read_to_string(global_sweeps_file_path())
        .ok()
        .and_then(|s| serde_json::from_str::<GlobalSweepStore>(&s).ok())
        .unwrap_or_default()
}

fn save_global_store(store: &GlobalSweepStore) -> Result<()> {
    let path = global_sweeps_file_path();
    if store.sessions.is_empty() {
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        return Ok(());
    }
    let bytes = serde_json::to_vec_pretty(store)?;
    atomic_write_bytes(&path, &bytes)
}

/// Arms a fresh `ah_global` goal-focused sweep right before Antigravity's Main Conversation spawns a dedicated Subagent.
/// Never touches `final_audits.json` and never locks or unlocks `-n` or `-b`.
pub fn prepare_subagent_global_sweep(target_path: &Path, goal: &str) -> Result<(String, u32)> {
    let clean_goal = goal.trim();
    if clean_goal.is_empty() {
        bail!(
            "Missing `goal` for `ah_global`: provide a clear target objective so the Subagent sweeps File 1..N focusing strictly on that goal."
        );
    }
    let project_root = resolve_final_project_root(target_path)?;
    let root_key = clean_win_verbatim_path(&project_root);
    let _guard = lock_final_audit_state();
    let mut store = load_global_store();
    let now_ms = unix_now_ms();
    let next_cycle = match store.sessions.get_mut(&root_key) {
        Some(sess) => {
            sess.pending_fresh_goal = Some(clean_goal.to_string());
            sess.updated_unix_ms = now_ms;
            sess.cycle_number.saturating_add(1)
        }
        None => {
            store.sessions.insert(
                root_key.clone(),
                GlobalSweepSession {
                    project_root: root_key.clone(),
                    cycle_number: 0,
                    goal: Some(clean_goal.to_string()),
                    in_progress: false,
                    pending_fresh_goal: Some(clean_goal.to_string()),
                    next_file_idx: 0,
                    next_part_idx: 0,
                    files: Vec::new(),
                    started_unix_ms: now_ms,
                    updated_unix_ms: now_ms,
                },
            );
            1
        }
    };
    save_global_store(&store)?;
    Ok((root_key, next_cycle))
}

/// Returns `true` if `project_root` currently has an in-progress `ah_global` sweep that has not reached `is_last_file: true`.
pub fn is_global_sweep_in_progress(project_root: &Path) -> bool {
    let store = load_global_store();
    if store.sessions.is_empty() {
        return false;
    }
    let target_norm = normalize_path_preserving_tail(project_root);
    let tp = Path::new(&target_norm);
    store.sessions.iter().any(|(sr, sess)| {
        let sp = Path::new(sr.as_str());
        (tp.starts_with(sp) || sp.starts_with(tp)) && sess.in_progress
    })
}

/// Advances the goal-focused `ah_global` cursor by one `780`-line / `40 KB` slice backed by the shared SHA-256 LRU `MemoryCache`.
/// Physically isolated from `ah_final` ( `-f` ): never locks `-n` or `-b`, and never unlocks an active `-f` gate.
pub fn step_global_sweep_with_cache(
    target_path: &Path,
    goal: Option<&str>,
    reset: bool,
    cache: &Mutex<MemoryCache>,
) -> Result<GlobalStepReport> {
    let t0 = Instant::now();
    let project_root = resolve_final_project_root(target_path)?;
    let root_key = clean_win_verbatim_path(&project_root);
    let (live_files, cache_hits, cache_misses) =
        discover_auditable_project_files(&project_root, Some(cache))?;
    let scan_duration_ms = t0.elapsed().as_millis() as u64;
    if live_files.is_empty() {
        bail!("No readable text or source files found under `{root_key}` for `ah_global` sweep");
    }

    let trimmed_goal = goal
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let live_meta: Vec<FinalAuditFileMeta> = live_files.iter().map(|f| f.meta.clone()).collect();
    let _guard = lock_final_audit_state();
    let mut store = load_global_store();
    let now_ms = unix_now_ms();

    let (cycle_number, file_idx, part_idx, restarted_reason, started_ms, active_goal) = match store
        .sessions
        .get(&root_key)
    {
        None => {
            let Some(g) = trimmed_goal else {
                bail!(
                    "Missing `goal` on Step 1 of `ah_global`: pass a clear single objective in `goal` ( e.g. \"List all open-source tools and dependencies referenced across the project\" )."
                );
            };
            (1u32, 0usize, 0usize, None, now_ms, Some(g))
        }
        Some(prev) => {
            let resolved_goal = trimmed_goal
                .clone()
                .or_else(|| prev.pending_fresh_goal.clone())
                .or_else(|| prev.goal.clone());
            if resolved_goal.is_none() {
                bail!(
                    "Missing `goal` for `ah_global`: pass a clear single objective in `goal` so the sweep focuses strictly on that goal."
                );
            }
            if reset {
                (
                    prev.cycle_number
                        .max(1)
                        .saturating_add(usize::from(prev.cycle_number > 0) as u32),
                    0,
                    0,
                    Some(
                        "explicit `reset: true` requested; restarting `ah_global` from File 1"
                            .to_string(),
                    ),
                    now_ms,
                    resolved_goal,
                )
            } else if let Some(fresh_g) = &prev.pending_fresh_goal {
                let eff_g = trimmed_goal.unwrap_or_else(|| fresh_g.clone());
                let next_c = prev.cycle_number.saturating_add(1);
                let reason = (prev.cycle_number > 0)
                    .then(|| "starting newly spawned `ah_global` sweep from File 1".to_string());
                (next_c, 0, 0, reason, now_ms, Some(eff_g))
            } else if prev.in_progress {
                let diff_paths = diff_snapshot_paths(&prev.files, &live_meta);
                if !diff_paths.is_empty() {
                    (
                        prev.cycle_number.saturating_add(1),
                        0,
                        0,
                        Some(format!(
                            "project files changed mid-sweep ( {} ); restarting `ah_global` from File 1",
                            summarize_paths(&diff_paths)
                        )),
                        now_ms,
                        resolved_goal,
                    )
                } else if prev.next_file_idx >= live_files.len() {
                    (
                        prev.cycle_number.saturating_add(1),
                        0,
                        0,
                        Some(
                            "cursor exceeded file count; restarting `ah_global` from File 1"
                                .to_string(),
                        ),
                        now_ms,
                        resolved_goal,
                    )
                } else {
                    let clamped_part = prev.next_part_idx.min(
                        live_files[prev.next_file_idx]
                            .meta
                            .total_parts
                            .saturating_sub(1),
                    );
                    (
                        prev.cycle_number.max(1),
                        prev.next_file_idx,
                        clamped_part,
                        None,
                        prev.started_unix_ms,
                        resolved_goal,
                    )
                }
            } else if trimmed_goal.is_some() && trimmed_goal != prev.goal {
                (
                    prev.cycle_number.saturating_add(1),
                    0,
                    0,
                    Some(
                        "new `goal` provided; starting fresh `ah_global` sweep from File 1"
                            .to_string(),
                    ),
                    now_ms,
                    trimmed_goal,
                )
            } else {
                // Idempotent completion when previous sweep finished and neither `reset: true` nor a new `goal` was passed
                let last_idx = live_files.len() - 1;
                let last_file = &live_files[last_idx];
                let last_part_idx = last_file.slices.slices.len().saturating_sub(1);
                let last_slice = &last_file.slices.slices[last_part_idx];
                let total_steps: usize = live_meta.iter().map(|m| m.total_parts).sum();
                return Ok(GlobalStepReport {
                        project_root: root_key,
                        cycle_number: prev.cycle_number.max(1),
                        goal: resolved_goal,
                        file_path: last_file.meta.rel_path.clone(),
                        file_index: live_files.len(),
                        total_files: live_files.len(),
                        part_index: last_file.meta.total_parts,
                        total_parts: last_file.meta.total_parts,
                        start_line: last_slice.start_line,
                        end_line: last_slice.end_line,
                        file_total_lines: last_file.meta.total_lines,
                        is_file_complete: true,
                        is_last_file: true,
                        completed_steps: total_steps,
                        total_steps,
                        remaining_files: 0,
                        remaining_steps: 0,
                        restarted_reason: Some(
                            "current `ah_global` sweep already reached `is_last_file: true` ( pass `reset: true` or a new `goal` to start a fresh sweep from File 1 )".to_string(),
                        ),
                        sweep_status: "completed".to_string(),
                        cache_hits,
                        cache_misses,
                        scan_duration_ms,
                        high_token_warning: GLOBAL_SWEEP_WARNING_TEXT.to_string(),
                        content: last_slice.content.clone(),
                    });
            }
        }
    };

    let total_files = live_files.len();
    let cur = &live_files[file_idx];
    let file_total_lines = cur.meta.total_lines;
    let total_parts = cur.meta.total_parts;
    let cur_slice = &cur.slices.slices[part_idx.min(cur.slices.slices.len().saturating_sub(1))];
    let start_line = cur_slice.start_line;
    let end_line = cur_slice.end_line;
    let content = cur_slice.content.clone();

    let is_file_complete = (part_idx + 1) >= total_parts;
    let is_last_file = (file_idx + 1 == total_files) && is_file_complete;

    let total_steps: usize = live_meta.iter().map(|m| m.total_parts).sum();
    let completed_steps: usize = live_meta[..file_idx]
        .iter()
        .map(|m| m.total_parts)
        .sum::<usize>()
        + (part_idx + 1);
    let remaining_steps = total_steps.saturating_sub(completed_steps);
    let remaining_files = total_files.saturating_sub(file_idx + usize::from(is_file_complete));

    let (next_in_progress, next_f_idx, next_p_idx, sweep_status) = if is_last_file {
        (false, total_files, 0, "completed".to_string())
    } else if is_file_complete {
        (true, file_idx + 1, 0, "in_progress".to_string())
    } else {
        (true, file_idx, part_idx + 1, "in_progress".to_string())
    };

    store.sessions.insert(
        root_key.clone(),
        GlobalSweepSession {
            project_root: root_key.clone(),
            cycle_number,
            goal: active_goal.clone(),
            in_progress: next_in_progress,
            pending_fresh_goal: None,
            next_file_idx: next_f_idx,
            next_part_idx: next_p_idx,
            files: live_meta,
            started_unix_ms: started_ms,
            updated_unix_ms: now_ms,
        },
    );
    save_global_store(&store)?;

    Ok(GlobalStepReport {
        project_root: root_key,
        cycle_number,
        goal: active_goal,
        file_path: cur.meta.rel_path.clone(),
        file_index: file_idx + 1,
        total_files,
        part_index: part_idx + 1,
        total_parts,
        start_line,
        end_line,
        file_total_lines,
        is_file_complete,
        is_last_file,
        completed_steps,
        total_steps,
        remaining_files,
        remaining_steps,
        restarted_reason,
        sweep_status,
        cache_hits,
        cache_misses,
        scan_duration_ms,
        high_token_warning: GLOBAL_SWEEP_WARNING_TEXT.to_string(),
        content,
    })
}

fn discover_auditable_meta_only(project_root: &Path) -> Result<Vec<FinalAuditFileMeta>> {
    Ok(discover_auditable_project_files(project_root, None)?
        .0
        .into_iter()
        .map(|f| f.meta)
        .collect())
}

/// Fast SHA-256-only scan for `-n` / `-b` gate verification without building line slices.
fn discover_auditable_hashes_only(project_root: &Path) -> Result<Vec<FinalAuditFileMeta>> {
    let candidate_paths = collect_candidate_audit_paths(project_root);
    let mut metas: Vec<FinalAuditFileMeta> = candidate_paths
        .into_par_iter()
        .filter_map(|(abs, rel_path)| {
            let bytes = fs::read(&abs).ok()?;
            if bytes.contains(&0) || std::str::from_utf8(&bytes).is_err() {
                return None;
            }
            let sha256_hex = sha256_hex(&bytes);
            Some(FinalAuditFileMeta {
                rel_path,
                sha256_hex,
                total_lines: 0,
                total_parts: 0,
            })
        })
        .collect();
    metas.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(metas)
}

fn collect_candidate_audit_paths(project_root: &Path) -> Vec<(PathBuf, String)> {
    let mut candidate_paths: Vec<(PathBuf, String)> = Vec::new();

    let walker = WalkBuilder::new(project_root)
        .hidden(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(true)
        .require_git(false)
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            is_allowed_audit_entry(
                entry.path(),
                entry.file_type().is_some_and(|ft| ft.is_dir()),
            )
        })
        .build();

    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let abs = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.len() > MAX_AUDITABLE_FILE_BYTES {
            continue;
        }
        if abs
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("svg"))
            && meta.len() > MAX_AUDITABLE_SVG_BYTES
        {
            continue;
        }
        let rel = abs
            .strip_prefix(project_root)
            .unwrap_or(abs)
            .to_string_lossy()
            .replace('\\', "/");
        if rel.is_empty() {
            continue;
        }
        candidate_paths.push((abs.to_path_buf(), rel));
    }

    candidate_paths.sort_by(|a, b| a.1.cmp(&b.1));
    candidate_paths
}

fn discover_auditable_project_files(
    project_root: &Path,
    cache_opt: Option<&Mutex<MemoryCache>>,
) -> Result<(Vec<LoadedAuditableFile>, usize, usize)> {
    let canon_root = fs::canonicalize(project_root).unwrap_or_else(|_| project_root.to_path_buf());
    let candidate_paths = collect_candidate_audit_paths(&canon_root);

    if let Some(cache) = cache_opt {
        let active_set: HashSet<PathBuf> = candidate_paths.iter().map(|(p, _)| p.clone()).collect();
        if let Ok(mut guard) = cache.lock() {
            guard.prune_deleted_final_under_root(&canon_root, &active_set);
        }
    }

    // Step 1: Read raw bytes and compute SHA-256 in parallel across cores ( rejecting binary / non-UTF8 files ).
    let hashed_candidates: Vec<(PathBuf, String, [u8; 32], Vec<u8>)> = candidate_paths
        .into_par_iter()
        .filter_map(|(abs, rel_path)| {
            let bytes = fs::read(&abs).ok()?;
            if bytes.contains(&0) || std::str::from_utf8(&bytes).is_err() {
                return None;
            }
            let digest: [u8; 32] = Sha256::digest(&bytes).into();
            Some((abs, rel_path, digest, bytes))
        })
        .collect();

    // Step 2: Check SHA-256 against the shared LRU MemoryCache.
    let mut loaded: Vec<LoadedAuditableFile> = Vec::with_capacity(hashed_candidates.len());
    let mut misses: Vec<(PathBuf, String, [u8; 32], Vec<u8>)> = Vec::new();
    let mut cache_hits = 0usize;

    if let Some(cache) = cache_opt
        && let Ok(mut guard) = cache.lock()
    {
        for (abs, rel_path, digest, bytes) in hashed_candidates {
            if let Some(cached) = guard.get_final_if_fresh(&abs, &digest) {
                cache_hits += 1;
                loaded.push(LoadedAuditableFile {
                    meta: FinalAuditFileMeta {
                        rel_path,
                        sha256_hex: cached.sha256_hex.clone(),
                        total_lines: cached.total_lines,
                        total_parts: cached.total_parts,
                    },
                    slices: cached,
                });
            } else {
                misses.push((abs, rel_path, digest, bytes));
            }
        }
    } else {
        misses = hashed_candidates;
    }

    let cache_misses = misses.len();

    // Step 3: Slice only cache misses in parallel across cores.
    let newly_sliced: Vec<(PathBuf, String, [u8; 32], Arc<CachedFinalFile>)> = misses
        .into_par_iter()
        .filter_map(|(abs, rel_path, digest, bytes)| {
            let text = String::from_utf8(bytes).ok()?;
            let sha_hex = hex_from_digest(&digest);
            let total_lines = text.lines().count();
            let slices = compute_file_slices(&text);
            let total_parts = slices.len();
            Some((
                abs,
                rel_path,
                digest,
                Arc::new(CachedFinalFile {
                    sha256_hex: sha_hex,
                    total_lines,
                    total_parts,
                    slices,
                }),
            ))
        })
        .collect();

    // Step 4: Populate newly sliced entries into the shared LRU MemoryCache.
    if let Some(cache) = cache_opt
        && !newly_sliced.is_empty()
        && let Ok(mut guard) = cache.lock()
    {
        for (abs, rel_path, digest, cached) in newly_sliced {
            guard.insert_final(abs, digest, Arc::clone(&cached));
            loaded.push(LoadedAuditableFile {
                meta: FinalAuditFileMeta {
                    rel_path,
                    sha256_hex: cached.sha256_hex.clone(),
                    total_lines: cached.total_lines,
                    total_parts: cached.total_parts,
                },
                slices: cached,
            });
        }
    } else {
        for (_abs, rel_path, _digest, cached) in newly_sliced {
            loaded.push(LoadedAuditableFile {
                meta: FinalAuditFileMeta {
                    rel_path,
                    sha256_hex: cached.sha256_hex.clone(),
                    total_lines: cached.total_lines,
                    total_parts: cached.total_parts,
                },
                slices: cached,
            });
        }
    }

    loaded.sort_by(|a, b| a.meta.rel_path.cmp(&b.meta.rel_path));
    Ok((loaded, cache_hits, cache_misses))
}

fn is_allowed_audit_entry(path: &Path, is_dir: bool) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };

    if is_dir {
        if IGNORED_AUDIT_DIRS.contains(&name)
            || name.ends_with(".egg-info")
            || name.ends_with(".dist-info")
            || path.join("pyvenv.cfg").is_file()
        {
            return false;
        }
        return true;
    }

    let name_low = name.to_ascii_lowercase();
    if name == ".DS_Store"
        || name.starts_with("._")
        || name_low == "thumbs.db"
        || name_low == "ehthumbs.db"
        || name_low == "desktop.ini"
        || name.ends_with(":Zone.Identifier")
        || name.ends_with(".Zone.Identifier")
        || name.contains(".tmp.")
        || name_low.ends_with(".min.js")
        || name_low.ends_with(".min.css")
        || name_low.ends_with(".bundle.js")
        || name_low.ends_with(".map")
        || IGNORED_LOCKFILES
            .iter()
            .any(|lf| name.eq_ignore_ascii_case(lf))
    {
        return false;
    }

    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext_low = ext.to_ascii_lowercase();
        if BINARY_EXTENSIONS.contains(&ext_low.as_str()) {
            return false;
        }
    }

    true
}

/// Detects single-line embedded minified vendor bundles or encoded data blobs ( `> 20,000` bytes on 1 line with `< 3%` ASCII whitespace )
/// and summarizes their interior while preserving char-boundary-safe leading and trailing context.
fn maybe_elide_minified_single_line(line: &str, lineno: usize) -> Option<String> {
    if line.len() <= MINIFIED_SINGLE_LINE_ELIDE_BYTES {
        return None;
    }
    let ws_count = line.bytes().filter(|&b| b == b' ' || b == b'\t').count();
    if ws_count.saturating_mul(100) >= line.len().saturating_mul(3) {
        return None;
    }

    let mut head_end = 240.min(line.len());
    while head_end > 0 && !line.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = line.len().saturating_sub(160);
    while tail_start < line.len() && !line.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    if head_end >= tail_start {
        return None;
    }
    let elided_bytes = tail_start - head_end;
    Some(format!(
        "{} /* [ah -f: elided {elided_bytes} bytes of single-line minified/encoded payload on L{lineno}; full raw file SHA-256 enforced by gate] */ {}",
        &line[..head_end],
        &line[tail_start..]
    ))
}

fn compute_file_slices(text: &str) -> Vec<FinalFileSlice> {
    let raw_lines: Vec<&str> = text.lines().collect();
    if raw_lines.is_empty() {
        return vec![FinalFileSlice {
            start_line: 0,
            end_line: 0,
            content: String::new(),
        }];
    }

    let mut slices = Vec::new();
    let mut cur_lines: Vec<String> = Vec::new();
    let mut cur_bytes = 0usize;
    let mut cur_start_line = 1usize;

    for (idx0, &raw_line) in raw_lines.iter().enumerate() {
        let lineno = idx0 + 1;
        let owned_elided = maybe_elide_minified_single_line(raw_line, lineno);
        let line: &str = owned_elided.as_deref().unwrap_or(raw_line);
        let added_bytes = line.len() + usize::from(!cur_lines.is_empty());

        if !cur_lines.is_empty()
            && (cur_lines.len() >= FINAL_CHUNK_LINES
                || cur_bytes + added_bytes > FINAL_MAX_CHUNK_BYTES)
        {
            slices.push(FinalFileSlice {
                start_line: cur_start_line,
                end_line: lineno - 1,
                content: cur_lines.join("\n"),
            });
            cur_lines.clear();
            cur_bytes = 0;
            cur_start_line = lineno;
        }

        if line.len() > FINAL_MAX_CHUNK_BYTES {
            let mut pos = 0usize;
            while pos < line.len() {
                let mut end = (pos + FINAL_MAX_CHUNK_BYTES).min(line.len());
                while end > pos && !line.is_char_boundary(end) {
                    end -= 1;
                }
                if end == pos {
                    end = line.len();
                }
                slices.push(FinalFileSlice {
                    start_line: lineno,
                    end_line: lineno,
                    content: line[pos..end].to_string(),
                });
                pos = end;
            }
            cur_start_line = lineno + 1;
        } else {
            cur_bytes += line.len() + usize::from(!cur_lines.is_empty());
            cur_lines.push(line.to_string());
        }
    }

    if !cur_lines.is_empty() {
        slices.push(FinalFileSlice {
            start_line: cur_start_line,
            end_line: raw_lines.len(),
            content: cur_lines.join("\n"),
        });
    }

    slices
}

fn diff_snapshot_paths(
    recorded: &[FinalAuditFileMeta],
    live: &[FinalAuditFileMeta],
) -> Vec<String> {
    let rec_map: BTreeMap<&str, &str> = recorded
        .iter()
        .map(|f| (f.rel_path.as_str(), f.sha256_hex.as_str()))
        .collect();
    let live_map: BTreeMap<&str, &str> = live
        .iter()
        .map(|f| (f.rel_path.as_str(), f.sha256_hex.as_str()))
        .collect();

    let mut changed = BTreeSet::new();
    for (rel, rec_sha) in &rec_map {
        match live_map.get(rel) {
            None => {
                changed.insert(format!("{rel} [deleted]"));
            }
            Some(live_sha) if live_sha != rec_sha => {
                changed.insert((*rel).to_string());
            }
            _ => {}
        }
    }
    for rel in live_map.keys() {
        if !rec_map.contains_key(rel) {
            changed.insert(format!("{rel} [added]"));
        }
    }
    changed.into_iter().collect()
}

fn merge_diff_paths(a: &[String], b: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in a.iter().chain(b.iter()) {
        let base = item.split(" [").next().unwrap_or(item.as_str());
        if !out
            .iter()
            .any(|existing: &String| existing.split(" [").next().unwrap_or(existing) == base)
        {
            out.push(item.clone());
        }
    }
    out
}

fn summarize_paths(paths: &[String]) -> String {
    if paths.is_empty() {
        return "workspace modified".to_string();
    }
    let preview: Vec<&str> = paths.iter().map(String::as_str).take(5).collect();
    if paths.len() > 5 {
        format!("`{}` +{} more", preview.join("`, `"), paths.len() - 5)
    } else {
        format!("`{}`", preview.join("`, `"))
    }
}

fn load_store() -> FinalAuditStore {
    fs::read_to_string(final_audits_file_path())
        .ok()
        .and_then(|s| serde_json::from_str::<FinalAuditStore>(&s).ok())
        .unwrap_or_default()
}

fn save_store(store: &FinalAuditStore) -> Result<()> {
    let path = final_audits_file_path();
    if store.sessions.is_empty() {
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        return Ok(());
    }
    let bytes = serde_json::to_vec_pretty(store)?;
    atomic_write_bytes(&path, &bytes)
}

fn hex_from_digest(digest: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    hex_from_digest(&digest)
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
