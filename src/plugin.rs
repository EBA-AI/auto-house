use std::collections::BTreeSet;
use std::env;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cache::runtime_dir;
use crate::history::{
    claim_unowned_staged_for_project, commit_post_native_edit, current_next_round_seq, list_rounds,
    pending_staged_count_for_conv, register_active_conv_hint, rounds_for_conv_since_seq,
    seal_round_for_conv, seal_round_for_conv_emergency, snapshot_pre_native_edit,
};
use crate::lang::{
    clean_win_verbatim_path, detect_managed_project_root, detect_managed_project_root_with_pack,
    installed_language_packs, normalize_path_preserving_tail, user_home_dir,
};
use crate::mcp::autohouse_mcp_instructions;
use crate::model::{DiffHunk, PluginInstallReport, RoundFileEntry, RoundRecord};

pub const PLUGIN_DIR_NAME: &str = "auto-house";
const LEGACY_PLUGIN_DIR_NAMES: &[&str] = &["auto-handle-py"];

const PLUGIN_LOGO_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 256 256" width="256" height="256">
  <rect width="256" height="256" fill="#fafafa"/>
  <path fill-rule="evenodd" clip-rule="evenodd" d="M59 65H191L215 89V191H65L41 167V137L65 113H173V89H59V65ZM83 137V161H173V137H83Z" fill="#0c0c0c"/>
</svg>
"##;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct TurnGateState {
    #[serde(default)]
    elements_roots: BTreeSet<String>,
    #[serde(default)]
    tree_roots: BTreeSet<String>,
    #[serde(default)]
    final_audit_roots: BTreeSet<String>,
    #[serde(default)]
    global_sweep_roots: BTreeSet<String>,
    #[serde(default)]
    round_seq_at_turn_start: u64,
    #[serde(default)]
    turn_touched_project: bool,
    #[serde(default)]
    round_widget_path: Option<String>,
    #[serde(default)]
    user_turn_sig: Option<String>,
    #[serde(default)]
    last_round_advisories: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_subagent_notice: Option<String>,
}

/// Installs the `auto-house` bundle into Antigravity's cross-platform user plugins directory:
/// - macOS / Linux: `~/.gemini/config/plugins/auto-house/`
/// - Windows: `%USERPROFILE%\.gemini\config\plugins\auto-house\`
pub fn install_plugin(
    target_host: &str,
    custom_plugins_root: Option<&Path>,
) -> Result<PluginInstallReport> {
    let host_norm = target_host.trim().to_ascii_lowercase();
    if host_norm != "antigravity" && host_norm != "agy" {
        bail!("Unsupported plugin host `{target_host}` ( currently supported: `antigravity` )");
    }

    let plugins_root = match custom_plugins_root {
        Some(dir) => dir.to_path_buf(),
        None => default_antigravity_plugins_root()?,
    };

    let plugin_dir = plugins_root.join(PLUGIN_DIR_NAME);
    let exe_path = resolve_clean_ah_exe_path()?;
    let synced_languages: Vec<String> = installed_language_packs()
        .iter()
        .map(|p| p.code.to_string())
        .collect();
    let written_files = write_plugin_bundle_files(&plugin_dir, &exe_path, &synced_languages)?;

    for legacy in LEGACY_PLUGIN_DIR_NAMES {
        let legacy_dir = plugins_root.join(legacy);
        if legacy_dir.exists() && legacy_dir != plugin_dir {
            let _ = fs::remove_dir_all(&legacy_dir);
        }
    }

    Ok(PluginInstallReport {
        target_host: "antigravity".to_string(),
        plugin_name: PLUGIN_DIR_NAME.to_string(),
        plugin_dir: clean_win_verbatim_path(&plugin_dir),
        ah_executable: exe_path,
        written_files,
        synced_languages,
    })
}

pub fn resolve_antigravity_plugins_root(custom_plugins_root: Option<&Path>) -> Result<PathBuf> {
    match custom_plugins_root {
        Some(dir) => Ok(dir.to_path_buf()),
        None => default_antigravity_plugins_root(),
    }
}

fn write_plugin_bundle_files(
    plugin_dir: &Path,
    exe_path: &str,
    synced_languages: &[String],
) -> Result<Vec<String>> {
    fs::create_dir_all(plugin_dir.join("assets"))
        .with_context(|| format!("Failed to create {}", plugin_dir.display()))?;
    fs::create_dir_all(plugin_dir.join("rules"))?;
    fs::create_dir_all(plugin_dir.join("skills").join(PLUGIN_DIR_NAME))?;

    let mut written_files = Vec::new();

    // 1. `plugin.json`
    let has_py = synced_languages.iter().any(|c| c == "py");
    let third_prompt = if has_py {
        "Refactor a Python module using anchor-verified edits ( -c ) with front-loaded prefix clustering and concise @ah summaries"
    } else {
        "Install a language support pack ( ah -l py ) or inspect active AutoHouse packs ( -i )"
    };
    let mut plugin_manifest = json!({
        "name": PLUGIN_DIR_NAME,
        "displayName": "AutoHouse ( ah )",
        "version": env!("CARGO_PKG_VERSION"),
        "description": "Multi-language AST coding governance engine for AI agents: mandatory per-round architecture & call-tree context ( -e / -t ), enforced folded source reads & exact AST symbol references ( -s / -r ), optional language-agnostic Subagent sequential full-project audit with SHA-256 fallback capture ( -f ), goal-focused full-project Subagent sweep ( ah_global ), and anchor-verified scoped editing with inline Red/Green Diffs ( -c ). Includes per-round quality & heuristic cohesion advisories ( -n ), optional two-step GitHub release ( -b / -y ), on-demand language packs ( -l / -i ), conversation-tagged 30-round undo history ( -u ), and a live MON Console ( --monitor ).",
        "logo": "assets/logo.svg",
        "suggestedPrompts": [
            "Scan global project elements ( -e ) and call-flow topology tree ( -t )",
            "Open the AutoHouse MON Console to inspect conversation-tagged 30-round history and language packs",
            third_prompt
        ]
    });
    if let Some(repo) = crate::lang::configured_github_repo()
        && let Some(obj) = plugin_manifest.as_object_mut()
    {
        obj.insert(
            "repository".to_string(),
            Value::String(format!("https://github.com/{repo}")),
        );
    }
    fs::write(
        plugin_dir.join("plugin.json"),
        serde_json::to_string_pretty(&plugin_manifest)?,
    )?;
    written_files.push("plugin.json".to_string());

    // 2. `assets/logo.svg` + `assets/synced_state.json`
    fs::write(
        plugin_dir.join("assets").join("logo.svg"),
        PLUGIN_LOGO_SVG.as_bytes(),
    )?;
    written_files.push("assets/logo.svg".to_string());

    let synced_meta = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "synced_languages": synced_languages
    });
    fs::write(
        plugin_dir.join("assets").join("synced_state.json"),
        serde_json::to_string_pretty(&synced_meta)?,
    )?;
    written_files.push("assets/synced_state.json".to_string());

    // 3. `mcp_config.json`
    let mcp_cfg = json!({
        "mcpServers": {
            "ah": {
                "command": exe_path,
                "args": ["--mcp"]
            }
        }
    });
    fs::write(
        plugin_dir.join("mcp_config.json"),
        serde_json::to_string_pretty(&mcp_cfg)?,
    )?;
    written_files.push("mcp_config.json".to_string());

    // 4. `hooks.json` (`PreInvocation`, `Stop`, `PreToolUse`, `PostToolUse`)
    let quoted_exe = format!("\"{exe_path}\"");
    let hooks_cfg = json!({
        "autohouse-turn-lifecycle": {
            "PreInvocation": [
                {
                    "type": "command",
                    "command": format!("{quoted_exe} --hook pre-invocation"),
                    "timeout": 10
                }
            ],
            "Stop": [
                {
                    "type": "command",
                    "command": format!("{quoted_exe} --hook stop"),
                    "timeout": 30
                }
            ]
        },
        "autohouse-python-gate": {
            "PreToolUse": [
                {
                    "matcher": "",
                    "hooks": [
                        {
                            "type": "command",
                            "command": format!("{quoted_exe} --hook pre-tool-use"),
                            "timeout": 45
                        }
                    ]
                }
            ],
            "PostToolUse": [
                {
                    "matcher": "",
                    "hooks": [
                        {
                            "type": "command",
                            "command": format!("{quoted_exe} --hook post-tool-use"),
                            "timeout": 15
                        }
                    ]
                }
            ]
        }
    });
    fs::write(
        plugin_dir.join("hooks.json"),
        serde_json::to_string_pretty(&hooks_cfg)?,
    )?;
    written_files.push("hooks.json".to_string());

    // 5. `rules/AGENTS.md` (always-on plain Markdown with NO frontmatter)
    fs::write(
        plugin_dir.join("rules").join("AGENTS.md"),
        autohouse_mcp_instructions().as_bytes(),
    )?;
    written_files.push("rules/AGENTS.md".to_string());

    // 6. `skills/auto-house/SKILL.md`
    let skill_md = build_skill_markdown();
    fs::write(
        plugin_dir
            .join("skills")
            .join(PLUGIN_DIR_NAME)
            .join("SKILL.md"),
        skill_md.as_bytes(),
    )?;
    written_files.push(format!("skills/{PLUGIN_DIR_NAME}/SKILL.md"));

    // 7. `README.md`
    let readme_md = build_plugin_readme(exe_path, synced_languages);
    fs::write(plugin_dir.join("README.md"), readme_md.as_bytes())?;
    written_files.push("README.md".to_string());

    Ok(written_files)
}

fn default_antigravity_plugins_root() -> Result<PathBuf> {
    if let Ok(v) = env::var("AH_PLUGINS_DIR")
        && !v.trim().is_empty()
    {
        return Ok(PathBuf::from(v.trim()));
    }
    if crate::lang::has_isolated_home_override() {
        return Ok(crate::lang::autohouse_home_dir().join("plugins"));
    }
    let home = user_home_dir().context(
        "Could not determine user home directory ( `HOME` on macOS/Linux or `USERPROFILE` on Windows )",
    )?;
    Ok(home.join(".gemini").join("config").join("plugins"))
}

fn resolve_clean_ah_exe_path() -> Result<String> {
    let cur = env::current_exe().context("Failed to locate current `ah` executable")?;
    let canon = fs::canonicalize(&cur).unwrap_or_else(|_| cur.clone());
    let preferred = crate::lang::prefer_stable_exe_path(&cur, &canon);
    Ok(clean_win_verbatim_path(&preferred))
}

// ─────────────────────────────────────────────────────────────────────────────
// Antigravity Lifecycle Hook Execution (`ah --hook <event>`)
// ─────────────────────────────────────────────────────────────────────────────

pub fn run_hook_handler(event: &str) -> Result<()> {
    let mut raw_stdin = String::new();
    let _ = io::stdin().read_to_string(&mut raw_stdin);
    let payload: Value = serde_json::from_str(raw_stdin.trim()).unwrap_or_else(|_| json!({}));

    let conv_id = payload
        .get("conversationId")
        .and_then(Value::as_str)
        .unwrap_or("default");

    let out_json = match event.trim() {
        "pre-invocation" => {
            // Note: In Proto3 protojson, `invocationNum == 0` may be omitted as default scalar `0`!
            // Crucially, reactive wakeups within the SAME user turn (e.g., background `run_command` completion,
            // subagent reply, or `Stop`-hook continuation) ALSO fire `PreInvocation` with `invocationNum == 0`.
            // We distinguish a brand-new user request from an intra-turn wakeup via the latest `USER_INPUT` step in `transcriptPath`!
            let inv_num = payload
                .get("invocationNum")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if inv_num == 0 {
                let mut prev_state = load_turn_gate_state(conv_id);
                let reset_sig = match probe_transcript_user_turn(&payload) {
                    TranscriptTurnProbe::NoTranscriptProvided => Some(None),
                    TranscriptTurnProbe::IntraTurnWakeup(opt_sig) => {
                        if opt_sig.is_some() && prev_state.user_turn_sig != opt_sig {
                            prev_state.user_turn_sig = opt_sig;
                            let _ = save_turn_gate_state(conv_id, &prev_state);
                        }
                        None
                    }
                    TranscriptTurnProbe::FreshUserTurn(sig) => {
                        if prev_state.user_turn_sig.as_deref() == Some(sig.as_str()) {
                            None
                        } else {
                            Some(Some(sig))
                        }
                    }
                };

                if let Some(next_sig) = reset_sig {
                    if next_sig.is_some() && pending_staged_count_for_conv(conv_id) == 0 {
                        crate::final_audit::clear_completed_clean_sessions_for_conv(
                            conv_id,
                            &prev_state.final_audit_roots,
                        );
                    }
                    let retained_final_roots: BTreeSet<String> = prev_state
                        .final_audit_roots
                        .into_iter()
                        .filter(|r| {
                            crate::final_audit::has_active_final_audit_session(Path::new(r))
                        })
                        .collect();
                    let state = TurnGateState {
                        elements_roots: BTreeSet::new(),
                        tree_roots: BTreeSet::new(),
                        final_audit_roots: retained_final_roots,
                        global_sweep_roots: BTreeSet::new(),
                        round_seq_at_turn_start: current_next_round_seq(),
                        turn_touched_project: false,
                        round_widget_path: None,
                        user_turn_sig: next_sig,
                        last_round_advisories: Vec::new(),
                        pending_subagent_notice: prev_state.pending_subagent_notice,
                    };
                    let _ = save_turn_gate_state(conv_id, &state);
                }
            }
            let mut cur_state = load_turn_gate_state(conv_id);
            if let Some(notice) = cur_state.pending_subagent_notice.take() {
                let _ = save_turn_gate_state(conv_id, &cur_state);
                json!({
                    "injectSteps": [
                        {
                            "systemMessage": {
                                "systemMessage": notice
                            }
                        }
                    ]
                })
            } else {
                json!({})
            }
        }

        "post-tool-use" => {
            let (tool_name, args) = unwrap_effective_tool_call(&payload);
            let is_elem = is_elements_tool(&tool_name);
            let is_tr = is_tree_tool(&tool_name);
            let mut state = load_turn_gate_state(conv_id);
            let mut state_dirty = false;

            let has_err = payload_indicates_tool_rejection(&payload);

            if !has_err
                && (is_elem || is_tr)
                && let Some(raw_p) = args
                    .get("project_path")
                    .or_else(|| args.get("path"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                && crate::lang::ensure_language_pack_installed("py").is_ok()
                && Path::new(raw_p).exists()
            {
                let norm_dir = normalize_scanned_target_dir(Path::new(raw_p));
                let changed = if is_elem {
                    state.elements_roots.insert(norm_dir)
                } else {
                    state.tree_roots.insert(norm_dir)
                };
                if changed {
                    state_dirty = true;
                }
            }

            if !has_err {
                if is_final_tool(&tool_name)
                    && let Some(raw_p) = args
                        .get("project_path")
                        .or_else(|| args.get("path"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                {
                    let norm_root =
                        crate::final_audit::resolve_final_project_root(Path::new(raw_p))
                            .map(|p| clean_win_verbatim_path(&p))
                            .unwrap_or_else(|_| normalize_scanned_target_dir(Path::new(raw_p)));
                    if crate::final_audit::has_active_final_audit_session(Path::new(&norm_root)) {
                        if state.final_audit_roots.insert(norm_root.clone()) {
                            state_dirty = true;
                        }
                        // Propagate active `-f` root & conversation ownership to the Parent Main Conversation
                        // so `Stop` hook enforces post-edit `-f` re-audits without leaking across sibling conversations!
                        if let Some(parent_cid) = extract_subagent_parent_conv_id(&payload)
                            && parent_cid != conv_id
                        {
                            crate::final_audit::register_final_audit_session_owners(
                                Path::new(&norm_root),
                                &[conv_id, parent_cid.as_str()],
                            );
                            let mut parent_state = load_turn_gate_state(&parent_cid);
                            if parent_state.final_audit_roots.insert(norm_root) {
                                let _ = save_turn_gate_state(&parent_cid, &parent_state);
                            }
                        } else {
                            crate::final_audit::register_final_audit_session_owners(
                                Path::new(&norm_root),
                                &[conv_id],
                            );
                        }
                    }
                } else if is_global_tool(&tool_name)
                    && let Some(raw_p) = args
                        .get("project_path")
                        .or_else(|| args.get("path"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                {
                    let norm_root =
                        crate::final_audit::resolve_final_project_root(Path::new(raw_p))
                            .map(|p| clean_win_verbatim_path(&p))
                            .unwrap_or_else(|_| normalize_scanned_target_dir(Path::new(raw_p)));
                    if crate::final_audit::is_global_sweep_in_progress(Path::new(&norm_root))
                        && state.global_sweep_roots.insert(norm_root)
                    {
                        state_dirty = true;
                    }
                } else if matches!(
                    tool_name.as_str(),
                    "edit_file"
                        | "write_file"
                        | "replace_file_content"
                        | "multi_replace_file_content"
                ) {
                    if let Some(tp) = extract_native_edit_path(&args) {
                        let is_round_widget = state.round_widget_path.as_deref() == Some(tp);
                        if commit_post_native_edit(Path::new(tp), Some(conv_id))
                            && !state.turn_touched_project
                        {
                            state.turn_touched_project = true;
                            state_dirty = true;
                        }
                        if !is_round_widget {
                            for r in crate::final_audit::invalidate_final_audit_sessions_for_file(
                                Path::new(tp),
                            ) {
                                if state.final_audit_roots.insert(r) {
                                    state_dirty = true;
                                }
                            }
                        }
                    }
                } else if is_change_tool(&tool_name) || is_build_tool(&tool_name) {
                    let proj_str = args
                        .get("project_path")
                        .or_else(|| args.get("path"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("");
                    if let Some(probe) = resolve_change_probe_path(proj_str, &args) {
                        let root_dir = detect_python_project_root(&probe)
                            .map(PathBuf::from)
                            .unwrap_or(probe);
                        for r in crate::final_audit::matching_active_final_audit_roots(&root_dir) {
                            if root_dir.starts_with(Path::new(&r))
                                && state.final_audit_roots.insert(r)
                            {
                                state_dirty = true;
                            }
                        }
                        let owned = claim_unowned_staged_for_project(conv_id, &root_dir);
                        if owned > 0 && !state.turn_touched_project {
                            state.turn_touched_project = true;
                            state_dirty = true;
                        }
                    } else if pending_staged_count_for_conv(conv_id) > 0
                        && !state.turn_touched_project
                    {
                        state.turn_touched_project = true;
                        state_dirty = true;
                    }
                } else if matches!(tool_name.as_str(), "run_command" | "bash")
                    || is_end_tool(&tool_name)
                {
                    if matches!(tool_name.as_str(), "run_command" | "bash") {
                        // SHA-256 disk-diff fallback capture for unrecorded shell / Bash modifications,
                        // strictly scoped by session ownership so sibling conversations are never hijacked!
                        let owned_roots: Vec<String> = state
                            .elements_roots
                            .iter()
                            .chain(state.tree_roots.iter())
                            .chain(state.final_audit_roots.iter())
                            .cloned()
                            .collect();
                        for inv_root in
                            crate::final_audit::check_and_invalidate_changed_sessions_for_roots(
                                conv_id,
                                &owned_roots,
                            )
                        {
                            if state.final_audit_roots.insert(inv_root) {
                                state_dirty = true;
                            }
                        }
                    }
                    if !state.turn_touched_project
                        && (pending_staged_count_for_conv(conv_id) > 0
                            || (state.round_seq_at_turn_start > 0
                                && !rounds_for_conv_since_seq(
                                    conv_id,
                                    state.round_seq_at_turn_start,
                                )
                                .is_empty()))
                    {
                        state.turn_touched_project = true;
                        state_dirty = true;
                    }
                }
            }

            let mut post_out = json!({});
            if !has_err
                && tool_name == "write_file"
                && let Some(tp) = extract_native_edit_path(&args)
                && state.round_widget_path.as_deref() == Some(tp)
                && !state.last_round_advisories.is_empty()
            {
                let adv_lines = std::mem::take(&mut state.last_round_advisories);
                state_dirty = true;
                post_out = json!({
                    "overwriteResult": format!(
                        "Created file.\n\n[AutoHouse Round-End Advisories ( non-mandatory heuristic — detector may misidentify; AI decides autonomously )]:\n  {}",
                        adv_lines.join("\n  ")
                    )
                });
            }

            if state_dirty {
                let _ = save_turn_gate_state(conv_id, &state);
            }
            post_out
        }

        "pre-tool-use" => handle_pre_tool_use_hook(conv_id, &payload),

        "post-invocation" => json!({}),

        "stop" => handle_stop_hook(conv_id, &payload),

        other => bail!("Unknown hook event `{other}`"),
    };

    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{}", serde_json::to_string(&out_json)?)?;
    stdout.flush()?;
    Ok(())
}

fn parse_ah_round_placeholder(content: &str) -> Option<Option<String>> {
    let trimmed = content.trim();
    if trimmed == "@ah_round" {
        return Some(None);
    }
    if let Some(rest) = trimmed.strip_prefix("@ah_round")
        && (rest.starts_with(':') || rest.starts_with(char::is_whitespace))
    {
        let note = rest.trim_start_matches(':').trim().to_string();
        return Some((!note.is_empty()).then_some(note));
    }
    None
}

fn handle_ah_round_widget_overwrite(conv_id: &str, args: &Value, note: Option<String>) -> Value {
    let mut state = load_turn_gate_state(conv_id);
    for candidate_root in state
        .elements_roots
        .iter()
        .chain(state.tree_roots.iter())
        .chain(state.final_audit_roots.iter())
    {
        if let Err(lock_err) =
            crate::final_audit::verify_final_audit_gate(Path::new(candidate_root))
        {
            return json!({
                "decision": "deny",
                "reason": format!(
                    "{lock_err:#} After the dedicated Subagent completes `ah_final` through `is_last_file: true` with zero subsequent edits, call `write_file` with `\"@ah_round\"` again."
                )
            });
        }
    }

    let claim_roots: Vec<String> = state
        .elements_roots
        .intersection(&state.tree_roots)
        .cloned()
        .collect();
    let (newly_sealed, sealed_advisories) = match seal_round_for_conv(
        Some(conv_id),
        &claim_roots,
        note.clone(),
    ) {
        Ok(rep) => {
            let mut adv = Vec::new();
            for ch in rep.cohesion_hints {
                adv.push(format!("[hint:cohesion] {ch}"));
            }
            for vh in rep.version_hints {
                adv.push(format!("[hint:version] {vh}"));
            }
            (rep.round, adv)
        }
        Err(gate_err) => {
            let err_msg = format!("{gate_err:#}");
            let reason = if err_msg.contains("`-f`") || err_msg.contains("ah_final") {
                format!(
                    "{err_msg} After the dedicated Subagent completes `ah_final` through `is_last_file: true` with zero subsequent edits, call `write_file` with `\"@ah_round\"` again."
                )
            } else {
                format!(
                    "AutoHouse end-of-round quality gate failed: {err_msg}. Fix the reported PEP / @ah / Ruff / Basedpyright violations first, then call `write_file` with `\"@ah_round\"` again."
                )
            };
            return json!({
                "decision": "deny",
                "reason": reason
            });
        }
    };

    let turn_rounds: Vec<RoundRecord> = if state.round_seq_at_turn_start > 0 {
        let mut scoped = rounds_for_conv_since_seq(conv_id, state.round_seq_at_turn_start);
        if scoped.is_empty()
            && let Some(ns) = newly_sealed
        {
            scoped.push(ns);
        }
        scoped
    } else {
        newly_sealed.into_iter().collect()
    };

    let all_rounds_rep = list_rounds();

    state.last_round_advisories = sealed_advisories;
    if let Some(target_path) = extract_native_edit_path(args) {
        state.round_widget_path = Some(target_path.to_string());
    }
    let _ = save_turn_gate_state(conv_id, &state);

    let recorded_cnt = all_rounds_rep.rounds.len();

    let (round_id, eff_note, files_cnt, added_total, removed_total, coalesced_files) =
        if turn_rounds.is_empty() {
            (
                "r0-clean".to_string(),
                note,
                0usize,
                0usize,
                0usize,
                Vec::new(),
            )
        } else {
            let latest_id = turn_rounds[0].id.clone();
            let eff_note = note.or_else(|| turn_rounds[0].note.clone());
            let mut coalesced: Vec<RoundFileEntry> = Vec::new();
            let mut add_tot = 0usize;
            let mut rem_tot = 0usize;

            for r in turn_rounds.iter().rev() {
                add_tot += r.added_lines;
                rem_tot += r.removed_lines;
                for f in &r.files {
                    if let Some(existing) =
                        coalesced.iter_mut().find(|ef| ef.abs_path == f.abs_path)
                    {
                        existing.added_lines += f.added_lines;
                        existing.removed_lines += f.removed_lines;
                        existing.diff_hunks.extend(f.diff_hunks.iter().cloned());
                        if existing.status == "created" && f.status == "deleted" {
                            existing.status = "deleted".to_string();
                        } else if existing.status != "created" {
                            existing.status = f.status.clone();
                        }
                    } else {
                        coalesced.push(f.clone());
                    }
                }
            }
            let f_cnt = coalesced.len();
            (latest_id, eff_note, f_cnt, add_tot, rem_tot, coalesced)
        };

    let html_doc = render_interactive_round_embed_html(
        &round_id,
        eff_note.as_deref(),
        files_cnt,
        added_total,
        removed_total,
        recorded_cnt,
        &coalesced_files,
    );

    json!({
        "decision": "allow",
        "overwrite": {
            "Content": html_doc,
            "Overwrite": true
        }
    })
}

fn handle_stop_hook(conv_id: &str, payload: &Value) -> Value {
    // If a background task is still active (`fullyIdle == false` in live Antigravity `Stop` payloads),
    // the agent is merely pausing for reactive wakeup rather than ending the turn.
    let is_live_stop = payload.get("hookEventName").and_then(Value::as_str) == Some("Stop");
    let fully_idle = payload
        .get("fullyIdle")
        .and_then(Value::as_bool)
        .unwrap_or(!is_live_stop);
    if !fully_idle {
        return json!({ "decision": "allow" });
    }

    let state = load_turn_gate_state(conv_id);
    let term_reason = payload
        .get("terminationReason")
        .and_then(Value::as_str)
        .unwrap_or("NO_TOOL_CALL");
    let cont_active = payload
        .get("continuationActive")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if is_subagent_conversation(payload) {
        if term_reason == "NO_TOOL_CALL" && !cont_active {
            for root_str in &state.final_audit_roots {
                if crate::final_audit::is_final_audit_in_progress(Path::new(root_str)) {
                    return json!({
                        "decision": "continue",
                        "reason": format!(
                            "AutoHouse `-f` / `ah_final` sequential audit incomplete on `{root_str}`: `is_last_file: true` has not been reached yet ( `-n` and `-b` remain locked ). Continue calling `ah_final` sequentially until `is_last_file: true` before returning your final audit summary to the Main Agent."
                        )
                    });
                }
            }
            for root_str in &state.global_sweep_roots {
                if crate::final_audit::is_global_sweep_in_progress(Path::new(root_str)) {
                    return json!({
                        "decision": "continue",
                        "reason": format!(
                            "AutoHouse `ah_global` goal-focused sweep incomplete on `{root_str}`: `is_last_file: true` has not been reached yet. Continue calling `ah_global` sequentially until `is_last_file: true` before returning your goal-focused findings to the Main Agent."
                        )
                    });
                }
            }
        }
        return json!({ "decision": "allow" });
    }

    let exec_num = payload
        .get("executionNum")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if term_reason == "NO_TOOL_CALL" && (!cont_active || exec_num < 8) {
        for candidate_root in state
            .elements_roots
            .iter()
            .chain(state.tree_roots.iter())
            .chain(state.final_audit_roots.iter())
        {
            if let Err(lock_err) =
                crate::final_audit::verify_final_audit_gate(Path::new(candidate_root))
            {
                return json!({
                    "decision": "continue",
                    "reason": format!("{lock_err:#}")
                });
            }
        }
    }

    let has_unsealed = pending_staged_count_for_conv(conv_id) > 0;
    let conv_turn_rounds = if state.round_seq_at_turn_start > 0 {
        rounds_for_conv_since_seq(conv_id, state.round_seq_at_turn_start)
    } else {
        Vec::new()
    };
    let has_turn_sealed = !conv_turn_rounds.is_empty();

    if !state.turn_touched_project || (!has_unsealed && !has_turn_sealed) {
        if state.turn_touched_project
            || state.round_widget_path.is_some()
            || !state.elements_roots.is_empty()
            || !state.tree_roots.is_empty()
            || !state.global_sweep_roots.is_empty()
        {
            retire_completed_main_turn_state(conv_id, state);
        }
        return json!({ "decision": "allow" });
    }

    if term_reason == "NO_TOOL_CALL"
        && !cont_active
        && let Some(artifact_dir) = resolve_artifact_dir(payload)
    {
        let widget_written = state.round_widget_path.is_some();
        let embed_emitted = transcript_last_reply_has_agent_embed(payload);

        if !widget_written || !embed_emitted {
            let seq_tag = if has_unsealed {
                current_next_round_seq()
            } else {
                conv_turn_rounds
                    .first()
                    .map_or_else(current_next_round_seq, |r| r.seq)
            };
            let target_file = state.round_widget_path.clone().unwrap_or_else(|| {
                clean_win_verbatim_path(&artifact_dir.join(format!("ah_round_{seq_tag}.html")))
            });
            let embed_uri = format!(
                "file:///{}",
                target_file.replace('\\', "/").trim_start_matches('/')
            );

            let reason = if !widget_written {
                let target_file_json = serde_json::to_string(&target_file)
                    .unwrap_or_else(|_| format!("\"{target_file}\""));
                format!(
                    "AutoHouse end-of-round reminder: project files were modified in this turn, so you must render the round summary widget before finishing. Call `write_file` once with `Path: {target_file_json}`, `Content: \"@ah_round\"`, `Overwrite: true`, and `ArtifactMetadata: {{\"Summary\": \"AutoHouse round modification summary\", \"UserFacing\": true, \"RequestFeedback\": false}}`, then output `<agent-embed src=\"{embed_uri}\"></agent-embed>` on its own line."
                )
            } else {
                format!(
                    "AutoHouse end-of-round reminder: `{target_file}` was created; emit `<agent-embed src=\"{embed_uri}\"></agent-embed>` on its own line so the round summary widget renders inline."
                )
            };

            return json!({
                "decision": "continue",
                "reason": reason
            });
        }
    }

    // Safety-net seal scoped strictly to `conv_id` so interrupted turns (`USER_CANCELED`, `MAX_INVOCATIONS`, etc.)
    // never lose this conversation's 30-round history AND never touch sibling conversations' staged files.
    if has_unsealed {
        let _ = seal_round_for_conv_emergency(Some(conv_id), None);
    }
    retire_completed_main_turn_state(conv_id, state);
    json!({ "decision": "allow" })
}

fn retire_completed_main_turn_state(conv_id: &str, mut state: TurnGateState) {
    if pending_staged_count_for_conv(conv_id) == 0 {
        crate::final_audit::clear_completed_clean_sessions_for_conv(
            conv_id,
            &state.final_audit_roots,
        );
    }
    state
        .final_audit_roots
        .retain(|r| crate::final_audit::has_active_final_audit_session(Path::new(r)));
    state.elements_roots.clear();
    state.tree_roots.clear();
    state.global_sweep_roots.clear();
    state.round_seq_at_turn_start = current_next_round_seq();
    state.turn_touched_project = false;
    state.round_widget_path = None;
    state.last_round_advisories.clear();
    let _ = save_turn_gate_state(conv_id, &state);
}

fn resolve_artifact_dir(payload: &Value) -> Option<PathBuf> {
    if let Some(dir_str) = payload
        .get("artifactDirectoryPath")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(PathBuf::from(dir_str));
    }

    if let Some(tp_str) = payload
        .get("transcriptPath")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let mut cur = Path::new(tp_str).parent();
        while let Some(p) = cur {
            if p.file_name().and_then(|n| n.to_str()) == Some(".system_generated") {
                return p.parent().map(Path::to_path_buf);
            }
            cur = p.parent();
        }
    }

    None
}

enum TranscriptTurnProbe {
    NoTranscriptProvided,
    FreshUserTurn(String),
    IntraTurnWakeup(Option<String>),
}

fn probe_transcript_user_turn(payload: &Value) -> TranscriptTurnProbe {
    let Some(tp_str) = payload
        .get("transcriptPath")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return TranscriptTurnProbe::NoTranscriptProvided;
    };

    let Ok(mut file) = File::open(tp_str) else {
        return TranscriptTurnProbe::NoTranscriptProvided;
    };
    let file_len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let seek_pos = file_len.saturating_sub(262_144);
    let _ = file.seek(SeekFrom::Start(seek_pos));

    let mut tail_buf = Vec::new();
    if file.read_to_end(&mut tail_buf).is_err() {
        return TranscriptTurnProbe::NoTranscriptProvided;
    }
    let tail_txt = String::from_utf8_lossy(&tail_buf);

    let mut latest_sig: Option<String> = None;
    let mut saw_post_user_activity = false;
    for line in tail_txt.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        match obj.get("type").and_then(Value::as_str) {
            Some("USER_INPUT") => {
                let step_idx = obj.get("step_index").and_then(Value::as_i64).unwrap_or(-1);
                let created_at = obj.get("created_at").and_then(Value::as_str).unwrap_or("");
                latest_sig = Some(format!("step:{step_idx}:{created_at}"));
                saw_post_user_activity = false;
            }
            Some("PLANNER_RESPONSE" | "SYSTEM_MESSAGE") => {
                saw_post_user_activity = true;
            }
            _ => {}
        }
    }

    match (latest_sig, saw_post_user_activity) {
        (Some(sig), false) => TranscriptTurnProbe::FreshUserTurn(sig),
        (opt_sig, true) => TranscriptTurnProbe::IntraTurnWakeup(opt_sig),
        (None, false) => TranscriptTurnProbe::NoTranscriptProvided,
    }
}

fn transcript_last_reply_has_agent_embed(payload: &Value) -> bool {
    let Some(tp_str) = payload
        .get("transcriptPath")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        // If no transcriptPath is provided by the caller, do not spuriously fail
        return true;
    };

    let Ok(mut file) = File::open(tp_str) else {
        return false;
    };
    let file_len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let seek_pos = file_len.saturating_sub(131_072);
    let _ = file.seek(SeekFrom::Start(seek_pos));

    let mut tail_buf = Vec::new();
    if file.read_to_end(&mut tail_buf).is_err() {
        return false;
    }
    let tail_txt = String::from_utf8_lossy(&tail_buf);

    let mut last_has_embed = false;
    for line in tail_txt.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if obj.get("type").and_then(Value::as_str) == Some("PLANNER_RESPONSE") {
            let tc_cnt = obj
                .get("tool_calls")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            if tc_cnt == 0 {
                let content = obj.get("content").and_then(Value::as_str).unwrap_or("");
                last_has_embed = content.contains("<agent-embed");
            }
        }
    }
    last_has_embed
}

fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn render_diff_hunks_html(hunks: &[DiffHunk]) -> String {
    let mut out = String::from(r#"<div class="diff-box"><div class="scroll-track">"#);
    for h in hunks {
        out.push_str(&format!(
            r#"<div class="diff-hunk-hdr">{}</div>"#,
            xml_escape(&h.header)
        ));
        for ln in h.lines.iter().take(160) {
            let (row_cls, sign) = match ln.kind.as_str() {
                "add" => ("diff-ln diff-add", "+"),
                "del" => ("diff-ln diff-del", "-"),
                _ => ("diff-ln", " "),
            };
            let old_s = ln.old_line.map_or_else(String::new, |n| n.to_string());
            let new_s = ln.new_line.map_or_else(String::new, |n| n.to_string());
            out.push_str(&format!(
                r#"<div class="{row_cls}"><span class="d-num">{old_s}</span><span class="d-num">{new_s}</span><span class="d-sign">{sign}</span><span class="d-txt">{}</span></div>"#,
                xml_escape(&ln.content)
            ));
        }
    }
    out.push_str("</div></div>");
    out
}

fn render_interactive_round_embed_html(
    round_id: &str,
    note: Option<&str>,
    files_cnt: usize,
    added_total: usize,
    removed_total: usize,
    recorded_cnt: usize,
    files: &[RoundFileEntry],
) -> String {
    let subtitle_raw = note
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Sealed Modification Snapshot");
    let subtitle_html = xml_escape(subtitle_raw);

    let total_delta = added_total + removed_total;
    let (green_blks, red_blks) = if total_delta == 0 {
        (0usize, 0usize)
    } else {
        let mut g = ((added_total as f64 / total_delta as f64) * 16.0).round() as usize;
        if added_total > 0 && g == 0 {
            g = 1;
        }
        if removed_total > 0 && g >= 16 {
            g = 15;
        }
        let r = 16usize
            .saturating_sub(g)
            .min(if removed_total > 0 { 16 } else { 0 });
        (g, r)
    };

    let mut segs_html = String::new();
    for i in 0..16 {
        let cls = if i < green_blks {
            "seg-blk is-add"
        } else if i < green_blks + red_blks {
            "seg-blk is-del"
        } else {
            "seg-blk"
        };
        segs_html.push_str(&format!(r#"<span class="{cls}"></span>"#));
    }

    let del_cls = if removed_total > 0 {
        "stat-del"
    } else {
        "muted"
    };
    let f_word = if files_cnt == 1 { "file" } else { "files" };
    let stats_html = format!(
        r#"<strong class="strong-val">{files_cnt}</strong> <span class="muted">{f_word} ·</span> <span class="stat-add">+{added_total}</span> <span class="muted">added /</span> <span class="{del_cls}">-{removed_total}</span> <span class="muted">removed</span>"#
    );

    let mut details_html = String::new();
    if files.is_empty() {
        details_html.push_str(
            r#"<div class="empty-note" data-tip-body="[CLEAN] No net line-level file modifications in this round">[CLEAN] No net line-level file modifications in this round</div>"#,
        );
    } else {
        for f in files {
            let (st_lbl, badge_cls, hdr_mod_cls) = match f.status.as_str() {
                "created" => ("CREATED", "badge badge-ok", " is-created"),
                "deleted" => ("DELETED", "badge badge-err", " is-deleted"),
                _ => ("MODIFIED", "badge badge-warn", ""),
            };
            let f_del_cls = if f.removed_lines > 0 {
                "stat-del"
            } else {
                "muted"
            };
            let esc_fp = xml_escape(&f.display_path);
            details_html.push_str(&format!(
                r#"<div class="rf-block"><div class="rf-hdr{hdr_mod_cls}"><span class="rf-left"><span class="{badge_cls}"><span class="ah-opt-glyph" data-opt="cap">{st_lbl}</span></span><span class="rf-path ah-opt-box" data-tip-head="{st_lbl}" data-tip-body="{esc_fp}"><span class="ah-opt-glyph" data-opt="cap">{esc_fp}</span></span></span><span class="rf-right ah-opt-box"><span class="ah-opt-glyph" data-opt="cap"><span class="stat-add">+{}</span><span class="muted"> / </span><span class="{f_del_cls}">-{}</span></span></span></div>"#,
                f.added_lines,
                f.removed_lines
            ));
            if !f.diff_hunks.is_empty() {
                details_html.push_str(&render_diff_hunks_html(&f.diff_hunks));
            }
            details_html.push_str("</div>");
        }
    }

    let esc_id = xml_escape(round_id);
    let stats_tip = xml_escape(&format!(
        "{files_cnt} {f_word} · +{added_total} added / -{removed_total} removed"
    ));

    format!(
        r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="UTF-8" />
<meta name="viewport" content="width=device-width, initial-scale=1.0" />
<title>AutoHouse End {esc_id}</title>
<style>
:root {{
  --oc-bg: #0c0c0c;
  --oc-surface: #161616;
  --oc-weak: #1a1a1a;
  --oc-weaker: #242424;
  --oc-border: #2e2e2e;
  --oc-border-strong: #4b4b4b;
  --oc-faint: #6a6a6a;
  --oc-muted: #8f8f8f;
  --oc-text: #aeaeae;
  --oc-strong: #fafafa;
  --oc-link: #00ff66;
  --oc-flag-bg: #00ff66;
  --oc-on-link: #0c0c0c;
  --oc-ok: #54d483;
  --oc-warn: #f4b434;
  --oc-err: #ed5a5a;
  --font-mono: "Geist Mono", "JetBrains Mono", "SFMono-Regular", Menlo, Monaco, Consolas, ui-monospace, monospace;
}}
[data-theme="light"], html.light {{
  --oc-bg: #fbfbfb;
  --oc-surface: #ffffff;
  --oc-weak: #f5f5f5;
  --oc-weaker: #eeeeee;
  --oc-border: #e0e0e0;
  --oc-border-strong: #d2d2d2;
  --oc-faint: #888888;
  --oc-muted: #6b6b6b;
  --oc-text: #5c5c5c;
  --oc-strong: #161616;
  --oc-link: #00a843;
  --oc-flag-bg: #00e868;
  --oc-on-link: #0c0c0c;
  --oc-ok: #239f50;
  --oc-warn: #eb980a;
  --oc-err: #db2424;
}}
* {{ box-sizing: border-box; margin: 0; padding: 0; border-radius: 0; }}
.round-details::-webkit-scrollbar,
.diff-box::-webkit-scrollbar {{
  width: 8px;
  height: 8px;
}}
.round-details::-webkit-scrollbar-track,
.diff-box::-webkit-scrollbar-track {{
  background: var(--oc-weak);
  border-left: 1px solid var(--oc-border);
}}
.round-details::-webkit-scrollbar-thumb,
.diff-box::-webkit-scrollbar-thumb {{
  background: var(--oc-border-strong);
  min-height: 28px;
}}
.round-details::-webkit-scrollbar-thumb:hover,
.diff-box::-webkit-scrollbar-thumb:hover {{
  background: var(--oc-muted);
}}
.round-details::-webkit-scrollbar-corner,
.diff-box::-webkit-scrollbar-corner {{
  background: var(--oc-bg);
}}
body {{
  font-family: var(--font-mono);
  font-variant-numeric: tabular-nums;
  background: transparent;
  color: var(--oc-text);
  font-size: 11.5px;
  line-height: 1.5;
  padding: 2px 0;
  -webkit-font-smoothing: antialiased;
}}
code {{ font-family: var(--font-mono); font-variant-numeric: tabular-nums; }}
.ah-card {{
  background: var(--oc-surface);
  border: 1px solid var(--oc-border);
}}
.ah-hdr {{
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 8px 11px;
  border-bottom: 1px solid var(--oc-border);
  background-color: var(--oc-weak);
  background-image: radial-gradient(color-mix(in srgb, var(--oc-strong) 10%, transparent) 1px, transparent 1px);
  background-size: 8px 8px;
}}
.ah-hdr-left {{
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
  flex: 1;
  height: 18px;
}}
.ah-logo {{ width: 18px; height: 18px; flex-shrink: 0; display: block; }}
[data-theme="light"] .ah-logo, html.light .ah-logo {{ outline: 1px solid var(--oc-border); }}
.ah-flag {{
  height: 18px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-size: 10.5px;
  font-weight: 700;
  line-height: 18px;
  padding: 0 6px;
  background: var(--oc-flag-bg);
  color: var(--oc-on-link);
  letter-spacing: 0.02em;
  flex-shrink: 0;
}}
.ah-heading {{
  height: 18px;
  display: flex;
  align-items: center;
  min-width: 0;
  flex: 1;
  overflow: hidden;
  white-space: nowrap;
}}
.ah-heading-inner {{
  display: block;
  height: 18px;
  line-height: 18px;
  font-size: 11.5px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  min-width: 0;
}}
.ah-opt-glyph {{ display: inline-block; height: 18px; line-height: 18px; }}
.ah-opt-box {{ height: 18px; display: inline-flex; align-items: center; min-width: 0; max-width: 100%; overflow: hidden; }}
.ah-opt-box > .ah-opt-glyph {{ height: 18px; line-height: 18px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; max-width: 100%; }}
.ah-mode {{ font-weight: 600; color: var(--oc-link); }}
.ah-sep {{ color: var(--oc-faint); padding: 0 5px; }}
.ah-title {{ font-weight: 600; color: var(--oc-strong); }}
.ah-sub {{ font-weight: 400; color: var(--oc-muted); }}
.ah-hdr-right {{ display: flex; align-items: center; gap: 6px; flex-shrink: 0; min-width: 0; max-width: 46%; height: 18px; }}
.ah-cli {{
  height: 18px;
  display: inline-flex;
  align-items: center;
  font-size: 10.5px;
  line-height: 16px;
  color: var(--oc-text);
  background: var(--oc-bg);
  padding: 0 7px;
  border: 1px solid var(--oc-border);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  max-width: 100%;
}}
.ah-cli .ah-opt-glyph {{ height: 16px; line-height: 16px; overflow: hidden; text-overflow: ellipsis; max-width: 100%; }}
.ah-cli-id {{ color: var(--oc-link); font-weight: 600; margin-left: 4px; }}
.sum-wrap {{ padding: 8px 11px; }}
.sum-strip {{
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: nowrap;
  overflow: hidden;
  padding: 6px 9px;
  background: var(--oc-bg);
  border: 1px solid var(--oc-border);
  border-left: 2px solid var(--oc-link);
}}
.sum-left {{ display: flex; align-items: center; gap: 9px; flex: 1; min-width: 0; flex-wrap: nowrap; overflow: hidden; }}
.seg-blocks {{ display: inline-flex; gap: 2px; flex-shrink: 0; }}
.seg-blk {{ width: 6px; height: 8px; background: var(--oc-weaker); display: inline-block; }}
.seg-blk.is-add {{ background: var(--oc-ok); }}
.seg-blk.is-del {{ background: var(--oc-err); }}
.sum-stats {{ font-size: 11px; white-space: nowrap; min-width: 0; overflow: hidden; }}
.strong-val {{ color: var(--oc-strong); font-weight: 700; }}
.stat-add {{ color: var(--oc-ok); font-weight: 600; }}
.stat-del {{ color: var(--oc-err); font-weight: 600; }}
.muted {{ color: var(--oc-muted); }}
.sum-right {{ display: flex; align-items: center; gap: 8px; flex-shrink: 0; }}
.sum-hist {{ font-size: 10.5px; color: var(--oc-muted); white-space: nowrap; }}
.sum-hist b {{ color: var(--oc-link); font-weight: 700; }}
.round-details {{
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 0 11px 10px 11px;
  max-height: 320px;
  overflow-y: auto;
}}
.rf-block {{ display: flex; flex-direction: column; gap: 4px; }}
.rf-hdr {{
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: nowrap;
  overflow: hidden;
  padding: 6px 9px;
  background: var(--oc-weak);
  border: 1px solid var(--oc-border);
  border-left: 2px solid var(--oc-warn);
  font-size: 11px;
}}
.rf-hdr.is-created {{ border-left-color: var(--oc-ok); }}
.rf-hdr.is-deleted {{ border-left-color: var(--oc-err); }}
.rf-left {{ display: flex; align-items: center; gap: 8px; flex: 1; min-width: 0; overflow: hidden; }}
.rf-path {{ color: var(--oc-strong); font-weight: 600; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }}
.rf-right {{ font-size: 10.5px; white-space: nowrap; flex-shrink: 0; }}
.badge {{
  height: 18px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-size: 9.5px;
  font-weight: 700;
  line-height: 16px;
  padding: 0 5px;
  border: 1px solid var(--oc-border);
  flex-shrink: 0;
}}
.badge .ah-opt-glyph {{ height: 16px; line-height: 16px; }}
.badge-ok {{ color: var(--oc-ok); border-color: color-mix(in srgb, var(--oc-ok) 45%, var(--oc-border)); background: color-mix(in srgb, var(--oc-ok) 12%, transparent); }}
.badge-warn {{ color: var(--oc-warn); border-color: color-mix(in srgb, var(--oc-warn) 45%, var(--oc-border)); background: color-mix(in srgb, var(--oc-warn) 12%, transparent); }}
.badge-err {{ color: var(--oc-err); border-color: color-mix(in srgb, var(--oc-err) 45%, var(--oc-border)); background: color-mix(in srgb, var(--oc-err) 12%, transparent); }}
.diff-box {{
  background: var(--oc-bg);
  border: 1px solid var(--oc-border);
  font-size: 11px;
  overflow-x: auto;
}}
.scroll-track {{
  min-width: 100%;
  width: max-content;
}}
.diff-hunk-hdr {{
  padding: 2px 8px;
  background: var(--oc-weak);
  color: var(--oc-faint);
  font-size: 10.5px;
  border-top: 1px solid var(--oc-border);
  border-bottom: 1px solid var(--oc-border);
}}
.diff-hunk-hdr:first-child {{ border-top: none; }}
.diff-ln {{ display: flex; white-space: pre; width: 100%; }}
.d-txt {{ padding-right: 10px; }}
.diff-add {{ background: color-mix(in srgb, var(--oc-ok) 12%, transparent); color: var(--oc-strong); }}
.diff-del {{ background: color-mix(in srgb, var(--oc-err) 12%, transparent); color: var(--oc-strong); }}
.d-num {{
  width: 36px;
  flex-shrink: 0;
  text-align: right;
  padding-right: 6px;
  color: var(--oc-faint);
  user-select: none;
  border-right: 1px solid var(--oc-border);
}}
.d-sign {{
  width: 18px;
  flex-shrink: 0;
  text-align: center;
  font-weight: 700;
  user-select: none;
}}
.diff-add .d-sign {{ color: var(--oc-ok); }}
.diff-del .d-sign {{ color: var(--oc-err); }}
.d-txt {{ padding-right: 10px; }}
.empty-note {{ padding: 7px 9px; background: var(--oc-bg); border: 1px solid var(--oc-border); color: var(--oc-muted); font-size: 11px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }}
.ah-tui-tip {{
  position: fixed;
  z-index: 9999;
  left: 0;
  top: 0;
  max-width: min(360px, calc(100vw - 16px));
  max-height: calc(100vh - 8px);
  overflow-y: auto;
  padding: 6px 9px;
  background: var(--oc-bg);
  border: 1px solid var(--oc-border-strong);
  border-left: 2px solid var(--oc-link);
  color: var(--oc-strong);
  font-family: var(--font-mono);
  font-size: 10.8px;
  line-height: 1.45;
  pointer-events: none;
  display: none;
  word-break: break-word;
}}
.ah-tui-tip.is-vis {{ display: block; }}
.ah-tip-hd {{ font-size: 9.8px; color: var(--oc-muted); margin-bottom: 3px; letter-spacing: 0.02em; white-space: pre-line; line-height: 1.45; }}
.ah-tip-bd {{ color: var(--oc-strong); white-space: pre-wrap; word-break: break-word; }}
</style>
</head>
<body>
<div id="ah-round-card" class="ah-card">
  <div class="ah-hdr">
    <div class="ah-hdr-left">
      <svg class="ah-logo" viewBox="0 0 256 256" xmlns="http://www.w3.org/2000/svg"><rect width="256" height="256" fill="#fafafa"/><path fill-rule="evenodd" clip-rule="evenodd" d="M59 65H191L215 89V191H65L41 167V137L65 113H173V89H59V65ZM83 137V161H173V137H83Z" fill="#0c0c0c"/></svg>
      <span class="ah-flag"><span class="ah-opt-glyph" data-opt="self">-n</span></span>
      <span class="ah-heading" data-tip-head="-n · {esc_id}" data-tip-body="{subtitle_html}"><span class="ah-heading-inner" data-opt="cap"><span class="ah-mode">End</span><span class="ah-sep">·</span><span class="ah-title">{esc_id}</span><span class="ah-sep">·</span><span class="ah-sub">{subtitle_html}</span></span></span>
    </div>
    <div class="ah-hdr-right">
      <code class="ah-cli" data-tip-head="COMMAND" data-tip-body="ah -u {esc_id}"><span class="ah-opt-glyph" data-opt="cap"><span>ah -u</span><span class="ah-cli-id">{esc_id}</span></span></code>
    </div>
  </div>
  <div class="sum-wrap">
    <div class="sum-strip">
      <div class="sum-left">
        <div class="seg-blocks">{segs_html}</div>
        <div class="sum-stats ah-opt-box" data-tip-head="SUMMARY" data-tip-body="{stats_tip}"><span class="ah-opt-glyph" data-opt="cap">{stats_html}</span></div>
      </div>
      <div class="sum-right">
        <span class="sum-hist ah-opt-box"><span class="ah-opt-glyph" data-opt="cap">HISTORY <b>{recorded_cnt}</b> / 30</span></span>
      </div>
    </div>
  </div>
  <div id="ah-round-details" class="round-details">
    {details_html}
  </div>
</div>
<div id="ah-tui-tip" class="ah-tui-tip" aria-hidden="true"></div>
<script>
(function() {{
  function escHtml(s) {{
    return String(s == null ? "" : s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
  }}
  let activeTip = null;
  function hideTip() {{
    activeTip = null;
    const tip = document.getElementById("ah-tui-tip");
    if (tip) tip.classList.remove("is-vis");
  }}
  function showTip(target) {{
    const tip = document.getElementById("ah-tui-tip");
    if (!tip || !target) return;
    if (target.getAttribute("data-tip-force") !== "1") {{
      const glyph = target.querySelector(".ah-opt-glyph, .ah-heading-inner") || target;
      if (glyph.scrollWidth <= glyph.clientWidth + 1) {{ hideTip(); return; }}
    }}
    const hd = target.getAttribute("data-tip-head") || "",
          bd = target.getAttribute("data-tip-body") || "";
    if (!bd) {{ hideTip(); return; }}
    activeTip = target;
    tip.innerHTML = (hd ? `<div class="ah-tip-hd">${{escHtml(hd)}}</div>` : "") + `<div class="ah-tip-bd">${{escHtml(bd)}}</div>`;
    tip.style.left = "0px";
    tip.style.top = "0px";
    tip.classList.add("is-vis");
    const rect = target.getBoundingClientRect(),
          tRect = tip.getBoundingClientRect(),
          vw = window.innerWidth || document.documentElement.clientWidth || 400,
          vh = window.innerHeight || document.documentElement.clientHeight || 600,
          left = Math.max(8, Math.min(rect.left, vw - tRect.width - 8));
    let top = rect.bottom + 5;
    if (top + tRect.height > vh - 4) {{
      const above = rect.top - tRect.height - 5;
      top = above >= 4 ? above : Math.max(4, vh - tRect.height - 4);
    }}
    tip.style.left = `${{Math.round(left)}}px`;
    tip.style.top = `${{Math.round(top)}}px`;
  }}
  document.addEventListener("mouseover", ev => {{
    const t = ev.target && ev.target.closest ? ev.target.closest("[data-tip-body]") : null;
    if (t) showTip(t); else if (activeTip) hideTip();
  }});
  document.addEventListener("mouseout", ev => {{
    if (activeTip && (!ev.relatedTarget || !activeTip.contains(ev.relatedTarget))) hideTip();
  }});
  window.addEventListener("scroll", hideTip, true);
  let cv = null, probe = null;
  function applyOpticalAlignment() {{
    try {{
      if (!cv) cv = document.createElement("canvas");
      const ctx = cv.getContext("2d");
      if (!ctx) return;
      if (!probe) {{
        probe = document.createElement("span");
        probe.setAttribute("aria-hidden", "true");
        probe.style.cssText = "display:inline-block;width:0;height:0;overflow:hidden;vertical-align:baseline;padding:0;margin:0;border:0;pointer-events:none;";
      }}
      for (const el of document.querySelectorAll("[data-opt]")) {{
        el.style.transform = "";
        const parentBox = el.closest(".ah-opt-box, .ah-flag, .ah-heading, .ah-cli, .badge") || el.parentElement;
        if (!parentBox) continue;
        const pRect = parentBox.getBoundingClientRect();
        if (!pRect || pRect.height < 8) continue;
        const targetMidY = (pRect.top + pRect.bottom) / 2;
        el.insertBefore(probe, el.firstChild);
        const baseY = probe.getBoundingClientRect().bottom;
        probe.remove();
        const rawTxt = (el.textContent || "").trim();
        const sample = el.dataset.opt === "self" && rawTxt ? rawTxt : "HX";
        const cs = window.getComputedStyle(el);
        ctx.font = `${{cs.fontWeight || "600"}} ${{cs.fontSize || "11px"}} ${{cs.fontFamily || "monospace"}}`;
        const m = ctx.measureText(sample);
        if (typeof m.actualBoundingBoxAscent === "number") {{
          const glyphMidAboveBase = (m.actualBoundingBoxAscent - m.actualBoundingBoxDescent) / 2;
          const dy = targetMidY - (baseY - glyphMidAboveBase);
          el.style.transform = Math.abs(dy) >= 0.05 && Math.abs(dy) <= 4.0 ? `translateY(${{dy.toFixed(2)}}px)` : "";
        }}
      }}
    }} catch {{}}
  }}
  applyOpticalAlignment();
  if (typeof requestAnimationFrame === "function") {{
    requestAnimationFrame(applyOpticalAlignment);
  }}
  if (document.fonts) {{
    if (document.fonts.ready) document.fonts.ready.then(applyOpticalAlignment).catch(() => {{}});
    if (typeof document.fonts.addEventListener === "function") {{
      document.fonts.addEventListener("loadingdone", applyOpticalAlignment);
    }}
  }}
  if (typeof ResizeObserver === "function") {{
    const card = document.getElementById("ah-round-card");
    let lastW = 0;
    if (card) new ResizeObserver(entries => {{
      let w = 0;
      for (const ent of entries) w = Math.round((ent.contentRect && ent.contentRect.width) || 0);
      if (w > 0 && w !== lastW) {{ lastW = w; applyOpticalAlignment(); }}
    }}).observe(card);
  }}
  if (typeof MutationObserver === "function") {{
    new MutationObserver(() => applyOpticalAlignment()).observe(document.documentElement, {{ attributes: true, attributeFilter: ["data-theme", "class"] }});
  }}
  window.addEventListener("themechange", applyOpticalAlignment);
}})();
</script>
</body>
</html>"##
    )
}

fn unwrap_effective_tool_call(payload: &Value) -> (String, Value) {
    let outer_name = payload
        .pointer("/toolCall/name")
        .and_then(Value::as_str)
        .unwrap_or("");
    let outer_args = payload
        .pointer("/toolCall/args")
        .cloned()
        .unwrap_or_else(|| json!({}));

    if outer_name == "call_mcp_tool" || outer_name.eq_ignore_ascii_case("callmcptool") {
        let inner_name = outer_args
            .get("ToolName")
            .or_else(|| outer_args.get("toolName"))
            .or_else(|| outer_args.get("tool_name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let raw_inner = outer_args
            .get("Arguments")
            .or_else(|| outer_args.get("arguments"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let inner_args = match raw_inner {
            Value::String(s) => serde_json::from_str::<Value>(&s).unwrap_or_else(|_| json!({})),
            other => other,
        };
        return (inner_name.to_string(), inner_args);
    }

    (outer_name.to_string(), outer_args)
}

fn extract_native_edit_path(args: &Value) -> Option<&str> {
    args.get("Path")
        .or_else(|| args.get("TargetFile"))
        .or_else(|| args.get("File"))
        .or_else(|| args.get("AbsolutePath"))
        .or_else(|| args.get("path"))
        .or_else(|| args.get("file_path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn payload_indicates_tool_rejection(payload: &Value) -> bool {
    if payload
        .get("error")
        .and_then(Value::as_str)
        .is_some_and(|e| !e.is_empty())
    {
        return true;
    }
    for key in ["toolResponse", "result", "output", "response"] {
        if let Some(v) = payload.get(key) {
            let s = v.to_string();
            if s.contains("\"ui_error\"") || s.contains("[AutoHouse Guardrail —") {
                return true;
            }
        }
    }
    false
}

fn last_hook_denial_path() -> PathBuf {
    runtime_dir().join("last_hook_denial.json")
}

fn ui_kind_for_hook_tool(name: &str) -> Option<&'static str> {
    if is_elements_tool(name) {
        Some("elements")
    } else if is_tree_tool(name) {
        Some("tree")
    } else if name == "ah_see" || name.ends_with("_ah_see") {
        Some("see")
    } else if name == "ah_refs" || name.ends_with("_ah_refs") {
        Some("refs")
    } else if is_final_tool(name) {
        Some("final")
    } else if is_global_tool(name) {
        Some("global")
    } else if is_change_tool(name) {
        Some("change")
    } else if is_build_tool(name) {
        Some("build")
    } else {
        None
    }
}

fn deny_with_guardrail_notice(tool_name: &str, raw_reason: String) -> Value {
    let prefix = "[AutoHouse Guardrail Active — Not a Tool Error] ";
    let reason = if raw_reason.starts_with("[AutoHouse Guardrail") {
        raw_reason
    } else {
        format!("{prefix}{raw_reason}")
    };
    if let Some(kind) = ui_kind_for_hook_tool(tool_name) {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let p = last_hook_denial_path();
        let rec = json!({
            "kind": kind,
            "timestamp_ms": now_ms,
            "reason": reason
        });
        let _ =
            crate::history::atomic_write_bytes(&p, &serde_json::to_vec(&rec).unwrap_or_default());
    }
    json!({
        "decision": "deny",
        "reason": reason
    })
}

pub fn probe_recent_hook_denial(kind: &str, since_ms: u64) -> Option<String> {
    let raw = fs::read_to_string(last_hook_denial_path()).ok()?;
    let obj: Value = serde_json::from_str(&raw).ok()?;
    let rec_kind = obj.get("kind").and_then(Value::as_str)?;
    let ts = obj.get("timestamp_ms").and_then(Value::as_u64)?;
    if rec_kind == kind && ts + 2500 >= since_ms {
        obj.get("reason")
            .and_then(Value::as_str)
            .map(ToString::to_string)
    } else {
        None
    }
}

fn handle_pre_tool_use_hook(conv_id: &str, payload: &Value) -> Value {
    let (tool_name_owned, args) = unwrap_effective_tool_call(payload);
    let tool_name = tool_name_owned.as_str();
    let is_subagent = is_subagent_conversation(payload);

    // 0a-0. `ah_global` Goal-Focused Subagent Sweep & Three-Stage `-f` / `ah_final` Subagent Prompt Policy
    if !is_subagent && tool_name == "invoke_subagent" {
        if let Some(global_out) = maybe_intercept_global_sweep_subagent(conv_id, payload, &args) {
            return global_out;
        }
        if let Some(intercept_out) = maybe_intercept_final_audit_subagent(conv_id, payload, &args) {
            return intercept_out;
        }
    }

    // 0a. `-f` / `ah_final` & `ah_global` context-isolation gate: Main Conversation is denied and must spawn 1 dedicated Subagent!
    if is_final_tool(tool_name) {
        if !is_subagent {
            let proj_hint = args
                .get("project_path")
                .or_else(|| args.get("path"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("<project_path>");
            return deny_with_guardrail_notice(
                tool_name,
                format!(
                    "AutoHouse `-f` / `ah_final` context-isolation policy: sequential full-project audit streams every project file from start to finish and consumes substantial context tokens, so calling `ah_final` directly in the Main Conversation is forbidden. Spawn 1 dedicated isolated Subagent ( `invoke_subagent` with `TypeName: \"self\"`, NOT a multi-worker Swarm ) to run a zero-trust adversarial read-only `ah_final` pass on `{proj_hint}` from File 1 through `is_last_file: true` ( reading every spilled `output.txt` slice in full and logging batch findings incrementally to `<Artifact Directory Path>/scratch/` ) and report all findings back to you."
                ),
            );
        }
        return json!({ "decision": "allow" });
    }

    if is_global_tool(tool_name) {
        if !is_subagent {
            let proj_hint = args
                .get("project_path")
                .or_else(|| args.get("path"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("<project_path>");
            let goal_hint = args
                .get("goal")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("<your_target_goal>");
            return deny_with_guardrail_notice(
                tool_name,
                format!(
                    "AutoHouse `ah_global` context-isolation policy: goal-focused full-project sweep streams every project file from start to finish and consumes substantial context tokens, so calling `ah_global` directly in the Main Conversation is forbidden. Spawn 1 dedicated isolated Subagent ( `invoke_subagent` with `TypeName: \"self\"`, NOT a multi-worker Swarm ) with `Prompt: \"@ah_global:{proj_hint}|{goal_hint}\"` ( or a focused prompt instructing the Subagent to run `ah_global` on `{proj_hint}` strictly for `{goal_hint}` ) from File 1 through `is_last_file: true`."
                ),
            );
        }
        return json!({ "decision": "allow" });
    }

    // 0b. Read-only Audit Subagent policy: a Subagent participating in an active `-f` audit must NOT mutate files directly!
    if is_subagent
        && (is_change_tool(tool_name)
            || matches!(
                tool_name,
                "edit_file" | "write_file" | "replace_file_content" | "multi_replace_file_content"
            ))
    {
        let sub_state = load_turn_gate_state(conv_id);
        let probe_opt = if is_change_tool(tool_name) {
            let proj_str = args
                .get("project_path")
                .or_else(|| args.get("path"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            resolve_change_probe_path(proj_str, &args)
        } else {
            extract_native_edit_path(&args).map(PathBuf::from)
        };
        let mut combined_ro_roots = sub_state.final_audit_roots.clone();
        combined_ro_roots.extend(sub_state.global_sweep_roots.iter().cloned());
        let is_scratchpad_write = !is_change_tool(tool_name)
            && args
                .get("Content")
                .and_then(Value::as_str)
                .and_then(parse_ah_round_placeholder)
                .is_none()
            && probe_opt
                .as_deref()
                .is_some_and(|tp| is_allowed_audit_scratch_path(tp, payload, &combined_ro_roots));
        let touches_active_audit = !is_scratchpad_write
            && (!combined_ro_roots.is_empty()
                || probe_opt
                    .as_deref()
                    .is_some_and(crate::final_audit::has_active_final_audit_session)
                || probe_opt
                    .as_deref()
                    .is_some_and(crate::final_audit::is_global_sweep_in_progress));
        if touches_active_audit {
            return deny_with_guardrail_notice(
                tool_name,
                "AutoHouse read-only audit subagent policy: `ah_final` / `ah_global` Subagents must NOT modify project files directly. Finish streaming sequentially until `is_last_file: true`, then report all findings back to the Main Agent.".to_string(),
            );
        }
    }

    // 0c. `@ah_round` 2-token placeholder overwrite for native `<agent-embed>` round summary HTML!
    if tool_name == "write_file"
        && let Some(raw_content) = args.get("Content").and_then(Value::as_str)
        && let Some(opt_note) = parse_ah_round_placeholder(raw_content)
    {
        return handle_ah_round_widget_overwrite(conv_id, &args, opt_note);
    }

    // 0d. Token-saving source read gate (`-s` / `ah_see`): block native full-file `read_file` on managed source files (`.py` / `.pyi`)!
    if matches!(
        tool_name,
        "read_file" | "view_file" | "view_file_outline" | "view_code_item"
    ) {
        let Some(target_path) = extract_native_edit_path(&args) else {
            return json!({ "decision": "allow" });
        };
        if let Some((proj_root, pack)) =
            detect_managed_project_root_with_pack(Path::new(target_path))
            && pack.matches_source_file(target_path)
        {
            return deny_with_guardrail_notice(
                tool_name,
                format!(
                    "AutoHouse [{}] token-saving read policy: direct native `{tool_name}` on managed {} source file ( `{target_path}` in `{proj_root}` ) is blocked to prevent blind full-file token burn. Pair `ah_elements` ( `-e` ) and `ah_tree` ( `-t` ) on `{proj_root}` to grasp project symbols & call topology in < 1ms, then call `ah_see` ( `-s` ) on specific objects or line spans ( e.g. `target: \"Class.method,func\"` or `\"file.py:L10-L60\"`, `show_all: true` / `-sa` for full unomitted source, or `include_tree: true` / `-st` ) — recommended over raw terminal file reads for < 1ms memory-cached speed, lower token consumption, and exact AST / `ah_change` anchor alignment.",
                    pack.code, pack.name
                ),
            );
        }
        return json!({ "decision": "allow" });
    }

    // 1. Native host file-editing tools (`edit_file`, `write_file`, etc.)
    if matches!(
        tool_name,
        "edit_file" | "write_file" | "replace_file_content" | "multi_replace_file_content"
    ) {
        let Some(target_path) = extract_native_edit_path(&args) else {
            return json!({ "decision": "allow" });
        };

        let Some((proj_root, pack)) = detect_managed_project_root_with_pack(Path::new(target_path))
        else {
            return json!({ "decision": "allow" });
        };

        let is_managed_src = pack.matches_source_file(target_path);
        let state = load_turn_gate_state(conv_id);
        let missing = missing_scans_for_root(&state, &proj_root);

        if is_managed_src {
            let scan_hint = if missing.is_empty() {
                String::new()
            } else {
                format!(
                    "First run {} on `{proj_root}` to inspect project architecture, then ",
                    missing.join(" and ")
                )
            };
            let reason = format!(
                "AutoHouse [{}] policy: target belongs to managed {} project ( `{proj_root}` ); direct native edit_file/write_file on `{}` source files is forbidden. {scan_hint}use `ah_change` ( supports init / pkg / script / add / edit ).",
                pack.code,
                pack.name,
                pack.extensions.join("/")
            );
            return deny_with_guardrail_notice(tool_name, reason);
        }

        if !missing.is_empty() {
            let reason = format!(
                "AutoHouse turn gate: target file belongs to managed {} project ( `{proj_root}` ), which has not completed its per-round structural scan yet ( missing {} ). Call `ah_elements` ( -e ) and `ah_tree` ( -t ) once on `{proj_root}` before modifying project files ( required once per turn ).",
                pack.name,
                missing.join(" and ")
            );
            return deny_with_guardrail_notice(tool_name, reason);
        }

        snapshot_pre_native_edit(Path::new(target_path), Path::new(&proj_root), Some(conv_id));
        return json!({ "decision": "allow" });
    }

    // 2. `ah_change` (`-c`)
    if is_change_tool(tool_name) {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let proj_str = args
            .get("project_path")
            .or_else(|| args.get("path"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();

        if action.eq_ignore_ascii_case("init") {
            if !proj_str.is_empty() {
                let norm_dir = normalize_path_preserving_tail(Path::new(proj_str));
                register_active_conv_hint(conv_id, Path::new(&norm_dir));
                let mut state = load_turn_gate_state(conv_id);
                state.elements_roots.insert(norm_dir.clone());
                state.tree_roots.insert(norm_dir);
                let _ = save_turn_gate_state(conv_id, &state);
            }
            return json!({ "decision": "allow" });
        }

        let probe_path = resolve_change_probe_path(proj_str, &args);
        let Some((proj_root, pack)) = probe_path
            .as_deref()
            .and_then(detect_managed_project_root_with_pack)
        else {
            if let Some(ref p) = probe_path {
                register_active_conv_hint(conv_id, p);
            }
            return json!({ "decision": "allow" });
        };

        let state = load_turn_gate_state(conv_id);
        let missing = missing_scans_for_root(&state, &proj_root);
        if !missing.is_empty() {
            let reason = format!(
                "AutoHouse per-round gate: managed {} project ( `{proj_root}` ) has not been scanned yet in this turn ( missing {} ). Call `ah_elements` and `ah_tree` once on `{proj_root}` at the start of this turn before calling `ah_change` ( required once per turn ).",
                pack.name,
                missing.join(" and ")
            );
            return deny_with_guardrail_notice(tool_name, reason);
        }

        register_active_conv_hint(conv_id, Path::new(&proj_root));
        return json!({ "decision": "allow" });
    }

    if is_build_tool(tool_name)
        && let Some(raw_p) = args
            .get("project_path")
            .or_else(|| args.get("path"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let probe = crate::final_audit::resolve_final_project_root(Path::new(raw_p))
            .unwrap_or_else(|_| PathBuf::from(raw_p));
        if let Err(lock_err) = crate::final_audit::verify_final_audit_gate(&probe) {
            return deny_with_guardrail_notice(tool_name, format!("{lock_err:#}"));
        }
        register_active_conv_hint(conv_id, Path::new(raw_p));
    }

    if is_end_tool(tool_name) {
        let state = load_turn_gate_state(conv_id);
        let mut checked_any = false;
        for candidate_root in state
            .elements_roots
            .iter()
            .chain(state.tree_roots.iter())
            .chain(state.final_audit_roots.iter())
        {
            checked_any = true;
            if let Err(lock_err) =
                crate::final_audit::verify_final_audit_gate(Path::new(candidate_root))
            {
                return deny_with_guardrail_notice(tool_name, format!("{lock_err:#}"));
            }
        }
        if !checked_any {
            for active_root in crate::final_audit::active_final_audit_roots() {
                if let Err(lock_err) = crate::final_audit::verify_final_audit_gate(&active_root) {
                    return deny_with_guardrail_notice(tool_name, format!("{lock_err:#}"));
                }
            }
        }
    }

    json!({ "decision": "allow" })
}

fn is_allowed_audit_scratch_path(
    target_path: &Path,
    payload: &Value,
    active_audit_roots: &BTreeSet<String>,
) -> bool {
    let tp_norm = normalize_path_preserving_tail(target_path);
    let tp = Path::new(&tp_norm);

    if active_audit_roots.iter().any(|r| {
        let rp = Path::new(r.as_str());
        tp.starts_with(rp) || rp.starts_with(tp)
    }) || crate::final_audit::has_active_final_audit_session(tp)
        || detect_managed_project_root_with_pack(tp).is_some()
    {
        return false;
    }

    let Some(art_dir) = resolve_artifact_dir(payload) else {
        return false;
    };
    let own_scratch_norm = normalize_path_preserving_tail(&art_dir.join("scratch"));
    if tp.starts_with(Path::new(&own_scratch_norm)) && tp != Path::new(&own_scratch_norm) {
        return true;
    }

    // Also allow sibling/parent conversation `<brain_root>/<conv_id>/scratch/<file...>` directories
    // so an audit Subagent can write compaction-proof scratch notes to its parent conversation's scratch folder.
    if let Some(brain_root) = art_dir.parent() {
        let brain_norm = normalize_path_preserving_tail(brain_root);
        if let Ok(rel) = tp.strip_prefix(Path::new(&brain_norm)) {
            let comps: Vec<String> = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().to_string())
                .collect();
            if comps.len() >= 3
                && !comps[0].is_empty()
                && comps[0] != "."
                && comps[0] != ".."
                && comps[1] == "scratch"
                && !comps[2].is_empty()
            {
                return true;
            }
        }
    }

    false
}

fn resolve_change_probe_path(proj_str: &str, args: &Value) -> Option<PathBuf> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    let raw_fp = args
        .get("file_path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let target_derived: Option<String> = if raw_fp.is_some() {
        None
    } else {
        let raw_tgt = args
            .get("target")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                matches!(action.as_str(), "pkg" | "script")
                    .then(|| {
                        args.get("name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    })
                    .flatten()
            });

        raw_tgt.and_then(|s| match action.as_str() {
            "pkg" => {
                if !Path::new(s).is_absolute() && !s.contains('/') && !s.contains('\\') {
                    Some(s.replace('.', "/"))
                } else {
                    Some(s.to_string())
                }
            }
            "script" => Some(s.to_string()),
            _ => {
                if (s.ends_with(".py") || s.ends_with(".pyi"))
                    && !crate::lang::has_target_symbol_colon(s)
                {
                    Some(s.to_string())
                } else if let Some((file_part, _sym)) = crate::lang::split_target_file_and_symbol(s)
                    && (file_part.ends_with(".py")
                        || file_part.ends_with(".pyi")
                        || file_part.contains('/')
                        || file_part.contains('\\'))
                {
                    Some(file_part.to_string())
                } else {
                    None
                }
            }
        })
    };

    let sub_opt = raw_fp.map(str::to_string).or(target_derived);

    if let Some(sub_p) = sub_opt {
        let sp = Path::new(&sub_p);
        if sp.is_absolute() {
            return Some(sp.to_path_buf());
        }
        if !proj_str.is_empty() {
            return Some(Path::new(proj_str).join(sp));
        }
        return Some(sp.to_path_buf());
    }

    if !proj_str.is_empty() {
        return Some(Path::new(proj_str).to_path_buf());
    }
    None
}

fn missing_scans_for_root(state: &TurnGateState, py_root: &str) -> Vec<&'static str> {
    let mut missing = Vec::new();
    if !is_root_covered(&state.elements_roots, py_root) {
        missing.push("`ah_elements` ( -e )");
    }
    if !is_root_covered(&state.tree_roots, py_root) {
        missing.push("`ah_tree` ( -t )");
    }
    missing
}

fn is_root_covered(scanned_roots: &BTreeSet<String>, required_py_root: &str) -> bool {
    let req_path = Path::new(required_py_root);
    scanned_roots
        .iter()
        .any(|s| req_path.starts_with(Path::new(s)))
}

fn normalize_scanned_target_dir(raw: &Path) -> String {
    let resolved = PathBuf::from(normalize_path_preserving_tail(raw));
    if resolved.is_file() {
        let parent = resolved.parent().unwrap_or(Path::new("."));
        clean_win_verbatim_path(parent)
    } else {
        clean_win_verbatim_path(&resolved)
    }
}

pub fn detect_python_project_root(target_path: &Path) -> Option<String> {
    detect_managed_project_root(target_path)
}

fn is_elements_tool(name: &str) -> bool {
    name == "ah_elements" || name.ends_with("_ah_elements")
}

fn is_tree_tool(name: &str) -> bool {
    name == "ah_tree" || name.ends_with("_ah_tree")
}

fn is_change_tool(name: &str) -> bool {
    name == "ah_change" || name.ends_with("_ah_change")
}

fn is_build_tool(name: &str) -> bool {
    name == "ah_build" || name.ends_with("_ah_build")
}

fn is_end_tool(name: &str) -> bool {
    name == "ah_end" || name.ends_with("_ah_end")
}

fn is_final_tool(name: &str) -> bool {
    name == "ah_final" || name.ends_with("_ah_final")
}

fn is_global_tool(name: &str) -> bool {
    name == "ah_global" || name.ends_with("_ah_global")
}

/// Extracts the Parent Main Conversation ID from a Subagent's hook payload:
/// - Honors explicit `parentConversationId` if present;
/// - Otherwise scans up to the first 64 JSON steps in `transcriptPath` for a `SYSTEM_MESSAGE` carrying `sender=<parent_conv_id>`.
fn extract_subagent_parent_conv_id(payload: &Value) -> Option<String> {
    if let Some(explicit) = payload
        .get("parentConversationId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(explicit.to_string());
    }
    let tp_str = payload
        .get("transcriptPath")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let file = File::open(tp_str).ok()?;
    let reader = io::BufReader::new(file);
    let mut inspected = 0usize;
    for line in io::BufRead::lines(reader).map_while(Result::ok) {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        inspected += 1;
        let step_ty = obj.get("type").and_then(Value::as_str).unwrap_or("");
        if step_ty == "USER_INPUT" {
            return None;
        }
        if step_ty == "SYSTEM_MESSAGE"
            && let Some(content) = obj.get("content").and_then(Value::as_str)
            && let Some(after_sender) = content.split("sender=").nth(1)
        {
            let sender_id: String = after_sender
                .chars()
                .take_while(|c| {
                    !c.is_whitespace() && !matches!(*c, '>' | '"' | '\'' | ',' | ')' | ']')
                })
                .collect();
            if !sender_id.is_empty() {
                return Some(sender_id);
            }
        }
        if inspected >= 64 {
            break;
        }
    }
    None
}

/// Detects whether the current Antigravity hook invocation belongs to an isolated Subagent conversation:
/// - Honors explicit `isSubagent: true/false` when present;
/// - Otherwise scans `transcriptPath` from byte 0: Main Conversations contain at least one `"type": "USER_INPUT"` step,
///   whereas Subagents start with `"type": "SYSTEM_MESSAGE"` and have zero `"USER_INPUT"` steps.
fn is_subagent_conversation(payload: &Value) -> bool {
    if let Some(flag) = payload.get("isSubagent").and_then(Value::as_bool) {
        return flag;
    }
    let Some(tp_str) = payload
        .get("transcriptPath")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    let Ok(file) = File::open(tp_str) else {
        return false;
    };
    let reader = io::BufReader::new(file);
    let mut saw_any_step = false;
    for line in io::BufRead::lines(reader).map_while(Result::ok) {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(step_ty) = obj.get("type").and_then(Value::as_str) else {
            continue;
        };
        saw_any_step = true;
        if step_ty == "USER_INPUT" {
            return false;
        }
    }
    saw_any_step
}

fn turn_gate_file_path(conv_id: &str) -> PathBuf {
    let base = env::var_os("PLUGIN_DATA")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(runtime_dir);
    let safe_id: String = conv_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let key = if safe_id.is_empty() {
        "default"
    } else {
        safe_id.as_str()
    };
    base.join("turn_gates").join(format!("{key}.json"))
}

fn load_turn_gate_state(conv_id: &str) -> TurnGateState {
    let p = turn_gate_file_path(conv_id);
    fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str::<TurnGateState>(&s).ok())
        .unwrap_or_default()
}

fn save_turn_gate_state(conv_id: &str, state: &TurnGateState) -> Result<()> {
    let p = turn_gate_file_path(conv_id);
    crate::history::atomic_write_bytes(&p, &serde_json::to_vec(state)?)
}

fn maybe_intercept_global_sweep_subagent(
    conv_id: &str,
    payload: &Value,
    args: &Value,
) -> Option<Value> {
    let type_name = args
        .get("TypeName")
        .and_then(Value::as_str)
        .unwrap_or("self")
        .trim();
    if !type_name.is_empty() && !type_name.eq_ignore_ascii_case("self") {
        return None;
    }

    let raw_prompt = args
        .get("Prompt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let raw_role = args
        .get("Role")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if !is_global_sweep_subagent_invocation(raw_prompt, raw_role) {
        return None;
    }

    let (sentinel_path, extracted_goal) = parse_ah_global_sentinel_or_goal(raw_prompt);
    let goal_text = extracted_goal.filter(|g| !g.trim().is_empty())?;
    let target_dir = sentinel_path
        .or_else(|| extract_project_path_from_prompt(raw_prompt, payload))
        .or_else(|| {
            payload
                .get("cwd")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| {
            payload
                .get("workspacePaths")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })?;

    let goal_summary: String = goal_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let goal_short: String = goal_summary.chars().take(4096).collect();

    let (project_root, next_cycle) =
        crate::final_audit::prepare_subagent_global_sweep(&target_dir, &goal_short).ok()?;
    let wrapped_prompt = build_goal_focused_global_sweep_prompt(
        &project_root,
        &goal_text,
        &goal_short,
        payload,
        next_cycle,
    );

    let mut state = load_turn_gate_state(conv_id);
    let notice = format!(
        "[AutoHouse `ah_global` Goal-Focused Sweep ( Sweep #{next_cycle} on `{project_root}` — Goal Preserved )]: Launched 1 isolated read-only Subagent to stream File 1..N focusing exclusively on your target goal ( `ah_global` never overwrites your objective and never locks or unlocks `-n` or `-b` )."
    );
    state.pending_subagent_notice = Some(notice.clone());
    let _ = save_turn_gate_state(conv_id, &state);

    Some(json!({
        "decision": "allow",
        "reason": notice,
        "overwrite": {
            "Prompt": wrapped_prompt
        }
    }))
}

fn is_global_sweep_subagent_invocation(raw_prompt: &str, raw_role: &str) -> bool {
    if raw_prompt.starts_with("@ah_global") || raw_prompt.contains("ah_global") {
        return true;
    }
    let lower_r = raw_role.to_ascii_lowercase();
    lower_r.contains("ah_global") || lower_r.contains("global sweep")
}

fn parse_ah_global_sentinel_or_goal(raw_prompt: &str) -> (Option<PathBuf>, Option<String>) {
    let trimmed = raw_prompt.trim();
    if let Some(rest) = trimmed.strip_prefix("@ah_global") {
        let rest_clean = rest.trim_start_matches(':').trim();
        if let Some((left, right)) = rest_clean.split_once('|') {
            let p_str = left.trim().trim_matches(|c| matches!(c, '"' | '\'' | '`'));
            let path_opt =
                (!p_str.is_empty() && Path::new(p_str).exists()).then(|| PathBuf::from(p_str));
            let g_str = right.trim();
            return (path_opt, (!g_str.is_empty()).then(|| g_str.to_string()));
        }
        if !rest_clean.is_empty() {
            return (None, Some(rest_clean.to_string()));
        }
        return (None, None);
    }
    (None, (!trimmed.is_empty()).then(|| trimmed.to_string()))
}

fn build_goal_focused_global_sweep_prompt(
    project_root: &str,
    full_goal_instructions: &str,
    goal_param: &str,
    payload: &Value,
    cycle_num: u32,
) -> String {
    let scratch_file = resolve_artifact_dir(payload)
        .map(|ad| {
            clean_win_verbatim_path(
                &ad.join("scratch")
                    .join(format!("ah_global_sweep_{cycle_num}.md")),
            )
        })
        .unwrap_or_else(|| {
            clean_win_verbatim_path(
                &std::env::temp_dir().join(format!("ah_global_sweep_{cycle_num}.md")),
            )
        });
    let mcp_schema_hint = user_home_dir()
        .map(|h| {
            clean_win_verbatim_path(
                &h.join(".gemini")
                    .join("antigravity")
                    .join("mcp")
                    .join("auto-house_ah")
                    .join("ah_global.json"),
            )
        })
        .unwrap_or_else(|| String::from("<appDataDir>/mcp/auto-house_ah/ah_global.json"));

    let root_json =
        serde_json::to_string(project_root).unwrap_or_else(|_| format!("\"{project_root}\""));
    let goal_json =
        serde_json::to_string(goal_param).unwrap_or_else(|_| format!("\"{goal_param}\""));

    format!(
        "Use AutoHouse `ah_global` to execute a strictly READ-ONLY, single-goal sequential sweep of `{project_root}` from File 1 through `is_last_file: true`.\n\n\
PRIMARY & EXCLUSIVE TARGET GOAL ( focus 100% on this mission; ignore all unrelated code style, lint, architecture, or defect commentary ):\n\
{full_goal_instructions}\n\n\
MANDATORY `ah_global` SWEEP PROTOCOL:\n\
1. Read `{mcp_schema_hint}` first if needed, then call `call_mcp_tool` ( `ServerName: \"auto-house_ah\"`, `ToolName: \"ah_global\"` ) with `{{\"project_path\": {root_json}, \"goal\": {goal_json}, \"reset\": true}}` on Step 1 ONLY, followed by `{{\"project_path\": {root_json}}}` sequentially until `is_last_file: true` ( `# [sweep:completed]` ) is reached.\n\
2. Strictly READ-ONLY inside `{project_root}`: do NOT modify, create, or delete any project file ( `ah_global` never locks or unlocks `-n` or `-b` ).\n\
3. Inspect 100% of every file slice for information relevant to the TARGET GOAL above ( whenever any `ah_global` output is truncated to a `.system_generated/steps/<step>/output.txt` file, read that `output.txt` file in full via `read_file` ).\n\
4. After each batch of slices, append extracted matches and source citations to `{scratch_file}` ( outside the project workspace ) so context compaction cannot lose early-file findings.\n\
5. Once `is_last_file: true` is reached, read `{scratch_file}` in full and return a clean, complete, deduplicated answer focused strictly on the TARGET GOAL above ( omitting all unrelated commentary )."
    )
}

fn maybe_intercept_final_audit_subagent(
    conv_id: &str,
    payload: &Value,
    args: &Value,
) -> Option<Value> {
    let type_name = args
        .get("TypeName")
        .and_then(Value::as_str)
        .unwrap_or("self")
        .trim();
    if !type_name.is_empty() && !type_name.eq_ignore_ascii_case("self") {
        return None;
    }

    let raw_prompt = args
        .get("Prompt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let raw_role = args
        .get("Role")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if !is_final_audit_subagent_invocation(raw_prompt, raw_role) {
        return None;
    }

    let mut state = load_turn_gate_state(conv_id);
    let (is_bare_sentinel, sentinel_path) = parse_ah_final_sentinel(raw_prompt);
    let target_dir = sentinel_path
        .or_else(|| extract_project_path_from_prompt(raw_prompt, payload))
        .or_else(|| {
            (state.final_audit_roots.len() == 1)
                .then(|| state.final_audit_roots.iter().next().cloned())
                .flatten()
                .map(PathBuf::from)
        })
        .or_else(|| {
            payload
                .get("cwd")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| {
            payload
                .get("workspacePaths")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })?;

    let decision =
        crate::final_audit::prepare_subagent_final_pass(&target_dir, conv_id, is_bare_sentinel)
            .ok()?;

    match decision {
        crate::final_audit::SubagentPassDecision::InitialOverwriteCleanRoom {
            project_root,
            next_cycle,
        } => {
            state.final_audit_roots.insert(project_root.clone());
            let clean_prompt =
                build_clean_room_final_audit_prompt(&project_root, payload, next_cycle);
            let sentinel_json = serde_json::to_string(&format!("@ah_final:{project_root}"))
                .unwrap_or_else(|_| format!("\"@ah_final:{project_root}\""));
            let notice = format!(
                "[AutoHouse `-f` Prompt Policy — OVERWRITTEN ( Pass #{next_cycle}: Initial Clean-Room Full Audit on `{project_root}` )]: AutoHouse automatically replaced your `invoke_subagent` `Prompt` with the built-in zero-bias full-project `-f` audit template so the first pass audits every file without anchoring bias. From Pass #2 onward, AutoHouse will NO LONGER overwrite custom `Prompt`s on any pass — you may freely pass custom instructions whenever needed, noting that providing a custom `Prompt` adds 1 final promptless Clean-Room pass ( `Prompt: {sentinel_json}` ) at the end before `-n` and `-b` unlock ( whereas passing `Prompt: {sentinel_json}` directly runs a promptless Clean-Room pass that unlocks `-n` and `-b` upon zero-edit completion )."
            );
            state.pending_subagent_notice = Some(notice.clone());
            let _ = save_turn_gate_state(conv_id, &state);
            Some(json!({
                "decision": "allow",
                "reason": notice,
                "overwrite": {
                    "Prompt": clean_prompt
                }
            }))
        }
        crate::final_audit::SubagentPassDecision::ExpandPromptlessCleanRoom {
            project_root,
            next_cycle,
            is_final_signoff,
        } => {
            state.final_audit_roots.insert(project_root.clone());
            let clean_prompt =
                build_clean_room_final_audit_prompt(&project_root, payload, next_cycle);
            let role_tag = if is_final_signoff {
                "Final Promptless Clean-Room Sign-Off"
            } else {
                "Promptless Clean-Room Full Audit"
            };
            let notice = format!(
                "[AutoHouse `-f` Prompt Policy — PROMPTLESS CLEAN-ROOM ( Pass #{next_cycle}: {role_tag} on `{project_root}` )]: Expanded promptless `@ah_final` into the built-in zero-bias full-project `-f` audit template. Once this pass reaches `is_last_file: true` with zero subsequent edits ( via `ah_change`, native `edit_file` / `write_file`, or shell/Bash ), `-n` and `-b` unlock."
            );
            state.pending_subagent_notice = Some(notice.clone());
            let _ = save_turn_gate_state(conv_id, &state);
            Some(json!({
                "decision": "allow",
                "reason": notice,
                "overwrite": {
                    "Prompt": clean_prompt
                }
            }))
        }
        crate::final_audit::SubagentPassDecision::PreserveCustomPrompt {
            project_root,
            next_cycle,
            changed_summary,
        } => {
            state.final_audit_roots.insert(project_root.clone());
            let change_clause = changed_summary
                .map(|s| format!(" after changes to {s}"))
                .unwrap_or_default();
            let sentinel_json = serde_json::to_string(&format!("@ah_final:{project_root}"))
                .unwrap_or_else(|_| format!("\"@ah_final:{project_root}\""));
            let notice = format!(
                "[AutoHouse `-f` Prompt Policy — NOT OVERWRITTEN ( Pass #{next_cycle}: Custom-Prompt Review on `{project_root}`{change_clause} )]: AutoHouse delivered your custom `invoke_subagent` `Prompt` untouched ( custom prompts are never overwritten from Pass #2 onward ). Note: because a custom `Prompt` was provided on this pass, `-n` and `-b` will remain locked after `is_last_file: true` until you run 1 final promptless Clean-Room pass via `Prompt: {sentinel_json}`."
            );
            state.pending_subagent_notice = Some(notice.clone());
            let _ = save_turn_gate_state(conv_id, &state);
            Some(json!({
                "decision": "allow",
                "reason": notice
            }))
        }
    }
}

fn is_final_audit_subagent_invocation(raw_prompt: &str, raw_role: &str) -> bool {
    if raw_prompt.starts_with("@ah_final") || raw_prompt.contains("ah_final") {
        return true;
    }
    let lower_p = raw_prompt.to_ascii_lowercase();
    let lower_r = raw_role.to_ascii_lowercase();
    if lower_p.contains("--final")
        || lower_p.contains("ah -f")
        || lower_r.contains("final audit")
        || lower_r.contains("-f audit")
    {
        return true;
    }
    (lower_p.contains("`-f`") || lower_p.contains(" -f "))
        && (lower_p.contains("audit")
            || lower_p.contains("autohouse")
            || lower_p.contains("is_last_file")
            || lower_r.contains("audit"))
}

fn parse_ah_final_sentinel(raw_prompt: &str) -> (bool, Option<PathBuf>) {
    let trimmed = raw_prompt.trim();
    if trimmed == "@ah_final" {
        return (true, None);
    }
    if let Some(rest) = trimmed.strip_prefix("@ah_final")
        && (rest.starts_with(':') || rest.starts_with(char::is_whitespace))
    {
        let p_str = rest
            .trim_start_matches(':')
            .trim()
            .trim_matches(|c| matches!(c, '"' | '\'' | '`'));
        if !p_str.is_empty() && !p_str.contains('\n') && Path::new(p_str).exists() {
            return (true, Some(PathBuf::from(p_str)));
        }
    }
    (false, None)
}

fn extract_project_path_from_prompt(raw_prompt: &str, payload: &Value) -> Option<PathBuf> {
    let artifact_dir = resolve_artifact_dir(payload);
    let ah_home = crate::lang::autohouse_home_dir();
    let mut best_dir: Option<PathBuf> = None;

    for raw_tok in raw_prompt.split_whitespace() {
        let cleaned = raw_tok.trim_matches(|c: char| {
            matches!(
                c,
                '"' | '\'' | '`' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | ':' | '.'
            )
        });
        if cleaned.len() < 2 {
            continue;
        }
        let looks_abs = cleaned.starts_with('/')
            || (cleaned.len() >= 3
                && cleaned.as_bytes()[0].is_ascii_alphabetic()
                && cleaned.as_bytes()[1] == b':'
                && matches!(cleaned.as_bytes()[2], b'/' | b'\\'));
        if !looks_abs {
            continue;
        }
        let lower = cleaned.replace('\\', "/").to_ascii_lowercase();
        if lower.contains("/.gemini/") || lower.contains("/.autohouse/") {
            continue;
        }
        let candidate = Path::new(cleaned);
        if !candidate.exists() {
            continue;
        }
        let dir_cand = if candidate.is_dir() {
            candidate.to_path_buf()
        } else if let Some(parent) = candidate.parent() {
            parent.to_path_buf()
        } else {
            continue;
        };
        if artifact_dir
            .as_deref()
            .is_some_and(|ad| dir_cand.starts_with(ad))
            || dir_cand.starts_with(&ah_home)
        {
            continue;
        }
        let take = match &best_dir {
            None => true,
            Some(prev) => dir_cand.as_os_str().len() > prev.as_os_str().len(),
        };
        if take {
            best_dir = Some(dir_cand);
        }
    }
    best_dir
}

fn build_clean_room_final_audit_prompt(
    project_root: &str,
    payload: &Value,
    cycle_num: u32,
) -> String {
    let scratch_file = resolve_artifact_dir(payload)
        .map(|ad| {
            clean_win_verbatim_path(
                &ad.join("scratch")
                    .join(format!("ah_final_clean_pass_{cycle_num}.md")),
            )
        })
        .unwrap_or_else(|| {
            clean_win_verbatim_path(
                &std::env::temp_dir().join(format!("ah_final_clean_pass_{cycle_num}.md")),
            )
        });
    let mcp_schema_hint = user_home_dir()
        .map(|h| {
            clean_win_verbatim_path(
                &h.join(".gemini")
                    .join("antigravity")
                    .join("mcp")
                    .join("auto-house_ah")
                    .join("ah_final.json"),
            )
        })
        .unwrap_or_else(|| String::from("<appDataDir>/mcp/auto-house_ah/ah_final.json"));

    let root_json =
        serde_json::to_string(project_root).unwrap_or_else(|_| format!("\"{project_root}\""));

    format!(
        "Use AutoHouse `-f` ( `ah_final` ) to execute an unbiased, zero-trust, strictly READ-ONLY full-project audit of `{project_root}` from File 1 through `is_last_file: true`.\n\n\
MANDATORY CLEAN-ROOM PROTOCOL:\n\
1. Read `{mcp_schema_hint}` first if needed, then call `call_mcp_tool` ( `ServerName: \"auto-house_ah\"`, `ToolName: \"ah_final\"` ) with `{{\"project_path\": {root_json}, \"reset\": true}}` on Step 1 ONLY, followed by `{{\"project_path\": {root_json}}}` sequentially until `is_last_file: true` ( `# [gate:unlocked]` ) is reached.\n\
2. Strictly READ-ONLY inside `{project_root}`: do NOT modify, create, or delete any project file ( no `ah_change`, no `edit_file`, no `write_file` inside `{project_root}`, and no mutating shell commands ).\n\
3. Read 100% of every file slice line-by-line ( whenever any `ah_final` output is truncated to a `.system_generated/steps/<step>/output.txt` file, read that `output.txt` file in full via `read_file` ).\n\
4. After each batch of slices, append your audit notes and any concrete findings to `{scratch_file}` ( outside the project workspace ) so context compaction cannot lose early-file findings.\n\
5. Audit the entire project with zero pre-assumed focus or confirmation bias across architecture & call-chain integrity, logic & boundary bugs ( off-by-one, UTF-8 char boundaries, error paths ), concurrency & resource safety ( lock ordering, leaks ), security ( path containment, injection, auth, escaping ), performance, and coding/documentation/metadata consistency.\n\
6. Once `is_last_file: true` is reached, read `{scratch_file}` in full and return a structured report listing total files/slices audited and every actionable defect ( exact file path, line numbers, severity, and fix recommendation ), or explicit zero-defect confirmation if none exist."
    )
}

fn build_skill_markdown() -> String {
    let desc = "AutoHouse multi-language AST coding governance workflow. Activate whenever inspecting, creating, auditing, or modifying managed language projects, sealing or rolling back 30-round edit history, or managing AutoHouse language packs, plugins, cache daemon, upgrades, or purges: per-round context scan ( ah_elements + ah_tree ), source & reference lookup ( ah_see, ah_refs ), optional Subagent sequential full-project audit ( ah_final ), goal-focused Subagent sweep ( ah_global ), anchor-verified edits & optional project init ( ah_change ), round-end quality gates & non-mandatory overlap advisories ( ah_end ), optional packaging & two-step GitHub release ( ah_build ), 30-round rollback ( ah_undo ), live console ( ah_monitor ), and runtime management ( ah_installed, ah_language, ah_plugin, ah_daemon, ah_upgrade, ah_purge ).";
    let instructions = autohouse_mcp_instructions();
    format!(
        "---\n\
name: {PLUGIN_DIR_NAME}\n\
description: \"{desc}\"\n\
---\n\n\
{instructions}\n"
    )
}

fn build_plugin_readme(exe_path: &str, synced_languages: &[String]) -> String {
    let langs_lbl = if synced_languages.is_empty() {
        "none installed — install via `ah -l py` or MON Console -> MANAGE".to_string()
    } else {
        synced_languages
            .iter()
            .map(|c| format!("`[{c}]`"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let ver = env!("CARGO_PKG_VERSION");
    format!(
        "# AutoHouse ( `ah` )\n\n\
Multi-language AST coding governance and structural workflow engine for AI-driven software engineering. \
AutoHouse keeps AI edits structurally grounded, token-efficient, lint-verified, and reversible across 30 persistent modification rounds — with zero restrictions on unmanaged directories.\n\n\
## Core Capabilities\n\
- **Per-Round Architecture Context ( `-e` + `-t` )**: Enforces a `< 1ms` SHA-256 cached structural scan and call-flow topology review once per round before modifying any file inside a managed project.\n\
- **Enforced Token-Saving Source Reads & Exact References ( `-s` / `-r` )**: Blocks blind native full-file reads on managed source files, pairing `-e` + `-t` with targeted `-s` symbol and `file.py:L10-L60` line-span slices ( auto-unfolding `<= 80`-line small scripts and listing 100% of folded definitions with `@start-end` line spans ), expanding full source on demand ( `-sa` ), pruning target call trees ( `-st` ), and locating exact AST references across modules ( `-r` ).\n\
- **Optional Language-Agnostic Subagent Full-Project Audit & Goal Sweep ( `-f` / `ah_global` )**: Streams every readable file across any project language from File 1 to File N in `780`-line / `40 KB`-capped slices inside 1 isolated Subagent — `-f` ( `ah_final` ) runs unbiased full-project defect audits and locks `-n` / `-b` until clean, whereas `ah_global` ( MCP & Plugin exclusive ) focuses strictly on one specified target goal without locking or unlocking `-n` / `-b` ( do NOT invoke `ah_final` or `ah_global` during urgent hotfixes or time-critical rescue tasks, as sequential File 1..N streaming is significantly more time-consuming ).\n\
- **Anchor-Verified Scoped Editing, Friendly Guardrails & Optional Init ( `-c` )**: Protects managed source files via object-scoped line + 8-char `head`/`tail` anchor verification with inline Red/Green Diff and non-hanging `Guardrail Intercepted` cards, plus optional project scaffolding ( `pyproject.toml`, `VERSION.md`, `README.md`, `.gitignore`, `<pkg>/__init__.py` `__version__` ).\n\
- **Quality Gates & Non-Mandatory Cohesion Advisories ( `-n` / `-b` )**: Automatically heals shared-filesystem Git anomalies ( macOS / Linux / Windows ), enforces language quality & failsafe checks ( PEP 8/440/621, `<= 60`-char `@ah`, `ruff`, `basedpyright` ), and emits non-mandatory advisories on naming overlap, physical adjacency, prefix front-loading, logic overlap, and conditional version updates.\n\
- **Live `MON Console` & Conversation-Tagged 30-Round Time Machine ( `--monitor` / `-u` )**: Side-pane console displaying resident SHA-256 memory cache telemetry, one-click language pack & plugin management ( `MANAGE` ), and collapsible 30-round modification diffs tagged live with each Antigravity conversation name ( or `CLI` ).\n\n\
## MCP Tools & 1-to-1 CLI Parity\n\n\
| Domain | MCP Tool | CLI Command | Summary |\n\
| :--- | :--- | :--- | :--- |\n\
| Structural Scan | `ah_elements` | `ah -e` | Packages, imports, variables, classes, methods, and cohesion advisories |\n\
| Call Topology | `ah_tree` | `ah -t` | End-to-end call-flow tree with `@ref` deduplication and `↺` cycle markers |\n\
| Source Slice | `ah_see` | `ah -s` / `-sa` / `-st` | Symbol, `file.py:L10-L60` line-span, or folded/full source with optional pruned call tree |\n\
| Symbol Refs | `ah_refs` | `ah -r` | Exact AST reference & call-site locator across 6 symbol kinds |\n\
| Full-Project Audit | `ah_final` | `ah -f` | Language-agnostic Subagent file-by-file stream with SHA-256 fallback capture |\n\
| Goal-Focused Sweep | `ah_global` | *( MCP & Plugin )* | Single-goal Subagent file-by-file stream ( never locks or unlocks `-n` / `-b` ) |\n\
| Scoped Change | `ah_change` | `ah -c` | Optional `init`, `pkg`, `script`, clustered `add`, and anchor-verified `edit` |\n\
| Build & Release | `ah_build` | `ah -b` / `ah -y` | Optional package build, quality gates, and two-step GitHub `Upgrade to <version>` push |\n\
| Round Seal | `ah_end` | `ah -n` | Quality-gated round snapshot, non-mandatory overlap advisories, and version prompt |\n\
| Time-Machine Undo | `ah_undo` | `ah -u [<ID>]` | List conversation-tagged rounds or roll back edits across the latest 30 rounds |\n\
| Installed Packs | `ah_installed` | `ah -i` | Query currently installed language support packs and coding standards |\n\
| Language Manager | `ah_language` | `ah -l [<LANG>]` | List or install language packs, offline runtime wheels, and checker tools |\n\
| Host Plugins | `ah_plugin` | `ah -p [<HOST>]` | List or sync AI host plugin bundles with active language pack rules |\n\
| Live Console | `ah_monitor` | `ah --monitor` | Live `MON Console` UI and JSON monitor telemetry snapshot |\n\
| Cache Daemon | `ah_daemon` | `ah --status` / `-m` / `--stop` | Inspect resident SHA-256 LRU memory cache, adjust MB limit, or stop daemon |\n\
| Self-Upgrade | `ah_upgrade` | `ah --upgrade` | Upgrade AutoHouse via Homebrew ( macOS / Linux ) or GitHub Releases ( Windows ) |\n\
| Purge / Uninstall | `ah_purge` | `ah --purge [<TARGET>]` | Uninstall a specific language pack or host plugin, or purge AutoHouse completely |\n\n\
## Environment\n\
- **Plugin Version**: `v{ver}`\n\
- **Synced Language Packs**: {langs_lbl}\n\
- **Bound Native Binary**: `{exe_path}`\n"
    )
}
