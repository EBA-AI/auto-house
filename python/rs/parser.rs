use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context, Result, bail};
use tree_sitter::{Node, Parser};

use crate::model::{
    ClassInfo, FunctionCallScope, FunctionInfo, ParsedFileData, RawCallSite, RawImport,
    VariableInfo,
};

/// Strict maximum character length (Unicode scalar values, matching Python `len()`) for `ah("...")`.
pub const AH_MAX_SUMMARY_CHARS: usize = 60;

/// Tracks valid ways `ah` from `auto_house` (or legacy `auto_handle_py`) can be referenced in the current file.
/// When `uses_runtime_whl` is `true` (explicit `from auto_house import ah` / `import auto_house`),
/// the parser runs strictly on the `O(1)` direct AST-child fast path and skips comment-trivia fallback scanning.
pub(crate) struct AhMatcher {
    direct_names: HashSet<String>,
    module_prefixes: HashSet<String>,
    pub(crate) uses_runtime_whl: bool,
}

fn is_autohouse_runtime_module(mod_name: &str) -> bool {
    mod_name == "auto_house"
        || mod_name.starts_with("auto_house.")
        || mod_name == "auto_handle_py"
        || mod_name.starts_with("auto_handle_py.")
}

impl AhMatcher {
    pub(crate) fn from_imports(imports: &[RawImport]) -> Self {
        let mut direct_names = HashSet::new();
        let mut module_prefixes = HashSet::new();
        let mut explicitly_imported = false;
        let mut bare_ah_shadowed = false;

        for imp in imports {
            let mod_name = imp.module.as_deref().unwrap_or("");
            if imp.level == 0 && is_autohouse_runtime_module(mod_name) {
                match imp.symbol.as_deref() {
                    Some("ah") => {
                        explicitly_imported = true;
                        let bound = imp.alias.as_deref().unwrap_or("ah");
                        direct_names.insert(bound.to_string());
                    }
                    Some("*") => {
                        explicitly_imported = true;
                        direct_names.insert("ah".to_string());
                    }
                    None if mod_name == "auto_house" || mod_name == "auto_handle_py" => {
                        explicitly_imported = true;
                        let bound = imp.alias.as_deref().unwrap_or(mod_name);
                        module_prefixes.insert(bound.to_string());
                    }
                    _ => {}
                }
            } else {
                // Check if another import explicitly binds the identifier `ah`
                let bound = if let Some(alias) = &imp.alias {
                    Some(alias.as_str())
                } else if let Some(sym) = &imp.symbol {
                    Some(sym.as_str())
                } else {
                    imp.module.as_deref()
                };
                if bound == Some("ah") {
                    bare_ah_shadowed = true;
                }
            }
        }

        if !explicitly_imported && !bare_ah_shadowed {
            direct_names.insert("ah".to_string());
        }

        Self {
            direct_names,
            module_prefixes,
            uses_runtime_whl: explicitly_imported,
        }
    }

    pub(crate) fn is_ah_callee(&self, node: Node, source: &str) -> bool {
        match node.kind() {
            "identifier" => self.direct_names.contains(source[node.byte_range()].trim()),
            "attribute" => {
                let obj = node.child_by_field_name("object");
                let attr = node.child_by_field_name("attribute");
                if let (Some(o), Some(a)) = (obj, attr) {
                    source[a.byte_range()].trim() == "ah"
                        && self.module_prefixes.contains(source[o.byte_range()].trim())
                } else {
                    false
                }
            }
            _ => false,
        }
    }
}

/// Parses a single Python source string into language-level structural elements.
/// Comments/docstrings are extracted ONLY from `@ah("...")`, `Annotated[..., ah("...")]`,
/// and module-level `ah("...")` (no fallback to `"""..."""` or `#`), enforcing `<= 60` chars and single-line.
pub fn parse_python_source(source: &str) -> Result<ParsedFileData> {
    let (tree, normalized) = parse_tree_for_analysis(source)?;
    let active_source = normalized.as_deref().unwrap_or(source);

    let root = tree.root_node();

    let mut data = ParsedFileData::default();

    // Collect all imports anywhere in the file (tracking `if TYPE_CHECKING:` context).
    collect_all_imports(root, active_source, false, &mut data.raw_imports);

    let matcher = AhMatcher::from_imports(&data.raw_imports);

    // Validate every `ah(...)` invocation anywhere in the AST so even parameter or local `ah(...)`
    // annotations strictly obey the 60-character single-line contract.
    validate_all_ah_calls_in_tree(root, active_source, &matcher)?;

    // Walk top-level statements of the module.
    collect_module_statements(root, active_source, &matcher, true, &mut data)?;

    // Tier-1 `.whl` Fast Path vs Tier-2 Zero-Dependency Comment Fallback:
    // Files importing `auto_house` (`matcher.uses_runtime_whl == true`) skip comment-trivia scanning completely.
    // Only legacy/external files without `auto_house` imports fall back to `# @ah: <summary>` comment scanning.
    if !matcher.uses_runtime_whl && active_source.contains("@ah:") {
        apply_legacy_comment_ah_fallbacks(root, active_source, &mut data)?;
    }

    // Collect static call sites and local type bindings for `-t` / `--tree` call-flow analysis.
    collect_file_call_scopes(root, active_source, &matcher, &mut data);

    Ok(data)
}

/// Secondary comment-trivia fallback pass executed ONLY for legacy/external files that do NOT import `auto_house`.
/// Validates `# @ah: <summary>` comments against the single-line `<= 60`-char contract and binds them to
/// adjacent module headers, classes, functions, methods, or variables lacking first-class `@ah("...")` AST nodes.
fn apply_legacy_comment_ah_fallbacks(
    root: Node,
    source: &str,
    data: &mut ParsedFileData,
) -> Result<()> {
    let lines_vec: Vec<&str> = source.lines().collect();
    let mut standalone_by_line: BTreeMap<usize, String> = BTreeMap::new();
    let mut inline_by_line: HashMap<usize, String> = HashMap::new();
    let mut all_comment_lines: HashSet<usize> = HashSet::new();

    let mut comment_ranges = Vec::new();
    collect_comment_byte_ranges(root, &mut comment_ranges);
    comment_ranges.sort_by_key(|r| r.0);

    for (c_start, c_end) in comment_ranges {
        let raw_comment = source[c_start..c_end].trim();
        let line_idx = source[..c_start].bytes().filter(|&b| b == b'\n').count();
        let line_no = line_idx + 1;
        let line_str = lines_vec.get(line_idx).copied().unwrap_or("");
        let col_byte = c_start.saturating_sub(
            source[..c_start]
                .rfind('\n')
                .map(|p| p + 1)
                .unwrap_or(0),
        );
        let is_standalone = line_str
            .get(..col_byte)
            .is_some_and(|prefix| prefix.trim().is_empty());
        if is_standalone {
            all_comment_lines.insert(line_no);
        }

        let Some(body) = raw_comment.strip_prefix('#') else {
            continue;
        };
        let Some(after_tag) = body.trim_start().strip_prefix("@ah:") else {
            continue;
        };

        let mut summary_slice = after_tag.trim();
        let mut ignore_len = false;
        if let Some(idx) = summary_slice.to_ascii_lowercase().rfind("# ah: ignore") {
            ignore_len = true;
            summary_slice = summary_slice[..idx].trim();
        }

        if summary_slice.is_empty() {
            bail!("line {line_no}: `# @ah:` summary cannot be empty");
        }
        let char_count = summary_slice.chars().count();
        if !ignore_len && char_count > AH_MAX_SUMMARY_CHARS {
            bail!(
                "line {line_no}: `# @ah:` summary exceeds {} characters (got {} chars): {:?}",
                AH_MAX_SUMMARY_CHARS,
                char_count,
                summary_slice
            );
        }

        if is_standalone {
            standalone_by_line.insert(line_no, summary_slice.to_string());
        } else {
            inline_by_line.insert(line_no, summary_slice.to_string());
        }
    }

    if standalone_by_line.is_empty() && inline_by_line.is_empty() {
        return Ok(());
    }

    let take_preceding = |decl_line: usize,
                          standalone: &mut BTreeMap<usize, String>,
                          comment_rows: &HashSet<usize>|
     -> Option<String> {
        let mut probe = decl_line.checked_sub(1)?;
        while probe >= 1 && comment_rows.contains(&probe) {
            if let Some(found) = standalone.remove(&probe) {
                return Some(found);
            }
            let Some(prev) = probe.checked_sub(1) else {
                break;
            };
            probe = prev;
        }
        None
    };

    fn bind_vars_comments(
        vars: &mut [VariableInfo],
        inline_by_line: &HashMap<usize, String>,
        standalone_by_line: &mut BTreeMap<usize, String>,
        all_comment_lines: &HashSet<usize>,
        take_preceding: &dyn Fn(usize, &mut BTreeMap<usize, String>, &HashSet<usize>) -> Option<String>,
    ) {
        for v in vars {
            if v.comment.is_some() {
                continue;
            }
            if let Some(inl) = inline_by_line.get(&v.line) {
                v.comment = Some(inl.clone());
            } else if let Some(prec) = take_preceding(v.line, standalone_by_line, all_comment_lines)
            {
                v.comment = Some(prec);
            }
        }
    }

    fn bind_class_comments(
        cls: &mut ClassInfo,
        inline_by_line: &HashMap<usize, String>,
        standalone_by_line: &mut BTreeMap<usize, String>,
        all_comment_lines: &HashSet<usize>,
        take_preceding: &dyn Fn(usize, &mut BTreeMap<usize, String>, &HashSet<usize>) -> Option<String>,
    ) {
        if cls.docstring.is_none() {
            cls.docstring = take_preceding(cls.lines[0], standalone_by_line, all_comment_lines);
        }
        bind_vars_comments(
            &mut cls.class_attributes,
            inline_by_line,
            standalone_by_line,
            all_comment_lines,
            take_preceding,
        );
        for attr in &mut cls.instance_attributes {
            if attr.comment.is_none()
                && let Some(inl) = inline_by_line.get(&attr.line)
            {
                attr.comment = Some(inl.clone());
            }
        }
        for m in &mut cls.methods {
            if m.docstring.is_none() {
                m.docstring = take_preceding(m.lines[0], standalone_by_line, all_comment_lines);
            }
        }
        for sub in &mut cls.nested_classes {
            bind_class_comments(
                sub,
                inline_by_line,
                standalone_by_line,
                all_comment_lines,
                take_preceding,
            );
        }
    }

    bind_vars_comments(
        &mut data.variables,
        &inline_by_line,
        &mut standalone_by_line,
        &all_comment_lines,
        &take_preceding,
    );
    for f in &mut data.functions {
        if f.docstring.is_none() {
            f.docstring = take_preceding(f.lines[0], &mut standalone_by_line, &all_comment_lines);
        }
    }
    for cls in &mut data.classes {
        bind_class_comments(
            cls,
            &inline_by_line,
            &mut standalone_by_line,
            &all_comment_lines,
            &take_preceding,
        );
    }

    if data.docstring.is_none() {
        let first_symbol_line = data
            .variables
            .iter()
            .map(|v| v.line)
            .chain(data.functions.iter().map(|f| f.lines[0]))
            .chain(data.classes.iter().map(|c| c.lines[0]))
            .min()
            .unwrap_or(usize::MAX);
        if let Some((&top_ln, _)) = standalone_by_line.iter().next()
            && top_ln < first_symbol_line
        {
            data.docstring = standalone_by_line.remove(&top_ln);
        }
    }

    Ok(())
}

/// Parses Python source with `tree-sitter-python`, applying the line-preserving PEP 448
/// tuple-splat parenthesization recovery only on the `has_error()` slow path.
pub(crate) fn parse_tree_for_analysis(source: &str) -> Result<(tree_sitter::Tree, Option<String>)> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_python::LANGUAGE.into())
        .context("Failed to load tree-sitter-python grammar")?;

    let tree = parser
        .parse(source, None)
        .context("tree-sitter failed to parse Python source")?;

    if tree.root_node().has_error()
        && let Some(normalized) = parenthesize_unparenthesized_tuple_splats(source)
        && let Some(retry_tree) = parser.parse(&normalized, None)
        && (!retry_tree.root_node().has_error()
            || count_error_nodes(retry_tree.root_node()) < count_error_nodes(tree.root_node())
            || top_level_error_bytes(retry_tree.root_node())
                < top_level_error_bytes(tree.root_node()))
    {
        return Ok((retry_tree, Some(normalized)));
    }

    Ok((tree, None))
}

/// Returns source code of `node` with all descendant `# comment` tokens removed
/// and consecutive whitespace/newlines collapsed to single spaces.
pub(crate) fn clean_code_slice(node: Node, source: &str) -> String {
    let mut comment_ranges = Vec::new();
    collect_comment_byte_ranges(node, &mut comment_ranges);
    comment_ranges.sort_by_key(|r| r.0);

    let start = node.start_byte();
    let end = node.end_byte();
    let mut buf = String::with_capacity(end.saturating_sub(start));
    let mut pos = start;

    for (c_start, c_end) in comment_ranges {
        if c_start > pos && c_start <= end {
            buf.push_str(&source[pos..c_start]);
        }
        pos = pos.max(c_end.min(end));
    }
    if pos < end {
        buf.push_str(&source[pos..end]);
    }

    collapse_whitespace(&buf)
}

pub(crate) fn collect_comment_byte_ranges(node: Node, ranges: &mut Vec<(usize, usize)>) {
    let mut stack = vec![node];
    while let Some(curr) = stack.pop() {
        if curr.kind() == "comment" {
            ranges.push((curr.start_byte(), curr.end_byte()));
        } else {
            let mut cursor = curr.walk();
            for child in curr.children(&mut cursor) {
                stack.push(child);
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ParenFrame {
    open: char,
    is_call_like: bool,
    comma_count: usize,
    has_equals: bool,
}

/// Quote-aware whitespace normalizer that preserves string literal contents verbatim
/// while collapsing code whitespace and removing redundant multi-line trailing commas
/// (preserving 1-element tuple trailing commas like `(0,)`).
pub(crate) fn collapse_whitespace(s: &str) -> String {
    let trimmed = s.trim();
    let bytes = trimmed.as_bytes();
    let mut out = String::with_capacity(trimmed.len());
    let mut prev_ws = false;
    let mut frames: Vec<ParenFrame> = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];

        // Preserve Python string literals (`'''...'''`, `"""..."""`, `'...'`, `"..."`) verbatim
        // (only replacing raw embedded CR/LF with `\n` or single space if multiline signature).
        if b == b'\'' || b == b'"' {
            if prev_ws && !out.is_empty() && !out.ends_with(['(', '[', '{', ' ']) {
                out.push(' ');
            }
            prev_ws = false;

            let quote = b;
            let is_triple = i + 2 < bytes.len() && bytes[i + 1] == quote && bytes[i + 2] == quote;
            if is_triple {
                out.push(quote as char);
                out.push(quote as char);
                out.push(quote as char);
                i += 3;
                while i < bytes.len() {
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        let ch1 = trimmed[i..].chars().next().unwrap();
                        out.push(ch1);
                        i += ch1.len_utf8();
                        if i < bytes.len() {
                            let ch2 = trimmed[i..].chars().next().unwrap();
                            if matches!(ch2, '\r' | '\n') {
                                out.push(' ');
                            } else {
                                out.push(ch2);
                            }
                            i += ch2.len_utf8();
                        }
                        continue;
                    }
                    if i + 2 < bytes.len()
                        && bytes[i] == quote
                        && bytes[i + 1] == quote
                        && bytes[i + 2] == quote
                    {
                        out.push(quote as char);
                        out.push(quote as char);
                        out.push(quote as char);
                        i += 3;
                        break;
                    }
                    let ch = trimmed[i..].chars().next().unwrap();
                    if matches!(ch, '\r' | '\n') {
                        out.push_str("\\n");
                    } else {
                        out.push(ch);
                    }
                    i += ch.len_utf8();
                }
            } else {
                out.push(quote as char);
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        let ch1 = trimmed[i..].chars().next().unwrap();
                        out.push(ch1);
                        i += ch1.len_utf8();
                        if i < bytes.len() {
                            let ch2 = trimmed[i..].chars().next().unwrap();
                            if !matches!(ch2, '\r' | '\n') {
                                out.push(ch2);
                            }
                            i += ch2.len_utf8();
                        }
                        continue;
                    }
                    if bytes[i] == quote {
                        out.push(quote as char);
                        i += 1;
                        break;
                    }
                    let ch = trimmed[i..].chars().next().unwrap();
                    if matches!(ch, '\r' | '\n') {
                        out.push(' ');
                    } else {
                        out.push(ch);
                    }
                    i += ch.len_utf8();
                }
            }
            continue;
        }

        let ch = trimmed[i..].chars().next().unwrap();
        i += ch.len_utf8();

        if ch.is_whitespace() {
            prev_ws = true;
            continue;
        }

        if prev_ws
            && !out.is_empty()
            && !matches!(ch, ')' | ']' | '}' | ',')
            && !out.ends_with(['(', '[', '{', ' '])
        {
            out.push(' ');
        }
        prev_ws = false;

        match ch {
            '(' | '[' | '{' => {
                let last_non_ws = out.chars().rev().find(|c| !c.is_whitespace());
                let is_call_like = ch == '('
                    && last_non_ws
                        .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | ')' | ']' | '}'));
                frames.push(ParenFrame {
                    open: ch,
                    is_call_like,
                    comma_count: 0,
                    has_equals: false,
                });
                out.push(ch);
            }
            ',' => {
                if let Some(top) = frames.last_mut() {
                    top.comma_count += 1;
                }
                out.push(',');
            }
            '=' => {
                let prev_ch = out.chars().last();
                let next_ch = trimmed[i..].chars().next();
                let is_comparison =
                    matches!(prev_ch, Some('=' | '!' | '<' | '>' | ':')) || next_ch == Some('=');
                if !is_comparison && let Some(top) = frames.last_mut() {
                    top.has_equals = true;
                }
                out.push('=');
            }
            ']' | '}' => {
                let _ = frames.pop();
                if out.ends_with(',') {
                    out.pop();
                }
                out.push(ch);
            }
            ')' => {
                let frame = frames.pop();
                if out.ends_with(',') {
                    let keep_one_tuple_comma = frame.is_some_and(|f| {
                        f.open == '(' && !f.is_call_like && f.comma_count == 1 && !f.has_equals
                    });
                    if !keep_one_tuple_comma {
                        out.pop();
                    }
                }
                out.push(')');
            }
            _ => {
                out.push(ch);
            }
        }
    }

    out.trim().to_string()
}

/// Validates every `ah(...)` call across the entire file so invalid annotations never go unnoticed.
fn validate_all_ah_calls_in_tree(root: Node, source: &str, matcher: &AhMatcher) -> Result<()> {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "call"
            && let Some(func) = node.child_by_field_name("function")
            && matcher.is_ah_callee(func, source)
        {
            let _ = parse_and_validate_ah_call(node, source)?;
        }
        let mut cursor = node.walk();
        let children: Vec<Node> = node.named_children(&mut cursor).collect();
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    Ok(())
}

/// Parses and validates an `ah("...")` call node against the strict single-line, `<= 60` char contract.
fn parse_and_validate_ah_call(call_node: Node, source: &str) -> Result<String> {
    let line = call_node.start_position().row + 1;
    let Some(args_node) = call_node.child_by_field_name("arguments") else {
        bail!("line {line}: ah() requires 1 string literal argument");
    };
    if args_node.kind() != "argument_list" {
        bail!("line {line}: ah() requires 1 string literal argument");
    }

    let mut cursor = args_node.walk();
    let args: Vec<Node> = args_node
        .named_children(&mut cursor)
        .filter(|c| c.kind() != "comment")
        .collect();

    if args.len() != 1 {
        bail!(
            "line {line}: ah() requires exactly 1 string literal argument (got {})",
            args.len()
        );
    }

    let arg = args[0];
    let val_node = if arg.kind() == "keyword_argument" {
        let kw_name = arg
            .child_by_field_name("name")
            .map(|n| source[n.byte_range()].trim())
            .unwrap_or("");
        if kw_name != "summary" {
            bail!(
                "line {line}: unexpected keyword argument `{kw_name}` in ah() (expected `summary`)"
            );
        }
        arg.child_by_field_name("value")
            .ok_or_else(|| anyhow::anyhow!("line {line}: missing value in ah(summary=...)"))?
    } else {
        arg
    };

    let summary = decode_static_str_node(val_node, source, line)?;

    if summary.contains('\n') || summary.contains('\r') {
        bail!("line {line}: ah() summary must be a single line (newlines are forbidden)");
    }
    if summary.trim().is_empty() {
        bail!("line {line}: ah() summary cannot be empty");
    }
    let char_count = summary.chars().count();
    if char_count > AH_MAX_SUMMARY_CHARS {
        bail!(
            "line {line}: ah() summary exceeds {} characters (got {} chars): {:?}",
            AH_MAX_SUMMARY_CHARS,
            char_count,
            summary
        );
    }

    Ok(summary)
}

fn decode_static_str_node(node: Node, source: &str, line: usize) -> Result<String> {
    match node.kind() {
        "string" => {
            if has_interpolation_child(node) {
                bail!(
                    "line {line}: ah() summary must be a static string literal (f-string interpolation is forbidden)"
                );
            }
            parse_python_string_literal(&source[node.byte_range()]).ok_or_else(|| {
                anyhow::anyhow!(
                    "line {line}: ah() summary must be a str literal (bytes literals are forbidden)"
                )
            })
        }
        "concatenated_string" => {
            let mut out = String::new();
            let mut cursor = node.walk();
            let mut any = false;
            for child in node.named_children(&mut cursor) {
                if child.kind() == "comment" {
                    continue;
                }
                if child.kind() != "string" || has_interpolation_child(child) {
                    bail!(
                        "line {line}: ah() summary must be a static string literal (f-string interpolation is forbidden)"
                    );
                }
                let seg = parse_python_string_literal(&source[child.byte_range()]).ok_or_else(
                    || {
                        anyhow::anyhow!(
                            "line {line}: ah() summary must be a str literal (bytes literals are forbidden)"
                        )
                    },
                )?;
                out.push_str(&seg);
                any = true;
            }
            if !any {
                bail!("line {line}: ah() summary requires a string literal");
            }
            Ok(out)
        }
        "parenthesized_expression" => {
            let mut cursor = node.walk();
            let mut children = node
                .named_children(&mut cursor)
                .filter(|c| c.kind() != "comment");
            if let Some(inner) = children.next()
                && children.next().is_none()
            {
                return decode_static_str_node(inner, source, line);
            }
            bail!("line {line}: ah() summary must be a single static string literal")
        }
        _ => bail!(
            "line {line}: ah() argument must be a static string literal, got `{}`",
            node.kind()
        ),
    }
}

fn has_interpolation_child(str_node: Node) -> bool {
    let mut cursor = str_node.walk();
    str_node
        .named_children(&mut cursor)
        .any(|c| c.kind() == "interpolation")
}

/// Decodes a Python `str` literal (`'...'`, `"..."`, `'''...'''`, `"""..."""`),
/// rejecting `b"..."` bytes literals and unescaping Python escape sequences for non-raw strings
/// so Unicode character counts match Python runtime `len()` 1-to-1.
pub fn parse_python_string_literal(raw: &str) -> Option<String> {
    let s = raw.trim();
    let quote_idx = s.find(['\'', '"'])?;
    let prefix = &s[..quote_idx];
    // Allow plain, raw (r/R), unicode (u/U), or interpolation-free f/F strings; reject b/B bytes.
    if !prefix
        .chars()
        .all(|c| matches!(c, 'r' | 'R' | 'u' | 'U' | 'f' | 'F'))
    {
        return None;
    }
    let is_raw = prefix.chars().any(|c| matches!(c, 'r' | 'R'));

    let rest = &s[quote_idx..];
    let inner = if ((rest.starts_with("'''") && rest.ends_with("'''"))
        || (rest.starts_with("\"\"\"") && rest.ends_with("\"\"\"")))
        && rest.len() >= 6
    {
        &rest[3..rest.len() - 3]
    } else if ((rest.starts_with('\'') && rest.ends_with('\''))
        || (rest.starts_with('"') && rest.ends_with('"')))
        && rest.len() >= 2
    {
        &rest[1..rest.len() - 1]
    } else {
        return None;
    };

    if is_raw {
        Some(inner.to_string())
    } else {
        Some(unescape_python_str(inner))
    }
}

fn unescape_python_str(inner: &str) -> String {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let Some(esc) = chars.next() else {
            out.push('\\');
            break;
        };
        match esc {
            '\\' => out.push('\\'),
            '\'' => out.push('\''),
            '"' => out.push('"'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'a' => out.push('\x07'),
            'b' => out.push('\x08'),
            'f' => out.push('\x0c'),
            'v' => out.push('\x0b'),
            '\n' => {}
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
            }
            'x' => {
                if let Some(c) = take_hex_char(&mut chars, 2) {
                    out.push(c);
                } else {
                    out.push_str("\\x");
                }
            }
            'u' => {
                if let Some(c) = take_hex_char(&mut chars, 4) {
                    out.push(c);
                } else {
                    out.push_str("\\u");
                }
            }
            'U' => {
                if let Some(c) = take_hex_char(&mut chars, 8) {
                    out.push(c);
                } else {
                    out.push_str("\\U");
                }
            }
            '0'..='7' => {
                let mut val = esc.to_digit(8).unwrap();
                for _ in 0..2 {
                    if let Some(&next_c) = chars.peek()
                        && let Some(d) = next_c.to_digit(8)
                    {
                        val = val * 8 + d;
                        let _ = chars.next();
                    } else {
                        break;
                    }
                }
                if let Some(c) = char::from_u32(val) {
                    out.push(c);
                }
            }
            other => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    out
}

fn take_hex_char<I: Iterator<Item = char>>(
    chars: &mut std::iter::Peekable<I>,
    digits: usize,
) -> Option<char> {
    let mut hex = String::with_capacity(digits);
    for _ in 0..digits {
        let &c = chars.peek()?;
        if c.is_ascii_hexdigit() {
            hex.push(c);
            let _ = chars.next();
        } else {
            return None;
        }
    }
    u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32)
}

/// Recursively collects all `import` and `from ... import ...` statements across the file,
/// flagging imports enclosed in `if TYPE_CHECKING:`.
fn collect_all_imports(node: Node, source: &str, in_type_checking: bool, out: &mut Vec<RawImport>) {
    match node.kind() {
        "import_statement" => {
            parse_import_statement(node, source, in_type_checking, out);
            return;
        }
        "import_from_statement" => {
            parse_import_from_statement(node, source, in_type_checking, out);
            return;
        }
        "if_statement" => {
            let is_tc = node
                .child_by_field_name("condition")
                .is_some_and(|cond| is_type_checking_condition(cond, source));
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                let child_tc = if Some(child) == node.child_by_field_name("consequence") {
                    in_type_checking || is_tc
                } else {
                    in_type_checking
                };
                collect_all_imports(child, source, child_tc, out);
            }
            return;
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        collect_all_imports(child, source, in_type_checking, out);
    }
}

fn is_type_checking_condition(cond: Node, source: &str) -> bool {
    let text = source[cond.byte_range()].trim();
    text == "TYPE_CHECKING" || text.ends_with(".TYPE_CHECKING")
}

fn parse_import_statement(
    node: Node,
    source: &str,
    type_checking_only: bool,
    out: &mut Vec<RawImport>,
) {
    let line = node.start_position().row + 1;
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "dotted_name" => {
                out.push(RawImport {
                    level: 0,
                    module: Some(source[child.byte_range()].trim().to_string()),
                    symbol: None,
                    alias: None,
                    line,
                    type_checking_only,
                });
            }
            "aliased_import" => {
                let name = child
                    .child_by_field_name("name")
                    .map(|n| source[n.byte_range()].trim().to_string());
                let alias = child
                    .child_by_field_name("alias")
                    .map(|n| source[n.byte_range()].trim().to_string());
                if name.is_some() {
                    out.push(RawImport {
                        level: 0,
                        module: name,
                        symbol: None,
                        alias,
                        line,
                        type_checking_only,
                    });
                }
            }
            _ => {}
        }
    }
}

fn parse_import_from_statement(
    node: Node,
    source: &str,
    type_checking_only: bool,
    out: &mut Vec<RawImport>,
) {
    let line = node.start_position().row + 1;
    let mod_field = node.child_by_field_name("module_name");
    let (level, module) = match mod_field {
        Some(m) if m.kind() == "relative_import" => {
            let raw = source[m.byte_range()].trim();
            let dots = raw.chars().take_while(|&c| c == '.').count();
            let rest = raw[dots..].trim();
            let mod_opt = if rest.is_empty() {
                None
            } else {
                Some(rest.to_string())
            };
            (dots, mod_opt)
        }
        Some(m) => (0, Some(source[m.byte_range()].trim().to_string())),
        None => (0, None),
    };

    let mut found_symbol = false;
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if Some(child) == mod_field || child.kind() == "comment" {
            continue;
        }
        match child.kind() {
            "wildcard_import" => {
                found_symbol = true;
                out.push(RawImport {
                    level,
                    module: module.clone(),
                    symbol: Some("*".to_string()),
                    alias: None,
                    line,
                    type_checking_only,
                });
            }
            "dotted_name" | "identifier" => {
                found_symbol = true;
                out.push(RawImport {
                    level,
                    module: module.clone(),
                    symbol: Some(source[child.byte_range()].trim().to_string()),
                    alias: None,
                    line,
                    type_checking_only,
                });
            }
            "aliased_import" => {
                found_symbol = true;
                let sym = child
                    .child_by_field_name("name")
                    .map(|n| source[n.byte_range()].trim().to_string());
                let alias = child
                    .child_by_field_name("alias")
                    .map(|n| source[n.byte_range()].trim().to_string());
                out.push(RawImport {
                    level,
                    module: module.clone(),
                    symbol: sym,
                    alias,
                    line,
                    type_checking_only,
                });
            }
            _ => {}
        }
    }

    if !found_symbol && (level > 0 || module.is_some()) {
        out.push(RawImport {
            level,
            module,
            symbol: None,
            alias: None,
            line,
            type_checking_only,
        });
    }
}

/// Walks module-level statements (descending into module-level `if` / `try` / `with` / `match` blocks
/// except `if __name__ == "__main__":` for global variables, functions, and classes).
fn collect_module_statements(
    container: Node,
    source: &str,
    matcher: &AhMatcher,
    is_root_module: bool,
    data: &mut ParsedFileData,
) -> Result<()> {
    let mut cursor = container.walk();

    for child in container.named_children(&mut cursor) {
        if child.kind() == "comment" {
            continue;
        }

        match child.kind() {
            "function_definition" => {
                if let Some(func) = parse_function_def(child, child, &[], None, source, matcher)? {
                    data.functions.push(func);
                }
            }
            "class_definition" => {
                if let Some(cls) = parse_class_def(child, child, &[], None, source, matcher)? {
                    data.classes.push(cls);
                }
            }
            "decorated_definition" => {
                let (decorators, ah_summary) = extract_decorators_and_ah(child, source, matcher)?;
                if let Some(def) = child.child_by_field_name("definition") {
                    match def.kind() {
                        "function_definition" => {
                            if let Some(func) = parse_function_def(
                                def,
                                child,
                                &decorators,
                                ah_summary,
                                source,
                                matcher,
                            )? {
                                data.functions.push(func);
                            }
                        }
                        "class_definition" => {
                            if let Some(cls) = parse_class_def(
                                def,
                                child,
                                &decorators,
                                ah_summary,
                                source,
                                matcher,
                            )? {
                                data.classes.push(cls);
                            }
                        }
                        _ => {}
                    }
                }
            }
            "expression_statement" => {
                if let Some(summary) = extract_standalone_ah_stmt(child, source, matcher)? {
                    let line = child.start_position().row + 1;
                    if !is_root_module {
                        bail!(
                            "line {line}: module-level ah(\"...\") summary must be placed at module top level"
                        );
                    }
                    if data.docstring.is_some() {
                        bail!("line {line}: duplicate module-level ah(\"...\") summary");
                    }
                    data.docstring = Some(summary);
                } else {
                    extract_module_variables(child, source, matcher, data)?;
                }
            }
            "assignment" => {
                extract_module_variables(child, source, matcher, data)?;
            }
            "type_alias_statement" => {
                if let Some(var) = extract_type_alias_stmt(child, source, matcher)? {
                    data.variables.push(var);
                }
            }
            "if_statement" => {
                if is_main_guard(child, source) {
                    data.has_main_entry = true;
                } else {
                    let is_tc = child
                        .child_by_field_name("condition")
                        .is_some_and(|c| is_type_checking_condition(c, source));
                    if is_tc {
                        // Always execute runtime `elif` / `else` branches first, then merge
                        // `if TYPE_CHECKING:` type-only symbols not overshadowed by runtime defs.
                        descend_if_else_branches_only(child, source, matcher, data)?;
                        if let Some(conseq) = child.child_by_field_name("consequence") {
                            let mut tc_data = ParsedFileData::default();
                            collect_module_statements(
                                conseq,
                                source,
                                matcher,
                                false,
                                &mut tc_data,
                            )?;
                            merge_non_duplicate_symbols(data, tc_data);
                        }
                    } else {
                        descend_compound_blocks(child, source, matcher, data)?;
                    }
                }
            }
            "try_statement" | "with_statement" | "match_statement" | "case_clause" => {
                descend_compound_blocks(child, source, matcher, data)?;
            }
            "ERROR" if is_root_module => {
                recover_column_zero_definitions_from_error(child, source, matcher, data)?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Checks if an `expression_statement` is a bare `ah("...")` (or invalid bare `ah`) statement.
fn extract_standalone_ah_stmt(
    stmt: Node,
    source: &str,
    matcher: &AhMatcher,
) -> Result<Option<String>> {
    if stmt.kind() != "expression_statement" {
        return Ok(None);
    }
    let mut cursor = stmt.walk();
    let mut exprs = stmt
        .named_children(&mut cursor)
        .filter(|c| c.kind() != "comment");
    let Some(first) = exprs.next() else {
        return Ok(None);
    };
    if exprs.next().is_some() {
        return Ok(None);
    }
    if matcher.is_ah_callee(first, source) {
        let line = first.start_position().row + 1;
        bail!("line {line}: ah must be called with a summary string, e.g. ah(\"...\")");
    }
    if first.kind() == "call"
        && let Some(func) = first.child_by_field_name("function")
        && matcher.is_ah_callee(func, source)
    {
        return parse_and_validate_ah_call(first, source).map(Some);
    }
    Ok(None)
}

fn descend_if_else_branches_only(
    if_stmt: Node,
    source: &str,
    matcher: &AhMatcher,
    data: &mut ParsedFileData,
) -> Result<()> {
    let conseq = if_stmt.child_by_field_name("consequence");
    let mut cursor = if_stmt.walk();
    for child in if_stmt.named_children(&mut cursor) {
        if Some(child) == conseq {
            continue;
        }
        if matches!(child.kind(), "elif_clause" | "else_clause") {
            descend_compound_blocks(child, source, matcher, data)?;
        }
    }
    Ok(())
}

fn merge_non_duplicate_symbols(dst: &mut ParsedFileData, tc: ParsedFileData) {
    let existing_vars: HashSet<String> = dst.variables.iter().map(|v| v.name.clone()).collect();
    for v in tc.variables {
        if !existing_vars.contains(&v.name) {
            dst.variables.push(v);
        }
    }
    let existing_fns: HashSet<String> = dst.functions.iter().map(|f| f.name.clone()).collect();
    for f in tc.functions {
        if !existing_fns.contains(&f.name) {
            dst.functions.push(f);
        }
    }
    let existing_cls: HashSet<String> = dst.classes.iter().map(|c| c.name.clone()).collect();
    for c in tc.classes {
        if !existing_cls.contains(&c.name) {
            dst.classes.push(c);
        }
    }
}

fn extract_type_alias_stmt(
    stmt: Node,
    source: &str,
    matcher: &AhMatcher,
) -> Result<Option<VariableInfo>> {
    let start_row = stmt.start_position().row;

    let mut cursor = stmt.walk();
    let mut type_kw_end = None;
    let mut eq_bounds = None;
    for child in stmt.children(&mut cursor) {
        if child.kind() == "type" && type_kw_end.is_none() && !child.is_named() {
            type_kw_end = Some(child.end_byte());
        } else if child.kind() == "=" && eq_bounds.is_none() {
            eq_bounds = Some((child.start_byte(), child.end_byte()));
            break;
        }
    }

    let lhs_start = type_kw_end.unwrap_or(stmt.start_byte());
    let Some((eq_start, eq_end)) = eq_bounds else {
        return Ok(None);
    };
    if lhs_start >= eq_start || eq_end >= stmt.end_byte() {
        return Ok(None);
    }

    let raw_lhs = collapse_whitespace(&source[lhs_start..eq_start]);
    let name = raw_lhs
        .split('[')
        .next()
        .unwrap_or(&raw_lhs)
        .trim()
        .to_string();
    if name.is_empty() {
        return Ok(None);
    }

    let mut c2 = stmt.walk();
    let rhs_node = stmt
        .named_children(&mut c2)
        .filter(|n| n.kind() != "comment" && n.start_byte() >= eq_end)
        .last();

    let mut comment = None;
    let value = match rhs_node {
        Some(n) => {
            let (cleaned_ty, ah_doc) = extract_type_and_ah_comment(n, source, matcher)?;
            if let Some(doc) = ah_doc {
                comment = Some(doc);
                Some(cleaned_ty)
            } else {
                Some(summarize_value(n, source))
            }
        }
        None => Some(collapse_whitespace(&source[eq_end..stmt.end_byte()])),
    };

    Ok(Some(VariableInfo {
        name,
        type_annotation: Some("TypeAlias".to_string()),
        value,
        comment,
        line: start_row + 1,
    }))
}

fn descend_compound_blocks(
    stmt: Node,
    source: &str,
    matcher: &AhMatcher,
    data: &mut ParsedFileData,
) -> Result<()> {
    let mut cursor = stmt.walk();
    for child in stmt.named_children(&mut cursor) {
        match child.kind() {
            "block" => collect_module_statements(child, source, matcher, false, data)?,
            "elif_clause" | "else_clause" | "except_clause" | "finally_clause" | "case_clause" => {
                descend_compound_blocks(child, source, matcher, data)?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn is_main_guard(if_node: Node, source: &str) -> bool {
    let Some(cond) = if_node.child_by_field_name("condition") else {
        return false;
    };
    let text = collapse_whitespace(&source[cond.byte_range()]);
    matches!(
        text.as_str(),
        "__name__ == \"__main__\""
            | "__name__ == '__main__'"
            | "\"__main__\" == __name__"
            | "'__main__' == __name__"
    )
}

/// Extracts non-`@ah` decorators and the optional `@ah("...")` summary from a `decorated_definition`.
fn extract_decorators_and_ah(
    decorated_node: Node,
    source: &str,
    matcher: &AhMatcher,
) -> Result<(Vec<String>, Option<String>)> {
    let mut decorators = Vec::new();
    let mut ah_summary: Option<String> = None;
    let mut cursor = decorated_node.walk();

    for child in decorated_node.named_children(&mut cursor) {
        if child.kind() != "decorator" {
            continue;
        }
        let line = child.start_position().row + 1;
        let mut dc = child.walk();
        let expr = child
            .named_children(&mut dc)
            .find(|c| c.kind() != "comment");

        if let Some(expr_node) = expr {
            if matcher.is_ah_callee(expr_node, source) {
                bail!(
                    "line {line}: @ah decorator must be called with a summary string, e.g. @ah(\"...\")"
                );
            }
            if expr_node.kind() == "call"
                && let Some(func) = expr_node.child_by_field_name("function")
                && matcher.is_ah_callee(func, source)
            {
                let summary = parse_and_validate_ah_call(expr_node, source)?;
                if ah_summary.is_some() {
                    bail!("line {line}: duplicate @ah() decorator on the same definition");
                }
                ah_summary = Some(summary);
                continue;
            }
        }
        decorators.push(clean_code_slice(child, source));
    }

    Ok((decorators, ah_summary))
}

fn parse_function_def(
    func_node: Node,
    outer_node: Node,
    decorators: &[String],
    ah_summary: Option<String>,
    source: &str,
    matcher: &AhMatcher,
) -> Result<Option<FunctionInfo>> {
    let Some(name_node) = func_node.child_by_field_name("name") else {
        return Ok(None);
    };
    let name = source[name_node.byte_range()].trim().to_string();
    let type_params = func_node
        .child_by_field_name("type_parameters")
        .map(|tp| clean_code_slice(tp, source));
    let lines = [
        outer_node.start_position().row + 1,
        outer_node.end_position().row + 1,
    ];

    let mut cursor = func_node.walk();
    let is_async = func_node.children(&mut cursor).any(|c| c.kind() == "async");

    let params = func_node
        .child_by_field_name("parameters")
        .map(|p| extract_parameters(p, source))
        .unwrap_or_default();

    let return_type = func_node
        .child_by_field_name("return_type")
        .map(|rt| clean_code_slice(rt, source));

    let body = func_node.child_by_field_name("body");

    let mut raises = Vec::new();
    let mut raises_seen = HashSet::new();
    let mut is_generator = false;
    if let Some(b) = body {
        check_no_misplaced_ah_in_block(b, source, matcher, "function")?;
        analyze_function_body(b, source, &mut raises, &mut raises_seen, &mut is_generator);
    }

    Ok(Some(FunctionInfo {
        name,
        type_params,
        lines,
        is_async,
        is_generator,
        decorators: decorators.to_vec(),
        params,
        return_type,
        raises,
        docstring: ah_summary,
    }))
}

fn check_no_misplaced_ah_in_block(
    block: Node,
    source: &str,
    matcher: &AhMatcher,
    kind_label: &str,
) -> Result<()> {
    let mut cursor = block.walk();
    for stmt in block.named_children(&mut cursor) {
        if stmt.kind() == "expression_statement"
            && extract_standalone_ah_stmt(stmt, source, matcher)?.is_some()
        {
            let line = stmt.start_position().row + 1;
            bail!(
                "line {line}: misplaced ah(\"...\") inside {kind_label} body; place @ah(\"...\") as a decorator above `{}` instead",
                if kind_label == "class" {
                    "class"
                } else {
                    "def"
                }
            );
        }
    }
    Ok(())
}

fn extract_parameters(params_node: Node, source: &str) -> Vec<String> {
    let mut params = Vec::new();
    let mut cursor = params_node.walk();
    for child in params_node.children(&mut cursor) {
        match child.kind() {
            "(" | ")" | "," | "comment" => {}
            _ => {
                let text = clean_code_slice(child, source);
                if !text.is_empty() {
                    params.push(text);
                }
            }
        }
    }
    params
}

/// Scans a function's body for `raise` statements and `yield` expressions while strictly
/// stopping at nested `def`, `class`, or `lambda` boundaries so inner scopes do not leak.
fn analyze_function_body(
    body: Node,
    source: &str,
    raises: &mut Vec<String>,
    raises_seen: &mut HashSet<String>,
    is_generator: &mut bool,
) {
    let mut stack = Vec::new();
    let mut cursor = body.walk();
    for child in body.children(&mut cursor) {
        stack.push(child);
    }
    // Reverse so we process in top-to-bottom source appearance order.
    stack.reverse();

    while let Some(node) = stack.pop() {
        match node.kind() {
            // Scope boundary: do not descend into nested functions or classes!
            "function_definition" | "class_definition" | "decorated_definition" => continue,
            "lambda" => {
                // Lambdas cannot contain `raise` statements, and a `yield` inside lambda belongs to lambda.
                continue;
            }
            "yield" => {
                *is_generator = true;
            }
            "raise_statement" => {
                for exc_name in extract_raised_exceptions(node, source) {
                    if raises_seen.insert(exc_name.clone()) {
                        raises.push(exc_name);
                    }
                }
            }
            _ => {}
        }

        let mut c = node.walk();
        let children: Vec<Node> = node.children(&mut c).collect();
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
}

fn extract_raised_exceptions(raise_node: Node, source: &str) -> Vec<String> {
    let cause = raise_node.child_by_field_name("cause");
    let mut cursor = raise_node.walk();
    let expr = raise_node
        .named_children(&mut cursor)
        .find(|&c| c.kind() != "comment" && Some(c) != cause);

    let Some(expr) = expr else {
        return vec!["<re-raise>".to_string()];
    };

    let mut out = Vec::new();
    collect_raised_expr_targets(expr, source, &mut out);
    if out.is_empty() {
        out.push("<re-raise>".to_string());
    }
    out
}

/// Recursively extracts exception class/variable names from `raise` expressions:
/// - Unwraps `.with_traceback(tb)` chaining (`raise TypeError("...").with_traceback(tb)` -> `TypeError`)
/// - Decomposes ternary `raise last if last else DomainError(...)` -> `["last", "DomainError"]`
/// - Decomposes `raise last_err or RuntimeError(...)` -> `["last_err", "RuntimeError"]`
fn collect_raised_expr_targets(expr: Node, source: &str, out: &mut Vec<String>) {
    match expr.kind() {
        "parenthesized_expression" => {
            let mut cursor = expr.walk();
            for child in expr.named_children(&mut cursor) {
                if child.kind() != "comment" {
                    collect_raised_expr_targets(child, source, out);
                }
            }
        }
        "conditional_expression" => {
            // In tree-sitter-python: `true_expr if condition else false_expr` -> named children [true_expr, condition, false_expr]
            let mut cursor = expr.walk();
            let children: Vec<Node> = expr
                .named_children(&mut cursor)
                .filter(|c| c.kind() != "comment")
                .collect();
            if children.len() == 3 {
                collect_raised_expr_targets(children[0], source, out);
                collect_raised_expr_targets(children[2], source, out);
            } else {
                out.push(clean_code_slice(expr, source));
            }
        }
        "boolean_operator" => {
            let left = expr.child_by_field_name("left");
            let right = expr.child_by_field_name("right");
            if let (Some(l), Some(r)) = (left, right) {
                collect_raised_expr_targets(l, source, out);
                collect_raised_expr_targets(r, source, out);
            } else {
                out.push(clean_code_slice(expr, source));
            }
        }
        "call" => {
            if let Some(func) = expr.child_by_field_name("function") {
                if func.kind() == "attribute"
                    && let Some(attr) = func.child_by_field_name("attribute")
                    && source[attr.byte_range()].trim() == "with_traceback"
                    && let Some(obj) = func.child_by_field_name("object")
                {
                    collect_raised_expr_targets(obj, source, out);
                    return;
                }
                out.push(clean_code_slice(func, source));
            } else {
                out.push(clean_code_slice(expr, source));
            }
        }
        _ => {
            out.push(clean_code_slice(expr, source));
        }
    }
}

fn parse_class_def(
    class_node: Node,
    outer_node: Node,
    decorators: &[String],
    ah_summary: Option<String>,
    source: &str,
    matcher: &AhMatcher,
) -> Result<Option<ClassInfo>> {
    let Some(name_node) = class_node.child_by_field_name("name") else {
        return Ok(None);
    };
    let name = source[name_node.byte_range()].trim().to_string();
    let type_params = class_node
        .child_by_field_name("type_parameters")
        .map(|tp| clean_code_slice(tp, source));
    let lines = [
        outer_node.start_position().row + 1,
        outer_node.end_position().row + 1,
    ];

    let bases = class_node
        .child_by_field_name("superclasses")
        .map(|sc| extract_class_bases(sc, source))
        .unwrap_or_default();

    let body = class_node.child_by_field_name("body");

    let mut class_attributes = Vec::new();
    let mut instance_attributes = Vec::new();
    let mut instance_attr_index: HashMap<String, usize> = HashMap::new();
    let mut methods = Vec::new();
    let mut nested_classes = Vec::new();
    let mut method_ast_nodes: Vec<(Node, Vec<String>, bool)> = Vec::new();

    if let Some(b) = body {
        check_no_misplaced_ah_in_block(b, source, matcher, "class")?;
        let mut cursor = b.walk();

        for stmt in b.named_children(&mut cursor) {
            if stmt.kind() == "comment" {
                continue;
            }

            match stmt.kind() {
                "function_definition" => {
                    if let Some(method) =
                        parse_function_def(stmt, stmt, &[], None, source, matcher)?
                    {
                        let is_ctor = is_constructor_method(&method.name);
                        method_ast_nodes.push((stmt, Vec::new(), is_ctor));
                        methods.push(method);
                    }
                }
                "class_definition" => {
                    if let Some(nested) = parse_class_def(stmt, stmt, &[], None, source, matcher)? {
                        nested_classes.push(nested);
                    }
                }
                "decorated_definition" => {
                    let (decs, ah_doc) = extract_decorators_and_ah(stmt, source, matcher)?;
                    if let Some(def) = stmt.child_by_field_name("definition") {
                        match def.kind() {
                            "function_definition" => {
                                if let Some(method) =
                                    parse_function_def(def, stmt, &decs, ah_doc, source, matcher)?
                                {
                                    let is_ctor = is_constructor_method(&method.name);
                                    method_ast_nodes.push((def, decs, is_ctor));
                                    methods.push(method);
                                }
                            }
                            "class_definition" => {
                                if let Some(nested) =
                                    parse_class_def(def, stmt, &decs, ah_doc, source, matcher)?
                                {
                                    nested_classes.push(nested);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                "expression_statement" | "assignment" => {
                    extract_variables_from_stmt(stmt, source, matcher, &mut class_attributes)?;
                }
                "type_alias_statement" => {
                    if let Some(var) = extract_type_alias_stmt(stmt, source, matcher)? {
                        class_attributes.push(var);
                    }
                }
                _ => {}
            }
        }
    }

    let declared_class_attrs: HashSet<String> =
        class_attributes.iter().map(|a| a.name.clone()).collect();

    // Pass 1: Extract canonical instance attributes from constructors (`__init__`, `__post_init__`, `__new__`) first.
    for (func_node, decs, is_ctor) in &method_ast_nodes {
        if *is_ctor {
            collect_method_instance_attrs(
                *func_node,
                decs,
                true,
                &declared_class_attrs,
                source,
                matcher,
                &mut instance_attributes,
                &mut instance_attr_index,
            )?;
        }
    }

    // Pass 2: Collect any lazy instance attributes introduced only in non-constructor methods.
    for (func_node, decs, is_ctor) in &method_ast_nodes {
        if !*is_ctor {
            collect_method_instance_attrs(
                *func_node,
                decs,
                false,
                &declared_class_attrs,
                source,
                matcher,
                &mut instance_attributes,
                &mut instance_attr_index,
            )?;
        }
    }

    instance_attributes.sort_by_key(|a| a.line);

    Ok(Some(ClassInfo {
        name,
        type_params,
        lines,
        bases,
        decorators: decorators.to_vec(),
        docstring: ah_summary,
        class_attributes,
        instance_attributes,
        methods,
        nested_classes,
    }))
}

fn extract_class_bases(superclasses: Node, source: &str) -> Vec<String> {
    let mut bases = Vec::new();
    let mut cursor = superclasses.walk();
    for child in superclasses.named_children(&mut cursor) {
        if child.kind() == "comment" {
            continue;
        }
        bases.push(clean_code_slice(child, source));
    }
    bases
}

fn is_constructor_method(name: &str) -> bool {
    matches!(name, "__init__" | "__post_init__" | "__new__")
}

/// Extracts `self.xxx = ...` and `self.xxx: Annotated[Type, ah("...")] = ...` assignments inside instance methods.
#[allow(clippy::too_many_arguments)]
fn collect_method_instance_attrs(
    func_node: Node,
    decorators: &[String],
    is_constructor: bool,
    declared_class_attrs: &HashSet<String>,
    source: &str,
    matcher: &AhMatcher,
    attrs: &mut Vec<VariableInfo>,
    attr_index: &mut HashMap<String, usize>,
) -> Result<()> {
    // Skip `@staticmethod` and `@classmethod`, whose first argument is not an instance (`self`).
    for dec in decorators {
        if dec == "@staticmethod"
            || dec == "@classmethod"
            || dec.ends_with(".staticmethod")
            || dec.ends_with(".classmethod")
        {
            return Ok(());
        }
    }

    let Some(self_name) = first_receiver_param_name(func_node, source) else {
        return Ok(());
    };
    let Some(body) = func_node.child_by_field_name("body") else {
        return Ok(());
    };

    let mut stack = vec![body];
    while let Some(node) = stack.pop() {
        if node != body
            && matches!(
                node.kind(),
                "function_definition" | "class_definition" | "decorated_definition"
            )
        {
            continue;
        }

        if node.kind() == "assignment"
            && let Some(left) = node.child_by_field_name("left")
            && left.kind() == "attribute"
        {
            let obj = left.child_by_field_name("object");
            let attr = left.child_by_field_name("attribute");
            if let (Some(obj_node), Some(attr_node)) = (obj, attr)
                && source[obj_node.byte_range()].trim() == self_name
            {
                let attr_name = source[attr_node.byte_range()].trim().to_string();
                // Do not duplicate attributes already declared at class level (e.g. `@dataclass` / `BaseModel` fields).
                if !declared_class_attrs.contains(&attr_name) {
                    let start_row = node.start_position().row;
                    let (type_annotation, comment) = match node.child_by_field_name("type") {
                        Some(t) => {
                            let (cleaned_ty, ah_doc) =
                                extract_type_and_ah_comment(t, source, matcher)?;
                            (Some(cleaned_ty), ah_doc)
                        }
                        None => (None, None),
                    };
                    let value = node
                        .child_by_field_name("right")
                        .map(|r| summarize_value(r, source));

                    let info = VariableInfo {
                        name: attr_name.clone(),
                        type_annotation,
                        value,
                        comment,
                        line: start_row + 1,
                    };

                    if let Some(&idx) = attr_index.get(&attr_name) {
                        if is_constructor {
                            if attrs[idx].type_annotation.is_none()
                                && info.type_annotation.is_some()
                            {
                                attrs[idx].type_annotation = info.type_annotation;
                            }
                            if attrs[idx].comment.is_none() && info.comment.is_some() {
                                attrs[idx].comment = info.comment;
                            }
                        }
                    } else {
                        attr_index.insert(attr_name, attrs.len());
                        attrs.push(info);
                    }
                }
            }
        }

        let mut cursor = node.walk();
        let children: Vec<Node> = node.named_children(&mut cursor).collect();
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    Ok(())
}

fn first_receiver_param_name<'a>(func_node: Node<'a>, source: &'a str) -> Option<&'a str> {
    let params = func_node.child_by_field_name("parameters")?;
    let mut cursor = params.walk();
    for child in params.named_children(&mut cursor) {
        match child.kind() {
            "identifier" => return Some(source[child.byte_range()].trim()),
            "typed_parameter" => {
                let mut tc = child.walk();
                for sub in child.named_children(&mut tc) {
                    if sub.kind() == "identifier" {
                        return Some(source[sub.byte_range()].trim());
                    }
                }
                return None;
            }
            "comment" | "positional_separator" => continue,
            _ => return None,
        }
    }
    None
}

fn extract_module_variables(
    stmt: Node,
    source: &str,
    matcher: &AhMatcher,
    data: &mut ParsedFileData,
) -> Result<()> {
    let mut extracted = Vec::new();
    extract_variables_from_stmt(stmt, source, matcher, &mut extracted)?;
    for var in extracted {
        if var.name == "__all__" {
            if let Some(exports) = extract_dunder_all_items(stmt, source) {
                data.exports_all = Some(exports);
            }
            continue;
        }
        data.variables.push(var);
    }
    Ok(())
}

fn extract_dunder_all_items(stmt: Node, source: &str) -> Option<Vec<String>> {
    let assign = unwrap_assignment(stmt)?;
    let right = assign.child_by_field_name("right")?;
    if !matches!(right.kind(), "list" | "tuple") {
        return None;
    }
    let mut items = Vec::new();
    let mut cursor = right.walk();
    for child in right.named_children(&mut cursor) {
        if child.kind() == "string"
            && let Some(val) = parse_python_string_literal(&source[child.byte_range()])
        {
            items.push(val);
        }
    }
    Some(items)
}

fn unwrap_assignment(stmt: Node) -> Option<Node> {
    if stmt.kind() == "assignment" {
        return Some(stmt);
    }
    if stmt.kind() == "expression_statement" {
        let mut cursor = stmt.walk();
        for child in stmt.named_children(&mut cursor) {
            if child.kind() == "assignment" {
                return Some(child);
            }
        }
    }
    None
}

fn extract_variables_from_stmt(
    stmt: Node,
    source: &str,
    matcher: &AhMatcher,
    out: &mut Vec<VariableInfo>,
) -> Result<()> {
    let Some(assign) = unwrap_assignment(stmt) else {
        return Ok(());
    };
    let start_row = stmt.start_position().row;
    let line = start_row + 1;

    let (type_annotation, comment) = match assign.child_by_field_name("type") {
        Some(t) => {
            let (cleaned_ty, ah_doc) = extract_type_and_ah_comment(t, source, matcher)?;
            (Some(cleaned_ty), ah_doc)
        }
        None => (None, None),
    };

    // Handle chained assignments (`A = B = 0`) by finding the terminal value node.
    let mut targets = Vec::new();
    let mut curr = assign;
    let terminal_right = loop {
        if let Some(left) = curr.child_by_field_name("left") {
            collect_target_identifiers(left, source, &mut targets);
        }
        match curr.child_by_field_name("right") {
            Some(r) if r.kind() == "assignment" => {
                curr = r;
            }
            other => break other,
        }
    };

    let value = terminal_right.map(|r| summarize_value(r, source));

    for name in targets {
        out.push(VariableInfo {
            name,
            type_annotation: type_annotation.clone(),
            value: value.clone(),
            comment: comment.clone(),
            line,
        });
    }
    Ok(())
}

fn unwrap_type_wrapper(mut node: Node) -> Node {
    while node.kind() == "type" {
        let mut cursor = node.walk();
        if let Some(inner) = node
            .named_children(&mut cursor)
            .find(|c| c.kind() != "comment")
        {
            node = inner;
        } else {
            break;
        }
    }
    node
}

/// Extracts and strips `ah("...")` from `Annotated[T, ..., ah("...")]` (including nested wrappers
/// such as `Final[Annotated[T, ah("...")]]`, `ClassVar[Annotated[T, ah("...")]]`, or `Annotated[T, ah("...")] | None`).
fn extract_type_and_ah_comment(
    type_node: Node,
    source: &str,
    matcher: &AhMatcher,
) -> Result<(String, Option<String>)> {
    let mut found_ah: Option<String> = None;
    let rewritten = rewrite_type_node_for_ah(type_node, source, matcher, &mut found_ah)?;
    Ok((rewritten, found_ah))
}

fn rewrite_type_node_for_ah(
    raw_node: Node,
    source: &str,
    matcher: &AhMatcher,
    found_ah: &mut Option<String>,
) -> Result<String> {
    let node = unwrap_type_wrapper(raw_node);
    match node.kind() {
        "generic_type" | "subscript" => {
            let (val_txt, sub_args): (String, Vec<Node>) = if node.kind() == "generic_type" {
                let mut cursor = node.walk();
                let mut children = node
                    .named_children(&mut cursor)
                    .filter(|c| c.kind() != "comment");
                let Some(head) = children.next() else {
                    return Ok(clean_code_slice(node, source));
                };
                let Some(tp) = children.find(|c| c.kind() == "type_parameter") else {
                    return Ok(clean_code_slice(node, source));
                };
                let mut tc = tp.walk();
                let args: Vec<Node> = tp
                    .named_children(&mut tc)
                    .filter(|c| c.kind() != "comment")
                    .collect();
                (clean_code_slice(head, source), args)
            } else {
                let Some(val_node) = node.child_by_field_name("value") else {
                    return Ok(clean_code_slice(node, source));
                };
                let mut cursor = node.walk();
                let args: Vec<Node> = node
                    .named_children(&mut cursor)
                    .filter(|&c| c != val_node && c.kind() != "comment")
                    .collect();
                (clean_code_slice(val_node, source), args)
            };

            let is_annotated = val_txt == "Annotated" || val_txt.ends_with(".Annotated");
            if is_annotated && sub_args.len() >= 2 {
                let base_str = rewrite_type_node_for_ah(sub_args[0], source, matcher, found_ah)?;
                let mut kept_meta = Vec::new();

                for &raw_meta in &sub_args[1..] {
                    let meta = unwrap_type_wrapper(raw_meta);
                    let line = meta.start_position().row + 1;
                    if matcher.is_ah_callee(meta, source) {
                        bail!(
                            "line {line}: ah inside Annotated[...] must be called with a summary string, e.g. ah(\"...\")"
                        );
                    }
                    if meta.kind() == "call"
                        && let Some(func) = meta.child_by_field_name("function")
                        && matcher.is_ah_callee(func, source)
                    {
                        let summary = parse_and_validate_ah_call(meta, source)?;
                        if found_ah.is_some() {
                            bail!("line {line}: duplicate ah() annotation in type expression");
                        }
                        *found_ah = Some(summary);
                    } else {
                        kept_meta.push(clean_code_slice(meta, source));
                    }
                }

                if kept_meta.is_empty() {
                    return Ok(base_str);
                }
                return Ok(format!("{val_txt}[{base_str}, {}]", kept_meta.join(", ")));
            }

            // Recurse into wrapper generics like `Final[Annotated[...]]`, `ClassVar[...]`, `Optional[...]`
            if !sub_args.is_empty() {
                let mut arg_strs = Vec::with_capacity(sub_args.len());
                for arg in sub_args {
                    arg_strs.push(rewrite_type_node_for_ah(arg, source, matcher, found_ah)?);
                }
                return Ok(format!("{val_txt}[{}]", arg_strs.join(", ")));
            }
            Ok(clean_code_slice(node, source))
        }
        "union_type" => {
            let mut cursor = node.walk();
            let parts: Vec<Node> = node
                .named_children(&mut cursor)
                .filter(|c| c.kind() != "comment")
                .collect();
            if parts.len() >= 2 {
                let mut rendered = Vec::with_capacity(parts.len());
                for p in parts {
                    rendered.push(rewrite_type_node_for_ah(p, source, matcher, found_ah)?);
                }
                return Ok(rendered.join(" | "));
            }
            Ok(clean_code_slice(node, source))
        }
        "binary_operator" => {
            let left = node.child_by_field_name("left");
            let right = node.child_by_field_name("right");
            if let (Some(l), Some(r)) = (left, right) {
                let op_slice = collapse_whitespace(&source[l.end_byte()..r.start_byte()]);
                if op_slice == "|" {
                    let ls = rewrite_type_node_for_ah(l, source, matcher, found_ah)?;
                    let rs = rewrite_type_node_for_ah(r, source, matcher, found_ah)?;
                    return Ok(format!("{ls} | {rs}"));
                }
            }
            Ok(clean_code_slice(node, source))
        }
        _ => Ok(clean_code_slice(node, source)),
    }
}

fn collect_target_identifiers(lhs: Node, source: &str, names: &mut Vec<String>) {
    match lhs.kind() {
        "identifier" => {
            let name = source[lhs.byte_range()].trim();
            if name != "_" && !name.is_empty() {
                names.push(name.to_string());
            }
        }
        "pattern_list" | "tuple_pattern" | "list_pattern" | "parenthesized_expression" => {
            let mut cursor = lhs.walk();
            for child in lhs.named_children(&mut cursor) {
                collect_target_identifiers(child, source, names);
            }
        }
        "list_splat_pattern" => {
            let mut cursor = lhs.walk();
            for child in lhs.named_children(&mut cursor) {
                collect_target_identifiers(child, source, names);
            }
        }
        _ => {}
    }
}

/// Produces a concise, syntactically balanced value summary for constants/expressions
/// while collapsing huge collection/string literals (`<dict: N items>`, `<str: N bytes>`)
/// and summarizing oversized call arguments (`frozenset(<set: N items>)`, `re.compile(<str: N bytes>)`)
/// so output never contains dangling unclosed quotes or parentheses.
fn summarize_value(val_node: Node, source: &str) -> String {
    summarize_value_with_limit(val_node, source, 140)
}

fn summarize_value_with_limit(val_node: Node, source: &str, max_chars: usize) -> String {
    let cleaned = clean_code_slice(val_node, source);
    if cleaned.chars().count() <= max_chars {
        return cleaned;
    }

    match val_node.kind() {
        "parenthesized_expression" => {
            let mut cursor = val_node.walk();
            let mut inner_nodes = val_node
                .named_children(&mut cursor)
                .filter(|c| c.kind() != "comment");
            if let Some(first) = inner_nodes.next()
                && inner_nodes.next().is_none()
            {
                return summarize_value_with_limit(first, source, max_chars);
            }
            format!("<expr: {} chars>", cleaned.chars().count())
        }
        "dictionary" => {
            let count = count_collection_items(val_node);
            format!("<dict: {count} items>")
        }
        "list" => {
            let count = count_collection_items(val_node);
            format!("<list: {count} items>")
        }
        "set" => {
            let count = count_collection_items(val_node);
            format!("<set: {count} items>")
        }
        "tuple" => {
            let count = count_collection_items(val_node);
            format!("<tuple: {count} items>")
        }
        "string" | "concatenated_string" => {
            let len = source[val_node.byte_range()].len();
            format!("<str: {len} bytes>")
        }
        "list_comprehension" => "<list_comp>".to_string(),
        "dictionary_comprehension" => "<dict_comp>".to_string(),
        "set_comprehension" => "<set_comp>".to_string(),
        "generator_expression" => "<gen_expr>".to_string(),
        "call" => summarize_oversized_call(val_node, source, max_chars),
        "conditional_expression" => {
            format!("<ternary_expr: {} chars>", cleaned.chars().count())
        }
        _ => {
            format!("<expr: {} chars>", cleaned.chars().count())
        }
    }
}

fn summarize_oversized_call(call_node: Node, source: &str, max_chars: usize) -> String {
    let callee = call_node
        .child_by_field_name("function")
        .map(|f| clean_code_slice(f, source))
        .unwrap_or_else(|| "call".to_string());

    let Some(args_node) = call_node.child_by_field_name("arguments") else {
        return format!("<call: {callee}(...)>");
    };

    // Python allows `foo(x for x in items)` where `arguments` IS a `generator_expression` directly.
    if args_node.kind() == "generator_expression" {
        let candidate = format!("{callee}(<gen_expr>)");
        if candidate.chars().count() <= max_chars {
            return candidate;
        }
        return format!("<call: {callee}(1 arg)>");
    }

    let mut arg_parts = Vec::new();
    let mut cursor = args_node.walk();
    for arg in args_node.named_children(&mut cursor) {
        if arg.kind() == "comment" {
            continue;
        }
        let part = if arg.kind() == "keyword_argument" {
            let k = arg
                .child_by_field_name("name")
                .map(|n| clean_code_slice(n, source))
                .unwrap_or_default();
            let v = arg
                .child_by_field_name("value")
                .map(|n| summarize_value_with_limit(n, source, 48))
                .unwrap_or_default();
            format!("{k}={v}")
        } else {
            summarize_value_with_limit(arg, source, 48)
        };
        arg_parts.push(part);
    }

    let candidate = format!("{callee}({})", arg_parts.join(", "));
    if candidate.chars().count() <= max_chars {
        candidate
    } else {
        let n = arg_parts.len();
        let unit = if n == 1 { "arg" } else { "args" };
        format!("<call: {callee}({n} {unit})>")
    }
}

fn count_collection_items(node: Node) -> usize {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|c| c.kind() != "comment")
        .count()
}

/// Recovers valid column-0 top-level definitions (`def`, `class`, `@decorator`, `type`)
/// that `tree-sitter` wrapped inside a root-level `ERROR` node due to a nearby syntax error.
fn recover_column_zero_definitions_from_error(
    error_node: Node,
    source: &str,
    matcher: &AhMatcher,
    data: &mut ParsedFileData,
) -> Result<()> {
    let mut cursor = error_node.walk();
    for child in error_node.named_children(&mut cursor) {
        if child.start_position().column != 0 {
            continue;
        }
        match child.kind() {
            "function_definition" => {
                if let Some(func) = parse_function_def(child, child, &[], None, source, matcher)? {
                    data.functions.push(func);
                }
            }
            "class_definition" => {
                if let Some(cls) = parse_class_def(child, child, &[], None, source, matcher)? {
                    data.classes.push(cls);
                }
            }
            "decorated_definition" => {
                let (decorators, ah_summary) = extract_decorators_and_ah(child, source, matcher)?;
                if let Some(def) = child.child_by_field_name("definition") {
                    match def.kind() {
                        "function_definition" => {
                            if let Some(func) = parse_function_def(
                                def,
                                child,
                                &decorators,
                                ah_summary,
                                source,
                                matcher,
                            )? {
                                data.functions.push(func);
                            }
                        }
                        "class_definition" => {
                            if let Some(cls) = parse_class_def(
                                def,
                                child,
                                &decorators,
                                ah_summary,
                                source,
                                matcher,
                            )? {
                                data.classes.push(cls);
                            }
                        }
                        _ => {}
                    }
                }
            }
            "type_alias_statement" => {
                if let Some(var) = extract_type_alias_stmt(child, source, matcher)? {
                    data.variables.push(var);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn count_error_nodes(root: Node) -> usize {
    let mut count = 0;
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.is_error() || node.is_missing() {
            count += 1;
        }
        if node.has_error() {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                stack.push(child);
            }
        }
    }
    count
}

fn top_level_error_bytes(root: Node) -> usize {
    let mut total = 0;
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        if child.has_error() {
            total += child.byte_range().len();
        }
    }
    total
}

/// Quote- and bracket-aware line-preserving pass that wraps single-line unparenthesized
/// tuple-unpacking RHS expressions (`g = 1, *"ten"` -> `g = (1, *"ten")`) so `tree-sitter-python`
/// parses PEP 448 tuple splats without entering a multi-line error cascade.
fn parenthesize_unparenthesized_tuple_splats(source: &str) -> Option<String> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut depth = 0usize;
    let mut in_str: Option<(u8, bool)> = None; // (quote_byte, is_triple)
    let mut replacements: Vec<(usize, usize)> = Vec::new();

    while i < len {
        // Handle active string state (including multiline triple-quoted strings)
        if let Some((q, triple)) = in_str {
            if bytes[i] == b'\\' {
                i = (i + 2).min(len);
                continue;
            }
            if triple {
                if i + 2 < len && bytes[i] == q && bytes[i + 1] == q && bytes[i + 2] == q {
                    in_str = None;
                    i += 3;
                    continue;
                }
            } else if bytes[i] == q || bytes[i] == b'\n' {
                in_str = None;
                i += 1;
                continue;
            }
            i += 1;
            continue;
        }

        // At start of a physical line (or byte 0) with bracket depth == 0, inspect this line.
        let at_line_start = i == 0 || bytes[i - 1] == b'\n';
        if at_line_start && depth == 0 {
            let line_start = i;
            let mut j = line_start;
            let mut line_depth = 0usize;
            let mut line_str: Option<(u8, bool)> = None;
            let mut assign_rhs_start: Option<usize> = None;
            let mut has_depth0_comma_in_rhs = false;
            let mut has_depth0_splat_in_rhs = false;
            let mut has_depth0_colon_or_semi_in_rhs = false;
            let mut expect_rhs_item_start = false;
            let mut comment_or_eol = len;
            let mut escaped_newline = false;

            while j < len && bytes[j] != b'\n' {
                if let Some((q, triple)) = line_str {
                    if bytes[j] == b'\\' {
                        if j + 1 < len && bytes[j + 1] != b'\n' {
                            j += 2;
                            continue;
                        }
                    } else if triple {
                        if j + 2 < len && bytes[j] == q && bytes[j + 1] == q && bytes[j + 2] == q {
                            line_str = None;
                            j += 3;
                            continue;
                        }
                    } else if bytes[j] == q {
                        line_str = None;
                        j += 1;
                        continue;
                    }
                    j += 1;
                    continue;
                }

                let b = bytes[j];
                if b == b'#' {
                    comment_or_eol = j;
                    break;
                }
                if b == b'\\' {
                    let mut k = j + 1;
                    if k < len && bytes[k] == b'\r' {
                        k += 1;
                    }
                    if k == len || bytes[k] == b'\n' {
                        escaped_newline = true;
                    }
                }
                if b == b'\'' || b == b'"' {
                    let triple = j + 2 < len && bytes[j + 1] == b && bytes[j + 2] == b;
                    line_str = Some((b, triple));
                    expect_rhs_item_start = false;
                    j += if triple { 3 } else { 1 };
                    continue;
                }
                match b {
                    b'(' | b'[' | b'{' => {
                        line_depth += 1;
                        expect_rhs_item_start = false;
                    }
                    b')' | b']' | b'}' => {
                        line_depth = line_depth.saturating_sub(1);
                        expect_rhs_item_start = false;
                    }
                    b'=' if line_depth == 0 && !has_depth0_colon_or_semi_in_rhs => {
                        let prev = if j > line_start { bytes[j - 1] } else { b' ' };
                        let next = if j + 1 < len { bytes[j + 1] } else { b' ' };
                        let is_compound_or_cmp = matches!(
                            prev,
                            b'=' | b'!'
                                | b'<'
                                | b'>'
                                | b':'
                                | b'+'
                                | b'-'
                                | b'*'
                                | b'/'
                                | b'%'
                                | b'&'
                                | b'|'
                                | b'^'
                                | b'@'
                        ) || next == b'=';
                        if !is_compound_or_cmp {
                            assign_rhs_start = Some(j + 1);
                            has_depth0_comma_in_rhs = false;
                            has_depth0_splat_in_rhs = false;
                            expect_rhs_item_start = true;
                        }
                    }
                    b':' | b';' if line_depth == 0 && assign_rhs_start.is_some() => {
                        has_depth0_colon_or_semi_in_rhs = true;
                        expect_rhs_item_start = false;
                    }
                    b',' if line_depth == 0 && assign_rhs_start.is_some() => {
                        has_depth0_comma_in_rhs = true;
                        expect_rhs_item_start = true;
                    }
                    b'*' if line_depth == 0 && expect_rhs_item_start => {
                        let next = if j + 1 < len { bytes[j + 1] } else { b' ' };
                        if next != b'*' && next != b'=' {
                            has_depth0_splat_in_rhs = true;
                        }
                        expect_rhs_item_start = false;
                    }
                    b' ' | b'\t' | b'\r' => {}
                    _ => {
                        if line_depth == 0 && assign_rhs_start.is_some() {
                            expect_rhs_item_start = false;
                        }
                    }
                }
                j += 1;
            }
            if comment_or_eol == len && j < len {
                comment_or_eol = j;
            }

            if line_str.is_none()
                && line_depth == 0
                && !escaped_newline
                && !has_depth0_colon_or_semi_in_rhs
                && has_depth0_comma_in_rhs
                && has_depth0_splat_in_rhs
                && let Some(rhs_raw_start) = assign_rhs_start
            {
                let mut s = rhs_raw_start;
                while s < comment_or_eol && matches!(bytes[s], b' ' | b'\t') {
                    s += 1;
                }
                let mut e = comment_or_eol;
                while e > s && matches!(bytes[e - 1], b' ' | b'\t' | b'\r') {
                    e -= 1;
                }
                if e > s {
                    replacements.push((s, e));
                }
            }
        }

        // Advance normal outer scanner by one token/char
        let b = bytes[i];
        if b == b'#' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'\'' || b == b'"' {
            let triple = i + 2 < len && bytes[i + 1] == b && bytes[i + 2] == b;
            in_str = Some((b, triple));
            i += if triple { 3 } else { 1 };
            continue;
        }
        match b {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }

    if replacements.is_empty() {
        return None;
    }

    let mut out = String::with_capacity(source.len() + replacements.len() * 2);
    let mut cursor = 0usize;
    for (s, e) in replacements {
        out.push_str(&source[cursor..s]);
        out.push('(');
        out.push_str(&source[s..e]);
        out.push(')');
        cursor = e;
    }
    out.push_str(&source[cursor..]);
    Some(out)
}

// ─────────────────────────────────────────────────────────────────────────────
// Call-Scope Extraction (for `-t` / `--tree`) & AST Folding Spans (for `-s`)
// ─────────────────────────────────────────────────────────────────────────────

fn collect_file_call_scopes(
    root: Node,
    source: &str,
    matcher: &AhMatcher,
    data: &mut ParsedFileData,
) {
    let mut class_chain = Vec::new();
    walk_container_for_call_scopes(root, source, matcher, &mut class_chain, data);
}

fn walk_container_for_call_scopes(
    container: Node,
    source: &str,
    matcher: &AhMatcher,
    class_chain: &mut Vec<String>,
    data: &mut ParsedFileData,
) {
    let mut cursor = container.walk();
    for child in container.named_children(&mut cursor) {
        if child.kind() == "comment" {
            continue;
        }
        match child.kind() {
            "function_definition" => {
                extract_function_call_scope(child, child, None, source, matcher, class_chain, data);
            }
            "class_definition" => {
                extract_class_call_scopes(child, None, source, matcher, class_chain, data);
            }
            "decorated_definition" => {
                if let Some(def) = child.child_by_field_name("definition") {
                    match def.kind() {
                        "function_definition" => {
                            extract_function_call_scope(
                                def,
                                child,
                                Some(child),
                                source,
                                matcher,
                                class_chain,
                                data,
                            );
                        }
                        "class_definition" => {
                            extract_class_call_scopes(
                                def,
                                Some(child),
                                source,
                                matcher,
                                class_chain,
                                data,
                            );
                        }
                        _ => {}
                    }
                }
            }
            "if_statement" | "elif_clause" | "else_clause" | "try_statement" | "except_clause"
            | "finally_clause" | "with_statement" | "for_statement" | "while_statement"
            | "match_statement" | "case_clause" | "block" => {
                // Scan header expressions (e.g. `if check():`, `for x in get_items():`, `with open_ctx() as c:`)
                // as script-level calls before descending into statement blocks that may also hold defs/classes.
                collect_header_calls_and_descend(child, source, matcher, class_chain, data);
            }
            "ERROR" if class_chain.is_empty() => {
                walk_container_for_call_scopes(child, source, matcher, class_chain, data);
            }
            _ => {
                // Module-level or class-body-level statements execute at script import/run time.
                if class_chain.is_empty() {
                    record_var_type_bindings_from_node(child, source, &mut data.script_var_types);
                }
                collect_expr_calls(child, source, matcher, &mut data.script_calls);
            }
        }
    }
}

fn collect_header_calls_and_descend(
    stmt: Node,
    source: &str,
    matcher: &AhMatcher,
    class_chain: &mut Vec<String>,
    data: &mut ParsedFileData,
) {
    let mut cursor = stmt.walk();
    for child in stmt.named_children(&mut cursor) {
        if child.kind() == "comment" {
            continue;
        }
        if matches!(
            child.kind(),
            "block"
                | "elif_clause"
                | "else_clause"
                | "except_clause"
                | "finally_clause"
                | "case_clause"
        ) {
            walk_container_for_call_scopes(child, source, matcher, class_chain, data);
        } else {
            if class_chain.is_empty() {
                record_var_type_bindings_from_node(child, source, &mut data.script_var_types);
            }
            collect_expr_calls(child, source, matcher, &mut data.script_calls);
        }
    }
}

fn extract_class_call_scopes(
    class_node: Node,
    decorated_outer: Option<Node>,
    source: &str,
    matcher: &AhMatcher,
    class_chain: &mut Vec<String>,
    data: &mut ParsedFileData,
) {
    if let Some(dec_outer) = decorated_outer {
        let mut dc = dec_outer.walk();
        for c in dec_outer.named_children(&mut dc) {
            if c.kind() == "decorator" {
                collect_expr_calls(c, source, matcher, &mut data.script_calls);
            }
        }
    }
    if let Some(sc) = class_node.child_by_field_name("superclasses") {
        collect_expr_calls(sc, source, matcher, &mut data.script_calls);
    }

    let Some(name_node) = class_node.child_by_field_name("name") else {
        return;
    };
    let cls_name = source[name_node.byte_range()].trim().to_string();
    if cls_name.is_empty() {
        return;
    }

    if let Some(body) = class_node.child_by_field_name("body") {
        class_chain.push(cls_name);
        walk_container_for_call_scopes(body, source, matcher, class_chain, data);
        class_chain.pop();
    }
}

fn extract_function_call_scope(
    func_node: Node,
    outer_node: Node,
    decorated_outer: Option<Node>,
    source: &str,
    matcher: &AhMatcher,
    class_chain: &[String],
    data: &mut ParsedFileData,
) {
    let Some(name_node) = func_node.child_by_field_name("name") else {
        return;
    };
    let func_name = source[name_node.byte_range()].trim().to_string();
    if func_name.is_empty() {
        return;
    }

    let mut scope = FunctionCallScope {
        class_chain: class_chain.to_vec(),
        func_name,
        start_line: outer_node.start_position().row + 1,
        local_types: Vec::new(),
        local_defs: Vec::new(),
        calls: Vec::new(),
    };

    // 1. Decorator calls/dependencies (e.g. `@router.post(..., dependencies=[Depends(auth)])`)
    if let Some(dec_outer) = decorated_outer {
        let mut dc = dec_outer.walk();
        for c in dec_outer.named_children(&mut dc) {
            if c.kind() == "decorator" {
                collect_expr_calls(c, source, matcher, &mut scope.calls);
            }
        }
    }

    // 2. Parameters: extract parameter type annotations AND scan defaults/`Depends(...)` metadata
    if let Some(params) = func_node.child_by_field_name("parameters") {
        extract_param_types(params, source, &mut scope.local_types);
        collect_expr_calls(params, source, matcher, &mut scope.calls);
    }

    // 3. Function body: walk all statements (including nested closures/lambdas) for local types & calls
    if let Some(body) = func_node.child_by_field_name("body") {
        walk_function_body_for_calls(body, source, matcher, &mut scope);
    }

    data.function_call_scopes.push(scope);
}

fn extract_param_types(params_node: Node, source: &str, out: &mut Vec<(String, String)>) {
    let mut cursor = params_node.walk();
    for child in params_node.named_children(&mut cursor) {
        match child.kind() {
            "typed_parameter" | "typed_default_parameter" => {
                let mut param_name = None;
                let ty_node = child.child_by_field_name("type");
                let mut sub_c = child.walk();
                for sub in child.named_children(&mut sub_c) {
                    if sub.kind() == "identifier" {
                        param_name = Some(source[sub.byte_range()].trim().to_string());
                        break;
                    }
                }
                if let (Some(p_name), Some(t_node)) = (param_name, ty_node)
                    && p_name != "self"
                    && p_name != "cls"
                    && let Some(base_ty) = extract_primary_nominal_type(t_node, source)
                {
                    out.push((p_name, base_ty));
                }
            }
            _ => {}
        }
    }
}

fn walk_function_body_for_calls(
    root_body: Node,
    source: &str,
    matcher: &AhMatcher,
    scope: &mut FunctionCallScope,
) {
    let mut stack = vec![root_body];
    while let Some(node) = stack.pop() {
        if node.kind() == "comment" {
            continue;
        }
        // Record nested local function/class definitions so bare calls to `_local_helper()`
        // aren't misattributed to an unrelated module's `_local_helper`, while STILL descending
        // into their bodies so external calls made inside closures/lambdas are captured!
        if matches!(node.kind(), "function_definition" | "class_definition")
            && let Some(n_node) = node.child_by_field_name("name")
        {
            let local_name = source[n_node.byte_range()].trim();
            if !local_name.is_empty() {
                scope.local_defs.push(local_name.to_string());
            }
        }

        record_var_type_bindings_from_node(node, source, &mut scope.local_types);
        record_single_node_call_or_attr(node, source, matcher, &mut scope.calls);

        let mut cursor = node.walk();
        let children: Vec<Node> = node.named_children(&mut cursor).collect();
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
}

fn record_var_type_bindings_from_node(node: Node, source: &str, out: &mut Vec<(String, String)>) {
    match node.kind() {
        "assignment" => {
            let Some(left) = node.child_by_field_name("left") else {
                return;
            };
            if left.kind() != "identifier" {
                return;
            }
            let var_name = source[left.byte_range()].trim();
            if var_name.is_empty() || var_name == "_" {
                return;
            }
            if let Some(ty_node) = node.child_by_field_name("type")
                && let Some(base_ty) = extract_primary_nominal_type(ty_node, source)
            {
                out.push((var_name.to_string(), base_ty));
                return;
            }
            if let Some(right) = node.child_by_field_name("right")
                && let Some(inferred) = infer_constructed_type_from_expr(right, source)
            {
                out.push((var_name.to_string(), inferred));
            }
        }
        "with_item" => {
            // `with OrderClient(...) as client:` -> in tree-sitter-python, `value` is `as_pattern` (`expr as alias`)
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if child.kind() == "as_pattern" {
                    let alias = child.child_by_field_name("alias");
                    let mut ac = child.walk();
                    let first_expr = child
                        .named_children(&mut ac)
                        .find(|&c| Some(c) != alias && c.kind() != "comment");
                    if let (Some(expr_n), Some(alias_n)) = (first_expr, alias) {
                        let alias_name = source[alias_n.byte_range()].trim();
                        if !alias_name.is_empty()
                            && !alias_name.contains('.')
                            && let Some(inferred) = infer_constructed_type_from_expr(expr_n, source)
                        {
                            out.push((alias_name.to_string(), inferred));
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

/// Extracts the primary nominal class/type path from a type annotation
/// (e.g. `Annotated[OrderService | None, ...]` -> `Some("OrderService")`,
/// `"OrderService | None"` -> `Some("OrderService")`,
/// `Optional[pkg.ZPayClient]` -> `Some("pkg.ZPayClient")`).
pub fn extract_primary_nominal_type(type_node: Node, source: &str) -> Option<String> {
    let node = unwrap_type_wrapper(type_node);
    let raw = clean_code_slice(node, source);
    let primary = super::extract_type_str_primary(&raw);
    (!primary.is_empty()).then_some(primary)
}

/// Infers `OrderService` or `pkg.OrderService` from `OrderService(...)`, `await OrderService(...)`,
/// `cached or OrderService(...)`, or `OrderService(...) if cond else None`.
fn infer_constructed_type_from_expr(mut expr: Node, source: &str) -> Option<String> {
    loop {
        match expr.kind() {
            "await" => {
                let mut c = expr.walk();
                expr = expr
                    .named_children(&mut c)
                    .find(|n| n.kind() != "comment")?;
            }
            "parenthesized_expression" => {
                let mut c = expr.walk();
                let mut inner = expr
                    .named_children(&mut c)
                    .filter(|n| n.kind() != "comment");
                let first = inner.next()?;
                if inner.next().is_some() {
                    return None;
                }
                expr = first;
            }
            "boolean_operator" => {
                let left = expr
                    .child_by_field_name("left")
                    .and_then(|l| infer_constructed_type_from_expr(l, source));
                let right = expr
                    .child_by_field_name("right")
                    .and_then(|r| infer_constructed_type_from_expr(r, source));
                let is_and = expr
                    .child_by_field_name("operator")
                    .is_some_and(|op| source[op.byte_range()].trim() == "and");
                return if is_and {
                    right.or(left)
                } else {
                    left.or(right)
                };
            }
            "conditional_expression" => {
                let mut c = expr.walk();
                let named: Vec<Node> = expr
                    .named_children(&mut c)
                    .filter(|n| n.kind() != "comment")
                    .collect();
                if named.len() == 3 {
                    return infer_constructed_type_from_expr(named[0], source)
                        .or_else(|| infer_constructed_type_from_expr(named[2], source));
                }
                return None;
            }
            _ => break,
        }
    }
    if expr.kind() == "call" {
        let func = expr.child_by_field_name("function")?;
        let dotted = normalize_callee_expr(func, source)?;
        let last_seg = dotted.rsplit('.').next().unwrap_or(&dotted);
        // Heuristic: Python class constructors start with an uppercase ASCII letter (or resolve via class table later).
        if last_seg
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_uppercase())
        {
            return Some(dotted);
        }
    }
    None
}

fn collect_expr_calls(
    root_expr: Node,
    source: &str,
    matcher: &AhMatcher,
    out: &mut Vec<RawCallSite>,
) {
    let mut stack = vec![root_expr];
    while let Some(node) = stack.pop() {
        if node.kind() == "comment" {
            continue;
        }
        record_single_node_call_or_attr(node, source, matcher, out);

        let mut cursor = node.walk();
        let children: Vec<Node> = node.named_children(&mut cursor).collect();
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
}

fn record_single_node_call_or_attr(
    node: Node,
    source: &str,
    matcher: &AhMatcher,
    out: &mut Vec<RawCallSite>,
) {
    match node.kind() {
        "call" => {
            let Some(func) = node.child_by_field_name("function") else {
                return;
            };
            if matcher.is_ah_callee(func, source) {
                return;
            }
            let line = node.start_position().row + 1;
            if let Some(callee) = normalize_callee_expr(func, source) {
                out.push(RawCallSite {
                    callee,
                    is_direct_call: true,
                    is_attr_access: false,
                    line,
                });
            }

            // Also inspect direct identifier / dotted-attribute callback arguments
            // (e.g. `Depends(data.Process.jwt_admin_id_mfapi)`, `Thread(target=self._run)`).
            if let Some(args) = node.child_by_field_name("arguments")
                && args.kind() == "argument_list"
            {
                let mut ac = args.walk();
                for arg in args.named_children(&mut ac) {
                    if arg.kind() == "comment" {
                        continue;
                    }
                    let val_node = if arg.kind() == "keyword_argument" {
                        arg.child_by_field_name("value")
                    } else {
                        Some(arg)
                    };
                    if let Some(v) = val_node
                        && matches!(v.kind(), "identifier" | "attribute")
                        && !matcher.is_ah_callee(v, source)
                        && let Some(cb) = normalize_callee_expr(v, source)
                        && !matches!(
                            cb.as_str(),
                            "self" | "cls" | "True" | "False" | "None" | "Ellipsis"
                        )
                    {
                        out.push(RawCallSite {
                            callee: cb,
                            is_direct_call: false,
                            is_attr_access: false,
                            line: v.start_position().row + 1,
                        });
                    }
                }
            }
        }
        "attribute" => {
            // Capture standalone 2-segment `obj.prop` attribute reads (not the callee of a `call`
            // and not an intermediate prefix of `a.b.c`) so `@property` invocations are linked!
            let is_callee_of_call = node.parent().is_some_and(|p| {
                p.kind() == "call" && p.child_by_field_name("function") == Some(node)
            });
            let is_prefix_of_attr = node.parent().is_some_and(|p| {
                p.kind() == "attribute" && p.child_by_field_name("object") == Some(node)
            });
            if !is_callee_of_call
                && !is_prefix_of_attr
                && let Some(dotted) = normalize_callee_expr(node, source)
                && dotted.matches('.').count() == 1
            {
                out.push(RawCallSite {
                    callee: dotted,
                    is_direct_call: false,
                    is_attr_access: true,
                    line: node.start_position().row + 1,
                });
            }
        }
        _ => {}
    }
}

pub(crate) fn normalize_callee_expr(mut node: Node, source: &str) -> Option<String> {
    while matches!(
        node.kind(),
        "parenthesized_expression" | "await" | "list_splat" | "dictionary_splat"
    ) {
        let mut c = node.walk();
        node = node
            .named_children(&mut c)
            .find(|n| n.kind() != "comment")?;
    }

    match node.kind() {
        "identifier" => {
            let s = source[node.byte_range()].trim();
            if s.is_empty() {
                None
            } else {
                Some(s.to_string())
            }
        }
        "attribute" => {
            let obj = node.child_by_field_name("object")?;
            let attr = node.child_by_field_name("attribute")?;
            let attr_name = source[attr.byte_range()].trim();
            if attr_name.is_empty() {
                return None;
            }

            // Unwrap parenthesized / awaited / splatted object
            let mut inner_obj = obj;
            while matches!(
                inner_obj.kind(),
                "parenthesized_expression" | "await" | "list_splat" | "dictionary_splat"
            ) {
                let mut c = inner_obj.walk();
                inner_obj = inner_obj
                    .named_children(&mut c)
                    .find(|n| n.kind() != "comment")?;
            }

            // Handle `super().method(...)` and `MyClass(...).method(...)`
            if inner_obj.kind() == "call" {
                let inner_fn = inner_obj.child_by_field_name("function")?;
                let fn_name = normalize_callee_expr(inner_fn, source)?;
                if fn_name == "super" {
                    return Some(format!("super().{attr_name}"));
                }
                return Some(format!("{fn_name}.{attr_name}"));
            }

            let prefix = normalize_callee_expr(inner_obj, source)?;
            Some(format!("{prefix}.{attr_name}"))
        }
        _ => None,
    }
}

/// Extracts direct child `def` / `class` definition spans `(start_line, end_line, short_signature)`
/// inside a target script (`module`), `class` body, or `function` body for `-s` default folding.
pub fn extract_foldable_child_defs(
    source: &str,
    target_kind: &str,
    target_lines: [usize; 2],
) -> Result<Vec<(usize, usize, String)>> {
    let (tree, normalized) = parse_tree_for_analysis(source)?;
    let active_source = normalized.as_deref().unwrap_or(source);

    let root = tree.root_node();
    let container = match target_kind {
        "script" => Some(root),
        "class" => find_def_body_at_line(root, "class_definition", target_lines[0]),
        "function" | "method" => {
            find_def_body_at_line(root, "function_definition", target_lines[0])
        }
        _ => None,
    };

    let Some(container_node) = container else {
        return Ok(Vec::new());
    };

    let mut spans = Vec::new();
    collect_outermost_def_spans(container_node, active_source, &mut spans);
    spans.sort_by_key(|s| (s.0, s.1));
    Ok(spans)
}

fn find_def_body_at_line<'a>(
    root: Node<'a>,
    expected_def_kind: &str,
    target_start_line: usize,
) -> Option<Node<'a>> {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "decorated_definition" => {
                if node.start_position().row + 1 == target_start_line
                    && let Some(def) = node.child_by_field_name("definition")
                    && def.kind() == expected_def_kind
                {
                    return def.child_by_field_name("body");
                }
            }
            k if k == expected_def_kind => {
                let is_inside_same_line_decorated = node
                    .parent()
                    .is_some_and(|p| p.kind() == "decorated_definition");
                if !is_inside_same_line_decorated
                    && node.start_position().row + 1 == target_start_line
                {
                    return node.child_by_field_name("body");
                }
            }
            _ => {}
        }

        let mut cursor = node.walk();
        let children: Vec<Node> = node.named_children(&mut cursor).collect();
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    None
}

fn collect_outermost_def_spans(
    container: Node,
    source: &str,
    spans: &mut Vec<(usize, usize, String)>,
) {
    let mut cursor = container.walk();
    for child in container.named_children(&mut cursor) {
        if child.kind() == "comment" {
            continue;
        }
        match child.kind() {
            "function_definition" => {
                let label = format_def_fold_label(child, source);
                spans.push((
                    child.start_position().row + 1,
                    child.end_position().row + 1,
                    label,
                ));
            }
            "class_definition" => {
                let label = format_def_fold_label(child, source);
                spans.push((
                    child.start_position().row + 1,
                    child.end_position().row + 1,
                    label,
                ));
            }
            "decorated_definition" => {
                if let Some(def) = child.child_by_field_name("definition")
                    && matches!(def.kind(), "function_definition" | "class_definition")
                {
                    let label = format_def_fold_label(def, source);
                    spans.push((
                        child.start_position().row + 1,
                        child.end_position().row + 1,
                        label,
                    ));
                }
            }
            "if_statement" | "elif_clause" | "else_clause" | "try_statement" | "except_clause"
            | "finally_clause" | "with_statement" | "for_statement" | "while_statement"
            | "match_statement" | "case_clause" | "block" | "ERROR" => {
                collect_outermost_def_spans(child, source, spans);
            }
            _ => {}
        }
    }
}

fn format_def_fold_label(def_node: Node, source: &str) -> String {
    let name = def_node
        .child_by_field_name("name")
        .map(|n| source[n.byte_range()].trim())
        .unwrap_or("<anonymous>");
    match def_node.kind() {
        "class_definition" => format!("class {name}"),
        "function_definition" => {
            let mut c = def_node.walk();
            let is_async = def_node.children(&mut c).any(|n| n.kind() == "async");
            if is_async {
                format!("async def {name}")
            } else {
                format!("def {name}")
            }
        }
        _ => name.to_string(),
    }
}
