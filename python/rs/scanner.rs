use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

use anyhow::{Context, Result, bail};
use ignore::WalkBuilder;
use rayon::prelude::*;
use sha2::{Digest, Sha256};

use crate::cache::{FileStatStamp, MemoryCache};
use crate::lang::clean_win_verbatim_path;
use crate::model::{
    ClassInfo, ImportEntry, ModuleImports, ModuleInfo, PackageImportsSummary, PackageInfo,
    ParsedFileData, ProjectScanResult, RawImport, ScanSummary,
};
use crate::parser::parse_python_source;
use crate::stdlib::is_python_stdlib;

/// Directories always excluded from Python project element scanning.
pub const IGNORED_DIRS: &[&str] = &[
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
    "target",
    "htmlcov",
];

#[derive(Debug, Clone)]
struct DiscoveredPyFile {
    abs_path: PathBuf,
    rel_path: PathBuf,
    settled_stat: Option<FileStatStamp>,
}

/// Scans a Python project root (or single `.py` file), reusing cached file ASTs
/// via `(mtime, size)` stat short-circuiting + SHA-256 verification and re-parsing only new or modified files in parallel.
pub fn scan_project(target_path: &Path, cache: &Mutex<MemoryCache>) -> Result<ProjectScanResult> {
    scan_project_with_parsed_and_digest(target_path, cache).map(|(res, _, _)| res)
}

/// Scans a Python project and returns both the structured `ProjectScanResult` and
/// the map of relative `file_path -> Arc<ParsedFileData>` for call-graph construction.
pub fn scan_project_with_parsed(
    target_path: &Path,
    cache: &Mutex<MemoryCache>,
) -> Result<(ProjectScanResult, BTreeMap<String, Arc<ParsedFileData>>)> {
    scan_project_with_parsed_and_digest(target_path, cache).map(|(res, map, _)| (res, map))
}

/// Scans a Python project and also returns the 32-byte Merkle tree digest across all `(rel_path, sha256)` pairs
/// so unchanged call graphs can be reused in `O(1)` without rebuilding `ModuleEnv` or MRO tables.
pub fn scan_project_with_parsed_and_digest(
    target_path: &Path,
    cache: &Mutex<MemoryCache>,
) -> Result<(
    ProjectScanResult,
    BTreeMap<String, Arc<ParsedFileData>>,
    [u8; 32],
)> {
    let start_time = Instant::now();
    let scan_now = SystemTime::now();
    if !target_path.exists() {
        bail!("Target path does not exist: {}", target_path.display());
    }

    let canonical = fs::canonicalize(target_path)
        .with_context(|| format!("Failed to canonicalize {}", target_path.display()))?;

    let (project_root, py_files) = if canonical.is_file() {
        if !matches!(
            canonical.extension().and_then(|e| e.to_str()),
            Some("py" | "pyi")
        ) {
            bail!(
                "Target file is not a .py / .pyi file: {}",
                canonical.display()
            );
        }
        let parent = canonical
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let rel = PathBuf::from(canonical.file_name().unwrap());
        let settled_stat = fs::metadata(&canonical)
            .ok()
            .and_then(|m| FileStatStamp::from_metadata_if_settled(&m, scan_now));
        (
            parent,
            vec![DiscoveredPyFile {
                abs_path: canonical,
                rel_path: rel,
                settled_stat,
            }],
        )
    } else {
        let files = discover_python_files(&canonical, scan_now)?;
        (canonical, files)
    };

    // Prune any deleted `.py` files under `project_root` from the cache.
    {
        let active_set: HashSet<PathBuf> = py_files.iter().map(|f| f.abs_path.clone()).collect();
        if let Ok(mut guard) = cache.lock() {
            guard.prune_deleted_under_root(&project_root, &active_set);
        }
    }

    // Step 1a: Zero-disk-read `(mtime, size)` fast path for files outside the 3s racy-git window.
    let mut ready_files: Vec<(DiscoveredPyFile, [u8; 32], Arc<ParsedFileData>)> =
        Vec::with_capacity(py_files.len());
    let mut needs_io_files: Vec<DiscoveredPyFile> = Vec::new();
    let mut cache_hits = 0usize;

    {
        let mut guard = cache
            .lock()
            .map_err(|_| anyhow::anyhow!("Cache mutex poisoned"))?;
        for file in py_files {
            if let Some(stamp) = file.settled_stat
                && let Some((cached_parsed, cached_sha)) =
                    guard.get_if_stat_fresh(&file.abs_path, stamp)
            {
                cache_hits += 1;
                ready_files.push((file, cached_sha, cached_parsed));
            } else {
                needs_io_files.push(file);
            }
        }
    }

    // Step 1b: Read raw bytes and compute SHA-256 in parallel ONLY for stat-misses or `< 3s` recent edits.
    let hashed_files: Vec<(DiscoveredPyFile, [u8; 32], Vec<u8>)> = needs_io_files
        .into_par_iter()
        .filter_map(|file| {
            let bytes = fs::read(&file.abs_path).ok()?;
            let digest: [u8; 32] = Sha256::digest(&bytes).into();
            Some((file, digest, bytes))
        })
        .collect();

    // Step 2: Batch check SHA-256 against in-memory LRU cache (promoting settled stat stamps).
    let mut misses: Vec<(DiscoveredPyFile, [u8; 32], Vec<u8>)> = Vec::new();

    if !hashed_files.is_empty() {
        let mut guard = cache
            .lock()
            .map_err(|_| anyhow::anyhow!("Cache mutex poisoned"))?;
        for (file, sha256, bytes) in hashed_files {
            if let Some(cached_parsed) =
                guard.get_if_fresh_with_stat(&file.abs_path, &sha256, file.settled_stat)
            {
                cache_hits += 1;
                ready_files.push((file, sha256, cached_parsed));
            } else {
                misses.push((file, sha256, bytes));
            }
        }
    }

    let cache_misses = misses.len();

    // Step 3: Parse only cache misses in parallel using tree-sitter-python,
    // propagating any strict `@ah(...)` validation error immediately without caching invalid files.
    let newly_parsed: Vec<(DiscoveredPyFile, [u8; 32], Arc<ParsedFileData>)> = misses
        .into_par_iter()
        .map(
            |(file, sha256, bytes)| -> Result<(DiscoveredPyFile, [u8; 32], Arc<ParsedFileData>)> {
                let source = String::from_utf8_lossy(&bytes);
                let parsed = parse_python_source(&source).with_context(|| {
                    format!(
                        "Invalid @ah annotation in {}",
                        normalize_slashes(&file.rel_path)
                    )
                })?;
                Ok((file, sha256, Arc::new(parsed)))
            },
        )
        .collect::<Result<Vec<_>>>()?;

    // Step 4: Store newly parsed AST summaries (with settled stat stamps) into the LRU cache.
    if !newly_parsed.is_empty() {
        let mut guard = cache
            .lock()
            .map_err(|_| anyhow::anyhow!("Cache mutex poisoned"))?;
        for (file, sha256, parsed) in newly_parsed {
            guard.insert_with_stat(
                file.abs_path.clone(),
                sha256,
                file.settled_stat,
                Arc::clone(&parsed),
            );
            ready_files.push((file, sha256, parsed));
        }
    }

    // Sort deterministically by relative path and compute aggregate Merkle tree digest.
    ready_files.sort_by(|a, b| a.0.rel_path.cmp(&b.0.rel_path));
    let mut tree_hasher = Sha256::new();
    for (f, sha, _) in &ready_files {
        tree_hasher.update(normalize_slashes(&f.rel_path).as_bytes());
        tree_hasher.update([0u8]);
        tree_hasher.update(sha);
    }
    let tree_digest: [u8; 32] = tree_hasher.finalize().into();
    let ready_files: Vec<(DiscoveredPyFile, Arc<ParsedFileData>)> = ready_files
        .into_iter()
        .map(|(f, _, p)| (f, p))
        .collect();

    // Step 5: Resolve package hierarchy (via universal upward `__init__.py` chain discovery,
    // supporting flat packages, `src/` layouts, and multi-package `packages/*/src/*` monorepos),
    // dotted module names, and import categories.
    let uses_root_src_layout = detect_src_layout(&project_root, &ready_files);
    let root_has_init = project_root.join("__init__.py").is_file();
    let root_pkg_name = project_root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("root")
        .to_string();

    struct IndexedModule {
        file: DiscoveredPyFile,
        logical_pkg_key: String,
        package_key: String,
        package_dir: String,
        rel_dir_path: PathBuf,
        has_init_py: bool,
        package_parts: Vec<String>,
        module_name: String,
        file_name: String,
        parsed: Arc<ParsedFileData>,
    }

    let mut indexed_modules = Vec::with_capacity(ready_files.len());
    let mut internal_roots = HashSet::new();
    let mut internal_modules = HashSet::new();
    let mut dirs_per_logical_pkg: HashMap<String, HashSet<String>> = HashMap::new();
    // Maps `rel_dir` (for directories without `__init__.py`) -> `(file_stem -> module_name)`
    // so sibling/ancestor script imports (e.g. `import conftest`, `from bridge_page import ...`) resolve as internal.
    let mut non_pkg_dir_stems: HashMap<PathBuf, HashMap<String, String>> = HashMap::new();

    for (file, parsed) in ready_files {
        let rel_dir = file
            .rel_path
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .to_path_buf();
        let package_dir = if rel_dir.as_os_str().is_empty() {
            ".".to_string()
        } else {
            normalize_slashes(&rel_dir)
        };
        let abs_dir = if rel_dir.as_os_str().is_empty() {
            project_root.clone()
        } else {
            project_root.join(&rel_dir)
        };
        let has_init_py = abs_dir.join("__init__.py").is_file();

        let package_parts = if has_init_py {
            // Walk upwards from `rel_dir` while directories contain `__init__.py`.
            resolve_init_py_package_chain(&project_root, &rel_dir, root_has_init, &root_pkg_name)
        } else {
            let logical_rel = if uses_root_src_layout {
                file.rel_path.strip_prefix("src").unwrap_or(&file.rel_path)
            } else {
                &file.rel_path
            };
            let logical_dir = logical_rel.parent().unwrap_or_else(|| Path::new(""));
            let mut parts = Vec::new();
            for comp in logical_dir.components() {
                if let Some(s) = comp.as_os_str().to_str()
                    && !s.is_empty()
                {
                    parts.push(s.to_string());
                }
            }
            parts
        };

        let logical_pkg_key = if package_parts.is_empty() {
            "<root>".to_string()
        } else {
            package_parts.join(".")
        };

        dirs_per_logical_pkg
            .entry(logical_pkg_key.clone())
            .or_default()
            .insert(package_dir.clone());

        let file_name = file
            .rel_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let stem = file
            .rel_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");

        let module_name = if stem == "__init__" && !package_parts.is_empty() {
            package_parts.join(".")
        } else if package_parts.is_empty() {
            stem.to_string()
        } else {
            format!("{}.{}", package_parts.join("."), stem)
        };

        if has_init_py {
            if let Some(first_seg) = package_parts.first() {
                internal_roots.insert(first_seg.clone());
            }
        } else if package_parts.is_empty() {
            if stem != "__init__" && !stem.is_empty() && !is_python_stdlib(stem) {
                internal_roots.insert(stem.to_string());
            }
        } else if let Some(first_seg) = package_parts.first()
            && !is_python_stdlib(first_seg)
        {
            internal_roots.insert(first_seg.clone());
        }

        if !has_init_py && stem != "__init__" && !stem.is_empty() && !is_python_stdlib(stem) {
            non_pkg_dir_stems
                .entry(rel_dir.clone())
                .or_default()
                .insert(stem.to_string(), module_name.clone());
        }

        if !module_name.is_empty() {
            internal_modules.insert(module_name.clone());
        }
        if !package_parts.is_empty() {
            internal_modules.insert(package_parts.join("."));
        }

        indexed_modules.push(IndexedModule {
            file,
            logical_pkg_key,
            package_key: String::new(),
            package_dir,
            rel_dir_path: rel_dir,
            has_init_py,
            package_parts,
            module_name,
            file_name,
            parsed,
        });
    }

    // Finalize `package_key` (disambiguating only if multiple distinct directories share the same logical package name)
    // and populate `module_to_pkg`.
    let mut module_to_pkg: HashMap<String, String> = HashMap::new();
    for item in &mut indexed_modules {
        let collides = dirs_per_logical_pkg
            .get(&item.logical_pkg_key)
            .is_some_and(|dirs| dirs.len() > 1);
        item.package_key = if collides {
            format!("{} ({})", item.logical_pkg_key, item.package_dir)
        } else {
            item.logical_pkg_key.clone()
        };

        if !item.module_name.is_empty() {
            module_to_pkg
                .entry(item.module_name.clone())
                .or_insert_with(|| item.package_key.clone());
        }
        if !item.package_parts.is_empty() {
            let pkg_dotted = item.package_parts.join(".");
            module_to_pkg
                .entry(pkg_dotted.clone())
                .or_insert_with(|| item.package_key.clone());
            module_to_pkg
                .entry(format!("{pkg_dotted}.__init__"))
                .or_insert_with(|| item.package_key.clone());
        }
    }

    let mut packages: BTreeMap<String, PackageInfo> = BTreeMap::new();
    let mut parsed_by_rel_path: BTreeMap<String, Arc<ParsedFileData>> = BTreeMap::new();
    let mut pkg_stdlib_sets: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut pkg_third_party_sets: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut pkg_internal_sets: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    let mut summary = ScanSummary {
        cache_hits,
        cache_misses,
        ..Default::default()
    };

    for item in indexed_modules {
        let imports = classify_module_imports(
            &item.parsed.raw_imports,
            &item.package_parts,
            &item.rel_dir_path,
            &internal_roots,
            &internal_modules,
            &non_pkg_dir_stems,
        );

        let std_set = pkg_stdlib_sets.entry(item.package_key.clone()).or_default();
        for imp in &imports.stdlib {
            std_set.insert(top_module_segment(&imp.module).to_string());
        }

        let tp_set = pkg_third_party_sets
            .entry(item.package_key.clone())
            .or_default();
        for imp in &imports.third_party {
            tp_set.insert(top_module_segment(&imp.module).to_string());
        }

        let int_set = pkg_internal_sets
            .entry(item.package_key.clone())
            .or_default();
        for imp in &imports.internal {
            let clean_base = imp.module.strip_suffix(".__init__").unwrap_or(&imp.module);
            let effective_mod = if let Some(sym) = &imp.symbol {
                let joined = if clean_base.is_empty() {
                    sym.clone()
                } else {
                    format!("{clean_base}.{sym}")
                };
                if module_to_pkg.contains_key(&joined) {
                    joined
                } else {
                    clean_base.to_string()
                }
            } else {
                clean_base.to_string()
            };
            let target_pkg = module_to_pkg.get(&effective_mod).map(String::as_str);
            // Package-level `imported_libraries.internal` lists cross-package internal dependencies
            // (excluding intra-package self-imports, which remain in module-level `imports.internal`).
            if !effective_mod.is_empty()
                && effective_mod != item.package_key
                && target_pkg != Some(item.package_key.as_str())
            {
                int_set.insert(effective_mod);
            }
        }

        summary.module_count += 1;
        summary.variable_count += item.parsed.variables.len();
        summary.function_count += item.parsed.functions.len();
        let (cls_cnt, mth_cnt) = count_classes_and_methods(&item.parsed.classes);
        summary.class_count += cls_cnt;
        summary.method_count += mth_cnt;

        let rel_file_str = normalize_slashes(&item.file.rel_path);
        parsed_by_rel_path.insert(rel_file_str.clone(), Arc::clone(&item.parsed));

        let mod_info = ModuleInfo {
            file_path: rel_file_str,
            module_name: item.module_name,
            docstring: item.parsed.docstring.clone(),
            has_main_entry: item.parsed.has_main_entry,
            exports_all: item.parsed.exports_all.clone(),
            imports,
            variables: item.parsed.variables.clone(),
            functions: item.parsed.functions.clone(),
            classes: item.parsed.classes.clone(),
        };

        let pkg_entry = packages
            .entry(item.package_key)
            .or_insert_with(|| PackageInfo {
                package_dir: item.package_dir,
                has_init_py: item.has_init_py,
                module_count: 0,
                imported_libraries: PackageImportsSummary::default(),
                modules: BTreeMap::new(),
            });

        pkg_entry.modules.insert(item.file_name, mod_info);
        pkg_entry.module_count = pkg_entry.modules.len();
    }

    for (pkg_key, pkg_info) in &mut packages {
        pkg_info.imported_libraries = PackageImportsSummary {
            stdlib: pkg_stdlib_sets
                .remove(pkg_key)
                .map(|s| s.into_iter().collect())
                .unwrap_or_default(),
            third_party: pkg_third_party_sets
                .remove(pkg_key)
                .map(|s| s.into_iter().collect())
                .unwrap_or_default(),
            internal: pkg_internal_sets
                .remove(pkg_key)
                .map(|s| s.into_iter().collect())
                .unwrap_or_default(),
        };
    }

    summary.package_count = packages.len();
    summary.scan_duration_ms = start_time.elapsed().as_millis() as u64;

    Ok((
        ProjectScanResult {
            project_root: clean_win_verbatim_path(&project_root),
            summary,
            packages,
        },
        parsed_by_rel_path,
        tree_digest,
    ))
}

fn count_classes_and_methods(classes: &[ClassInfo]) -> (usize, usize) {
    let mut cls_total = 0;
    let mut mth_total = 0;
    for cls in classes {
        cls_total += 1;
        mth_total += cls.methods.len();
        let (sub_c, sub_m) = count_classes_and_methods(&cls.nested_classes);
        cls_total += sub_c;
        mth_total += sub_m;
    }
    (cls_total, mth_total)
}

fn discover_python_files(project_root: &Path, scan_now: SystemTime) -> Result<Vec<DiscoveredPyFile>> {
    let mut files = Vec::new();
    let root_clone = project_root.to_path_buf();

    let walker = WalkBuilder::new(project_root)
        .hidden(false) // Controlled explicitly via filter_entry so `.github` etc. vs `.py` is crisp
        .git_ignore(true)
        .git_global(false)
        .git_exclude(true)
        .filter_entry(move |entry| {
            if entry.path() == root_clone {
                return true;
            }
            let Some(name) = entry.file_name().to_str() else {
                return false;
            };
            // Skip macOS AppleDouble `._*` metadata files on exFAT/external drives
            if name.starts_with("._") || name == ".DS_Store" {
                return false;
            }
            let is_dir = entry.file_type().is_some_and(|ft| ft.is_dir());
            if is_dir {
                if name.starts_with('.') || name.ends_with(".egg-info") {
                    return false;
                }
                if IGNORED_DIRS.contains(&name) {
                    return false;
                }
                // Also skip virtualenvs identified by `pyvenv.cfg` inside directory!
                if entry.path().join("pyvenv.cfg").is_file() {
                    return false;
                }
            }
            true
        })
        .build();

    for entry in walker.flatten() {
        let is_file = entry.file_type().is_some_and(|ft| ft.is_file());
        if !is_file {
            continue;
        }
        let path = entry.path();
        if !matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("py" | "pyi")
        ) {
            continue;
        }
        if let Ok(rel) = path.strip_prefix(project_root) {
            let settled_stat = entry
                .metadata()
                .ok()
                .and_then(|m| FileStatStamp::from_metadata_if_settled(&m, scan_now));
            files.push(DiscoveredPyFile {
                abs_path: path.to_path_buf(),
                rel_path: rel.to_path_buf(),
                settled_stat,
            });
        }
    }

    Ok(files)
}

/// Detects standard Python `src/` packaging layout (`<root>/src/<pkg>/...` where `src/` itself
/// is not an `__init__.py` package and contains no loose `src/*.py` scripts).
fn detect_src_layout(
    project_root: &Path,
    files: &[(DiscoveredPyFile, Arc<ParsedFileData>)],
) -> bool {
    let src_dir = project_root.join("src");
    if !src_dir.is_dir() || src_dir.join("__init__.py").is_file() {
        return false;
    }
    let mut has_nested_under_src = false;
    for (f, _) in files {
        if let Ok(under_src) = f.rel_path.strip_prefix("src") {
            if under_src.parent().is_none_or(|p| p.as_os_str().is_empty()) {
                // Direct `src/foo.py` exists -> `src` is used as a script/namespace folder
                return false;
            }
            has_nested_under_src = true;
        }
    }
    has_nested_under_src
}

/// Walks upwards from `rel_dir` while directories contain `__init__.py` to determine
/// the true Python package path regardless of `src/`, `packages/*/src/*`, or nested app layouts.
fn resolve_init_py_package_chain(
    project_root: &Path,
    rel_dir: &Path,
    root_has_init: bool,
    root_pkg_name: &str,
) -> Vec<String> {
    let mut rev_parts = Vec::new();
    let mut curr = rel_dir;
    let mut reached_root_continuously = true;

    while !curr.as_os_str().is_empty() {
        let abs = project_root.join(curr);
        if abs.join("__init__.py").is_file() {
            if let Some(name) = curr.file_name().and_then(|n| n.to_str()) {
                rev_parts.push(name.to_string());
            }
            curr = curr.parent().unwrap_or_else(|| Path::new(""));
        } else {
            reached_root_continuously = false;
            break;
        }
    }

    if reached_root_continuously && root_has_init {
        rev_parts.push(root_pkg_name.to_string());
    }

    rev_parts.reverse();
    rev_parts
}

fn classify_module_imports(
    raw_imports: &[RawImport],
    current_package_parts: &[String],
    current_rel_dir: &Path,
    internal_roots: &HashSet<String>,
    internal_modules: &HashSet<String>,
    non_pkg_dir_stems: &HashMap<PathBuf, HashMap<String, String>>,
) -> ModuleImports {
    let mut result = ModuleImports::default();
    let mut seen: HashSet<(String, Option<String>, Option<String>, bool)> = HashSet::new();

    for raw in raw_imports {
        if raw.level > 0 {
            // Relative import (`from .foo import bar` or `from .. import baz`) -> always internal.
            let resolved_module =
                resolve_relative_import(current_package_parts, raw.level, raw.module.as_deref());
            let key = (
                resolved_module.clone(),
                raw.symbol.clone(),
                raw.alias.clone(),
                raw.type_checking_only,
            );
            if seen.insert(key) {
                result.internal.push(ImportEntry {
                    module: resolved_module,
                    symbol: raw.symbol.clone(),
                    alias: raw.alias.clone(),
                    line: raw.line,
                    type_checking_only: raw.type_checking_only,
                });
            }
        } else {
            let mod_name = raw.module.clone().unwrap_or_default();
            let top_seg = top_module_segment(&mod_name);

            if internal_modules.contains(&mod_name) || internal_roots.contains(top_seg) {
                let key = (
                    mod_name.clone(),
                    raw.symbol.clone(),
                    raw.alias.clone(),
                    raw.type_checking_only,
                );
                if seen.insert(key) {
                    result.internal.push(ImportEntry {
                        module: mod_name,
                        symbol: raw.symbol.clone(),
                        alias: raw.alias.clone(),
                        line: raw.line,
                        type_checking_only: raw.type_checking_only,
                    });
                }
            } else if is_python_stdlib(top_seg) {
                let key = (
                    mod_name.clone(),
                    raw.symbol.clone(),
                    raw.alias.clone(),
                    raw.type_checking_only,
                );
                if seen.insert(key) {
                    result.stdlib.push(ImportEntry {
                        module: mod_name,
                        symbol: raw.symbol.clone(),
                        alias: raw.alias.clone(),
                        line: raw.line,
                        type_checking_only: raw.type_checking_only,
                    });
                }
            } else if let Some(sibling_mod) = resolve_sibling_or_ancestor_script(
                current_rel_dir,
                top_seg,
                &mod_name,
                non_pkg_dir_stems,
            ) {
                let key = (
                    sibling_mod.clone(),
                    raw.symbol.clone(),
                    raw.alias.clone(),
                    raw.type_checking_only,
                );
                if seen.insert(key) {
                    result.internal.push(ImportEntry {
                        module: sibling_mod,
                        symbol: raw.symbol.clone(),
                        alias: raw.alias.clone(),
                        line: raw.line,
                        type_checking_only: raw.type_checking_only,
                    });
                }
            } else {
                let key = (
                    mod_name.clone(),
                    raw.symbol.clone(),
                    raw.alias.clone(),
                    raw.type_checking_only,
                );
                if seen.insert(key) {
                    result.third_party.push(ImportEntry {
                        module: mod_name,
                        symbol: raw.symbol.clone(),
                        alias: raw.alias.clone(),
                        line: raw.line,
                        type_checking_only: raw.type_checking_only,
                    });
                }
            }
        }
    }

    result
}

fn resolve_sibling_or_ancestor_script(
    start_rel_dir: &Path,
    top_seg: &str,
    full_mod_name: &str,
    non_pkg_dir_stems: &HashMap<PathBuf, HashMap<String, String>>,
) -> Option<String> {
    let mut curr = Some(start_rel_dir);
    while let Some(dir) = curr {
        if let Some(stems) = non_pkg_dir_stems.get(dir)
            && let Some(resolved_base) = stems.get(top_seg)
        {
            if full_mod_name == top_seg {
                return Some(resolved_base.clone());
            }
            if let Some(rest) = full_mod_name.strip_prefix(top_seg) {
                return Some(format!("{resolved_base}{rest}"));
            }
            return Some(resolved_base.clone());
        }
        if dir.as_os_str().is_empty() {
            break;
        }
        curr = dir.parent();
    }
    None
}

/// Follows CPython `importlib` relative import semantics:
/// `level == 1` (`from .x import y`) stays in `current_package_parts`;
/// `level == 2` (`from ..x import y`) pops 1 parent segment, etc.
fn resolve_relative_import(
    current_package_parts: &[String],
    level: usize,
    sub_module: Option<&str>,
) -> String {
    let pop_count = level.saturating_sub(1);
    if pop_count > current_package_parts.len() {
        let dots = ".".repeat(level);
        return match sub_module {
            Some(m) => format!("{dots}{m}"),
            None => dots,
        };
    }

    let keep = current_package_parts.len() - pop_count;
    let mut parts: Vec<&str> = current_package_parts[..keep]
        .iter()
        .map(String::as_str)
        .collect();
    if let Some(sub) = sub_module
        && !sub.is_empty()
    {
        parts.push(sub);
    }

    if parts.is_empty() {
        let dots = ".".repeat(level);
        match sub_module {
            Some(m) => format!("{dots}{m}"),
            None => dots,
        }
    } else {
        parts.join(".")
    }
}

fn top_module_segment(dotted: &str) -> &str {
    dotted.split('.').next().unwrap_or(dotted)
}

fn normalize_slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}
