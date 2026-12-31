use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use clap::{CommandFactory, Parser};
use serde_json::json;

use auto_house::cache::{MemoryCache, load_config};
use auto_house::change::ChangeRequest;
use auto_house::daemon::{
    build_via_daemon, change_via_daemon, configured_idle_timeout_secs, execute_build_local,
    execute_change_local, execute_refs_local, execute_see_and_tree_local, execute_see_local,
    execute_tree_local, final_step_via_daemon, flush_daemon_cache_if_running, query_daemon_status,
    refs_via_daemon, run_daemon_server, scan_via_daemon, see_and_tree_via_daemon, see_via_daemon,
    stop_daemon, tree_via_daemon, update_memory_limit,
};
use auto_house::dist::{
    execute_purge, execute_upgrade, extensions_catalog_report, install_language_pack,
};
use auto_house::final_audit::step_final_audit_with_cache;
use auto_house::formatter::{
    format_build_compact, format_change_compact, format_extensions_catalog_compact,
    format_final_step_compact, format_installed_compact, format_language_install_compact,
    format_plugin_install_compact, format_project_compact, format_purge_compact,
    format_refs_compact, format_round_end_compact, format_rounds_compact,
    format_see_and_tree_compact, format_see_compact, format_status_compact, format_tree_compact,
    format_undo_compact, format_upgrade_compact,
};
use auto_house::history::{list_rounds, seal_active_round, undo_to_round};
use auto_house::lang::{ensure_language_pack_installed, installed_languages_report};
use auto_house::mcp::{build_monitor_mcp_payload, run_mcp_stdio_server};
use auto_house::plugin::{install_plugin, run_hook_handler};
use auto_house::scanner::scan_project;

const CLI_AFTER_HELP: &str = "\
Quick Start:
  ah -l py                 Install Python [py] AST support & @ah runtime
  ah -p antigravity        Install Google Antigravity MCP & UI plugin
  ah -e <PATH>             Scan project AST structural outline
  ah -t <PATH>             Build project-wide call-flow topology tree";

/// AutoHouse Multi-Language AST Analyzer & Editor ( `ah` )
#[derive(Debug, Parser)]
#[command(
    name = "ah",
    version,
    about = "AutoHouse ( ah ) — Multi-language AST scanner, call tree, scoped AI editor & 30-round time machine",
    override_usage = "ah <FLAG> [OPTIONS] [ARGS]...",
    after_help = CLI_AFTER_HELP
)]
struct Cli {
    // ── AST Inspection & Audit ───────────────────────────────────────────────
    /// Scan a project root ( or source file ) and output structural elements
    #[arg(
        short = 'e',
        long = "elements",
        help_heading = "AST Inspection & Audit",
        conflicts_with_all = ["tree", "see", "refs", "final_audit", "change", "build", "yes", "plugin", "language", "end", "undo", "installed", "upgrade", "purge", "mcp", "hook", "all", "memory", "status", "stop", "daemon"]
    )]
    elements: bool,

    /// Build call-flow topology tree from uncalled origins/scripts down to terminal callees ( combine with `-s` for target-focused tree )
    #[arg(
        short = 't',
        long = "tree",
        help_heading = "AST Inspection & Audit",
        conflicts_with_all = ["elements", "refs", "final_audit", "change", "build", "yes", "plugin", "language", "end", "undo", "installed", "upgrade", "purge", "mcp", "hook", "memory", "status", "stop", "daemon"]
    )]
    tree: bool,

    /// Inspect source code of classes, functions, methods, line spans ( `file.py:L10-L60` ), or scripts ( child defs folded with full `@start-end` index; scripts `<= 80` lines auto-unfold; `-a` for full source )
    #[arg(
        short = 's',
        long = "see",
        help_heading = "AST Inspection & Audit",
        conflicts_with_all = ["elements", "refs", "final_audit", "change", "build", "yes", "plugin", "language", "end", "undo", "installed", "upgrade", "purge", "mcp", "hook", "memory", "status", "stop", "daemon"]
    )]
    see: bool,

    /// Disable folding in `-s` / `--see` and output complete, unomitted source code
    #[arg(
        short = 'a',
        long = "all",
        requires = "see",
        help_heading = "AST Inspection & Audit"
    )]
    all: bool,

    /// Locate all exact AST reference/call sites of a symbol ( module, class, function, method, variable, or attribute ) across the project
    #[arg(
        short = 'r',
        long = "refs",
        help_heading = "AST Inspection & Audit",
        conflicts_with_all = ["elements", "tree", "see", "final_audit", "change", "build", "yes", "plugin", "language", "end", "undo", "installed", "upgrade", "purge", "mcp", "hook", "all", "memory", "status", "stop", "daemon"]
    )]
    refs: bool,

    /// Sequentially output every readable project file from first to last ( 780-line / 40 KB slices; high token & time usage, avoid during urgent hotfixes — locks `-n` and `-b` until `is_last_file: true` )
    #[arg(
        short = 'f',
        long = "final",
        help_heading = "AST Inspection & Audit",
        conflicts_with_all = ["elements", "tree", "see", "refs", "change", "build", "yes", "plugin", "language", "end", "undo", "installed", "upgrade", "purge", "monitor", "mcp", "hook", "all", "memory", "status", "stop", "daemon"]
    )]
    final_audit: bool,

    /// Restart `-f` / `--final` sequential audit back at File 1 Part 1
    #[arg(
        long = "final-reset",
        requires = "final_audit",
        help_heading = "AST Inspection & Audit"
    )]
    final_reset: bool,

    // ── Editing, History & Release ───────────────────────────────────────────
    /// Scaffold or modify source code ( `init`, `pkg`, `script`, `add`, `edit`, or `json` ) reading code payload from stdin Heredoc
    #[arg(
        short = 'c',
        long = "change",
        value_name = "ACTION",
        help_heading = "Editing, History & Release",
        conflicts_with_all = ["elements", "tree", "see", "refs", "final_audit", "build", "yes", "plugin", "language", "end", "undo", "installed", "upgrade", "purge", "mcp", "hook", "all", "memory", "status", "stop", "daemon"]
    )]
    change: Option<String>,

    /// Seal uncommitted file modifications from the current round into the persistent 30-round rollback history ( after running quality gates )
    #[arg(
        short = 'n',
        long = "end",
        value_name = "NOTE",
        num_args = 0..=1,
        default_missing_value = "",
        help_heading = "Editing, History & Release",
        conflicts_with_all = ["elements", "tree", "see", "refs", "final_audit", "change", "build", "yes", "plugin", "language", "undo", "installed", "upgrade", "purge", "mcp", "hook", "all", "memory", "status", "stop", "daemon"]
    )]
    end: Option<String>,

    /// List the 30 recorded modification rounds ( when `<ROUND_ID>` is omitted ) or roll back workspace files to before `<ROUND_ID>`
    #[arg(
        short = 'u',
        long = "undo",
        value_name = "ROUND_ID",
        num_args = 0..=1,
        default_missing_value = "",
        help_heading = "Editing, History & Release",
        conflicts_with_all = ["elements", "tree", "see", "refs", "final_audit", "change", "build", "yes", "plugin", "language", "end", "installed", "upgrade", "purge", "mcp", "hook", "all", "memory", "status", "stop", "daemon"]
    )]
    undo: Option<String>,

    /// Force `-u` / `--undo` rollback even if target files were modified outside AutoHouse since the last round
    #[arg(
        long = "force",
        requires = "undo",
        help_heading = "Editing, History & Release"
    )]
    force: bool,

    /// Run language quality & failsafe gates, package distributable artifacts, and stage GitHub release ( `git add -A` + `git status` )
    #[arg(
        short = 'b',
        long = "build",
        help_heading = "Editing, History & Release",
        conflicts_with_all = ["elements", "tree", "see", "refs", "final_audit", "change", "yes", "plugin", "language", "end", "undo", "installed", "upgrade", "purge", "mcp", "hook", "all", "memory", "status", "stop", "daemon"]
    )]
    build: bool,

    /// Format spacing and run all syntax / `@ah` gate checks in `-b` without building wheel artifacts
    #[arg(
        long = "check-only",
        requires = "build",
        help_heading = "Editing, History & Release"
    )]
    check_only: bool,

    /// Confirm staged GitHub release prepared by `-b`, or confirm full `--purge` self-destruct non-interactively
    #[arg(
        short = 'y',
        long = "yes",
        help_heading = "Editing, History & Release",
        conflicts_with_all = ["elements", "tree", "see", "refs", "final_audit", "change", "build", "plugin", "language", "end", "undo", "installed", "upgrade", "mcp", "hook", "all", "memory", "status", "stop", "daemon"]
    )]
    yes: bool,

    // ── Extensions & Distribution ────────────────────────────────────────────
    /// Install or sync a language support pack ( e.g. `py` ) and inject its runtime package into active toolchains, or omit `<LANG>` to list catalog
    #[arg(
        short = 'l',
        long = "language",
        value_name = "LANG",
        num_args = 0..=1,
        default_missing_value = "",
        help_heading = "Extensions & Distribution",
        conflicts_with_all = ["elements", "tree", "see", "refs", "final_audit", "change", "build", "yes", "plugin", "end", "undo", "installed", "upgrade", "purge", "mcp", "hook", "all", "memory", "status", "stop", "daemon"]
    )]
    language: Option<String>,

    /// List currently installed AutoHouse language support packs ( e.g. `py` )
    #[arg(
        short = 'i',
        long = "installed",
        help_heading = "Extensions & Distribution",
        conflicts_with_all = ["elements", "tree", "see", "refs", "final_audit", "change", "build", "yes", "plugin", "language", "end", "undo", "upgrade", "purge", "mcp", "hook", "all", "memory", "status", "stop", "daemon"]
    )]
    installed: bool,

    /// Install or sync an AutoHouse AI host plugin ( e.g. `antigravity` ), or omit `<HOST>` to list host plugins
    #[arg(
        short = 'p',
        long = "plugin",
        value_name = "HOST",
        num_args = 0..=1,
        default_missing_value = "",
        help_heading = "Extensions & Distribution",
        conflicts_with_all = ["elements", "tree", "see", "refs", "final_audit", "change", "build", "yes", "language", "end", "undo", "installed", "upgrade", "purge", "mcp", "hook", "all", "memory", "status", "stop", "daemon"]
    )]
    plugin: Option<String>,

    /// Override target plugins root directory for `-p`, `-l`, `--purge`, or `--upgrade` ( for custom or isolated installs )
    #[arg(long = "plugin-dir", help_heading = "Extensions & Distribution")]
    plugin_dir: Option<PathBuf>,

    /// Upgrade AutoHouse to the latest release ( delegates to Homebrew on `brew` installs, or GitHub Releases when standalone )
    #[arg(
        long = "upgrade",
        help_heading = "Extensions & Distribution",
        conflicts_with_all = ["elements", "tree", "see", "refs", "final_audit", "change", "build", "yes", "plugin", "language", "end", "undo", "installed", "purge", "mcp", "hook", "all", "memory", "status", "stop", "daemon"]
    )]
    upgrade: bool,

    /// Purge a specific language pack ( `py` ) or host plugin ( `antigravity` ), or omit `<TARGET>` to purge all AutoHouse data, plugins, and executable ( long flag only )
    #[arg(
        long = "purge",
        value_name = "TARGET",
        num_args = 0..=1,
        default_missing_value = "",
        help_heading = "Extensions & Distribution",
        conflicts_with_all = ["elements", "tree", "see", "refs", "final_audit", "change", "build", "plugin", "language", "end", "undo", "installed", "upgrade", "mcp", "hook", "all", "memory", "status", "stop", "daemon"]
    )]
    purge: Option<String>,

    /// Positional arguments ( `<PATH>`, `<TARGET> <PATH>`, etc. )
    #[arg(value_name = "ARGS")]
    args: Vec<String>,

    // ── `-c` / `--change` Modifier Flags ─────────────────────────────────────
    /// Explicit `.py` file path for `-c` / `--change`
    #[arg(
        long = "file",
        requires = "change",
        help_heading = "Change Modifiers ( -c )"
    )]
    file: Option<String>,

    /// 1-based inclusive line range `<START>-<END>` ( or `<LINE>` ) for `-c edit`
    #[arg(
        long = "lines",
        requires = "change",
        help_heading = "Change Modifiers ( -c )"
    )]
    lines: Option<String>,

    /// First `min(8, len)` trimmed characters of `start_line` for `-c edit`
    #[arg(
        long = "head",
        requires = "change",
        help_heading = "Change Modifiers ( -c )"
    )]
    head: Option<String>,

    /// Last `min(8, len)` trimmed characters of `end_line` for `-c edit`
    #[arg(
        long = "tail",
        requires = "change",
        help_heading = "Change Modifiers ( -c )"
    )]
    tail: Option<String>,

    /// 1-based line number after which `-c add` inserts code ( `0` = top of file )
    #[arg(
        long = "after",
        requires = "change",
        help_heading = "Change Modifiers ( -c )"
    )]
    after: Option<usize>,

    /// Concise single-line `<= 60`-char `ah("...")` module summary for `-c init|pkg|script`
    #[arg(
        long = "summary",
        requires = "change",
        help_heading = "Change Modifiers ( -c )"
    )]
    summary: Option<String>,

    /// Package/project name override for `-c init`
    #[arg(
        long = "name",
        requires = "change",
        help_heading = "Change Modifiers ( -c )"
    )]
    name: Option<String>,

    /// Mandatory author name for `-c init` `[project].authors` ( AI must ask user if unknown )
    #[arg(
        long = "author-name",
        requires = "change",
        help_heading = "Change Modifiers ( -c )"
    )]
    author_name: Option<String>,

    /// Mandatory author email for `-c init` `[project].authors` ( AI must ask user if unknown )
    #[arg(
        long = "author-email",
        requires = "change",
        help_heading = "Change Modifiers ( -c )"
    )]
    author_email: Option<String>,

    /// Allow overwriting existing files in `-c init|pkg|script`
    #[arg(
        long = "overwrite",
        requires = "change",
        help_heading = "Change Modifiers ( -c )"
    )]
    overwrite: bool,

    // ── Daemon & Runtime Flags ───────────────────────────────────────────────
    /// Show combined AutoHouse console snapshot ( daemon cache, installed language packs, extensions catalog, and 30-round history )
    #[arg(
        long = "monitor",
        help_heading = "Daemon & Runtime",
        conflicts_with_all = ["elements", "tree", "see", "refs", "final_audit", "change", "build", "yes", "plugin", "language", "end", "undo", "installed", "upgrade", "purge", "mcp", "hook", "all", "memory", "status", "stop", "daemon"]
    )]
    monitor: bool,

    /// Show current background memory cache daemon status
    #[arg(
        long = "status",
        help_heading = "Daemon & Runtime",
        conflicts_with_all = ["elements", "tree", "see", "refs", "final_audit", "change", "build", "yes", "plugin", "language", "end", "undo", "installed", "upgrade", "purge", "monitor", "mcp", "hook", "all", "memory", "stop", "daemon"]
    )]
    status: bool,

    /// Set the resident in-memory cache limit in MB ( default: 800 MB )
    #[arg(
        short = 'm',
        long = "memory",
        value_name = "MB",
        help_heading = "Daemon & Runtime",
        conflicts_with_all = ["elements", "tree", "see", "refs", "final_audit", "change", "build", "yes", "plugin", "language", "end", "undo", "installed", "upgrade", "purge", "monitor", "mcp", "hook", "all", "status", "stop", "daemon"]
    )]
    memory: Option<usize>,

    /// Immediately release cached memory and stop the background daemon
    #[arg(
        long = "stop",
        help_heading = "Daemon & Runtime",
        conflicts_with_all = ["elements", "tree", "see", "refs", "final_audit", "change", "build", "yes", "plugin", "language", "end", "undo", "installed", "upgrade", "purge", "monitor", "mcp", "hook", "all", "memory", "status", "daemon"]
    )]
    stop: bool,

    /// Run in-process without starting or querying the background cache daemon
    #[arg(long = "no-daemon", help_heading = "Daemon & Runtime")]
    no_daemon: bool,

    /// Run as a standalone `stdio` JSON-RPC 2.0 Model Context Protocol ( MCP ) server ( works with or without Antigravity )
    #[arg(
        long = "mcp",
        help_heading = "Daemon & Runtime",
        conflicts_with_all = ["elements", "tree", "see", "refs", "final_audit", "change", "build", "yes", "plugin", "language", "end", "undo", "installed", "upgrade", "purge", "monitor", "hook", "all", "memory", "status", "stop", "daemon"]
    )]
    mcp: bool,

    /// Output structured JSON for programmatic consumption ( default is ultra-compact AI format )
    #[arg(short = 'j', long = "json", help_heading = "Daemon & Runtime")]
    json: bool,

    /// Internal flag: execute Antigravity lifecycle hook ( `pre-invocation`, `pre-tool-use`, `post-tool-use`, `stop` )
    #[arg(long = "hook", hide = true)]
    hook: Option<String>,

    /// Internal flag: run as background IPC cache daemon
    #[arg(long = "daemon", hide = true)]
    daemon: bool,

    /// Internal flag: override daemon idle auto-shutdown timeout in seconds ( default: 2700 = 45m )
    #[arg(long = "idle-timeout-secs", hide = true)]
    idle_timeout_secs: Option<u64>,
}

impl Cli {
    fn has_action(&self) -> bool {
        self.elements
            || self.tree
            || self.see
            || self.refs
            || self.final_audit
            || self.change.is_some()
            || self.build
            || self.yes
            || self.plugin.is_some()
            || self.language.is_some()
            || self.end.is_some()
            || self.undo.is_some()
            || self.installed
            || self.upgrade
            || self.purge.is_some()
            || self.monitor
            || self.mcp
            || self.hook.is_some()
            || self.memory.is_some()
            || self.status
            || self.stop
            || self.daemon
    }
}

fn parse_cli_args() -> Cli {
    let mut normalized = Vec::new();
    for arg in std::env::args_os() {
        if let Some(s) = arg.to_str() {
            // Normalize single-dash long aliases (`-plugin`, `-language`, `-tree`) gracefully
            if s == "-plugin" {
                normalized.push(std::ffi::OsString::from("--plugin"));
                continue;
            }
            if s == "-language" {
                normalized.push(std::ffi::OsString::from("--language"));
                continue;
            }
            if s == "-tree" {
                normalized.push(std::ffi::OsString::from("--tree"));
                continue;
            }
            if s == "-final" {
                normalized.push(std::ffi::OsString::from("--final"));
                continue;
            }
            let mut split_done = false;
            for flag in [
                "--elements=",
                "--tree=",
                "--see=",
                "--refs=",
                "--final=",
                "--build=",
            ] {
                if let Some(val) = s.strip_prefix(flag) {
                    let clean_flag = flag.trim_end_matches('=');
                    normalized.push(std::ffi::OsString::from(clean_flag));
                    normalized.push(std::ffi::OsString::from(val));
                    split_done = true;
                    break;
                }
            }
            if split_done {
                continue;
            }
        }
        normalized.push(arg);
    }
    if normalized.len() <= 1 {
        let mut cmd = Cli::command();
        let _ = cmd.print_help();
        let _ = writeln!(io::stdout());
        std::process::exit(0);
    }
    let cli = Cli::parse_from(normalized);
    if !cli.has_action() {
        let mut cmd = Cli::command();
        cmd.error(
            clap::error::ErrorKind::MissingRequiredArgument,
            "missing command flag ( e.g. `ah -e <PATH>`, `ah -t <PATH>`, `ah -l py`, or `ah -p antigravity`; run `ah --help` for all flags )",
        )
        .exit();
    }
    cli
}

fn main() -> Result<()> {
    let cli = parse_cli_args();

    if cli.daemon {
        let timeout = configured_idle_timeout_secs(cli.idle_timeout_secs);
        return run_daemon_server(timeout);
    }

    if cli.mcp {
        return run_mcp_stdio_server();
    }

    if let Some(hook_event) = &cli.hook {
        return run_hook_handler(hook_event);
    }

    if cli.final_audit {
        let target_path = match cli.args.len() {
            0 => PathBuf::from("."),
            1 => PathBuf::from(&cli.args[0]),
            n => bail!("`-f` / `--final` accepts at most 1 `<PATH>` argument ( got {n} )"),
        };
        let report = if cli.no_daemon {
            let cfg = load_config();
            let local_cache = Mutex::new(MemoryCache::new(cfg.max_memory_mb));
            step_final_audit_with_cache(&target_path, cli.final_reset, &local_cache)?
        } else {
            final_step_via_daemon(&target_path, cli.final_reset)?
        };
        if cli.json {
            write_stdout(&serde_json::to_string_pretty(&report)?)?;
        } else {
            write_stdout(&format_final_step_compact(&report))?;
        }
        return Ok(());
    }

    if cli.installed {
        if !cli.args.is_empty() {
            bail!(
                "`-i` / `--installed` takes no positional arguments ( got {:?} )",
                cli.args
            );
        }
        let rep = installed_languages_report();
        if cli.json {
            write_stdout(&serde_json::to_string_pretty(&rep)?)?;
        } else {
            write_stdout(&format_installed_compact(&rep))?;
        }
        return Ok(());
    }

    if let Some(end_note_raw) = &cli.end {
        let note = if !end_note_raw.trim().is_empty() {
            if !cli.args.is_empty() {
                bail!(
                    "Unexpected extra arguments for `-n` / `--end`: {:?}",
                    cli.args
                );
            }
            Some(end_note_raw.trim().to_string())
        } else if !cli.args.is_empty() {
            Some(cli.args.join(" "))
        } else {
            None
        };
        let rep = seal_active_round(note)?;
        if cli.json {
            write_stdout(&serde_json::to_string_pretty(&rep)?)?;
        } else {
            write_stdout(&format_round_end_compact(&rep))?;
        }
        return Ok(());
    }

    if let Some(undo_id_raw) = &cli.undo {
        let target_id_opt = if !undo_id_raw.trim().is_empty() {
            if !cli.args.is_empty() {
                bail!(
                    "Unexpected extra arguments for `-u` / `--undo`: {:?}",
                    cli.args
                );
            }
            Some(undo_id_raw.trim())
        } else if cli.args.len() == 1 {
            Some(cli.args[0].trim())
        } else if cli.args.is_empty() {
            None
        } else {
            bail!("`-u` / `--undo` accepts at most 1 `<ROUND_ID>` argument");
        };

        match target_id_opt {
            Some(rid) => {
                let rep = undo_to_round(rid, cli.force)?;
                flush_daemon_cache_if_running();
                if cli.json {
                    write_stdout(&serde_json::to_string_pretty(&rep)?)?;
                } else {
                    write_stdout(&format_undo_compact(&rep))?;
                }
            }
            None => {
                let rep = list_rounds();
                if cli.json {
                    write_stdout(&serde_json::to_string_pretty(&rep)?)?;
                } else {
                    write_stdout(&format_rounds_compact(&rep))?;
                }
            }
        }
        return Ok(());
    }

    if let Some(purge_raw) = &cli.purge {
        let target_opt = if !purge_raw.trim().is_empty() {
            if !cli.args.is_empty() {
                bail!(
                    "Unexpected extra positional arguments for `--purge`: {:?}",
                    cli.args
                );
            }
            Some(purge_raw.trim())
        } else if cli.args.len() == 1 {
            Some(cli.args[0].trim())
        } else if cli.args.is_empty() {
            None
        } else {
            bail!("`--purge` accepts at most 1 `<TARGET>` argument");
        };

        if target_opt.is_none() && !cli.yes {
            if !io::stdin().is_terminal() {
                bail!(
                    "Refusing non-interactive full self-destruct without confirmation ( pass `ah --purge -y` to permanently purge all AutoHouse data, plugins, and executable )"
                );
            }
            eprint!(
                "Purge ALL AutoHouse data ( 30-round history, runtime cache, language packs, host plugins ) and uninstall `ah` itself? [y/N]: "
            );
            let _ = io::stderr().flush();
            let mut reply = String::new();
            io::stdin().read_line(&mut reply)?;
            let ans = reply.trim().to_ascii_lowercase();
            if ans != "y" && ans != "yes" {
                write_stdout("purge: aborted by user")?;
                return Ok(());
            }
        }

        let (rep, pending_self_del) = execute_purge(target_opt, cli.plugin_dir.as_deref())?;
        if cli.json {
            write_stdout(&serde_json::to_string_pretty(&rep)?)?;
        } else {
            write_stdout(&format_purge_compact(&rep))?;
        }
        let _ = io::stdout().flush();
        if let Some(pending) = pending_self_del {
            pending.finalize();
        }
        return Ok(());
    }

    if cli.upgrade {
        if !cli.args.is_empty() {
            bail!(
                "Unexpected extra positional arguments for `--upgrade`: {:?}",
                cli.args
            );
        }
        let rep = execute_upgrade(cli.plugin_dir.as_deref())?;
        if cli.json {
            write_stdout(&serde_json::to_string_pretty(&rep)?)?;
        } else {
            write_stdout(&format_upgrade_compact(&rep))?;
        }
        return Ok(());
    }

    if let Some(lang_raw) = &cli.language {
        let (lang_opt, scope_opt): (Option<&str>, Option<PathBuf>) = if !lang_raw.trim().is_empty()
        {
            let sc = match cli.args.len() {
                0 => None,
                1 => Some(PathBuf::from(&cli.args[0])),
                n => bail!(
                    "`-l` / `--language <LANG>` accepts at most 1 `<SCOPE_PATH>` argument ( got {n} )"
                ),
            };
            (Some(lang_raw.trim()), sc)
        } else {
            match cli.args.len() {
                0 => (None, None),
                1 => (Some(cli.args[0].trim()), None),
                2 => (Some(cli.args[0].trim()), Some(PathBuf::from(&cli.args[1]))),
                n => {
                    bail!("`-l` / `--language` accepts at most `<LANG> [<SCOPE_PATH>]` ( got {n} )")
                }
            }
        };

        match lang_opt {
            Some(lang_code) => {
                let rep = install_language_pack(
                    lang_code,
                    scope_opt.as_deref(),
                    cli.plugin_dir.as_deref(),
                )?;
                if cli.json {
                    write_stdout(&serde_json::to_string_pretty(&rep)?)?;
                } else {
                    write_stdout(&format_language_install_compact(&rep))?;
                }
            }
            None => {
                let cat = extensions_catalog_report(cli.plugin_dir.as_deref());
                if cli.json {
                    write_stdout(&serde_json::to_string_pretty(&cat)?)?;
                } else {
                    write_stdout(&format_extensions_catalog_compact(&cat))?;
                }
            }
        }
        return Ok(());
    }

    if let Some(host_raw) = &cli.plugin {
        let host_opt = if !host_raw.trim().is_empty() {
            if !cli.args.is_empty() {
                bail!(
                    "Unexpected extra positional arguments for `-p` / `--plugin`: {:?}",
                    cli.args
                );
            }
            Some(host_raw.trim())
        } else if cli.args.len() == 1 {
            Some(cli.args[0].trim())
        } else if cli.args.is_empty() {
            None
        } else {
            bail!("`-p` / `--plugin` accepts at most 1 `<HOST>` argument");
        };

        match host_opt {
            Some(host) => {
                let report = install_plugin(host, cli.plugin_dir.as_deref())?;
                if cli.json {
                    write_stdout(&serde_json::to_string_pretty(&report)?)?;
                } else {
                    write_stdout(&format_plugin_install_compact(&report))?;
                }
            }
            None => {
                let cat = extensions_catalog_report(cli.plugin_dir.as_deref());
                if cli.json {
                    write_stdout(&serde_json::to_string_pretty(&cat)?)?;
                } else {
                    write_stdout(&format_extensions_catalog_compact(&cat))?;
                }
            }
        }
        return Ok(());
    }

    if let Some(mb) = cli.memory {
        if !cli.args.is_empty() {
            bail!(
                "Unexpected extra arguments for `-m` / `--memory`: {:?}",
                cli.args
            );
        }
        let status = update_memory_limit(mb)?;
        if cli.json {
            write_stdout(&serde_json::to_string_pretty(&status)?)?;
        } else {
            write_stdout(&format_status_compact(&status))?;
        }
        return Ok(());
    }

    if cli.monitor {
        if !cli.args.is_empty() {
            bail!("Unexpected extra arguments for `--monitor`: {:?}", cli.args);
        }
        let (txt, structured) = build_monitor_mcp_payload(None)?;
        if cli.json {
            write_stdout(&serde_json::to_string_pretty(&structured)?)?;
        } else {
            write_stdout(&txt)?;
        }
        return Ok(());
    }

    if cli.status {
        if !cli.args.is_empty() {
            bail!("Unexpected extra arguments for `--status`: {:?}", cli.args);
        }
        let status = query_daemon_status()?;
        if cli.json {
            write_stdout(&serde_json::to_string_pretty(&status)?)?;
        } else {
            write_stdout(&format_status_compact(&status))?;
        }
        return Ok(());
    }

    if cli.stop {
        if !cli.args.is_empty() {
            bail!("Unexpected extra arguments for `--stop`: {:?}", cli.args);
        }
        let was_running = stop_daemon()?;
        if cli.json {
            write_stdout(&serde_json::to_string_pretty(&json!({
                "stopped": was_running,
                "message": if was_running {
                    "Background cache daemon stopped and memory released."
                } else {
                    "Background cache daemon was not running."
                }
            }))?)?;
        } else if was_running {
            write_stdout("daemon: stopped ( memory released )")?;
        } else {
            write_stdout("daemon: already stopped")?;
        }
        return Ok(());
    }

    if let Some(action_raw) = &cli.change {
        ensure_language_pack_installed("py")?;
        let req = build_cli_change_request(action_raw, &cli)?;
        let report = if cli.no_daemon {
            let cfg = load_config();
            let local_cache = Mutex::new(MemoryCache::new(cfg.max_memory_mb));
            execute_change_local(&req, &local_cache)?
        } else {
            change_via_daemon(req)?
        };

        if cli.json {
            write_stdout(&serde_json::to_string_pretty(&report)?)?;
        } else {
            write_stdout(&format_change_compact(&report))?;
        }
        return Ok(());
    }

    if cli.yes {
        ensure_language_pack_installed("py")?;
        let opt_target = match cli.args.len() {
            0 => None,
            1 => Some(PathBuf::from(&cli.args[0])),
            n => bail!("`-y` / `--yes` accepts at most 1 `<PATH>` argument ( got {n} )"),
        };
        let report = if cli.no_daemon {
            let cfg = load_config();
            let local_cache = Mutex::new(MemoryCache::new(cfg.max_memory_mb));
            auto_house::tidy::confirm_pending_git_release(
                opt_target.as_deref(),
                Some(&local_cache),
            )?
        } else {
            let res = auto_house::tidy::confirm_pending_git_release(opt_target.as_deref(), None)?;
            flush_daemon_cache_if_running();
            res
        };

        if cli.json {
            write_stdout(&serde_json::to_string_pretty(&report)?)?;
        } else {
            write_stdout(&format_build_compact(&report))?;
        }
        return Ok(());
    }

    if cli.build {
        ensure_language_pack_installed("py")?;
        let target_path = match cli.args.len() {
            0 => PathBuf::from("."),
            1 => PathBuf::from(&cli.args[0]),
            n => bail!("`-b` / `--build` accepts at most 1 `<PATH>` argument ( got {n} )"),
        };
        let report = if cli.no_daemon {
            let cfg = load_config();
            let local_cache = Mutex::new(MemoryCache::new(cfg.max_memory_mb));
            execute_build_local(&target_path, cli.check_only, false, &local_cache)?
        } else {
            build_via_daemon(&target_path, cli.check_only, false)?
        };

        if cli.json {
            write_stdout(&serde_json::to_string_pretty(&report)?)?;
        } else {
            write_stdout(&format_build_compact(&report))?;
        }
        return Ok(());
    }

    if cli.elements {
        ensure_language_pack_installed("py")?;
        if cli.args.len() != 1 {
            bail!(
                "`-e` / `--elements` requires exactly 1 `<PATH>` argument ( got {} )",
                cli.args.len()
            );
        }
        let target_path = PathBuf::from(&cli.args[0]);
        let scan_result = if cli.no_daemon {
            let cfg = load_config();
            let local_cache = Mutex::new(MemoryCache::new(cfg.max_memory_mb));
            scan_project(&target_path, &local_cache)?
        } else {
            scan_via_daemon(&target_path)?
        };

        if cli.json {
            write_stdout(&serde_json::to_string_pretty(&scan_result)?)?;
        } else {
            write_stdout(&format_project_compact(&scan_result))?;
        }
        return Ok(());
    }

    if cli.refs {
        ensure_language_pack_installed("py")?;
        let (queries, target_path) = split_targets_and_path(&cli.args, "-r / --refs")?;
        let report = if cli.no_daemon {
            let cfg = load_config();
            let local_cache = Mutex::new(MemoryCache::new(cfg.max_memory_mb));
            execute_refs_local(&target_path, &queries, &local_cache)?
        } else {
            refs_via_daemon(&target_path, queries)?
        };

        if cli.json {
            write_stdout(&serde_json::to_string_pretty(&report)?)?;
        } else {
            write_stdout(&format_refs_compact(&report))?;
        }
        return Ok(());
    }

    if cli.see {
        ensure_language_pack_installed("py")?;
        let (queries, target_path) = split_targets_and_path(&cli.args, "-s / --see")?;
        if cli.tree {
            let report = if cli.no_daemon {
                let cfg = load_config();
                let local_cache = Mutex::new(MemoryCache::new(cfg.max_memory_mb));
                execute_see_and_tree_local(&target_path, &queries, cli.all, &local_cache)?
            } else {
                see_and_tree_via_daemon(&target_path, queries, cli.all)?
            };

            if cli.json {
                write_stdout(&serde_json::to_string_pretty(&report)?)?;
            } else {
                write_stdout(&format_see_and_tree_compact(&report))?;
            }
        } else {
            let report = if cli.no_daemon {
                let cfg = load_config();
                let local_cache = Mutex::new(MemoryCache::new(cfg.max_memory_mb));
                execute_see_local(&target_path, &queries, cli.all, &local_cache)?
            } else {
                see_via_daemon(&target_path, queries, cli.all)?
            };

            if cli.json {
                write_stdout(&serde_json::to_string_pretty(&report)?)?;
            } else {
                write_stdout(&format_see_compact(&report))?;
            }
        }
        return Ok(());
    }

    if cli.tree {
        ensure_language_pack_installed("py")?;
        if cli.args.len() != 1 {
            bail!(
                "`-t` / `--tree` ( without `-s` ) requires exactly 1 `<PATH>` argument ( got {} )",
                cli.args.len()
            );
        }
        let target_path = PathBuf::from(&cli.args[0]);
        let report = if cli.no_daemon {
            let cfg = load_config();
            let local_cache = Mutex::new(MemoryCache::new(cfg.max_memory_mb));
            execute_tree_local(&target_path, &local_cache)?
        } else {
            tree_via_daemon(&target_path)?
        };

        if cli.json {
            write_stdout(&serde_json::to_string_pretty(&report)?)?;
        } else {
            write_stdout(&format_tree_compact(&report))?;
        }
        return Ok(());
    }

    Ok(())
}

fn build_cli_change_request(action_raw: &str, cli: &Cli) -> Result<ChangeRequest> {
    let act = action_raw.trim().to_ascii_lowercase();

    // Support `-c json` reading a complete `ChangeRequest` JSON payload from stdin
    if act == "json" {
        let raw_in = read_stdin_if_piped(true, "-c json")?;
        let req: ChangeRequest = serde_json::from_str(&raw_in)
            .context("Failed to parse `ChangeRequest` JSON from stdin")?;
        return Ok(req);
    }

    let needs_code = matches!(act.as_str(), "add" | "edit");
    let accepts_code = matches!(act.as_str(), "init" | "pkg" | "script" | "add" | "edit");
    let stdin_code = if accepts_code && !io::stdin().is_terminal() {
        let mut s = String::new();
        io::stdin()
            .read_to_string(&mut s)
            .context("Failed to read code payload from stdin")?;
        Some(s)
    } else if needs_code {
        bail!(
            "`-c {act}` requires Python code piped via stdin Heredoc ( e.g. `ah -c {act} <TARGET> <PATH> << 'EOF' ... EOF`, or `< /dev/null` to delete lines in `edit` )"
        );
    } else {
        None
    };

    let (start_line, end_line) = match &cli.lines {
        Some(spec) => {
            let (s, e) = parse_line_range_spec(spec)?;
            (Some(s), Some(e))
        }
        None => (None, None),
    };

    // Positional disambiguation for `-c <action>`:
    // - `init <PROJECT_PATH>`
    // - `pkg <PKG_DIR>` or `pkg <PKG_REL> <PROJECT_PATH>`
    // - `script <SCRIPT.py>` or `script <SCRIPT_REL.py> <PROJECT_PATH>`
    // - `add <FILE.py>` or `add <TARGET> <PROJECT_PATH>`
    // - `edit <FILE.py>` (for `<module>`) or `edit <OBJECT_TARGET> <PROJECT_PATH>`
    let (target, project_path) = match cli.args.len() {
        0 => (None, ".".to_string()),
        1 => {
            if act == "init" {
                (None, cli.args[0].clone())
            } else {
                // Single arg: if `--file` was set, arg[0] is `<PROJECT_PATH>` or `<TARGET>`;
                // if arg[0] is a directory on disk, treat as `project_path`, else treat as `target` with `.` (or its parent if absolute/existing)!
                let a0 = &cli.args[0];
                let p0 = Path::new(a0);
                if cli.file.is_some() && p0.is_dir() {
                    (Some("<module>".to_string()), a0.clone())
                } else if matches!(act.as_str(), "pkg" | "script") || p0.is_file() {
                    (None, a0.clone())
                } else {
                    (Some(a0.clone()), ".".to_string())
                }
            }
        }
        2 => {
            let p0 = Path::new(&cli.args[0]);
            let p1 = Path::new(&cli.args[1]);
            if p0.is_dir() && !p1.is_dir() && act != "pkg" {
                (Some(cli.args[1].clone()), cli.args[0].clone())
            } else {
                (Some(cli.args[0].clone()), cli.args[1].clone())
            }
        }
        n => {
            bail!("`-c {act}` accepts at most 2 positional arguments `<TARGET> <PATH>` ( got {n} )")
        }
    };

    Ok(ChangeRequest {
        action: act,
        project_path,
        target,
        file_path: cli.file.clone(),
        name: cli.name.clone(),
        summary: cli.summary.clone(),
        author_name: cli.author_name.clone(),
        author_email: cli.author_email.clone(),
        after_line: cli.after,
        start_line,
        end_line,
        head: cli.head.clone(),
        tail: cli.tail.clone(),
        code: stdin_code,
        overwrite: cli.overwrite,
    })
}

fn read_stdin_if_piped(required: bool, label: &str) -> Result<String> {
    if io::stdin().is_terminal() {
        if required {
            bail!("`{label}` requires input piped via stdin ( e.g. `<< 'EOF' ... EOF` )");
        }
        return Ok(String::new());
    }
    let mut buf = String::new();
    io::stdin().read_to_string(&mut buf)?;
    Ok(buf)
}

fn parse_line_range_spec(spec: &str) -> Result<(usize, usize)> {
    let trimmed = spec.trim().trim_start_matches(['L', 'l', '@']);
    for sep in ["..", "-", ":"] {
        if let Some((a, b)) = trimmed.split_once(sep) {
            let s: usize = a
                .trim()
                .parse()
                .with_context(|| format!("Invalid start line in `--lines {spec}`"))?;
            let e: usize = b
                .trim()
                .trim_start_matches(['L', 'l'])
                .parse()
                .with_context(|| format!("Invalid end line in `--lines {spec}`"))?;
            return Ok((s, e));
        }
    }
    let single: usize = trimmed.parse().with_context(|| {
        format!("Invalid line number in `--lines {spec}` ( expected e.g. `10-25` or `10` )")
    })?;
    Ok((single, single))
}

/// Disambiguates `<TARGET> <PATH>` (e.g. `ah -r foo /path/to/proj` or `ah -st foo /path/to/proj`)
/// and `<PATH> <TARGET>` (e.g. `ah -r /path/to/proj foo`).
fn split_targets_and_path(args: &[String], flag_label: &str) -> Result<(Vec<String>, PathBuf)> {
    if args.len() < 2 {
        bail!(
            "`{flag_label}` requires `<TARGET>` and `<PATH>` ( e.g. `ah -r symbol_name /path/to/project` )"
        );
    }
    if args.len() == 2 {
        let p0 = Path::new(&args[0]);
        let p1 = Path::new(&args[1]);
        if p0.is_dir() && !p1.is_dir() {
            return Ok((vec![args[1].clone()], p0.to_path_buf()));
        }
        return Ok((vec![args[0].clone()], p1.to_path_buf()));
    }

    let last_idx = args.len() - 1;
    let first_is_dir = Path::new(&args[0]).is_dir();
    let last_is_existing = Path::new(&args[last_idx]).exists();
    if first_is_dir && !last_is_existing {
        Ok((args[1..].to_vec(), PathBuf::from(&args[0])))
    } else {
        Ok((args[..last_idx].to_vec(), PathBuf::from(&args[last_idx])))
    }
}

fn write_stdout(text: &str) -> Result<()> {
    let mut out = io::stdout().lock();
    match writeln!(out, "{text}") {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(err) => Err(err.into()),
    }
}
