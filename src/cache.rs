use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::callgraph::ProjectCallGraph;
use crate::model::ParsedFileData;

pub const DEFAULT_MAX_MEMORY_MB: usize = 800;
const BYTES_PER_MB: usize = 1024 * 1024;
/// Minimum age ( 3 seconds ) required before trusting `(mtime, size)` without re-reading bytes,
/// eliminating racy same-second / coarse-filesystem timestamp false positives ( `racy-git` guard ).
const RACY_STAT_GUARD_SECS: u64 = 3;
const MAX_CACHED_CALLGRAPHS: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStatStamp {
    pub len: u64,
    pub mtime_secs: u64,
    pub mtime_nanos: u32,
}

impl FileStatStamp {
    /// Builds a settled metadata stamp only when `mtime` is at least `RACY_STAT_GUARD_SECS` older
    /// than `now`, forcing brand-new or sub-second-edited files through full SHA-256 verification.
    pub fn from_metadata_if_settled(meta: &fs::Metadata, now: SystemTime) -> Option<Self> {
        let modified = meta.modified().ok()?;
        let age = now.duration_since(modified).ok()?;
        if age < Duration::from_secs(RACY_STAT_GUARD_SECS) {
            return None;
        }
        let since_epoch = modified.duration_since(UNIX_EPOCH).ok()?;
        Some(Self {
            len: meta.len(),
            mtime_secs: since_epoch.as_secs(),
            mtime_nanos: since_epoch.subsec_nanos(),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub max_memory_mb: usize,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            max_memory_mb: DEFAULT_MAX_MEMORY_MB,
        }
    }
}

/// Returns the runtime directory for config, IPC endpoint, turn gates, and PID file.
/// Honors `AH_HOME` / `AH_RUNTIME_DIR` env vars; otherwise lives inside `~/.autohouse/runtime`.
pub fn runtime_dir() -> PathBuf {
    for env_key in ["AH_HOME", "AH_RUNTIME_DIR"] {
        if let Ok(custom) = std::env::var(env_key)
            && !custom.trim().is_empty()
        {
            return PathBuf::from(custom.trim());
        }
    }
    crate::lang::autohouse_home_dir().join("runtime")
}

pub fn config_path() -> PathBuf {
    runtime_dir().join("config.json")
}

pub fn socket_path() -> PathBuf {
    runtime_dir().join("ah.sock")
}

pub fn tcp_endpoint_path() -> PathBuf {
    runtime_dir().join("ah.endpoint")
}

pub fn pid_path() -> PathBuf {
    runtime_dir().join("ah.pid")
}

pub fn load_config() -> AppConfig {
    let path = config_path();
    if let Ok(raw) = fs::read_to_string(&path)
        && let Ok(cfg) = serde_json::from_str::<AppConfig>(&raw)
        && cfg.max_memory_mb >= 1
    {
        return cfg;
    }
    AppConfig::default()
}

pub fn save_config(cfg: &AppConfig) -> Result<()> {
    if cfg.max_memory_mb == 0 {
        bail!("Memory limit must be at least 1 MB");
    }
    let path = config_path();
    let json = serde_json::to_string_pretty(cfg)?;
    crate::history::atomic_write_bytes(&path, json.as_bytes())
        .with_context(|| format!("Failed to write config file {}", path.display()))
}

#[derive(Debug, Clone)]
pub struct FinalFileSlice {
    pub start_line: usize,
    pub end_line: usize,
    pub content: String,
}

#[derive(Debug, Clone)]
pub struct CachedFinalFile {
    pub sha256_hex: String,
    pub total_lines: usize,
    pub total_parts: usize,
    pub slices: Vec<FinalFileSlice>,
}

impl CachedFinalFile {
    pub fn estimated_heap_bytes(&self) -> usize {
        self.sha256_hex.capacity()
            + self.slices.capacity() * std::mem::size_of::<FinalFileSlice>()
            + self
                .slices
                .iter()
                .map(|s| s.content.capacity())
                .sum::<usize>()
    }
}

#[derive(Debug)]
struct CacheEntry {
    sha256: [u8; 32],
    stat: Option<FileStatStamp>,
    parsed: Option<Arc<ParsedFileData>>,
    final_file: Option<Arc<CachedFinalFile>>,
    entry_bytes: usize,
    seq: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheStats {
    pub used_bytes: usize,
    pub max_bytes: usize,
    pub max_memory_mb: usize,
    pub cached_files: usize,
    pub total_evictions: u64,
}

/// Thread-safe-ready in-memory SHA-256 keyed LRU cache with strict byte budget enforcement.
#[derive(Debug)]
pub struct MemoryCache {
    max_memory_mb: usize,
    max_bytes: usize,
    used_bytes: usize,
    clock: u64,
    total_evictions: u64,
    entries: HashMap<PathBuf, CacheEntry>,
    lru_order: BTreeMap<u64, PathBuf>,
    callgraphs: HashMap<String, ([u8; 32], Arc<ProjectCallGraph>)>,
}

impl MemoryCache {
    pub fn new(max_memory_mb: usize) -> Self {
        let mb = max_memory_mb.max(1);
        Self {
            max_memory_mb: mb,
            max_bytes: mb.saturating_mul(BYTES_PER_MB),
            used_bytes: 0,
            clock: 0,
            total_evictions: 0,
            entries: HashMap::new(),
            lru_order: BTreeMap::new(),
            callgraphs: HashMap::new(),
        }
    }

    /// Creates a cache directly sized in bytes (primarily used in fine-grained unit tests).
    pub fn with_max_bytes(max_bytes: usize) -> Self {
        Self {
            max_memory_mb: (max_bytes / BYTES_PER_MB).max(1),
            max_bytes,
            used_bytes: 0,
            clock: 0,
            total_evictions: 0,
            entries: HashMap::new(),
            lru_order: BTreeMap::new(),
            callgraphs: HashMap::new(),
        }
    }

    /// Zero-disk-read fast path: returns `(parsed, sha256)` when `path` is already cached
    /// with an identical settled `(mtime, size)` stamp ( `racy-git` guarded ).
    pub fn get_if_stat_fresh(
        &mut self,
        path: &Path,
        stamp: FileStatStamp,
    ) -> Option<(Arc<ParsedFileData>, [u8; 32])> {
        let matches_stat = self
            .entries
            .get(path)
            .is_some_and(|e| e.stat == Some(stamp) && e.parsed.is_some());
        if !matches_stat {
            return None;
        }

        self.clock += 1;
        let new_seq = self.clock;
        let entry = self.entries.get_mut(path)?;
        let old_seq = entry.seq;
        entry.seq = new_seq;
        let parsed = entry.parsed.as_ref().map(Arc::clone)?;
        let sha = entry.sha256;
        self.lru_order.remove(&old_seq);
        self.lru_order.insert(new_seq, path.to_path_buf());
        Some((parsed, sha))
    }

    /// Looks up a parsed AST file by canonical path and SHA-256 digest.
    /// - If present and SHA-256 matches ( with `parsed` populated ): refreshes LRU recency and returns `Some(Arc<ParsedFileData>)`.
    /// - If present and SHA-256 differs: immediately invalidates stale entry and returns `None`.
    pub fn get_if_fresh(&mut self, path: &Path, sha256: &[u8; 32]) -> Option<Arc<ParsedFileData>> {
        self.get_if_fresh_with_stat(path, sha256, None)
    }

    /// Looks up a parsed AST file by canonical path and SHA-256 digest, promoting `settled_stat`
    /// onto the cached entry once the file ages past the racy-clean guard window.
    pub fn get_if_fresh_with_stat(
        &mut self,
        path: &Path,
        sha256: &[u8; 32],
        settled_stat: Option<FileStatStamp>,
    ) -> Option<Arc<ParsedFileData>> {
        let is_match = self.entries.get(path).map(|e| &e.sha256 == sha256)?;

        if !is_match {
            self.remove_path(path);
            return None;
        }
        let has_parsed = self.entries.get(path).is_some_and(|e| e.parsed.is_some());
        if !has_parsed {
            return None;
        }

        self.clock += 1;
        let new_seq = self.clock;
        let entry = self.entries.get_mut(path)?;
        if settled_stat.is_some() {
            entry.stat = settled_stat;
        }
        let old_seq = entry.seq;
        entry.seq = new_seq;
        let parsed = entry.parsed.as_ref().map(Arc::clone);
        self.lru_order.remove(&old_seq);
        self.lru_order.insert(new_seq, path.to_path_buf());
        parsed
    }

    /// Looks up pre-sliced `-f` / `--final` audit data by canonical path and SHA-256 digest.
    /// - If present and SHA-256 matches ( with `final_file` populated ): refreshes LRU recency and returns `Some(Arc<CachedFinalFile>)`.
    /// - If present and SHA-256 differs: immediately invalidates stale entry and returns `None`.
    pub fn get_final_if_fresh(
        &mut self,
        path: &Path,
        sha256: &[u8; 32],
    ) -> Option<Arc<CachedFinalFile>> {
        let is_match = self.entries.get(path).map(|e| &e.sha256 == sha256)?;

        if !is_match {
            self.remove_path(path);
            return None;
        }
        let has_final = self
            .entries
            .get(path)
            .is_some_and(|e| e.final_file.is_some());
        if !has_final {
            return None;
        }

        self.clock += 1;
        let new_seq = self.clock;
        let entry = self.entries.get_mut(path)?;
        let old_seq = entry.seq;
        entry.seq = new_seq;
        let cached = entry.final_file.as_ref().map(Arc::clone);
        self.lru_order.remove(&old_seq);
        self.lru_order.insert(new_seq, path.to_path_buf());
        cached
    }

    /// Inserts or replaces a parsed AST entry ( preserving any matching-SHA `-f` slice payload )
    /// and evicts least-recently-used entries until `used_bytes <= max_bytes`.
    pub fn insert(&mut self, path: PathBuf, sha256: [u8; 32], parsed: Arc<ParsedFileData>) {
        self.insert_with_stat(path, sha256, None, parsed);
    }

    /// Inserts or replaces a parsed AST entry alongside its settled `(mtime, size)` stamp.
    pub fn insert_with_stat(
        &mut self,
        path: PathBuf,
        sha256: [u8; 32],
        stat: Option<FileStatStamp>,
        parsed: Arc<ParsedFileData>,
    ) {
        let preserved_final = self
            .entries
            .get(&path)
            .filter(|e| e.sha256 == sha256)
            .and_then(|e| e.final_file.as_ref().map(Arc::clone));
        self.remove_path(&path);

        let entry_bytes = Self::compute_entry_bytes(&path, Some(&parsed), preserved_final.as_ref());
        if entry_bytes > self.max_bytes {
            return;
        }

        self.clock += 1;
        let seq = self.clock;
        self.used_bytes += entry_bytes;
        self.lru_order.insert(seq, path.clone());
        self.entries.insert(
            path,
            CacheEntry {
                sha256,
                stat,
                parsed: Some(parsed),
                final_file: preserved_final,
                entry_bytes,
                seq,
            },
        );

        self.evict_to_fit();
    }

    /// Inserts or replaces a `-f` / `--final` sliced file entry ( preserving any matching-SHA AST payload )
    /// and evicts least-recently-used entries until `used_bytes <= max_bytes`.
    pub fn insert_final(
        &mut self,
        path: PathBuf,
        sha256: [u8; 32],
        final_file: Arc<CachedFinalFile>,
    ) {
        let (preserved_parsed, preserved_stat) = self
            .entries
            .get(&path)
            .filter(|e| e.sha256 == sha256)
            .map(|e| (e.parsed.as_ref().map(Arc::clone), e.stat))
            .unwrap_or((None, None));
        self.remove_path(&path);

        let entry_bytes =
            Self::compute_entry_bytes(&path, preserved_parsed.as_ref(), Some(&final_file));
        if entry_bytes > self.max_bytes {
            return;
        }

        self.clock += 1;
        let seq = self.clock;
        self.used_bytes += entry_bytes;
        self.lru_order.insert(seq, path.clone());
        self.entries.insert(
            path,
            CacheEntry {
                sha256,
                stat: preserved_stat,
                parsed: preserved_parsed,
                final_file: Some(final_file),
                entry_bytes,
                seq,
            },
        );

        self.evict_to_fit();
    }

    /// Looks up a cached `ProjectCallGraph` keyed by canonical `project_root` and aggregate Merkle tree digest.
    pub fn get_callgraph_if_fresh(
        &self,
        project_root: &str,
        tree_digest: &[u8; 32],
    ) -> Option<Arc<ProjectCallGraph>> {
        self.callgraphs
            .get(project_root)
            .filter(|(d, _)| d == tree_digest)
            .map(|(_, g)| Arc::clone(g))
    }

    /// Stores a `ProjectCallGraph` under `project_root` and its aggregate Merkle tree digest.
    pub fn insert_callgraph(
        &mut self,
        project_root: String,
        tree_digest: [u8; 32],
        graph: Arc<ProjectCallGraph>,
    ) {
        if self.callgraphs.len() >= MAX_CACHED_CALLGRAPHS
            && !self.callgraphs.contains_key(&project_root)
        {
            self.callgraphs.clear();
        }
        self.callgraphs.insert(project_root, (tree_digest, graph));
    }

    /// Invalidates a single mutated file path in the cache ( checking both raw and canonicalized path )
    /// without evicting any other project files' cached ASTs or `-f` slices.
    pub fn invalidate_file(&mut self, path: &Path) {
        self.remove_path(path);
        if let Ok(canon) = fs::canonicalize(path)
            && canon != path
        {
            self.remove_path(&canon);
        }
    }

    /// Removes cached AST payloads under `project_root` that are not in `active_files`
    /// ( retaining non-deleted `-f` slice payloads on non-AST files ).
    pub fn prune_deleted_under_root(
        &mut self,
        project_root: &Path,
        active_files: &HashSet<PathBuf>,
    ) {
        let candidates: Vec<PathBuf> = self
            .entries
            .keys()
            .filter(|p| p.starts_with(project_root) && !active_files.contains(*p))
            .cloned()
            .collect();

        for path in candidates {
            let keep_final = path.is_file()
                && self
                    .entries
                    .get(&path)
                    .is_some_and(|e| e.final_file.is_some());
            if !keep_final {
                self.remove_path(&path);
            } else if let Some(entry) = self.entries.get_mut(&path)
                && entry.parsed.take().is_some()
            {
                let new_bytes = Self::compute_entry_bytes(&path, None, entry.final_file.as_ref());
                self.used_bytes = self
                    .used_bytes
                    .saturating_sub(entry.entry_bytes)
                    .saturating_add(new_bytes);
                entry.entry_bytes = new_bytes;
            }
        }
    }

    /// Removes cached `-f` slice payloads under `project_root` that are not in `active_files`
    /// ( retaining non-deleted AST payloads ).
    pub fn prune_deleted_final_under_root(
        &mut self,
        project_root: &Path,
        active_files: &HashSet<PathBuf>,
    ) {
        let candidates: Vec<PathBuf> = self
            .entries
            .keys()
            .filter(|p| p.starts_with(project_root) && !active_files.contains(*p))
            .cloned()
            .collect();

        for path in candidates {
            let keep_parsed =
                path.is_file() && self.entries.get(&path).is_some_and(|e| e.parsed.is_some());
            if !keep_parsed {
                self.remove_path(&path);
            } else if let Some(entry) = self.entries.get_mut(&path)
                && entry.final_file.take().is_some()
            {
                let new_bytes = Self::compute_entry_bytes(&path, entry.parsed.as_ref(), None);
                self.used_bytes = self
                    .used_bytes
                    .saturating_sub(entry.entry_bytes)
                    .saturating_add(new_bytes);
                entry.entry_bytes = new_bytes;
            }
        }
    }

    fn compute_entry_bytes(
        path: &Path,
        parsed: Option<&Arc<ParsedFileData>>,
        final_file: Option<&Arc<CachedFinalFile>>,
    ) -> usize {
        std::mem::size_of::<CacheEntry>()
            + path.as_os_str().len()
            + parsed.map_or(0, |p| p.estimated_heap_bytes())
            + final_file.map_or(0, |f| f.estimated_heap_bytes())
    }

    /// Updates memory ceiling in MB and immediately evicts LRU entries if current usage exceeds it.
    pub fn set_max_memory_mb(&mut self, max_memory_mb: usize) -> Result<CacheStats> {
        if max_memory_mb == 0 {
            bail!("Memory limit must be at least 1 MB");
        }
        self.max_memory_mb = max_memory_mb;
        self.max_bytes = max_memory_mb.saturating_mul(BYTES_PER_MB);
        self.evict_to_fit();
        Ok(self.stats())
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.lru_order.clear();
        self.callgraphs.clear();
        self.used_bytes = 0;
        self.entries.shrink_to_fit();
    }

    pub fn stats(&self) -> CacheStats {
        CacheStats {
            used_bytes: self.used_bytes,
            max_bytes: self.max_bytes,
            max_memory_mb: self.max_memory_mb,
            cached_files: self.entries.len(),
            total_evictions: self.total_evictions,
        }
    }

    fn remove_path(&mut self, path: &Path) {
        if let Some(removed) = self.entries.remove(path) {
            self.used_bytes = self.used_bytes.saturating_sub(removed.entry_bytes);
            self.lru_order.remove(&removed.seq);
        }
    }

    fn evict_to_fit(&mut self) {
        while self.used_bytes > self.max_bytes {
            let Some((&oldest_seq, _)) = self.lru_order.iter().next() else {
                self.used_bytes = 0;
                break;
            };
            if let Some(oldest_path) = self.lru_order.remove(&oldest_seq)
                && let Some(removed) = self.entries.remove(&oldest_path)
            {
                self.used_bytes = self.used_bytes.saturating_sub(removed.entry_bytes);
                self.total_evictions += 1;
            }
        }
    }
}
