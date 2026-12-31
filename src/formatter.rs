use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;

use crate::daemon::DaemonStatus;
use crate::model::{
    BuildReport, ChangeReport, ClassInfo, ExtensionsCatalogReport, FinalStepReport, FunctionInfo,
    ImportEntry, InstalledLanguagesReport, LanguageInstallReport, ModuleInfo, PackageInfo,
    PluginInstallReport, ProjectScanResult, PurgeReport, RefTargetReport, RefsReport,
    RoundEndReport, RoundsReport, SeeAndTreeReport, SeeReport, SeeTargetItem, TreeNodeInfo,
    TreeReport, UndoReport, UpgradeReport, VariableInfo,
};

/// Formats a `ProjectScanResult` into a token-efficient, Pythonic structural outline
/// designed specifically for LLM context windows (eliminating JSON keys, quotes, and nulls
/// while preserving 100% of extracted metadata).
pub fn format_project_compact(res: &ProjectScanResult) -> String {
    let mut out = String::with_capacity(4096);
    let s = &res.summary;

    let _ = writeln!(
        out,
        "# project: {} | pkgs: {} | mods: {} | cls: {} | fns: {} | methods: {} | vars: {} | cache: {}hit/{}miss ({}ms)",
        res.project_root,
        s.package_count,
        s.module_count,
        s.class_count,
        s.function_count,
        s.method_count,
        s.variable_count,
        s.cache_hits,
        s.cache_misses,
        s.scan_duration_ms
    );

    for (pkg_name, pkg) in &res.packages {
        out.push('\n');
        format_package(&mut out, pkg_name, pkg);
    }

    let cohesion_hints = crate::tidy::compute_cohesion_hints(res);
    if !cohesion_hints.is_empty() {
        out.push('\n');
        for hint in &cohesion_hints {
            let _ = writeln!(out, "# [hint:cohesion] {hint}");
        }
    }

    out.trim_end().to_string()
}

fn format_package(out: &mut String, pkg_name: &str, pkg: &PackageInfo) {
    let init_tag = if pkg.has_init_py { "pkg" } else { "dir" };
    let _ = writeln!(
        out,
        "[{init_tag} {pkg_name}] path={} mods={}",
        pkg.package_dir, pkg.module_count
    );

    if !pkg.imported_libraries.stdlib.is_empty() {
        let _ = writeln!(
            out,
            "  deps.std: {}",
            pkg.imported_libraries.stdlib.join(", ")
        );
    }
    if !pkg.imported_libraries.third_party.is_empty() {
        let _ = writeln!(
            out,
            "  deps.3rd: {}",
            pkg.imported_libraries.third_party.join(", ")
        );
    }
    if !pkg.imported_libraries.internal.is_empty() {
        let _ = writeln!(
            out,
            "  deps.int: {}",
            pkg.imported_libraries.internal.join(", ")
        );
    }

    for (mod_file, module) in &pkg.modules {
        format_module(out, mod_file, module);
    }
}

fn format_module(out: &mut String, mod_file: &str, module: &ModuleInfo) {
    let main_flag = if module.has_main_entry { " [main]" } else { "" };
    let doc_suffix = match &module.docstring {
        Some(doc) => format!("  # {doc}"),
        None => String::new(),
    };
    let _ = writeln!(
        out,
        "  [mod {mod_file}] ({}){main_flag}{doc_suffix}",
        module.module_name
    );

    if let Some(exports) = &module.exports_all
        && !exports.is_empty()
    {
        let _ = writeln!(out, "    __all__: {}", exports.join(", "));
    }

    write_import_group(out, "use.std", &module.imports.stdlib);
    write_import_group(out, "use.3rd", &module.imports.third_party);
    write_import_group(out, "use.int", &module.imports.internal);

    for var in &module.variables {
        write_variable(out, 4, "var ", var);
    }

    for func in &module.functions {
        write_function(out, 4, func);
    }

    for cls in &module.classes {
        write_class(out, 4, cls);
    }
}

fn write_import_group(out: &mut String, label: &str, entries: &[ImportEntry]) {
    if entries.is_empty() {
        return;
    }
    let items: Vec<String> = entries
        .iter()
        .map(|imp| {
            let mut s = imp.module.clone();
            if let Some(sym) = &imp.symbol {
                if !s.is_empty() {
                    s.push(':');
                }
                s.push_str(sym);
            }
            if let Some(alias) = &imp.alias {
                let _ = write!(s, " as {alias}");
            }
            let _ = write!(s, " @{}", imp.line);
            if imp.type_checking_only {
                s.push_str(" [TC]");
            }
            s
        })
        .collect();

    let _ = writeln!(out, "    {label}: {}", items.join(", "));
}

fn write_variable(out: &mut String, indent: usize, prefix: &str, var: &VariableInfo) {
    let pad = " ".repeat(indent);
    if var.type_annotation.as_deref() == Some("TypeAlias") {
        let _ = write!(out, "{pad}type {}", var.name);
        if let Some(val) = &var.value {
            let _ = write!(out, " = {val}");
        }
    } else {
        let _ = write!(out, "{pad}{prefix}{}", var.name);
        if let Some(ty) = &var.type_annotation {
            let _ = write!(out, ": {ty}");
        }
        if let Some(val) = &var.value {
            let _ = write!(out, " = {val}");
        }
    }
    let _ = write!(out, " @{}", var.line);
    if let Some(comment) = &var.comment {
        let _ = write!(out, "  # {comment}");
    }
    out.push('\n');
}

fn write_function(out: &mut String, indent: usize, func: &FunctionInfo) {
    let pad = " ".repeat(indent);
    for dec in &func.decorators {
        let _ = writeln!(out, "{pad}{dec}");
    }

    let kind = match (func.is_async, func.is_generator) {
        (true, true) => "async gen def",
        (true, false) => "async def",
        (false, true) => "gen def",
        (false, false) => "def",
    };

    let _ = write!(
        out,
        "{pad}{kind} {}{}({})",
        func.name,
        func.type_params.as_deref().unwrap_or(""),
        func.params.join(", ")
    );
    if let Some(ret) = &func.return_type {
        let _ = write!(out, " -> {ret}");
    }
    let _ = write!(out, " @{}-{}", func.lines[0], func.lines[1]);
    if !func.raises.is_empty() {
        let _ = write!(out, " !raises[{}]", func.raises.join(", "));
    }
    if let Some(doc) = &func.docstring {
        let _ = write!(out, "  # {doc}");
    }
    out.push('\n');
}

fn write_class(out: &mut String, indent: usize, cls: &ClassInfo) {
    let pad = " ".repeat(indent);
    for dec in &cls.decorators {
        let _ = writeln!(out, "{pad}{dec}");
    }

    let tp = cls.type_params.as_deref().unwrap_or("");
    let doc_suffix = match &cls.docstring {
        Some(doc) => format!("  # {doc}"),
        None => String::new(),
    };
    if cls.bases.is_empty() {
        let _ = writeln!(
            out,
            "{pad}class {}{tp} @{}-{}{doc_suffix}",
            cls.name, cls.lines[0], cls.lines[1]
        );
    } else {
        let _ = writeln!(
            out,
            "{pad}class {}{tp}({}) @{}-{}{doc_suffix}",
            cls.name,
            cls.bases.join(", "),
            cls.lines[0],
            cls.lines[1]
        );
    }

    for attr in &cls.class_attributes {
        write_variable(out, indent + 2, "attr ", attr);
    }

    for iattr in &cls.instance_attributes {
        write_variable(out, indent + 2, "self.", iattr);
    }

    for method in &cls.methods {
        write_function(out, indent + 2, method);
    }

    for nested in &cls.nested_classes {
        write_class(out, indent + 2, nested);
    }
}

/// Formats daemon status concisely when `--json` is not requested.
pub fn format_status_compact(st: &DaemonStatus) -> String {
    if st.running {
        format!(
            "daemon: running ( pid={} ) | memory: {:.3} / {} MB ( {} bytes ) | cached_files: {} | evictions: {} | idle: {}s / {}s ( auto-exit in {}s ) | endpoint: {}",
            st.pid.unwrap_or(0),
            st.used_mb,
            st.max_memory_mb,
            st.used_bytes,
            st.cached_files,
            st.total_evictions,
            st.idle_seconds,
            st.idle_timeout_seconds,
            st.remaining_seconds_before_exit,
            st.socket_path
        )
    } else {
        format!(
            "daemon: stopped | configured_memory: {} MB | idle_timeout: {}s | endpoint: {}",
            st.max_memory_mb, st.idle_timeout_seconds, st.socket_path
        )
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Feature 2 Compact AI Formatters (`-t`, `-s` / `-sa`, `-st` / `-sat`)
// ─────────────────────────────────────────────────────────────────────────────

pub fn format_see_compact(report: &SeeReport) -> String {
    let mut out = String::with_capacity(2048);
    write_see_targets(&mut out, &report.targets);
    out.trim_end().to_string()
}

pub fn format_tree_compact(report: &TreeReport) -> String {
    let mut out = String::with_capacity(4096);
    let s = &report.summary;
    let _ = writeln!(
        out,
        "# tree: {} | roots: {} | nodes: {} | edges: {} | isolated_omitted: {} | cache: {}hit/{}miss ({}ms)",
        report.project_root,
        s.root_count,
        s.active_node_count,
        s.edge_count,
        s.isolated_omitted_count,
        s.cache_hits,
        s.cache_misses,
        s.scan_duration_ms
    );

    render_forest_compact(&mut out, &report.roots, &report.nodes, &report.edges);
    out.trim_end().to_string()
}

pub fn format_see_and_tree_compact(report: &SeeAndTreeReport) -> String {
    let mut out = String::with_capacity(4096);
    write_see_targets(&mut out, &report.see);

    out.push('\n');
    let t = &report.tree;
    let _ = writeln!(
        out,
        "# tree (target: {}) | roots: {} | nodes: {} | edges: {} | cache: {}hit/{}miss ({}ms)",
        t.target_ids.join(", "),
        t.roots.len(),
        t.nodes.len(),
        t.edges.len(),
        t.cache_hits,
        t.cache_misses,
        t.scan_duration_ms
    );

    render_forest_compact(&mut out, &t.roots, &t.nodes, &t.edges);
    out.trim_end().to_string()
}

fn write_see_targets(out: &mut String, targets: &[SeeTargetItem]) {
    for (idx, item) in targets.iter().enumerate() {
        if idx > 0 {
            out.push_str("\n\n");
        }
        let mode = if item.folded { "folded" } else { "full" };
        let doc_suffix = match &item.summary {
            Some(s) => format!("  # {s}"),
            None => String::new(),
        };
        let _ = writeln!(
            out,
            "# [see] {} ({}) @{}-{} [{}] [{}]{doc_suffix}",
            item.id, item.file_path, item.lines[0], item.lines[1], item.kind, mode
        );
        if item.folded {
            let _ = writeln!(
                out,
                "# [hint:folded] Drill into any folded symbol or line span via `ah_see` ( e.g. `target: \"{}:<symbol>\"` or `\"{}:L<start>-L<end>\"`, comma-separated ) or `show_all: true` ( `-sa` ) — recommended over raw terminal dumps for `< 1ms` cached speed, lower token usage, and exact AST / `ah_change` anchor alignment.",
                item.file_path, item.file_path
            );
        }
        if item.rendered_source.is_empty() {
            let _ = writeln!(out, "# (empty)");
        } else {
            let _ = writeln!(out, "{}", item.rendered_source);
        }
    }
}

fn render_forest_compact(
    out: &mut String,
    roots: &[String],
    nodes: &BTreeMap<String, TreeNodeInfo>,
    edges: &[[String; 2]],
) {
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for [u, v] in edges {
        adj.entry(u.as_str()).or_default().push(v.as_str());
    }

    let mut globally_expanded: HashSet<&str> = HashSet::new();

    for root_id in roots {
        let Some(root_info) = nodes.get(root_id) else {
            continue;
        };
        out.push('\n');
        let tag = if root_info.kind == "script" {
            "script"
        } else if root_info.is_entry {
            "entry"
        } else {
            "root"
        };
        let star = if root_info.is_target { "★ " } else { "" };
        let loc = if root_info.kind == "script" {
            String::new()
        } else {
            format!(" @{}-{}", root_info.lines[0], root_info.lines[1])
        };
        let doc = match &root_info.summary {
            Some(s) => format!("  # {s}"),
            None => String::new(),
        };

        let children = adj.get(root_id.as_str()).map(Vec::as_slice).unwrap_or(&[]);
        if !children.is_empty() && globally_expanded.contains(root_id.as_str()) {
            let _ = writeln!(
                out,
                "[{tag}] {star}{}{loc} -> @ref{doc}",
                root_info.display_name
            );
            continue;
        }

        let _ = writeln!(out, "[{tag}] {star}{}{loc}{doc}", root_info.display_name);

        if !children.is_empty() {
            globally_expanded.insert(root_id.as_str());
            let mut active_stack: HashSet<&str> = HashSet::new();
            active_stack.insert(root_id.as_str());
            render_tree_children(
                out,
                children,
                "  ",
                nodes,
                &adj,
                &mut globally_expanded,
                &mut active_stack,
            );
        }
    }
}

fn render_tree_children<'a>(
    out: &mut String,
    children: &[&'a str],
    prefix: &str,
    nodes: &'a BTreeMap<String, TreeNodeInfo>,
    adj: &HashMap<&'a str, Vec<&'a str>>,
    globally_expanded: &mut HashSet<&'a str>,
    active_stack: &mut HashSet<&'a str>,
) {
    for (idx, &child_id) in children.iter().enumerate() {
        let is_last = idx + 1 == children.len();
        let branch = if is_last { "└─ " } else { "├─ " };
        let Some(info) = nodes.get(child_id) else {
            continue;
        };

        let star = if info.is_target { "★ " } else { "" };
        let loc = if info.kind == "script" {
            String::new()
        } else {
            format!(" @{}-{}", info.lines[0], info.lines[1])
        };
        let doc = match &info.summary {
            Some(s) => format!("  # {s}"),
            None => String::new(),
        };

        // 1. Cycle back-edge or direct self-recursion
        if active_stack.contains(child_id) {
            let _ = writeln!(
                out,
                "{prefix}{branch}{star}{}{loc} ↺{doc}",
                info.display_name
            );
            continue;
        }

        let sub_children = adj.get(child_id).map(Vec::as_slice).unwrap_or(&[]);

        // 2. Shared non-leaf node already expanded earlier -> emit `-> @ref`
        if !sub_children.is_empty() && globally_expanded.contains(child_id) {
            let _ = writeln!(
                out,
                "{prefix}{branch}{star}{}{loc} -> @ref{doc}",
                info.display_name
            );
            continue;
        }

        // 3. Leaf or first expansion
        let _ = writeln!(out, "{prefix}{branch}{star}{}{loc}{doc}", info.display_name);
        if !sub_children.is_empty() {
            globally_expanded.insert(child_id);
            active_stack.insert(child_id);
            let next_prefix = if is_last {
                format!("{prefix}   ")
            } else {
                format!("{prefix}│  ")
            };
            render_tree_children(
                out,
                sub_children,
                &next_prefix,
                nodes,
                adj,
                globally_expanded,
                active_stack,
            );
            active_stack.remove(child_id);
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Feature 3 Compact AI Formatter (`-r` / `--refs`)
// ─────────────────────────────────────────────────────────────────────────────

pub fn format_refs_compact(report: &RefsReport) -> String {
    let mut out = String::with_capacity(2048);
    let s = &report.summary;

    if report.targets.len() > 1 {
        let _ = writeln!(
            out,
            "# refs: {} | targets: {} | total_refs: {} | files: {} | cache: {}hit/{}miss ({}ms)\n",
            report.project_root,
            s.target_count,
            s.total_refs,
            s.file_count,
            s.cache_hits,
            s.cache_misses,
            s.scan_duration_ms
        );
    }

    let include_cache_on_target = report.targets.len() == 1;
    for (idx, target) in report.targets.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        write_single_ref_target(
            &mut out,
            target,
            if include_cache_on_target {
                Some(s)
            } else {
                None
            },
        );
    }

    out.trim_end().to_string()
}

fn write_single_ref_target(
    out: &mut String,
    target: &RefTargetReport,
    cache_summary: Option<&crate::model::RefsSummary>,
) {
    let loc = if target.kind == "module" {
        target.file_path.clone()
    } else if target.lines[0] == target.lines[1] {
        format!("{} @{}", target.file_path, target.lines[0])
    } else {
        format!(
            "{} @{}-{}",
            target.file_path, target.lines[0], target.lines[1]
        )
    };

    let cache_tail = match cache_summary {
        Some(s) => format!(
            " | cache: {}hit/{}miss ({}ms)",
            s.cache_hits, s.cache_misses, s.scan_duration_ms
        ),
        None => String::new(),
    };

    let doc_suffix = match &target.summary {
        Some(doc) => format!("  # {doc}"),
        None => String::new(),
    };

    let _ = writeln!(
        out,
        "# [refs] {} ({loc}) [{}] | refs: {} | files: {}{cache_tail}{doc_suffix}",
        target.id, target.kind, target.ref_count, target.file_count
    );

    if target.references.is_empty() {
        let _ = writeln!(out, "  (no references)");
        return;
    }

    let mut current_file: Option<&str> = None;
    for r in &target.references {
        if current_file != Some(r.file_path.as_str()) {
            current_file = Some(r.file_path.as_str());
            let _ = writeln!(out, "  [{}]", r.file_path);
        }
        let _ = writeln!(
            out,
            "    @{} [{}] in {}: {}",
            r.line, r.kind, r.scope, r.snippet
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Feature 4 Compact AI Formatters (`-c` / `--change`, `-b` / `--build`, `-p` / `--plugin`)
// ─────────────────────────────────────────────────────────────────────────────

pub fn format_change_compact(rep: &ChangeReport) -> String {
    let mut out = String::with_capacity(1024);
    let target_tail = match &rep.target {
        Some(t) => format!(" | target: {t}"),
        None => String::new(),
    };
    let _ = writeln!(
        out,
        "# [change:{}] {} ({}){target_tail} | +{} -{} | lines: {}",
        rep.action,
        rep.file_path,
        rep.project_root,
        rep.added_lines,
        rep.removed_lines,
        rep.total_lines
    );
    if let Some(repo_url) = &rep.github_repository_url {
        let _ = writeln!(out, "  github_repo: {repo_url}");
    }
    if rep.created_files.len() > 1 {
        let _ = writeln!(out, "  created: {}", rep.created_files.join(", "));
    }
    if let Some(hint) = &rep.hint {
        let _ = writeln!(out, "  hint: {hint}");
    }
    if !rep.unified_diff.is_empty() {
        let _ = writeln!(out, "{}", rep.unified_diff);
    }
    out.trim_end().to_string()
}

pub fn format_build_compact(rep: &BuildReport) -> String {
    let mut out = String::with_capacity(768);
    let fmt_cnt = rep.formatted_files.len();
    let mode_lbl = if rep.check_only {
        "check-only"
    } else if rep.git_release_state.as_deref() == Some("pushed") {
        "git-pushed"
    } else if rep.packaged {
        rep.builder.as_deref().unwrap_or("packaged")
    } else {
        "verified"
    };
    let ver_part = rep
        .version
        .as_deref()
        .map(|v| format!(" | ver: {v}"))
        .unwrap_or_default();
    let _ = writeln!(
        out,
        "# [build] {}{ver_part} | checked: {} | formatted: {fmt_cnt} | mode: {mode_lbl} ( {}ms )",
        rep.project_root, rep.checked_files, rep.duration_ms
    );
    if rep.ruff_status.is_some() || rep.basedpyright_status.is_some() {
        let _ = writeln!(
            out,
            "  gates: pep8+pep440+ah<=60=passed | ruff={} | basedpyright={}",
            rep.ruff_status.as_deref().unwrap_or("n/a"),
            rep.basedpyright_status.as_deref().unwrap_or("n/a")
        );
    }
    if !rep.formatted_files.is_empty() {
        let _ = writeln!(out, "  formatted: {}", rep.formatted_files.join(", "));
    }
    if !rep.git_healed.is_empty() {
        let _ = writeln!(out, "  git_healed: {}", rep.git_healed.join("; "));
    }
    if !rep.artifacts.is_empty() {
        let _ = writeln!(out, "  artifacts: {}", rep.artifacts.join(", "));
    }
    if let Some(state) = &rep.git_release_state {
        match state.as_str() {
            "awaiting_confirmation" => {
                let _ = writeln!(
                    out,
                    "  git_release: awaiting_confirmation | branch: {} | remote: {} | commit: \"{}\"",
                    rep.git_branch.as_deref().unwrap_or("HEAD"),
                    rep.git_remote_url.as_deref().unwrap_or("origin"),
                    rep.git_commit_message.as_deref().unwrap_or("Upgrade")
                );
                for ln in &rep.git_status_lines {
                    let _ = writeln!(out, "    {ln}");
                }
                let _ = writeln!(
                    out,
                    "  confirm: run `ah -y` ( CLI ) or `ah_build` with `\"confirm_push\": true` ( MCP ) after reviewing `git status`"
                );
            }
            "pushed" => {
                let _ = writeln!(
                    out,
                    "  git_release: pushed | commit: {} \"{}\" -> {} ( {} )",
                    rep.git_commit_hash.as_deref().unwrap_or("HEAD"),
                    rep.git_commit_message.as_deref().unwrap_or("Upgrade"),
                    rep.git_branch.as_deref().unwrap_or("main"),
                    rep.git_remote_url.as_deref().unwrap_or("origin")
                );
            }
            "clean" => {
                let _ = writeln!(
                    out,
                    "  git_release: clean ( nothing to commit on branch {} )",
                    rep.git_branch.as_deref().unwrap_or("HEAD")
                );
            }
            other => {
                let _ = writeln!(out, "  git_release: {other}");
            }
        }
    }
    if !rep.cohesion_hints.is_empty() {
        let _ = writeln!(
            out,
            "  advisories ( non-mandatory heuristic — detector may misidentify; AI decides autonomously ):"
        );
        for hint in &rep.cohesion_hints {
            let _ = writeln!(out, "  [hint:cohesion] {hint}");
        }
    }
    if let Some(note) = &rep.note {
        let _ = writeln!(out, "  note: {note}");
    }
    out.trim_end().to_string()
}

pub fn format_plugin_install_compact(rep: &PluginInstallReport) -> String {
    let mut out = String::with_capacity(512);
    let langs = if rep.synced_languages.is_empty() {
        "none".to_string()
    } else {
        rep.synced_languages.join(", ")
    };
    let _ = writeln!(
        out,
        "# [plugin] {} -> {} ( installed {} files | languages: {} )",
        rep.target_host,
        rep.plugin_dir,
        rep.written_files.len(),
        langs
    );
    let _ = writeln!(out, "  ah_bin: {}", rep.ah_executable);
    for f in &rep.written_files {
        let _ = writeln!(out, "  + {f}");
    }
    let _ = writeln!(
        out,
        "  manage: [{}](customization://{})",
        rep.plugin_name, rep.plugin_name
    );
    out.trim_end().to_string()
}

// ─────────────────────────────────────────────────────────────────────────────
// Feature 5 Compact AI Formatters (`-n` / `--end`, `-u` / `--undo`)
// ─────────────────────────────────────────────────────────────────────────────

pub fn format_round_end_compact(rep: &RoundEndReport) -> String {
    let mut out = String::with_capacity(512);
    match &rep.round {
        Some(r) => {
            let note_tail = r
                .note
                .as_deref()
                .map(|n| format!(" | note: {n}"))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "# [round:end] {} | files: {} | +{} / -{} | history: {}/30{}",
                r.id,
                r.files_changed,
                r.added_lines,
                r.removed_lines,
                rep.total_recorded_rounds,
                note_tail
            );
        }
        None => {
            let _ = writeln!(
                out,
                "# [round:end] no uncommitted file changes to seal ( recorded rounds: {}/30 )",
                rep.total_recorded_rounds
            );
        }
    }
    if !rep.formatted_files.is_empty()
        || rep.ruff_status.is_some()
        || rep.basedpyright_status.is_some()
    {
        let _ = writeln!(
            out,
            "  gates: formatted={} | ruff={} | basedpyright={}",
            rep.formatted_files.len(),
            rep.ruff_status.as_deref().unwrap_or("n/a"),
            rep.basedpyright_status.as_deref().unwrap_or("n/a")
        );
    }
    if !rep.git_healed.is_empty() {
        let _ = writeln!(out, "  git_healed: {}", rep.git_healed.join("; "));
    }
    if !rep.cohesion_hints.is_empty() || !rep.version_hints.is_empty() {
        let _ = writeln!(
            out,
            "  advisories ( non-mandatory heuristic — detector may misidentify; AI decides autonomously ):"
        );
        for hint in &rep.cohesion_hints {
            let _ = writeln!(out, "  [hint:cohesion] {hint}");
        }
        for vhint in &rep.version_hints {
            let _ = writeln!(out, "  [hint:version] {vhint}");
        }
    }
    out.trim_end().to_string()
}

pub fn format_rounds_compact(rep: &RoundsReport) -> String {
    let mut out = String::with_capacity(1024);
    let _ = writeln!(
        out,
        "# [rounds] recorded: {}/{} | pending_staged_files: {}",
        rep.rounds.len(),
        rep.max_rounds,
        rep.pending_staged_files
    );
    if rep.rounds.is_empty() {
        let _ = writeln!(out, "  ( no recorded modification rounds )");
        return out.trim_end().to_string();
    }

    for r in &rep.rounds {
        let files_preview: Vec<&str> = r
            .files
            .iter()
            .map(|f| f.display_path.as_str())
            .take(6)
            .collect();
        let more = if r.files.len() > 6 {
            format!(" +{} more", r.files.len() - 6)
        } else {
            String::new()
        };
        let conv_part = r
            .conv_title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .map(|t| format!("conv=\"{t}\" | "))
            .unwrap_or_default();
        let note_part = r
            .note
            .as_deref()
            .map(|n| format!(" | \"{n}\""))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "  [{}] {}files={} ( +{} / -{} ) | {}{}{}",
            r.id,
            conv_part,
            r.files_changed,
            r.added_lines,
            r.removed_lines,
            files_preview.join(", "),
            more,
            note_part
        );
    }
    out.trim_end().to_string()
}

pub fn format_undo_compact(rep: &UndoReport) -> String {
    let mut out = String::with_capacity(512);
    let _ = writeln!(
        out,
        "# [undo] undone: {} | restored: {} | deleted_created: {} | remaining_rounds: {}/30",
        rep.undone_rounds.join(", "),
        rep.restored_files.len(),
        rep.deleted_files.len(),
        rep.remaining_rounds
    );
    if !rep.restored_files.is_empty() {
        let _ = writeln!(out, "  restored: {}", rep.restored_files.join(", "));
    }
    if !rep.deleted_files.is_empty() {
        let _ = writeln!(out, "  deleted: {}", rep.deleted_files.join(", "));
    }
    out.trim_end().to_string()
}

pub fn format_installed_compact(rep: &InstalledLanguagesReport) -> String {
    let mut out = String::with_capacity(512);
    let codes = if rep.installed_codes.is_empty() {
        "none".to_string()
    } else {
        rep.installed_codes.join(", ")
    };
    let _ = writeln!(
        out,
        "# [installed] {} v{} | packs: {} ( {} )",
        rep.platform,
        rep.version,
        rep.languages.len(),
        codes
    );
    if rep.languages.is_empty() {
        let _ = writeln!(
            out,
            "  ( no language packs installed — run `ah -l py` or open MON Console -> MANAGE )"
        );
        return out.trim_end().to_string();
    }
    for lang in &rep.languages {
        let runtime_tail = match (&lang.runtime_package, &lang.annotation_import) {
            (Some(pkg), Some(imp)) => format!(" | runtime: {pkg} ( `{imp}` )"),
            (Some(pkg), None) => format!(" | runtime: {pkg}"),
            _ => String::new(),
        };
        let _ = writeln!(
            out,
            "  [{}] {} | status: {} | ext: {} | markers: {}{runtime_tail}",
            lang.code,
            lang.name,
            lang.status,
            lang.extensions.join(", "),
            lang.root_markers.join(", ")
        );
    }
    out.trim_end().to_string()
}

pub fn format_extensions_catalog_compact(rep: &ExtensionsCatalogReport) -> String {
    let mut out = String::with_capacity(1024);
    let repo_lbl = rep
        .github_repo
        .as_deref()
        .unwrap_or("unconfigured ( embedded bundle )");
    let _ = writeln!(
        out,
        "# [extensions] {} v{} | home: {} | github: {}",
        rep.platform, rep.version, rep.home_dir, repo_lbl
    );
    let _ = writeln!(out, "  [languages]");
    for l in &rep.languages {
        let st = if l.installed {
            "installed"
        } else {
            "available"
        };
        let py_tail = if l.detected_interpreters.is_empty() {
            String::new()
        } else {
            format!(" | python: {}", l.detected_interpreters.join(", "))
        };
        let chk_tail = if l.code == "py" {
            format!(
                " | checkers: ruff={}, basedpyright={}",
                if l.ruff_bin.is_some() {
                    "ready"
                } else {
                    "pending"
                },
                if l.basedpyright_bin.is_some() {
                    "ready"
                } else {
                    "pending"
                }
            )
        } else {
            String::new()
        };
        let _ = writeln!(
            out,
            "    [{}] {} | status: {} | ext: {} | cmd: `ah -l {}` / `ah --purge {}`{}{}",
            l.code,
            l.name,
            st,
            l.extensions.join(", "),
            l.code,
            l.code,
            py_tail,
            chk_tail
        );
    }
    let _ = writeln!(out, "  [plugins]");
    for p in &rep.plugins {
        let st = if p.installed {
            format!(
                "installed ( v{} | languages: {} )",
                p.installed_version.as_deref().unwrap_or(&p.version),
                if p.synced_languages.is_empty() {
                    "none".to_string()
                } else {
                    p.synced_languages.join(", ")
                }
            )
        } else {
            "available".to_string()
        };
        let _ = writeln!(
            out,
            "    [{}] {} | status: {} | dir: {} | cmd: `ah -p {}` / `ah --purge {}`",
            p.host, p.name, st, p.plugin_dir, p.host, p.host
        );
    }
    out.trim_end().to_string()
}

pub fn format_language_install_compact(rep: &LanguageInstallReport) -> String {
    let mut out = String::with_capacity(512);
    let _ = writeln!(
        out,
        "# [language:install] [{}] {} v{} -> {} | source: {}",
        rep.code, rep.name, rep.version, rep.pack_dir, rep.source
    );
    if let Some(whl) = &rep.wheel_path {
        let _ = writeln!(out, "  wheel: {whl}");
    }
    if !rep.injected_interpreters.is_empty() {
        let _ = writeln!(
            out,
            "  injected_python: {}",
            rep.injected_interpreters.join(", ")
        );
    } else if !rep.detected_interpreters.is_empty() {
        let _ = writeln!(
            out,
            "  detected_python: {}",
            rep.detected_interpreters.join(", ")
        );
    }
    if !rep.provisioned_checkers.is_empty() {
        let _ = writeln!(
            out,
            "  provisioned_checkers: {}",
            rep.provisioned_checkers.join(", ")
        );
    }
    if rep.ruff_bin.is_some() || rep.basedpyright_bin.is_some() {
        let _ = writeln!(
            out,
            "  checkers: ruff={} | basedpyright={}",
            rep.ruff_bin.as_deref().unwrap_or("missing"),
            rep.basedpyright_bin.as_deref().unwrap_or("missing")
        );
    }
    if !rep.synced_plugins.is_empty() {
        let _ = writeln!(out, "  synced_plugins: {}", rep.synced_plugins.join(", "));
    }
    if let Some(note) = &rep.note {
        let _ = writeln!(out, "  note: {note}");
    }
    out.trim_end().to_string()
}

pub fn format_purge_compact(rep: &PurgeReport) -> String {
    let mut out = String::with_capacity(512);
    let target_lbl = rep.target.as_deref().unwrap_or("all");
    let _ = writeln!(
        out,
        "# [purge:{}] target: {} | removed_paths: {}",
        rep.scope,
        target_lbl,
        rep.removed_paths.len()
    );
    if rep.daemon_stopped {
        let _ = writeln!(out, "  daemon: stopped");
    }
    if !rep.uninjected_interpreters.is_empty() {
        let _ = writeln!(
            out,
            "  uninstalled_python_pkg: {}",
            rep.uninjected_interpreters.join(", ")
        );
    }
    for p in &rep.removed_paths {
        let _ = writeln!(out, "  - {p}");
    }
    for rc in &rep.cleaned_shell_configs {
        let _ = writeln!(out, "  cleaned_path: {rc}");
    }
    if !rep.synced_plugins.is_empty() {
        let _ = writeln!(out, "  synced_plugins: {}", rep.synced_plugins.join(", "));
    }
    if let Some(act) = &rep.binary_action {
        let _ = writeln!(out, "  binary: {act}");
    }
    out.trim_end().to_string()
}

pub fn format_final_step_compact(rep: &FinalStepReport) -> String {
    let mut out = String::with_capacity(rep.content.len() + 512);
    let range_lbl = if rep.file_total_lines == 0 {
        "empty".to_string()
    } else {
        format!(
            "L{}-L{} of {}",
            rep.start_line, rep.end_line, rep.file_total_lines
        )
    };
    let _ = writeln!(
        out,
        "# [final] pass #{} | file {}/{}: {} | part {}/{} ( {range_lbl} ) | is_last_file: {} | steps: {}/{} ( remaining: {} files, {} steps ) | cache: {}hit/{}miss ( {}ms )",
        rep.cycle_number,
        rep.file_index,
        rep.total_files,
        rep.file_path,
        rep.part_index,
        rep.total_parts,
        rep.is_last_file,
        rep.completed_steps,
        rep.total_steps,
        rep.remaining_files,
        rep.remaining_steps,
        rep.cache_hits,
        rep.cache_misses,
        rep.scan_duration_ms
    );
    let _ = writeln!(out, "# [warning:high-token] {}", rep.high_token_warning);
    if let Some(reason) = &rep.restarted_reason {
        let _ = writeln!(out, "# [restarted] {reason}");
    }
    if rep.is_last_file {
        if rep.gate_status == "awaiting_clean_room_signoff" {
            let _ = writeln!(
                out,
                "# [gate:awaiting-clean-room] Final file reached on targeted post-fix review pass ( `is_last_file: true` ) — `-n` ( Round End ) and `-b` ( Build ) remain LOCKED until 1 final fixed-template Clean-Room `-f` pass completes from File 1 through `is_last_file: true` with zero subsequent edits."
            );
        } else {
            let _ = writeln!(
                out,
                "# [gate:unlocked] Final file reached ( `is_last_file: true` ) — `-n` ( Round End ) and `-b` ( Build ) are now UNLOCKED ( any subsequent edit via `ah -c`, native `edit_file` / `write_file`, or shell/Bash `run_command` invalidates this pass via SHA-256 fallback capture — proactively initiate a fresh `-f` loop if any file is modified )."
            );
        }
    } else {
        let _ = writeln!(
            out,
            "# [gate:locked] `-n` ( Round End ) and `-b` ( Build ) are LOCKED until `is_last_file: true` is reached."
        );
    }
    if rep.content.is_empty() {
        let _ = writeln!(out, "# ( empty )");
    } else {
        let _ = writeln!(out, "{}", rep.content);
    }
    out.trim_end().to_string()
}

pub fn format_global_step_compact(rep: &crate::model::GlobalStepReport) -> String {
    let mut out = String::with_capacity(rep.content.len() + 512);
    let range_lbl = if rep.file_total_lines == 0 {
        "empty".to_string()
    } else {
        format!(
            "L{}-L{} of {}",
            rep.start_line, rep.end_line, rep.file_total_lines
        )
    };
    let _ = writeln!(
        out,
        "# [global] sweep #{} | file {}/{}: {} | part {}/{} ( {range_lbl} ) | is_last_file: {} | steps: {}/{} ( remaining: {} files, {} steps ) | cache: {}hit/{}miss ( {}ms )",
        rep.cycle_number,
        rep.file_index,
        rep.total_files,
        rep.file_path,
        rep.part_index,
        rep.total_parts,
        rep.is_last_file,
        rep.completed_steps,
        rep.total_steps,
        rep.remaining_files,
        rep.remaining_steps,
        rep.cache_hits,
        rep.cache_misses,
        rep.scan_duration_ms
    );
    if let Some(g) = &rep.goal {
        let _ = writeln!(out, "# [goal] {g}");
    }
    let _ = writeln!(out, "# [warning:high-token] {}", rep.high_token_warning);
    if let Some(reason) = &rep.restarted_reason {
        let _ = writeln!(out, "# [restarted] {reason}");
    }
    if rep.is_last_file {
        let _ = writeln!(
            out,
            "# [sweep:completed] Final file reached ( `is_last_file: true` ) — synthesize findings strictly for `[goal]` above ( note: `ah_global` never locks or unlocks `-n` or `-b` )."
        );
    } else {
        let _ = writeln!(
            out,
            "# [sweep:in-progress] Continue calling `ah_global` until `is_last_file: true`, focusing strictly on `[goal]` above and ignoring all unrelated concerns ( does NOT lock or unlock `-n` or `-b` )."
        );
    }
    if rep.content.is_empty() {
        let _ = writeln!(out, "# ( empty )");
    } else {
        let _ = writeln!(out, "{}", rep.content);
    }
    out.trim_end().to_string()
}

pub fn format_upgrade_compact(rep: &UpgradeReport) -> String {
    let mut out = String::with_capacity(512);
    let _ = writeln!(
        out,
        "# [upgrade] auto-house v{} | channel: {} | status: {}",
        rep.current_version, rep.channel, rep.status
    );
    let _ = writeln!(out, "  executable: {}", rep.executable);
    if let Some(repo) = &rep.github_repo {
        let _ = writeln!(out, "  github_repo: {repo}");
    }
    if let Some(lat) = &rep.latest_version {
        let _ = writeln!(out, "  latest_version: {lat}");
    }
    if !rep.synced_languages.is_empty() {
        let _ = writeln!(out, "  synced_languages: {}", rep.synced_languages.join(", "));
    }
    if !rep.synced_plugins.is_empty() {
        let _ = writeln!(out, "  synced_plugins: {}", rep.synced_plugins.join(", "));
    }
    let _ = writeln!(out, "  note: {}", rep.message);
    out.trim_end().to_string()
}
