use std::collections::BTreeSet;
use std::collections::hash_map::RandomState;
use std::env;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::cache::runtime_dir;
use crate::daemon::{flush_daemon_cache_if_running, stop_daemon};
use crate::history::{list_rounds, persistent_data_dir};
use crate::lang::{
    InstalledPackRecord, autohouse_home_dir, clean_win_verbatim_path, configured_github_repo,
    default_user_autohouse_home_dir, find_supported_pack, has_isolated_home_override,
    is_pack_installed, load_installed_pack_record, packs_dir, supported_language_packs,
    user_home_dir,
};
use crate::model::{
    ExtensionsCatalogReport, LanguageCatalogEntry, LanguageInstallReport, PluginCatalogEntry,
    PurgeReport, UpgradeReport,
};
use crate::plugin::{PLUGIN_DIR_NAME, install_plugin, resolve_antigravity_plugins_root};

const EMBEDDED_PYTHON_INIT_PY: &str = include_str!("../python/src/auto_house/__init__.py");
const EMBEDDED_LICENSE_TXT: &str = include_str!("../LICENSE");

const SUPPORTED_HOSTS: &[(&str, &str, &str)] = &[(
    "antigravity",
    "Google Antigravity",
    "1-to-1 MCP tools, MON Console with conversation-tagged history, full turn & read/edit gates, inline diff/guardrail cards, and dynamic AGENTS.md",
)];

/// Deferred binary self-removal step executed immediately after `main()` flushes stdout.
#[derive(Debug, Clone)]
pub enum PendingBinarySelfDelete {
    HomebrewUninstall {
        exe_path: PathBuf,
    },
    UnixUnlink {
        exe_path: PathBuf,
        home_dir: PathBuf,
    },
    WindowsDetached {
        exe_path: PathBuf,
        home_dir: PathBuf,
    },
}

impl PendingBinarySelfDelete {
    pub fn finalize(self) {
        match self {
            Self::HomebrewUninstall { exe_path } => {
                let ok = Command::new("brew")
                    .args(["uninstall", "--force", "auto-house"])
                    .status()
                    .is_ok_and(|s| s.success());
                if !ok {
                    let _ = fs::remove_file(&exe_path);
                }
            }
            Self::UnixUnlink { exe_path, home_dir } => {
                let _ = fs::remove_file(&exe_path);
                if let Some(parent) = exe_path.parent()
                    && parent.starts_with(&home_dir)
                {
                    let _ = fs::remove_dir(parent);
                }
                let _ = fs::remove_dir_all(&home_dir);
            }
            Self::WindowsDetached { exe_path, home_dir } => {
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                    const DETACHED_PROCESS: u32 = 0x0000_0008;
                    let exe_s = clean_win_verbatim_path(&exe_path);
                    let home_s = clean_win_verbatim_path(&home_dir);
                    let _ = Command::new("cmd.exe")
                        .arg("/D")
                        .arg("/C")
                        .raw_arg(
                            "ping 127.0.0.1 -n 2 > nul & del /F /Q \"%AH_PURGE_EXE%\" > nul 2>&1 & rmdir /S /Q \"%AH_PURGE_HOME%\" > nul 2>&1",
                        )
                        .env("AH_PURGE_EXE", &exe_s)
                        .env("AH_PURGE_HOME", &home_s)
                        .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
                        .spawn();
                }
                #[cfg(not(windows))]
                {
                    let _ = fs::remove_file(&exe_path);
                    let _ = fs::remove_dir_all(&home_dir);
                }
            }
        }
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn python_wheel_filename(version: &str) -> String {
    format!("auto_house-{version}-py3-none-any.whl")
}

/// Synthesizes a 100% PEP 427 compliant pure-Python `.whl` archive directly in memory
/// from the compiled-in `python/src/auto_house/__init__.py` source ( zero external crates or network needed ).
pub fn synthesize_python_runtime_wheel() -> Vec<u8> {
    let ver = crate::python::PYTHON_PACK_VERSION;
    let dist_info = format!("auto_house-{ver}.dist-info");

    let init_bytes = EMBEDDED_PYTHON_INIT_PY.as_bytes();
    let py_typed_bytes: &[u8] = b"";
    let metadata = format!(
        "Metadata-Version: 2.1\n\
Name: auto-house\n\
Version: {ver}\n\
Summary: AutoHouse Python @ah structural annotation and zero-overhead runtime metadata helpers.\n\
License: LicenseRef-MITNC-1.1\n\
Requires-Python: >=3.10\n\n\
AutoHouse Python `@ah` structural annotation and runtime metadata helpers ( `from auto_house import ah` ).\n"
    );
    let wheel_meta = format!(
        "Wheel-Version: 1.0\n\
Generator: auto-house ({ver})\n\
Root-Is-Purelib: true\n\
Tag: py3-none-any\n"
    );

    let files_before_record: Vec<(String, Vec<u8>)> = vec![
        ("auto_house/__init__.py".to_string(), init_bytes.to_vec()),
        ("auto_house/py.typed".to_string(), py_typed_bytes.to_vec()),
        (
            format!("{dist_info}/LICENSE"),
            EMBEDDED_LICENSE_TXT.as_bytes().to_vec(),
        ),
        (format!("{dist_info}/METADATA"), metadata.into_bytes()),
        (format!("{dist_info}/WHEEL"), wheel_meta.into_bytes()),
    ];

    let mut record = String::new();
    for (rel_path, content) in &files_before_record {
        let mut hasher = Sha256::new();
        hasher.update(content);
        let digest = hasher.finalize();
        let b64 = base64url_nopad(&digest);
        record.push_str(&format!("{rel_path},sha256={b64},{}\n", content.len()));
    }
    let record_path = format!("{dist_info}/RECORD");
    record.push_str(&format!("{record_path},,\n"));

    let mut all_entries = files_before_record;
    all_entries.push((record_path, record.into_bytes()));

    build_stored_zip(&all_entries)
}

fn base64url_nopad(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((bytes.len() * 4).div_ceil(3));
    let mut i = 0;
    while i + 3 <= bytes.len() {
        let n = ((bytes[i] as u32) << 16) | ((bytes[i + 1] as u32) << 8) | (bytes[i + 2] as u32);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(TABLE[(n & 0x3f) as usize] as char);
        i += 3;
    }
    let rem = bytes.len() - i;
    if rem == 1 {
        let n = (bytes[i] as u32) << 16;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
    } else if rem == 2 {
        let n = ((bytes[i] as u32) << 16) | ((bytes[i + 1] as u32) << 8);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
    }
    out
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn build_stored_zip(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    // Valid MS-DOS date 2026-01-01 (`(46 << 9) | (1 << 5) | 1 = 0x5c21`), time `0x0000`
    const DOS_TIME: u16 = 0x0000;
    const DOS_DATE: u16 = 0x5c21;
    const FLAGS_UTF8: u16 = 0x0800;

    let mut out = Vec::with_capacity(4096);
    let mut central_dir = Vec::with_capacity(512);

    for (name, data) in entries {
        let local_offset = out.len() as u32;
        let crc = crc32_ieee(data);
        let size = data.len() as u32;
        let name_bytes = name.as_bytes();
        let name_len = name_bytes.len() as u16;

        // Local file header
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&FLAGS_UTF8.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&DOS_TIME.to_le_bytes());
        out.extend_from_slice(&DOS_DATE.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory header
        central_dir.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central_dir.extend_from_slice(&((3u16 << 8) | 20u16).to_le_bytes());
        central_dir.extend_from_slice(&20u16.to_le_bytes());
        central_dir.extend_from_slice(&FLAGS_UTF8.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&DOS_TIME.to_le_bytes());
        central_dir.extend_from_slice(&DOS_DATE.to_le_bytes());
        central_dir.extend_from_slice(&crc.to_le_bytes());
        central_dir.extend_from_slice(&size.to_le_bytes());
        central_dir.extend_from_slice(&size.to_le_bytes());
        central_dir.extend_from_slice(&name_len.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&(0o100644u32 << 16).to_le_bytes());
        central_dir.extend_from_slice(&local_offset.to_le_bytes());
        central_dir.extend_from_slice(name_bytes);
    }

    let cd_offset = out.len() as u32;
    let cd_size = central_dir.len() as u32;
    let count = entries.len() as u16;
    out.extend_from_slice(&central_dir);

    // End of central directory record
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());

    out
}

/// Fast non-spawning filesystem scan of Python interpreter candidates in scope ( safe for 3s UI polling ).
pub fn discover_python_interpreters_fast(scope_path: Option<&Path>) -> Vec<String> {
    if let Ok(override_bin) = env::var("AH_PYTHON_BIN") {
        let trimmed = override_bin.trim();
        if trimmed.eq_ignore_ascii_case("skip") || trimmed.eq_ignore_ascii_case("none") {
            return Vec::new();
        }
        if !trimmed.is_empty() {
            let p = Path::new(trimmed);
            if p.is_file() {
                let abs = normalize_python_exe_preserving_symlink(p);
                return vec![clean_win_verbatim_path(&abs)];
            }
            return vec![trimmed.to_string()];
        }
    }

    let mut seen_env_dirs = BTreeSet::new();
    let mut results = Vec::new();
    let mut push_candidate = |p: PathBuf| {
        if !p.is_file() {
            return;
        }
        let abs = normalize_python_exe_preserving_symlink(&p);
        let env_dir_key = abs
            .parent()
            .map(clean_win_verbatim_path)
            .unwrap_or_else(|| clean_win_verbatim_path(&abs));
        if seen_env_dirs.insert(env_dir_key) {
            results.push(clean_win_verbatim_path(&abs));
        }
    };

    // 1. Explicit scope path ( direct python binary, venv root, or project dir with `.venv`/`venv` )
    if let Some(sp) = scope_path {
        if sp.is_file() {
            push_candidate(sp.to_path_buf());
        } else if sp.is_dir() {
            for cand in venv_python_candidates_in_dir(sp) {
                push_candidate(cand);
            }
            for sub in [".venv", "venv"] {
                for cand in venv_python_candidates_in_dir(&sp.join(sub)) {
                    push_candidate(cand);
                }
            }
        }
    }

    // 2. Current working directory `.venv` / `venv`
    if let Ok(cwd) = env::current_dir() {
        for sub in [".venv", "venv"] {
            for cand in venv_python_candidates_in_dir(&cwd.join(sub)) {
                push_candidate(cand);
            }
        }
    }

    // 3. Active `VIRTUAL_ENV` and `CONDA_PREFIX`
    for env_key in ["VIRTUAL_ENV", "CONDA_PREFIX"] {
        if let Ok(val) = env::var(env_key)
            && !val.trim().is_empty()
        {
            for cand in venv_python_candidates_in_dir(Path::new(val.trim())) {
                push_candidate(cand);
            }
        }
    }

    // 4. Recent tracked AutoHouse project roots containing `.venv` / `venv` ( only when an explicit scope_path is requested )
    if scope_path.is_some() {
        for r in list_rounds().rounds.iter().take(4) {
            if !r.project_root.is_empty() {
                let root = Path::new(&r.project_root);
                for sub in [".venv", "venv"] {
                    for cand in venv_python_candidates_in_dir(&root.join(sub)) {
                        push_candidate(cand);
                    }
                }
            }
        }
    }

    // 5. Primary `python3` / `python` on `PATH`
    if let Some(path_os) = env::var_os("PATH") {
        let bin_names: &[&str] = if cfg!(windows) {
            &["python.exe", "python3.exe"]
        } else {
            &["python3", "python"]
        };
        let mut system_stub: Option<PathBuf> = None;
        let mut found_non_stub = false;
        for dir in env::split_paths(&path_os) {
            for name in bin_names {
                let cand = dir.join(name);
                if cand.is_file() {
                    let s = cand.to_string_lossy();
                    if cfg!(target_os = "macos")
                        && (s == "/usr/bin/python3" || s == "/usr/bin/python")
                    {
                        if system_stub.is_none() {
                            system_stub = Some(cand);
                        }
                        continue;
                    }
                    // Skip Windows Store App Execution Alias 0-byte stubs (`WindowsApps\python*.exe`)
                    if cfg!(windows)
                        && s.contains("WindowsApps")
                        && fs::metadata(&cand).map(|m| m.len()).unwrap_or(0) == 0
                    {
                        continue;
                    }
                    push_candidate(cand);
                    found_non_stub = true;
                    break;
                }
            }
            if found_non_stub {
                break;
            }
        }
        if !found_non_stub && let Some(stub) = system_stub {
            push_candidate(stub);
        }
    }

    results
}

fn normalize_python_exe_preserving_symlink(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(p)
    };
    if let (Some(parent), Some(fname)) = (abs.parent(), abs.file_name()) {
        let canon_parent = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
        return canon_parent.join(fname);
    }
    abs
}

fn venv_python_candidates_in_dir(dir: &Path) -> Vec<PathBuf> {
    if !dir.is_dir() {
        return Vec::new();
    }
    if cfg!(windows) {
        vec![
            dir.join("Scripts").join("python.exe"),
            dir.join("python.exe"),
        ]
    } else {
        vec![
            dir.join("bin").join("python3"),
            dir.join("bin").join("python"),
        ]
    }
}

fn verify_python_executable(py_exe: &str) -> bool {
    Command::new(py_exe)
        .args(["-c", "import sys; assert sys.version_info >= (3, 10)"])
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Installs the offline PEP 427 `auto_house-*.whl` directly into `py_exe` without PyPI access.
/// Supports standard `pip`, PEP 668 `--user`, `uv pip`, and a pure-stdlib `zipfile` + `sysconfig` fallback
/// ( covering `uv venv` environments that omit `pip` ).
fn inject_wheel_into_python(py_exe: &str, wheel_path: &Path) -> Result<()> {
    let whl_str = clean_win_verbatim_path(wheel_path);

    // 1. Standard `python -m pip` ( offline, zero dependencies )
    let pip_out = Command::new(py_exe)
        .args([
            "-m",
            "pip",
            "install",
            "--no-deps",
            "--force-reinstall",
            "--no-index",
            "--disable-pip-version-check",
            "--quiet",
            &whl_str,
        ])
        .output();

    let mut installed = false;
    if let Ok(ref out) = pip_out {
        if out.status.success() {
            installed = true;
        } else {
            let stderr = String::from_utf8_lossy(&out.stderr);
            if stderr.contains("externally-managed-environment")
                && let Ok(u_out) = Command::new(py_exe)
                    .args([
                        "-m",
                        "pip",
                        "install",
                        "--user",
                        "--no-deps",
                        "--force-reinstall",
                        "--no-index",
                        "--disable-pip-version-check",
                        "--quiet",
                        &whl_str,
                    ])
                    .output()
                && u_out.status.success()
            {
                installed = true;
            }
        }
    }

    // 2. Fallback to `uv pip` if available ( e.g. `uv venv` without `pip` )
    if !installed
        && let Ok(uv_out) = Command::new("uv")
            .args([
                "pip",
                "install",
                "--python",
                py_exe,
                "--no-deps",
                "--reinstall",
                "--offline",
                "--quiet",
                &whl_str,
            ])
            .output()
        && uv_out.status.success()
    {
        installed = true;
    }

    // 3. Universal pure-stdlib PEP 427 wheel extractor into `purelib` ( or `usersitepackages` )
    if !installed {
        let py_script = r#"
import os, shutil, site, sys, sysconfig, zipfile
whl = sys.argv[1]
targets = [sysconfig.get_path("purelib")]
try:
    targets.append(site.getusersitepackages())
except Exception:
    pass
installed = False
last_err = None
for dest in targets:
    if not dest:
        continue
    try:
        os.makedirs(dest, exist_ok=True)
        for entry in list(os.listdir(dest)):
            if entry == "auto_house" or (entry.startswith("auto_house-") and entry.endswith(".dist-info")):
                p = os.path.join(dest, entry)
                if os.path.isdir(p):
                    shutil.rmtree(p)
                else:
                    os.remove(p)
        with zipfile.ZipFile(whl, "r") as zf:
            zf.extractall(dest)
        installed = True
        break
    except Exception as exc:
        last_err = exc
if not installed:
    raise RuntimeError(f"Failed to extract wheel into site-packages: {last_err}")
"#;
        let std_out = Command::new(py_exe)
            .args(["-c", py_script, &whl_str])
            .output()
            .with_context(|| format!("Failed to invoke Python interpreter `{py_exe}`"))?;
        if !std_out.status.success() {
            bail!(
                "Failed to install `auto-house` wheel into `{py_exe}`: {}",
                String::from_utf8_lossy(&std_out.stderr).trim()
            );
        }
    }

    // 4. Verify runtime import
    let check = Command::new(py_exe)
        .args([
            "-c",
            "from auto_house import ah; assert ah('ok').summary == 'ok'",
        ])
        .output()
        .with_context(|| format!("Failed to verify `auto_house` import in `{py_exe}`"))?;
    if !check.status.success() {
        bail!(
            "Installed `auto-house` into `{py_exe}`, but `from auto_house import ah` verification failed: {}",
            String::from_utf8_lossy(&check.stderr).trim()
        );
    }

    Ok(())
}

fn uninject_wheel_from_python(py_exe: &str) -> bool {
    if !Path::new(py_exe).is_file() && Command::new(py_exe).arg("--version").output().is_err() {
        return false;
    }

    let mut removed_any = false;
    if let Ok(out) = Command::new(py_exe)
        .args(["-m", "pip", "uninstall", "-y", "--quiet", "auto-house"])
        .output()
        && out.status.success()
    {
        removed_any = true;
    }

    let cleanup_script = r#"
import os, shutil, site, sysconfig
dirs = [sysconfig.get_path("purelib")]
try:
    dirs.append(site.getusersitepackages())
except Exception:
    pass
removed = False
for d in dirs:
    if not d or not os.path.isdir(d):
        continue
    for entry in list(os.listdir(d)):
        if entry == "auto_house" or (entry.startswith("auto_house-") and entry.endswith(".dist-info")):
            p = os.path.join(d, entry)
            try:
                if os.path.isdir(p):
                    shutil.rmtree(p)
                else:
                    os.remove(p)
                removed = True
            except Exception:
                pass
print("1" if removed else "0")
"#;
    if let Ok(out) = Command::new(py_exe).args(["-c", cleanup_script]).output()
        && out.status.success()
        && String::from_utf8_lossy(&out.stdout).trim() == "1"
    {
        removed_any = true;
    }

    removed_any
}

/// Silently ensures `<project_root>/.venv` ( or `venv` ) has the cached `auto_house` runtime wheel
/// whenever `py` language support is installed, keeping newly created virtualenvs PyPI-free.
pub fn auto_inject_cached_py_wheel_into_project_venv(project_root: &Path) {
    if env::var("AH_SKIP_PYTHON_PIP").as_deref() == Ok("1") || !is_pack_installed("py") {
        return;
    }
    let Some(mut rec) = load_installed_pack_record("py") else {
        return;
    };
    let whl_name = rec
        .wheel_file
        .clone()
        .unwrap_or_else(|| python_wheel_filename(crate::python::PYTHON_PACK_VERSION));
    let whl_path = packs_dir().join("py").join(&whl_name);
    if !whl_path.is_file() {
        return;
    }

    let mut dirty = false;
    for sub in [".venv", "venv"] {
        for cand in venv_python_candidates_in_dir(&project_root.join(sub)) {
            if !cand.is_file() {
                continue;
            }
            let py_s = clean_win_verbatim_path(&cand);
            let already_ok = Command::new(&py_s)
                .args(["-c", "import auto_house"])
                .output()
                .is_ok_and(|o| o.status.success());
            if !already_ok
                && inject_wheel_into_python(&py_s, &whl_path).is_ok()
                && !rec.injected_interpreters.contains(&py_s)
            {
                rec.injected_interpreters.push(py_s);
                dirty = true;
            }
            break;
        }
    }

    if dirty {
        let _ = fs::write(
            packs_dir().join("py").join("pack.json"),
            serde_json::to_string_pretty(&rec).unwrap_or_default(),
        );
    }
}

#[cfg(windows)]
fn ps_escape_single_quoted(raw: &str) -> String {
    raw.replace('\'', "''")
}

fn try_fetch_url_bytes(url: &str) -> Option<Vec<u8>> {
    if env::var("AH_OFFLINE").as_deref() == Ok("1") {
        return None;
    }
    #[cfg(not(windows))]
    {
        let out = Command::new("curl")
            .args(["-fsSL", "--connect-timeout", "3", "--max-time", "8", url])
            .output()
            .ok()?;
        if out.status.success() && !out.stdout.is_empty() {
            return Some(out.stdout);
        }
        None
    }
    #[cfg(windows)]
    {
        let stage_dir = create_private_stage_dir("ah_dl").ok()?;
        let _guard = StageDirGuard(stage_dir.clone());
        let tmp = stage_dir.join("payload.bin");
        let tmp_s = ps_escape_single_quoted(&clean_win_verbatim_path(&tmp));
        let url_s = ps_escape_single_quoted(url);
        let ps = format!(
            "[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12; $ProgressPreference='SilentlyContinue'; Invoke-WebRequest -UseBasicParsing -TimeoutSec 8 -Uri '{url_s}' -OutFile '{tmp_s}'"
        );
        let ok = Command::new("powershell")
            .args(["-NoProfile", "-Command", &ps])
            .status()
            .is_ok_and(|s| s.success());
        let bytes = if ok { fs::read(&tmp).ok() } else { None };
        bytes.filter(|b| !b.is_empty())
    }
}

/// Installs or updates a language support pack (`ah -l <lang>`), injects its runtime package
/// into active toolchains in scope, and automatically refreshes any installed AI host plugins.
pub fn install_language_pack(
    code_or_alias: &str,
    scope_path: Option<&Path>,
    custom_plugins_root: Option<&Path>,
) -> Result<LanguageInstallReport> {
    let Some(pack) = find_supported_pack(code_or_alias) else {
        bail!("Unsupported language pack `{code_or_alias}` ( currently supported: `py` )");
    };

    let ver = pack.version.to_string();
    let pack_dir = packs_dir().join(pack.code);
    fs::create_dir_all(&pack_dir)
        .with_context(|| format!("Failed to create {}", pack_dir.display()))?;

    let mut source = "embedded".to_string();
    let standards_txt = pack.standards_markdown.to_string();
    let mut wheel_bytes = synthesize_python_runtime_wheel();

    if env::var("AH_OFFLINE").as_deref() != Ok("1")
        && let Some(repo) = configured_github_repo()
    {
        let whl_name = python_wheel_filename(&ver);
        let whl_url = format!("https://github.com/{repo}/releases/download/v{ver}/{whl_name}");
        let whl_sum_url = format!("{whl_url}.sha256");

        if let Some(raw_whl) = try_fetch_url_bytes(&whl_url)
            && raw_whl.starts_with(b"PK\x03\x04")
            && let Some(sum_bytes) = try_fetch_url_bytes(&whl_sum_url)
            && verify_sha256_manifest_bytes(&raw_whl, &sum_bytes).is_ok()
        {
            wheel_bytes = raw_whl;
            source = format!("github:{repo}");
        } else {
            source = format!("embedded ( fallback from github:{repo} )");
        }
    }

    fs::write(pack_dir.join("standards.md"), standards_txt.as_bytes())?;

    let mut wheel_path_out = None;
    let mut detected_interpreters = Vec::new();
    let mut injected_interpreters = Vec::new();
    let mut ruff_bin_out = None;
    let mut basedpyright_bin_out = None;
    let mut provisioned_checkers = Vec::new();
    let mut checker_warn_note: Option<String> = None;

    if pack.code == "py" {
        let whl_name = python_wheel_filename(&ver);
        let whl_path = pack_dir.join(&whl_name);
        fs::write(&whl_path, &wheel_bytes)?;
        wheel_path_out = Some(clean_win_verbatim_path(&whl_path));

        if env::var("AH_SKIP_PYTHON_PIP").as_deref() != Ok("1") {
            let candidates = discover_python_interpreters_fast(scope_path);
            for cand in candidates {
                if verify_python_executable(&cand) {
                    detected_interpreters.push(cand.clone());
                    if inject_wheel_into_python(&cand, &whl_path).is_ok() {
                        injected_interpreters.push(cand);
                    }
                }
            }

            let (prov, warn) =
                ensure_python_pack_checkers(&pack_dir, &whl_path, &detected_interpreters);
            provisioned_checkers = prov;
            checker_warn_note = warn;
        }

        ruff_bin_out =
            crate::tidy::locate_pack_or_system_checker("ruff").map(|p| clean_win_verbatim_path(&p));
        basedpyright_bin_out = crate::tidy::locate_pack_or_system_checker("basedpyright")
            .map(|p| clean_win_verbatim_path(&p));
    }

    // Merge previously injected interpreters from an existing record so `--purge py` remembers all of them
    let mut all_recorded_injected = injected_interpreters.clone();
    if let Some(prev) = load_installed_pack_record(pack.code) {
        for old_py in prev.injected_interpreters {
            if !all_recorded_injected.contains(&old_py) {
                all_recorded_injected.push(old_py);
            }
        }
    }

    let record = InstalledPackRecord {
        code: pack.code.to_string(),
        name: pack.name.to_string(),
        version: ver.clone(),
        installed_unix_ms: now_unix_ms(),
        source: source.clone(),
        wheel_file: if pack.code == "py" {
            Some(python_wheel_filename(&ver))
        } else {
            None
        },
        injected_interpreters: all_recorded_injected,
    };
    fs::write(
        pack_dir.join("pack.json"),
        serde_json::to_string_pretty(&record)?,
    )?;

    flush_daemon_cache_if_running();
    let synced_plugins = sync_installed_host_plugins(custom_plugins_root);

    let mut notes = Vec::new();
    if configured_github_repo().is_none() {
        notes.push(
            "GitHub repository slot is not bound yet; installed from built-in offline pack bundle."
                .to_string(),
        );
    }
    if let Some(w) = checker_warn_note {
        notes.push(w);
    }
    let note = (!notes.is_empty()).then(|| notes.join(" "));

    Ok(LanguageInstallReport {
        code: pack.code.to_string(),
        name: pack.name.to_string(),
        version: ver,
        pack_dir: clean_win_verbatim_path(&pack_dir),
        source,
        wheel_path: wheel_path_out,
        ruff_bin: ruff_bin_out,
        basedpyright_bin: basedpyright_bin_out,
        provisioned_checkers,
        detected_interpreters,
        injected_interpreters,
        synced_plugins,
        note,
    })
}

/// Ensures `ruff` and `basedpyright` are available on the machine ( in `PATH`, Zed IDE, or `~/.autohouse/packs/py/tools` ).
/// Any missing checker is automatically installed into the isolated `~/.autohouse/packs/py/tools` virtualenv
/// so it never pollutes the user's Python environment and is wiped cleanly by `ah --purge py`.
fn ensure_python_pack_checkers(
    pack_dir: &Path,
    whl_path: &Path,
    verified_pythons: &[String],
) -> (Vec<String>, Option<String>) {
    if env::var("AH_SKIP_PY_CHECKERS").as_deref() == Ok("1") {
        return (Vec::new(), None);
    }

    let mut missing = Vec::new();
    for tool in ["ruff", "basedpyright"] {
        if crate::tidy::locate_pack_or_system_checker(tool).is_none() {
            missing.push(tool);
        }
    }
    if missing.is_empty() {
        return (Vec::new(), None);
    }

    let tools_dir = pack_dir.join("tools");
    let bin_sub = if cfg!(windows) { "Scripts" } else { "bin" };
    let bin_dir = tools_dir.join(bin_sub);

    // Deterministic offline test shim mode (`AH_CHECKER_MOCK_INSTALL=1`)
    if env::var("AH_CHECKER_MOCK_INSTALL").as_deref() == Ok("1")
        && fs::create_dir_all(&bin_dir).is_ok()
    {
        let mut created = Vec::new();
        for &tool in &missing {
            let exe = if cfg!(windows) {
                format!("{tool}.exe")
            } else {
                tool.to_string()
            };
            let p = bin_dir.join(exe);
            let body = if cfg!(windows) {
                "@echo off\r\nexit /B 0\r\n"
            } else {
                "#!/bin/sh\nexit 0\n"
            };
            if fs::write(&p, body).is_ok() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if let Ok(meta) = fs::metadata(&p) {
                        let mut perms = meta.permissions();
                        perms.set_mode(0o755);
                        let _ = fs::set_permissions(&p, perms);
                    }
                }
                created.push(tool.to_string());
            }
        }
        return (created, None);
    }

    if env::var("AH_OFFLINE").as_deref() == Ok("1") {
        return (
            Vec::new(),
            Some(format!(
                "Skipped provisioning {} while offline ( run `ah -l py` online to auto-install ).",
                missing.join(" & ")
            )),
        );
    }

    let Some(host_py) = verified_pythons.first() else {
        return (
            Vec::new(),
            Some(format!(
                "No Python 3 interpreter found to provision isolated {} checkers.",
                missing.join(" & ")
            )),
        );
    };

    let py_exe_name = if cfg!(windows) {
        "python.exe"
    } else {
        "python3"
    };
    let mut tools_py = bin_dir.join(py_exe_name);
    if !tools_py.is_file() && cfg!(not(windows)) {
        let alt = bin_dir.join("python");
        if alt.is_file() {
            tools_py = alt;
        }
    }

    if !tools_py.is_file() {
        let venv_ok = Command::new(host_py)
            .args(["-m", "venv"])
            .arg(&tools_dir)
            .status()
            .is_ok_and(|s| s.success())
            || Command::new("uv")
                .args(["venv", "--python", host_py])
                .arg(&tools_dir)
                .status()
                .is_ok_and(|s| s.success());
        if !venv_ok {
            return (
                Vec::new(),
                Some(format!(
                    "Could not create isolated tools virtualenv at `{}` for {}.",
                    tools_dir.display(),
                    missing.join(" & ")
                )),
            );
        }
        if !tools_py.is_file() && cfg!(not(windows)) {
            let alt = bin_dir.join("python");
            if alt.is_file() {
                tools_py = alt;
            }
        }
    }

    let tools_py_str = clean_win_verbatim_path(&tools_py);
    let _ = inject_wheel_into_python(&tools_py_str, whl_path);

    let mut pip_args = vec![
        "-m",
        "pip",
        "install",
        "--upgrade",
        "--disable-pip-version-check",
        "--quiet",
    ];
    pip_args.extend_from_slice(&missing);
    let mut ok = Command::new(&tools_py_str)
        .args(&pip_args)
        .status()
        .is_ok_and(|s| s.success());

    if !ok {
        let mut uv_args = vec!["pip", "install", "--python", &tools_py_str, "--quiet"];
        uv_args.extend_from_slice(&missing);
        ok = Command::new("uv")
            .args(&uv_args)
            .status()
            .is_ok_and(|s| s.success());
    }

    let mut provisioned = Vec::new();
    for &tool in &missing {
        if crate::tidy::locate_pack_or_system_checker(tool).is_some() {
            provisioned.push(tool.to_string());
        }
    }

    if !ok || provisioned.len() < missing.len() {
        let still_missing: Vec<&str> = missing
            .into_iter()
            .filter(|t| !provisioned.iter().any(|p| p == t))
            .collect();
        return (
            provisioned,
            Some(format!(
                "Could not auto-download {} into `{}` ( check network connectivity and re-run `ah -l py` ).",
                still_missing.join(" & "),
                tools_dir.display()
            )),
        );
    }

    (provisioned, None)
}

pub fn sync_installed_host_plugins(custom_plugins_root: Option<&Path>) -> Vec<String> {
    let mut synced = Vec::new();
    if let Ok(plugins_root) = resolve_antigravity_plugins_root(custom_plugins_root) {
        let agy_dir = plugins_root.join(PLUGIN_DIR_NAME);
        if agy_dir.join("plugin.json").is_file()
            && install_plugin("antigravity", Some(&plugins_root)).is_ok()
        {
            synced.push("antigravity".to_string());
        }
    }
    synced
}

fn sync_installed_language_packs_via_exe(
    new_exe: &Path,
    custom_plugins_root: Option<&Path>,
) -> Vec<String> {
    let mut synced = Vec::new();
    let opt_plugins_root = resolve_antigravity_plugins_root(custom_plugins_root).ok();
    for pack in supported_language_packs() {
        if !is_pack_installed(pack.code) {
            continue;
        }
        let mut cmd = Command::new(new_exe);
        cmd.env("AH_OFFLINE", "1")
            .env("AH_SKIP_PY_CHECKERS", "1")
            .args(["-l", pack.code]);
        if let Some(ref p_root) = opt_plugins_root {
            cmd.arg("--plugin-dir").arg(p_root);
        }
        if cmd.output().is_ok_and(|o| o.status.success()) {
            synced.push(pack.code.to_string());
        }
    }
    synced
}

fn sync_installed_host_plugins_via_exe(
    new_exe: &Path,
    custom_plugins_root: Option<&Path>,
) -> Vec<String> {
    let mut synced = Vec::new();
    if let Ok(plugins_root) = resolve_antigravity_plugins_root(custom_plugins_root) {
        let agy_dir = plugins_root.join(PLUGIN_DIR_NAME);
        if agy_dir.join("plugin.json").is_file() {
            let mut cmd = Command::new(new_exe);
            cmd.args(["-p", "antigravity", "--plugin-dir"])
                .arg(&plugins_root);
            let ok = cmd.output().is_ok_and(|o| o.status.success());
            if ok || install_plugin("antigravity", Some(&plugins_root)).is_ok() {
                synced.push("antigravity".to_string());
            }
        }
    }
    synced
}

pub fn extensions_catalog_report(custom_plugins_root: Option<&Path>) -> ExtensionsCatalogReport {
    let ver = env!("CARGO_PKG_VERSION").to_string();
    let home = clean_win_verbatim_path(&autohouse_home_dir());
    let detected_py = discover_python_interpreters_fast(None);

    let languages = supported_language_packs()
        .iter()
        .map(|p| {
            let rec = load_installed_pack_record(p.code);
            let installed = rec.is_some();
            let wheel_path = rec.as_ref().and_then(|r| {
                r.wheel_file
                    .as_ref()
                    .map(|wf| clean_win_verbatim_path(&packs_dir().join(p.code).join(wf)))
            });
            LanguageCatalogEntry {
                code: p.code.to_string(),
                name: p.name.to_string(),
                version: p.version.to_string(),
                installed,
                installed_version: rec.as_ref().map(|r| r.version.clone()),
                source: rec.as_ref().map(|r| r.source.clone()),
                extensions: p.extensions.iter().map(|s| (*s).to_string()).collect(),
                root_markers: p.root_markers.iter().map(|s| (*s).to_string()).collect(),
                runtime_package: p.runtime_package.map(String::from),
                annotation_import: p.annotation_import.map(String::from),
                detected_interpreters: if p.code == "py" {
                    detected_py.clone()
                } else {
                    Vec::new()
                },
                injected_interpreters: rec.map(|r| r.injected_interpreters).unwrap_or_default(),
                wheel_path,
                ruff_bin: if p.code == "py" {
                    crate::tidy::locate_pack_or_system_checker("ruff")
                        .map(|bp| clean_win_verbatim_path(&bp))
                } else {
                    None
                },
                basedpyright_bin: if p.code == "py" {
                    crate::tidy::locate_pack_or_system_checker("basedpyright")
                        .map(|bp| clean_win_verbatim_path(&bp))
                } else {
                    None
                },
                summary: p.summary.to_string(),
            }
        })
        .collect();

    let plugins_root = resolve_antigravity_plugins_root(custom_plugins_root)
        .unwrap_or_else(|_| PathBuf::from("~/.gemini/config/plugins"));
    let plugins = SUPPORTED_HOSTS
        .iter()
        .map(|(host, name, summary)| {
            let p_dir = plugins_root.join(PLUGIN_DIR_NAME);
            let p_json_path = p_dir.join("plugin.json");
            let installed = p_json_path.is_file();
            let installed_version = fs::read_to_string(&p_json_path)
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| v.get("version").and_then(Value::as_str).map(String::from));
            let synced_languages =
                fs::read_to_string(p_dir.join("assets").join("synced_state.json"))
                    .ok()
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                    .and_then(|v| {
                        v.get("synced_languages")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .map(String::from)
                                    .collect::<Vec<_>>()
                            })
                    })
                    .unwrap_or_default();

            PluginCatalogEntry {
                host: (*host).to_string(),
                name: (*name).to_string(),
                version: ver.clone(),
                installed,
                installed_version,
                plugin_dir: clean_win_verbatim_path(&p_dir),
                synced_languages,
                summary: (*summary).to_string(),
            }
        })
        .collect();

    let (install_channel, homebrew_formula, executable) = match env::current_exe() {
        Ok(cur_exe) => {
            let canon_exe = fs::canonicalize(&cur_exe).unwrap_or_else(|_| cur_exe.clone());
            let stable_exe = crate::lang::prefer_stable_exe_path(&cur_exe, &canon_exe);
            let is_brew = is_homebrew_cellar_exe(&canon_exe);
            let channel = if is_brew { "homebrew" } else { "standalone" };
            let formula = is_brew.then(|| resolve_homebrew_formula_spec(&canon_exe).0);
            (
                Some(channel.to_string()),
                formula,
                Some(clean_win_verbatim_path(&stable_exe)),
            )
        }
        Err(_) => (None, None, None),
    };

    ExtensionsCatalogReport {
        platform: "auto-house".to_string(),
        version: ver,
        home_dir: home,
        github_repo: configured_github_repo(),
        install_channel,
        homebrew_formula,
        executable,
        languages,
        plugins,
    }
}

/// Executes targeted `--purge <TARGET>` ( language pack or host plugin )
/// or full self-destruct `--purge` ( when `target` is `None` ).
pub fn execute_purge(
    target: Option<&str>,
    custom_plugins_root: Option<&Path>,
) -> Result<(PurgeReport, Option<PendingBinarySelfDelete>)> {
    let trimmed_target = target.map(str::trim).filter(|s| !s.is_empty());

    // 1. Targeted Purge (`ah --purge py` or `ah --purge antigravity`)
    if let Some(raw_t) = trimmed_target {
        let lower = raw_t.to_ascii_lowercase();

        if let Some(pack) = find_supported_pack(&lower) {
            return Ok((
                purge_single_language_pack(pack.code, custom_plugins_root)?,
                None,
            ));
        }

        let host_key = lower.trim_start_matches("plugin:");
        if host_key == "antigravity" || host_key == "agy" {
            return Ok((
                purge_single_host_plugin("antigravity", custom_plugins_root)?,
                None,
            ));
        }

        bail!(
            "Unknown purge target `{raw_t}` ( valid targets: language pack `py`, host plugin `antigravity`, or omit target to purge AutoHouse completely )"
        );
    }

    // 2. Full AutoHouse Self-Destruct (`ah --purge`)
    let daemon_stopped = stop_daemon().unwrap_or(false);
    let mut uninjected_interpreters = Vec::new();
    let mut removed_paths = Vec::new();

    // 2a. Uninstall Python runtime packages if `py` was installed
    if env::var("AH_SKIP_PYTHON_PIP").as_deref() != Ok("1")
        && let Some(rec) = load_installed_pack_record("py")
    {
        let mut py_targets = rec.injected_interpreters;
        for cand in discover_python_interpreters_fast(None) {
            if !py_targets.contains(&cand) {
                py_targets.push(cand);
            }
        }
        for py in py_targets {
            if uninject_wheel_from_python(&py) {
                uninjected_interpreters.push(py);
            }
        }
    }

    // 2b. Remove all installed AI host plugins
    if let Ok(plugins_root) = resolve_antigravity_plugins_root(custom_plugins_root) {
        for dir_name in [PLUGIN_DIR_NAME, "auto-handle-py"] {
            let p_dir = plugins_root.join(dir_name);
            if p_dir.exists() && fs::remove_dir_all(&p_dir).is_ok() {
                removed_paths.push(clean_win_verbatim_path(&p_dir));
            }
        }
    }

    // 2c. Clean shell `PATH` injections (`# auto-house` / `.autohouse/bin`)
    let cleaned_shell_configs = clean_user_path_configs();

    // 2d. Delete AutoHouse runtime, history, packs, and legacy cache directories
    let mut data_dirs = vec![
        runtime_dir(),
        persistent_data_dir(),
        packs_dir(),
        autohouse_home_dir(),
    ];
    let has_test_isolation = has_isolated_home_override();
    if !has_test_isolation {
        data_dirs.push(default_user_autohouse_home_dir());
        if let Some(uh) = user_home_dir() {
            data_dirs.push(uh.join(".cache").join("auto-house"));
            data_dirs.push(uh.join(".cache").join("auto-handle-py"));
        }
        #[cfg(windows)]
        if let Ok(local) = env::var("LOCALAPPDATA")
            && !local.trim().is_empty()
        {
            let lp = PathBuf::from(local.trim());
            data_dirs.push(lp.join("auto-house"));
            data_dirs.push(lp.join("autohouse"));
        }
    }

    let mut seen_dirs = BTreeSet::new();
    for d in data_dirs {
        let key = clean_win_verbatim_path(&d);
        if seen_dirs.insert(key.clone()) && d.exists() && fs::remove_dir_all(&d).is_ok() {
            removed_paths.push(key);
        }
    }

    // 2e. Schedule removal of the running `ah` binary itself
    let (binary_action, pending) = prepare_binary_self_delete();

    Ok((
        PurgeReport {
            scope: "full".to_string(),
            target: None,
            daemon_stopped,
            uninjected_interpreters,
            removed_paths,
            cleaned_shell_configs,
            synced_plugins: Vec::new(),
            binary_action: Some(binary_action),
        },
        pending,
    ))
}

fn purge_single_language_pack(
    code: &str,
    custom_plugins_root: Option<&Path>,
) -> Result<PurgeReport> {
    let mut uninjected_interpreters = Vec::new();
    let mut removed_paths = Vec::new();

    if code == "py" && env::var("AH_SKIP_PYTHON_PIP").as_deref() != Ok("1") {
        let mut py_targets = load_installed_pack_record("py")
            .map(|r| r.injected_interpreters)
            .unwrap_or_default();
        for cand in discover_python_interpreters_fast(None) {
            if !py_targets.contains(&cand) {
                py_targets.push(cand);
            }
        }
        for py in py_targets {
            if uninject_wheel_from_python(&py) {
                uninjected_interpreters.push(py);
            }
        }
    }

    let pack_dir = packs_dir().join(code);
    if pack_dir.exists() {
        fs::remove_dir_all(&pack_dir)
            .with_context(|| format!("Failed to remove {}", pack_dir.display()))?;
        removed_paths.push(clean_win_verbatim_path(&pack_dir));
    }

    flush_daemon_cache_if_running();
    let synced_plugins = sync_installed_host_plugins(custom_plugins_root);

    Ok(PurgeReport {
        scope: "language".to_string(),
        target: Some(code.to_string()),
        daemon_stopped: false,
        uninjected_interpreters,
        removed_paths,
        cleaned_shell_configs: Vec::new(),
        synced_plugins,
        binary_action: None,
    })
}

fn purge_single_host_plugin(host: &str, custom_plugins_root: Option<&Path>) -> Result<PurgeReport> {
    let plugins_root = resolve_antigravity_plugins_root(custom_plugins_root)?;
    let mut removed_paths = Vec::new();

    for dir_name in [PLUGIN_DIR_NAME, "auto-handle-py"] {
        let p_dir = plugins_root.join(dir_name);
        if p_dir.exists() {
            fs::remove_dir_all(&p_dir)
                .with_context(|| format!("Failed to remove {}", p_dir.display()))?;
            removed_paths.push(clean_win_verbatim_path(&p_dir));
        }
    }

    let gates_dir = runtime_dir().join("turn_gates");
    if gates_dir.exists() && fs::remove_dir_all(&gates_dir).is_ok() {
        removed_paths.push(clean_win_verbatim_path(&gates_dir));
    }

    Ok(PurgeReport {
        scope: "plugin".to_string(),
        target: Some(host.to_string()),
        daemon_stopped: false,
        uninjected_interpreters: Vec::new(),
        removed_paths,
        cleaned_shell_configs: Vec::new(),
        synced_plugins: Vec::new(),
        binary_action: None,
    })
}

fn clean_user_path_configs() -> Vec<String> {
    let mut cleaned = Vec::new();
    if has_isolated_home_override() {
        return cleaned;
    }
    let Some(home) = user_home_dir() else {
        return cleaned;
    };

    let rc_candidates = [
        home.join(".zshrc"),
        home.join(".bashrc"),
        home.join(".bash_profile"),
        home.join(".profile"),
        home.join(".config").join("fish").join("config.fish"),
    ];

    for rc in &rc_candidates {
        if !rc.is_file() {
            continue;
        }
        let Ok(raw) = fs::read_to_string(rc) else {
            continue;
        };
        if !raw.contains("# auto-house") && !raw.contains(".autohouse/bin") {
            continue;
        }
        let filtered: Vec<&str> = raw
            .lines()
            .filter(|ln| {
                let t = ln.trim();
                !(t.contains("# auto-house") || t.contains(".autohouse/bin"))
            })
            .collect();
        let mut rebuilt = filtered.join("\n");
        if raw.ends_with('\n') && !rebuilt.is_empty() {
            rebuilt.push('\n');
        }
        if rebuilt != raw && fs::write(rc, rebuilt.as_bytes()).is_ok() {
            cleaned.push(clean_win_verbatim_path(rc));
        }
    }

    #[cfg(windows)]
    {
        let ps = r#"
$u = [Environment]::GetEnvironmentVariable('Path', 'User')
if ($u -and $u -match '\.autohouse\\bin') {
  $parts = $u -split ';' | Where-Object { $_ -and ($_ -notmatch '\.autohouse\\bin') }
  [Environment]::SetEnvironmentVariable('Path', ($parts -join ';'), 'User')
  Write-Output 'HKCU\Environment\Path'
}
"#;
        if let Ok(out) = Command::new("powershell")
            .args(["-NoProfile", "-Command", ps])
            .output()
            && out.status.success()
        {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                cleaned.push(s);
            }
        }
    }

    cleaned
}

pub fn is_homebrew_cellar_exe(exe: &Path) -> bool {
    if env::var("AH_SIMULATE_HOMEBREW").as_deref() == Ok("1") {
        return true;
    }
    let s = exe.to_string_lossy().replace('\\', "/");
    s.contains("/Cellar/auto-house/")
}

fn prepare_binary_self_delete() -> (String, Option<PendingBinarySelfDelete>) {
    let Ok(cur) = env::current_exe() else {
        return ("skipped ( current_exe unavailable )".to_string(), None);
    };
    let canon = fs::canonicalize(&cur).unwrap_or(cur);
    let disp = clean_win_verbatim_path(&canon);

    if env::var("AH_PURGE_KEEP_BINARY").as_deref() == Ok("1") {
        return (
            format!("retained `{disp}` ( AH_PURGE_KEEP_BINARY=1 )"),
            None,
        );
    }

    if is_homebrew_cellar_exe(&canon) {
        return (
            format!("brew uninstall --force auto-house ( `{disp}` )"),
            Some(PendingBinarySelfDelete::HomebrewUninstall { exe_path: canon }),
        );
    }

    let home = autohouse_home_dir();
    if cfg!(windows) {
        (
            format!("scheduled detached self-delete of `{disp}`"),
            Some(PendingBinarySelfDelete::WindowsDetached {
                exe_path: canon,
                home_dir: home,
            }),
        )
    } else {
        (
            format!("unlinked `{disp}`"),
            Some(PendingBinarySelfDelete::UnixUnlink {
                exe_path: canon,
                home_dir: home,
            }),
        )
    }
}

fn is_safe_homebrew_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Resolves the fully-qualified Homebrew formula coordinate ( e.g. `eba-ai/tap/auto-house` )
/// so `ah --upgrade` never fails with `Formulae found in multiple taps` when legacy or third-party taps coexist:
/// 1. Reads `<Cellar>/<formula>/<ver>/INSTALL_RECEIPT.json` (`source.tap`) when present (`from_receipt = true`);
/// 2. Otherwise derives `<owner>/tap/auto-house` from `configured_github_repo()`, falling back to `"auto-house"`.
fn resolve_homebrew_formula_spec(canon_exe: &Path) -> (String, bool) {
    let formula_name = canon_exe
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .filter(|p| {
            p.parent()
                .and_then(|c| c.file_name())
                .is_some_and(|n| n == "Cellar")
        })
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .filter(|n| is_safe_homebrew_token(n))
        .unwrap_or("auto-house");

    if let Some(keg_dir) = canon_exe.parent().and_then(Path::parent) {
        let receipt_path = keg_dir.join("INSTALL_RECEIPT.json");
        if let Ok(raw) = fs::read_to_string(&receipt_path)
            && let Ok(val) = serde_json::from_str::<Value>(&raw)
            && let Some(tap) = val
                .get("source")
                .and_then(|s| s.get("tap"))
                .and_then(Value::as_str)
                .map(str::trim)
            && let Some((tap_owner, tap_repo)) = tap.split_once('/')
            && is_safe_homebrew_token(tap_owner)
            && is_safe_homebrew_token(tap_repo)
        {
            if tap.eq_ignore_ascii_case("homebrew/core") {
                return (formula_name.to_string(), true);
            }
            return (format!("{tap_owner}/{tap_repo}/{formula_name}"), true);
        }
    }

    if let Some(repo) = configured_github_repo()
        && let Some((owner, _)) = repo.split_once('/')
        && is_safe_homebrew_token(owner)
    {
        return (format!("{owner}/tap/{formula_name}"), false);
    }

    (formula_name.to_string(), false)
}

/// Fast-refreshes ONLY the specific Homebrew tap Git clone ( e.g. `eba-ai/tap`, `< 1s` )
/// so `brew upgrade <owner>/<tap>/auto-house` immediately discovers newly published releases
/// without waiting for a full multi-repository `brew update`.
fn refresh_homebrew_tap_fast(formula_spec: &str) {
    if env::var("AH_OFFLINE").as_deref() == Ok("1") {
        return;
    }
    let parts: Vec<&str> = formula_spec.split('/').collect();
    if parts.len() != 3 || !is_safe_homebrew_token(parts[0]) || !is_safe_homebrew_token(parts[1]) {
        return;
    }
    let tap_slug = format!("{}/{}", parts[0], parts[1]);
    let Ok(repo_out) = Command::new("brew").args(["--repo", &tap_slug]).output() else {
        return;
    };
    if !repo_out.status.success() {
        return;
    }
    let tap_dir_raw = String::from_utf8_lossy(&repo_out.stdout);
    let tap_dir = Path::new(tap_dir_raw.trim());
    if tap_dir.join(".git").exists() {
        let _ = Command::new("git")
            .arg("-C")
            .arg(tap_dir)
            .args(["pull", "--ff-only", "--quiet"])
            .output();
    }
}

fn probe_exe_version(exe: &Path) -> Option<String> {
    let out = Command::new(exe).arg("--version").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout);
    let tok = s.split_whitespace().last()?.trim().trim_start_matches('v');
    (!tok.is_empty() && tok.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .then(|| tok.to_string())
}

/// Executes `ah --upgrade`:
/// - When installed via Homebrew ( macOS / Linux ), fast-refreshes the tap, delegates to `brew upgrade <tap>/auto-house`, and refreshes installed packs & plugins.
/// - When standalone ( e.g. Windows PowerShell ), checks `configured_github_repo()` Releases API, verifies SHA-256, replaces binary, and refreshes installed packs & plugins.
pub fn execute_upgrade(custom_plugins_root: Option<&Path>) -> Result<UpgradeReport> {
    let cur_ver = env!("CARGO_PKG_VERSION").to_string();
    let cur_exe = env::current_exe().context("Failed to locate current `ah` executable")?;
    let canon_exe = fs::canonicalize(&cur_exe).unwrap_or_else(|_| cur_exe.clone());
    let exe_disp = clean_win_verbatim_path(&canon_exe);

    if is_homebrew_cellar_exe(&canon_exe) {
        let (mut formula_spec, from_receipt) = resolve_homebrew_formula_spec(&canon_exe);
        if env::var("AH_UPGRADE_DRY_RUN").as_deref() == Ok("1") {
            return Ok(UpgradeReport {
                current_version: cur_ver,
                latest_version: None,
                channel: "homebrew".to_string(),
                status: "delegated_brew".to_string(),
                github_repo: configured_github_repo(),
                executable: exe_disp,
                synced_languages: Vec::new(),
                synced_plugins: Vec::new(),
                message: format!(
                    "Detected Homebrew installation ( dry-run: would execute `brew upgrade {formula_spec}` )."
                ),
            });
        }

        refresh_homebrew_tap_fast(&formula_spec);

        let mut out = Command::new("brew")
            .args(["upgrade", &formula_spec])
            .output()
            .with_context(|| format!("Failed to invoke `brew upgrade {formula_spec}`"))?;
        if !out.status.success() && !from_receipt && formula_spec != "auto-house" {
            let first_err = String::from_utf8_lossy(&out.stderr);
            if first_err.contains("No available formula") || first_err.contains("No formulae found")
            {
                formula_spec = "auto-house".to_string();
                out = Command::new("brew")
                    .args(["upgrade", &formula_spec])
                    .output()
                    .context("Failed to invoke `brew upgrade auto-house`")?;
            }
        }
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            if !stderr.contains("already installed") {
                bail!("`brew upgrade {formula_spec}` failed: {}", stderr.trim());
            }
        }
        let _ = stop_daemon();
        let new_brew_exe = crate::lang::prefer_stable_exe_path(&cur_exe, &canon_exe);
        let disk_ver = probe_exe_version(&new_brew_exe);
        let upgraded = disk_ver
            .as_deref()
            .is_some_and(|v| is_semver_strictly_newer(v, &cur_ver));
        let synced_languages = if upgraded {
            sync_installed_language_packs_via_exe(&new_brew_exe, custom_plugins_root)
        } else {
            Vec::new()
        };
        let synced_plugins =
            sync_installed_host_plugins_via_exe(&new_brew_exe, custom_plugins_root);
        let (status, latest_version, message) = if upgraded {
            let nv = disk_ver.unwrap_or_else(|| cur_ver.clone());
            (
                "upgraded".to_string(),
                Some(nv.clone()),
                format!(
                    "Upgraded AutoHouse binary to v{nv} via Homebrew ( `brew upgrade {formula_spec}` )."
                ),
            )
        } else if let Some(dv) = disk_ver {
            (
                "up_to_date".to_string(),
                Some(dv),
                format!(
                    "AutoHouse v{cur_ver} is already up to date via Homebrew ( `{formula_spec}` )."
                ),
            )
        } else {
            (
                "delegated_brew".to_string(),
                None,
                format!("Executed `brew upgrade {formula_spec}` via Homebrew."),
            )
        };
        return Ok(UpgradeReport {
            current_version: cur_ver,
            latest_version,
            channel: "homebrew".to_string(),
            status,
            github_repo: configured_github_repo(),
            executable: clean_win_verbatim_path(&new_brew_exe),
            synced_languages,
            synced_plugins,
            message,
        });
    }

    let Some(repo) = configured_github_repo() else {
        return Ok(UpgradeReport {
            current_version: cur_ver,
            latest_version: None,
            channel: "standalone".to_string(),
            status: "unconfigured".to_string(),
            github_repo: None,
            executable: exe_disp,
            synced_languages: Vec::new(),
            synced_plugins: Vec::new(),
            message: "GitHub repository slot is not configured yet ( set DEFAULT_GITHUB_REPO after creating the GitHub repository, or override via AH_GITHUB_REPO=<owner>/<repo> ).".to_string(),
        });
    };

    if env::var("AH_OFFLINE").as_deref() == Ok("1") {
        return Ok(UpgradeReport {
            current_version: cur_ver,
            latest_version: None,
            channel: "standalone".to_string(),
            status: "offline".to_string(),
            github_repo: Some(repo),
            executable: exe_disp,
            synced_languages: Vec::new(),
            synced_plugins: Vec::new(),
            message:
                "Offline mode active ( `AH_OFFLINE=1` ); skipped remote GitHub Releases check."
                    .to_string(),
        });
    }

    let api_url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let Some(raw_json) = try_fetch_url_bytes(&api_url) else {
        bail!("Could not reach GitHub Releases API for `{repo}` ( `{api_url}` )");
    };
    let rel: Value = serde_json::from_slice(&raw_json)
        .context("Invalid JSON returned by GitHub Releases API")?;
    let tag = rel
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let latest_ver = tag.trim_start_matches('v').to_string();
    if latest_ver.is_empty() {
        bail!("No published release tag found for `{repo}`");
    }

    if !is_semver_strictly_newer(&latest_ver, &cur_ver) {
        let synced_plugins = sync_installed_host_plugins(custom_plugins_root);
        return Ok(UpgradeReport {
            current_version: cur_ver.clone(),
            latest_version: Some(latest_ver),
            channel: "standalone".to_string(),
            status: "up_to_date".to_string(),
            github_repo: Some(repo),
            executable: exe_disp,
            synced_languages: Vec::new(),
            synced_plugins,
            message: format!("AutoHouse v{cur_ver} is already up to date."),
        });
    }

    let target_triple = current_release_target_triple()?;
    let ext = if cfg!(windows) { "zip" } else { "tar.gz" };
    let archive_name = format!("auto-house-v{latest_ver}-{target_triple}.{ext}");
    let base_dl = format!("https://github.com/{repo}/releases/download/{tag}");
    let archive_bytes = try_fetch_url_bytes(&format!("{base_dl}/{archive_name}"))
        .with_context(|| format!("Failed to download release asset `{archive_name}`"))?;

    let sum_bytes =
        try_fetch_url_bytes(&format!("{base_dl}/{archive_name}.sha256")).with_context(|| {
            format!("Failed to download mandatory SHA-256 checksum `{archive_name}.sha256`")
        })?;
    verify_sha256_manifest_bytes(&archive_bytes, &sum_bytes)
        .with_context(|| format!("Checksum verification failed for `{archive_name}`"))?;

    replace_current_binary_from_archive(&canon_exe, &archive_name, &archive_bytes)?;
    let _ = stop_daemon();
    let synced_languages = sync_installed_language_packs_via_exe(&canon_exe, custom_plugins_root);
    let synced_plugins = sync_installed_host_plugins_via_exe(&canon_exe, custom_plugins_root);

    Ok(UpgradeReport {
        current_version: cur_ver,
        latest_version: Some(latest_ver.clone()),
        channel: "standalone".to_string(),
        status: "upgraded".to_string(),
        github_repo: Some(repo),
        executable: exe_disp,
        synced_languages,
        synced_plugins,
        message: format!("Upgraded AutoHouse binary to v{latest_ver}."),
    })
}

fn verify_sha256_manifest_bytes(payload: &[u8], sum_bytes: &[u8]) -> Result<()> {
    let expected_hex = String::from_utf8_lossy(sum_bytes)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if expected_hex.len() != 64 || !expected_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("Invalid 64-hex SHA-256 checksum manifest");
    }
    let mut hasher = Sha256::new();
    hasher.update(payload);
    let actual_hex: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if actual_hex != expected_hex {
        bail!("SHA-256 checksum mismatch ( expected {expected_hex}, got {actual_hex} )");
    }
    Ok(())
}

/// Returns `true` strictly when `candidate > current` under SemVer numeric ordering
/// ( preventing accidental binary downgrade when a local/dev build is newer than `releases/latest` ).
pub fn is_semver_strictly_newer(candidate: &str, current: &str) -> bool {
    fn parse_ver(raw: &str) -> (Vec<u64>, Option<&str>) {
        let clean = raw
            .trim()
            .trim_start_matches('v')
            .split('+')
            .next()
            .unwrap_or("");
        let (core, pre) = match clean.split_once('-') {
            Some((c, p)) => (c, (!p.is_empty()).then_some(p)),
            None => (clean, None),
        };
        let mut nums: Vec<u64> = core
            .split('.')
            .map(|seg| seg.parse::<u64>().unwrap_or(0))
            .collect();
        while nums.last() == Some(&0) && nums.len() > 1 {
            nums.pop();
        }
        (nums, pre)
    }

    fn cmp_semver_prerelease(a: &str, b: &str) -> std::cmp::Ordering {
        let mut ai = a.split('.');
        let mut bi = b.split('.');
        loop {
            match (ai.next(), bi.next()) {
                (Some(sa), Some(sb)) => {
                    let ord = match (sa.parse::<u64>(), sb.parse::<u64>()) {
                        (Ok(na), Ok(nb)) => na.cmp(&nb),
                        (Ok(_), Err(_)) => std::cmp::Ordering::Less,
                        (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
                        (Err(_), Err(_)) => sa.cmp(sb),
                    };
                    if ord != std::cmp::Ordering::Equal {
                        return ord;
                    }
                }
                (Some(_), None) => return std::cmp::Ordering::Greater,
                (None, Some(_)) => return std::cmp::Ordering::Less,
                (None, None) => return std::cmp::Ordering::Equal,
            }
        }
    }

    let (cand_nums, cand_pre) = parse_ver(candidate);
    let (cur_nums, cur_pre) = parse_ver(current);
    let max_len = cand_nums.len().max(cur_nums.len());
    for i in 0..max_len {
        let a = cand_nums.get(i).copied().unwrap_or(0);
        let b = cur_nums.get(i).copied().unwrap_or(0);
        if a != b {
            return a > b;
        }
    }
    match (cand_pre, cur_pre) {
        (None, Some(_)) => true,
        (Some(_), None) => false,
        (Some(ap), Some(bp)) => cmp_semver_prerelease(ap, bp) == std::cmp::Ordering::Greater,
        (None, None) => false,
    }
}

fn current_release_target_triple() -> Result<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Ok("aarch64-apple-darwin")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Ok("x86_64-apple-darwin")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Ok("aarch64-unknown-linux-musl")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Ok("x86_64-unknown-linux-musl")
    } else if cfg!(all(target_os = "windows", target_arch = "aarch64")) {
        Ok("aarch64-pc-windows-msvc")
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Ok("x86_64-pc-windows-msvc")
    } else {
        bail!("Prebuilt release binary is not defined for this OS/architecture")
    }
}

struct StageDirGuard(PathBuf);

impl Drop for StageDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn unique_stage_nonce() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    hasher.write_u64(now_unix_ms());
    hasher.write_u64(seq);
    let rand_tok = hasher.finish();
    format!("{}_{}_{:016x}", std::process::id(), now_unix_ms(), rand_tok)
}

fn create_private_stage_dir(prefix: &str) -> Result<PathBuf> {
    let base = runtime_dir().join("staging");
    fs::create_dir_all(&base)
        .with_context(|| format!("Failed to prepare staging parent {}", base.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&base, fs::Permissions::from_mode(0o700));
    }
    let stage_dir = base.join(format!("{prefix}_{}", unique_stage_nonce()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&stage_dir)
            .with_context(|| {
                format!(
                    "Failed to create private staging directory {}",
                    stage_dir.display()
                )
            })?;
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(&stage_dir).with_context(|| {
            format!(
                "Failed to create private staging directory {}",
                stage_dir.display()
            )
        })?;
    }
    Ok(stage_dir)
}

fn replace_current_binary_from_archive(
    canon_exe: &Path,
    archive_name: &str,
    archive_bytes: &[u8],
) -> Result<()> {
    let stage_dir = create_private_stage_dir("ah_up")?;
    let _stage_guard = StageDirGuard(stage_dir.clone());
    let archive_path = stage_dir.join(archive_name);
    fs::write(&archive_path, archive_bytes)?;

    #[cfg(not(windows))]
    {
        let status = Command::new("tar")
            .arg("-xzf")
            .arg(&archive_path)
            .arg("-C")
            .arg(&stage_dir)
            .status()
            .context("Failed to run `tar -xzf` on release archive")?;
        if !status.success() {
            let _ = fs::remove_dir_all(&stage_dir);
            bail!("Failed to extract `{archive_name}`");
        }
        let new_bin = stage_dir.join("ah");
        if !new_bin.is_file() {
            let _ = fs::remove_dir_all(&stage_dir);
            bail!("Extracted archive did not contain `ah` binary");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&new_bin)?.permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&new_bin, perms)?;
        }
        let tmp_dest = canon_exe.with_extension("new");
        fs::copy(&new_bin, &tmp_dest)?;
        fs::rename(&tmp_dest, canon_exe)?;
    }

    #[cfg(windows)]
    {
        let ps = format!(
            "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
            ps_escape_single_quoted(&clean_win_verbatim_path(&archive_path)),
            ps_escape_single_quoted(&clean_win_verbatim_path(&stage_dir))
        );
        let status = Command::new("powershell")
            .args(["-NoProfile", "-Command", &ps])
            .status()
            .context("Failed to run PowerShell Expand-Archive")?;
        if !status.success() {
            let _ = fs::remove_dir_all(&stage_dir);
            bail!("Failed to extract `{archive_name}`");
        }
        let new_bin = stage_dir.join("ah.exe");
        if !new_bin.is_file() {
            let _ = fs::remove_dir_all(&stage_dir);
            bail!("Extracted archive did not contain `ah.exe`");
        }
        let old_bak = canon_exe.with_extension("old.exe");
        let _ = fs::remove_file(&old_bak);
        fs::rename(canon_exe, &old_bak)?;
        if let Err(err) = fs::copy(&new_bin, canon_exe) {
            let _ = fs::rename(&old_bak, canon_exe);
            let _ = fs::remove_dir_all(&stage_dir);
            return Err(err.into());
        }
    }

    let _ = fs::remove_dir_all(&stage_dir);
    Ok(())
}
