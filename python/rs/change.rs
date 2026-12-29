use std::collections::{BTreeSet, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tree_sitter::Node;

use crate::cache::MemoryCache;
use crate::lang::clean_win_verbatim_path;
use crate::model::{ChangeReport, ClassInfo, DiffHunk, DiffLine, ModuleInfo, ProjectScanResult};
use crate::parser::{AH_MAX_SUMMARY_CHARS, parse_tree_for_analysis};
use crate::scanner::scan_project;
use crate::tidy::{format_python_spacing, validate_python_strict};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChangeRequest {
    /// `"init"`, `"pkg"`, `"script"`, `"add"`, or `"edit"`
    pub action: String,
    /// Project root directory (or destination project root for `init`).
    pub project_path: String,
    /// Object name (`"Base.customer_login_fapi"`, `"OrderService"`, `"COUNTRY_PROXIES"`), `"<module>"`, or relative `.py` / package path.
    #[serde(default)]
    pub target: Option<String>,
    /// Explicit `.py` file path (relative to `project_path` or absolute).
    #[serde(default)]
    pub file_path: Option<String>,
    /// Optional Python package name override for `init`.
    #[serde(default)]
    pub name: Option<String>,
    /// Optional single-line `<= 60`-char `ah("...")` module summary for `init`, `pkg`, or `script`.
    #[serde(default)]
    pub summary: Option<String>,
    /// Optional 1-based line number after which `add` inserts new code (`0` = top of file/class; `None` = end of target).
    #[serde(default)]
    pub after_line: Option<usize>,
    /// Required for `edit`: 1-based inclusive start line.
    #[serde(default)]
    pub start_line: Option<usize>,
    /// Required for `edit`: 1-based inclusive end line.
    #[serde(default)]
    pub end_line: Option<usize>,
    /// Required for `edit`: first `min(8, len)` chars of `start_line` after `trim_start()`.
    #[serde(default)]
    pub head: Option<String>,
    /// Required for `edit`: last `min(8, len)` chars of `end_line` after `trim_end()`.
    #[serde(default)]
    pub tail: Option<String>,
    /// Code body (from CLI `stdin` Heredoc or MCP `code` field).
    #[serde(default)]
    pub code: Option<String>,
    /// Whether `script` / `init` may overwrite an existing file.
    #[serde(default)]
    pub overwrite: bool,
    /// Required for `init`: author name for `pyproject.toml` `[project].authors`.
    #[serde(default)]
    pub author_name: Option<String>,
    /// Required for `init`: author email for `pyproject.toml` `[project].authors`.
    #[serde(default)]
    pub author_email: Option<String>,
}

#[derive(Debug, Clone)]
struct ChangeObjectEntry {
    id: String,
    kind: &'static str,
    file_path: String,
    file_stem: String,
    symbol_path: String,
    short_name: String,
    lines: [usize; 2],
}

/// Executes `-c` / `--change` (`init`, `pkg`, `script`, `add`, `edit`), enforcing AST scope boundaries,
/// 8-character `head` / `tail` anchors, strict `<= 60`-char `@ah` validation, and automatic PEP 8 spacing.
pub fn execute_change(req: &ChangeRequest, cache: &Mutex<MemoryCache>) -> Result<ChangeReport> {
    if !req.project_path.trim().is_empty() {
        crate::dist::auto_inject_cached_py_wheel_into_project_venv(Path::new(
            req.project_path.trim(),
        ));
    }
    let act = req.action.trim().to_ascii_lowercase();
    match act.as_str() {
        "init" | "project" => execute_init_project(req, cache),
        "pkg" | "package" => execute_create_package(req, cache),
        "script" | "module" => execute_create_script(req, cache),
        "add" | "insert" => execute_add_code(req, cache),
        "edit" | "modify" | "update" => execute_edit_code(req, cache),
        other => bail!(
            "Unknown `-c` / `--change` action `{other}` ( expected one of: `init`, `pkg`, `script`, `add`, `edit` )"
        ),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 1. `init`: Standard AutoHouse Python Project Template (`hatchling` + `auto-house`)
// ─────────────────────────────────────────────────────────────────────────────

fn execute_init_project(req: &ChangeRequest, cache: &Mutex<MemoryCache>) -> Result<ChangeReport> {
    let raw_root = PathBuf::from(req.project_path.trim());
    if req.project_path.trim().is_empty() {
        bail!("`init` requires a target `<PROJECT_PATH>`");
    }
    if let Some(s) = &req.summary {
        validate_summary_text(s)?;
    }

    let author_name = req
        .author_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "`init` requires both `author_name` and `author_email` for `pyproject.toml` `[project].authors`. Ask the user for their author name and email ( do not invent placeholder values ), then pass `author_name` and `author_email` ( CLI: `--author-name \"...\" --author-email \"...\"` )."
            )
        })?;
    let author_email = req
        .author_email
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "`init` requires both `author_name` and `author_email` for `pyproject.toml` `[project].authors`. Ask the user for their author name and email ( do not invent placeholder values ), then pass `author_name` and `author_email` ( CLI: `--author-name \"...\" --author-email \"...\"` )."
            )
        })?;
    if author_name.chars().any(char::is_control) {
        bail!("Invalid `author_name`: single-line text without control characters is required.");
    }
    if author_email.chars().any(char::is_control)
        || !author_email.contains('@')
        || author_email.starts_with('@')
        || author_email.ends_with('@')
    {
        bail!(
            "Invalid `author_email` `{author_email}`: expected a valid email address ( e.g. `dev@example.com` ). Ask the user for a valid email."
        );
    }

    fs::create_dir_all(&raw_root)
        .with_context(|| format!("Failed to create project directory {}", raw_root.display()))?;
    let project_root = fs::canonicalize(&raw_root).unwrap_or(raw_root);

    let folder_name = project_root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("autohouse_app");
    let raw_name = req
        .name
        .as_deref()
        .or(req.target.as_deref())
        .unwrap_or(folder_name)
        .trim();

    let dist_name = to_kebab_name(raw_name);
    let pkg_name = to_python_pkg_ident(raw_name);

    let pyproject_path = project_root.join("pyproject.toml");
    if pyproject_path.exists() && !req.overwrite {
        bail!(
            "Project already contains `{}` ( pass `overwrite: true` or `--overwrite` to re-initialize )",
            pyproject_path.display()
        );
    }

    let desc = req
        .summary
        .as_deref()
        .unwrap_or("AutoHouse standardized Python project");
    let escaped_desc = toml_escape_str(desc);
    let escaped_author_name = toml_escape_str(author_name);
    let escaped_author_email = toml_escape_str(author_email);

    let detected_git_urls = detect_cloned_repo_urls(&project_root);
    let urls_section = match &detected_git_urls {
        Some((homepage, repository, issues_opt)) => {
            let mut sec = format!(
                "\n[project.urls]\nHomepage = \"{}\"\nRepository = \"{}\"\n",
                toml_escape_str(homepage),
                toml_escape_str(repository)
            );
            if let Some(issues) = issues_opt {
                let _ = writeln!(sec, "Issues = \"{}\"", toml_escape_str(issues));
            }
            sec
        }
        None => String::new(),
    };
    let github_repository_url = detected_git_urls.map(|(_, repo, _)| repo);

    let runtime_ver = env!("CARGO_PKG_VERSION");
    let pyproject_content = format!(
        r#"[build-system]
requires = ["hatchling>=1.25"]
build-backend = "hatchling.build"

[project]
name = "{dist_name}"
version = "0.1.0"
description = "{escaped_desc}"
readme = "README.md"
requires-python = ">=3.11"
authors = [
    {{ name = "{escaped_author_name}", email = "{escaped_author_email}" }},
]
dependencies = [
    "auto-house>={runtime_ver}",
]
{urls_section}
[tool.hatch.build.targets.wheel]
packages = ["{pkg_name}"]

[tool.ruff]
line-length = 100
target-version = "py311"

[tool.ruff.lint]
ignore = ["EXE002"]

[tool.basedpyright]
typeCheckingMode = "standard"
reportUnusedCallResult = false
"#
    );

    let gitignore_content = "\
__pycache__/
*.py[cod]
*$py.class
.venv/
venv/
env/
build/
dist/
*.egg-info/
.pytest_cache/
.ruff_cache/
.mypy_cache/
.DS_Store
._*
Thumbs.db
ehthumbs.db
Desktop.ini
";

    let readme_content = format!("# {dist_name}\n\n{desc}\n");
    let version_md_content = "# Version History\n\n## 0.1.0\n- Initial project release.\n";

    let pkg_dir = project_root.join(&pkg_name);
    fs::create_dir_all(&pkg_dir)
        .with_context(|| format!("Failed to create package directory {}", pkg_dir.display()))?;

    let init_py_rel = format!("{pkg_name}/__init__.py");
    let init_py_abs = pkg_dir.join("__init__.py");
    let before_init_bytes = fs::read(&init_py_abs).ok();
    let old_init = before_init_bytes
        .as_deref()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_default();

    let init_body_with_ver = match req.code.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) if custom.contains("__version__") => custom.to_string(),
        Some(custom) => format!("__version__ = \"0.1.0\"\n\n{custom}"),
        None => "__version__ = \"0.1.0\"".to_string(),
    };
    let raw_init_py =
        build_module_header_and_body(req.summary.as_deref(), Some(&init_body_with_ver));
    validate_python_strict(&raw_init_py, &init_py_rel)?;
    let formatted_init_py = format_python_spacing(&raw_init_py)?;
    validate_python_strict(&formatted_init_py, &init_py_rel)?;

    let mut created_files = Vec::new();
    let before_pyproject = fs::read(&pyproject_path).ok();
    fs::write(&pyproject_path, pyproject_content.as_bytes())?;
    let _ = crate::history::stage_file_mutation(
        &project_root,
        &pyproject_path,
        "pyproject.toml",
        before_pyproject.as_deref(),
        Some(pyproject_content.as_bytes()),
    );
    created_files.push("pyproject.toml".to_string());

    let gitignore_path = project_root.join(".gitignore");
    if !gitignore_path.exists() || req.overwrite {
        let before_gi = fs::read(&gitignore_path).ok();
        fs::write(&gitignore_path, gitignore_content.as_bytes())?;
        let _ = crate::history::stage_file_mutation(
            &project_root,
            &gitignore_path,
            ".gitignore",
            before_gi.as_deref(),
            Some(gitignore_content.as_bytes()),
        );
        created_files.push(".gitignore".to_string());
    }

    let readme_path = project_root.join("README.md");
    if !readme_path.exists() || req.overwrite {
        let before_rm = fs::read(&readme_path).ok();
        fs::write(&readme_path, readme_content.as_bytes())?;
        let _ = crate::history::stage_file_mutation(
            &project_root,
            &readme_path,
            "README.md",
            before_rm.as_deref(),
            Some(readme_content.as_bytes()),
        );
        created_files.push("README.md".to_string());
    }

    let version_md_path = project_root.join("VERSION.md");
    if !version_md_path.exists() || req.overwrite {
        let before_vm = fs::read(&version_md_path).ok();
        fs::write(&version_md_path, version_md_content.as_bytes())?;
        let _ = crate::history::stage_file_mutation(
            &project_root,
            &version_md_path,
            "VERSION.md",
            before_vm.as_deref(),
            Some(version_md_content.as_bytes()),
        );
        created_files.push("VERSION.md".to_string());
    }

    fs::write(&init_py_abs, formatted_init_py.as_bytes())?;
    let _ = crate::history::stage_file_mutation(
        &project_root,
        &init_py_abs,
        &init_py_rel,
        before_init_bytes.as_deref(),
        Some(formatted_init_py.as_bytes()),
    );
    created_files.push(init_py_rel.clone());

    invalidate_project_cache(&project_root, cache);

    let (added, removed, hunks, udiff) =
        compute_unified_diff(&old_init, &formatted_init_py, &init_py_rel, 3);
    let total_lines = formatted_init_py.lines().count();

    Ok(ChangeReport {
        action: "init".to_string(),
        project_root: clean_win_verbatim_path(&project_root),
        file_path: init_py_rel,
        target: Some(pkg_name),
        github_repository_url,
        hint: Some(
            "Edit `pyproject.toml`, `VERSION.md`, `README.md`, or other non-`.py` files directly with standard file tools to customize dependencies, scripts, or metadata ( no `ah` function needed; only `.py` files require `ah_change` )."
                .to_string(),
        ),
        created_files,
        added_lines: added,
        removed_lines: removed,
        total_lines,
        formatted: true,
        diff_hunks: hunks,
        unified_diff: udiff,
    })
}

fn toml_escape_str(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 4);
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0C' => out.push_str("\\f"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

/// Inspects `<project_root>/.git` (for a locally cloned repository) and normalizes `origin` into
/// `(Homepage, Repository, Option<Issues>)` for PEP 621 `[project.urls]`.
pub fn detect_cloned_repo_urls(project_root: &Path) -> Option<(String, String, Option<String>)> {
    if !project_root.join(".git").exists() {
        return None;
    }

    let raw_origin = std::process::Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(project_root)
        .args(["remote", "get-url", "origin"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| read_origin_from_git_config_file(&project_root.join(".git").join("config")))?;

    normalize_git_remote_to_project_urls(&raw_origin)
}

fn read_origin_from_git_config_file(cfg_path: &Path) -> Option<String> {
    let txt = fs::read_to_string(cfg_path).ok()?;
    let mut in_origin = false;
    for line in txt.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            in_origin = t.eq_ignore_ascii_case("[remote \"origin\"]");
            continue;
        }
        if in_origin
            && let Some((k, v)) = t.split_once('=')
            && k.trim().eq_ignore_ascii_case("url")
        {
            let clean = v.trim().trim_matches('"');
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    None
}

pub fn normalize_git_remote_to_project_urls(
    raw_remote: &str,
) -> Option<(String, String, Option<String>)> {
    let trimmed = raw_remote.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }

    // 1. SCP-style SSH (`git@github.com:owner/repo.git` or `git@host:owner/repo`)
    if let Some(rest) = trimmed.strip_prefix("git@")
        && let Some((host, path_raw)) = rest.split_once(':')
    {
        return build_https_urls_from_host_and_path(host, path_raw);
    }

    // 2. `ssh://git@github.com/owner/repo.git`
    if let Some(rest) = trimmed.strip_prefix("ssh://") {
        let after_user = rest.split_once('@').map_or(rest, |(_, r)| r);
        if let Some((host, path_raw)) = after_user.split_once('/') {
            let clean_host = host.split(':').next().unwrap_or(host);
            return build_https_urls_from_host_and_path(clean_host, path_raw);
        }
    }

    // 3. `https://...` or `http://...`
    for scheme in ["https://", "http://"] {
        if let Some(rest) = trimmed.strip_prefix(scheme) {
            let after_auth = rest.split_once('@').map_or(rest, |(_, r)| r);
            if let Some((host, path_raw)) = after_auth.split_once('/') {
                return build_https_urls_from_host_and_path(host, path_raw);
            }
        }
    }

    None
}

fn build_https_urls_from_host_and_path(
    host: &str,
    path_raw: &str,
) -> Option<(String, String, Option<String>)> {
    let h = host.trim();
    let p = path_raw
        .trim()
        .trim_start_matches('/')
        .trim_end_matches('/')
        .trim_end_matches(".git");
    if h.is_empty() || p.is_empty() {
        return None;
    }
    let homepage = format!("https://{h}/{p}");
    let repository = format!("https://{h}/{p}.git");
    let issues = if h.eq_ignore_ascii_case("github.com") {
        Some(format!("{homepage}/issues"))
    } else {
        None
    };
    Some((homepage, repository, issues))
}

// ─────────────────────────────────────────────────────────────────────────────
// 2. `pkg`: Create Standardized Python Package (`<pkg_dir>/__init__.py`)
// ─────────────────────────────────────────────────────────────────────────────

fn execute_create_package(req: &ChangeRequest, cache: &Mutex<MemoryCache>) -> Result<ChangeReport> {
    if let Some(s) = &req.summary {
        validate_summary_text(s)?;
    }
    let (project_root, pkg_abs_dir, rel_dir_str) = resolve_pkg_destination(req)?;

    fs::create_dir_all(&pkg_abs_dir)
        .with_context(|| format!("Failed to create package dir {}", pkg_abs_dir.display()))?;

    let init_abs = pkg_abs_dir.join("__init__.py");
    let init_rel = if rel_dir_str.is_empty() || rel_dir_str == "." {
        "__init__.py".to_string()
    } else {
        format!("{rel_dir_str}/__init__.py")
    };

    if init_abs.exists() && !req.overwrite {
        bail!(
            "Package `{init_rel}` already exists ( pass `overwrite: true` or `--overwrite` to overwrite, or use `add` / `edit` )"
        );
    }

    let before_pkg_bytes = fs::read(&init_abs).ok();
    let old_src = before_pkg_bytes
        .as_deref()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_default();
    let raw_py = build_module_header_and_body(req.summary.as_deref(), req.code.as_deref());
    validate_python_strict(&raw_py, &init_rel)?;
    let formatted_py = format_python_spacing(&raw_py)?;
    validate_python_strict(&formatted_py, &init_rel)?;

    fs::write(&init_abs, formatted_py.as_bytes())
        .with_context(|| format!("Failed to write {}", init_abs.display()))?;
    let _ = crate::history::stage_file_mutation(
        &project_root,
        &init_abs,
        &init_rel,
        before_pkg_bytes.as_deref(),
        Some(formatted_py.as_bytes()),
    );

    invalidate_project_cache(&project_root, cache);

    let (added, removed, hunks, udiff) =
        compute_unified_diff(&old_src, &formatted_py, &init_rel, 3);
    let total_lines = formatted_py.lines().count();

    Ok(ChangeReport {
        action: "pkg".to_string(),
        project_root: clean_win_verbatim_path(&project_root),
        file_path: init_rel.clone(),
        target: Some(rel_dir_str.replace('/', ".")),
        github_repository_url: None,
        hint: None,
        created_files: vec![init_rel],
        added_lines: added,
        removed_lines: removed,
        total_lines,
        formatted: true,
        diff_hunks: hunks,
        unified_diff: udiff,
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// 3. `script`: Create Standardized Python Script / Module (`<path>.py`)
// ─────────────────────────────────────────────────────────────────────────────

fn execute_create_script(req: &ChangeRequest, cache: &Mutex<MemoryCache>) -> Result<ChangeReport> {
    if let Some(s) = &req.summary {
        validate_summary_text(s)?;
    }
    let (project_root, script_abs, script_rel) = resolve_script_destination(req)?;

    if script_abs.exists() && !req.overwrite {
        bail!(
            "Script `{script_rel}` already exists ( pass `overwrite: true` or `--overwrite` to overwrite, or use `add` / `edit` )"
        );
    }

    if let Some(parent) = script_abs.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create parent directory {}", parent.display()))?;
    }

    let before_script_bytes = fs::read(&script_abs).ok();
    let old_src = before_script_bytes
        .as_deref()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_default();
    let raw_py = build_module_header_and_body(req.summary.as_deref(), req.code.as_deref());
    validate_python_strict(&raw_py, &script_rel)?;
    let formatted_py = format_python_spacing(&raw_py)?;
    validate_python_strict(&formatted_py, &script_rel)?;

    fs::write(&script_abs, formatted_py.as_bytes())
        .with_context(|| format!("Failed to write {}", script_abs.display()))?;
    let _ = crate::history::stage_file_mutation(
        &project_root,
        &script_abs,
        &script_rel,
        before_script_bytes.as_deref(),
        Some(formatted_py.as_bytes()),
    );

    invalidate_project_cache(&project_root, cache);

    let (added, removed, hunks, udiff) =
        compute_unified_diff(&old_src, &formatted_py, &script_rel, 3);
    let total_lines = formatted_py.lines().count();

    Ok(ChangeReport {
        action: "script".to_string(),
        project_root: clean_win_verbatim_path(&project_root),
        file_path: script_rel.clone(),
        target: Some(script_rel.clone()),
        github_repository_url: None,
        hint: None,
        created_files: vec![script_rel],
        added_lines: added,
        removed_lines: removed,
        total_lines,
        formatted: true,
        diff_hunks: hunks,
        unified_diff: udiff,
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// 4. `add`: Add New Code / Object (Module-Level, Inside Class, or Clustered After Object!)
// ─────────────────────────────────────────────────────────────────────────────

fn execute_add_code(req: &ChangeRequest, cache: &Mutex<MemoryCache>) -> Result<ChangeReport> {
    let raw_code = req.code.as_deref().unwrap_or("");
    if raw_code.trim().is_empty() {
        bail!("`add` requires non-empty Python code ( via stdin Heredoc in CLI or `code` in MCP )");
    }

    let (
        project_root,
        abs_file,
        rel_file,
        resolved_target_label,
        insert_after_line,
        target_indent,
        replace_pass_line,
    ) = resolve_add_insertion_point(req, cache)?;

    let bytes = fs::read(&abs_file)
        .with_context(|| format!("Failed to read target file {}", abs_file.display()))?;
    let orig_src = String::from_utf8(bytes)
        .with_context(|| format!("File `{rel_file}` is not valid UTF-8"))?;

    let mut orig_lines: Vec<String> = orig_src.lines().map(String::from).collect();
    let total_orig = orig_lines.len();

    let prepared_block = align_added_block_indent(raw_code, target_indent);
    let new_block_lines: Vec<String> = prepared_block.lines().map(String::from).collect();

    if let Some(pass_ln) = replace_pass_line
        && pass_ln >= 1
        && pass_ln <= total_orig
    {
        // Replace placeholder `pass` inside empty `class Foo:\n    pass` with the newly added methods/attributes!
        orig_lines.splice((pass_ln - 1)..pass_ln, new_block_lines);
    } else {
        let clamped_idx = insert_after_line.min(total_orig);
        // Add blank separator lines around insertion; `format_python_spacing` normalizes exact 1/2 PEP 8 counts!
        let mut wrapped = Vec::with_capacity(new_block_lines.len() + 2);
        if clamped_idx > 0 {
            wrapped.push(String::new());
        }
        wrapped.extend(new_block_lines);
        if clamped_idx < total_orig {
            wrapped.push(String::new());
        }
        orig_lines.splice(clamped_idx..clamped_idx, wrapped);
    }

    // Ensure `from auto_house import ah` is present if added code uses `@ah(` or `ah("` and file didn't import it yet!
    let mut candidate_src = orig_lines.join("\n");
    candidate_src.push('\n');
    candidate_src = maybe_inject_ah_import(&candidate_src, raw_code);

    // Pre-write AST & `@ah` validation + automatic PEP 8 spacing normalization!
    validate_python_strict(&candidate_src, &rel_file)?;
    let formatted_src = format_python_spacing(&candidate_src)?;
    validate_python_strict(&formatted_src, &rel_file)?;

    fs::write(&abs_file, formatted_src.as_bytes())
        .with_context(|| format!("Failed to write {}", abs_file.display()))?;
    let _ = crate::history::stage_file_mutation(
        &project_root,
        &abs_file,
        &rel_file,
        Some(orig_src.as_bytes()),
        Some(formatted_src.as_bytes()),
    );
    invalidate_project_cache(&project_root, cache);

    let (added, removed, hunks, udiff) =
        compute_unified_diff(&orig_src, &formatted_src, &rel_file, 3);
    let total_lines = formatted_src.lines().count();

    Ok(ChangeReport {
        action: "add".to_string(),
        project_root: clean_win_verbatim_path(&project_root),
        file_path: rel_file,
        target: Some(resolved_target_label),
        github_repository_url: None,
        hint: None,
        created_files: Vec::new(),
        added_lines: added,
        removed_lines: removed,
        total_lines,
        formatted: true,
        diff_hunks: hunks,
        unified_diff: udiff,
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// 5. `edit`: Anchor-Verified (`start_line..end_line` + `head8` + `tail8` + AST Scope) Scoped Edit
// ─────────────────────────────────────────────────────────────────────────────

fn execute_edit_code(req: &ChangeRequest, cache: &Mutex<MemoryCache>) -> Result<ChangeReport> {
    let Some(start_line) = req.start_line else {
        bail!("`edit` requires `start_line` ( or `--lines <START>-<END>` )");
    };
    let end_line = req.end_line.unwrap_or(start_line);
    if start_line == 0 || end_line < start_line {
        bail!(
            "Invalid line range `{start_line}-{end_line}`: 1-based `start_line <= end_line` is required"
        );
    }

    let Some(raw_head) = &req.head else {
        bail!("`edit` requires `head` ( first up-to-8 non-indent characters of `start_line` )");
    };
    let Some(raw_tail) = &req.tail else {
        bail!("`edit` requires `tail` ( last up-to-8 non-whitespace characters of `end_line` )");
    };

    let (project_root, abs_file, rel_file, scope_label, obj_bounds) =
        resolve_edit_scope_and_bounds(req, start_line, end_line, cache)?;

    let bytes =
        fs::read(&abs_file).with_context(|| format!("Failed to read {}", abs_file.display()))?;
    let orig_src = String::from_utf8(bytes)
        .with_context(|| format!("File `{rel_file}` is not valid UTF-8"))?;
    let orig_lines: Vec<&str> = orig_src.lines().collect();
    let total_orig = orig_lines.len();

    if end_line > total_orig {
        bail!(
            "Line range `{start_line}-{end_line}` exceeds `{rel_file}` total line count ( {total_orig} lines )"
        );
    }

    // Gate 1: AST Scope Boundary Enforcement
    if let Some([obj_start, obj_end]) = obj_bounds {
        let expanded_end = expand_var_stmt_end_if_needed(&orig_src, obj_start, obj_end);
        if start_line < obj_start || end_line > expanded_end {
            bail!(
                "Scope violation: edit range L{start_line}-L{end_line} falls outside object `{scope_label}` ( @{obj_start}-{expanded_end} in `{rel_file}` )"
            );
        }
    } else {
        // `<module>` top-level edit: ensure `[start_line, end_line]` does NOT slice into any `def` or `class`!
        verify_no_object_overlap_in_module_edit(&orig_src, &rel_file, start_line, end_line)?;
    }

    // Gate 2: Exact `head` (first <=8 trimmed chars of `start_line`) & `tail` (last <=8 trimmed chars of `end_line`) Verification!
    let first_line_trimmed = orig_lines[start_line - 1].trim_start();
    let expected_head = first_n_chars(first_line_trimmed, 8);
    let provided_head = raw_head.trim_start();
    if provided_head != expected_head {
        bail!(
            "Head anchor mismatch at `{rel_file}` L{start_line}: expected first 8 trimmed chars `{expected_head}`, got `{provided_head}` ( actual L{start_line}: `{}` )",
            orig_lines[start_line - 1].trim()
        );
    }

    let last_line_trimmed = orig_lines[end_line - 1].trim_end();
    let expected_tail = last_n_chars(last_line_trimmed, 8);
    let provided_tail = raw_tail.trim_end();
    if provided_tail != expected_tail {
        bail!(
            "Tail anchor mismatch at `{rel_file}` L{end_line}: expected last 8 trimmed chars `{expected_tail}`, got `{provided_tail}` ( actual L{end_line}: `{}` )",
            orig_lines[end_line - 1].trim()
        );
    }

    // Gate 3: Splice replacement in memory + Strict Pre-Write AST & `@ah` Validation + Auto-Formatting!
    let replacement_code = req.code.as_deref().unwrap_or("");
    let orig_first_indent = orig_lines[start_line - 1].len() - first_line_trimmed.len();

    let mut new_lines: Vec<String> = Vec::with_capacity(total_orig + 16);
    for &l in &orig_lines[..start_line - 1] {
        new_lines.push(l.to_string());
    }
    if !replacement_code.is_empty() {
        for rl in replacement_code.lines() {
            new_lines.push(rl.to_string());
        }
    }
    for &l in &orig_lines[end_line..] {
        new_lines.push(l.to_string());
    }

    let mut candidate_src = if new_lines.is_empty() {
        String::new()
    } else {
        let mut s = new_lines.join("\n");
        s.push('\n');
        s
    };
    candidate_src = maybe_inject_ah_import(&candidate_src, replacement_code);

    validate_python_strict(&candidate_src, &rel_file).with_context(|| {
        format!(
            "Pre-write validation aborted edit on `{rel_file}` L{start_line}-L{end_line} ( note: original L{start_line} had {orig_first_indent} leading spaces; disk file was NOT modified )"
        )
    })?;
    let formatted_src = format_python_spacing(&candidate_src)?;
    validate_python_strict(&formatted_src, &rel_file)?;

    // Gate 4: Atomic Disk Write + Cache Invalidation + Structured Red/Green Diff
    fs::write(&abs_file, formatted_src.as_bytes())
        .with_context(|| format!("Failed to write {}", abs_file.display()))?;
    let _ = crate::history::stage_file_mutation(
        &project_root,
        &abs_file,
        &rel_file,
        Some(orig_src.as_bytes()),
        Some(formatted_src.as_bytes()),
    );
    invalidate_project_cache(&project_root, cache);

    let (added, removed, hunks, udiff) =
        compute_unified_diff(&orig_src, &formatted_src, &rel_file, 3);
    let total_lines = formatted_src.lines().count();

    Ok(ChangeReport {
        action: "edit".to_string(),
        project_root: clean_win_verbatim_path(&project_root),
        file_path: rel_file,
        target: Some(scope_label),
        github_repository_url: None,
        hint: None,
        created_files: Vec::new(),
        added_lines: added,
        removed_lines: removed,
        total_lines,
        formatted: true,
        diff_hunks: hunks,
        unified_diff: udiff,
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// Resolution, Scope Guardrail, and Unified Diff Helpers
// ─────────────────────────────────────────────────────────────────────────────

fn ensure_within_project_root(
    project_root: &Path,
    target_abs: &Path,
    action: &str,
) -> Result<(PathBuf, PathBuf, String)> {
    let norm_root = PathBuf::from(crate::lang::normalize_path_preserving_tail(project_root));
    let norm_target = PathBuf::from(crate::lang::normalize_path_preserving_tail(target_abs));
    if !norm_target.starts_with(&norm_root) || norm_target == norm_root {
        bail!(
            "Target path `{}` escapes outside project root `{}` in `-c {action}`",
            norm_target.display(),
            norm_root.display()
        );
    }
    let rel = norm_target
        .strip_prefix(&norm_root)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    if rel.is_empty() {
        bail!(
            "Target path `{}` cannot point to project root directory `{}` itself in `-c {action}`",
            norm_target.display(),
            norm_root.display()
        );
    }
    Ok((norm_root, norm_target, rel))
}

fn resolve_pkg_destination(req: &ChangeRequest) -> Result<(PathBuf, PathBuf, String)> {
    let raw_target = req
        .target
        .as_deref()
        .or(req.file_path.as_deref())
        .or(req.name.as_deref())
        .unwrap_or("")
        .trim()
        .trim_end_matches("/__init__.py")
        .trim_end_matches("\\__init__.py");

    if raw_target.is_empty() {
        let p = PathBuf::from(req.project_path.trim());
        if p.as_os_str().is_empty() {
            bail!("`pkg` requires a target package directory path");
        }
        let parent = p
            .parent()
            .filter(|par| !par.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to access parent directory {}", parent.display()))?;
        let name = p
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty() && *s != "." && *s != "..")
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "`pkg` requires a valid package directory name ( got `{}` )",
                    p.display()
                )
            })?;
        return ensure_within_project_root(parent, &parent.join(name), "pkg");
    }

    let base = if req.project_path.trim().is_empty() {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    } else {
        PathBuf::from(req.project_path.trim())
    };
    fs::create_dir_all(&base)
        .with_context(|| format!("Failed to access project root {}", base.display()))?;
    let project_root = PathBuf::from(crate::lang::normalize_path_preserving_tail(&base));

    let pkg_abs = if Path::new(raw_target).is_absolute() {
        PathBuf::from(raw_target)
    } else {
        let cleaned = raw_target
            .replace('\\', "/")
            .trim_start_matches("./")
            .trim_matches('/')
            .to_string();
        let rel_sub = if !cleaned.contains('/') && !cleaned.starts_with('.') {
            cleaned.replace('.', "/")
        } else {
            cleaned
        };
        project_root.join(rel_sub)
    };

    ensure_within_project_root(&project_root, &pkg_abs, "pkg")
}

fn resolve_script_destination(req: &ChangeRequest) -> Result<(PathBuf, PathBuf, String)> {
    let raw_file = req
        .file_path
        .as_deref()
        .or(req.target.as_deref())
        .or(req.name.as_deref())
        .unwrap_or("")
        .trim();

    let (project_root, mut script_abs) = if raw_file.is_empty() {
        let p = PathBuf::from(req.project_path.trim());
        if p.as_os_str().is_empty() {
            bail!("`script` requires a target `.py` file path");
        }
        let Some(fname) = p.file_name() else {
            bail!(
                "`script` requires a target `.py` file path ( got directory `{}` )",
                p.display()
            );
        };
        let parent = p
            .parent()
            .filter(|par| !par.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        let root = PathBuf::from(crate::lang::normalize_path_preserving_tail(parent));
        (root.clone(), root.join(fname))
    } else {
        let base = if req.project_path.trim().is_empty() {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        } else {
            PathBuf::from(req.project_path.trim())
        };
        fs::create_dir_all(&base)?;
        let root = PathBuf::from(crate::lang::normalize_path_preserving_tail(&base));
        let cand = Path::new(raw_file);
        let abs = if cand.is_absolute() {
            cand.to_path_buf()
        } else {
            root.join(raw_file.trim_start_matches("./"))
        };
        (root, abs)
    };

    if !matches!(
        script_abs.extension().and_then(|e| e.to_str()),
        Some("py" | "pyi")
    ) {
        let mut os = script_abs.into_os_string();
        os.push(".py");
        script_abs = PathBuf::from(os);
    }

    ensure_within_project_root(&project_root, &script_abs, "script")
}

#[allow(clippy::type_complexity)]
fn resolve_add_insertion_point(
    req: &ChangeRequest,
    cache: &Mutex<MemoryCache>,
) -> Result<(
    PathBuf,
    PathBuf,
    String,
    String,
    usize,
    usize,
    Option<usize>,
)> {
    let base_dir = if req.project_path.trim().is_empty() {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    } else {
        PathBuf::from(req.project_path.trim())
    };

    let raw_target = req.target.as_deref().unwrap_or("").trim();
    let raw_fp = req.file_path.as_deref().unwrap_or("").trim();

    // Case 1: `base_dir` itself is a `.py` / `.pyi` file (`ah -c add path/to/file.py`) and no inner symbol target was requested
    if base_dir.is_file()
        && matches!(
            base_dir.extension().and_then(|e| e.to_str()),
            Some("py" | "pyi")
        )
        && (raw_target.is_empty() || raw_target == "<module>")
    {
        let abs_f = fs::canonicalize(&base_dir)?;
        let root = abs_f
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let rel_f = abs_f
            .file_name()
            .ok_or_else(|| {
                anyhow::anyhow!("Invalid target Python file path `{}`", abs_f.display())
            })?
            .to_string_lossy()
            .to_string();
        let line_cnt = fs::read_to_string(&abs_f)?.lines().count();
        let ins = req.after_line.unwrap_or(line_cnt);
        return Ok((root, abs_f, rel_f, "<module>".to_string(), ins, 0, None));
    }

    let project_root = fs::canonicalize(&base_dir)
        .with_context(|| format!("Target project path does not exist: {}", base_dir.display()))?;

    // Case 2: `target` or `file_path` directly names an existing `.py` / `.pyi` file at module level
    let direct_file_cand =
        if (raw_target.is_empty() || raw_target == "<module>") && !raw_fp.is_empty() {
            Some(raw_fp)
        } else if (raw_target.ends_with(".py") || raw_target.ends_with(".pyi"))
            && !crate::lang::has_target_symbol_colon(raw_target)
        {
            Some(raw_target)
        } else {
            None
        };

    if let Some(fp_str) = direct_file_cand {
        let cand_abs = if Path::new(fp_str).is_absolute() {
            PathBuf::from(fp_str)
        } else {
            project_root.join(fp_str.trim_start_matches("./"))
        };
        let (norm_root, abs_f, rel_f) =
            ensure_within_project_root(&project_root, &cand_abs, "add")?;
        if !abs_f.is_file() {
            bail!(
                "Target Python file `{}` does not exist ( use `-c script` to create a new file first )",
                abs_f.display()
            );
        }
        let line_cnt = fs::read_to_string(&abs_f)?.lines().count();
        let ins = req.after_line.unwrap_or(line_cnt);
        return Ok((
            norm_root,
            abs_f,
            rel_f,
            "<module>".to_string(),
            ins,
            0,
            None,
        ));
    }

    // Case 3: Symbol selector (`ClassName` to insert inside class body, or `func_name` / `Class.method` to cluster right after that object!)
    let combined_query = if !raw_fp.is_empty()
        && !raw_target.is_empty()
        && !crate::lang::has_target_symbol_colon(raw_target)
    {
        format!("{raw_fp}:{raw_target}")
    } else if !raw_target.is_empty() {
        raw_target.to_string()
    } else {
        bail!("`add` requires either a target `.py` file or an object/class selector");
    };

    let scan = scan_project(&project_root, cache)?;
    let obj_index = build_change_object_index(&scan);
    let matched = resolve_change_object(&combined_query, &scan.project_root, &obj_index)?;
    let abs_f = project_root.join(&matched.file_path);
    let file_src = fs::read_to_string(&abs_f)
        .with_context(|| format!("Failed to read {}", abs_f.display()))?;

    if matched.kind == "class" {
        let (body_indent, standalone_pass_line) =
            inspect_class_body_indent_and_pass(&file_src, matched.lines);
        let ins = match req.after_line {
            Some(al) => {
                if al < matched.lines[0] || al > matched.lines[1] {
                    bail!(
                        "`after_line` ( {al} ) is outside `class {}` ( @{}-{} )",
                        matched.symbol_path,
                        matched.lines[0],
                        matched.lines[1]
                    );
                }
                al
            }
            None => matched.lines[1],
        };
        let replace_pass = if req.after_line.is_none() {
            standalone_pass_line
        } else {
            None
        };
        return Ok((
            project_root,
            abs_f,
            matched.file_path.clone(),
            matched.id.clone(),
            ins,
            body_indent,
            replace_pass,
        ));
    }

    // Anchor is an existing `function`, `method`, `variable`, or `attribute` -> insert immediately AFTER it (clustering!)
    let anchor_end = expand_var_stmt_end_if_needed(&file_src, matched.lines[0], matched.lines[1]);
    let def_line_str = file_src
        .lines()
        .nth(matched.lines[0].saturating_sub(1))
        .unwrap_or("");
    let sibling_indent = def_line_str.len() - def_line_str.trim_start().len();
    let ins = req.after_line.unwrap_or(anchor_end);

    Ok((
        project_root,
        abs_f,
        matched.file_path.clone(),
        matched.id.clone(),
        ins,
        sibling_indent,
        None,
    ))
}

#[allow(clippy::type_complexity)]
fn resolve_edit_scope_and_bounds(
    req: &ChangeRequest,
    start_line: usize,
    end_line: usize,
    cache: &Mutex<MemoryCache>,
) -> Result<(PathBuf, PathBuf, String, String, Option<[usize; 2]>)> {
    let base_dir = if req.project_path.trim().is_empty() {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    } else {
        PathBuf::from(req.project_path.trim())
    };

    let raw_target = req.target.as_deref().unwrap_or("").trim();
    let raw_fp = req.file_path.as_deref().unwrap_or("").trim();

    // Direct `.py` / `.pyi` file passed as `project_path` with `<module>` or empty target
    if base_dir.is_file()
        && matches!(
            base_dir.extension().and_then(|e| e.to_str()),
            Some("py" | "pyi")
        )
        && (raw_target.is_empty() || raw_target == "<module>")
    {
        let abs_f = fs::canonicalize(&base_dir)?;
        let root = abs_f
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let rel_f = abs_f
            .file_name()
            .ok_or_else(|| {
                anyhow::anyhow!("Invalid target Python file path `{}`", abs_f.display())
            })?
            .to_string_lossy()
            .to_string();
        return Ok((root, abs_f, rel_f, "<module>".to_string(), None));
    }

    let project_root = if base_dir.is_file() {
        fs::canonicalize(&base_dir)?
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    } else {
        fs::canonicalize(&base_dir).with_context(|| {
            format!("Target project path does not exist: {}", base_dir.display())
        })?
    };

    // Explicit `<module>` / `.py` / `.pyi` file edit (top-level non-object logic islands)
    let module_file_cand =
        if (raw_target.is_empty() || raw_target == "<module>") && !raw_fp.is_empty() {
            Some(raw_fp)
        } else if (raw_target.ends_with(".py") || raw_target.ends_with(".pyi"))
            && !crate::lang::has_target_symbol_colon(raw_target)
        {
            Some(raw_target)
        } else {
            None
        };

    if let Some(fp_str) = module_file_cand {
        let cand_abs = if Path::new(fp_str).is_absolute() {
            PathBuf::from(fp_str)
        } else {
            project_root.join(fp_str.trim_start_matches("./"))
        };
        let (norm_root, abs_f, rel_f) =
            ensure_within_project_root(&project_root, &cand_abs, "edit")?;
        if !abs_f.is_file() {
            bail!("Target file `{}` does not exist", abs_f.display());
        }
        return Ok((norm_root, abs_f, rel_f, "<module>".to_string(), None));
    }

    // Object edit: must resolve `target` to a named object and verify `[start_line, end_line]` stays inside it!
    let effective_fp = if !raw_fp.is_empty() {
        Some(raw_fp.to_string())
    } else if base_dir.is_file() {
        base_dir
            .file_name()
            .and_then(|s| s.to_str())
            .map(String::from)
    } else {
        None
    };

    let combined_query = if let Some(fp) = effective_fp
        && !raw_target.is_empty()
        && !crate::lang::has_target_symbol_colon(raw_target)
    {
        format!("{fp}:{raw_target}")
    } else if !raw_target.is_empty() {
        raw_target.to_string()
    } else {
        let _ = (start_line, end_line);
        bail!(
            "`edit` requires an explicit object `target` name ( e.g. `Base.customer_login_fapi`, `COUNTRY_PROXIES` ), or a `.py` file with `<module>` for top-level non-object code"
        );
    };

    let scan = scan_project(&project_root, cache)?;
    let obj_index = build_change_object_index(&scan);
    let matched = resolve_change_object(&combined_query, &scan.project_root, &obj_index)?;
    let abs_f = project_root.join(&matched.file_path);

    Ok((
        project_root,
        abs_f,
        matched.file_path.clone(),
        matched.id.clone(),
        Some(matched.lines),
    ))
}

fn build_change_object_index(scan: &ProjectScanResult) -> Vec<ChangeObjectEntry> {
    let mut mod_name_counts = std::collections::HashMap::<String, usize>::new();
    for pkg in scan.packages.values() {
        for m in pkg.modules.values() {
            *mod_name_counts.entry(m.module_name.clone()).or_insert(0) += 1;
        }
    }

    let mut out = Vec::new();
    for pkg in scan.packages.values() {
        for m in pkg.modules.values() {
            let sibling_py_exists = m.file_path.ends_with(".pyi")
                && pkg.modules.values().any(|other| {
                    other.file_path == format!("{}.py", m.file_path.trim_end_matches(".pyi"))
                });
            let mod_dup = mod_name_counts.get(&m.module_name).copied().unwrap_or(0) > 1;
            let prefix = if sibling_py_exists {
                format!(
                    "{}_pyi",
                    m.file_path
                        .strip_suffix(".pyi")
                        .unwrap_or(&m.file_path)
                        .replace('/', ".")
                )
            } else if mod_dup {
                m.file_path
                    .strip_suffix(".py")
                    .or_else(|| m.file_path.strip_suffix(".pyi"))
                    .unwrap_or(&m.file_path)
                    .replace('/', ".")
            } else {
                m.module_name.clone()
            };
            let file_stem = Path::new(&m.file_path)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&m.file_path)
                .to_string();

            index_module_objects(m, &prefix, &file_stem, &mut out);
        }
    }
    out
}

fn index_module_objects(
    m: &ModuleInfo,
    prefix: &str,
    file_stem: &str,
    out: &mut Vec<ChangeObjectEntry>,
) {
    let mut seen_names = HashSet::new();

    for cls in &m.classes {
        seen_names.insert(cls.name.clone());
        index_class_objects_recursive(cls, m, prefix, file_stem, "", out);
    }

    for f in &m.functions {
        seen_names.insert(f.name.clone());
        out.push(ChangeObjectEntry {
            id: format!("{prefix}.{}", f.name),
            kind: "function",
            file_path: m.file_path.clone(),
            file_stem: file_stem.to_string(),
            symbol_path: f.name.clone(),
            short_name: f.name.clone(),
            lines: f.lines,
        });
    }

    for v in &m.variables {
        if seen_names.contains(&v.name) {
            continue;
        }
        out.push(ChangeObjectEntry {
            id: format!("{prefix}.{}", v.name),
            kind: "variable",
            file_path: m.file_path.clone(),
            file_stem: file_stem.to_string(),
            symbol_path: v.name.clone(),
            short_name: v.name.clone(),
            lines: [v.line, v.line],
        });
    }
}

fn index_class_objects_recursive(
    cls: &ClassInfo,
    m: &ModuleInfo,
    prefix: &str,
    file_stem: &str,
    parent_cls: &str,
    out: &mut Vec<ChangeObjectEntry>,
) {
    let cls_path = if parent_cls.is_empty() {
        cls.name.clone()
    } else {
        format!("{parent_cls}.{}", cls.name)
    };

    out.push(ChangeObjectEntry {
        id: format!("{prefix}.{cls_path}"),
        kind: "class",
        file_path: m.file_path.clone(),
        file_stem: file_stem.to_string(),
        symbol_path: cls_path.clone(),
        short_name: cls.name.clone(),
        lines: cls.lines,
    });

    let mut method_names = HashSet::new();
    for method in &cls.methods {
        method_names.insert(method.name.clone());
        let sym = format!("{cls_path}.{}", method.name);
        out.push(ChangeObjectEntry {
            id: format!("{prefix}.{sym}"),
            kind: "method",
            file_path: m.file_path.clone(),
            file_stem: file_stem.to_string(),
            symbol_path: sym,
            short_name: method.name.clone(),
            lines: method.lines,
        });
    }

    for attr in cls
        .class_attributes
        .iter()
        .chain(cls.instance_attributes.iter())
    {
        if method_names.contains(&attr.name) {
            continue;
        }
        let sym = format!("{cls_path}.{}", attr.name);
        out.push(ChangeObjectEntry {
            id: format!("{prefix}.{sym}"),
            kind: "attribute",
            file_path: m.file_path.clone(),
            file_stem: file_stem.to_string(),
            symbol_path: sym,
            short_name: attr.name.clone(),
            lines: [attr.line, attr.line],
        });
    }

    for nested in &cls.nested_classes {
        index_class_objects_recursive(nested, m, prefix, file_stem, &cls_path, out);
    }
}

fn resolve_change_object(
    raw_query: &str,
    project_root: &str,
    index: &[ChangeObjectEntry],
) -> Result<ChangeObjectEntry> {
    let q = raw_query.trim().trim_start_matches("./").replace('\\', "/");

    let cands: Vec<&ChangeObjectEntry> = if let Some((file_part, sym_part)) =
        crate::lang::split_target_file_and_symbol(&q)
    {
        let fp_rel = crate::lang::relativize_selector_path_to_root(file_part, project_root);
        let fp = fp_rel.as_str();
        let sp = sym_part.trim();
        let file_matches: Vec<&ChangeObjectEntry> = index
            .iter()
            .filter(|it| {
                it.file_path == fp
                    || it.file_path.ends_with(&format!("/{fp}"))
                    || it.file_stem == fp.trim_end_matches(".py").trim_end_matches(".pyi")
            })
            .collect();
        let exact_sp: Vec<&ChangeObjectEntry> = file_matches
            .iter()
            .copied()
            .filter(|it| it.symbol_path == sp)
            .collect();
        if !exact_sp.is_empty() {
            exact_sp
        } else {
            file_matches
                .into_iter()
                .filter(|it| dotted_ends_with(&it.symbol_path, sp))
                .collect()
        }
    } else {
        let q_rel = crate::lang::relativize_selector_path_to_root(&q, project_root);
        let q_dotted = q_rel
            .replace(".py.", ".")
            .replace(".pyi.", ".")
            .replace('/', ".");
        let tier1: Vec<&ChangeObjectEntry> = index.iter().filter(|it| it.id == q_dotted).collect();
        if !tier1.is_empty() {
            tier1
        } else {
            index
                .iter()
                .filter(|it| {
                    it.symbol_path == q_dotted
                        || format!("{}.{}", it.file_stem, it.symbol_path) == q_dotted
                        || dotted_ends_with(&it.id, &q_dotted)
                })
                .collect()
        }
    };

    // Merge `@overload` / `@property`+`@setter` / multi-branch entries of the same `(file_path, id, kind)` into one spanning `[min_start, max_end]`!
    if cands.is_empty() {
        let lower_q = raw_query.to_lowercase();
        let tail_q = lower_q.rsplit(['.', ':', '/']).next().unwrap_or(&lower_q);
        let mut suggestions = BTreeSet::new();
        for it in index {
            if it.short_name.to_lowercase().contains(&lower_q)
                || it.id.to_lowercase().contains(&lower_q)
                || (tail_q.len() >= 3 && it.short_name.to_lowercase().contains(tail_q))
            {
                suggestions.insert(it.id.clone());
                if suggestions.len() >= 6 {
                    break;
                }
            }
        }
        if suggestions.is_empty() {
            bail!("Object `{raw_query}` not found in project");
        }
        let list: Vec<String> = suggestions.into_iter().collect();
        bail!(
            "Object `{raw_query}` not found in project. Similar objects: {}",
            list.join(", ")
        );
    }

    let mut grouped: Vec<ChangeObjectEntry> = Vec::new();
    for c in cands {
        if let Some(existing) = grouped
            .iter_mut()
            .find(|g| g.file_path == c.file_path && g.id == c.id && g.kind == c.kind)
        {
            existing.lines[0] = existing.lines[0].min(c.lines[0]);
            existing.lines[1] = existing.lines[1].max(c.lines[1]);
        } else {
            grouped.push(c.clone());
        }
    }

    if grouped.len() == 1 {
        return Ok(grouped.remove(0));
    }

    let mut msg = format!(
        "Ambiguous object `{raw_query}` matches {} objects; specify a qualified name:\n",
        grouped.len()
    );
    for (i, g) in grouped.iter().take(15).enumerate() {
        msg.push_str(&format!(
            "  {}. {} [{}] ({}:{}-{})\n",
            i + 1,
            g.id,
            g.kind,
            g.file_path,
            g.lines[0],
            g.lines[1]
        ));
    }
    bail!("{}", msg.trim_end());
}

fn dotted_ends_with(haystack: &str, suffix: &str) -> bool {
    if haystack == suffix {
        return true;
    }
    if haystack.len() > suffix.len() && haystack.ends_with(suffix) {
        return haystack.as_bytes()[haystack.len() - suffix.len() - 1] == b'.';
    }
    false
}

/// Ensures a `<module>` top-level edit does not slice into any function, class, or decorated definition!
fn verify_no_object_overlap_in_module_edit(
    source: &str,
    rel_file: &str,
    start_line: usize,
    end_line: usize,
) -> Result<()> {
    let (tree, _) = parse_tree_for_analysis(source)?;
    let root = tree.root_node();
    let mut cursor = root.walk();
    for child in root.named_children(&mut cursor) {
        let def_opt = match child.kind() {
            "function_definition" | "class_definition" => Some((child, child)),
            "decorated_definition" => child.child_by_field_name("definition").map(|d| (child, d)),
            _ => None,
        };
        if let Some((outer, def)) = def_opt {
            let ds = outer.start_position().row + 1;
            let de = outer.end_position().row + 1;
            if start_line <= de && end_line >= ds {
                let name = def
                    .child_by_field_name("name")
                    .map(|n| source[n.byte_range()].trim())
                    .unwrap_or("<object>");
                bail!(
                    "Lines L{start_line}-L{end_line} in `{rel_file}` overlap object `{name}` ( @{ds}-{de} ). When modifying a class or function, you must explicitly specify its object name as `target`."
                );
            }
        }
    }
    Ok(())
}

/// Expands `[obj_start, obj_end]` when editing a multiline variable/attribute assignment (`CONFIG = {\n...\n}`).
fn expand_var_stmt_end_if_needed(source: &str, obj_start: usize, obj_end: usize) -> usize {
    if obj_start != obj_end {
        return obj_end;
    }
    let Ok((tree, _)) = parse_tree_for_analysis(source) else {
        return obj_end;
    };
    let mut stack = vec![tree.root_node()];
    let mut best_end = obj_end;
    while let Some(node) = stack.pop() {
        let ns = node.start_position().row + 1;
        let ne = node.end_position().row + 1;
        if matches!(
            node.kind(),
            "expression_statement" | "assignment" | "type_alias_statement"
        ) && ns == obj_start
        {
            best_end = best_end.max(ne);
        }
        if ns <= obj_start && ne >= obj_start {
            let mut c = node.walk();
            for child in node.named_children(&mut c) {
                stack.push(child);
            }
        }
    }
    best_end
}

fn inspect_class_body_indent_and_pass(
    source: &str,
    cls_lines: [usize; 2],
) -> (usize, Option<usize>) {
    let all_lines: Vec<&str> = source.lines().collect();
    let mut cls_header_indent = 0usize;
    for ln in cls_lines[0]..=cls_lines[1].min(all_lines.len()) {
        let l = all_lines[ln - 1];
        if l.trim_start().starts_with("class ") {
            cls_header_indent = l.len() - l.trim_start().len();
            break;
        }
    }

    let Ok((tree, _)) = parse_tree_for_analysis(source) else {
        return (cls_header_indent + 4, None);
    };

    if let Some(body) = find_class_body_at_span(tree.root_node(), cls_lines) {
        let mut c = body.walk();
        let stmts: Vec<Node> = body
            .named_children(&mut c)
            .filter(|n| n.kind() != "comment")
            .collect();
        if let Some(first) = stmts.first() {
            let row = first.start_position().row;
            let indent = all_lines
                .get(row)
                .map(|l| l.len() - l.trim_start().len())
                .unwrap_or(cls_header_indent + 4);
            let only_pass = if stmts.len() == 1 && first.kind() == "pass_statement" {
                Some(row + 1)
            } else {
                None
            };
            return (indent, only_pass);
        }
    }

    (cls_header_indent + 4, None)
}

fn find_class_body_at_span<'a>(root: Node<'a>, cls_lines: [usize; 2]) -> Option<Node<'a>> {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "decorated_definition" => {
                if node.start_position().row + 1 == cls_lines[0]
                    && let Some(def) = node.child_by_field_name("definition")
                    && def.kind() == "class_definition"
                {
                    return def.child_by_field_name("body");
                }
            }
            "class_definition" if node.start_position().row + 1 == cls_lines[0] => {
                return node.child_by_field_name("body");
            }
            _ => {}
        }
        let mut c = node.walk();
        for child in node.named_children(&mut c) {
            stack.push(child);
        }
    }
    None
}

fn align_added_block_indent(raw_code: &str, target_indent: usize) -> String {
    let lines: Vec<&str> = raw_code.lines().collect();
    let min_existing = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);

    if target_indent == 0 || min_existing >= target_indent {
        return lines.join("\n");
    }

    let pad = " ".repeat(target_indent - min_existing);
    lines
        .into_iter()
        .map(|l| {
            if l.trim().is_empty() {
                String::new()
            } else {
                format!("{pad}{l}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn maybe_inject_ah_import(file_src: &str, newly_written_fragment: &str) -> String {
    let uses_ah = newly_written_fragment.contains("@ah(")
        || newly_written_fragment.contains("ah(\"")
        || newly_written_fragment.contains("ah('");
    if !uses_ah {
        return file_src.to_string();
    }
    if file_src.contains("from auto_house import")
        || file_src.contains("import auto_house")
        || file_src.contains("from auto_handle_py import")
        || file_src.contains("import auto_handle_py")
    {
        return file_src.to_string();
    }

    let lines: Vec<&str> = file_src.lines().collect();
    let mut insert_idx = 0usize;
    while insert_idx < lines.len() {
        let t = lines[insert_idx].trim();
        if t.starts_with("#!") || t.starts_with("# -*-") || t.starts_with("# coding") {
            insert_idx += 1;
        } else {
            break;
        }
    }

    // Advance past any leading module docstring and all `from __future__ import ...` statements
    // ( including parenthesized multi-line `__future__` imports and intervening blank/comment lines )
    // so `from auto_house import ah` never triggers Python `SyntaxError` / Ruff `F404`!
    if let Ok((tree, _)) = crate::parser::parse_tree_for_analysis(file_src) {
        let root = tree.root_node();
        let mut cursor = root.walk();
        let mut saw_docstring = false;
        for child in root.named_children(&mut cursor) {
            match child.kind() {
                "comment" => {
                    insert_idx = insert_idx.max(child.end_position().row + 1);
                }
                "expression_statement" if !saw_docstring => {
                    let is_doc = child
                        .named_child(0)
                        .is_some_and(|inner| inner.kind() == "string");
                    if is_doc {
                        saw_docstring = true;
                        insert_idx = insert_idx.max(child.end_position().row + 1);
                    } else {
                        break;
                    }
                }
                "future_import_statement" => {
                    insert_idx = insert_idx.max(child.end_position().row + 1);
                }
                _ => break,
            }
        }
    }
    insert_idx = insert_idx.min(lines.len());

    let mut out = Vec::with_capacity(lines.len() + 2);
    out.extend(lines[..insert_idx].iter().copied());
    out.push("from auto_house import ah");
    out.extend(lines[insert_idx..].iter().copied());
    let mut s = out.join("\n");
    s.push('\n');
    s
}

fn build_module_header_and_body(summary: Option<&str>, code: Option<&str>) -> String {
    let body = code.unwrap_or("").trim();
    let mut out = String::new();

    let body_already_imports_ah = body.contains("from auto_house import")
        || body.contains("import auto_house")
        || body.contains("from auto_handle_py import")
        || body.contains("import auto_handle_py");
    let body_uses_ah = body.contains("@ah(") || body.contains("ah(\"") || body.contains("ah('");

    if let Some(s) = summary.map(str::trim).filter(|s| !s.is_empty()) {
        if !body_already_imports_ah {
            out.push_str("from auto_house import ah\n\n");
        }
        let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
        let _ = writeln!(out, "ah(\"{escaped}\")");
    } else if body_uses_ah && !body_already_imports_ah {
        out.push_str("from auto_house import ah\n");
    }

    if !body.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(body);
        out.push('\n');
    }

    out
}

fn validate_summary_text(s: &str) -> Result<()> {
    if s.contains('\n') || s.contains('\r') {
        bail!("ah() summary must be single-line (newlines are forbidden)");
    }
    if s.trim().is_empty() {
        bail!("ah() summary cannot be empty");
    }
    let cnt = s.chars().count();
    if cnt > AH_MAX_SUMMARY_CHARS {
        bail!("ah() summary exceeds {AH_MAX_SUMMARY_CHARS} characters (got {cnt} chars): {s:?}");
    }
    Ok(())
}

fn first_n_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn last_n_chars(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        chars.into_iter().collect()
    } else {
        chars[chars.len() - n..].iter().collect()
    }
}

fn to_kebab_name(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('-');
            prev_sep = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "autohouse-app".to_string()
    } else {
        trimmed.to_string()
    }
}

fn to_python_pkg_ident(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            if out.is_empty() && ch.is_ascii_digit() {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "app".to_string()
    } else {
        trimmed.to_string()
    }
}

fn invalidate_project_cache(project_root: &Path, cache: &Mutex<MemoryCache>) {
    if let Ok(mut guard) = cache.lock() {
        let empty = HashSet::new();
        guard.prune_deleted_under_root(project_root, &empty);
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Exact Line-Level LCS Unified Diff Builder (for CLI `-c` and MCP App Red/Green UI)
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawDiffOp {
    Equal(usize, usize), // (old_idx, new_idx) 0-based
    Delete(usize),       // old_idx
    Insert(usize),       // new_idx
}

pub fn compute_unified_diff(
    old_src: &str,
    new_src: &str,
    rel_file: &str,
    context_lines: usize,
) -> (usize, usize, Vec<DiffHunk>, String) {
    let old_lines: Vec<&str> = if old_src.is_empty() {
        Vec::new()
    } else {
        old_src.lines().collect()
    };
    let new_lines: Vec<&str> = if new_src.is_empty() {
        Vec::new()
    } else {
        new_src.lines().collect()
    };

    // Trim matching prefix & suffix first so diffing even a 25,000-line file runs in < 1ms and tiny memory!
    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }

    let mut old_end = old_lines.len();
    let mut new_end = new_lines.len();
    while old_end > prefix && new_end > prefix && old_lines[old_end - 1] == new_lines[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }

    let mut ops = Vec::with_capacity(old_lines.len().max(new_lines.len()) + 16);
    for i in 0..prefix {
        ops.push(RawDiffOp::Equal(i, i));
    }

    let mid_old = &old_lines[prefix..old_end];
    let mid_new = &new_lines[prefix..new_end];

    if mid_old.len().saturating_mul(mid_new.len()) <= 4_000_000 {
        // Exact DP LCS on the changed middle window
        let m = mid_old.len();
        let n = mid_new.len();
        let stride = n + 1;
        let mut dp = vec![0u32; (m + 1) * stride];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i * stride + j] = if mid_old[i] == mid_new[j] {
                    dp[(i + 1) * stride + (j + 1)] + 1
                } else {
                    dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
                };
            }
        }
        let mut i = 0usize;
        let mut j = 0usize;
        while i < m && j < n {
            if mid_old[i] == mid_new[j] {
                ops.push(RawDiffOp::Equal(prefix + i, prefix + j));
                i += 1;
                j += 1;
            } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
                ops.push(RawDiffOp::Delete(prefix + i));
                i += 1;
            } else {
                ops.push(RawDiffOp::Insert(prefix + j));
                j += 1;
            }
        }
        while i < m {
            ops.push(RawDiffOp::Delete(prefix + i));
            i += 1;
        }
        while j < n {
            ops.push(RawDiffOp::Insert(prefix + j));
            j += 1;
        }
    } else {
        for i in 0..mid_old.len() {
            ops.push(RawDiffOp::Delete(prefix + i));
        }
        for j in 0..mid_new.len() {
            ops.push(RawDiffOp::Insert(prefix + j));
        }
    }

    let suffix_len = old_lines.len() - old_end;
    for k in 0..suffix_len {
        ops.push(RawDiffOp::Equal(old_end + k, new_end + k));
    }

    let mut added_total = 0usize;
    let mut removed_total = 0usize;
    let mut change_indices = Vec::new();
    for (idx, op) in ops.iter().enumerate() {
        match op {
            RawDiffOp::Insert(_) => {
                added_total += 1;
                change_indices.push(idx);
            }
            RawDiffOp::Delete(_) => {
                removed_total += 1;
                change_indices.push(idx);
            }
            RawDiffOp::Equal(_, _) => {}
        }
    }

    if change_indices.is_empty() {
        return (0, 0, Vec::new(), String::new());
    }

    // Group changes into hunks with `context_lines` padding
    let mut hunk_ranges: Vec<(usize, usize)> = Vec::new();
    for &ci in &change_indices {
        let s = ci.saturating_sub(context_lines);
        let e = (ci + context_lines + 1).min(ops.len());
        if let Some(last) = hunk_ranges.last_mut()
            && s <= last.1
        {
            last.1 = last.1.max(e);
        } else {
            hunk_ranges.push((s, e));
        }
    }

    let mut hunks = Vec::with_capacity(hunk_ranges.len());
    let mut udiff = String::new();
    let _ = writeln!(udiff, "--- a/{rel_file}");
    let _ = writeln!(udiff, "+++ b/{rel_file}");

    for (hs, he) in hunk_ranges {
        let mut old_start = 0usize;
        let mut old_cnt = 0usize;
        let mut new_start = 0usize;
        let mut new_cnt = 0usize;
        let mut lines = Vec::with_capacity(he - hs);

        for op in &ops[hs..he] {
            match *op {
                RawDiffOp::Equal(oi, ni) => {
                    if old_start == 0 {
                        old_start = oi + 1;
                    }
                    if new_start == 0 {
                        new_start = ni + 1;
                    }
                    old_cnt += 1;
                    new_cnt += 1;
                    lines.push(DiffLine {
                        kind: "context".to_string(),
                        old_line: Some(oi + 1),
                        new_line: Some(ni + 1),
                        content: old_lines[oi].to_string(),
                    });
                }
                RawDiffOp::Delete(oi) => {
                    if old_start == 0 {
                        old_start = oi + 1;
                    }
                    old_cnt += 1;
                    lines.push(DiffLine {
                        kind: "del".to_string(),
                        old_line: Some(oi + 1),
                        new_line: None,
                        content: old_lines[oi].to_string(),
                    });
                }
                RawDiffOp::Insert(ni) => {
                    if new_start == 0 {
                        new_start = ni + 1;
                    }
                    new_cnt += 1;
                    lines.push(DiffLine {
                        kind: "add".to_string(),
                        old_line: None,
                        new_line: Some(ni + 1),
                        content: new_lines[ni].to_string(),
                    });
                }
            }
        }

        if old_start == 0 {
            old_start = if old_lines.is_empty() { 0 } else { 1 };
        }
        if new_start == 0 {
            new_start = if new_lines.is_empty() { 0 } else { 1 };
        }

        let header = format!("@@ -{old_start},{old_cnt} +{new_start},{new_cnt} @@");
        let _ = writeln!(udiff, "{header}");
        for dl in &lines {
            let sigil = match dl.kind.as_str() {
                "add" => '+',
                "del" => '-',
                _ => ' ',
            };
            let _ = writeln!(udiff, "{sigil}{}", dl.content);
        }

        hunks.push(DiffHunk { header, lines });
    }

    (
        added_total,
        removed_total,
        hunks,
        udiff.trim_end().to_string(),
    )
}
