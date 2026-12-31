use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::model::{InstalledLanguagesReport, LanguagePackInfo};

/// Canonical AutoHouse GitHub `<owner>/<repo>` repository ( override anytime via `AH_GITHUB_REPO` ).
pub const DEFAULT_GITHUB_REPO: &str = "eba-ai/auto-house";

/// Resolves the configured GitHub `<owner>/<repo>` coordinate ( if bound ).
pub fn configured_github_repo() -> Option<String> {
    if let Ok(raw) = env::var("AH_GITHUB_REPO") {
        let trimmed = raw.trim().trim_matches('/');
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
            return None;
        }
        if is_valid_github_repo_slug(trimmed) {
            return Some(trimmed.to_string());
        }
    }
    let def = DEFAULT_GITHUB_REPO.trim().trim_matches('/');
    if is_valid_github_repo_slug(def) {
        Some(def.to_string())
    } else {
        None
    }
}

fn is_valid_github_repo_slug(s: &str) -> bool {
    !s.is_empty()
        && !s.contains("__GITHUB_REPO__")
        && !s.contains('<')
        && !s.contains('>')
        && s.split('/').count() == 2
        && s.split('/').all(|seg| !seg.trim().is_empty())
}

/// Returns `true` when any isolated AutoHouse home/runtime/data directory override is active
/// ( `AH_HOME`, `AH_RUNTIME_DIR`, or `AH_DATA_DIR` ), ensuring isolated test/dev runs never
/// touch the host user's live `~/.gemini/config/plugins` or shell RC files.
pub fn has_isolated_home_override() -> bool {
    ["AH_HOME", "AH_RUNTIME_DIR", "AH_DATA_DIR"]
        .into_iter()
        .any(|k| env::var(k).is_ok_and(|v| !v.trim().is_empty()))
}

/// Unified self-contained AutoHouse home root across macOS, Linux, and Windows:
/// - Default: `~/.autohouse` ( Windows: `%USERPROFILE%\.autohouse`, fallback `%LOCALAPPDATA%\autohouse` )
/// - Honors `AH_HOME`, `AH_RUNTIME_DIR`, or `AH_DATA_DIR` overrides for isolated testing.
pub fn autohouse_home_dir() -> PathBuf {
    for env_key in ["AH_HOME", "AH_RUNTIME_DIR", "AH_DATA_DIR"] {
        if let Ok(v) = env::var(env_key)
            && !v.trim().is_empty()
        {
            return PathBuf::from(v.trim());
        }
    }
    default_user_autohouse_home_dir()
}

/// Always returns the real user-level `~/.autohouse` directory ignoring test overrides.
pub fn default_user_autohouse_home_dir() -> PathBuf {
    if let Some(home) = user_home_dir() {
        return home.join(".autohouse");
    }
    #[cfg(windows)]
    {
        if let Ok(local) = env::var("LOCALAPPDATA")
            && !local.trim().is_empty()
        {
            return PathBuf::from(local).join("autohouse");
        }
    }
    env::temp_dir().join("autohouse")
}

/// Directory storing installed language support packs ( `~/.autohouse/packs/<lang>/` ).
pub fn packs_dir() -> PathBuf {
    if let Ok(v) = env::var("AH_PACKS_DIR")
        && !v.trim().is_empty()
    {
        return PathBuf::from(v.trim());
    }
    autohouse_home_dir().join("packs")
}

/// Persisted metadata stored at `~/.autohouse/packs/<code>/pack.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledPackRecord {
    pub code: String,
    pub name: String,
    pub version: String,
    pub installed_unix_ms: u64,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub wheel_file: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub injected_interpreters: Vec<String>,
}

/// Static descriptor registered by each supported AutoHouse language pack engine.
#[derive(Debug, Clone, Copy)]
pub struct LanguagePackDescriptor {
    pub code: &'static str,
    pub name: &'static str,
    pub version: &'static str,
    pub aliases: &'static [&'static str],
    pub extensions: &'static [&'static str],
    pub root_markers: &'static [&'static str],
    pub runtime_package: Option<&'static str>,
    pub annotation_import: Option<&'static str>,
    pub summary: &'static str,
    pub standards_markdown: &'static str,
}

impl LanguagePackDescriptor {
    pub fn matches_source_file(&self, file_path: &str) -> bool {
        let lower = file_path.to_ascii_lowercase();
        self.extensions.iter().any(|ext| lower.ends_with(ext))
    }
}

static SUPPORTED_PACKS: &[LanguagePackDescriptor] = &[crate::python::PYTHON_LANGUAGE_PACK];

pub fn supported_language_packs() -> &'static [LanguagePackDescriptor] {
    SUPPORTED_PACKS
}

pub fn find_supported_pack(code_or_alias: &str) -> Option<&'static LanguagePackDescriptor> {
    let key = code_or_alias
        .trim()
        .trim_start_matches("lang:")
        .to_ascii_lowercase();
    SUPPORTED_PACKS.iter().find(|p| {
        p.code.eq_ignore_ascii_case(&key)
            || p.name.eq_ignore_ascii_case(&key)
            || p.aliases.iter().any(|a| a.eq_ignore_ascii_case(&key))
    })
}

pub fn load_installed_pack_record(code: &str) -> Option<InstalledPackRecord> {
    let manifest = packs_dir().join(code).join("pack.json");
    let raw = fs::read_to_string(manifest).ok()?;
    serde_json::from_str::<InstalledPackRecord>(&raw).ok()
}

pub fn is_pack_installed(code: &str) -> bool {
    load_installed_pack_record(code).is_some()
}

pub fn installed_language_packs() -> Vec<&'static LanguagePackDescriptor> {
    SUPPORTED_PACKS
        .iter()
        .filter(|p| is_pack_installed(p.code))
        .collect()
}

pub fn read_pack_standards_markdown(pack: &LanguagePackDescriptor) -> String {
    let custom_md = packs_dir().join(pack.code).join("standards.md");
    if let Ok(txt) = fs::read_to_string(&custom_md)
        && !txt.trim().is_empty()
    {
        return txt.trim().to_string();
    }
    pack.standards_markdown.to_string()
}

pub fn ensure_language_pack_installed(code: &str) -> Result<&'static LanguagePackDescriptor> {
    let Some(pack) = find_supported_pack(code) else {
        bail!(
            "Unsupported language pack `{code}` ( run `ah -l` to list supported language packs )"
        );
    };
    if !is_pack_installed(pack.code) {
        bail!(
            "Language support pack `{}` ( {} ) is not installed yet ( run `ah -l {}` or install `{}` in MON Console -> MANAGE first )",
            pack.code,
            pack.name,
            pack.code,
            pack.code
        );
    }
    Ok(pack)
}

pub fn installed_languages_report() -> InstalledLanguagesReport {
    let ver = env!("CARGO_PKG_VERSION").to_string();
    let active = installed_language_packs();
    let installed_codes = active.iter().map(|p| p.code.to_string()).collect();
    let languages = active
        .into_iter()
        .map(|p| {
            let rec = load_installed_pack_record(p.code);
            LanguagePackInfo {
                code: p.code.to_string(),
                name: p.name.to_string(),
                version: rec
                    .map(|r| r.version)
                    .unwrap_or_else(|| p.version.to_string()),
                status: "installed".to_string(),
                extensions: p.extensions.iter().map(|s| (*s).to_string()).collect(),
                root_markers: p.root_markers.iter().map(|s| (*s).to_string()).collect(),
                runtime_package: p.runtime_package.map(String::from),
                annotation_import: p.annotation_import.map(String::from),
            }
        })
        .collect();

    InstalledLanguagesReport {
        platform: "auto-house".to_string(),
        version: ver,
        installed_codes,
        languages,
    }
}

/// Walks upward from `target_path` ( stopping at `.git` or the user's home directory )
/// to check whether `target_path` resides inside a project managed by any INSTALLED language pack.
pub fn detect_managed_project_root_with_pack(
    target_path: &Path,
) -> Option<(String, &'static LanguagePackDescriptor)> {
    let active = installed_language_packs();
    if active.is_empty() {
        return None;
    }

    let norm_str = normalize_path_preserving_tail(target_path);
    let full = PathBuf::from(&norm_str);
    let home_norm = user_home_dir().map(|h| {
        let c = fs::canonicalize(&h).unwrap_or(h);
        PathBuf::from(clean_win_verbatim_path(&c))
    });

    let start_dir = if full.is_dir() {
        full.as_path()
    } else {
        full.parent().unwrap_or(full.as_path())
    };

    let mut cur_opt = Some(start_dir);
    while let Some(cur) = cur_opt {
        if cur.is_dir() {
            for pack in &active {
                if pack.root_markers.iter().any(|m| cur.join(m).is_file()) {
                    return Some((clean_win_verbatim_path(cur), *pack));
                }
            }
            if cur.join(".git").exists() {
                return None;
            }
        }
        if let Some(ref h) = home_norm
            && cur == h.as_path()
        {
            return None;
        }
        cur_opt = cur
            .parent()
            .filter(|p| !p.as_os_str().is_empty() && *p != cur);
    }

    None
}

/// Splits a `file_path:symbol_path` selector while ignoring Windows drive-letter prefixes
/// such as `C:\proj\mod.py` or `C:/proj/mod.py:MyClass.run`, and safely preserving multi-byte
/// UTF-8 characters anywhere in the path or symbol selector.
pub fn split_target_file_and_symbol(s: &str) -> Option<(&str, &str)> {
    let trimmed = s.trim();
    let bytes = trimmed.as_bytes();
    let search_start = if bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'/' || bytes[2] == b'\\')
    {
        2
    } else {
        0
    };
    let rel_colon = trimmed.get(search_start..)?.find(':')?;
    let colon_idx = search_start + rel_colon;
    let file_part = trimmed[..colon_idx].trim();
    let sym_part = trimmed[colon_idx + 1..].trim();
    if file_part.is_empty() || sym_part.is_empty() {
        None
    } else {
        Some((file_part, sym_part))
    }
}

/// Returns `true` when `s` carries a `file:symbol` colon separator beyond any Windows drive prefix.
pub fn has_target_symbol_colon(s: &str) -> bool {
    let trimmed = s.trim();
    let bytes = trimmed.as_bytes();
    let search_start = if bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'/' || bytes[2] == b'\\')
    {
        2
    } else {
        0
    };
    trimmed
        .get(search_start..)
        .is_some_and(|tail| tail.contains(':'))
}

fn strip_slash_root_prefix<'a>(file_slash: &'a str, root_slash: &str) -> Option<&'a str> {
    let clean_root = root_slash.trim_end_matches('/');
    if clean_root.is_empty() {
        return None;
    }
    if let Some(rest) = file_slash.strip_prefix(clean_root)
        && let Some(rel) = rest.strip_prefix('/')
    {
        return Some(rel.trim_start_matches('/'));
    }
    // Windows drive-letter case-insensitive prefix ( e.g. `c:/proj/mod.py` vs `C:/proj` )
    let fb = file_slash.as_bytes();
    let rb = clean_root.as_bytes();
    if fb.len() > rb.len()
        && rb.len() >= 2
        && fb[0].is_ascii_alphabetic()
        && rb[0].is_ascii_alphabetic()
        && fb[0].eq_ignore_ascii_case(&rb[0])
        && fb[1] == b':'
        && rb[1] == b':'
        && file_slash[2..].starts_with(&clean_root[2..])
        && fb.get(rb.len()) == Some(&b'/')
    {
        return Some(file_slash[rb.len() + 1..].trim_start_matches('/'));
    }
    None
}

/// Relativizes a file path or selector fragment against `project_root` ( handling Windows `\`
/// separators, drive-letter casing `C:/` vs `c:/`, and macOS/Unix symlink aliases such as
/// `/tmp/...` vs `/private/tmp/...` ), returning a forward-slash relative path when inside
/// `project_root`.
pub fn relativize_selector_path_to_root(raw_file_part: &str, project_root: &str) -> String {
    let trimmed = raw_file_part.trim().trim_start_matches("./");
    let raw_slash = trimmed.replace('\\', "/");
    let root_trimmed = project_root.trim();
    if root_trimmed.is_empty() {
        return raw_slash;
    }
    let root_slash = root_trimmed.replace('\\', "/");
    if let Some(rel) = strip_slash_root_prefix(&raw_slash, &root_slash)
        && !rel.is_empty()
    {
        return rel.to_string();
    }

    let looks_abs = Path::new(trimmed).is_absolute()
        || (trimmed.len() >= 3
            && trimmed.as_bytes()[0].is_ascii_alphabetic()
            && trimmed.as_bytes()[1] == b':'
            && matches!(trimmed.as_bytes()[2], b'/' | b'\\'));
    if looks_abs {
        let norm_file = normalize_path_preserving_tail(Path::new(trimmed)).replace('\\', "/");
        let norm_root = normalize_path_preserving_tail(Path::new(root_trimmed)).replace('\\', "/");
        if let Some(rel) = strip_slash_root_prefix(&norm_file, &norm_root)
            && !rel.is_empty()
        {
            return rel.to_string();
        }
    }

    raw_slash
}

pub fn detect_managed_project_root(target_path: &Path) -> Option<String> {
    detect_managed_project_root_with_pack(target_path).map(|(root, _)| root)
}

pub fn normalize_path_preserving_tail(path: &Path) -> String {
    normalize_path_preserving_tail_inner(path, 0)
}

fn normalize_path_preserving_tail_inner(path: &Path, symlink_hops: usize) -> String {
    const MAX_SYMLINK_HOPS: usize = 32;

    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let canon_clean = |p: &Path| -> PathBuf {
        fs::canonicalize(p)
            .map(|c| PathBuf::from(clean_win_verbatim_path(&c)))
            .unwrap_or_else(|_| p.to_path_buf())
    };
    if abs.exists() {
        return clean_win_verbatim_path(&canon_clean(&abs));
    }

    let comps: Vec<std::path::Component<'_>> = abs.components().collect();
    let mut resolved = PathBuf::new();
    let mut nonexistent_depth: usize = 0;

    for (idx, comp) in comps.iter().copied().enumerate() {
        match comp {
            std::path::Component::Prefix(p) => {
                resolved.push(p.as_os_str());
            }
            std::path::Component::RootDir => {
                resolved.push(comp.as_os_str());
            }
            std::path::Component::CurDir => {}
            std::path::Component::Normal(seg) => {
                if nonexistent_depth == 0 {
                    let cand = resolved.join(seg);
                    if cand.exists() {
                        resolved = cand;
                    } else if symlink_hops < MAX_SYMLINK_HOPS
                        && fs::symlink_metadata(&cand).is_ok_and(|m| m.file_type().is_symlink())
                        && let Ok(link_target) = fs::read_link(&cand)
                    {
                        let link_clean = PathBuf::from(clean_win_verbatim_path(&link_target));
                        let base = if resolved.exists() {
                            canon_clean(&resolved)
                        } else {
                            resolved.clone()
                        };
                        let mut redirected = if link_clean.is_absolute() {
                            link_clean
                        } else {
                            base.join(link_clean)
                        };
                        for rem in &comps[idx + 1..] {
                            redirected.push(rem.as_os_str());
                        }
                        return normalize_path_preserving_tail_inner(&redirected, symlink_hops + 1);
                    } else {
                        if resolved.exists() {
                            resolved = canon_clean(&resolved);
                        }
                        resolved.push(seg);
                        nonexistent_depth = 1;
                    }
                } else {
                    resolved.push(seg);
                    nonexistent_depth += 1;
                }
            }
            std::path::Component::ParentDir => {
                if nonexistent_depth > 0 {
                    let _ = resolved.pop();
                    nonexistent_depth -= 1;
                } else {
                    if resolved.exists() {
                        resolved = canon_clean(&resolved);
                    }
                    let _ = resolved.pop();
                }
            }
        }
    }

    if nonexistent_depth == 0 && resolved.exists() {
        resolved = canon_clean(&resolved);
    }
    clean_win_verbatim_path(&resolved)
}

pub fn clean_win_verbatim_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.to_string()
    }
}

pub fn user_home_dir() -> Option<PathBuf> {
    if let Some(h) = env::var_os("HOME")
        && !h.is_empty()
    {
        return Some(PathBuf::from(h));
    }
    if let Some(up) = env::var_os("USERPROFILE")
        && !up.is_empty()
    {
        return Some(PathBuf::from(up));
    }
    if let (Some(drive), Some(path)) = (env::var_os("HOMEDRIVE"), env::var_os("HOMEPATH")) {
        let mut p = PathBuf::from(drive);
        p.push(path);
        return Some(p);
    }
    None
}

/// Prefers a stable non-Cellar Homebrew symlink ( e.g. `/opt/homebrew/bin/ah` or `/usr/local/bin/ah` )
/// over a version-pinned `/Cellar/auto-house/<ver>/bin/ah` path so `brew upgrade auto-house` never
/// leaves `mcp_config.json` or `hooks.json` pointing at a removed Cellar version.
pub fn prefer_stable_exe_path(raw_exe: &Path, canon_exe: &Path) -> PathBuf {
    let is_cellar = |p: &Path| {
        let s = p.to_string_lossy().replace('\\', "/");
        s.contains("/Cellar/auto-house/")
    };
    if !is_cellar(raw_exe)
        && raw_exe.is_file()
        && fs::canonicalize(raw_exe).ok().as_deref() == Some(canon_exe)
    {
        return raw_exe.to_path_buf();
    }
    if is_cellar(canon_exe) {
        let exe_name = canon_exe
            .file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("ah"));
        for anc in canon_exe.ancestors() {
            if anc.file_name().and_then(|n| n.to_str()) == Some("Cellar")
                && let Some(brew_prefix) = anc.parent()
            {
                let stable_link = brew_prefix.join("bin").join(exe_name);
                if stable_link.is_file() {
                    return stable_link;
                }
            }
        }
    }
    canon_exe.to_path_buf()
}
