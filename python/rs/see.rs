use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::model::{
    ClassInfo, FunctionInfo, ModuleInfo, OmittedSpan, ProjectScanResult, SeeReport, SeeTargetItem,
    SourceSegment,
};
use crate::parser::extract_foldable_child_defs;

#[derive(Debug, Clone)]
pub struct ResolvedSeeBundle {
    pub report: SeeReport,
    /// File paths + line spans of matched targets so `-st` maps scripts, classes, and functions seamlessly.
    pub target_match_keys: Vec<TargetGraphSelector>,
}

#[derive(Debug, Clone)]
pub enum TargetGraphSelector {
    Script {
        file_path: String,
    },
    Class {
        file_path: String,
        class_prefix: String,
    },
    Callable {
        file_path: String,
        start_line: usize,
    },
}

#[derive(Debug, Clone)]
struct IndexedTarget {
    id: String,
    kind: &'static str,
    file_path: String,
    file_stem: String,
    module_name: String,
    /// Dotted symbol inside the module (e.g. `""` for script, `"OrderService"` for class, `"OrderService.login"` for method).
    symbol_path: String,
    short_name: String,
    lines: Option<[usize; 2]>,
    def_spans: Vec<[usize; 2]>,
    summary: Option<String>,
}

/// Resolves one or more `-s` / `--see` target selectors (comma-separated or multi-arg)
/// and extracts either folded current-level logic (`show_all = false`) or full raw source (`show_all = true`).
pub fn build_see_bundle(
    scan: &ProjectScanResult,
    raw_queries: &[String],
    show_all: bool,
) -> Result<ResolvedSeeBundle> {
    let queries: Vec<String> = raw_queries
        .iter()
        .flat_map(|q| q.split(','))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    if queries.is_empty() {
        bail!(
            "`-s` / `--see` requires at least one target name ( e.g. `main.py`, `func_name`, `Class.method` )"
        );
    }

    let index = build_selectable_index(scan);
    let project_root = Path::new(&scan.project_root);

    let mut seen_keys = HashSet::new();
    let mut items = Vec::new();
    let mut target_match_keys = Vec::new();

    for query in &queries {
        let matched = resolve_single_query(query, &scan.project_root, &index)?;
        let dedup_key = (matched.file_path.clone(), matched.kind, matched.lines);
        if !seen_keys.insert(dedup_key) {
            continue;
        }

        match matched.kind {
            "script" => {
                target_match_keys.push(TargetGraphSelector::Script {
                    file_path: matched.file_path.clone(),
                });
            }
            "class" => {
                target_match_keys.push(TargetGraphSelector::Class {
                    file_path: matched.file_path.clone(),
                    class_prefix: matched.symbol_path.clone(),
                });
            }
            _ => {
                if !matched.def_spans.is_empty() {
                    for span in &matched.def_spans {
                        target_match_keys.push(TargetGraphSelector::Callable {
                            file_path: matched.file_path.clone(),
                            start_line: span[0],
                        });
                    }
                } else if let Some(lines) = matched.lines {
                    target_match_keys.push(TargetGraphSelector::Callable {
                        file_path: matched.file_path.clone(),
                        start_line: lines[0],
                    });
                }
            }
        }

        let item = slice_target_source(project_root, matched, show_all)?;
        items.push(item);
    }

    Ok(ResolvedSeeBundle {
        report: SeeReport {
            project_root: scan.project_root.clone(),
            show_all,
            targets: items,
        },
        target_match_keys,
    })
}

fn build_selectable_index(scan: &ProjectScanResult) -> Vec<IndexedTarget> {
    // Detect if two distinct files share the same `module_name` (monorepo tutorial duplicates).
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
            let mod_duplicated = mod_name_counts.get(&m.module_name).copied().unwrap_or(0) > 1;
            let mod_id_prefix = if sibling_py_exists {
                format!(
                    "{}_pyi",
                    m.file_path
                        .strip_suffix(".pyi")
                        .unwrap_or(&m.file_path)
                        .replace('/', ".")
                )
            } else if mod_duplicated {
                m.file_path
                    .strip_suffix(".py")
                    .or_else(|| m.file_path.strip_suffix(".pyi"))
                    .unwrap_or(&m.file_path)
                    .replace('/', ".")
            } else {
                m.module_name.clone()
            };

            let file_name = Path::new(&m.file_path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(&m.file_path);
            let file_stem = Path::new(&m.file_path)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(file_name)
                .to_string();

            // 1. Script / Module entry
            out.push(IndexedTarget {
                id: m.file_path.clone(),
                kind: "script",
                file_path: m.file_path.clone(),
                file_stem: file_stem.clone(),
                module_name: m.module_name.clone(),
                symbol_path: String::new(),
                short_name: file_name.to_string(),
                lines: None,
                def_spans: Vec::new(),
                summary: m.docstring.clone(),
            });

            // 2. Top-level functions
            index_module_functions(m, &mod_id_prefix, &file_stem, &mut out);

            // 3. Classes & Nested Classes & Methods
            for cls in &m.classes {
                index_class_recursive(cls, m, &mod_id_prefix, &file_stem, "", &mut out);
            }
        }
    }

    out
}

fn push_or_merge_indexed_target(out: &mut Vec<IndexedTarget>, cand: IndexedTarget) {
    if let Some(existing) = out
        .iter_mut()
        .find(|it| it.file_path == cand.file_path && it.id == cand.id && it.kind == cand.kind)
    {
        if let (Some([es, ee]), Some([cs, ce])) = (existing.lines, cand.lines) {
            existing.lines = Some([es.min(cs), ee.max(ce)]);
        } else if existing.lines.is_none() {
            existing.lines = cand.lines;
        }
        for sp in cand.def_spans {
            if !existing.def_spans.contains(&sp) {
                existing.def_spans.push(sp);
            }
        }
        if existing.summary.is_none() && cand.summary.is_some() {
            existing.summary = cand.summary;
        }
        return;
    }
    out.push(cand);
}

fn index_module_functions(
    m: &ModuleInfo,
    mod_id_prefix: &str,
    file_stem: &str,
    out: &mut Vec<IndexedTarget>,
) {
    for fn_info in &m.functions {
        push_or_merge_indexed_target(
            out,
            IndexedTarget {
                id: format!("{mod_id_prefix}.{}", fn_info.name),
                kind: "function",
                file_path: m.file_path.clone(),
                file_stem: file_stem.to_string(),
                module_name: m.module_name.clone(),
                symbol_path: fn_info.name.clone(),
                short_name: fn_info.name.clone(),
                lines: Some(fn_info.lines),
                def_spans: vec![fn_info.lines],
                summary: fn_info.docstring.clone(),
            },
        );
    }
}

fn index_class_recursive(
    cls: &ClassInfo,
    m: &ModuleInfo,
    mod_id_prefix: &str,
    file_stem: &str,
    parent_cls_path: &str,
    out: &mut Vec<IndexedTarget>,
) {
    let cls_path = if parent_cls_path.is_empty() {
        cls.name.clone()
    } else {
        format!("{parent_cls_path}.{}", cls.name)
    };

    push_or_merge_indexed_target(
        out,
        IndexedTarget {
            id: format!("{mod_id_prefix}.{cls_path}"),
            kind: "class",
            file_path: m.file_path.clone(),
            file_stem: file_stem.to_string(),
            module_name: m.module_name.clone(),
            symbol_path: cls_path.clone(),
            short_name: cls.name.clone(),
            lines: Some(cls.lines),
            def_spans: vec![cls.lines],
            summary: cls.docstring.clone(),
        },
    );

    for method in &cls.methods {
        index_method(method, m, mod_id_prefix, file_stem, &cls_path, out);
    }

    for nested in &cls.nested_classes {
        index_class_recursive(nested, m, mod_id_prefix, file_stem, &cls_path, out);
    }
}

fn index_method(
    method: &FunctionInfo,
    m: &ModuleInfo,
    mod_id_prefix: &str,
    file_stem: &str,
    cls_path: &str,
    out: &mut Vec<IndexedTarget>,
) {
    let sym = format!("{cls_path}.{}", method.name);
    push_or_merge_indexed_target(
        out,
        IndexedTarget {
            id: format!("{mod_id_prefix}.{sym}"),
            kind: "method",
            file_path: m.file_path.clone(),
            file_stem: file_stem.to_string(),
            module_name: m.module_name.clone(),
            symbol_path: sym,
            short_name: method.name.clone(),
            lines: Some(method.lines),
            def_spans: vec![method.lines],
            summary: method.docstring.clone(),
        },
    );
}

fn resolve_single_query<'a>(
    raw_query: &str,
    project_root: &str,
    index: &'a [IndexedTarget],
) -> Result<&'a IndexedTarget> {
    let q = raw_query.trim().trim_start_matches("./").replace('\\', "/");

    // 0. Colon syntax `path/to/file.py:Symbol.method` or `file.py:func` ( preserving Windows `C:/...` drive prefix )
    if let Some((file_part, sym_part)) = crate::lang::split_target_file_and_symbol(&q) {
        let fp_rel = crate::lang::relativize_selector_path_to_root(file_part, project_root);
        let fp = fp_rel.as_str();
        let sp = sym_part.trim();
        let file_matches: Vec<&IndexedTarget> = index
            .iter()
            .filter(|it| {
                it.kind != "script"
                    && (it.file_path == fp
                        || it.file_path.ends_with(&format!("/{fp}"))
                        || it.file_stem == fp.trim_end_matches(".py").trim_end_matches(".pyi")
                        || it.module_name == fp)
            })
            .collect();
        let exact_sp: Vec<&IndexedTarget> = file_matches
            .iter()
            .copied()
            .filter(|it| it.symbol_path == sp)
            .collect();
        if !exact_sp.is_empty() {
            return pick_unique_or_report(raw_query, exact_sp, index);
        }
        let suffix_sp: Vec<&IndexedTarget> = file_matches
            .iter()
            .copied()
            .filter(|it| dotted_ends_with(&it.symbol_path, sp))
            .collect();
        return pick_unique_or_report(raw_query, suffix_sp, index);
    }

    let q_rel = crate::lang::relativize_selector_path_to_root(&q, project_root);

    // 1. Explicit `.py` / `.pyi` script path query (e.g. `main.py`, `types.pyi`, `ata_server_core/config.py`)
    if q_rel.ends_with(".py") || q_rel.ends_with(".pyi") {
        let exact_script: Vec<&IndexedTarget> = index
            .iter()
            .filter(|it| it.kind == "script" && it.file_path == q_rel)
            .collect();
        if exact_script.len() == 1 {
            return Ok(exact_script[0]);
        }
        let suffix_script: Vec<&IndexedTarget> = index
            .iter()
            .filter(|it| {
                it.kind == "script"
                    && (it.file_path == q_rel || it.file_path.ends_with(&format!("/{q_rel}")))
            })
            .collect();
        return pick_unique_or_report(raw_query, suffix_script, index);
    }

    // Normalize `dir/file.func` or `pkg/mod.py.func` into dotted path if `/` was used without `.py` / `.pyi`
    let q_dotted = q_rel
        .replace(".py.", ".")
        .replace(".pyi.", ".")
        .replace('/', ".");

    // Tier 1: Exact canonical `id` or exact `module_name` (for scripts)
    let tier1: Vec<&IndexedTarget> = index
        .iter()
        .filter(|it| {
            it.id == q_dotted
                || (it.kind == "script" && it.module_name == q_dotted && q_dotted.contains('.'))
        })
        .collect();
    if tier1.len() == 1 {
        return Ok(tier1[0]);
    }
    if tier1.len() > 1 {
        let non_script: Vec<&IndexedTarget> = tier1
            .iter()
            .copied()
            .filter(|it| it.kind != "script" && it.id == q_dotted)
            .collect();
        if non_script.len() == 1 {
            return Ok(non_script[0]);
        }
        return pick_unique_or_report(raw_query, tier1, index);
    }

    // Tier 2: Exact symbol match (callable/class preferred when bare name collides with a script stem,
    // OR exact `<file_stem>.<symbol_path>` match like `route.create_order` / `Process.login`)
    let tier2_symbol: Vec<&IndexedTarget> = index
        .iter()
        .filter(|it| {
            it.kind != "script"
                && (it.symbol_path == q_dotted
                    || format!("{}.{}", it.file_stem, it.symbol_path) == q_dotted
                    || dotted_ends_with(&it.id, &q_dotted))
        })
        .collect();
    if tier2_symbol.len() == 1 {
        return Ok(tier2_symbol[0]);
    }
    if tier2_symbol.len() > 1 {
        // Check if narrowing to exact `symbol_path == q_dotted` yields 1 unique item? No, if 2 modules define `validate`, both have `symbol_path == "validate"` -> must report ambiguity!
        return pick_unique_or_report(raw_query, tier2_symbol, index);
    }

    // Tier 3: Bare module / script stem match (e.g. `ah -s config <PATH>` when no function/class is named `config`)
    let tier3_script: Vec<&IndexedTarget> = index
        .iter()
        .filter(|it| {
            it.kind == "script"
                && (it.module_name == q_dotted
                    || it.file_stem == q_dotted
                    || dotted_ends_with(&it.module_name, &q_dotted))
        })
        .collect();
    pick_unique_or_report(raw_query, tier3_script, index)
}

fn dotted_ends_with(haystack: &str, suffix: &str) -> bool {
    if haystack == suffix {
        return true;
    }
    if haystack.len() > suffix.len() && haystack.ends_with(suffix) {
        let boundary_byte = haystack.as_bytes()[haystack.len() - suffix.len() - 1];
        return boundary_byte == b'.';
    }
    false
}

fn pick_unique_or_report<'a>(
    raw_query: &str,
    mut cands: Vec<&'a IndexedTarget>,
    all_index: &'a [IndexedTarget],
) -> Result<&'a IndexedTarget> {
    // Deduplicate identical `(file_path, kind, lines)` pointers if any
    cands.sort_by(|a, b| a.id.cmp(&b.id).then(a.lines.cmp(&b.lines)));
    cands.dedup_by(|a, b| a.file_path == b.file_path && a.kind == b.kind && a.lines == b.lines);

    if cands.len() == 1 {
        return Ok(cands[0]);
    }
    if cands.len() > 1 {
        let mut msg = format!(
            "Ambiguous target `{raw_query}` matches {} objects; specify a qualified name:\n",
            cands.len()
        );
        for (i, c) in cands.iter().take(15).enumerate() {
            let loc = match c.lines {
                Some([s, e]) => format!("{}:{s}-{e}", c.file_path),
                None => c.file_path.clone(),
            };
            msg.push_str(&format!("  {}. {} [{}] ({loc})\n", i + 1, c.id, c.kind));
        }
        if cands.len() > 15 {
            msg.push_str(&format!("  ... and {} more\n", cands.len() - 15));
        }
        bail!("{}", msg.trim_end());
    }

    // 0 matches -> suggest close case-insensitive substring or trailing-symbol matches
    let lower_q = raw_query.to_lowercase();
    let tail_q = lower_q.rsplit(['.', ':', '/']).next().unwrap_or(&lower_q);
    let mut suggestions = BTreeSet::new();
    for it in all_index {
        let short_low = it.short_name.to_lowercase();
        let id_low = it.id.to_lowercase();
        if short_low.contains(&lower_q)
            || id_low.contains(&lower_q)
            || (tail_q.len() >= 3 && short_low.contains(tail_q))
        {
            let label = if it.kind == "script" {
                it.file_path.clone()
            } else {
                it.id.clone()
            };
            suggestions.insert(label);
            if suggestions.len() >= 6 {
                break;
            }
        }
    }

    if suggestions.is_empty() {
        bail!("Target `{raw_query}` not found in project");
    } else {
        let list: Vec<String> = suggestions.into_iter().collect();
        bail!(
            "Target `{raw_query}` not found in project. Similar targets: {}",
            list.join(", ")
        );
    }
}

fn slice_target_source(
    project_root: &Path,
    target: &IndexedTarget,
    show_all: bool,
) -> Result<SeeTargetItem> {
    let full_path = project_root.join(&target.file_path);
    let bytes = fs::read(&full_path)
        .with_context(|| format!("Failed to read source file {}", full_path.display()))?;
    let source = String::from_utf8_lossy(&bytes);
    let all_lines: Vec<&str> = source.lines().collect();
    let total_lines = all_lines.len();

    if total_lines == 0 {
        return Ok(SeeTargetItem {
            id: target.id.clone(),
            kind: target.kind.to_string(),
            file_path: target.file_path.clone(),
            lines: [1, 1],
            folded: false,
            summary: target.summary.clone(),
            rendered_source: String::new(),
            segments: Vec::new(),
            omitted: Vec::new(),
        });
    }

    let [start_line, end_line] = match target.lines {
        Some([s, e]) => [s.clamp(1, total_lines), e.clamp(1, total_lines)],
        None => [1, total_lines],
    };

    let raw_child_spans = if show_all {
        Vec::new()
    } else if target.def_spans.len() > 1 {
        let mut combined = Vec::new();
        for &[ds, de] in &target.def_spans {
            let clamped = [ds.clamp(1, total_lines), de.clamp(1, total_lines)];
            for item in extract_foldable_child_defs(&source, target.kind, clamped)? {
                if !combined.contains(&item) {
                    combined.push(item);
                }
            }
        }
        combined.sort_by_key(|s| (s.0, s.1));
        combined
    } else {
        extract_foldable_child_defs(&source, target.kind, [start_line, end_line])?
    };

    // Filter child spans strictly inside `[start_line, end_line]`
    let child_spans: Vec<(usize, usize, String)> = raw_child_spans
        .into_iter()
        .filter(|(s, e, _)| *s >= start_line && *e <= end_line && *s <= *e)
        .collect();

    if show_all || child_spans.is_empty() {
        let slice_text = all_lines[start_line - 1..end_line].join("\n");
        return Ok(SeeTargetItem {
            id: target.id.clone(),
            kind: target.kind.to_string(),
            file_path: target.file_path.clone(),
            lines: [start_line, end_line],
            folded: false,
            summary: target.summary.clone(),
            rendered_source: slice_text.clone(),
            segments: vec![SourceSegment {
                lines: [start_line, end_line],
                code: slice_text,
            }],
            omitted: Vec::new(),
        });
    }

    // Merge consecutive child `def`/`class` spans that have ONLY blank/whitespace lines between them.
    let mut merged: Vec<(usize, usize, Vec<String>)> = Vec::new();
    for (s, e, label) in child_spans {
        if let Some(last) = merged.last_mut() {
            // Handle overlapping spans or spans separated strictly by blank lines
            if s <= last.1 + 1
                || all_lines[last.1..s - 1]
                    .iter()
                    .all(|line| line.trim().is_empty())
            {
                last.1 = last.1.max(e);
                last.2.push(label);
                continue;
            }
        }
        merged.push((s, e, vec![label]));
    }

    let mut segments = Vec::new();
    let mut omitted = Vec::new();
    let mut rendered_parts = Vec::new();
    let mut cursor = start_line;

    for (om_start, om_end, symbols) in merged {
        if cursor < om_start {
            let seg_lines = &all_lines[cursor - 1..om_start - 1];
            // Only emit a visible segment if it contains at least one non-blank character,
            // or preserve exact spacing cleanly around omission markers.
            if seg_lines.iter().any(|l| !l.trim().is_empty()) {
                let code = seg_lines.join("\n");
                rendered_parts.push(code.clone());
                segments.push(SourceSegment {
                    lines: [cursor, om_start - 1],
                    code,
                });
            }
        }

        // Match indentation of the first omitted line so omission comment aligns inside classes/functions
        let first_line_str = all_lines.get(om_start - 1).copied().unwrap_or("");
        let indent_len = first_line_str.len() - first_line_str.trim_start().len();
        let pad = &first_line_str[..indent_len];

        let preview = format_omitted_symbols_preview(&symbols);
        rendered_parts.push(format!(
            "{pad}# ... [omitted L{om_start}-{om_end}: {preview}] ..."
        ));

        omitted.push(OmittedSpan {
            lines: [om_start, om_end],
            symbols,
        });

        cursor = om_end + 1;
    }

    if cursor <= end_line {
        let seg_lines = &all_lines[cursor - 1..end_line];
        if seg_lines.iter().any(|l| !l.trim().is_empty()) {
            let code = seg_lines.join("\n");
            rendered_parts.push(code.clone());
            segments.push(SourceSegment {
                lines: [cursor, end_line],
                code,
            });
        }
    }

    let rendered_source = rendered_parts.join("\n");

    Ok(SeeTargetItem {
        id: target.id.clone(),
        kind: target.kind.to_string(),
        file_path: target.file_path.clone(),
        lines: [start_line, end_line],
        folded: true,
        summary: target.summary.clone(),
        rendered_source,
        segments,
        omitted,
    })
}

fn format_omitted_symbols_preview(symbols: &[String]) -> String {
    const MAX_PREVIEW: usize = 6;
    if symbols.len() <= MAX_PREVIEW {
        symbols.join(", ")
    } else {
        format!(
            "{}, ... ( total {} defs )",
            symbols[..MAX_PREVIEW].join(", "),
            symbols.len()
        )
    }
}
