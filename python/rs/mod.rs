pub mod callgraph;
pub mod change;
pub mod parser;
pub mod refs;
pub mod scanner;
pub mod see;
pub mod stdlib;
pub mod tidy;

use crate::lang::LanguagePackDescriptor;

pub const PYTHON_ROOT_MARKERS: &[&str] = &[
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "requirements.txt",
    "Pipfile",
];

pub const PYTHON_EXTENSIONS: &[&str] = &[".py", ".pyi"];

pub const PYTHON_PACK_STANDARDS: &str = "\
### Language Pack `[py]` — Python Coding & Quality Standards
- **Project Root Markers**: `pyproject.toml`, `setup.py`, `setup.cfg`, `requirements.txt`, or `Pipfile`.
- **PEP 8 Identifiers & Indentation**: classes MUST use `CapWords` ( `N801` ); functions and methods MUST use `snake_case` ( `N802` ); indentation MUST use 4 spaces ( no tabs ).
- **Prefix-Clustering, High-Frequency Front-Loading & Physical Proximity**: symbols belonging to the same domain SHOULD share a common leading prefix with the highest-frequency domain token placed first, kept in the same module and physically adjacent ( e.g. `wallet_a` immediately followed by `wallet_b`, then `count_total` followed by `count_reset`, avoiding `b_wallet` or interleaved unrelated definitions ).
- **Cohesive Encapsulation & Non-Mandatory Heuristic Advisories**: consolidate functions/methods with overlapping internal logic into a unified function or class; Round End ( `-n` ) and Build ( `-b` ) emit non-mandatory heuristic advisories ( naming overlap, cross-script dispersion, adjacency, prefix token order, logic overlap, and optional version reminders when version metadata exists ) — the detector may misidentify edge cases, so the AI evaluates and decides autonomously; prefer idiomatic stdlib primitives, tight comprehensions, and flat early-return control flow.
- **Concise `@ah(\"...\")` / `Annotated[T, ah(\"...\")]` Summaries ( `.whl` Fast-Path Primary; `# @ah: ...` Legacy Fallback )**: single-line only, strictly `<= 60` Unicode characters; prefer the `.whl` runtime ( `from auto_house import ah` ) for direct `O(1)` AST-node binding, `basedpyright` type safety, and runtime reflection, using `# @ah: <summary>` comments only in zero-dependency external repositories that omit `auto-house`; annotate only non-trivial modules, classes, functions, methods, or variables.
- **Restrained Native Comments & Inline Overrides**: use `\"\"\"...\"\"\"` and `#` sparingly for genuinely complex algorithms or invariants; inline suppression comments ( `# noqa: ...`, `# pyright: ignore[...]`, `# type: ignore[...]`, `# ah: ignore` ) are permitted when intentionally overriding a static lint or type diagnostic.
- **Python Quality & Failsafe Gates**: Round End ( `-n` ) and optional Build ( `-b` ) enforce PEP 8 spacing & naming, PEP 440/621 `pyproject.toml`, `<= 60`-char `@ah`, and failsafes `ruff` + `basedpyright` ( auto-provisioned into `~/.autohouse/packs/py/tools` by `ah -l py` when missing ).";

pub const PYTHON_PACK_VERSION: &str = "0.7.9";

pub const PYTHON_LANGUAGE_PACK: LanguagePackDescriptor = LanguagePackDescriptor {
    code: "py",
    name: "Python",
    version: PYTHON_PACK_VERSION,
    aliases: &["python"],
    extensions: PYTHON_EXTENSIONS,
    root_markers: PYTHON_ROOT_MARKERS,
    runtime_package: Some("auto-house"),
    annotation_import: Some("from auto_house import ah"),
    summary: "AST scanner, call tree, scoped editor, PEP 8/440/621 & Ruff/Basedpyright failsafes, and offline @ah runtime wheel injection",
    standards_markdown: PYTHON_PACK_STANDARDS,
};

fn unquote_entire_string_literal(s: &str) -> &str {
    let trimmed = s.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() < 2 {
        return trimmed;
    }
    let quote = bytes[0];
    if (quote != b'"' && quote != b'\'') || bytes[bytes.len() - 1] != quote {
        return trimmed;
    }
    let mut escaped = false;
    for (idx, &b) in bytes.iter().enumerate().skip(1) {
        if escaped {
            escaped = false;
            continue;
        }
        if b == b'\\' {
            escaped = true;
            continue;
        }
        if b == quote {
            if idx == bytes.len() - 1 {
                return trimmed[1..bytes.len() - 1].trim();
            }
            return trimmed;
        }
    }
    trimmed
}

/// Splits a stringified Python type expression by `delim` ( `'|'` or `','` ) only at top-level
/// bracket/paren/brace depth `0` outside `'...'` and `"..."` string literals.
pub(crate) fn split_top_level_type_delim(s: &str, delim: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    let mut start = 0usize;

    for (i, ch) in s.char_indices() {
        if let Some(q) = in_quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => in_quote = Some(ch),
            '[' | '(' | '{' => depth += 1,
            ']' | ')' | '}' => depth = depth.saturating_sub(1),
            c if c == delim && depth == 0 => {
                let seg = s[start..i].trim();
                if !seg.is_empty() {
                    out.push(seg);
                }
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    let tail = s[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

fn split_generic_head_and_inner(expr: &str) -> Option<(&str, Option<&str>)> {
    let mut depth = 0usize;
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    let mut first_open: Option<usize> = None;
    let mut matching_close: Option<usize> = None;

    for (i, ch) in expr.char_indices() {
        if let Some(q) = in_quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => in_quote = Some(ch),
            '[' => {
                if depth == 0 && first_open.is_none() {
                    first_open = Some(i);
                }
                depth += 1;
            }
            ']' => {
                if depth == 0 {
                    return None;
                }
                depth -= 1;
                if depth == 0 && first_open.is_some() && matching_close.is_none() {
                    matching_close = Some(i);
                }
            }
            '(' | '{' if first_open.is_none() => return None,
            _ => {}
        }
    }

    if depth != 0 || in_quote.is_some() {
        return None;
    }

    if let Some(open_idx) = first_open {
        let close_idx = matching_close?;
        if close_idx + 1 != expr.len() {
            return None;
        }
        let head = unquote_entire_string_literal(&expr[..open_idx]);
        let inner = expr[open_idx + 1..close_idx].trim();
        Some((head, Some(inner)))
    } else {
        Some((expr, None))
    }
}

fn is_valid_nominal_type_path(head: &str) -> bool {
    !head.is_empty()
        && head.split('.').all(|seg| {
            let mut chars = seg.chars();
            chars.next().is_some_and(|c| c.is_alphabetic() || c == '_')
                && chars.all(|c| c.is_alphanumeric() || c == '_')
        })
}

/// Resolves the primary nominal class/type path from a stringified Python type annotation
/// ( e.g. `None | OrderRepo`, `Final[OrderRepo | None]`, `Annotated[Order, ah("A | B, C")]`,
/// `typing.Optional["OrderRepo"]`, `Coroutine[Any, Any, Order]` ), returning `""` for builtins,
/// primitives, and `Annotated[int, Field(gt=0), ah("...")]` metadata wrappers.
pub(crate) fn extract_type_str_primary(raw: &str) -> String {
    let unquoted = unquote_entire_string_literal(raw);
    if unquoted.is_empty() {
        return String::new();
    }

    let arms = split_top_level_type_delim(unquoted, '|');
    if arms.len() > 1 {
        for arm in arms {
            let arm_clean = unquote_entire_string_literal(arm);
            if !arm_clean.is_empty() && arm_clean != "None" {
                let resolved = extract_type_str_primary(arm_clean);
                if !resolved.is_empty() {
                    return resolved;
                }
            }
        }
        return String::new();
    }

    let Some((head, inner_opt)) = split_generic_head_and_inner(unquoted) else {
        return String::new();
    };
    let short_head = head.rsplit('.').next().unwrap_or(head);

    if matches!(
        short_head,
        "Optional" | "Final" | "ClassVar" | "Annotated" | "Awaitable"
    ) {
        if let Some(inner) = inner_opt
            && let Some(first_arg) = split_top_level_type_delim(inner, ',').first()
        {
            return extract_type_str_primary(first_arg);
        }
        return String::new();
    }

    if short_head == "Coroutine" {
        if let Some(inner) = inner_opt
            && let Some(ret_arg) = split_top_level_type_delim(inner, ',').get(2)
        {
            return extract_type_str_primary(ret_arg);
        }
        return String::new();
    }

    if short_head == "Union" {
        if let Some(inner) = inner_opt {
            for cand in split_top_level_type_delim(inner, ',') {
                let ct = unquote_entire_string_literal(cand);
                if !ct.is_empty() && ct != "None" {
                    let resolved = extract_type_str_primary(ct);
                    if !resolved.is_empty() {
                        return resolved;
                    }
                }
            }
        }
        return String::new();
    }

    if matches!(
        short_head,
        "None"
            | "Any"
            | "object"
            | "int"
            | "str"
            | "float"
            | "bool"
            | "bytes"
            | "complex"
            | "dict"
            | "Dict"
            | "list"
            | "List"
            | "set"
            | "Set"
            | "frozenset"
            | "FrozenSet"
            | "tuple"
            | "Tuple"
            | "Sequence"
            | "MutableSequence"
            | "Iterable"
            | "AsyncIterable"
            | "Iterator"
            | "AsyncIterator"
            | "Collection"
            | "Mapping"
            | "MutableMapping"
            | "Callable"
            | "Literal"
            | "Type"
            | "type"
            | "NoReturn"
            | "Never"
            | "Self"
    ) {
        return String::new();
    }

    if is_valid_nominal_type_path(head) {
        head.to_string()
    } else {
        String::new()
    }
}

/// Extracts the primary nominal element/value type from a stringified collection or mapping
/// annotation ( e.g. `None | list[Order]`, `"list[Order] | None"`, `Optional[tuple[Order, int]]`,
/// `Union[None, list[Order]]`, `Annotated[dict[str, Order], ah("a, b")]` ), returning
/// `(nominal_type, is_dict_value)`.
pub(crate) fn extract_type_str_collection_inner(raw: &str) -> Option<(String, bool)> {
    let unquoted = unquote_entire_string_literal(raw);
    if unquoted.is_empty() {
        return None;
    }

    let arms = split_top_level_type_delim(unquoted, '|');
    if arms.len() > 1 {
        for arm in arms {
            let arm_clean = unquote_entire_string_literal(arm);
            if !arm_clean.is_empty()
                && arm_clean != "None"
                && let Some(found) = extract_type_str_collection_inner(arm_clean)
            {
                return Some(found);
            }
        }
        return None;
    }

    let (head, inner_opt) = split_generic_head_and_inner(unquoted)?;
    let inner = inner_opt?;
    let short_head = head.rsplit('.').next().unwrap_or(head);
    let args = split_top_level_type_delim(inner, ',');

    if matches!(
        short_head,
        "Optional" | "Final" | "ClassVar" | "Annotated" | "Awaitable"
    ) {
        return extract_type_str_collection_inner(args.first()?);
    }

    if short_head == "Coroutine" {
        return extract_type_str_collection_inner(args.get(2)?);
    }

    if short_head == "Union" {
        for cand in args {
            let ct = unquote_entire_string_literal(cand);
            if !ct.is_empty()
                && ct != "None"
                && let Some(found) = extract_type_str_collection_inner(ct)
            {
                return Some(found);
            }
        }
        return None;
    }

    if matches!(
        short_head,
        "list"
            | "List"
            | "set"
            | "Set"
            | "frozenset"
            | "FrozenSet"
            | "Sequence"
            | "MutableSequence"
            | "Iterable"
            | "AsyncIterable"
            | "Iterator"
            | "AsyncIterator"
            | "Collection"
            | "tuple"
            | "Tuple"
    ) {
        let elem = extract_type_str_primary(args.first()?);
        return (!elem.is_empty()).then_some((elem, false));
    }

    if matches!(
        short_head,
        "dict"
            | "Dict"
            | "Mapping"
            | "MutableMapping"
            | "DefaultDict"
            | "defaultdict"
            | "OrderedDict"
    ) && args.len() >= 2
    {
        let elem = extract_type_str_primary(args[1]);
        return (!elem.is_empty()).then_some((elem, true));
    }

    None
}

/// Extracts the primary nominal element type from a non-mapping collection annotation.
pub(crate) fn extract_type_str_collection_elem(raw: &str) -> Option<String> {
    extract_type_str_collection_inner(raw).and_then(|(ty, is_dict)| (!is_dict).then_some(ty))
}
