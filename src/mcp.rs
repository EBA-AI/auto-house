use std::io::{self, BufRead, Write};
use std::path::Path;
use std::sync::Mutex;

use anyhow::Result;
use serde_json::{Value, json};

use crate::change::ChangeRequest;
use crate::daemon::{
    build_via_daemon, change_via_daemon, final_step_via_daemon, flush_daemon_cache_if_running,
    global_step_via_daemon, query_daemon_status, refs_via_daemon, scan_via_daemon,
    see_and_tree_via_daemon, see_via_daemon, stop_daemon, tree_via_daemon, update_memory_limit,
};
use crate::dist::{
    PendingBinarySelfDelete, execute_purge, execute_upgrade, extensions_catalog_report,
    install_language_pack,
};
use crate::formatter::{
    format_build_compact, format_change_compact, format_extensions_catalog_compact,
    format_final_step_compact, format_global_step_compact, format_installed_compact,
    format_language_install_compact, format_plugin_install_compact, format_project_compact,
    format_purge_compact, format_refs_compact, format_round_end_compact, format_rounds_compact,
    format_see_and_tree_compact, format_see_compact, format_status_compact, format_tree_compact,
    format_undo_compact, format_upgrade_compact,
};
use crate::history::{
    antigravity_conv_titles_sig, list_rounds, persistent_data_dir, seal_active_round, undo_to_round,
};
use crate::lang::{
    ensure_language_pack_installed, installed_language_packs, installed_languages_report,
    packs_dir, read_pack_standards_markdown,
};
use crate::plugin::{PLUGIN_DIR_NAME, install_plugin, resolve_antigravity_plugins_root};

const MCP_APP_TEMPLATE: &str = include_str!("assets/mcp_app.html");
const MCP_APP_MIME: &str = "text/html;profile=mcp-app";
const MAX_ELEMENTS_UI_PREVIEW_BYTES: usize = 120_000;
const MAX_MCP_FRAME_BYTES: usize = 64 * 1024 * 1024;

/// Dynamically assembles platform-wide AutoHouse workflow instructions plus all currently installed language pack standards.
pub fn autohouse_mcp_instructions() -> String {
    let packs = installed_language_packs();
    let scope_line = if packs.is_empty() {
        "none currently installed ( base platform standby — install Python support via `ah -l py` or Console Extensions )".to_string()
    } else {
        packs
            .iter()
            .map(|p| {
                format!(
                    "`[{}]` {} ( extensions: `{}`; root markers: `{}` )",
                    p.code,
                    p.name,
                    p.extensions.join("`, `"),
                    p.root_markers.join("`, `")
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    };

    let mut doc = format!(
        "\
# AutoHouse ( `ah` ) Mandatory Workflow & Coding Standards

0. **Scope — Managed Language Projects Only**:
   - Installed language support packs ( query anytime via `ah -i` / `ah_installed` ): {scope_line}.
   - A directory is a **managed project** when it ( or an ancestor up to `.git` ) contains a root marker of an installed language pack ( or when creating a new project via `ah_change` `init` ).
   - **Unmanaged projects** ( without installed language root markers, including standalone scratch scripts ) have **no restrictions**.

1. **Per-Round Global Context Review ( `-e` + `-t` ) & Targeted Source Reads ( `-s` )**:
   - At the start of every user request round that modifies **any file inside a managed project** ( whether managed source files or auxiliary config/docs supporting that project ), you MUST first call `ah_elements` ( `-e` ) AND `ah_tree` ( `-t` ) once on that project root to grasp its full architecture and call topology ( also pair `-e` + `-t` before code-reading / debugging turns so you know every symbol & line span upfront in `< 1ms` ).
   - This requirement is **once per project per modification turn/round**, NOT repeated before every individual edit within the same turn.
   - When reading or inspecting **managed source files**, pair `-e` + `-t` with `ah_see` ( `-s` ) targeting **specific objects or line spans first** ( e.g. `target: \"Class.method,func\"` or `\"file.py:L90-L130\"`, using whole-script `target: \"file.py\"` only for top-level glue islands — scripts `<= 80` lines auto-return full source — or `show_all: true` / `-sa` when full unomitted lines are needed, and `-st` with pruned call tree ) and `ah_refs` ( `-r` ). Direct native `read_file` on managed source files is blocked; strongly prefer `ah_see` over ad-hoc terminal text dumps ( `cat` / `sed` / `head` / `tail` ), as `ah_see` serves from the `< 1ms` SHA-256 memory cache with lower token cost, exact AST symbol boundaries, optional `-st` call-tree context, and direct 1-based anchor alignment for `ah_change`.

2. **Editing & Optional Initialization Rules Inside Managed Projects**:
   - **Managed source files** ( matching installed language pack extensions ): read via `ah_see` ( `-s` / `-sa` / `-st` — direct host `read_file` is blocked, and raw terminal file dumps are discouraged due to higher token burn and missing AST / anchor context ) and MUST be created and modified exclusively via `ah_change` ( `-c` ):
     - `init` ( optional — invoke ONLY when scaffolding a brand-new project ): scaffolds `pyproject.toml`, `VERSION.md`, `README.md`, `.gitignore`, and `<pkg>/__init__.py` ( with `__version__ = \"0.1.0\"` ). `author_name` and `author_email` are **mandatory** — if the user has not provided them, ask the user directly rather than inventing placeholders. When `init` runs inside an already-cloned GitHub repository ( `.git` with `origin` ), AutoHouse automatically populates repository URLs in project metadata. After `init`, edit `pyproject.toml`, `VERSION.md`, `README.md`, `.env`, or CI configs directly with standard file tools — do NOT search for an `ah` function to edit non-source config files.
     - `pkg`: create a package/module directory.
     - `script`: create a source module/script.
     - `add`: add a new class, function, method, variable, or code block **without** needing `head` / `tail` anchors ( pass an existing sibling function/class as `target` to cluster related symbols right next to each other, pass a class name to insert inside that class, or pass `after_line` ).
     - `edit`: modify existing lines `start_line`..`end_line` with `head` ( first up-to-8 chars of `start_line` after `trim_start` ) and `tail` ( last up-to-8 chars of `end_line` after `trim_end` ). When modifying an object ( class, function, method, variable, attribute ), you MUST pass its object name in `target`; for top-level non-object code, pass `target: \"<module>\"` and `file_path`.
   - **Auxiliary config & doc files** ( e.g. `pyproject.toml`, `.env`, `Dockerfile`, `README.md` ): may be read freely; after completing the per-round `-e` + `-t` scan on the project root, you may modify non-source files using any standard editing tool.

3. **Language Support Pack Standards**:\n"
    );

    if packs.is_empty() {
        doc.push_str(
            "- No language support packs are installed right now ( run `ah -l py` or install `py` in MON Console -> MANAGE to activate Python AST gates and coding standards ).\n",
        );
    } else {
        for pack in &packs {
            doc.push_str(&read_pack_standards_markdown(pack));
            doc.push('\n');
        }
    }

    doc.push_str(
        "\n\
4. **Per-Round Gates, Non-Mandatory Heuristic Advisories, Optional Build/Release & 30-Round Rollback ( `-b` / `-y` / `-n` / `-u` )**:
   - **Automatic Quality & Shared-FS Git Health Gates**: both Round End ( `@ah_round` / `ah_end` / `ah -n` ) and optional Build ( `ah_build` / `ah -b` ) automatically heal cross-OS ( Linux / macOS / Windows ) shared-filesystem Git anomalies and enforce all installed language pack quality & failsafe checks.
   - **Non-Mandatory Structural & Version Advisories**: Round End ( `-n` ) and Build ( `-b` ) check symbol naming overlap, whether overlapping symbols live in the same script and sit physically adjacent, whether higher-frequency shared tokens appear at the leading prefix, and whether functions/methods share internal logic overlap that could be merged. These advisories are **non-mandatory heuristics** ( the detector may misidentify edge cases ) — evaluate them and decide autonomously. At Round End ( `-n` ), if the project carries version metadata, AutoHouse also reminds you to consider whether a version bump ( across `pyproject.toml`, `VERSION.md`, and `__init__.py` `__version__` ) is appropriate now; skip bumping if further user edits are still pending, and ignore version reminders completely if the project has no version metadata.
   - **Optional Two-Step GitHub Build & Push ( `ah_build` -> `confirm_push: true` / CLI `ah -b` -> `ah -y` )**: `ah_build` is **not mandatory** on normal modification turns — run it only when the user wants to package artifacts or publish a release. For projects bound to a Git remote, first bump the project version above `HEAD`, call `ah_build( project_path )` ( CLI: `ah -b` ) to package `dist/` and inspect `git_status_lines`, then call `ah_build( project_path, confirm_push: true )` ( CLI: `ah -y` ) to commit `\"Upgrade to <version>\"` and `git push`.
   - **End-of-Round Sealing & Inline `<agent-embed>` Summary Card**:
     - In **Antigravity**: ONLY in a turn where YOU modified one or more files inside a managed project ( never in pure Q&A turns or unmanaged project turns ), right before writing your final reply you MUST call `write_file` once to `<Artifact Directory Path>/ah_round_<turn_seq>.html` with `Content: \"@ah_round\"` ( a 2-token placeholder that AutoHouse's `PreToolUse` hook automatically seals after passing the quality gate and overwrites with the full expanded round-diff HTML ), `Overwrite: true`, and `ArtifactMetadata: {\"Summary\": \"AutoHouse round modification summary\", \"UserFacing\": true, \"RequestFeedback\": false}`, then append `<agent-embed src=\"file:///<Artifact Directory Path>/ah_round_<turn_seq>.html\"></agent-embed>` on its own line at the very bottom of your final reply.
     - In **standalone MCP clients** ( without Antigravity `write_file` / `<agent-embed>` ): call `ah_end` manually at the end of a modification round.
   - Use `ah_undo` ( `ah -u [<ID>]` ) to inspect or roll back rounds across the 30-round history.

5. **Optional Language-Agnostic Sequential Full-Project Audit ( `-f` / `--final` / `ah_final` )**:
   - **On-Demand Deep Audit Across Any Project ( High Token & Time Usage, SHA-256 Cached )**: `-f` / `ah_final` is **not** mandatory on normal turns and works on **any** project directory ( managed Python projects as well as pure Rust, TypeScript, Go, C/C++, or polyglot repositories ). When invoked, it streams every readable text/source/config file under the project root sequentially from File 1 to File N ( in contiguous `780`-line / `40 KB`-capped slices backed by the SHA-256 LRU memory cache, summarizing only `> 20 KB` single-line minified vendor blobs while still hashing 100% raw file bytes ), consuming substantial context tokens and wall-clock time.
   - **Do NOT Invoke During Urgent Hotfixes or Time-Critical Rescue**: sequential File 1..N streaming is significantly more time-consuming — never invoke `-f` / `ah_final` ( or `ah_global` ) during urgent bug fixes, production incidents, or time-sensitive rescue tasks unless the user explicitly requests it ( use fast `< 1ms` targeted `ah_elements`, `ah_tree`, `ah_see`, `ah_refs`, and `ah_change` instead ).
   - **Mandatory Single-Subagent Context Isolation & Clean-Room Prompt Policy**: in **Antigravity** ( and any subagent-capable host ), calling `ah_final` directly in the Main Conversation is **blocked** — spawn **1 dedicated isolated Subagent** ( `invoke_subagent` with `TypeName: \"self\"`, NOT a multi-worker Swarm ) to call `ah_final` sequentially from File 1 until `is_last_file: true` in a strictly read-only pass ( reading every spilled `output.txt` slice in full and appending batch findings to `<Artifact Directory Path>/scratch/` ):
     1. **Pass #1 — Initial Clean-Room Pass ( `Prompt` WILL Be Overwritten )**: on the first `-f` pass, AutoHouse's `PreToolUse` hook **always** overwrites `invoke_subagent`'s `Prompt` with the built-in zero-bias full-project audit template ( eliminating anchoring bias; you may also pass `Prompt: \"@ah_final:<project_path>\"` ) and notifies you why. If Pass #1 finishes `is_last_file: true` with zero issues and zero edits, `-n` and `-b` unlock in 1 pass.
     2. **Pass #2+ — Free-Form Custom `Prompt` on Any Subsequent Pass ( Custom `Prompt` NEVER Overwritten )**: from Pass #2 onward ( after modifications via `ah_change`, native `edit_file` / `write_file`, or shell/Bash `run_command`, or whenever you want extra targeted checks ), AutoHouse **no longer overwrites** custom `Prompt`s across any number of passes; if you have no custom focus to add, pass `Prompt: \"@ah_final:<project_path>\"` directly to run a promptless Clean-Room pass that unlocks upon zero-edit completion.
     3. **Final Promptless Clean-Room Sign-Off ( `@ah_final:<project_path>` Required After Custom `Prompt`s )**: whenever you provide a custom `Prompt` on Pass #2+, `-n` and `-b` stay locked after `is_last_file: true` until you run **1 final promptless Subagent pass** via `Prompt: \"@ah_final:<project_path>\"` ( expanded by AutoHouse into the zero-bias Clean-Room template ) through `is_last_file: true` with zero subsequent edits.
   - **Hard Gate Lock, Proactive Re-Audit After All Edits & SHA-256 Fallback Capture**: once `-f` / `ah_final` is called once on a project, `-n` ( `@ah_round` / `ah_end` ), `-b` / `-y` ( `ah_build` ), and turn completion ( `Stop` ) are **locked** until a promptless Clean-Room pass reaches `is_last_file: true` with zero subsequent modifications across **all** edit channels ( `ah_change`, native `edit_file` / `write_file`, and unrecorded shell/Bash commands detected via SHA-256 disk-diff fallback capture ).

6. **Optional Goal-Focused Full-Project Sweep ( `ah_global` — MCP & Plugin Only )**:
   - **Single-Goal Extraction Across Any Project ( High Token & Time Usage, SHA-256 Cached )**: `ah_global` is the goal-focused twin of `-f` / `ah_final` ( exposed exclusively in MCP & host plugins, with no CLI flag ) and works on **any** project directory. Use it whenever you need to sweep File 1 to File N for **one specific target mission** ( e.g. inventorying all referenced open-source tools/dependencies, environment variables, API endpoints, or domain patterns across the entire codebase ).
   - **Do NOT Invoke During Urgent Hotfixes or Time-Critical Rescue**: like `-f` / `ah_final`, `ah_global` streams File 1..N sequentially and is significantly more time-consuming — never invoke `ah_global` ( or `ah_final` ) during urgent hotfixes, production incidents, or time-sensitive rescue tasks unless explicitly requested.
   - **Mandatory Single-Subagent Context Isolation & Goal Preservation**: in **Antigravity** ( and any subagent-capable host ), calling `ah_global` directly in the Main Conversation is **blocked** — spawn **1 dedicated isolated Subagent** ( `invoke_subagent` with `TypeName: \"self\"`, NOT a multi-worker Swarm ) carrying your explicit target `goal` ( or `Prompt: \"@ah_global:<project_path>|<goal>\"` ) to call `ah_global` sequentially from File 1 until `is_last_file: true` in a strictly read-only pass, focusing **exclusively** on that single `goal` and ignoring all unrelated code style, lint, or defect commentary.
   - **Zero `-n` / `-b` Gate Side Effects**: `ah_global` maintains an independent cursor ( `global_sweeps.json` ) physically isolated from `-f` / `ah_final` — it **never locks** `-n` or `-b`, and completing `ah_global` **never unlocks** an active `-f` audit lock on `-n` or `-b`.",
    );

    doc
}

const UI_KINDS: &[(&str, &str, &str)] = &[
    (
        "ui://auto-house/elements.html",
        "elements",
        "AutoHouse Elements View ( -e )",
    ),
    (
        "ui://auto-house/tree.html",
        "tree",
        "AutoHouse Call Tree View ( -t )",
    ),
    (
        "ui://auto-house/see.html",
        "see",
        "AutoHouse Source Inspector View ( -s )",
    ),
    (
        "ui://auto-house/refs.html",
        "refs",
        "AutoHouse Symbol References View ( -r )",
    ),
    (
        "ui://auto-house/final.html",
        "final",
        "AutoHouse Sequential Full-Project Audit View ( -f )",
    ),
    (
        "ui://auto-house/global.html",
        "global",
        "AutoHouse Goal-Focused Full-Project Sweep View ( ah_global )",
    ),
    (
        "ui://auto-house/change.html",
        "change",
        "AutoHouse Scoped Diff Editor View ( -c )",
    ),
    (
        "ui://auto-house/build.html",
        "build",
        "AutoHouse Quality & Build Gate View ( -b )",
    ),
    (
        "ui://auto-house/monitor.html",
        "monitor",
        "AutoHouse Live Console & 30-Round History",
    ),
];

static PENDING_MCP_SELF_DELETE: Mutex<Option<PendingBinarySelfDelete>> = Mutex::new(None);

/// Runs `ah --mcp` (`stdio` JSON-RPC 2.0 Model Context Protocol server),
/// supporting both newline-delimited JSON (MCP standard) and `Content-Length` framing.
pub fn run_mcp_stdio_server() -> Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();

    loop {
        let Some((msg_res, framed)) = read_next_jsonrpc_message(&mut reader)? else {
            break;
        };

        match msg_res {
            Ok(msg) => {
                if let Some(resp) = handle_jsonrpc_message(msg) {
                    write_jsonrpc_message(&mut writer, &resp, framed)?;
                }
                if let Ok(mut guard) = PENDING_MCP_SELF_DELETE.lock()
                    && let Some(pending) = guard.take()
                {
                    pending.finalize();
                    break;
                }
            }
            Err(parse_err) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {
                        "code": -32700,
                        "message": format!("Parse error: {parse_err}")
                    }
                });
                write_jsonrpc_message(&mut writer, &err_resp, framed)?;
            }
        }
    }

    Ok(())
}

fn read_next_jsonrpc_message<R: BufRead>(
    reader: &mut R,
) -> Result<Option<(std::result::Result<Value, serde_json::Error>, bool)>> {
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if trimmed
            .get(..15)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("content-length:"))
        {
            let len: usize = trimmed[15..].trim().parse().unwrap_or(0);
            if len > MAX_MCP_FRAME_BYTES {
                anyhow::bail!("MCP Content-Length {len} exceeds {MAX_MCP_FRAME_BYTES}-byte limit");
            }
            let mut hdr = String::new();
            loop {
                hdr.clear();
                let hn = reader.read_line(&mut hdr)?;
                if hn == 0 || hdr.trim().is_empty() {
                    break;
                }
            }
            let mut buf = vec![0u8; len];
            reader.read_exact(&mut buf)?;
            return Ok(Some((serde_json::from_slice(&buf), true)));
        }

        return Ok(Some((serde_json::from_str(trimmed), false)));
    }
}

fn write_jsonrpc_message<W: Write>(writer: &mut W, msg: &Value, framed: bool) -> Result<()> {
    let serialized = serde_json::to_string(msg)?;
    if framed {
        write!(
            writer,
            "Content-Length: {}\r\n\r\n{}",
            serialized.len(),
            serialized
        )?;
    } else {
        writeln!(writer, "{serialized}")?;
    }
    writer.flush()?;
    Ok(())
}

fn handle_jsonrpc_message(msg: Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

    let req_id = id?;

    let result: std::result::Result<Value, (i32, String)> = match method {
        "initialize" => {
            let client_ver = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2025-03-26");
            let negotiated = if client_ver.starts_with("2024-") || client_ver.starts_with("2025-") {
                client_ver
            } else {
                "2025-03-26"
            };
            Ok(json!({
                "protocolVersion": negotiated,
                "capabilities": {
                    "tools": { "listChanged": false },
                    "resources": { "listChanged": false },
                    "prompts": { "listChanged": false }
                },
                "serverInfo": {
                    "name": "auto-house",
                    "version": env!("CARGO_PKG_VERSION")
                },
                "instructions": autohouse_mcp_instructions()
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": build_mcp_tools_list() })),
        "tools/call" => Ok(dispatch_mcp_tool_call(&params)),
        "resources/list" => Ok(build_mcp_resources_list()),
        "resources/read" => dispatch_mcp_resource_read(&params),
        "prompts/list" => Ok(build_mcp_prompts_list()),
        "prompts/get" => dispatch_mcp_prompt_get(&params),
        other => Err((-32601, format!("Method not found: {other}"))),
    };

    match result {
        Ok(val) => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": val
        })),
        Err((code, message)) => Some(json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {
                "code": code,
                "message": message
            }
        })),
    }
}

fn build_mcp_resources_list() -> Value {
    let items: Vec<Value> = UI_KINDS
        .iter()
        .map(|(uri, _kind, name)| {
            json!({
                "uri": uri,
                "name": name,
                "mimeType": MCP_APP_MIME,
                "_meta": {
                    "ui": {
                        "prefersBorder": false,
                        "permissions": {
                            "clipboardWrite": {}
                        }
                    }
                }
            })
        })
        .collect();
    json!({ "resources": items })
}

fn dispatch_mcp_resource_read(params: &Value) -> std::result::Result<Value, (i32, String)> {
    let uri = params
        .get("uri")
        .and_then(Value::as_str)
        .ok_or((-32602, "Missing `uri` parameter".to_string()))?;

    let Some((_, kind, _)) = UI_KINDS.iter().find(|(u, _, _)| *u == uri) else {
        return Err((-32602, format!("Unknown UI resource URI: {uri}")));
    };

    let html = MCP_APP_TEMPLATE.replace("__AH_INITIAL_KIND__", kind);
    Ok(json!({
        "contents": [
            {
                "uri": uri,
                "mimeType": MCP_APP_MIME,
                "text": html,
                "_meta": {
                    "ui": {
                        "prefersBorder": false,
                        "permissions": {
                            "clipboardWrite": {}
                        }
                    }
                }
            }
        ]
    }))
}

fn build_mcp_prompts_list() -> Value {
    json!({
        "prompts": [
            {
                "name": "autohouse-standards",
                "description": "AutoHouse per-round ( -e + -t ) review rule, installed language pack standards, ah_change editing, and 30-round rollback workflow."
            },
            {
                "name": "ah_global",
                "description": "Spawn 1 isolated read-only Subagent to stream every project file from File 1 to is_last_file: true via ah_global focusing exclusively on one target goal ( never locks or unlocks -n / -b ).",
                "arguments": [
                    {
                        "name": "project_path",
                        "description": "Absolute or relative path to the project root directory to sweep.",
                        "required": true
                    },
                    {
                        "name": "goal",
                        "description": "Single target mission or extraction objective for the full-project sweep.",
                        "required": true
                    }
                ]
            }
        ]
    })
}

fn dispatch_mcp_prompt_get(params: &Value) -> std::result::Result<Value, (i32, String)> {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    if name == "ah_global" {
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let proj = args
            .get("project_path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(".");
        let goal = args
            .get("goal")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                (
                    -32602,
                    "Missing required prompt argument `goal` for `ah_global`".to_string(),
                )
            })?;
        let prompt_txt = format!(
            "Spawn 1 dedicated isolated read-only Subagent ( `invoke_subagent` with `TypeName: \"self\"` ) to run `ah_global` sequentially from File 1 through `is_last_file: true` on `{proj}`.\n\nTarget Goal ( focus EXCLUSIVELY on this objective and ignore all unrelated concerns; `ah_global` never locks or unlocks `-n` or `-b` ):\n{goal}"
        );
        return Ok(json!({
            "description": "AutoHouse goal-focused full-project sweep ( ah_global )",
            "messages": [
                {
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": prompt_txt
                    }
                }
            ]
        }));
    }
    if name != "autohouse-standards" && name != "autohouse-python-standards" {
        return Err((-32602, format!("Unknown prompt `{name}`")));
    }
    Ok(json!({
        "description": "AutoHouse mandatory workflow and coding standards",
        "messages": [
            {
                "role": "user",
                "content": {
                    "type": "text",
                    "text": autohouse_mcp_instructions()
                }
            }
        ]
    }))
}

fn build_mcp_tools_list() -> Vec<Value> {
    vec![
        json!({
            "name": "ah_elements",
            "title": "Scan Project Elements ( -e )",
            "description": "Scan a Python project ( or .py file ) and return packages, imports, module variables, classes, attributes, methods, @decorators, raises, and <=60-char @ah annotations. Call once with `ah_tree` at the start of every modification turn on a Python project.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_path": {
                        "type": "string",
                        "description": "Absolute or relative path to the Python project root directory ( or single .py file )."
                    }
                },
                "required": ["project_path"]
            },
            "_meta": {
                "ui": { "resourceUri": "ui://auto-house/elements.html" }
            }
        }),
        json!({
            "name": "ah_tree",
            "title": "Build Call Topology Tree ( -t )",
            "description": "Build the project-wide call-flow topology tree from uncalled entrypoints and script roots down to terminal callees ( with @ref deduplication and ↺ cycle markers ). Call once with `ah_elements` at the start of every modification turn on a Python project.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_path": {
                        "type": "string",
                        "description": "Absolute or relative path to the Python project root directory."
                    }
                },
                "required": ["project_path"]
            },
            "_meta": {
                "ui": { "resourceUri": "ui://auto-house/tree.html" }
            }
        }),
        json!({
            "name": "ah_see",
            "title": "Inspect Target Source ( -s / -sa / -st )",
            "description": "Inspect source code of one or more classes, functions, methods, exact line ranges ( `file.py:L95-L126` / `file.py:95-126` ), or scripts ( comma-separated ). Pair with `ah_elements` ( `-e` ) and `ah_tree` ( `-t` ) first so you target exact symbols or line spans instead of blind whole-file reads — recommended over raw terminal reads for `< 1ms` memory-cached speed, lower token consumption, and exact `ah_change` anchor alignment. Folds nested child defs/classes with complete `@start-end` symbol listings ( scripts <= 80 lines auto-return full source ); set `show_all: true` ( `-sa` ) for full unomitted source, and `include_tree: true` ( `-st` ) for the pruned call tree.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_path": {
                        "type": "string",
                        "description": "Path to the Python project root directory."
                    },
                    "target": {
                        "type": "string",
                        "description": "Target selectors ( comma-separated ): prefer specific symbols or line spans after `-e` / `-t`, e.g. `OrderService.login,validate_token`, `file.py:func`, `file.py:L95-L126` ( or `file.py:95-126` ), or `config.py` for top-level script islands ( scripts <= 80 lines auto-return full source )."
                    },
                    "show_all": {
                        "type": "boolean",
                        "description": "If true ( -a / --all ), disables child folding and returns complete unomitted source code."
                    },
                    "include_tree": {
                        "type": "boolean",
                        "description": "If true ( -st / -sat ), appends the pruned call-flow topology tree passing through ★ target."
                    }
                },
                "required": ["project_path", "target"]
            },
            "_meta": {
                "ui": { "resourceUri": "ui://auto-house/see.html" }
            }
        }),
        json!({
            "name": "ah_refs",
            "title": "Locate Exact Symbol References ( -r )",
            "description": "Locate every exact AST reference/call site across the project for a module, class, function, method, global variable, or class/instance attribute ( filtering out comments, strings, and shadowed local variables ).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_path": {
                        "type": "string",
                        "description": "Path to the Python project root directory."
                    },
                    "symbol": {
                        "type": "string",
                        "description": "Symbol selectors, e.g. `COUNTRY_PROXIES`, `Base.get_nickname`, `Order.status`, `config.py`, or comma-separated list."
                    }
                },
                "required": ["project_path", "symbol"]
            },
            "_meta": {
                "ui": { "resourceUri": "ui://auto-house/refs.html" }
            }
        }),
        json!({
            "name": "ah_final",
            "title": "Sequential Full-Project Audit ( -f / --final )",
            "description": "WARNING — HIGH TOKEN & TIME CONSUMPTION ( do NOT invoke during urgent hotfixes or time-critical rescue tasks — sequential File 1..N streaming is significantly slower than targeted `ah_elements` / `ah_see` / `ah_refs`; language-agnostic — works on any project directory, Python or non-Python ): sequentially stream every readable source and core configuration file in the project from File 1 to File N ( in contiguous 780-line / 40 KB-capped slices backed by the SHA-256 LRU memory cache ). In Antigravity, calling `ah_final` in the Main Conversation is forbidden — spawn 1 dedicated isolated Subagent ( `invoke_subagent` with `TypeName: \"self\"` ): on Pass #1 ( initial pass ), AutoHouse always overwrites `Prompt` with the built-in zero-bias full-project audit template and notifies you why; from Pass #2 onward ( after edits via `ah_change`, native `edit_file` / `write_file`, or shell/Bash `run_command`, or on any subsequent pass ), AutoHouse never overwrites custom `Prompt`s — if you pass a custom `Prompt`, 1 final promptless pass ( `Prompt: \"@ah_final:<project_path>\"` ) is required at the end before `-n` ( Round End ) or `-b` ( Build ) unlocks ( whereas passing `Prompt: \"@ah_final:<project_path>\"` without custom text runs a promptless Clean-Room pass that unlocks upon zero-edit completion ).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_path": {
                        "type": "string",
                        "description": "Absolute or relative path to the project root directory to audit sequentially."
                    },
                    "reset": {
                        "type": "boolean",
                        "description": "If true ( --final-reset ), restarts the sequential cursor back at File 1 Part 1."
                    }
                },
                "required": ["project_path"]
            },
            "_meta": {
                "ui": { "resourceUri": "ui://auto-house/final.html" }
            }
        }),
        json!({
            "name": "ah_global",
            "title": "Goal-Focused Full-Project Sweep ( ah_global )",
            "description": "WARNING — HIGH TOKEN & TIME CONSUMPTION ( do NOT invoke during urgent hotfixes or time-critical rescue tasks — sequential File 1..N streaming is significantly more time-consuming; MCP & Plugin exclusive; language-agnostic across any project directory ): sequentially stream every readable source and configuration file in the project from File 1 to File N ( in contiguous 780-line / 40 KB-capped slices backed by the SHA-256 LRU memory cache ) to answer or extract data for ONE specific `goal`, ignoring all unrelated concerns. Unlike `ah_final` ( `-f` ), `ah_global` NEVER overwrites your target `goal`, NEVER locks `-n` or `-b`, and NEVER unlocks an active `-f` audit gate. In Antigravity, calling `ah_global` directly in the Main Conversation is forbidden — spawn 1 dedicated isolated Subagent ( `invoke_subagent` with `TypeName: \"self\"` ) carrying your target `goal` ( or `Prompt: \"@ah_global:<project_path>|<goal>\"` ) to stream File 1 through `is_last_file: true` and return findings strictly for that goal.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_path": {
                        "type": "string",
                        "description": "Absolute or relative path to the project root directory to sweep sequentially."
                    },
                    "goal": {
                        "type": "string",
                        "description": "Target mission or extraction objective for this sweep ( required on Step 1; subsequent steps inherit the active session goal automatically )."
                    },
                    "reset": {
                        "type": "boolean",
                        "description": "If true, restarts the sequential `ah_global` cursor back at File 1 Part 1."
                    }
                },
                "required": ["project_path"]
            },
            "_meta": {
                "ui": { "resourceUri": "ui://auto-house/global.html" }
            }
        }),
        json!({
            "name": "ah_change",
            "title": "Scaffold or Edit Python Code ( -c )",
            "description": "Mandatory tool for all Python creation and modification inside Python projects ( `init` project template, `pkg` package, `script` file, `add` object/code, `edit` scoped lines ). For `init`: `author_name` and `author_email` are mandatory ( ask the user if unknown ); when run inside a cloned GitHub repo, `[project.urls]` is auto-populated from `origin`. For `add` ( pure insertion ): NO `head` or `tail` anchors are needed — pass `target` ( and optional `after_line` ) + `code`. For `edit` ( replacing existing lines ): provide `target` ( object name like `Base.login`, or `<module>` with `file_path` for top-level non-object code ), 1-based `start_line` & `end_line`, `head` ( first <=8 chars of `start_line` after `trim_start` ), `tail` ( last <=8 chars of `end_line` after `trim_end` ), and `code`. Automatically validates PEP 8 naming/indentation, syntax & <=60-char @ah rules, normalizes PEP 8 blank-line spacing, stages snapshots for 30-round undo, and renders a red/green diff.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["init", "pkg", "script", "add", "edit"],
                        "description": "`init` ( project template ), `pkg` ( package __init__.py ), `script` ( .py file ), `add` ( insert new object/code ), or `edit` ( anchor-verified line range edit )."
                    },
                    "project_path": {
                        "type": "string",
                        "description": "Project root directory path."
                    },
                    "target": {
                        "type": "string",
                        "description": "For `edit`: mandatory object name ( e.g. `Wallet.wallet_transfer`, `COUNTRY_PROXIES` ), or `<module>` for non-object top-level code. For `add`: `.py` file, class name ( to insert inside class ), or existing function/method/variable name ( to cluster immediately after it ). For `pkg`/`script`: relative package or script path."
                    },
                    "file_path": {
                        "type": "string",
                        "description": "Optional explicit relative `.py` path ( required when `target` is `<module>` or ambiguous )."
                    },
                    "name": {
                        "type": "string",
                        "description": "Optional package/project name override for `init`."
                    },
                    "summary": {
                        "type": "string",
                        "description": "Optional concise single-line `<= 60`-char `ah(\"...\")` module summary for `init`, `pkg`, or `script`."
                    },
                    "author_name": {
                        "type": "string",
                        "description": "Mandatory for `init`: author name written to `[project].authors` in `pyproject.toml` ( ask the user directly if unknown )."
                    },
                    "author_email": {
                        "type": "string",
                        "description": "Mandatory for `init`: author email written to `[project].authors` in `pyproject.toml` ( ask the user directly if unknown )."
                    },
                    "after_line": {
                        "type": "integer",
                        "description": "Optional 1-based line number after which `add` inserts code ( `0` = top of file )."
                    },
                    "start_line": {
                        "type": "integer",
                        "description": "Required for `edit`: 1-based inclusive start line."
                    },
                    "end_line": {
                        "type": "integer",
                        "description": "Required for `edit`: 1-based inclusive end line."
                    },
                    "head": {
                        "type": "string",
                        "description": "Required for `edit`: first `min(8, len)` characters of `start_line` after stripping leading whitespace ( `trim_start` )."
                    },
                    "tail": {
                        "type": "string",
                        "description": "Required for `edit`: last `min(8, len)` characters of `end_line` after stripping trailing whitespace ( `trim_end` )."
                    },
                    "code": {
                        "type": "string",
                        "description": "Python source code to write ( `script` ), insert ( `add` ), or replace `start_line..end_line` with ( `edit`; empty string deletes the lines )."
                    },
                    "overwrite": {
                        "type": "boolean",
                        "description": "Allow overwriting an existing file in `init` / `pkg` / `script`."
                    }
                },
                "required": ["action", "project_path"]
            },
            "_meta": {
                "ui": { "resourceUri": "ui://auto-house/change.html" }
            }
        }),
        json!({
            "name": "ah_build",
            "title": "Format, Verify, Build & Release ( -b / -y )",
            "description": "Run PEP 8/440/621, `<= 60`-char `@ah`, `ruff`, and `basedpyright` quality gates, package `.whl` / `.tar.gz` artifacts, and for Git-remote-bound projects verify `[project].version` was bumped, run `git add -A`, and return `git_status_lines` awaiting confirmation. Pass `confirm_push: true` ( CLI `ah -y` ) after reviewing `git_status_lines` to commit `Upgrade to <version>` and push to remote.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_path": {
                        "type": "string",
                        "description": "Path to the Python project root directory."
                    },
                    "check_only": {
                        "type": "boolean",
                        "description": "If true, formats spacing and runs all PEP, @ah, ruff & basedpyright gate checks without building wheel artifacts or staging Git release."
                    },
                    "confirm_push": {
                        "type": "boolean",
                        "description": "Step 2 of GitHub release ( CLI `ah -y` ): set `true` after reviewing `git_status_lines` from Step 1 to commit `Upgrade to <version>` and push to remote."
                    }
                },
                "required": ["project_path"]
            },
            "_meta": {
                "ui": { "resourceUri": "ui://auto-house/build.html" }
            }
        }),
        json!({
            "name": "ah_end",
            "title": "Seal Modification Round ( -n / --end )",
            "description": "Seal all uncommitted file modifications from the current round into a permanent snapshot in AutoHouse's 30-round rollback history ( automatic at end-of-turn in Antigravity; call manually before finishing a modification turn in standalone MCP clients ).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "note": {
                        "type": "string",
                        "description": "Optional brief summary note for this modification round."
                    }
                }
            }
        }),
        json!({
            "name": "ah_undo",
            "title": "Inspect or Roll Back 30-Round History ( -u / --undo )",
            "description": "List the latest 30 recorded modification rounds and their IDs ( when `round_id` is omitted ), or time-travel workspace files back to the state immediately before `round_id` was executed.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "round_id": {
                        "type": "string",
                        "description": "Optional round ID to roll back ( e.g. `r12-8f3a1c`, `12`, `8f3a1c`, or `latest` ). Omit to list the 30 recorded rounds without modifying disk."
                    },
                    "force": {
                        "type": "boolean",
                        "description": "If true, overwrites files even if they were modified outside AutoHouse after the last recorded round."
                    }
                }
            }
        }),
        json!({
            "name": "ah_installed",
            "title": "List Installed Language Packs ( -i / --installed )",
            "description": "List installed AutoHouse language support packs, supported file extensions, project root markers, and runtime packages ( CLI `ah -i` ).",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
        json!({
            "name": "ah_language",
            "title": "List or Install Language Support Packs ( -l / --language )",
            "description": "Install or sync a language support pack ( e.g. `py` ) including offline runtime wheel injection and isolated checker provisioning, or omit `lang` to list available and installed language packs ( CLI `ah -l` ).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "lang": {
                        "type": "string",
                        "description": "Optional language pack code to install or sync ( e.g. `py` ). Omit to list the full language and plugin catalog."
                    },
                    "scope_path": {
                        "type": "string",
                        "description": "Optional project directory, virtualenv root, or Python interpreter path to inject the runtime wheel into."
                    }
                }
            }
        }),
        json!({
            "name": "ah_plugin",
            "title": "List or Install AI Host Plugins ( -p / --plugin )",
            "description": "Install or sync an AutoHouse AI host plugin ( e.g. `antigravity` ) compiled with currently installed language standards, or omit `host` to list supported host plugins ( CLI `ah -p` ).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "host": {
                        "type": "string",
                        "description": "Optional target AI host identifier ( e.g. `antigravity` ). Omit to list host plugin status."
                    }
                }
            }
        }),
        json!({
            "name": "ah_upgrade",
            "title": "Upgrade AutoHouse Binary ( --upgrade )",
            "description": "Check for or install the latest AutoHouse release via Homebrew or GitHub Releases ( CLI `ah --upgrade` ).",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
        json!({
            "name": "ah_purge",
            "title": "Purge Language Pack, Host Plugin, or Full AutoHouse ( --purge )",
            "description": "Purge a specific language pack ( `py` ) or host plugin ( `antigravity` ), or omit `target` with `confirm: true` to execute full AutoHouse self-destruct ( CLI `ah --purge` ).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {
                        "type": "string",
                        "description": "Optional target to purge ( e.g. `py` or `antigravity` ). Omit only when performing full AutoHouse uninstallation."
                    },
                    "confirm": {
                        "type": "boolean",
                        "description": "Required `true` safety confirmation when `target` is omitted for full self-destruct ( CLI `ah --purge -y` )."
                    }
                }
            }
        }),
        json!({
            "name": "ah_daemon",
            "title": "Inspect or Control Resident Cache Daemon ( --status / -m / --stop )",
            "description": "Query resident SHA-256 memory cache daemon telemetry ( `status` ), update memory budget in MB ( `memory` ), or stop the daemon and release RAM ( `stop` ).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["status", "memory", "stop"],
                        "description": "Daemon operation: `status` ( CLI `ah --status` ), `memory` ( CLI `ah -m <MB>` ), or `stop` ( CLI `ah --stop` )."
                    },
                    "memory_mb": {
                        "type": "integer",
                        "description": "New memory cache limit in MB when `action` is `memory`."
                    }
                }
            }
        }),
        json!({
            "name": "ah_monitor",
            "title": "AutoHouse",
            "description": "Open the persistent AutoHouse side-pane console showing resident SHA-256 memory cache telemetry, installed language support packs, and the 30-round modification history.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "known_sig": {
                        "type": "string",
                        "description": "Last poll signature held by the UI view for zero-overhead delta polling."
                    }
                }
            },
            "_meta": {
                "ui": {
                    "resourceUri": "ui://auto-house/monitor.html",
                    "permissions": {
                        "clipboardWrite": {}
                    }
                },
                "com.google.antigravity/ui": {
                    "entrypoints": [
                        { "type": "aux_pane", "title": "AutoHouse" },
                        { "type": "global", "title": "AutoHouse" }
                    ]
                }
            }
        }),
        json!({
            "name": "ah_app_poll",
            "title": "Poll Daemon & 30-Round History",
            "description": "Internal UI polling endpoint for AutoHouse monitor view.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "known_sig": {
                        "type": "string",
                        "description": "Last poll signature held by the UI view for zero-overhead delta polling."
                    },
                    "clear_events": {
                        "type": "boolean",
                        "description": "Clear pending guardrail intercept notifications after returning them."
                    },
                    "probe_gate_kind": {
                        "type": "string",
                        "description": "Optional guardrail probe filter ( e.g. `read_file` or `edit_file` )."
                    },
                    "since_ms": {
                        "type": "integer",
                        "description": "Optional Unix millisecond floor when probing recent guardrail events."
                    }
                }
            },
            "_meta": {
                "ui": {
                    "visibility": ["app"]
                }
            }
        }),
        json!({
            "name": "ah_app_manage",
            "title": "Manage AutoHouse Update, Language Packs & Host Plugins",
            "description": "Internal UI endpoint for triggering full-stack AutoHouse self-upgrade or installing/purging language support packs and host plugins from the AutoHouse MANAGE console.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["upgrade_base", "install_language", "purge_language", "install_plugin", "purge_plugin"],
                        "description": "Management action requested by the MANAGE UI."
                    },
                    "target": {
                        "type": "string",
                        "description": "Target identifier: `ah` for `upgrade_base`, language code ( e.g. `py` ), or host plugin identifier ( e.g. `antigravity` )."
                    }
                },
                "required": ["action", "target"]
            },
            "_meta": {
                "ui": {
                    "visibility": ["app"]
                }
            }
        }),
    ]
}

fn cap_utf8_preview(s: &str, max_bytes: usize) -> (String, bool) {
    if s.len() <= max_bytes {
        return (s.to_string(), false);
    }
    let mut cut = max_bytes;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    if let Some(nl) = s[..cut].rfind('\n') {
        cut = nl;
    }
    (s[..cut].to_string(), true)
}

fn dispatch_mcp_tool_call(params: &Value) -> Value {
    let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let exec_res: Result<(String, Value)> = match tool_name {
        "ah_elements" => {
            let p = req_str(&args, "project_path").or_else(|_| req_str(&args, "path"));
            p.and_then(|path_str| {
                ensure_language_pack_installed("py")?;
                let res = scan_via_daemon(Path::new(&path_str))?;
                let compact = format_project_compact(&res);
                let (elements_preview, truncated) =
                    cap_utf8_preview(&compact, MAX_ELEMENTS_UI_PREVIEW_BYTES);

                let ui_data = json!({
                    "ui_kind": "elements",
                    "project_root": res.project_root,
                    "summary": res.summary,
                    "elements_preview": elements_preview,
                    "elements_truncated": truncated
                });
                Ok((compact, ui_data))
            })
        }

        "ah_tree" => {
            let p = req_str(&args, "project_path").or_else(|_| req_str(&args, "path"));
            p.and_then(|path_str| {
                ensure_language_pack_installed("py")?;
                let res = tree_via_daemon(Path::new(&path_str))?;
                let compact = format_tree_compact(&res);
                let (preview, truncated) =
                    cap_utf8_preview(&compact, MAX_ELEMENTS_UI_PREVIEW_BYTES);
                let ui_data = json!({
                    "ui_kind": "tree",
                    "project_root": res.project_root,
                    "summary": res.summary,
                    "tree_preview": preview,
                    "tree_truncated": truncated
                });
                Ok((compact, ui_data))
            })
        }

        "ah_see" => {
            let p = req_str(&args, "project_path").or_else(|_| req_str(&args, "path"));
            let t = req_str(&args, "target").or_else(|_| req_str(&args, "targets"));
            let show_all = args
                .get("show_all")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let include_tree = args
                .get("include_tree")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            p.and_then(|path_str| {
                ensure_language_pack_installed("py")?;
                let target_str = t?;
                let queries = vec![target_str.clone()];
                if include_tree {
                    let res = see_and_tree_via_daemon(Path::new(&path_str), queries, show_all)?;
                    let compact = format_see_and_tree_compact(&res);
                    let tree_section = compact
                        .rsplit_once("\n# tree (target: ")
                        .map(|(_, tail)| format!("# tree (target: {tail}"))
                        .unwrap_or_default();
                    let (tree_preview, _) = cap_utf8_preview(&tree_section, 60_000);
                    let ui_targets: Vec<Value> = res
                        .see
                        .iter()
                        .map(|item| {
                            let capped: String = item
                                .rendered_source
                                .lines()
                                .take(200)
                                .collect::<Vec<_>>()
                                .join("\n");
                            json!({
                                "id": item.id,
                                "kind": item.kind,
                                "file_path": item.file_path,
                                "lines": item.lines,
                                "folded": item.folded,
                                "rendered_source": capped
                            })
                        })
                        .collect();
                    let ui_data = json!({
                        "ui_kind": "see",
                        "project_root": res.project_root,
                        "target_label": target_str,
                        "targets": ui_targets,
                        "tree_summary": {
                            "root_count": res.tree.roots.len(),
                            "active_node_count": res.tree.nodes.len(),
                            "edge_count": res.tree.edges.len(),
                            "isolated_omitted_count": 0,
                            "scan_duration_ms": res.tree.scan_duration_ms
                        },
                        "tree_preview": tree_preview
                    });
                    Ok((compact, ui_data))
                } else {
                    let res = see_via_daemon(Path::new(&path_str), queries, show_all)?;
                    let compact = format_see_compact(&res);
                    let ui_targets: Vec<Value> = res
                        .targets
                        .iter()
                        .map(|item| {
                            let capped: String = item
                                .rendered_source
                                .lines()
                                .take(200)
                                .collect::<Vec<_>>()
                                .join("\n");
                            json!({
                                "id": item.id,
                                "kind": item.kind,
                                "file_path": item.file_path,
                                "lines": item.lines,
                                "folded": item.folded,
                                "rendered_source": capped
                            })
                        })
                        .collect();
                    let ui_data = json!({
                        "ui_kind": "see",
                        "project_root": res.project_root,
                        "target_label": target_str,
                        "targets": ui_targets
                    });
                    Ok((compact, ui_data))
                }
            })
        }

        "ah_refs" => {
            let p = req_str(&args, "project_path").or_else(|_| req_str(&args, "path"));
            let sym = req_str(&args, "symbol").or_else(|_| req_str(&args, "target"));
            p.and_then(|path_str| {
                ensure_language_pack_installed("py")?;
                let sym_str = sym?;
                let res = refs_via_daemon(Path::new(&path_str), vec![sym_str.clone()])?;
                let compact = format_refs_compact(&res);
                let ui_targets: Vec<Value> = res
                    .targets
                    .iter()
                    .map(|t| {
                        let capped_refs: Vec<_> = t.references.iter().take(120).collect();
                        json!({
                            "id": t.id,
                            "kind": t.kind,
                            "file_path": t.file_path,
                            "lines": t.lines,
                            "ref_count": t.ref_count,
                            "file_count": t.file_count,
                            "references": capped_refs
                        })
                    })
                    .collect();
                let ui_data = json!({
                    "ui_kind": "refs",
                    "project_root": res.project_root,
                    "target_label": sym_str,
                    "summary": res.summary,
                    "targets": ui_targets
                });
                Ok((compact, ui_data))
            })
        }

        "ah_final" => {
            let p = req_str(&args, "project_path").or_else(|_| req_str(&args, "path"));
            let reset = args.get("reset").and_then(Value::as_bool).unwrap_or(false);
            p.and_then(|path_str| {
                let rep = final_step_via_daemon(Path::new(&path_str), reset)?;
                let compact = format_final_step_compact(&rep);
                let total_line_cnt = rep.content.lines().count();
                let ui_lines: String = rep.content.lines().take(240).collect::<Vec<_>>().join("\n");
                let ui_truncated = total_line_cnt > 240;
                let mut ui_data = serde_json::to_value(&rep)?;
                if let Some(obj) = ui_data.as_object_mut() {
                    obj.insert("ui_kind".to_string(), json!("final"));
                    obj.insert("content".to_string(), json!(ui_lines));
                    obj.insert("content_truncated".to_string(), json!(ui_truncated));
                }
                Ok((compact, ui_data))
            })
        }

        "ah_global" => {
            let p = req_str(&args, "project_path").or_else(|_| req_str(&args, "path"));
            let goal = args
                .get("goal")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let reset = args.get("reset").and_then(Value::as_bool).unwrap_or(false);
            p.and_then(|path_str| {
                let rep = global_step_via_daemon(Path::new(&path_str), goal, reset)?;
                let compact = format_global_step_compact(&rep);
                let total_line_cnt = rep.content.lines().count();
                let ui_lines: String = rep.content.lines().take(240).collect::<Vec<_>>().join("\n");
                let ui_truncated = total_line_cnt > 240;
                let mut ui_data = serde_json::to_value(&rep)?;
                if let Some(obj) = ui_data.as_object_mut() {
                    obj.insert("ui_kind".to_string(), json!("global"));
                    obj.insert("content".to_string(), json!(ui_lines));
                    obj.insert("content_truncated".to_string(), json!(ui_truncated));
                }
                Ok((compact, ui_data))
            })
        }

        "ah_change" => serde_json::from_value::<ChangeRequest>(args.clone())
            .map_err(|e| anyhow::anyhow!("Invalid `ah_change` arguments: {e}"))
            .and_then(|req| {
                ensure_language_pack_installed("py")?;
                let res = change_via_daemon(req)?;
                let compact = format_change_compact(&res);
                let mut ui_data = serde_json::to_value(&res)?;
                if let Some(obj) = ui_data.as_object_mut() {
                    obj.insert("ui_kind".to_string(), json!("change"));
                }
                Ok((compact, ui_data))
            }),

        "ah_build" => {
            let p = req_str(&args, "project_path").or_else(|_| req_str(&args, "path"));
            let check_only = args
                .get("check_only")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let confirm_push = args
                .get("confirm_push")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            p.and_then(|path_str| {
                ensure_language_pack_installed("py")?;
                let res = build_via_daemon(Path::new(&path_str), check_only, confirm_push)?;
                let compact = format_build_compact(&res);
                let mut ui_data = serde_json::to_value(&res)?;
                if let Some(obj) = ui_data.as_object_mut() {
                    obj.insert("ui_kind".to_string(), json!("build"));
                }
                Ok((compact, ui_data))
            })
        }

        "ah_end" => {
            let note = args
                .get("note")
                .or_else(|| args.get("summary"))
                .and_then(Value::as_str)
                .map(String::from);
            seal_active_round(note).and_then(|rep| {
                let txt = format_round_end_compact(&rep);
                let ui_data = serde_json::to_value(&rep)?;
                Ok((txt, ui_data))
            })
        }

        "ah_undo" => (|| -> anyhow::Result<(String, Value)> {
            let target_opt = args
                .get("round_id")
                .or_else(|| args.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);

            match target_opt {
                Some(rid) => {
                    let rep = undo_to_round(rid, force)?;
                    flush_daemon_cache_if_running();
                    let txt = format_undo_compact(&rep);
                    let ui_data = serde_json::to_value(&rep)?;
                    Ok((txt, ui_data))
                }
                None => {
                    let rep = list_rounds();
                    let txt = format_rounds_compact(&rep);
                    let ui_data = serde_json::to_value(&rep)?;
                    Ok((txt, ui_data))
                }
            }
        })(),

        "ah_installed" => {
            let rep = installed_languages_report();
            let txt = format_installed_compact(&rep);
            serde_json::to_value(&rep)
                .map_err(anyhow::Error::from)
                .map(|v| (txt, v))
        }

        "ah_language" => (|| -> anyhow::Result<(String, Value)> {
            let lang_opt = args
                .get("lang")
                .or_else(|| args.get("code"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let scope_opt = args
                .get("scope_path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(Path::new);
            match lang_opt {
                Some(code) => {
                    let rep = install_language_pack(code, scope_opt, None)?;
                    let txt = format_language_install_compact(&rep);
                    Ok((txt, serde_json::to_value(&rep)?))
                }
                None => {
                    let cat = extensions_catalog_report(None);
                    let txt = format_extensions_catalog_compact(&cat);
                    Ok((txt, serde_json::to_value(&cat)?))
                }
            }
        })(),

        "ah_plugin" => (|| -> anyhow::Result<(String, Value)> {
            let host_opt = args
                .get("host")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match host_opt {
                Some(host) => {
                    let rep = install_plugin(host, None)?;
                    let txt = format_plugin_install_compact(&rep);
                    Ok((txt, serde_json::to_value(&rep)?))
                }
                None => {
                    let cat = extensions_catalog_report(None);
                    let txt = format_extensions_catalog_compact(&cat);
                    Ok((txt, serde_json::to_value(&cat)?))
                }
            }
        })(),

        "ah_upgrade" => execute_upgrade(None).and_then(|rep| {
            let txt = format_upgrade_compact(&rep);
            Ok((txt, serde_json::to_value(&rep)?))
        }),

        "ah_purge" => (|| -> anyhow::Result<(String, Value)> {
            let target_opt = args
                .get("target")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let confirm = args
                .get("confirm")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if target_opt.is_none() && !confirm {
                anyhow::bail!(
                    "Refusing full self-destruct via `ah_purge` without `\"confirm\": true` ( or specify `\"target\": \"py\"` / `\"antigravity\"` for targeted purge )"
                );
            }
            let (rep, pending) = execute_purge(target_opt, None)?;
            let txt = format_purge_compact(&rep);
            let val = serde_json::to_value(&rep)?;
            if let Some(p) = pending
                && let Ok(mut guard) = PENDING_MCP_SELF_DELETE.lock()
            {
                *guard = Some(p);
            }
            Ok((txt, val))
        })(),

        "ah_daemon" => (|| -> anyhow::Result<(String, Value)> {
            let act = args
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("status")
                .trim();
            match act {
                "status" => {
                    let st = query_daemon_status()?;
                    let txt = format_status_compact(&st);
                    Ok((txt, serde_json::to_value(&st)?))
                }
                "memory" => {
                    let mb = args
                        .get("memory_mb")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| {
                            anyhow::anyhow!("`memory_mb` is required when `action` is `memory`")
                        })? as usize;
                    let st = update_memory_limit(mb)?;
                    let txt = format_status_compact(&st);
                    Ok((txt, serde_json::to_value(&st)?))
                }
                "stop" => {
                    let was_running = stop_daemon()?;
                    let txt = if was_running {
                        "daemon: stopped ( memory released )".to_string()
                    } else {
                        "daemon: already stopped".to_string()
                    };
                    Ok((txt, json!({ "stopped": was_running })))
                }
                other => anyhow::bail!("Unknown `ah_daemon` action `{other}`"),
            }
        })(),

        "ah_monitor" => build_monitor_mcp_payload(None),

        "ah_app_poll" => {
            if let Some(kind) = args
                .get("probe_gate_kind")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let since_ms = args.get("since_ms").and_then(Value::as_u64).unwrap_or(0);
                let denial = crate::plugin::probe_recent_hook_denial(kind, since_ms);
                Ok((
                    "gate_probe".to_string(),
                    match denial {
                        Some(reason) => json!({
                            "gate_denied": true,
                            "reason": reason
                        }),
                        None => json!({
                            "gate_denied": false
                        }),
                    },
                ))
            } else {
                let known_sig = args
                    .get("known_sig")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                poll_monitor_mcp_payload(known_sig)
            }
        }

        "ah_app_manage" => (|| -> anyhow::Result<(String, Value)> {
            let act = req_str(&args, "action")?;
            let target = req_str(&args, "target")?;
            let mut upgrade_rep_opt = None;
            let notice = match act.as_str() {
                "upgrade_base" => {
                    let rep = execute_upgrade(None)?;
                    let mut sync_bits = Vec::new();
                    if !rep.synced_languages.is_empty() {
                        sync_bits.push(format!("packs: {}", rep.synced_languages.join(", ")));
                    }
                    if !rep.synced_plugins.is_empty() {
                        sync_bits.push(format!("plugins: {}", rep.synced_plugins.join(", ")));
                    }
                    let sync_tail = if sync_bits.is_empty() {
                        String::new()
                    } else {
                        format!(" · reinstalled {}", sync_bits.join(" & "))
                    };
                    let msg = match rep.status.as_str() {
                        "upgraded" => {
                            let nv = rep.latest_version.as_deref().unwrap_or("latest");
                            format!(
                                "Upgraded AutoHouse to v{nv} on disk ( {} ){sync_tail} — reload MCP or restart IDE to activate v{nv}",
                                rep.channel
                            )
                        }
                        "up_to_date" => format!(
                            "AutoHouse v{} is already up to date ( {} ){sync_tail}",
                            rep.current_version, rep.channel
                        ),
                        _ => format!("{}{sync_tail}", rep.message),
                    };
                    upgrade_rep_opt = Some(rep);
                    msg
                }
                "install_language" => {
                    let rep = install_language_pack(&target, None, None)?;
                    let py_msg = if rep.injected_interpreters.is_empty() {
                        String::from("no active Python env needed update")
                    } else {
                        format!(
                            "injected `{}` into {}",
                            rep.code,
                            rep.injected_interpreters.join(", ")
                        )
                    };
                    let chk_msg = if rep.provisioned_checkers.is_empty() {
                        String::new()
                    } else {
                        format!(" · provisioned {}", rep.provisioned_checkers.join(" & "))
                    };
                    let plug_msg = if rep.synced_plugins.is_empty() {
                        String::new()
                    } else {
                        format!(" · synced plugin {}", rep.synced_plugins.join(", "))
                    };
                    format!(
                        "Installed [{}] {} v{} ( {}{}{} )",
                        rep.code, rep.name, rep.version, py_msg, chk_msg, plug_msg
                    )
                }
                "purge_language" => {
                    let (rep, _) = execute_purge(Some(&target), None)?;
                    let plug_msg = if rep.synced_plugins.is_empty() {
                        String::new()
                    } else {
                        format!(" · synced plugin {}", rep.synced_plugins.join(", "))
                    };
                    format!("Purged language pack [{}]{}", target, plug_msg)
                }
                "install_plugin" => {
                    let rep = install_plugin(&target, None)?;
                    let langs = if rep.synced_languages.is_empty() {
                        "none".to_string()
                    } else {
                        rep.synced_languages.join(", ")
                    };
                    format!(
                        "Installed host plugin [{}] ( languages: {} )",
                        rep.target_host, langs
                    )
                }
                "purge_plugin" => {
                    let (rep, _) = execute_purge(Some(&target), None)?;
                    format!(
                        "Purged host plugin [{}] ( removed {} paths — restart or refresh Antigravity plugins to unload completely, or click INSTALL to restore now )",
                        target,
                        rep.removed_paths.len()
                    )
                }
                other => anyhow::bail!("Unknown `ah_app_manage` action `{other}`"),
            };
            let (txt, mut payload) = build_monitor_mcp_payload(Some(notice))?;
            if let (Some(up_rep), Some(obj)) = (upgrade_rep_opt, payload.as_object_mut()) {
                obj.insert("upgrade_report".to_string(), serde_json::to_value(up_rep)?);
            }
            Ok((txt, payload))
        })(),

        other => Err(anyhow::anyhow!("Unknown MCP tool `{other}`")),
    };

    let ui_tool_kind = match tool_name {
        "ah_elements" => Some("elements"),
        "ah_tree" => Some("tree"),
        "ah_see" => Some("see"),
        "ah_refs" => Some("refs"),
        "ah_final" => Some("final"),
        "ah_global" => Some("global"),
        "ah_change" => Some("change"),
        "ah_build" => Some("build"),
        _ => None,
    };

    match exec_res {
        Ok((text, structured)) => json!({
            "content": [
                {
                    "type": "text",
                    "text": text
                }
            ],
            "structuredContent": structured,
            "isError": false
        }),
        Err(err) => {
            let raw_err = format!("{err:#}");
            if let Some(uk) = ui_tool_kind {
                // Deliver `isError: false` + `structuredContent.ui_error` for inline MCP App tools
                // so Antigravity always dispatches `ontoolresult` to the iframe (never freezing on
                // `RUNNING` and never raising a generic host "Error while running MCP tool" banner),
                // while still returning the full rejection text in `content` so the AI fixes & retries!
                json!({
                    "content": [
                        {
                            "type": "text",
                            "text": format!(
                                "[AutoHouse Guardrail — Tool Healthy; Request Rejected, Adjust & Retry] Error: {raw_err}"
                            )
                        }
                    ],
                    "structuredContent": {
                        "ui_kind": uk,
                        "ui_error": raw_err,
                        "guardrail_ok": true
                    },
                    "isError": false
                })
            } else {
                json!({
                    "content": [
                        {
                            "type": "text",
                            "text": format!("Error: {raw_err}")
                        }
                    ],
                    "isError": true
                })
            }
        }
    }
}

fn compute_fast_monitor_sig(daemon: &crate::daemon::DaemonStatus) -> String {
    fn file_stamp(p: &Path) -> (u64, u64) {
        let Ok(m) = std::fs::metadata(p) else {
            return (0, 0);
        };
        let mtime = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        (m.len(), mtime)
    }

    let rounds_root = persistent_data_dir().join("rounds");
    let idx_st = file_stamp(&rounds_root.join("index.json"));
    let act_st = file_stamp(&rounds_root.join("staging").join("active.json"));
    let py_st = file_stamp(&packs_dir().join("py").join("pack.json"));
    let plug_st = resolve_antigravity_plugins_root(None)
        .ok()
        .map(|r| {
            file_stamp(
                &r.join(PLUGIN_DIR_NAME)
                    .join("assets")
                    .join("synced_state.json"),
            )
        })
        .unwrap_or((0, 0));
    let conv_st = antigravity_conv_titles_sig();

    format!(
        "v{}:{}:{}:{}:{}:{}.{}:{}.{}:{}.{}:{}.{}:{}.{}",
        env!("CARGO_PKG_VERSION"),
        u8::from(daemon.running),
        daemon.pid.unwrap_or(0),
        daemon.used_bytes,
        daemon.cached_files,
        idx_st.0,
        idx_st.1,
        act_st.0,
        act_st.1,
        py_st.0,
        py_st.1,
        plug_st.0,
        plug_st.1,
        conv_st.0,
        conv_st.1
    )
}

fn poll_monitor_mcp_payload(known_sig: Option<&str>) -> anyhow::Result<(String, Value)> {
    let daemon = query_daemon_status()?;
    let cur_sig = compute_fast_monitor_sig(&daemon);
    if known_sig == Some(cur_sig.as_str()) {
        return Ok((
            "unchanged".to_string(),
            json!({
                "unchanged": true,
                "poll_sig": cur_sig
            }),
        ));
    }
    build_monitor_mcp_payload_with_daemon(daemon, cur_sig, None)
}

pub fn build_monitor_mcp_payload(flash_notice: Option<String>) -> anyhow::Result<(String, Value)> {
    let daemon = query_daemon_status()?;
    let cur_sig = compute_fast_monitor_sig(&daemon);
    build_monitor_mcp_payload_with_daemon(daemon, cur_sig, flash_notice)
}

fn build_monitor_mcp_payload_with_daemon(
    daemon: crate::daemon::DaemonStatus,
    poll_sig: String,
    flash_notice: Option<String>,
) -> anyhow::Result<(String, Value)> {
    let ver = env!("CARGO_PKG_VERSION");
    let installed_rep = installed_languages_report();
    let catalog_rep = extensions_catalog_report(None);
    let rounds_rep = list_rounds();
    let codes_lbl = if installed_rep.installed_codes.is_empty() {
        "none".to_string()
    } else {
        installed_rep.installed_codes.join(",")
    };
    let txt = format!(
        "AutoHouse Console v{ver} | languages: {codes_lbl} | daemon: {} | cached_files: {} | recorded_rounds: {}/{}",
        if daemon.running { "running" } else { "standby" },
        daemon.cached_files,
        rounds_rep.rounds.len(),
        rounds_rep.max_rounds
    );
    let ui_data = json!({
        "ui_kind": "monitor",
        "version": ver,
        "poll_sig": poll_sig,
        "daemon": daemon,
        "installed": installed_rep,
        "catalog": catalog_rep,
        "rounds_report": rounds_rep,
        "flash_notice": flash_notice
    });
    Ok((txt, ui_data))
}

fn req_str(args: &Value, key: &str) -> Result<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Missing required string argument `{key}`"))
}
