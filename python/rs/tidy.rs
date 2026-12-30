use std::collections::{BTreeMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use ignore::WalkBuilder;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use tree_sitter::{Node, Parser};

use crate::cache::MemoryCache;
use crate::lang::clean_win_verbatim_path;
use crate::model::{BuildReport, ClassInfo, FunctionInfo, ParsedFileData, ProjectScanResult};
use crate::parser::{parse_python_source, parse_tree_for_analysis};
use crate::scanner::{IGNORED_DIRS, scan_project};

/// Losslessly normalizes Python inter-object blank-line spacing and trailing whitespace using `tree-sitter-python`:
/// - Never alters characters or blank lines inside multiline string literals (`"""..."""`, `'''...'''`).
/// - Enforces PEP 8 **2 blank lines** around top-level `def` / `class` / `@decorated` definitions and `if __name__ == "__main__":`,
///   keeping contiguous preceding `#` comment blocks attached to their definition.
/// - Enforces PEP 8 **1 blank line** between class methods / nested classes (and between class attributes and the first method).
/// - Enforces **1 blank line** between import sections and subsequent module code/variables.
/// - Collapses excessive consecutive blank lines (`> 2` at module top-level -> `2`, `> 1` inside classes/functions -> `1`).
/// - Strips horizontal trailing whitespace on non-multiline-string lines and ensures a single trailing `\n`.
pub fn format_python_spacing(source: &str) -> Result<String> {
    if source.trim().is_empty() {
        return Ok(String::new());
    }

    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_python::LANGUAGE.into())
        .context("Failed to load tree-sitter-python grammar")?;
    let tree = parser
        .parse(source, None)
        .context("tree-sitter failed to parse Python source")?;

    let root = tree.root_node();
    // Never attempt structural line rewriting if the file currently has syntax errors.
    if root.has_error() {
        bail!("Cannot auto-format Python source containing syntax errors");
    }

    // Split physical lines (normalizing `\r\n` -> `\n` outside raw bytes? Split on `\n` and strip `\r` only outside multiline strings).
    let raw_lines: Vec<&str> = source.split('\n').collect();
    // Drop trailing empty element produced by final `\n` so `lines` represents actual physical rows.
    let total_rows = if raw_lines.len() > 1 && raw_lines.last() == Some(&"") {
        raw_lines.len() - 1
    } else {
        raw_lines.len()
    };

    // 1. Mark rows protected by multiline string literals:
    // - `eol_in_multiline_str`: row `r` ends inside an unclosed multiline string (`start_row <= r < end_row`).
    // - `whole_row_in_multiline_str`: row `r` is strictly inside a multiline string (`start_row < r < end_row`).
    let mut eol_in_multiline_str = vec![false; total_rows];
    let mut whole_row_in_multiline_str = vec![false; total_rows];
    mark_multiline_string_rows(
        root,
        &mut eol_in_multiline_str,
        &mut whole_row_in_multiline_str,
    );

    let mut cleaned_lines: Vec<String> = Vec::with_capacity(total_rows);
    for r in 0..total_rows {
        let line = raw_lines[r];
        if eol_in_multiline_str[r] {
            cleaned_lines.push(line.to_string());
        } else {
            let trimmed_right = line.trim_end_matches([' ', '\t', '\r']);
            cleaned_lines.push(trimmed_right.to_string());
        }
    }

    // 2. Compute exact desired blank-line overrides `(blank_gap_start_row, blank_gap_end_row_exclusive) -> desired_blanks`
    // at AST statement boundaries in `module` (top-level) and every `class_definition.body`.
    let mut gap_overrides: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    collect_container_gap_overrides(
        root,
        true,
        &cleaned_lines,
        &whole_row_in_multiline_str,
        &mut gap_overrides,
    );
    collect_all_class_body_gap_overrides(
        root,
        &cleaned_lines,
        &whole_row_in_multiline_str,
        &mut gap_overrides,
    );

    // Also build a mask of rows inside class/function bodies so generic excessive blank-line collapsing
    // caps at `1` inside defs/classes and `2` at module top-level!
    let mut inside_nested_body = vec![false; total_rows];
    mark_nested_body_rows(root, &mut inside_nested_body);

    // 3. Reconstruct formatted output applying `gap_overrides` and collapsing any un-overridden excessive blank runs.
    let mut out_lines: Vec<&str> = Vec::with_capacity(total_rows + 16);
    let mut r = 0usize;

    // Skip any leading blank lines at very top of file
    while r < total_rows && is_collapsible_blank(r, &cleaned_lines, &whole_row_in_multiline_str) {
        r += 1;
    }

    while r < total_rows {
        if is_collapsible_blank(r, &cleaned_lines, &whole_row_in_multiline_str) {
            let gap_start = r;
            while r < total_rows
                && is_collapsible_blank(r, &cleaned_lines, &whole_row_in_multiline_str)
            {
                r += 1;
            }
            let gap_end = r;

            // Trailing blank lines at EOF -> drop completely
            if gap_end >= total_rows {
                break;
            }

            let desired = if let Some(&ov) = gap_overrides.get(&(gap_start, gap_end)) {
                ov
            } else {
                let raw_count = gap_end - gap_start;
                let max_allowed = if inside_nested_body[gap_start] { 1 } else { 2 };
                raw_count.min(max_allowed)
            };

            out_lines.extend(std::iter::repeat_n("", desired));
        } else {
            // Check if `(r, r)` has a zero-blank override (e.g. `def a(): ...\ndef b(): ...` with 0 blank lines between them!)
            if let Some(&ov) = gap_overrides.get(&(r, r)) {
                out_lines.extend(std::iter::repeat_n("", ov));
            }
            out_lines.push(&cleaned_lines[r]);
            r += 1;
        }
    }

    if out_lines.is_empty() {
        return Ok(String::new());
    }

    let mut final_str = out_lines.join("\n");
    final_str.push('\n');
    Ok(final_str)
}

fn is_collapsible_blank(
    row: usize,
    cleaned_lines: &[String],
    whole_row_in_multiline_str: &[bool],
) -> bool {
    !whole_row_in_multiline_str[row] && cleaned_lines[row].is_empty()
}

fn mark_multiline_string_rows(
    root: Node,
    eol_in_multiline: &mut [bool],
    whole_in_multiline: &mut [bool],
) {
    let mut stack = vec![root];
    let max_rows = eol_in_multiline.len();
    while let Some(node) = stack.pop() {
        if node.kind() == "string" {
            let s = node.start_position().row;
            let e = node.end_position().row;
            if e > s {
                for item in eol_in_multiline.iter_mut().take(e.min(max_rows)).skip(s) {
                    *item = true;
                }
                for item in whole_in_multiline
                    .iter_mut()
                    .take(e.min(max_rows))
                    .skip(s + 1)
                {
                    *item = true;
                }
            }
        }
        let mut c = node.walk();
        for child in node.named_children(&mut c) {
            stack.push(child);
        }
    }
}

fn mark_nested_body_rows(root: Node, mask: &mut [bool]) {
    let mut stack = vec![root];
    let max_rows = mask.len();
    while let Some(node) = stack.pop() {
        if matches!(node.kind(), "function_definition" | "class_definition")
            && let Some(body) = node.child_by_field_name("body")
        {
            let s = body.start_position().row;
            let e = body.end_position().row;
            for item in mask.iter_mut().take((e + 1).min(max_rows)).skip(s) {
                *item = true;
            }
        }
        let mut c = node.walk();
        for child in node.named_children(&mut c) {
            stack.push(child);
        }
    }
}

fn collect_all_class_body_gap_overrides(
    root: Node,
    cleaned_lines: &[String],
    whole_in_multiline: &[bool],
    overrides: &mut BTreeMap<(usize, usize), usize>,
) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "class_definition"
            && let Some(body) = node.child_by_field_name("body")
        {
            collect_container_gap_overrides(
                body,
                false,
                cleaned_lines,
                whole_in_multiline,
                overrides,
            );
        }
        let mut c = node.walk();
        for child in node.named_children(&mut c) {
            stack.push(child);
        }
    }
}

fn collect_container_gap_overrides(
    container: Node,
    is_module_top: bool,
    cleaned_lines: &[String],
    whole_in_multiline: &[bool],
    overrides: &mut BTreeMap<(usize, usize), usize>,
) {
    let mut cursor = container.walk();
    let stmts: Vec<Node> = container
        .named_children(&mut cursor)
        .filter(|n| n.kind() != "comment")
        .collect();

    if stmts.len() < 2 {
        return;
    }

    let total_rows = cleaned_lines.len();
    for pair in stmts.windows(2) {
        let prev = pair[0];
        let next = pair[1];
        let prev_end = prev.end_position().row;
        let next_start = next.start_position().row;

        // Same physical line (`a = 1; b = 2`) or out of bounds -> skip
        if next_start <= prev_end || next_start >= total_rows {
            continue;
        }

        // Walk upward from `next_start` over contiguous attached `#` comment lines at the same indentation
        let next_indent = leading_spaces(&cleaned_lines[next_start]);
        let mut effective_next = next_start;
        while effective_next > prev_end + 1 {
            let cand_row = effective_next - 1;
            let trimmed = cleaned_lines[cand_row].trim_start();
            if trimmed.starts_with('#') && leading_spaces(&cleaned_lines[cand_row]) == next_indent {
                effective_next = cand_row;
            } else {
                break;
            }
        }

        // Walk upward from `effective_next` across pure collapsible blank lines to find `gap_start`
        let mut gap_start = effective_next;
        while gap_start > prev_end + 1
            && is_collapsible_blank(gap_start - 1, cleaned_lines, whole_in_multiline)
        {
            gap_start -= 1;
        }
        let gap_end = effective_next;
        let current_blanks = gap_end - gap_start;

        let desired = if is_module_top {
            let prev_major = is_top_level_major_def(prev, cleaned_lines);
            let next_major = is_top_level_major_def(next, cleaned_lines);
            if prev_major || next_major {
                2
            } else {
                let prev_imp = is_import_stmt(prev);
                let next_imp = is_import_stmt(next);
                if prev_imp != next_imp {
                    1
                } else {
                    current_blanks.min(1)
                }
            }
        } else {
            // Inside `class_definition` body
            let prev_member_def = is_class_member_def(prev);
            let next_member_def = is_class_member_def(next);
            if prev_member_def || next_member_def {
                1
            } else {
                current_blanks.min(1)
            }
        };

        overrides.insert((gap_start, gap_end), desired);
    }
}

fn leading_spaces(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

fn is_import_stmt(node: Node) -> bool {
    matches!(
        node.kind(),
        "import_statement" | "import_from_statement" | "future_import_statement"
    )
}

fn is_class_member_def(node: Node) -> bool {
    matches!(
        node.kind(),
        "function_definition" | "class_definition" | "decorated_definition"
    )
}

fn is_top_level_major_def(node: Node, cleaned_lines: &[String]) -> bool {
    if matches!(
        node.kind(),
        "function_definition" | "class_definition" | "decorated_definition"
    ) {
        return true;
    }
    if node.kind() == "if_statement" {
        let r = node.start_position().row;
        if let Some(l) = cleaned_lines.get(r)
            && l.contains("__name__")
            && l.contains("__main__")
        {
            return true;
        }
    }
    false
}

/// Validates that `source` has:
/// 1. 0 `tree-sitter-python` syntax/indentation errors (`ERROR` / `MISSING`);
/// 2. PEP 8 space-only indentation (no tab indentation outside multiline strings unless suppressed via `# noqa` / `# ah: ignore`);
/// 3. Strict `<= 60`-char single-line `@ah("...")` compliance;
/// 4. PEP 8 symbol naming (`CapWords` classes `N801`, `snake_case` functions/methods `N802`, honoring `# noqa` / `# ah: ignore` inline overrides).
pub fn validate_python_strict(source: &str, rel_path: &str) -> Result<()> {
    let (tree, normalized) = parse_tree_for_analysis(source)?;
    let root = tree.root_node();
    if root.has_error() {
        let active = normalized.as_deref().unwrap_or(source);
        if let Some((line, col, snippet)) = find_first_syntax_error(root, active) {
            bail!(
                "Python syntax/indentation error in {rel_path} at L{line}:{col} near `{snippet}`"
            );
        }
        bail!("Python syntax error in {rel_path}");
    }

    validate_pep8_indentation(root, source, rel_path)?;

    let parsed = parse_python_source(source)
        .with_context(|| format!("AutoHouse @ah validation failed in {rel_path}"))?;

    validate_pep8_naming(&parsed, source, rel_path)?;
    Ok(())
}

fn has_inline_ignore_comment(line: &str) -> bool {
    let Some((_, comment)) = line.split_once('#') else {
        return false;
    };
    let low = comment.to_ascii_lowercase();
    low.contains("noqa")
        || low.contains("ah: ignore")
        || low.contains("ah:ignore")
        || low.contains("pyright: ignore")
        || low.contains("type: ignore")
}

fn file_has_top_level_ignore(lines: &[&str]) -> bool {
    lines.iter().take(5).any(|l| {
        let t = l.trim();
        t.starts_with('#') && has_inline_ignore_comment(t)
    })
}

fn span_has_ignore_comment(lines: &[&str], start_line_1based: usize, header_window: usize) -> bool {
    if lines.is_empty() || start_line_1based == 0 {
        return false;
    }
    let idx0 = start_line_1based - 1;
    let end_idx = (idx0 + header_window).min(lines.len());
    let pre_idx = idx0.saturating_sub(1);
    if pre_idx < idx0
        && let Some(prev) = lines.get(pre_idx)
        && prev.trim_start().starts_with('#')
        && has_inline_ignore_comment(prev)
    {
        return true;
    }
    lines[idx0..end_idx]
        .iter()
        .any(|l| has_inline_ignore_comment(l))
}

fn validate_pep8_indentation(root: Node, source: &str, rel_path: &str) -> Result<()> {
    let raw_lines: Vec<&str> = source.split('\n').collect();
    if raw_lines.is_empty() || file_has_top_level_ignore(&raw_lines) {
        return Ok(());
    }
    let mut eol_in_str = vec![false; raw_lines.len()];
    let mut whole_in_str = vec![false; raw_lines.len()];
    mark_multiline_string_rows(root, &mut eol_in_str, &mut whole_in_str);

    for (idx, line) in raw_lines.iter().enumerate() {
        if whole_in_str[idx] || line.trim().is_empty() {
            continue;
        }
        let indent_len = line.len() - line.trim_start_matches([' ', '\t']).len();
        let indent = &line[..indent_len];
        if indent.contains('\t') && !has_inline_ignore_comment(line) {
            bail!(
                "PEP 8 indentation violation in {rel_path} at L{}: tab indentation is forbidden; use 4 spaces per indentation level ( or suppress with `# noqa` )",
                idx + 1
            );
        }
    }
    Ok(())
}

fn validate_pep8_naming(parsed: &ParsedFileData, source: &str, rel_path: &str) -> Result<()> {
    let lines: Vec<&str> = source.lines().collect();
    if file_has_top_level_ignore(&lines) {
        return Ok(());
    }

    for f in &parsed.functions {
        check_function_pep8_name(f, &lines, rel_path)?;
    }
    for cls in &parsed.classes {
        check_class_pep8_recursive(cls, &lines, rel_path)?;
    }
    Ok(())
}

fn check_class_pep8_recursive(cls: &ClassInfo, lines: &[&str], rel_path: &str) -> Result<()> {
    let header_span = cls.decorators.len() + 2;
    if !span_has_ignore_comment(lines, cls.lines[0], header_span)
        && !is_valid_pep8_class_name(&cls.name)
    {
        bail!(
            "PEP 8 naming violation ( N801 ) in {rel_path} at L{}: class `{}` must use CapWords / PascalCase without underscores ( or suppress with `# noqa: N801` )",
            cls.lines[0],
            cls.name
        );
    }
    for m in &cls.methods {
        check_function_pep8_name(m, lines, rel_path)?;
    }
    for nested in &cls.nested_classes {
        check_class_pep8_recursive(nested, lines, rel_path)?;
    }
    Ok(())
}

fn check_function_pep8_name(f: &FunctionInfo, lines: &[&str], rel_path: &str) -> Result<()> {
    let header_span = f.decorators.len() + 2;
    if !span_has_ignore_comment(lines, f.lines[0], header_span)
        && !is_valid_pep8_function_name(&f.name)
    {
        bail!(
            "PEP 8 naming violation ( N802 ) in {rel_path} at L{}: function/method `{}` must use lowercase `snake_case` ( or suppress with `# noqa: N802` )",
            f.lines[0],
            f.name
        );
    }
    Ok(())
}

fn is_valid_pep8_class_name(name: &str) -> bool {
    let core = name.trim_start_matches('_');
    if core.is_empty() {
        return true;
    }
    let Some(first) = core.chars().next() else {
        return true;
    };
    !first.is_ascii_lowercase() && !core.contains('_')
}

fn is_valid_pep8_function_name(name: &str) -> bool {
    if (name.starts_with("__") && name.ends_with("__"))
        || matches!(
            name,
            "setUp"
                | "tearDown"
                | "setUpClass"
                | "tearDownClass"
                | "setUpModule"
                | "tearDownModule"
                | "asyncSetUp"
                | "asyncTearDown"
                | "do_GET"
                | "do_POST"
                | "do_PUT"
                | "do_DELETE"
                | "do_HEAD"
                | "do_OPTIONS"
                | "do_PATCH"
        )
        || name.starts_with("visit_")
    {
        return true;
    }
    !name.chars().any(|c| c.is_ascii_uppercase())
}

// ─────────────────────────────────────────────────────────────────────────────
// AST Structural Cohesion Hints (`[hint:cohesion]`)
// ─────────────────────────────────────────────────────────────────────────────

/// Computes non-blocking AST structural cohesion advisories to guide the AI toward:
/// 1. Keeping same-prefix functions/methods physically adjacent;
/// 2. Encapsulating `>= 4` loose same-domain top-level functions into a cohesive class or unified function;
/// 3. Keeping functions/methods concise (`<= 80` lines) without redundant boilerplate.
pub fn compute_cohesion_hints(scan: &ProjectScanResult) -> Vec<String> {
    const MAX_HINTS: usize = 12;
    let mut hints = Vec::new();
    let mut seen = HashSet::new();
    let mut push_hint = |msg: String, out: &mut Vec<String>| {
        if out.len() < MAX_HINTS && seen.insert(msg.clone()) {
            out.push(msg);
        }
    };

    // Pass 1: Global top-level symbol token frequency & cross-script domain token map
    let mut global_tok_freq: BTreeMap<String, usize> = BTreeMap::new();
    let mut token_files: BTreeMap<String, BTreeMap<String, Vec<String>>> = BTreeMap::new();
    let mut top_symbols: Vec<(String, String, usize, Vec<String>)> = Vec::new();

    for pkg in scan.packages.values() {
        for module in pkg.modules.values() {
            let mod_path = &module.file_path;
            if is_test_module_path(mod_path) {
                continue;
            }

            let mut mod_ordered: Vec<(String, usize, Vec<String>)> = Vec::new();

            for v in &module.variables {
                if v.name.starts_with('_') {
                    continue;
                }
                let toks = split_identifier_tokens(&v.name);
                if !toks.is_empty() {
                    mod_ordered.push((v.name.clone(), v.line, toks));
                }
            }
            for c in &module.classes {
                if c.name.starts_with('_') || c.name.starts_with("Test") {
                    continue;
                }
                let toks = split_identifier_tokens(&c.name);
                if !toks.is_empty() {
                    mod_ordered.push((c.name.clone(), c.lines[0], toks));
                }
            }
            for f in &module.functions {
                if f.name.starts_with('_') || f.name.starts_with("test_") {
                    continue;
                }
                let toks = split_identifier_tokens(&f.name);
                if !toks.is_empty() {
                    mod_ordered.push((f.name.clone(), f.lines[0], toks));
                }
            }

            mod_ordered.sort_by_key(|(_, ln, _)| *ln);
            for (sym_name, ln, toks) in &mod_ordered {
                let mut uniq = HashSet::new();
                for t in toks {
                    if uniq.insert(t.as_str()) {
                        *global_tok_freq.entry(t.clone()).or_insert(0) += 1;
                        if !is_generic_cross_file_token(t) && !mod_path.ends_with("__init__.py") {
                            token_files
                                .entry(t.clone())
                                .or_default()
                                .entry(mod_path.clone())
                                .or_default()
                                .push(sym_name.clone());
                        }
                    }
                }
                top_symbols.push((mod_path.clone(), sym_name.clone(), *ln, toks.clone()));
            }
        }
    }

    // Pass 2: Intra-module prefix/token adjacency, domain proliferation, oversized functions, and class methods
    for pkg in scan.packages.values() {
        for module in pkg.modules.values() {
            if hints.len() >= MAX_HINTS {
                break;
            }
            let mod_path = &module.file_path;

            let mut fn_hints_buf = Vec::new();
            check_scope_prefix_cohesion(&module.functions, mod_path, None, &mut fn_hints_buf);
            for h in fn_hints_buf {
                push_hint(h, &mut hints);
            }

            check_mixed_symbol_token_adjacency(module, mod_path, &mut |h| push_hint(h, &mut hints));

            for f in &module.functions {
                let span = f.lines[1].saturating_sub(f.lines[0]) + 1;
                if span > 80 {
                    push_hint(
                        format!(
                            "{mod_path}: `{}` spans {span} lines ( @{}-{} ); keep logic concise and group cohesive sub-steps cleanly",
                            f.name, f.lines[0], f.lines[1]
                        ),
                        &mut hints,
                    );
                }
            }

            for cls in &module.classes {
                let mut cls_buf = Vec::new();
                check_scope_prefix_cohesion(&cls.methods, mod_path, Some(&cls.name), &mut cls_buf);
                for h in cls_buf {
                    push_hint(h, &mut hints);
                }
                check_method_prefix_order(&cls.methods, mod_path, &cls.name, &mut |h| {
                    push_hint(h, &mut hints)
                });
                for m in &cls.methods {
                    let span = m.lines[1].saturating_sub(m.lines[0]) + 1;
                    if span > 80 {
                        push_hint(
                            format!(
                                "{mod_path}: `{}.{}` spans {span} lines ( @{}-{} ); keep logic concise and streamline redundant branches",
                                cls.name, m.name, m.lines[0], m.lines[1]
                            ),
                            &mut hints,
                        );
                    }
                }
            }
        }
    }

    // Pass 3: Higher-frequency shared token front-loading
    for (mod_path, sym_name, ln, toks) in &top_symbols {
        if hints.len() >= MAX_HINTS {
            break;
        }
        if toks.len() < 2 {
            continue;
        }
        let first_tok = &toks[0];
        let first_cnt = global_tok_freq.get(first_tok).copied().unwrap_or(0);
        if let Some((best_tok, best_cnt)) = toks[1..]
            .iter()
            .filter(|t| !is_generic_cross_file_token(t))
            .map(|t| (t, global_tok_freq.get(t).copied().unwrap_or(0)))
            .max_by_key(|(_, c)| *c)
            && best_cnt >= 2
            && best_cnt > first_cnt
        {
            push_hint(
                format!(
                    "{mod_path}: `{sym_name}` ( @{ln} ) places higher-frequency shared token `{best_tok}` ( {best_cnt}x ) after `{first_tok}` ( {first_cnt}x ); consider front-loading `{best_tok}_*` if same domain"
                ),
                &mut hints,
            );
        }
    }

    // Pass 4: Cross-script naming overlap
    for (tok, per_file) in &token_files {
        if hints.len() >= MAX_HINTS {
            break;
        }
        if per_file.len() >= 2 && per_file.len() <= 4 {
            let summary: Vec<String> = per_file
                .iter()
                .take(3)
                .map(|(fp, syms)| {
                    let preview: Vec<&str> = syms.iter().map(String::as_str).take(2).collect();
                    format!("{fp} ( `{}` )", preview.join("`, `"))
                })
                .collect();
            push_hint(
                format!(
                    "cross-script naming overlap on token `{tok}` across {}; verify whether related symbols belong in the same module",
                    summary.join(" and ")
                ),
                &mut hints,
            );
        }
    }

    // Pass 5: Function / method internal logic overlap
    let root_path = Path::new(&scan.project_root);
    if root_path.is_dir() && hints.len() < MAX_HINTS {
        for lh in compute_internal_logic_overlap_hints(root_path, scan) {
            push_hint(lh, &mut hints);
        }
    }

    hints.truncate(MAX_HINTS);
    hints
}

fn is_test_module_path(mod_path: &str) -> bool {
    let norm = mod_path.replace('\\', "/");
    norm.starts_with("tests/")
        || norm.contains("/tests/")
        || norm
            .rsplit('/')
            .next()
            .is_some_and(|f| f.starts_with("test_") || f.ends_with("_test.py"))
}

fn split_identifier_tokens(ident: &str) -> Vec<String> {
    let trimmed = ident.trim_matches('_');
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut expanded = String::with_capacity(trimmed.len() + 8);
    let chars: Vec<char> = trimmed.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        if ch == '_' {
            expanded.push('_');
            continue;
        }
        if i > 0 && ch.is_ascii_uppercase() {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase());
            if prev.is_ascii_lowercase()
                || prev.is_ascii_digit()
                || (prev.is_ascii_uppercase() && next_lower)
            {
                expanded.push('_');
            }
        }
        expanded.push(ch.to_ascii_lowercase());
    }

    expanded
        .split('_')
        .filter(|t| t.len() >= 2 && !is_stopword_token(t))
        .map(String::from)
        .collect()
}

fn is_stopword_token(t: &str) -> bool {
    matches!(
        t,
        "get"
            | "set"
            | "is"
            | "has"
            | "can"
            | "should"
            | "to"
            | "from"
            | "as"
            | "on"
            | "in"
            | "of"
            | "by"
            | "for"
            | "with"
            | "and"
            | "or"
            | "do"
            | "run"
            | "init"
            | "main"
            | "test"
            | "tests"
            | "cls"
            | "self"
    )
}

fn is_generic_cross_file_token(t: &str) -> bool {
    is_stopword_token(t)
        || matches!(
            t,
            "build"
                | "make"
                | "parse"
                | "format"
                | "load"
                | "save"
                | "read"
                | "write"
                | "check"
                | "create"
                | "update"
                | "delete"
                | "remove"
                | "add"
                | "list"
                | "find"
                | "resolve"
                | "error"
                | "err"
                | "ok"
                | "val"
                | "value"
                | "item"
                | "items"
                | "entry"
                | "entries"
                | "data"
                | "info"
                | "report"
                | "result"
                | "config"
                | "cfg"
                | "state"
                | "status"
                | "path"
                | "file"
                | "files"
                | "dir"
                | "line"
                | "lines"
                | "name"
                | "id"
                | "key"
                | "kind"
                | "mode"
                | "raw"
                | "out"
                | "msg"
                | "note"
                | "str"
                | "int"
                | "bool"
                | "default"
                | "max"
                | "min"
                | "count"
                | "total"
                | "all"
                | "new"
                | "old"
        )
}

fn check_mixed_symbol_token_adjacency(
    module: &crate::model::ModuleInfo,
    mod_path: &str,
    emit: &mut dyn FnMut(String),
) {
    if is_test_module_path(mod_path) {
        return;
    }
    let mut items: Vec<(String, usize, Vec<String>)> = Vec::new();
    for v in &module.variables {
        if !v.name.starts_with('_') {
            let toks = split_identifier_tokens(&v.name);
            if !toks.is_empty() {
                items.push((v.name.clone(), v.line, toks));
            }
        }
    }
    for c in &module.classes {
        if !c.name.starts_with('_') {
            let toks = split_identifier_tokens(&c.name);
            if !toks.is_empty() {
                items.push((c.name.clone(), c.lines[0], toks));
            }
        }
    }
    for f in &module.functions {
        if !f.name.starts_with('_') {
            let toks = split_identifier_tokens(&f.name);
            if !toks.is_empty() {
                items.push((f.name.clone(), f.lines[0], toks));
            }
        }
    }
    if items.len() < 3 {
        return;
    }
    items.sort_by_key(|(_, ln, _)| *ln);

    let mut reported_tok = HashSet::new();
    for i in 0..items.len() {
        for tok in &items[i].2 {
            if is_generic_cross_file_token(tok) || reported_tok.contains(tok) {
                continue;
            }
            // Look for a later item sharing `tok` after at least one intervening item NOT containing `tok`
            let mut saw_unrelated = false;
            for next_item in &items[(i + 1)..] {
                if next_item.2.contains(tok) {
                    if saw_unrelated {
                        reported_tok.insert(tok.clone());
                        emit(format!(
                            "{mod_path}: symbols `{}` ( @{} ) and `{}` ( @{} ) share naming token `{tok}` without sitting adjacent; consider grouping related definitions together",
                            items[i].0, items[i].1, next_item.0, next_item.1
                        ));
                        break;
                    }
                } else {
                    saw_unrelated = true;
                }
            }
        }
    }
}

fn check_method_prefix_order(
    methods: &[FunctionInfo],
    mod_path: &str,
    cls_name: &str,
    emit: &mut dyn FnMut(String),
) {
    if is_test_module_path(mod_path) || methods.len() < 2 {
        return;
    }
    let mut freq: BTreeMap<String, usize> = BTreeMap::new();
    let mut tokenized: Vec<(&FunctionInfo, Vec<String>)> = Vec::new();
    for m in methods {
        if m.name.starts_with('_') || m.name.starts_with("test_") {
            continue;
        }
        let toks = split_identifier_tokens(&m.name);
        for t in &toks {
            *freq.entry(t.clone()).or_insert(0) += 1;
        }
        if toks.len() >= 2 {
            tokenized.push((m, toks));
        }
    }
    for (m, toks) in tokenized {
        let first = &toks[0];
        let first_c = freq.get(first).copied().unwrap_or(0);
        if let Some((best, best_c)) = toks[1..]
            .iter()
            .filter(|t| !is_generic_cross_file_token(t))
            .map(|t| (t, freq.get(t).copied().unwrap_or(0)))
            .max_by_key(|(_, c)| *c)
            && best_c >= 2
            && best_c > first_c
        {
            emit(format!(
                "{mod_path} ( class {cls_name} ): method `{}` ( @{} ) places higher-frequency shared token `{best}` ( {best_c}x ) after `{first}` ( {first_c}x ); consider front-loading `{best}_*`",
                m.name, m.lines[0]
            ));
        }
    }
}

fn compute_internal_logic_overlap_hints(
    project_root: &Path,
    scan: &ProjectScanResult,
) -> Vec<String> {
    const MAX_FUNCS: usize = 100;
    struct FnDigest {
        label: String,
        file_path: String,
        line: usize,
        stmts: HashSet<String>,
    }

    struct ModuleCandidate<'a> {
        file_path: &'a str,
        fn_spans: Vec<(String, [usize; 2])>,
    }

    let mut candidates: Vec<ModuleCandidate<'_>> = Vec::new();
    let mut queued_fns = 0usize;
    for pkg in scan.packages.values() {
        for module in pkg.modules.values() {
            if queued_fns >= MAX_FUNCS || is_test_module_path(&module.file_path) {
                continue;
            }
            let mut fn_spans = Vec::new();
            for f in &module.functions {
                if queued_fns >= MAX_FUNCS || f.name.starts_with('_') || f.name.starts_with("test_")
                {
                    continue;
                }
                if f.lines[1].saturating_sub(f.lines[0]) >= 3 {
                    fn_spans.push((f.name.clone(), f.lines));
                    queued_fns += 1;
                }
            }
            for cls in &module.classes {
                for m in &cls.methods {
                    if queued_fns >= MAX_FUNCS
                        || m.name.starts_with('_')
                        || m.name.starts_with("test_")
                    {
                        continue;
                    }
                    if m.lines[1].saturating_sub(m.lines[0]) >= 3 {
                        fn_spans.push((format!("{}.{}", cls.name, m.name), m.lines));
                        queued_fns += 1;
                    }
                }
            }
            if !fn_spans.is_empty() {
                candidates.push(ModuleCandidate {
                    file_path: &module.file_path,
                    fn_spans,
                });
            }
        }
    }

    if queued_fns < 2 {
        return Vec::new();
    }

    let digests: Vec<FnDigest> = candidates
        .into_par_iter()
        .flat_map_iter(|cand| {
            let abs_file = project_root.join(cand.file_path);
            let src = fs::read_to_string(&abs_file).unwrap_or_default();
            let src_lines: Vec<&str> = src.lines().collect();
            let fp = cand.file_path.to_string();
            cand.fn_spans
                .into_iter()
                .filter_map(|(label, lines)| {
                    let stmts = extract_normalized_fn_body_stmts(&src_lines, lines[0], lines[1]);
                    (stmts.len() >= 4).then(|| FnDigest {
                        label,
                        file_path: fp.clone(),
                        line: lines[0],
                        stmts,
                    })
                })
                .collect::<Vec<_>>()
        })
        .collect();

    let mut out = Vec::new();
    for i in 0..digests.len() {
        for j in (i + 1)..digests.len() {
            let a = &digests[i];
            let b = &digests[j];
            let inter = a.stmts.intersection(&b.stmts).count();
            if inter < 3 {
                continue;
            }
            let dice = (2.0 * inter as f64) / ((a.stmts.len() + b.stmts.len()) as f64);
            if dice >= 0.55 {
                let pct = (dice * 100.0).round() as usize;
                out.push(format!(
                    "internal logic overlap ( ~{pct}% ) between `{}` ( {} @{} ) and `{}` ( {} @{} ); evaluate whether consolidating or merging them is appropriate",
                    a.label, a.file_path, a.line, b.label, b.file_path, b.line
                ));
                if out.len() >= 4 {
                    return out;
                }
            }
        }
    }
    out
}

fn extract_normalized_fn_body_stmts(
    src_lines: &[&str],
    start_1based: usize,
    end_1based: usize,
) -> HashSet<String> {
    let start_idx = start_1based.saturating_sub(1);
    let end_idx = end_1based.min(src_lines.len());
    if start_idx >= end_idx {
        return HashSet::new();
    }

    let mut stmts = HashSet::new();
    let mut in_signature = false;
    let mut paren_depth: i32 = 0;
    let mut triple_delim: Option<&'static str> = None;

    for &raw in &src_lines[start_idx..end_idx] {
        let t = raw.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with('@') {
            continue;
        }
        if let Some(delim) = triple_delim {
            if t.contains(delim) {
                triple_delim = None;
            }
            continue;
        }
        if !in_signature && (t.starts_with("def ") || t.starts_with("async def ")) {
            in_signature = true;
            for ch in t.chars() {
                if ch == '(' {
                    paren_depth += 1;
                } else if ch == ')' {
                    paren_depth -= 1;
                }
            }
            if paren_depth <= 0 && t.ends_with(':') {
                in_signature = false;
            }
            continue;
        }
        if in_signature {
            for ch in t.chars() {
                if ch == '(' {
                    paren_depth += 1;
                } else if ch == ')' {
                    paren_depth -= 1;
                }
            }
            if paren_depth <= 0 && t.ends_with(':') {
                in_signature = false;
            }
            continue;
        }
        if t.starts_with("\"\"\"") || t.starts_with("'''") {
            let delim = if t.starts_with("\"\"\"") {
                "\"\"\""
            } else {
                "'''"
            };
            if t.len() < 6 || !t[3..].contains(delim) {
                triple_delim = Some(delim);
            }
            continue;
        }
        if t == "pass" || t == "return" || t == "return None" {
            continue;
        }
        let norm = normalize_stmt_for_similarity(t);
        if norm.len() >= 6 {
            stmts.insert(norm);
        }
    }
    stmts
}

fn normalize_stmt_for_similarity(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    let mut prev_space = false;

    while let Some(ch) = chars.next() {
        if ch == '#' {
            break;
        }
        if ch == '"' || ch == '\'' {
            out.push_str("\"$S\"");
            prev_space = false;
            while let Some(c2) = chars.next() {
                if c2 == '\\' {
                    let _ = chars.next();
                } else if c2 == ch {
                    break;
                }
            }
        } else if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim_end().to_string()
}

fn check_scope_prefix_cohesion(
    funcs: &[FunctionInfo],
    mod_path: &str,
    class_scope: Option<&str>,
    hints: &mut Vec<String>,
) {
    if funcs.len() < 3 {
        return;
    }
    let mut ordered: Vec<&FunctionInfo> = funcs.iter().collect();
    ordered.sort_by_key(|f| f.lines[0]);

    let mut last_prefix: Option<String> = None;
    let mut closed_prefixes: BTreeMap<String, usize> = BTreeMap::new();
    let mut active_start_line: BTreeMap<String, usize> = BTreeMap::new();
    let mut prefix_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut reported_split: HashSet<String> = HashSet::new();

    for f in ordered {
        let cur_pref = extract_domain_prefix(&f.name);
        if cur_pref != last_prefix
            && let Some(prev_p) = last_prefix.take()
            && let Some(&start_ln) = active_start_line.get(&prev_p)
        {
            closed_prefixes.entry(prev_p).or_insert(start_ln);
        }

        if let Some(p) = cur_pref {
            *prefix_counts.entry(p.clone()).or_insert(0) += 1;
            active_start_line.entry(p.clone()).or_insert(f.lines[0]);
            if let Some(&earlier_ln) = closed_prefixes.get(&p)
                && reported_split.insert(p.clone())
            {
                let scope_lbl = class_scope
                    .map(|c| format!("{mod_path} ( class {c} )"))
                    .unwrap_or_else(|| mod_path.to_string());
                hints.push(format!(
                    "{scope_lbl}: prefix cluster `{p}_*` is split across non-adjacent definitions ( @{earlier_ln} and @{} ); place `{p}_*` adjacent or merge cohesive logic",
                    f.lines[0]
                ));
            }
            last_prefix = Some(p);
        }
    }

    if class_scope.is_none() {
        for (pref, cnt) in prefix_counts {
            if cnt >= 4 {
                hints.push(format!(
                    "{mod_path}: {cnt} top-level `{pref}_*` functions share one domain prefix; consider encapsulating cohesive state/logic into a dedicated class or unified function"
                ));
            }
        }
    }
}

fn extract_domain_prefix(name: &str) -> Option<String> {
    if name.starts_with('_') {
        return None;
    }
    let (prefix, rest) = name.split_once('_')?;
    if prefix.len() < 2 || rest.is_empty() {
        return None;
    }
    if matches!(
        prefix,
        "test"
            | "tests"
            | "get"
            | "set"
            | "is"
            | "has"
            | "can"
            | "should"
            | "to"
            | "from"
            | "as"
            | "on"
            | "do"
            | "run"
            | "build"
            | "make"
            | "parse"
            | "format"
            | "load"
            | "save"
            | "read"
            | "write"
    ) {
        return None;
    }
    Some(prefix.to_string())
}

fn find_first_syntax_error(root: Node, source: &str) -> Option<(usize, usize, String)> {
    let mut stack = vec![root];
    let mut best: Option<(usize, usize, String)> = None;

    while let Some(node) = stack.pop() {
        if node.kind() == "ERROR" || node.is_missing() {
            let line = node.start_position().row + 1;
            let col = node.start_position().column + 1;
            let raw = source
                .lines()
                .nth(line.saturating_sub(1))
                .unwrap_or("")
                .trim();
            let preview: String = raw.chars().take(60).collect();
            match &best {
                Some((bl, bc, _)) if (*bl, *bc) <= (line, col) => {}
                _ => best = Some((line, col, preview)),
            }
            continue;
        }
        if node.has_error() {
            let mut c = node.walk();
            for child in node.children(&mut c) {
                stack.push(child);
            }
        }
    }
    best
}

#[derive(Debug, Clone)]
pub struct QualityGateSummary {
    pub project_root: PathBuf,
    pub root_display: String,
    pub checked_files: usize,
    pub formatted_files: Vec<String>,
    pub ruff_status: String,
    pub basedpyright_status: String,
    pub git_healed: Vec<String>,
    pub cohesion_hints: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingGitRelease {
    pub project_root: String,
    pub version: String,
    pub commit_message: String,
    pub remote_name: String,
    pub remote_url: String,
    pub branch: String,
    pub staged_files: Vec<String>,
    #[serde(default)]
    pub committed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_hash: Option<String>,
    pub created_unix_ms: u64,
}

fn pending_release_file_path() -> PathBuf {
    crate::history::persistent_data_dir().join("pending_release.json")
}

/// Runs the full project quality gate (used at every Round End `-n` / `@ah_round` AND inside `-b` / `ah_build`):
/// 1. Losslessly formats PEP 8 blank-line spacing across `.py` files (staging mutations into the open round);
/// 2. Enforces 0 syntax errors, PEP 8 indentation & naming (`N801`/`N802`), PEP 440/621 `pyproject.toml`, and `<= 60`-char `@ah`;
/// 3. Runs Zed failsafe external linters/typecheckers (`ruff` & `basedpyright`) when installed, honoring inline `# noqa` / `# pyright: ignore`;
/// 4. Computes AST structural cohesion advisories (`[hint:cohesion]`).
pub fn run_project_quality_gate(
    target_path: &Path,
    cache: Option<&Mutex<MemoryCache>>,
) -> Result<QualityGateSummary> {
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
        (parent, vec![(canonical.clone(), rel)])
    } else {
        let files = discover_py_files_for_tidy(&canonical);
        (canonical.clone(), files)
    };

    let git_healed = ensure_shared_git_health(&project_root);

    let mut formatted_files = Vec::new();
    let mut formatted_abs_paths = Vec::new();

    for (abs_p, rel_p) in &py_files {
        let rel_str = rel_p.to_string_lossy().replace('\\', "/");
        let bytes =
            fs::read(abs_p).with_context(|| format!("Failed to read {}", abs_p.display()))?;
        let raw_src = String::from_utf8(bytes)
            .with_context(|| format!("File is not valid UTF-8: {rel_str}"))?;

        validate_python_strict(&raw_src, &rel_str)?;
        let formatted = format_python_spacing(&raw_src)?;
        if formatted != raw_src {
            validate_python_strict(&formatted, &rel_str)?;
            fs::write(abs_p, formatted.as_bytes())
                .with_context(|| format!("Failed to write formatted {rel_str}"))?;
            let _ = crate::history::stage_file_mutation(
                &project_root,
                abs_p,
                &rel_str,
                Some(raw_src.as_bytes()),
                Some(formatted.as_bytes()),
            );
            formatted_files.push(rel_str);
            formatted_abs_paths.push(abs_p.clone());
        }
    }

    if !formatted_abs_paths.is_empty()
        && let Some(c) = cache
        && let Ok(mut guard) = c.lock()
    {
        for p in &formatted_abs_paths {
            guard.invalidate_file(p);
        }
    }

    if canonical.is_dir() {
        validate_pyproject_pep621_and_pep440(&project_root)?;
    }

    let ruff_status = run_ruff_failsafe(&project_root, &canonical)?;
    let basedpyright_status = run_basedpyright_failsafe(&project_root, &canonical)?;

    let cohesion_hints = if let Some(c) = cache {
        scan_project(&canonical, c)
            .map(|res| compute_cohesion_hints(&res))
            .unwrap_or_default()
    } else {
        let tmp_cache = Mutex::new(MemoryCache::new(128));
        scan_project(&canonical, &tmp_cache)
            .map(|res| compute_cohesion_hints(&res))
            .unwrap_or_default()
    };

    formatted_files.sort();
    let checked_files = py_files.len();
    let root_display = clean_win_verbatim_path(&project_root);

    Ok(QualityGateSummary {
        project_root,
        root_display,
        checked_files,
        formatted_files,
        ruff_status,
        basedpyright_status,
        git_healed,
        cohesion_hints,
    })
}

/// Executes `-b` / `--build` (and MCP `ah_build`):
/// - When `confirm_push == true`, commits `"Upgrade to <version>"` and pushes the pending release staged by the prior `-b` call.
/// - Otherwise runs the full PEP / `@ah` / `ruff` / `basedpyright` gate, checks project version (and version bump vs `HEAD` for GitHub repos),
///   packages `.whl` / `.tar.gz`, and for GitHub-bound projects runs `git add -A` and returns `git status` awaiting confirmation (`ah -y`).
pub fn execute_build_project(
    target_path: &Path,
    check_only: bool,
    confirm_push: bool,
    cache: &Mutex<MemoryCache>,
) -> Result<BuildReport> {
    crate::dist::auto_inject_cached_py_wheel_into_project_venv(target_path);
    if confirm_push {
        return confirm_pending_git_release(Some(target_path), Some(cache));
    }

    if target_path.exists() {
        let audit_probe = crate::final_audit::resolve_final_project_root(target_path)?;
        crate::final_audit::verify_final_audit_gate(&audit_probe)?;
    }

    let start_instant = Instant::now();
    let had_completed_final =
        target_path.exists() && crate::final_audit::has_active_final_audit_session(target_path);
    let gate = run_project_quality_gate(target_path, Some(cache))?;
    let project_root = gate.project_root.clone();
    if had_completed_final || crate::final_audit::has_active_final_audit_session(&project_root) {
        crate::final_audit::refresh_completed_final_audit_snapshot(&project_root);
    }
    let detected_version = read_project_version(&project_root);

    if check_only {
        return Ok(BuildReport {
            project_root: gate.root_display,
            version: detected_version,
            checked_files: gate.checked_files,
            formatted_files: gate.formatted_files,
            check_only: true,
            packaged: false,
            builder: None,
            artifacts: Vec::new(),
            ruff_status: Some(gate.ruff_status),
            basedpyright_status: Some(gate.basedpyright_status),
            git_healed: gate.git_healed,
            cohesion_hints: gate.cohesion_hints,
            duration_ms: start_instant.elapsed().as_millis() as u64,
            note: Some(
                "AST spacing formatted and PEP / @ah / failsafe checks passed ( --check-only )"
                    .to_string(),
            ),
            ..BuildReport::default()
        });
    }

    let pyproject_path = project_root.join("pyproject.toml");
    let setup_py_path = project_root.join("setup.py");
    let git_remote = detect_project_git_remote(&project_root);

    // Pre-check branch and version BEFORE building or `git add` when bound to GitHub / Git remote!
    let checked_git_branch = if git_remote.is_some() {
        let Some(branch) = git_current_branch(&project_root) else {
            bail!(
                "Detached Git HEAD detected in `{}`: check out a named branch ( e.g. `git switch <branch>` ) before running build on a Git-bound project ( aborted before `git add` ).",
                gate.root_display
            );
        };
        let Some(ref ver) = detected_version else {
            bail!(
                "Missing project version in `{}`: set `[project].version` in `pyproject.toml` before running build on a Git-bound project ( aborted before `git add` ).",
                gate.root_display
            );
        };
        if !is_valid_pep440_version(ver) {
            bail!(
                "Invalid PEP 440 version `{ver}` in `{}` `pyproject.toml` ( expected e.g. `0.1.0`, `1.2.3`, or `1.0.0rc1` ).",
                gate.root_display
            );
        }
        verify_version_bumped_since_head(&project_root, ver)?;
        Some(branch)
    } else {
        None
    };

    if !pyproject_path.is_file() && !setup_py_path.is_file() {
        if crate::history::pending_staged_count_for_root(&project_root) == 0 {
            crate::final_audit::clear_final_audit_session(&project_root);
        }
        return Ok(BuildReport {
            project_root: gate.root_display,
            version: detected_version,
            checked_files: gate.checked_files,
            formatted_files: gate.formatted_files,
            check_only: false,
            packaged: false,
            builder: None,
            artifacts: Vec::new(),
            ruff_status: Some(gate.ruff_status),
            basedpyright_status: Some(gate.basedpyright_status),
            git_healed: gate.git_healed,
            cohesion_hints: gate.cohesion_hints,
            duration_ms: start_instant.elapsed().as_millis() as u64,
            note: Some(
                "AST spacing formatted and checks passed; skipped wheel build ( no pyproject.toml or setup.py )"
                    .to_string(),
            ),
            ..BuildReport::default()
        });
    }

    let pyproject_txt = fs::read_to_string(&pyproject_path).unwrap_or_default();
    let uses_maturin = pyproject_txt.contains("build-backend = \"maturin\"")
        || pyproject_txt.contains("build-backend = 'maturin'");

    let dist_dir = project_root.join("dist");
    fs::create_dir_all(&dist_dir)
        .with_context(|| format!("Failed to create {}", dist_dir.display()))?;

    let builder_used = run_best_available_python_builder(&project_root, uses_maturin)?;

    let mut artifacts = Vec::new();
    if let Ok(entries) = fs::read_dir(&dist_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file()
                && let Some(name) = p.file_name().and_then(|s| s.to_str())
                && (name.ends_with(".whl") || name.ends_with(".tar.gz"))
            {
                artifacts.push(format!("dist/{name}"));
            }
        }
    }
    artifacts.sort();

    let mut report = BuildReport {
        project_root: gate.root_display.clone(),
        version: detected_version.clone(),
        checked_files: gate.checked_files,
        formatted_files: gate.formatted_files,
        check_only: false,
        packaged: true,
        builder: Some(builder_used),
        artifacts,
        ruff_status: Some(gate.ruff_status),
        basedpyright_status: Some(gate.basedpyright_status),
        git_healed: gate.git_healed,
        cohesion_hints: gate.cohesion_hints,
        duration_ms: start_instant.elapsed().as_millis() as u64,
        ..BuildReport::default()
    };

    if let Some((remote_name, remote_url)) = git_remote {
        let ver = detected_version.unwrap();
        let stage_healed = git_add_all_resilient(&project_root)?;
        for item in stage_healed {
            if !report.git_healed.contains(&item) {
                report.git_healed.push(item);
            }
        }
        let status_lines = git_status_short_lines(&project_root)?;
        let branch = match checked_git_branch.or_else(|| git_current_branch(&project_root)) {
            Some(b) => b,
            None => bail!(
                "Detached Git HEAD detected in `{}`: check out a named branch before staging a Git release.",
                gate.root_display
            ),
        };
        let commit_msg = format!("Upgrade to {ver}");

        report.git_remote_url = Some(remote_url.clone());
        report.git_branch = Some(branch.clone());
        report.git_commit_message = Some(commit_msg.clone());

        if status_lines.is_empty() {
            let _ = fs::remove_file(pending_release_file_path());
            report.git_release_state = Some("clean".to_string());
            report.note = Some(format!(
                "Package built at version {ver}; Git working tree is clean ( nothing to commit or push )"
            ));
        } else {
            let pending = PendingGitRelease {
                project_root: gate.root_display,
                version: ver.clone(),
                commit_message: commit_msg.clone(),
                remote_name,
                remote_url,
                branch,
                staged_files: status_lines.clone(),
                committed: false,
                commit_hash: None,
                created_unix_ms: unix_now_ms(),
            };
            save_pending_release(&pending)?;
            report.git_release_state = Some("awaiting_confirmation".to_string());
            report.git_status_lines = status_lines;
            report.note = Some(format!(
                "Staged changes for `{commit_msg}`; inspect `git status` and confirm push via `ah -y` ( CLI ) or `ah_build` with `confirm_push: true` ( MCP )"
            ));
        }
    }

    if report.git_release_state.as_deref() != Some("awaiting_confirmation")
        && crate::history::pending_staged_count_for_root(&project_root) == 0
    {
        crate::final_audit::clear_final_audit_session(&project_root);
    }
    report.duration_ms = start_instant.elapsed().as_millis() as u64;
    Ok(report)
}

/// Confirms the pending GitHub/Git release staged by `ah -b`, committing `"Upgrade to <version>"` and pushing to remote.
pub fn confirm_pending_git_release(
    optional_target_path: Option<&Path>,
    cache: Option<&Mutex<MemoryCache>>,
) -> Result<BuildReport> {
    let start_instant = Instant::now();
    let pending_path = pending_release_file_path();
    let raw = fs::read_to_string(&pending_path).with_context(|| {
        "No pending Git release awaiting confirmation. Run `ah -b <PATH>` first to build, stage files, and review `git status`."
    })?;
    let mut pending: PendingGitRelease = serde_json::from_str(&raw)
        .context("Corrupted `pending_release.json`; re-run `ah -b <PATH>`")?;

    let root = PathBuf::from(&pending.project_root);
    if !root.is_dir() {
        let _ = fs::remove_file(&pending_path);
        bail!(
            "Pending release project directory `{}` no longer exists",
            pending.project_root
        );
    }

    if let Some(tp) = optional_target_path {
        let tp_canon = fs::canonicalize(tp)
            .map(|p| clean_win_verbatim_path(&p))
            .unwrap_or_else(|_| clean_win_verbatim_path(tp));
        let pend_canon = fs::canonicalize(&root)
            .map(|p| clean_win_verbatim_path(&p))
            .unwrap_or_else(|_| pending.project_root.clone());
        if tp_canon != pend_canon {
            bail!(
                "Pending release is for `{pend_canon}`, not `{tp_canon}` ( run `ah -b {tp_canon}` first )"
            );
        }
    }

    crate::final_audit::verify_final_audit_gate(&root)?;
    let Some(live_branch) = git_current_branch(&root) else {
        bail!(
            "Detached Git HEAD detected in `{}`: check out branch `{}` before confirming release push.",
            pending.project_root,
            pending.branch
        );
    };
    if live_branch != pending.branch {
        bail!(
            "Active Git branch in `{}` changed from `{}` to `{live_branch}` since `ah -b`; switch back to `{}` or re-run `ah -b`.",
            pending.project_root,
            pending.branch,
            pending.branch
        );
    }
    let had_completed_final = crate::final_audit::has_active_final_audit_session(&root);
    let gate = run_project_quality_gate(&root, cache)?;
    if had_completed_final {
        crate::final_audit::refresh_completed_final_audit_snapshot(&root);
    }
    let mut all_git_healed = gate.git_healed;
    let index_was_rebuilt = all_git_healed.iter().any(|h| h.contains("rebuilt"));
    if !gate.formatted_files.is_empty()
        || (index_was_rebuilt && !pending.committed && !pending.staged_files.is_empty())
    {
        for item in git_add_all_resilient(&root)? {
            if !all_git_healed.contains(&item) {
                all_git_healed.push(item);
            }
        }
    }

    if !pending.committed {
        if !git_has_staged_changes(&root)? && !pending.staged_files.is_empty() {
            for item in git_add_all_resilient(&root)? {
                if !all_git_healed.contains(&item) {
                    all_git_healed.push(item);
                }
            }
        }
        if !git_has_staged_changes(&root)? {
            let _ = fs::remove_file(&pending_path);
            bail!(
                "No staged Git changes remain in `{}` to commit; re-run `ah -b` if needed",
                pending.project_root
            );
        }
        let commit_hash = git_commit_release(&root, &pending.commit_message)?;
        pending.committed = true;
        pending.commit_hash = Some(commit_hash);
        save_pending_release(&pending)?;
    }

    git_push_release(&root, &pending.remote_name, &pending.branch)?;
    let _ = fs::remove_file(&pending_path);
    if crate::history::pending_staged_count_for_root(&root) == 0 {
        crate::final_audit::clear_final_audit_session(&root);
    }

    let commit_hash = pending
        .commit_hash
        .unwrap_or_else(|| git_head_short_sha(&root).unwrap_or_default());

    Ok(BuildReport {
        project_root: pending.project_root,
        version: Some(pending.version),
        checked_files: gate.checked_files,
        formatted_files: gate.formatted_files,
        check_only: false,
        packaged: true,
        builder: None,
        artifacts: collect_dist_artifacts(&root),
        ruff_status: Some(gate.ruff_status),
        basedpyright_status: Some(gate.basedpyright_status),
        git_release_state: Some("pushed".to_string()),
        git_remote_url: Some(pending.remote_url.clone()),
        git_branch: Some(pending.branch.clone()),
        git_commit_message: Some(pending.commit_message.clone()),
        git_status_lines: pending.staged_files,
        git_commit_hash: Some(commit_hash.clone()),
        git_healed: all_git_healed,
        cohesion_hints: gate.cohesion_hints,
        duration_ms: start_instant.elapsed().as_millis() as u64,
        note: Some(format!(
            "Committed `{}` ( {commit_hash} ) and pushed to `{}` ( branch `{}` )",
            pending.commit_message, pending.remote_url, pending.branch
        )),
    })
}

fn collect_dist_artifacts(project_root: &Path) -> Vec<String> {
    let mut artifacts = Vec::new();
    let dist_dir = project_root.join("dist");
    if let Ok(entries) = fs::read_dir(&dist_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file()
                && let Some(name) = p.file_name().and_then(|s| s.to_str())
                && (name.ends_with(".whl") || name.ends_with(".tar.gz"))
            {
                artifacts.push(format!("dist/{name}"));
            }
        }
    }
    artifacts.sort();
    artifacts
}

fn save_pending_release(pending: &PendingGitRelease) -> Result<()> {
    let p = pending_release_file_path();
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&p, serde_json::to_vec_pretty(pending)?)?;
    Ok(())
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

// ─────────────────────────────────────────────────────────────────────────────
// PEP 440 / PEP 621 `pyproject.toml`, External Zed Failsafes, and Git Release Helpers
// ─────────────────────────────────────────────────────────────────────────────

fn validate_pyproject_pep621_and_pep440(project_root: &Path) -> Result<()> {
    let p = project_root.join("pyproject.toml");
    if !p.is_file() {
        return Ok(());
    }
    let txt = fs::read_to_string(&p).with_context(|| format!("Failed to read {}", p.display()))?;
    if !has_toml_section(&txt, "project") {
        return Ok(());
    }

    let name = extract_toml_section_string(&txt, "project", "name").ok_or_else(|| {
        anyhow::anyhow!(
            "PEP 621 violation in `pyproject.toml`: `[project]` is missing required `name` field"
        )
    })?;
    if !is_valid_pep508_dist_name(&name) {
        bail!("PEP 621 / PEP 508 violation in `pyproject.toml`: invalid `[project].name` `{name}`");
    }

    if let Some(ver) = extract_toml_section_string(&txt, "project", "version")
        && !is_valid_pep440_version(&ver)
    {
        bail!(
            "PEP 440 violation in `pyproject.toml`: invalid `[project].version` `{ver}` ( expected standard version like `0.1.0`, `1.2.3`, or `1.0.0a1` )"
        );
    }
    Ok(())
}

pub fn is_valid_pep440_version(raw: &str) -> bool {
    let v = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    if v.is_empty() {
        return false;
    }
    let without_local = v.split_once('+').map_or(v, |(main, loc)| {
        if loc.is_empty()
            || !loc
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
        {
            ""
        } else {
            main
        }
    });
    if without_local.is_empty() {
        return false;
    }
    let without_epoch = match without_local.split_once('!') {
        Some((ep, rest)) => {
            if ep.is_empty() || !ep.chars().all(|c| c.is_ascii_digit()) {
                return false;
            }
            rest
        }
        None => without_local,
    };

    // Leading numeric release segment (`N` or `N.N.N...`) followed by optional pre/post/dev ASCII alphanumeric tags
    let mut chars = without_epoch.chars().peekable();
    let Some(&first) = chars.peek() else {
        return false;
    };
    if !first.is_ascii_digit() {
        return false;
    }
    let mut prev_dot = false;
    for ch in chars {
        if ch == '.' || ch == '-' || ch == '_' {
            if prev_dot {
                return false;
            }
            prev_dot = true;
        } else if ch.is_ascii_alphanumeric() {
            prev_dot = false;
        } else {
            return false;
        }
    }
    !prev_dot
}

fn is_valid_pep508_dist_name(name: &str) -> bool {
    let t = name.trim();
    if t.is_empty() {
        return false;
    }
    let chars: Vec<char> = t.chars().collect();
    let first_ok = chars[0].is_ascii_alphanumeric();
    let last_ok = chars.last().is_some_and(|c| c.is_ascii_alphanumeric());
    first_ok
        && last_ok
        && chars
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

pub fn read_project_version(project_root: &Path) -> Option<String> {
    let pyproject = project_root.join("pyproject.toml");
    if pyproject.is_file()
        && let Ok(txt) = fs::read_to_string(&pyproject)
        && has_toml_section(&txt, "project")
    {
        if let Some(v) = extract_toml_section_string(&txt, "project", "version") {
            return Some(v);
        }
        // Under PEP 621, `[project]` without `version = "..."` is only valid when `dynamic` includes `"version"`.
        if !toml_project_has_dynamic_version(&txt) {
            return None;
        }
        let cargo_toml = project_root.join("Cargo.toml");
        if cargo_toml.is_file()
            && let Ok(ctxt) = fs::read_to_string(&cargo_toml)
            && let Some(cv) = extract_toml_section_string(&ctxt, "package", "version")
        {
            return Some(cv);
        }
    }

    for (abs_p, _) in discover_py_files_for_tidy(project_root) {
        if abs_p.file_name().and_then(|n| n.to_str()) == Some("__init__.py")
            && let Ok(src) = fs::read_to_string(&abs_p)
            && let Some(v) = extract_dunder_version(&src)
        {
            return Some(v);
        }
    }

    let version_md = project_root.join("VERSION.md");
    if version_md.is_file()
        && let Ok(vtxt) = fs::read_to_string(&version_md)
        && let Some(v) = extract_version_md_top_version(&vtxt)
    {
        return Some(v);
    }
    None
}

fn extract_version_md_top_version(vtxt: &str) -> Option<String> {
    for ln in vtxt.lines() {
        let t = ln.trim();
        if let Some(rest) = t.strip_prefix("## ") {
            let ver_cand = rest
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_start_matches('v');
            if is_valid_pep440_version(ver_cand) {
                return Some(ver_cand.to_string());
            }
        }
    }
    None
}

fn strip_toml_line_comment(line: &str) -> &str {
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if let Some(q) = in_quote {
            if escaped {
                escaped = false;
            } else if q == '"' && ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_quote = None;
            }
        } else if ch == '"' || ch == '\'' {
            in_quote = Some(ch);
        } else if ch == '#' {
            return &line[..idx];
        }
    }
    line
}

fn toml_array_segment_has_version(seg: &str) -> bool {
    seg.split(',').any(|item| {
        let tok = item.trim();
        tok == "\"version\"" || tok == "'version'"
    })
}

fn toml_project_has_dynamic_version(txt: &str) -> bool {
    let mut in_project = false;
    let mut in_dynamic_array = false;
    for line in txt.lines() {
        let t = strip_toml_line_comment(line).trim();
        if t.is_empty() {
            continue;
        }
        if !in_dynamic_array && t.starts_with('[') {
            in_project = t.eq_ignore_ascii_case("[project]");
            continue;
        }
        if in_dynamic_array {
            let seg = if let Some((before_close, _)) = t.split_once(']') {
                in_dynamic_array = false;
                before_close
            } else {
                t
            };
            if toml_array_segment_has_version(seg) {
                return true;
            }
            continue;
        }
        if in_project
            && let Some((k, rhs)) = t.split_once('=')
            && k.trim() == "dynamic"
            && let Some(after_open) = rhs.trim().strip_prefix('[')
        {
            if let Some((inside, _)) = after_open.split_once(']') {
                if toml_array_segment_has_version(inside) {
                    return true;
                }
            } else {
                if toml_array_segment_has_version(after_open) {
                    return true;
                }
                in_dynamic_array = true;
            }
        }
    }
    false
}

fn read_project_version_from_toml_texts(
    pyproject_txt: Option<&str>,
    cargo_txt: Option<&str>,
) -> Option<String> {
    if let Some(pt) = pyproject_txt
        && let Some(v) = extract_toml_section_string(pt, "project", "version")
    {
        return Some(v);
    }
    if let Some(ct) = cargo_txt
        && let Some(v) = extract_toml_section_string(ct, "package", "version")
    {
        return Some(v);
    }
    None
}

pub fn extract_dunder_version(src: &str) -> Option<String> {
    for line in src.lines() {
        let t = line.trim();
        let Some(rest) = t.strip_prefix("__version__") else {
            continue;
        };
        if !rest
            .chars()
            .next()
            .is_some_and(|c| c.is_whitespace() || c == ':' || c == '=')
        {
            continue;
        }
        let Some((lhs_tail, rhs)) = rest.split_once('=') else {
            continue;
        };
        if lhs_tail.ends_with(['!', '<', '>']) || rhs.starts_with('=') {
            continue;
        }
        let after_eq = rhs.trim();
        let Some(q) = after_eq.chars().next() else {
            continue;
        };
        if (q == '"' || q == '\'')
            && let Some(val) = after_eq[1..].split(q).next()
            && !val.trim().is_empty()
        {
            return Some(val.trim().to_string());
        }
    }
    None
}

fn has_toml_section(txt: &str, section: &str) -> bool {
    let target = format!("[{section}]");
    txt.lines().any(|l| {
        let code = l.split('#').next().unwrap_or("").trim();
        code.eq_ignore_ascii_case(&target)
    })
}

fn extract_toml_section_string(txt: &str, section: &str, key: &str) -> Option<String> {
    let target_hdr = format!("[{section}]");
    let mut in_sec = false;
    for line in txt.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if t.starts_with('[') {
            let hdr_only = t.split('#').next().unwrap_or(t).trim();
            in_sec = hdr_only.eq_ignore_ascii_case(&target_hdr);
            continue;
        }
        if in_sec
            && let Some((k, rhs)) = t.split_once('=')
            && k.trim() == key
        {
            let val = rhs.trim();
            let q = val.chars().next()?;
            if (q == '"' || q == '\'')
                && let Some(inner) = val[1..].split(q).next()
            {
                let clean = inner.trim();
                if !clean.is_empty() {
                    return Some(clean.to_string());
                }
            }
        }
    }
    None
}

fn strip_toml_comment_outside_quotes(raw_line: &str) -> &str {
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    for (idx, ch) in raw_line.char_indices() {
        if let Some(q) = in_quote {
            if q == '"' && escaped {
                escaped = false;
            } else if q == '"' && ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => in_quote = Some(ch),
            '#' => return raw_line[..idx].trim(),
            _ => {}
        }
    }
    raw_line.trim()
}

pub fn extract_pyproject_first_author(project_root: &Path) -> Option<(String, String)> {
    let txt = fs::read_to_string(project_root.join("pyproject.toml")).ok()?;
    let mut in_project = false;
    let mut byte_offset = 0usize;
    let mut authors_start: Option<usize> = None;

    for raw_line in txt.split_inclusive('\n') {
        let code = strip_toml_comment_outside_quotes(raw_line);
        if code.starts_with('[') {
            in_project = code.eq_ignore_ascii_case("[project]");
        } else if in_project
            && let Some((k, _)) = code.split_once('=')
            && k.trim() == "authors"
        {
            authors_start = Some(byte_offset);
            break;
        }
        byte_offset += raw_line.len();
    }

    let start = authors_start?;
    let slice = &txt[start..];
    let open_arr = slice.find('[')?;
    let arr_slice = &slice[open_arr..];

    let mut depth = 0usize;
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    let mut in_comment = false;
    let mut arr_end: Option<usize> = None;

    for (idx, ch) in arr_slice.char_indices() {
        if in_comment {
            if ch == '\n' {
                in_comment = false;
            }
            continue;
        }
        if let Some(q) = in_quote {
            if q == '"' && escaped {
                escaped = false;
            } else if q == '"' && ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_quote = None;
            }
            continue;
        }
        match ch {
            '#' => in_comment = true,
            '"' | '\'' => in_quote = Some(ch),
            '[' | '{' => depth += 1,
            ']' | '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 && ch == ']' {
                    arr_end = Some(idx);
                    break;
                }
            }
            _ => {}
        }
    }

    let block = &arr_slice[..=arr_end?];
    let first_table = extract_first_inline_table(block).unwrap_or(block);
    let name = extract_inline_quoted_field(first_table, "name")?;
    let email = extract_inline_quoted_field(first_table, "email")?;
    Some((name, email))
}

fn extract_first_inline_table(block: &str) -> Option<&str> {
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    let mut in_comment = false;
    let mut table_start: Option<usize> = None;
    let mut depth = 0usize;

    for (idx, ch) in block.char_indices() {
        if in_comment {
            if ch == '\n' {
                in_comment = false;
            }
            continue;
        }
        if let Some(q) = in_quote {
            if q == '"' && escaped {
                escaped = false;
            } else if q == '"' && ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_quote = None;
            }
            continue;
        }
        match ch {
            '#' => in_comment = true,
            '"' | '\'' => in_quote = Some(ch),
            '{' => {
                if table_start.is_none() {
                    table_start = Some(idx);
                }
                depth += 1;
            }
            '}' if table_start.is_some() => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&block[table_start?..=idx]);
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_toml_quoted_literal(raw: &str) -> Option<(String, usize)> {
    let mut chars = raw.char_indices();
    let (_, quote) = chars.next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let mut out = String::new();
    let mut escaped = false;
    while let Some((idx, ch)) = chars.next() {
        if quote == '"' && escaped {
            escaped = false;
            match ch {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'b' => out.push('\x08'),
                'f' => out.push('\x0C'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).map(|(_, c)| c).collect();
                    if hex.len() == 4
                        && let Ok(code) = u32::from_str_radix(&hex, 16)
                        && let Some(dec) = char::from_u32(code)
                    {
                        out.push(dec);
                    }
                }
                other => out.push(other),
            }
            continue;
        }
        if quote == '"' && ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == quote {
            return Some((out, idx + ch.len_utf8()));
        }
        out.push(ch);
    }
    None
}

fn extract_inline_quoted_field(block: &str, field: &str) -> Option<String> {
    let bytes = block.as_bytes();
    let mut i = 0usize;
    let mut in_comment = false;

    while i < bytes.len() {
        if in_comment {
            if bytes[i] == b'\n' {
                in_comment = false;
            }
            i += 1;
            continue;
        }
        match bytes[i] {
            b'#' => {
                in_comment = true;
                i += 1;
            }
            b'"' | b'\'' => {
                if let Some((_, consumed)) = parse_toml_quoted_literal(&block[i..]) {
                    i += consumed;
                } else {
                    break;
                }
            }
            b if b.is_ascii_alphabetic() || b == b'_' || b == b'-' => {
                let key_start = i;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
                {
                    i += 1;
                }
                let key = &block[key_start..i];
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i < bytes.len() && bytes[i] == b'=' {
                    i += 1;
                    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    if i < bytes.len()
                        && let Some((val, consumed)) = parse_toml_quoted_literal(&block[i..])
                    {
                        i += consumed;
                        if key == field && !val.trim().is_empty() {
                            return Some(val.trim().to_string());
                        }
                    }
                }
            }
            _ => {
                let ch_len = block[i..].chars().next().map_or(1, char::len_utf8);
                i += ch_len;
            }
        }
    }
    None
}

fn run_ruff_failsafe(project_root: &Path, target: &Path) -> Result<String> {
    let Some(ruff_bin) = locate_checker_binary(project_root, "ruff", "AH_RUFF_BIN") else {
        return Ok("skipped ( not installed )".to_string());
    };

    let mut cmd = Command::new(&ruff_bin);
    cmd.args(["check", "--output-format", "concise", "--ignore", "EXE002"]);
    let pyproject = project_root.join("pyproject.toml");
    if pyproject.is_file() {
        cmd.arg("--config").arg(&pyproject);
    }
    let out = cmd
        .arg(target)
        .current_dir(project_root)
        .output()
        .with_context(|| format!("Failed to execute Ruff ( `{}` )", ruff_bin.display()))?;

    if out.status.success() {
        return Ok("passed".to_string());
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let diag = if !stdout.trim().is_empty() {
        stdout.trim().to_string()
    } else {
        stderr.trim().to_string()
    };
    bail!(
        "Ruff failsafe check failed:\n{diag}\n( Fix the violation or suppress intentionally with `# noqa: <RULE>` )"
    )
}

fn run_basedpyright_failsafe(project_root: &Path, target: &Path) -> Result<String> {
    let Some(bp_bin) = locate_checker_binary(project_root, "basedpyright", "AH_BASEDPYRIGHT_BIN")
    else {
        return Ok("skipped ( not installed )".to_string());
    };

    let mut cmd = Command::new(&bp_bin);
    cmd.args(["--level", "error"]);
    if project_root.join("pyproject.toml").is_file() {
        cmd.arg("-p").arg(project_root);
    }

    // When invoking AutoHouse's isolated `~/.autohouse/packs/py/tools` basedpyright binary,
    // point `--pythonpath` at the project's `.venv` ( or active user Python ) so third-party imports resolve cleanly.
    let tools_root = crate::lang::packs_dir().join("py").join("tools");
    if bp_bin.starts_with(&tools_root)
        && let Some(py_target) = crate::dist::discover_python_interpreters_fast(Some(project_root))
            .into_iter()
            .next()
    {
        cmd.args(["--pythonpath", &py_target]);
    }

    let out = cmd
        .arg(target)
        .current_dir(project_root)
        .output()
        .with_context(|| format!("Failed to execute Basedpyright ( `{}` )", bp_bin.display()))?;

    if out.status.success() {
        return Ok("passed".to_string());
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let diag = if !stdout.trim().is_empty() {
        stdout.trim().to_string()
    } else {
        stderr.trim().to_string()
    };
    bail!(
        "Basedpyright failsafe check failed:\n{diag}\n( Fix the type error or suppress intentionally with `# pyright: ignore[...]` / `# type: ignore[...]` )"
    )
}

fn locate_checker_binary(
    project_root: &Path,
    tool_name: &str,
    env_override: &str,
) -> Option<PathBuf> {
    if let Ok(explicit) = env::var(env_override) {
        let trimmed = explicit.trim();
        if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("skip") {
            return None;
        }
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    let exe = if cfg!(windows) {
        format!("{tool_name}.exe")
    } else {
        tool_name.to_string()
    };

    // 1. Project virtualenv (`.venv` / `venv`)
    for venv_dir in [".venv", "venv"] {
        let sub = if cfg!(windows) { "Scripts" } else { "bin" };
        let cand = project_root.join(venv_dir).join(sub).join(&exe);
        if cand.is_file() {
            return Some(cand);
        }
    }

    locate_pack_or_system_checker(tool_name)
}

/// Locates `ruff` or `basedpyright` in AutoHouse's isolated Python pack tools venv (`~/.autohouse/packs/py/tools`),
/// active `PATH`, or Zed IDE's managed language-server directory.
pub fn locate_pack_or_system_checker(tool_name: &str) -> Option<PathBuf> {
    let exe = if cfg!(windows) {
        format!("{tool_name}.exe")
    } else {
        tool_name.to_string()
    };

    // 1. AutoHouse isolated Python language-pack tools directory (`~/.autohouse/packs/py/tools`)
    let pack_sub = if cfg!(windows) { "Scripts" } else { "bin" };
    let pack_tool = crate::lang::packs_dir()
        .join("py")
        .join("tools")
        .join(pack_sub)
        .join(&exe);
    if pack_tool.is_file() {
        return Some(pack_tool);
    }

    if env::var("AH_IGNORE_SYSTEM_CHECKERS").as_deref() == Ok("1") {
        return None;
    }

    // 2. Active `PATH`
    if let Some(path_os) = env::var_os("PATH") {
        for dir in env::split_paths(&path_os) {
            let cand = dir.join(&exe);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }

    // 3. Zed IDE managed language-server installation directory
    for zed_root in zed_languages_roots() {
        let tool_dir = zed_root.join(tool_name);
        if tool_dir.is_dir()
            && let Some(found) = find_exe_in_dir_bounded(&tool_dir, &exe, 3)
        {
            return Some(found);
        }
    }

    None
}

fn zed_languages_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    #[cfg(target_os = "macos")]
    if let Some(home) = env::var_os("HOME") {
        roots.push(
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("Zed")
                .join("languages"),
        );
    }
    #[cfg(target_os = "linux")]
    if let Some(home) = env::var_os("HOME") {
        roots.push(
            PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("zed")
                .join("languages"),
        );
    }
    #[cfg(windows)]
    if let Some(local) = env::var_os("LOCALAPPDATA") {
        roots.push(PathBuf::from(local).join("Zed").join("languages"));
    }
    roots
}

fn find_exe_in_dir_bounded(dir: &Path, exe_name: &str, max_depth: usize) -> Option<PathBuf> {
    let direct = dir.join(exe_name);
    if direct.is_file() {
        return Some(direct);
    }
    if max_depth == 0 {
        return None;
    }
    let entries = fs::read_dir(dir).ok()?;
    for ent in entries.flatten() {
        let p = ent.path();
        if p.is_dir()
            && let Some(found) = find_exe_in_dir_bounded(&p, exe_name, max_depth - 1)
        {
            return Some(found);
        }
    }
    None
}

/// Proactively heals cross-OS shared-filesystem Git anomalies (e.g. Linux <-> macOS <-> Windows SMB/NFS/WSL mounts)
/// before every Round End (`-n` / `ah_end` / `@ah_round`) and Build (`-b` / `ah_build` / `-y`):
/// 1. Purges macOS & Windows Explorer/SMB metadata ghosts (`._*`, `.DS_Store`, `Thumbs.db`, `ehthumbs.db`, `Desktop.ini`, `*:Zone.Identifier`) inside `.git/`;
/// 2. Detects and safely removes orphaned `.git/**/*.lock` files (`index.lock`, `HEAD.lock`, `refs/**/*.lock`, etc.)
///    using age + mtime/size stability probing and Windows `ERROR_SHARING_VIOLATION` (`os error 32`) retry backoff;
/// 3. Injects cross-OS Git flags (`core.trustctime=false`, plus `core.filemode=false` & `core.longpaths=true` on Windows),
///    refreshes stat cache (`update-index -q --really-refresh`), and probes `status --porcelain` + `git add --dry-run -A`;
///    if `.git/index` is corrupted, truncated, or wedged, unlinks `.git/index` and rebuilds it via non-destructive
///    `git reset --mixed HEAD` (or `git read-tree --empty` on unborn branches), preserving 100% of working-tree edits.
pub fn ensure_shared_git_health(project_root: &Path) -> Vec<String> {
    let Some((worktree_root, git_dir)) = resolve_enclosing_git_repo(project_root) else {
        return Vec::new();
    };

    let mut healed = Vec::new();

    // 1. Purge macOS & Windows Explorer/SMB metadata ghosts inside `.git/` (skipping 2-hex loose object buckets on fast pass)
    let purged_fast = purge_os_metadata_in_git_dir(&git_dir, false);
    if purged_fast > 0 {
        healed.push(format!(
            "purged {purged_fast} OS/SMB metadata files inside .git"
        ));
    }

    // 2. Safely detect and remove stale `.git/**/*.lock` files (with Windows handle-sharing backoff)
    healed.extend(cleanup_stale_git_locks(&git_dir, false));

    // 3. Probe Git executable availability + refresh cross-OS stat cache & verify index / `git add --dry-run` health
    let refresh_probe = run_git_with_sharing_retry(|| {
        let mut c = git_cmd_in(&worktree_root, false);
        c.args(["update-index", "-q", "--really-refresh"]);
        c
    });

    let refresh_out = match refresh_probe {
        Ok(o) => o,
        Err(_) => return healed, // `git` CLI not installed on host
    };

    let refresh_stderr = String::from_utf8_lossy(&refresh_out.stderr);
    let refresh_ok =
        refresh_out.status.success() && !git_stderr_indicates_corruption(&refresh_stderr);

    let status_ok = git_cmd_in(&worktree_root, true)
        .args(["status", "--porcelain"])
        .output()
        .is_ok_and(|o| o.status.success());

    let dry_add_ok = if refresh_ok && status_ok {
        run_git_with_sharing_retry(|| {
            let mut c = git_cmd_in(project_root, false);
            c.args(["add", "--dry-run", "-A"]);
            c
        })
        .is_ok_and(|o| o.status.success())
    } else {
        false
    };

    if !refresh_ok || !status_ok || !dry_add_ok {
        // Deep-sweep `.git/objects/` too in case a loose object bucket has an OS metadata ghost or `.lock`
        let purged_deep = purge_os_metadata_in_git_dir(&git_dir, true);
        if purged_deep > 0 {
            healed.push(format!(
                "purged {purged_deep} OS/SMB metadata files inside .git/objects"
            ));
        }
        healed.extend(cleanup_stale_git_locks(&git_dir, true));

        if rebuild_git_index_non_destructive(&worktree_root, &git_dir) {
            healed.push(
                "rebuilt corrupted or wedged .git/index via non-destructive git reset".to_string(),
            );
        }
    }

    healed
}

fn use_windows_git_shared_flags() -> bool {
    cfg!(windows)
        || env::var("AH_WINDOWS_GIT_FLAGS")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn git_cmd_in(repo_dir: &Path, read_only: bool) -> Command {
    let mut cmd = Command::new("git");
    if read_only {
        cmd.env("GIT_OPTIONAL_LOCKS", "0");
    }
    cmd.arg("-C")
        .arg(repo_dir)
        .args(["-c", "core.trustctime=false"]);
    if use_windows_git_shared_flags() {
        cmd.args(["-c", "core.filemode=false", "-c", "core.longpaths=true"]);
    }
    cmd
}

/// Removes a file with brief retry backoff (`4 x 60ms`) when Windows Defender, Search Indexer,
/// or SMB lease contention transiently returns `PermissionDenied` or `ERROR_SHARING_VIOLATION` (`32`).
fn remove_file_resilient(path: &Path) -> bool {
    for attempt in 0..5 {
        match fs::remove_file(path) {
            Ok(()) => return true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
            Err(e) => {
                let retryable = e.kind() == std::io::ErrorKind::PermissionDenied
                    || matches!(e.raw_os_error(), Some(5) | Some(32) | Some(33));
                if !retryable || attempt == 4 {
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(60));
            }
        }
    }
    false
}

fn run_git_with_sharing_retry(
    mut build_cmd: impl FnMut() -> Command,
) -> std::io::Result<std::process::Output> {
    let mut last_out = build_cmd().output()?;
    for _ in 0..4 {
        if last_out.status.success() {
            return Ok(last_out);
        }
        let stderr = String::from_utf8_lossy(&last_out.stderr).to_ascii_lowercase();
        let sharing_busy = stderr.contains("sharing violation")
            || stderr.contains("permission denied")
            || stderr.contains("unable to unlink")
            || stderr.contains("used by another process");
        if !sharing_busy {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(60));
        last_out = build_cmd().output()?;
    }
    Ok(last_out)
}

fn is_os_metadata_junk_filename(name: &str) -> bool {
    name == ".DS_Store"
        || name.starts_with("._")
        || name.eq_ignore_ascii_case("Thumbs.db")
        || name.eq_ignore_ascii_case("ehthumbs.db")
        || name.eq_ignore_ascii_case("ehthumbs_vista.db")
        || name.eq_ignore_ascii_case("Desktop.ini")
        || name.ends_with(":Zone.Identifier")
        || name.ends_with(".Zone.Identifier")
}

fn git_stderr_indicates_corruption(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("fatal:")
        || lower.contains("error:")
        || lower.contains("corrupt")
        || lower.contains("smaller than expected")
        || lower.contains("bad signature")
        || lower.contains("index.lock")
}

fn resolve_enclosing_git_repo(start: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut cur = start;
    loop {
        let dot_git = cur.join(".git");
        if dot_git.is_dir() {
            return Some((cur.to_path_buf(), dot_git));
        }
        if dot_git.is_file()
            && let Ok(txt) = fs::read_to_string(&dot_git)
            && let Some(rest) = txt.lines().find_map(|l| l.trim().strip_prefix("gitdir:"))
        {
            let raw_p = PathBuf::from(rest.trim());
            let resolved = if raw_p.is_absolute() {
                raw_p
            } else {
                cur.join(raw_p)
            };
            if resolved.is_dir() {
                return Some((cur.to_path_buf(), resolved));
            }
        }
        match cur.parent() {
            Some(p) if p != cur => cur = p,
            _ => return None,
        }
    }
}

fn is_two_hex_object_bucket(parent_is_objects: bool, name: &str) -> bool {
    parent_is_objects && name.len() == 2 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

fn purge_os_metadata_in_git_dir(git_dir: &Path, include_loose_objects: bool) -> usize {
    fn walk_purge(dir: &Path, in_objects_root: bool, include_loose: bool, depth: usize) -> usize {
        if depth > 7 {
            return 0;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return 0;
        };
        let mut count = 0usize;
        for ent in entries.flatten() {
            let p = ent.path();
            let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let is_dir = ent.file_type().is_ok_and(|ft| ft.is_dir());
            if is_dir {
                if !include_loose && is_two_hex_object_bucket(in_objects_root, name) {
                    continue;
                }
                count += walk_purge(&p, name == "objects", include_loose, depth + 1);
            } else if is_os_metadata_junk_filename(name) && remove_file_resilient(&p) {
                count += 1;
            }
        }
        count
    }
    walk_purge(git_dir, false, include_loose_objects, 0)
}

fn collect_git_lock_files(git_dir: &Path, include_loose_objects: bool) -> Vec<PathBuf> {
    fn walk_locks(
        dir: &Path,
        in_objects_root: bool,
        include_loose: bool,
        depth: usize,
        out: &mut Vec<PathBuf>,
    ) {
        if depth > 7 {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for ent in entries.flatten() {
            let p = ent.path();
            let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let is_dir = ent.file_type().is_ok_and(|ft| ft.is_dir());
            if is_dir {
                if !include_loose && is_two_hex_object_bucket(in_objects_root, name) {
                    continue;
                }
                walk_locks(&p, name == "objects", include_loose, depth + 1, out);
            } else if name.ends_with(".lock") {
                out.push(p);
            }
        }
    }
    let mut out = Vec::new();
    walk_locks(git_dir, false, include_loose_objects, 0, &mut out);
    out.sort();
    out
}

fn configured_git_lock_grace_ms() -> u64 {
    env::var("AH_GIT_LOCK_GRACE_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(1200)
        .clamp(10, 10_000)
}

fn lock_file_signature(path: &Path) -> Option<(u64, Option<SystemTime>)> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

fn cleanup_stale_git_locks(git_dir: &Path, include_loose_objects: bool) -> Vec<String> {
    let locks = collect_git_lock_files(git_dir, include_loose_objects);
    if locks.is_empty() {
        return Vec::new();
    }

    let grace_ms = configured_git_lock_grace_ms();
    let mut removed = Vec::new();

    for lock_path in locks {
        let Some(sig0) = lock_file_signature(&lock_path) else {
            continue;
        };

        let is_old = sig0
            .1
            .and_then(|mt| SystemTime::now().duration_since(mt).ok())
            .is_some_and(|age| age >= std::time::Duration::from_secs(3));

        let can_remove = if is_old {
            // Fast 40ms stability check so clock-skewed active remote writes on Linux/macOS are never clobbered
            std::thread::sleep(std::time::Duration::from_millis(grace_ms.min(40)));
            lock_file_signature(&lock_path) == Some(sig0)
        } else {
            // Fresh lock (< 3s or clock skew): poll across `grace_ms` to let any active `git` command finish
            let slices = 5u64;
            let step_ms = (grace_ms / slices).max(5);
            let mut prev_sig = sig0;
            let mut saw_mutation = false;
            let mut disappeared = false;
            for _ in 0..slices {
                std::thread::sleep(std::time::Duration::from_millis(step_ms));
                match lock_file_signature(&lock_path) {
                    None => {
                        disappeared = true;
                        break;
                    }
                    Some(cur_sig) => {
                        if cur_sig != prev_sig {
                            saw_mutation = true;
                            prev_sig = cur_sig;
                        }
                    }
                }
            }
            !disappeared && !saw_mutation && lock_file_signature(&lock_path) == Some(sig0)
        };

        if can_remove && remove_file_resilient(&lock_path) {
            let rel = lock_path
                .strip_prefix(git_dir)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| {
                    lock_path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                });
            removed.push(format!("removed stale lock .git/{rel}"));
        }
    }

    removed
}

fn git_has_head_commit(worktree_root: &Path) -> bool {
    git_cmd_in(worktree_root, true)
        .args(["rev-parse", "--verify", "HEAD^{commit}"])
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Rebuilds a corrupted or wedged `.git/index` without touching working-tree files (`--mixed`, NEVER `--hard`).
fn rebuild_git_index_non_destructive(worktree_root: &Path, git_dir: &Path) -> bool {
    let _ = remove_file_resilient(&git_dir.join("index.lock"));
    let _ = remove_file_resilient(&git_dir.join("index"));

    if git_has_head_commit(worktree_root) {
        run_git_with_sharing_retry(|| {
            let mut c = git_cmd_in(worktree_root, false);
            c.args(["reset", "--mixed", "HEAD"]);
            c
        })
        .is_ok_and(|o| o.status.success())
    } else {
        run_git_with_sharing_retry(|| {
            let mut c = git_cmd_in(worktree_root, false);
            c.args(["read-tree", "--empty"]);
            c
        })
        .is_ok_and(|o| o.status.success())
    }
}

fn detect_project_git_remote(project_root: &Path) -> Option<(String, String)> {
    if !project_root.join(".git").exists() {
        return None;
    }

    if let Ok(out) = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(project_root)
        .args(["remote", "get-url", "origin"])
        .output()
        && out.status.success()
    {
        let u = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !u.is_empty() {
            return Some(("origin".to_string(), u));
        }
    }

    None
}

fn verify_version_bumped_since_head(project_root: &Path, current_ver: &str) -> Result<()> {
    if !git_has_head_commit(project_root) {
        return Ok(());
    }

    let status_lines = git_status_short_lines(project_root)?;
    if status_lines.is_empty() {
        return Ok(());
    }

    let git_show_head_rel = |rel: &str| -> Option<String> {
        let spec = format!("HEAD:./{}", rel.trim_start_matches("./"));
        Command::new("git")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .arg("-C")
            .arg(project_root)
            .args(["show", &spec])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    };

    let head_pyproject = git_show_head_rel("pyproject.toml");
    let head_cargo = git_show_head_rel("Cargo.toml");

    let mut head_ver =
        read_project_version_from_toml_texts(head_pyproject.as_deref(), head_cargo.as_deref());
    if head_ver.is_none()
        && head_pyproject.as_deref().is_none_or(|pt| {
            !has_toml_section(pt, "project") || toml_project_has_dynamic_version(pt)
        })
    {
        for (abs_p, rel_p) in discover_py_files_for_tidy(project_root) {
            if abs_p.file_name().and_then(|n| n.to_str()) == Some("__init__.py") {
                let rel_slash = rel_p.to_string_lossy().replace('\\', "/");
                if let Some(head_init) = git_show_head_rel(&rel_slash)
                    && let Some(v) = extract_dunder_version(&head_init)
                {
                    head_ver = Some(v);
                    break;
                }
            }
        }
        if head_ver.is_none()
            && let Some(head_vmd) = git_show_head_rel("VERSION.md")
        {
            head_ver = extract_version_md_top_version(&head_vmd);
        }
    }
    let last_subject = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(project_root)
        .args(["log", "-1", "--pretty=%s"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());

    let expected_msg = format!("Upgrade to {current_ver}");
    if head_ver.as_deref() == Some(current_ver) || last_subject.as_deref() == Some(&expected_msg) {
        bail!(
            "Project version `{current_ver}` has not been incremented since Git HEAD ( already released ). Bump `[project].version` in `pyproject.toml` first, then re-run build."
        );
    }
    Ok(())
}

/// Stages all release changes (`git add -A`) resiliently across Linux <-> macOS shared mounts:
/// resets any half-staged / mode-drifted index entries first (`git reset --mixed`), and if `git add -A`
/// hits a stale lock or corrupted index mid-operation, auto-heals and retries once.
fn git_add_all_resilient(project_root: &Path) -> Result<Vec<String>> {
    let mut healed = ensure_shared_git_health(project_root);

    if git_has_head_commit(project_root)
        && git_has_staged_changes(project_root).unwrap_or(false)
        && run_git_with_sharing_retry(|| {
            let mut c = git_cmd_in(project_root, false);
            c.args(["reset", "--mixed", "HEAD", "--", "."]);
            c
        })
        .is_ok_and(|o| o.status.success())
    {
        healed.push("reset prior staged index entries before git add".to_string());
    }

    let first_try = run_git_with_sharing_retry(|| {
        let mut c = git_cmd_in(project_root, false);
        c.args(["add", "-A"]);
        c
    })
    .context("Failed to invoke `git add -A`")?;
    if first_try.status.success() {
        return Ok(healed);
    }

    // Auto-heal (stale locks + full index rebuild via non-destructive `git reset`) and retry once!
    if let Some((worktree_root, git_dir)) = resolve_enclosing_git_repo(project_root) {
        healed.extend(cleanup_stale_git_locks(&git_dir, true));
        if rebuild_git_index_non_destructive(&worktree_root, &git_dir) {
            healed.push(
                "rebuilt .git/index via non-destructive git reset after git add failure"
                    .to_string(),
            );
        }
    }

    let retry = run_git_with_sharing_retry(|| {
        let mut c = git_cmd_in(project_root, false);
        c.args(["add", "-A"]);
        c
    })
    .context("Failed to invoke `git add -A` on retry")?;
    if !retry.status.success() {
        bail!(
            "`git add -A` failed after shared-FS auto-heal retry: {}",
            String::from_utf8_lossy(&retry.stderr).trim()
        );
    }
    Ok(healed)
}

fn git_status_short_lines(project_root: &Path) -> Result<Vec<String>> {
    let out = git_cmd_in(project_root, true)
        .args(["status", "--short"])
        .output()
        .context("Failed to invoke `git status --short`")?;
    if !out.status.success() {
        bail!(
            "`git status --short` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .map(String::from)
        .collect())
}

fn git_has_staged_changes(project_root: &Path) -> Result<bool> {
    let out = git_cmd_in(project_root, true)
        .args(["diff", "--cached", "--name-only"])
        .output()
        .context("Failed to invoke `git diff --cached`")?;
    if !out.status.success() {
        bail!(
            "`git diff --cached` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(!String::from_utf8_lossy(&out.stdout).trim().is_empty())
}

fn git_current_branch(project_root: &Path) -> Option<String> {
    Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(project_root)
        .args(["symbolic-ref", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

fn git_has_local_identity(project_root: &Path) -> bool {
    let has_name = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(project_root)
        .args(["config", "user.name"])
        .output()
        .ok()
        .is_some_and(|o| {
            o.status.success() && !String::from_utf8_lossy(&o.stdout).trim().is_empty()
        });
    let has_email = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(project_root)
        .args(["config", "user.email"])
        .output()
        .ok()
        .is_some_and(|o| {
            o.status.success() && !String::from_utf8_lossy(&o.stdout).trim().is_empty()
        });
    has_name && has_email
}

fn git_commit_release(project_root: &Path, commit_msg: &str) -> Result<String> {
    let _ = ensure_shared_git_health(project_root);
    let id_pair = if !git_has_local_identity(project_root) {
        if let Some(pair) = extract_pyproject_first_author(project_root) {
            Some(pair)
        } else {
            bail!(
                "Git `user.name` / `user.email` is not configured and no `[project].authors` entry was found in `pyproject.toml`. Ask the user for author name and email."
            );
        }
    } else {
        None
    };

    let out = run_git_with_sharing_retry(|| {
        let mut cmd = git_cmd_in(project_root, false);
        if let Some((ref name, ref email)) = id_pair {
            cmd.arg("-c")
                .arg(format!("user.name={name}"))
                .arg("-c")
                .arg(format!("user.email={email}"));
        }
        cmd.args(["commit", "-m", commit_msg]);
        cmd
    })
    .context("Failed to invoke `git commit`")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        bail!(
            "`git commit -m \"{commit_msg}\"` failed: {}{}",
            stderr.trim(),
            if stderr.trim().is_empty() {
                stdout.trim()
            } else {
                ""
            }
        );
    }

    git_head_short_sha(project_root)
}

fn git_head_short_sha(project_root: &Path) -> Result<String> {
    let out = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(project_root)
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .context("Failed to read `git rev-parse --short HEAD`")?;
    if !out.status.success() {
        bail!("Failed to resolve Git HEAD commit hash");
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn git_push_release(project_root: &Path, remote_name: &str, branch: &str) -> Result<()> {
    let _ = ensure_shared_git_health(project_root);
    let out = Command::new("git")
        .arg("-C")
        .arg(project_root)
        .args(["push", "-u", remote_name, branch])
        .output()
        .context("Failed to invoke `git push`")?;
    if !out.status.success() {
        bail!(
            "`git push -u {remote_name} {branch}` failed:\n{}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

fn run_best_available_python_builder(project_root: &Path, uses_maturin: bool) -> Result<String> {
    let fallback_py = if cfg!(windows) { "python" } else { "python3" };
    let mut py_bins = crate::dist::discover_python_interpreters_fast(Some(project_root));
    if !py_bins.iter().any(|p| p == fallback_py) {
        py_bins.push(fallback_py.to_string());
    }

    let mut candidates: Vec<(String, Vec<&'static str>)> = Vec::new();
    if uses_maturin {
        candidates.push((
            "maturin".to_string(),
            vec!["build", "--release", "--out", "dist"],
        ));
        for py in &py_bins {
            candidates.push((
                py.clone(),
                vec!["-m", "maturin", "build", "--release", "--out", "dist"],
            ));
        }
        candidates.push(("uv".to_string(), vec!["build", "--out-dir", "dist"]));
    } else {
        candidates.push(("uv".to_string(), vec!["build", "--out-dir", "dist"]));
        candidates.push(("hatch".to_string(), vec!["build"]));
        for py in &py_bins {
            candidates.push((py.clone(), vec!["-m", "build", "--outdir", "dist"]));
        }
        for py in &py_bins {
            candidates.push((
                py.clone(),
                vec![
                    "-m",
                    "pip",
                    "wheel",
                    "--no-deps",
                    "--wheel-dir",
                    "dist",
                    ".",
                ],
            ));
        }
    };

    let mut last_err = String::new();
    for (program, args) in &candidates {
        let probe = Command::new(program)
            .args(args)
            .current_dir(project_root)
            .output();

        match probe {
            Ok(out) if out.status.success() => {
                let label = if args.first() == Some(&"-m") && args.len() >= 2 {
                    format!("{program} -m {}", args[1])
                } else {
                    program.clone()
                };
                return Ok(label);
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                // If `python -m build` or `python -m maturin` simply isn't installed (`No module named ...`), try next fallback!
                if stderr.contains("No module named") {
                    last_err = stderr.trim().to_string();
                    continue;
                }
                let stdout = String::from_utf8_lossy(&out.stdout);
                bail!(
                    "Package build via `{program} {}` failed:\n{}{}",
                    args.join(" "),
                    stderr,
                    if stderr.trim().is_empty() {
                        stdout.as_ref()
                    } else {
                        ""
                    }
                );
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                continue;
            }
            Err(e) => {
                last_err = e.to_string();
            }
        }
    }

    bail!(
        "No Python package builder ( `uv`, `hatch`, `python -m build`, or `pip wheel` ) was found in project `.venv` or PATH. Last error: {last_err}"
    )
}

fn discover_py_files_for_tidy(project_root: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut out = Vec::new();
    let root_clone = project_root.to_path_buf();
    let walker = WalkBuilder::new(project_root)
        .hidden(false)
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
            if name.starts_with("._") || name == ".DS_Store" {
                return false;
            }
            if entry.file_type().is_some_and(|ft| ft.is_dir()) {
                if name.starts_with('.')
                    || name.ends_with(".egg-info")
                    || IGNORED_DIRS.contains(&name)
                {
                    return false;
                }
                if entry.path().join("pyvenv.cfg").is_file() {
                    return false;
                }
            }
            true
        })
        .build();

    for entry in walker.flatten() {
        if entry.file_type().is_some_and(|ft| ft.is_file())
            && matches!(
                entry.path().extension().and_then(|e| e.to_str()),
                Some("py" | "pyi")
            )
            && let Ok(rel) = entry.path().strip_prefix(project_root)
        {
            out.push((entry.path().to_path_buf(), rel.to_path_buf()));
        }
    }
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out
}
