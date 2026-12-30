use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Result, bail};
use rayon::prelude::*;
use tree_sitter::Node;

use crate::model::{
    ClassInfo, ImportEntry, ModuleInfo, ParsedFileData, ProjectScanResult, RefSiteItem,
    RefTargetReport, RefsReport, RefsSummary, VariableInfo,
};
use crate::parser::{
    AhMatcher, clean_code_slice, collapse_whitespace, collect_comment_byte_ranges,
    extract_primary_nominal_type, parse_tree_for_analysis,
};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum EntityKey {
    Module(String),
    Class(String),
    Function(String),
    Method(String),
    Variable(String),
    Attribute(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RefKind {
    Import,
    Inherit,
    Decorator,
    Call,
    Callback,
    Type,
    Raise,
    Except,
    Write,
    Read,
}

impl RefKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Import => "import",
            Self::Inherit => "inherit",
            Self::Decorator => "decorator",
            Self::Call => "call",
            Self::Callback => "callback",
            Self::Type => "type",
            Self::Raise => "raise",
            Self::Except => "except",
            Self::Write => "write",
            Self::Read => "read",
        }
    }

    /// Priority when the same symbol appears multiple times on the same physical line
    /// (e.g. `x: Foo = Foo()` -> `Call` beats `Type`; `self.n = self.n + 1` -> `Write` beats `Read`).
    fn priority(self) -> u8 {
        match self {
            Self::Inherit => 10,
            Self::Decorator => 9,
            Self::Raise => 8,
            Self::Except => 7,
            Self::Call => 6,
            Self::Callback => 5,
            Self::Write => 4,
            Self::Read => 3,
            Self::Type => 2,
            Self::Import => 1,
        }
    }
}

#[derive(Debug, Clone)]
struct IndexedRefTarget {
    key: EntityKey,
    id: String,
    kind: &'static str,
    file_path: String,
    file_stem: String,
    module_name: String,
    symbol_path: String,
    short_name: String,
    lines: [usize; 2],
    summary: Option<String>,
    /// All `[start_line, end_line]` definition spans (e.g. `@overload` + impl, `@property` + `@setter`).
    def_spans: Vec<[usize; 2]>,
    /// Primary LHS declaration line to exclude self-declaration of variables and attributes.
    primary_decl_line: Option<usize>,
}

#[derive(Debug, Clone)]
enum ImportedBinding {
    Module(String),
    Symbol { module: String, symbol: String },
}

#[derive(Debug, Clone, Default)]
struct RefModuleEnv {
    module_name: String,
    package_parts: Vec<String>,
    top_functions: HashMap<String, String>,
    fn_return_types: HashMap<String, String>,
    classes: HashMap<String, String>,
    variables: HashMap<String, String>,
    var_types: HashMap<String, String>,
    var_elem_types: HashMap<String, String>,
    var_dict_val_types: HashMap<String, String>,
    imported_names: HashMap<String, ImportedBinding>,
    bare_imported_modules: Vec<String>,
    star_imports: Vec<String>,
}

#[derive(Debug, Clone, Default)]
struct RefClassMeta {
    mod_key: String,
    short_name: String,
    raw_bases: Vec<String>,
    resolved_bases: Vec<String>,
    methods: HashMap<String, String>,
    method_return_types: HashMap<String, String>,
    property_methods: HashSet<String>,
    attributes: HashMap<String, String>,
    explicit_class_attrs: HashSet<String>,
    attr_types: HashMap<String, String>,
    attr_elem_types: HashMap<String, String>,
    attr_dict_val_types: HashMap<String, String>,
    nested_classes: HashMap<String, String>,
}

struct RefProjectIndex {
    targets: Vec<IndexedRefTarget>,
    envs_by_file: HashMap<String, RefModuleEnv>,
    module_to_file: HashMap<String, String>,
    classes_by_id: HashMap<String, RefClassMeta>,
}

#[derive(Debug, Clone)]
enum ResolvedVal {
    NamespacePrefix(String),
    Module(String),
    Class(String),
    Super,
    Function {
        id: String,
        return_type: Option<(String, String)>,
    },
    Method {
        id: String,
        is_property: bool,
        return_type: Option<(String, String)>,
    },
    Variable {
        id: String,
        instance_class: Option<String>,
        elem_class: Option<String>,
        dict_val_class: Option<String>,
    },
    Attribute {
        id: String,
        instance_class: Option<String>,
        elem_class: Option<String>,
        dict_val_class: Option<String>,
    },
    Instance {
        class_id: String,
    },
    Collection {
        elem_class_id: String,
    },
    DictCollection {
        val_class_id: String,
    },
    BuiltinCallResult(Box<ResolvedVal>),
}

#[derive(Debug, Clone)]
struct RawHit {
    target_idx: usize,
    line: usize,
    column: usize,
    kind: RefKind,
    scope: String,
    snippet: String,
}

/// Executes `-r` / `--refs` across the scanned project, resolving one or more target queries
/// (modules, classes, functions, methods, variables, attributes) and returning all exact AST reference sites.
pub fn build_refs_report(
    scan: &ProjectScanResult,
    parsed_files: &BTreeMap<String, Arc<ParsedFileData>>,
    raw_queries: &[String],
) -> Result<RefsReport> {
    let start_instant = Instant::now();
    let queries: Vec<String> = raw_queries
        .iter()
        .flat_map(|q| q.split(','))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    if queries.is_empty() {
        bail!(
            "`-r` / `--refs` requires at least one target symbol ( e.g. `func_name`, `Class.method`, `GLOBAL_VAR`, `config.py` )"
        );
    }

    let index = build_ref_project_index(scan, parsed_files);

    let mut seen_keys = HashSet::new();
    let mut selected_targets: Vec<IndexedRefTarget> = Vec::new();
    for q in &queries {
        let matched = resolve_ref_query(q, &scan.project_root, &index.targets)?;
        if seen_keys.insert(matched.key.clone()) {
            selected_targets.push(matched.clone());
        }
    }

    let mut key_to_target_indices: HashMap<EntityKey, Vec<usize>> = HashMap::new();
    for (idx, t) in selected_targets.iter().enumerate() {
        key_to_target_indices
            .entry(t.key.clone())
            .or_default()
            .push(idx);
    }

    // Build fast sound candidate-file pre-filter tokens so irrelevant files in 500+ file repos skip AST parsing.
    let prefilter = build_candidate_prefilter(&selected_targets, scan, &index);
    let project_root = Path::new(&scan.project_root);

    let all_mod_files: Vec<&ModuleInfo> = scan
        .packages
        .values()
        .flat_map(|pkg| pkg.modules.values())
        .collect();

    let per_file_hits: Vec<Result<(String, Vec<RawHit>)>> = all_mod_files
        .into_par_iter()
        .filter_map(|mod_info| {
            let full_path = project_root.join(&mod_info.file_path);
            let bytes = match fs::read(&full_path) {
                Ok(b) => b,
                Err(e) => {
                    return Some(Err(anyhow::Error::new(e)
                        .context(format!("Failed to read {}", full_path.display()))));
                }
            };

            if !prefilter.may_file_match(mod_info, &bytes) {
                return None;
            }

            let source = String::from_utf8_lossy(&bytes);
            let res = scan_single_file_for_refs(
                &mod_info.file_path,
                &source,
                &index,
                &selected_targets,
                &key_to_target_indices,
            )
            .map(|hits| (mod_info.file_path.clone(), hits));
            Some(res)
        })
        .collect();

    let mut hits_by_target: Vec<Vec<(String, RawHit)>> = vec![Vec::new(); selected_targets.len()];

    for item in per_file_hits {
        let (file_path, file_hits) = item?;
        for hit in file_hits {
            hits_by_target[hit.target_idx].push((file_path.clone(), hit));
        }
    }

    let mut all_referenced_files = BTreeSet::new();
    let mut total_refs = 0usize;
    let mut target_reports = Vec::with_capacity(selected_targets.len());

    for (idx, target) in selected_targets.iter().enumerate() {
        // Deduplicate multiple occurrences of the same target on the same `(file_path, line)` by priority.
        let mut by_file_line: BTreeMap<(String, usize), RawHit> = BTreeMap::new();
        for (fp, hit) in std::mem::take(&mut hits_by_target[idx]) {
            let key = (fp, hit.line);
            match by_file_line.get(&key) {
                Some(existing) if existing.kind.priority() >= hit.kind.priority() => {}
                _ => {
                    by_file_line.insert(key, hit);
                }
            }
        }

        let mut target_files = BTreeSet::new();
        let mut references = Vec::with_capacity(by_file_line.len());
        for ((fp, _line), hit) in by_file_line {
            target_files.insert(fp.clone());
            all_referenced_files.insert(fp.clone());
            references.push(RefSiteItem {
                file_path: fp,
                line: hit.line,
                column: hit.column,
                kind: hit.kind.as_str().to_string(),
                scope: hit.scope,
                snippet: hit.snippet,
            });
        }

        let ref_count = references.len();
        total_refs += ref_count;
        target_reports.push(RefTargetReport {
            id: target.id.clone(),
            kind: target.kind.to_string(),
            file_path: target.file_path.clone(),
            lines: target.lines,
            summary: target.summary.clone(),
            ref_count,
            file_count: target_files.len(),
            references,
        });
    }

    let elapsed_ms = scan
        .summary
        .scan_duration_ms
        .saturating_add(start_instant.elapsed().as_millis() as u64);

    Ok(RefsReport {
        project_root: scan.project_root.clone(),
        summary: RefsSummary {
            target_count: target_reports.len(),
            total_refs,
            file_count: all_referenced_files.len(),
            cache_hits: scan.summary.cache_hits,
            cache_misses: scan.summary.cache_misses,
            scan_duration_ms: elapsed_ms,
        },
        targets: target_reports,
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// Candidate File Pre-filter (100% Sound Recall)
// ─────────────────────────────────────────────────────────────────────────────

struct CandidatePrefilter {
    scan_all_files: bool,
    global_tokens: HashSet<String>,
    tokens_by_file: HashMap<String, Vec<String>>,
    mandatory_files: HashSet<String>,
    target_module_names: HashSet<String>,
}

impl CandidatePrefilter {
    fn may_file_match(&self, mod_info: &ModuleInfo, raw_bytes: &[u8]) -> bool {
        if self.scan_all_files || self.mandatory_files.contains(&mod_info.file_path) {
            return true;
        }

        // Check cached internal imports (covers relative `from . import x` to `__init__.py` without `"__init__"` bytes,
        // `from mod import *`, and aliased module imports).
        for imp in &mod_info.imports.internal {
            if self.target_module_names.contains(&imp.module) {
                return true;
            }
            if let Some(sym) = &imp.symbol {
                if sym == "*" {
                    return true;
                }
                let sub = if imp.module.is_empty() {
                    sym.clone()
                } else {
                    format!("{}.{sym}", imp.module)
                };
                if self.target_module_names.contains(&sub) {
                    return true;
                }
            }
        }

        let Ok(text) = std::str::from_utf8(raw_bytes) else {
            return true;
        };

        for tok in &self.global_tokens {
            if !tok.is_empty() && text.contains(tok.as_str()) {
                return true;
            }
        }

        if let Some(extra) = self.tokens_by_file.get(&mod_info.file_path) {
            for tok in extra {
                if !tok.is_empty() && text.contains(tok.as_str()) {
                    return true;
                }
            }
        }

        false
    }
}

fn build_candidate_prefilter(
    targets: &[IndexedRefTarget],
    scan: &ProjectScanResult,
    index: &RefProjectIndex,
) -> CandidatePrefilter {
    let mut scan_all_files = false;
    let mut global_tokens = HashSet::new();
    let mut tokens_by_file: HashMap<String, Vec<String>> = HashMap::new();
    let mut mandatory_files = HashSet::new();
    let mut target_module_names = HashSet::new();

    for t in targets {
        mandatory_files.insert(t.file_path.clone());
        target_module_names.insert(t.module_name.clone());

        if t.short_name == "__call__" {
            scan_all_files = true;
            break;
        }

        if t.kind == "module" {
            global_tokens.insert(t.file_stem.clone());
            if let Some(last_seg) = t.module_name.rsplit('.').next() {
                global_tokens.insert(last_seg.to_string());
            }
        } else {
            global_tokens.insert(t.short_name.clone());
        }

        // If target is a constructor (`__init__`, `__new__`, `__post_init__`), callers invoke `ClassName(...)`
        // or `SubclassName(...)` or `super().__init__(...)` or `cls(...)`.
        if t.kind == "method"
            && matches!(
                t.short_name.as_str(),
                "__init__" | "__new__" | "__post_init__"
            )
        {
            global_tokens.insert("super".to_string());
            global_tokens.insert("cls".to_string());
            for (cid, cm) in &index.classes_by_id {
                if resolve_method_on_class_mro(
                    cid,
                    &t.short_name,
                    false,
                    false,
                    &index.classes_by_id,
                )
                .as_deref()
                    == Some(t.id.as_str())
                {
                    global_tokens.insert(cm.short_name.clone());
                }
            }
        }
    }

    // Include local alias names introduced via `import ... as alias` ONLY when they resolve
    // to one of the queried targets, its defining module, or an MRO class for constructor targets!
    if !scan_all_files {
        let target_keys: HashSet<EntityKey> = targets.iter().map(|t| t.key.clone()).collect();
        let mut ctor_class_ids: HashSet<String> = HashSet::new();
        for t in targets {
            if t.kind == "method"
                && matches!(
                    t.short_name.as_str(),
                    "__init__" | "__new__" | "__post_init__"
                )
            {
                for cid in index.classes_by_id.keys() {
                    if resolve_method_on_class_mro(
                        cid,
                        &t.short_name,
                        false,
                        false,
                        &index.classes_by_id,
                    )
                    .as_deref()
                        == Some(t.id.as_str())
                    {
                        ctor_class_ids.insert(cid.clone());
                    }
                }
            }
        }
        let target_files: HashSet<&str> = targets.iter().map(|t| t.file_path.as_str()).collect();

        // Inspect all raw `m.imports.internal` entries (not just last-write-wins `env.imported_names`,
        // which can be overwritten by duplicate function-local aliases) and promote target-resolving
        // aliases into `global_tokens` so transitive aliased package re-exports (`import pkg; pkg.run_job()`)
        // achieve 100% sound recall across downstream modules!
        for m in scan.packages.values().flat_map(|pkg| pkg.modules.values()) {
            for imp in &m.imports.internal {
                let (bound_name, binding) = match &imp.symbol {
                    Some(sym) if sym == "*" => continue,
                    Some(sym) => {
                        let bound = imp.alias.as_deref().unwrap_or(sym);
                        let cand_submod = if imp.module.is_empty() {
                            sym.clone()
                        } else {
                            format!("{}.{sym}", imp.module)
                        };
                        let b = if index.module_to_file.contains_key(&cand_submod) {
                            ImportedBinding::Module(cand_submod)
                        } else {
                            ImportedBinding::Symbol {
                                module: imp.module.clone(),
                                symbol: sym.clone(),
                            }
                        };
                        (bound, b)
                    }
                    None => {
                        let Some(alias) = imp.alias.as_deref() else {
                            continue;
                        };
                        (alias, ImportedBinding::Module(imp.module.clone()))
                    }
                };
                if global_tokens.contains(bound_name) {
                    continue;
                }
                if let Some(rval) = resolve_imported_binding(&binding, index) {
                    let relevant = match &rval {
                        ResolvedVal::Module(mfile) => target_files.contains(mfile.as_str()),
                        ResolvedVal::Class(cid) => {
                            target_keys.contains(&EntityKey::Class(cid.clone()))
                                || ctor_class_ids.contains(cid)
                        }
                        other => resolved_val_entity_key(other)
                            .is_some_and(|ek| target_keys.contains(&ek)),
                    };
                    if relevant {
                        global_tokens.insert(bound_name.to_string());
                        tokens_by_file
                            .entry(m.file_path.clone())
                            .or_default()
                            .push(bound_name.to_string());
                    }
                }
            }
        }
    }

    CandidatePrefilter {
        scan_all_files,
        global_tokens,
        tokens_by_file,
        mandatory_files,
        target_module_names,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Project Symbol & Type Index Construction
// ─────────────────────────────────────────────────────────────────────────────

fn build_ref_project_index(
    scan: &ProjectScanResult,
    parsed_files: &BTreeMap<String, Arc<ParsedFileData>>,
) -> RefProjectIndex {
    let mut mod_name_counts = HashMap::<String, usize>::new();
    for pkg in scan.packages.values() {
        for m in pkg.modules.values() {
            *mod_name_counts.entry(m.module_name.clone()).or_insert(0) += 1;
        }
    }

    let mut targets = Vec::new();
    let mut envs_by_file = HashMap::new();
    let mut module_to_file = HashMap::new();
    let mut classes_by_id = HashMap::new();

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

            module_to_file
                .entry(m.module_name.clone())
                .or_insert_with(|| m.file_path.clone());
            if m.file_path.ends_with("__init__.py") {
                module_to_file
                    .entry(format!("{}.__init__", m.module_name))
                    .or_insert_with(|| m.file_path.clone());
            }

            let file_name = Path::new(&m.file_path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(&m.file_path)
                .to_string();
            let file_stem = Path::new(&m.file_path)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&file_name)
                .to_string();

            let package_parts: Vec<String> = if m.file_path.ends_with("__init__.py") {
                if m.module_name.is_empty() {
                    Vec::new()
                } else {
                    m.module_name.split('.').map(String::from).collect()
                }
            } else if let Some((pkg_prefix, _)) = m.module_name.rsplit_once('.') {
                pkg_prefix.split('.').map(String::from).collect()
            } else {
                Vec::new()
            };

            let max_line = estimate_module_end_line(m);
            targets.push(IndexedRefTarget {
                key: EntityKey::Module(m.file_path.clone()),
                id: m.file_path.clone(),
                kind: "module",
                file_path: m.file_path.clone(),
                file_stem: file_stem.clone(),
                module_name: m.module_name.clone(),
                symbol_path: String::new(),
                short_name: file_name,
                lines: [1, max_line],
                summary: m.docstring.clone(),
                def_spans: Vec::new(),
                primary_decl_line: None,
            });

            let mut env = RefModuleEnv {
                module_name: m.module_name.clone(),
                package_parts,
                ..Default::default()
            };

            let mut class_target_pos: HashMap<String, usize> = HashMap::new();

            // 1. Classes, nested classes, methods, and attributes (registered first so post-definition
            // wrappers like `Attribute = _add_hash(Attribute)` or conditional `if/else` fallback functions
            // do not create duplicate targets with the exact same Python module namespace key).
            for cls in &m.classes {
                register_ref_class_recursive(
                    cls,
                    m,
                    &mod_id_prefix,
                    &file_stem,
                    "",
                    &mut env,
                    &mut targets,
                    &mut classes_by_id,
                    &mut class_target_pos,
                );
            }

            // 2. Top-level functions (merging `@overload` stubs + implementation, and skipping if already a class name)
            let mut fn_target_pos: HashMap<String, usize> = HashMap::new();
            for f in &m.functions {
                if let Some(&cpos) = class_target_pos.get(&f.name) {
                    targets[cpos].def_spans.push(f.lines);
                    continue;
                }
                let fn_id = format!("{mod_id_prefix}.{}", f.name);
                env.top_functions
                    .entry(f.name.clone())
                    .or_insert_with(|| fn_id.clone());
                if let Some(ret) = &f.return_type
                    && (!extract_type_str_primary(ret).is_empty()
                        || super::extract_type_str_collection_inner(ret).is_some())
                {
                    env.fn_return_types.insert(fn_id.clone(), ret.clone());
                }

                let is_overload = is_overload_decorator(&f.decorators);
                if let Some(&pos) = fn_target_pos.get(&f.name) {
                    let existing: &mut IndexedRefTarget = &mut targets[pos];
                    existing.def_spans.push(f.lines);
                    if !is_overload {
                        existing.lines = f.lines;
                    }
                    if existing.summary.is_none() && f.docstring.is_some() {
                        existing.summary = f.docstring.clone();
                    }
                } else {
                    let pos = targets.len();
                    fn_target_pos.insert(f.name.clone(), pos);
                    targets.push(IndexedRefTarget {
                        key: EntityKey::Function(fn_id.clone()),
                        id: fn_id,
                        kind: "function",
                        file_path: m.file_path.clone(),
                        file_stem: file_stem.clone(),
                        module_name: m.module_name.clone(),
                        symbol_path: f.name.clone(),
                        short_name: f.name.clone(),
                        lines: f.lines,
                        summary: f.docstring.clone(),
                        def_spans: vec![f.lines],
                        primary_decl_line: None,
                    });
                }
            }

            // 3. Module-level variables (skipping post-definition reassignments of an existing class or function in the same module,
            // such as `Attribute = _add_hash(Attribute)` or `fn = lru_cache(fn)`, so those lines are tracked as `[write]` references!)
            let mut var_target_pos: HashMap<String, usize> = HashMap::new();
            for v in &m.variables {
                if env.classes.contains_key(&v.name) || env.top_functions.contains_key(&v.name) {
                    continue;
                }
                let var_id = format!("{mod_id_prefix}.{}", v.name);
                env.variables
                    .entry(v.name.clone())
                    .or_insert_with(|| var_id.clone());
                if let Some(ty) = infer_var_primary_type(v) {
                    env.var_types.entry(v.name.clone()).or_insert(ty);
                }
                if let Some(ety) = infer_var_collection_elem_type(v) {
                    env.var_elem_types.entry(v.name.clone()).or_insert(ety);
                }
                if let Some(dvty) = infer_var_dict_val_type(v) {
                    env.var_dict_val_types.entry(v.name.clone()).or_insert(dvty);
                }

                if let Some(&pos) = var_target_pos.get(&v.name) {
                    let existing: &mut IndexedRefTarget = &mut targets[pos];
                    if existing.summary.is_none() && v.comment.is_some() {
                        existing.summary = v.comment.clone();
                    }
                } else {
                    let pos = targets.len();
                    var_target_pos.insert(v.name.clone(), pos);
                    targets.push(IndexedRefTarget {
                        key: EntityKey::Variable(var_id.clone()),
                        id: var_id,
                        kind: "variable",
                        file_path: m.file_path.clone(),
                        file_stem: file_stem.clone(),
                        module_name: m.module_name.clone(),
                        symbol_path: v.name.clone(),
                        short_name: v.name.clone(),
                        lines: [v.line, v.line],
                        summary: v.comment.clone(),
                        def_spans: vec![[v.line, v.line]],
                        primary_decl_line: Some(v.line),
                    });
                }
            }
            if let Some(pf) = parsed_files.get(&m.file_path) {
                for (vname, vty) in &pf.script_var_types {
                    env.var_types
                        .entry(vname.clone())
                        .or_insert_with(|| vty.clone());
                }
            }

            envs_by_file.insert(m.file_path.clone(), env);
        }
    }

    // Pass 2: Internal import bindings per module
    for pkg in scan.packages.values() {
        for m in pkg.modules.values() {
            if let Some(env) = envs_by_file.get_mut(&m.file_path) {
                populate_import_bindings_into(
                    &mut env.imported_names,
                    &mut env.bare_imported_modules,
                    &mut env.star_imports,
                    &m.imports.internal,
                    &module_to_file,
                );
            }
        }
    }

    // Pass 3: Resolve class inheritance MRO bases
    let class_ids: Vec<String> = classes_by_id.keys().cloned().collect();
    for cid in class_ids {
        let (mod_key, raw_bases) = {
            let cm = &classes_by_id[&cid];
            (cm.mod_key.clone(), cm.raw_bases.clone())
        };
        let mut resolved = Vec::new();
        for raw_b in &raw_bases {
            let base_head = raw_b.split('[').next().unwrap_or(raw_b).trim();
            if base_head.is_empty() {
                continue;
            }
            if let Some(target_cid) =
                resolve_class_expr_str(base_head, &mod_key, &envs_by_file, &module_to_file)
                && target_cid != cid
                && !resolved.contains(&target_cid)
            {
                resolved.push(target_cid);
            }
        }
        if let Some(cm_mut) = classes_by_id.get_mut(&cid) {
            cm_mut.resolved_bases = resolved;
        }
    }

    // Pass 4: Reconcile inherited `self.attr = ...` mutations in subclasses!
    // If subclass `Sub` did NOT explicitly re-declare `attr` in `Sub.class_attributes`, and an MRO
    // ancestor `Base` already defines `attr` (as an attribute or `@property` method), `self.attr = ...`
    // in `Sub` mutates `Base.attr` rather than introducing a separate `Sub.attr` symbol.
    let mut inherited_shadow_keys: HashSet<EntityKey> = HashSet::new();
    for cid in classes_by_id.keys().cloned().collect::<Vec<_>>() {
        let candidate_instance_only: Vec<(String, String)> = {
            let cm = &classes_by_id[&cid];
            cm.attributes
                .iter()
                .filter(|(aname, _)| !cm.explicit_class_attrs.contains(*aname))
                .map(|(aname, aid)| (aname.clone(), aid.clone()))
                .collect()
        };
        let mut to_remove = Vec::new();
        for (aname, aid) in candidate_instance_only {
            if ancestor_defines_member(&cid, &aname, &classes_by_id) {
                to_remove.push(aname);
                inherited_shadow_keys.insert(EntityKey::Attribute(aid));
            }
        }
        if !to_remove.is_empty()
            && let Some(cm_mut) = classes_by_id.get_mut(&cid)
        {
            for aname in to_remove {
                cm_mut.attributes.remove(&aname);
            }
        }
    }
    if !inherited_shadow_keys.is_empty() {
        targets.retain(|t| !inherited_shadow_keys.contains(&t.key));
    }

    RefProjectIndex {
        targets,
        envs_by_file,
        module_to_file,
        classes_by_id,
    }
}

#[allow(clippy::too_many_arguments)]
fn register_ref_class_recursive(
    cls: &ClassInfo,
    m: &ModuleInfo,
    mod_id_prefix: &str,
    file_stem: &str,
    parent_cls_path: &str,
    env: &mut RefModuleEnv,
    targets: &mut Vec<IndexedRefTarget>,
    classes_by_id: &mut HashMap<String, RefClassMeta>,
    class_target_pos: &mut HashMap<String, usize>,
) {
    let cls_path = if parent_cls_path.is_empty() {
        cls.name.clone()
    } else {
        format!("{parent_cls_path}.{}", cls.name)
    };
    let class_id = format!("{mod_id_prefix}.{cls_path}");
    env.classes
        .entry(cls_path.clone())
        .or_insert_with(|| class_id.clone());

    if let Some(&pos) = class_target_pos.get(&cls_path) {
        targets[pos].def_spans.push(cls.lines);
        if targets[pos].summary.is_none() && cls.docstring.is_some() {
            targets[pos].summary = cls.docstring.clone();
        }
    } else {
        let pos = targets.len();
        class_target_pos.insert(cls_path.clone(), pos);
        targets.push(IndexedRefTarget {
            key: EntityKey::Class(class_id.clone()),
            id: class_id.clone(),
            kind: "class",
            file_path: m.file_path.clone(),
            file_stem: file_stem.to_string(),
            module_name: m.module_name.clone(),
            symbol_path: cls_path.clone(),
            short_name: cls.name.clone(),
            lines: cls.lines,
            summary: cls.docstring.clone(),
            def_spans: vec![cls.lines],
            primary_decl_line: None,
        });
    }

    let mut methods_map = HashMap::new();
    let mut method_return_types = HashMap::new();
    let mut property_methods = HashSet::new();
    let mut method_target_pos: HashMap<String, usize> = HashMap::new();
    // Seed `method_target_pos` with any existing methods if this is a conditional duplicate `class` branch
    for (idx, t) in targets.iter().enumerate() {
        if t.file_path == m.file_path
            && t.kind == "method"
            && let Some(rest) = t.symbol_path.strip_prefix(&format!("{cls_path}."))
            && !rest.contains('.')
        {
            method_target_pos.insert(rest.to_string(), idx);
        }
    }

    for method in &cls.methods {
        let method_id = format!("{class_id}.{}", method.name);
        let method_sym = format!("{cls_path}.{}", method.name);
        methods_map
            .entry(method.name.clone())
            .or_insert_with(|| method_id.clone());

        if is_property_decorator(&method.decorators) {
            property_methods.insert(method.name.clone());
        }
        let is_setter_or_deleter = is_setter_or_deleter_decorator(&method.decorators);
        let is_overload = is_overload_decorator(&method.decorators);

        if !is_setter_or_deleter
            && let Some(ret) = &method.return_type
            && (!extract_type_str_primary(ret).is_empty()
                || super::extract_type_str_collection_inner(ret).is_some())
        {
            method_return_types.insert(method.name.clone(), ret.clone());
        }

        if let Some(&pos) = method_target_pos.get(&method.name) {
            let existing: &mut IndexedRefTarget = &mut targets[pos];
            existing.def_spans.push(method.lines);
            if !is_overload && !is_setter_or_deleter {
                existing.lines = method.lines;
            }
            if existing.summary.is_none() && method.docstring.is_some() {
                existing.summary = method.docstring.clone();
            }
        } else {
            let pos = targets.len();
            method_target_pos.insert(method.name.clone(), pos);
            targets.push(IndexedRefTarget {
                key: EntityKey::Method(method_id.clone()),
                id: method_id,
                kind: "method",
                file_path: m.file_path.clone(),
                file_stem: file_stem.to_string(),
                module_name: m.module_name.clone(),
                symbol_path: method_sym,
                short_name: method.name.clone(),
                lines: method.lines,
                summary: method.docstring.clone(),
                def_spans: vec![method.lines],
                primary_decl_line: None,
            });
        }
    }

    // Class attributes + instance attributes (excluding names that are methods/@property descriptors on this class)
    let mut attributes_map = HashMap::new();
    let explicit_class_attrs: HashSet<String> = cls
        .class_attributes
        .iter()
        .map(|a| a.name.clone())
        .collect();
    let mut attr_types = HashMap::new();
    let mut attr_elem_types = HashMap::new();
    let mut attr_dict_val_types = HashMap::new();
    let mut attr_target_pos: HashMap<String, usize> = HashMap::new();
    for (idx, t) in targets.iter().enumerate() {
        if t.file_path == m.file_path
            && t.kind == "attribute"
            && let Some(rest) = t.symbol_path.strip_prefix(&format!("{cls_path}."))
            && !rest.contains('.')
        {
            attr_target_pos.insert(rest.to_string(), idx);
        }
    }

    for attr in cls
        .class_attributes
        .iter()
        .chain(cls.instance_attributes.iter())
    {
        if methods_map.contains_key(&attr.name) {
            continue;
        }
        let attr_id = format!("{class_id}.{}", attr.name);
        let attr_sym = format!("{cls_path}.{}", attr.name);
        attributes_map
            .entry(attr.name.clone())
            .or_insert_with(|| attr_id.clone());

        if let Some(ty) = infer_var_primary_type(attr) {
            attr_types.entry(attr.name.clone()).or_insert(ty);
        }
        if let Some(ety) = infer_var_collection_elem_type(attr) {
            attr_elem_types.entry(attr.name.clone()).or_insert(ety);
        }
        if let Some(dvty) = infer_var_dict_val_type(attr) {
            attr_dict_val_types.entry(attr.name.clone()).or_insert(dvty);
        }

        if let Some(&pos) = attr_target_pos.get(&attr.name) {
            let existing: &mut IndexedRefTarget = &mut targets[pos];
            if existing.summary.is_none() && attr.comment.is_some() {
                existing.summary = attr.comment.clone();
            }
        } else {
            let pos = targets.len();
            attr_target_pos.insert(attr.name.clone(), pos);
            targets.push(IndexedRefTarget {
                key: EntityKey::Attribute(attr_id.clone()),
                id: attr_id,
                kind: "attribute",
                file_path: m.file_path.clone(),
                file_stem: file_stem.to_string(),
                module_name: m.module_name.clone(),
                symbol_path: attr_sym,
                short_name: attr.name.clone(),
                lines: [attr.line, attr.line],
                summary: attr.comment.clone(),
                def_spans: vec![[attr.line, attr.line]],
                primary_decl_line: Some(attr.line),
            });
        }
    }

    let mut nested_classes_map = HashMap::new();
    for nested in &cls.nested_classes {
        let nested_cls_path = format!("{cls_path}.{}", nested.name);
        let nested_cid = format!("{mod_id_prefix}.{nested_cls_path}");
        nested_classes_map.insert(nested.name.clone(), nested_cid);
        register_ref_class_recursive(
            nested,
            m,
            mod_id_prefix,
            file_stem,
            &cls_path,
            env,
            targets,
            classes_by_id,
            class_target_pos,
        );
    }

    if let Some(existing_cm) = classes_by_id.get_mut(&class_id) {
        for b in &cls.bases {
            if !existing_cm.raw_bases.contains(b) {
                existing_cm.raw_bases.push(b.clone());
            }
        }
        existing_cm.methods.extend(methods_map);
        existing_cm.method_return_types.extend(method_return_types);
        existing_cm.property_methods.extend(property_methods);
        existing_cm.attributes.extend(attributes_map);
        existing_cm
            .explicit_class_attrs
            .extend(explicit_class_attrs);
        existing_cm.attr_types.extend(attr_types);
        existing_cm.attr_elem_types.extend(attr_elem_types);
        existing_cm.attr_dict_val_types.extend(attr_dict_val_types);
        existing_cm.nested_classes.extend(nested_classes_map);
    } else {
        classes_by_id.insert(
            class_id,
            RefClassMeta {
                mod_key: m.file_path.clone(),
                short_name: cls.name.clone(),
                raw_bases: cls.bases.clone(),
                resolved_bases: Vec::new(),
                methods: methods_map,
                method_return_types,
                property_methods,
                attributes: attributes_map,
                explicit_class_attrs,
                attr_types,
                attr_elem_types,
                attr_dict_val_types,
                nested_classes: nested_classes_map,
            },
        );
    }
}

fn populate_import_bindings_into(
    imported_names: &mut HashMap<String, ImportedBinding>,
    bare_imported_modules: &mut Vec<String>,
    star_imports: &mut Vec<String>,
    internal_imports: &[ImportEntry],
    module_to_file: &HashMap<String, String>,
) {
    for imp in internal_imports {
        match &imp.symbol {
            Some(sym) if sym == "*" => {
                if !imp.module.is_empty() && !star_imports.contains(&imp.module) {
                    star_imports.push(imp.module.clone());
                }
            }
            Some(sym) => {
                let bound = imp.alias.as_deref().unwrap_or(sym).to_string();
                let candidate_submod = if imp.module.is_empty() {
                    sym.clone()
                } else {
                    format!("{}.{sym}", imp.module)
                };
                if module_to_file.contains_key(&candidate_submod) {
                    imported_names.insert(bound, ImportedBinding::Module(candidate_submod));
                } else {
                    imported_names.insert(
                        bound,
                        ImportedBinding::Symbol {
                            module: imp.module.clone(),
                            symbol: sym.clone(),
                        },
                    );
                }
            }
            None => {
                if let Some(alias) = &imp.alias {
                    imported_names
                        .insert(alias.clone(), ImportedBinding::Module(imp.module.clone()));
                } else if !imp.module.is_empty() && !bare_imported_modules.contains(&imp.module) {
                    bare_imported_modules.push(imp.module.clone());
                }
            }
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Target Query Resolution & Disambiguation
// ─────────────────────────────────────────────────────────────────────────────

fn resolve_ref_query<'a>(
    raw_query: &str,
    project_root: &str,
    index: &'a [IndexedRefTarget],
) -> Result<&'a IndexedRefTarget> {
    let q = raw_query.trim().trim_start_matches("./").replace('\\', "/");

    // 0. Colon syntax: `path/to/file.py:Symbol.member` ( preserving Windows `C:/...` drive prefix )
    if let Some((file_part, sym_part)) = crate::lang::split_target_file_and_symbol(&q) {
        let fp_rel = crate::lang::relativize_selector_path_to_root(file_part, project_root);
        let fp = fp_rel.as_str();
        let sp = sym_part.trim();
        let file_matches: Vec<&IndexedRefTarget> = index
            .iter()
            .filter(|it| {
                it.kind != "module"
                    && (it.file_path == fp
                        || it.file_path.ends_with(&format!("/{fp}"))
                        || it.file_stem == fp.trim_end_matches(".py").trim_end_matches(".pyi")
                        || it.module_name == fp)
            })
            .collect();
        // Prefer exact `symbol_path == sp` within the specified file first (e.g. `entry.py:check_otp`
        // selects top-level `check_otp` even if `class SMS` in `entry.py` also has `SMS.check_otp`),
        // falling back to `dotted_ends_with` shorthand when no top-level exact match exists.
        let exact_sp: Vec<&IndexedRefTarget> = file_matches
            .iter()
            .copied()
            .filter(|it| it.symbol_path == sp)
            .collect();
        if !exact_sp.is_empty() {
            return pick_unique_ref_target(raw_query, exact_sp, index);
        }
        let suffix_sp: Vec<&IndexedRefTarget> = file_matches
            .iter()
            .copied()
            .filter(|it| dotted_ends_with(&it.symbol_path, sp))
            .collect();
        return pick_unique_ref_target(raw_query, suffix_sp, index);
    }

    let q_rel = crate::lang::relativize_selector_path_to_root(&q, project_root);

    // 1. Explicit `.py` / `.pyi` module path query (`config.py`, `types.pyi`, `ata_server_core/config.py`)
    if q_rel.ends_with(".py") || q_rel.ends_with(".pyi") {
        let exact_mod: Vec<&IndexedRefTarget> = index
            .iter()
            .filter(|it| it.kind == "module" && it.file_path == q_rel)
            .collect();
        if exact_mod.len() == 1 {
            return Ok(exact_mod[0]);
        }
        let suffix_mod: Vec<&IndexedRefTarget> = index
            .iter()
            .filter(|it| {
                it.kind == "module"
                    && (it.file_path == q_rel || it.file_path.ends_with(&format!("/{q_rel}")))
            })
            .collect();
        return pick_unique_ref_target(raw_query, suffix_mod, index);
    }

    let q_dotted = q_rel
        .replace(".py.", ".")
        .replace(".pyi.", ".")
        .replace('/', ".");

    // Tier 1: Exact canonical `id` or exact `module_name` (when dotted)
    let tier1: Vec<&IndexedRefTarget> = index
        .iter()
        .filter(|it| {
            it.id == q_dotted
                || (it.kind == "module" && it.module_name == q_dotted && q_dotted.contains('.'))
        })
        .collect();
    if tier1.len() == 1 {
        return Ok(tier1[0]);
    }
    if tier1.len() > 1 {
        // Prefer exact non-module symbol if `id` matches uniquely vs package `__init__.py` module_name
        let non_mod: Vec<&IndexedRefTarget> = tier1
            .iter()
            .copied()
            .filter(|it| it.kind != "module" && it.id == q_dotted)
            .collect();
        if non_mod.len() == 1 {
            return Ok(non_mod[0]);
        }
        return pick_unique_ref_target(raw_query, tier1, index);
    }

    // Tier 2: Non-module symbol match (`symbol_path`, `<file_stem>.<symbol_path>`, or dotted suffix of `id`)
    let tier2_sym: Vec<&IndexedRefTarget> = index
        .iter()
        .filter(|it| {
            it.kind != "module"
                && (it.symbol_path == q_dotted
                    || format!("{}.{}", it.file_stem, it.symbol_path) == q_dotted
                    || dotted_ends_with(&it.id, &q_dotted))
        })
        .collect();
    if tier2_sym.len() == 1 {
        return Ok(tier2_sym[0]);
    }
    if tier2_sym.len() > 1 {
        // If user qualified `<file_stem>.<symbol_path>` (e.g. `config.Config`), narrow to exact file_stem+symbol_path if unique!
        if q_dotted.contains('.') {
            let exact_file_sym: Vec<&IndexedRefTarget> = tier2_sym
                .iter()
                .copied()
                .filter(|it| format!("{}.{}", it.file_stem, it.symbol_path) == q_dotted)
                .collect();
            if exact_file_sym.len() == 1 {
                return Ok(exact_file_sym[0]);
            }
        }
        return pick_unique_ref_target(raw_query, tier2_sym, index);
    }

    // Tier 3: Bare module / script stem match
    let tier3_mod: Vec<&IndexedRefTarget> = index
        .iter()
        .filter(|it| {
            it.kind == "module"
                && (it.module_name == q_dotted
                    || it.file_stem == q_dotted
                    || dotted_ends_with(&it.module_name, &q_dotted))
        })
        .collect();
    pick_unique_ref_target(raw_query, tier3_mod, index)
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

fn pick_unique_ref_target<'a>(
    raw_query: &str,
    mut cands: Vec<&'a IndexedRefTarget>,
    all_index: &'a [IndexedRefTarget],
) -> Result<&'a IndexedRefTarget> {
    cands.sort_by(|a, b| a.id.cmp(&b.id).then(a.lines.cmp(&b.lines)));
    cands.dedup_by(|a, b| a.key == b.key);

    if cands.len() == 1 {
        return Ok(cands[0]);
    }
    if cands.len() > 1 {
        let mut msg = format!(
            "Ambiguous target `{raw_query}` matches {} objects; specify a qualified name:\n",
            cands.len()
        );
        for (i, c) in cands.iter().take(15).enumerate() {
            let loc = if c.kind == "module" {
                c.file_path.clone()
            } else if c.lines[0] == c.lines[1] {
                format!("{}:{}", c.file_path, c.lines[0])
            } else {
                format!("{}:{}-{}", c.file_path, c.lines[0], c.lines[1])
            };
            msg.push_str(&format!("  {}. {} [{}] ({loc})\n", i + 1, c.id, c.kind));
        }
        if cands.len() > 15 {
            msg.push_str(&format!("  ... and {} more\n", cands.len() - 15));
        }
        bail!("{}", msg.trim_end());
    }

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
            let label = if it.kind == "module" {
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

// ─────────────────────────────────────────────────────────────────────────────
// Lexical Scope & AST Reference Scanner per Candidate File
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
enum ScopeFrame {
    ClassBody {
        class_id: String,
        type_params: HashSet<String>,
    },
    FunctionLike {
        /// Names locally bound in this function/lambda/comprehension (shadowing outer scopes).
        local_vars: HashSet<String>,
        /// Names explicitly declared `global x` (forcing module-level resolution).
        global_vars: HashSet<String>,
        /// PEP 695 generic type parameters (`def fn[T](x: T)`).
        type_params: HashSet<String>,
        /// Function-local `import` / `from ... import ...` bindings.
        local_imports: HashMap<String, ImportedBinding>,
        local_bare_modules: Vec<String>,
        /// Inferred static types of local variables (`var_name -> ResolvedVal`).
        local_typed_vals: HashMap<String, ResolvedVal>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScopeNodeKind {
    Class,
    Function,
}

struct FileWalkState<'a> {
    file_path: &'a str,
    source: &'a str,
    lines: Vec<&'a str>,
    line_start_bytes: Vec<usize>,
    env: &'a RefModuleEnv,
    index: &'a RefProjectIndex,
    selected_targets: &'a [IndexedRefTarget],
    key_to_target_indices: &'a HashMap<EntityKey, Vec<usize>>,
    matcher: AhMatcher,
    frames: Vec<ScopeFrame>,
    /// Tracks `(ScopeNodeKind, short_name)` from outer to inner so nested closures and local classes
    /// format accurately as `Action.mission._helper` and `make_handler.H.do_POST`.
    scope_chain: Vec<(ScopeNodeKind, String)>,
    /// Tracks the active indexed `class_id` (`None` for function-local unindexed classes so their `self` never leaks to an outer class).
    class_id_stack: Vec<Option<String>>,
    hits: Vec<RawHit>,
}

#[derive(Debug, Clone, Copy, Default)]
struct ExprEvalMode {
    in_type_annotation: bool,
    in_literal_type_arg: bool,
    is_direct_callee: bool,
    is_decorator_callee: bool,
    is_raise_target: bool,
    is_except_target: bool,
    is_inherit_base: bool,
    is_write_lhs: bool,
    /// Active definition span when evaluating decorators of a `decorated_definition` so `@prop.setter` self-decorators are skipped.
    enclosing_def_span: Option<[usize; 2]>,
    /// Override snippet anchor node (e.g. enclosing `call`, `raise_statement`, `decorator`, or `class_definition`).
    snippet_anchor: Option<Node<'static>>,
}

fn scan_single_file_for_refs(
    file_path: &str,
    raw_source: &str,
    index: &RefProjectIndex,
    selected_targets: &[IndexedRefTarget],
    key_to_target_indices: &HashMap<EntityKey, Vec<usize>>,
) -> Result<Vec<RawHit>> {
    let Some(env) = index.envs_by_file.get(file_path) else {
        return Ok(Vec::new());
    };

    let (tree, normalized_opt) = parse_tree_for_analysis(raw_source)?;
    let active_source = normalized_opt.as_deref().unwrap_or(raw_source);

    // Build matcher so `ah("...")` metadata calls are cleanly ignored.
    let mut raw_imports = Vec::new();
    collect_quick_raw_imports(tree.root_node(), active_source, &mut raw_imports);
    let matcher = AhMatcher::from_imports(&raw_imports);

    let (lines, line_start_bytes) = split_lines_with_offsets(active_source);

    let mut state = FileWalkState {
        file_path,
        source: active_source,
        lines,
        line_start_bytes,
        env,
        index,
        selected_targets,
        key_to_target_indices,
        matcher,
        frames: Vec::new(),
        scope_chain: Vec::new(),
        class_id_stack: Vec::new(),
        hits: Vec::new(),
    };

    state.walk_block_statements(tree.root_node());
    Ok(state.hits)
}

impl<'a> FileWalkState<'a> {
    fn current_scope_label(&self) -> String {
        format_scope_chain(&self.scope_chain)
    }

    fn current_enclosing_class_id(&self) -> Option<&str> {
        self.class_id_stack.last().and_then(|opt| opt.as_deref())
    }

    /// Returns the dotted class path if ALL ancestors in `scope_chain` are `ScopeNodeKind::Class`
    /// (i.e., module-level or nested classes, NOT classes defined inside a function body).
    fn current_top_class_chain_path(&self) -> Option<String> {
        if self.scope_chain.is_empty() {
            return Some(String::new());
        }
        if self
            .scope_chain
            .iter()
            .all(|(k, _)| *k == ScopeNodeKind::Class)
        {
            let joined = self
                .scope_chain
                .iter()
                .map(|(_, n)| n.as_str())
                .collect::<Vec<_>>()
                .join(".");
            Some(joined)
        } else {
            None
        }
    }

    fn walk_block_statements(&mut self, container: Node) {
        let mut cursor = container.walk();
        for stmt in container.named_children(&mut cursor) {
            self.visit_statement(stmt);
        }
    }

    fn visit_statement(&mut self, stmt: Node) {
        match stmt.kind() {
            "comment" => {}
            "import_statement" => self.visit_import_statement(stmt),
            "import_from_statement" => self.visit_import_from_statement(stmt),
            "decorated_definition" => {
                let def_opt = stmt.child_by_field_name("definition");
                let outer_span = [stmt.start_position().row + 1, stmt.end_position().row + 1];
                let pushed_preview = def_opt.and_then(|d| self.push_def_scope_preview(d));
                let mut cursor = stmt.walk();
                for child in stmt.named_children(&mut cursor) {
                    if child.kind() == "decorator" {
                        self.visit_decorator(child, outer_span);
                    }
                }
                if pushed_preview.is_some() {
                    self.scope_chain.pop();
                }

                if let Some(def) = def_opt {
                    match def.kind() {
                        "function_definition" => self.visit_function_def(def),
                        "class_definition" => self.visit_class_def(def),
                        _ => self.visit_statement(def),
                    }
                }
            }
            "function_definition" => self.visit_function_def(stmt),
            "class_definition" => self.visit_class_def(stmt),
            "type_alias_statement" => {
                // `type Alias[T: Bound, *Ts, **P] = SomeType | OtherType`
                let lhs_node = stmt
                    .child_by_field_name("left")
                    .or_else(|| stmt.child_by_field_name("name"));
                let rhs_node = stmt
                    .child_by_field_name("right")
                    .or_else(|| stmt.child_by_field_name("value"));

                let mut tp_names = HashSet::new();
                if let Some(tp) = stmt.child_by_field_name("type_parameters") {
                    collect_type_param_names_and_visit_bounds(tp, self, &mut tp_names);
                } else if let Some(lhs) = lhs_node
                    && let Some(tp) = find_generic_lhs_type_parameter(lhs)
                {
                    collect_type_param_names_and_visit_bounds(tp, self, &mut tp_names);
                }

                let pushed_tp_frame = !tp_names.is_empty();
                if pushed_tp_frame {
                    self.frames.push(ScopeFrame::FunctionLike {
                        local_vars: HashSet::new(),
                        global_vars: HashSet::new(),
                        type_params: tp_names,
                        local_imports: HashMap::new(),
                        local_bare_modules: Vec::new(),
                        local_typed_vals: HashMap::new(),
                    });
                }
                if let Some(rhs) = rhs_node {
                    let _ = self.eval_expr(
                        rhs,
                        ExprEvalMode {
                            in_type_annotation: true,
                            ..Default::default()
                        },
                    );
                } else {
                    let mut c = stmt.walk();
                    for child in stmt.named_children(&mut c) {
                        if Some(child) != lhs_node
                            && Some(child) != stmt.child_by_field_name("type_parameters")
                        {
                            let _ = self.eval_expr(
                                child,
                                ExprEvalMode {
                                    in_type_annotation: true,
                                    ..Default::default()
                                },
                            );
                        }
                    }
                }
                if pushed_tp_frame {
                    self.frames.pop();
                }
            }
            "expression_statement" => {
                let mut c = stmt.walk();
                for child in stmt.named_children(&mut c) {
                    match child.kind() {
                        "assignment" => self.visit_assignment(child),
                        "augmented_assignment" => self.visit_augmented_assignment(child),
                        _ => {
                            let _ = self.eval_expr(child, ExprEvalMode::default());
                        }
                    }
                }
            }
            "assignment" => self.visit_assignment(stmt),
            "augmented_assignment" => self.visit_augmented_assignment(stmt),
            "return_statement" | "yield" | "assert_statement" => {
                let mut c = stmt.walk();
                for child in stmt.named_children(&mut c) {
                    let _ = self.eval_expr(child, ExprEvalMode::default());
                }
            }
            "delete_statement" => {
                let mut c = stmt.walk();
                for child in stmt.named_children(&mut c) {
                    self.visit_lhs_target(child);
                }
            }
            "raise_statement" => {
                let anchor = unsafe_static_node(stmt);
                let mut c = stmt.walk();
                for child in stmt.named_children(&mut c) {
                    if child.kind() == "comment" {
                        continue;
                    }
                    let _ = self.eval_expr(
                        child,
                        ExprEvalMode {
                            is_raise_target: true,
                            snippet_anchor: Some(anchor),
                            ..Default::default()
                        },
                    );
                }
            }
            "if_statement" => {
                if let Some(cond) = stmt.child_by_field_name("condition") {
                    let _ = self.eval_expr(cond, ExprEvalMode::default());
                }
                if let Some(cons) = stmt.child_by_field_name("consequence") {
                    self.walk_block_statements(cons);
                }
                let mut c = stmt.walk();
                for alt in stmt.named_children(&mut c) {
                    match alt.kind() {
                        "elif_clause" => {
                            if let Some(cond) = alt.child_by_field_name("condition") {
                                let _ = self.eval_expr(cond, ExprEvalMode::default());
                            }
                            if let Some(cons) = alt.child_by_field_name("consequence") {
                                self.walk_block_statements(cons);
                            }
                        }
                        "else_clause" => {
                            if let Some(body) = alt.child_by_field_name("body") {
                                self.walk_block_statements(body);
                            }
                        }
                        _ => {}
                    }
                }
            }
            "while_statement" => {
                if let Some(cond) = stmt.child_by_field_name("condition") {
                    let _ = self.eval_expr(cond, ExprEvalMode::default());
                }
                if let Some(body) = stmt.child_by_field_name("body") {
                    self.walk_block_statements(body);
                }
                let mut c = stmt.walk();
                for child in stmt.named_children(&mut c) {
                    if child.kind() == "else_clause"
                        && let Some(b) = child.child_by_field_name("body")
                    {
                        self.walk_block_statements(b);
                    }
                }
            }
            "for_statement" => {
                let right_val = stmt
                    .child_by_field_name("right")
                    .and_then(|r| self.eval_expr(r, ExprEvalMode::default()));
                if let Some(left) = stmt.child_by_field_name("left") {
                    self.bind_loop_target_types(left, right_val.as_ref());
                    self.visit_lhs_target(left);
                }
                if let Some(body) = stmt.child_by_field_name("body") {
                    self.walk_block_statements(body);
                }
                let mut c = stmt.walk();
                for child in stmt.named_children(&mut c) {
                    if child.kind() == "else_clause"
                        && let Some(b) = child.child_by_field_name("body")
                    {
                        self.walk_block_statements(b);
                    }
                }
            }
            "with_statement" => {
                let mut c = stmt.walk();
                for child in stmt.named_children(&mut c) {
                    if child.kind() == "with_clause" {
                        let mut wc = child.walk();
                        for item in child.named_children(&mut wc) {
                            if item.kind() == "with_item" {
                                self.visit_with_item(item);
                            }
                        }
                    } else if child.kind() == "with_item" {
                        self.visit_with_item(child);
                    } else if child.kind() == "block" {
                        self.walk_block_statements(child);
                    }
                }
            }
            "try_statement" => {
                if let Some(body) = stmt.child_by_field_name("body") {
                    self.walk_block_statements(body);
                }
                let mut c = stmt.walk();
                for child in stmt.named_children(&mut c) {
                    match child.kind() {
                        "except_clause" | "except_group_clause" => {
                            self.visit_except_clause(child);
                        }
                        "else_clause" | "finally_clause" => {
                            if let Some(b) = child.child_by_field_name("body") {
                                self.walk_block_statements(b);
                            } else {
                                self.walk_block_statements(child);
                            }
                        }
                        _ => {}
                    }
                }
            }
            "match_statement" => {
                if let Some(subj) = stmt.child_by_field_name("subject") {
                    let _ = self.eval_expr(subj, ExprEvalMode::default());
                }
                if let Some(body) = stmt.child_by_field_name("body") {
                    let mut c = body.walk();
                    for clause in body.named_children(&mut c) {
                        if clause.kind() == "case_clause" {
                            self.visit_case_clause(clause);
                        }
                    }
                }
            }
            "global_statement"
            | "nonlocal_statement"
            | "pass_statement"
            | "break_statement"
            | "continue_statement"
            | "future_import_statement" => {}
            "block" | "ERROR" => {
                self.walk_block_statements(stmt);
            }
            _ => {
                let _ = self.eval_expr(stmt, ExprEvalMode::default());
            }
        }
    }

    fn push_def_scope_preview(&mut self, def_node: Node) -> Option<()> {
        let name = def_node
            .child_by_field_name("name")
            .map(|n| self.source[n.byte_range()].trim())?;
        if name.is_empty() {
            return None;
        }
        let kind = match def_node.kind() {
            "class_definition" => ScopeNodeKind::Class,
            "function_definition" => ScopeNodeKind::Function,
            _ => return None,
        };
        self.scope_chain.push((kind, name.to_string()));
        Some(())
    }

    fn visit_decorator(&mut self, dec_node: Node, enclosing_def_span: [usize; 2]) {
        let anchor = unsafe_static_node(dec_node);
        let mut c = dec_node.walk();
        for child in dec_node.named_children(&mut c) {
            if child.kind() == "comment" {
                continue;
            }
            // Skip `@ah("...")` completely
            if child.kind() == "call"
                && let Some(fn_node) = child.child_by_field_name("function")
                && self.matcher.is_ah_callee(fn_node, self.source)
            {
                continue;
            }
            let _ = self.eval_expr(
                child,
                ExprEvalMode {
                    is_decorator_callee: true,
                    enclosing_def_span: Some(enclosing_def_span),
                    snippet_anchor: Some(anchor),
                    ..Default::default()
                },
            );
        }
    }

    fn visit_class_def(&mut self, class_node: Node) {
        let Some(name_node) = class_node.child_by_field_name("name") else {
            return;
        };
        let cls_short = self.source[name_node.byte_range()].trim();
        let top_cls_path = self.current_top_class_chain_path().map(|parent| {
            if parent.is_empty() {
                cls_short.to_string()
            } else {
                format!("{parent}.{cls_short}")
            }
        });

        let mut tp_names = HashSet::new();
        self.scope_chain
            .push((ScopeNodeKind::Class, cls_short.to_string()));
        if let Some(tp) = class_node.child_by_field_name("type_parameters") {
            collect_type_param_names_and_visit_bounds(tp, self, &mut tp_names);
        }

        // Evaluate `superclasses` (`class Sub[T](Base[T], metaclass=Meta):`) with PEP 695 `type_params` in scope!
        if let Some(sc) = class_node.child_by_field_name("superclasses") {
            let pushed_sc_tp = !tp_names.is_empty();
            if pushed_sc_tp {
                self.frames.push(ScopeFrame::FunctionLike {
                    local_vars: HashSet::new(),
                    global_vars: HashSet::new(),
                    type_params: tp_names.clone(),
                    local_imports: HashMap::new(),
                    local_bare_modules: Vec::new(),
                    local_typed_vals: HashMap::new(),
                });
            }
            let anchor = unsafe_static_node(class_node);
            let mut c = sc.walk();
            for arg in sc.named_children(&mut c) {
                if arg.kind() == "comment" {
                    continue;
                }
                if arg.kind() == "keyword_argument" {
                    if let Some(val) = arg.child_by_field_name("value") {
                        let _ = self.eval_expr(
                            val,
                            ExprEvalMode {
                                snippet_anchor: Some(anchor),
                                ..Default::default()
                            },
                        );
                    }
                } else {
                    let _ = self.eval_expr(
                        arg,
                        ExprEvalMode {
                            is_inherit_base: true,
                            snippet_anchor: Some(anchor),
                            ..Default::default()
                        },
                    );
                }
            }
            if pushed_sc_tp {
                self.frames.pop();
            }
        }

        let class_id = top_cls_path
            .as_ref()
            .and_then(|p| self.env.classes.get(p).cloned());
        if let Some(body) = class_node.child_by_field_name("body") {
            self.class_id_stack.push(class_id.clone());
            let pushed_frame = if let Some(cid) = &class_id {
                self.frames.push(ScopeFrame::ClassBody {
                    class_id: cid.clone(),
                    type_params: tp_names,
                });
                true
            } else if !tp_names.is_empty() {
                self.frames.push(ScopeFrame::FunctionLike {
                    local_vars: HashSet::new(),
                    global_vars: HashSet::new(),
                    type_params: tp_names,
                    local_imports: HashMap::new(),
                    local_bare_modules: Vec::new(),
                    local_typed_vals: HashMap::new(),
                });
                true
            } else {
                false
            };

            self.walk_block_statements(body);

            if pushed_frame {
                self.frames.pop();
            }
            self.class_id_stack.pop();
        }
        self.scope_chain.pop();
    }

    fn visit_function_def(&mut self, func_node: Node) {
        let Some(name_node) = func_node.child_by_field_name("name") else {
            return;
        };
        let fn_name = self.source[name_node.byte_range()].trim();

        // 1. Evaluate type_parameters, parameter annotations & default expressions, and return_type
        // in the ENCLOSING lexical scope (with `scope_chain` reflecting this function/method)!
        self.scope_chain
            .push((ScopeNodeKind::Function, fn_name.to_string()));
        let mut tp_names = HashSet::new();
        if let Some(tp) = func_node.child_by_field_name("type_parameters") {
            collect_type_param_names_and_visit_bounds(tp, self, &mut tp_names);
        }

        let mut param_names = HashSet::new();
        let mut param_typed_vals = HashMap::new();

        if !tp_names.is_empty() {
            self.frames.push(ScopeFrame::FunctionLike {
                local_vars: HashSet::new(),
                global_vars: HashSet::new(),
                type_params: tp_names.clone(),
                local_imports: HashMap::new(),
                local_bare_modules: Vec::new(),
                local_typed_vals: HashMap::new(),
            });
        }

        if let Some(params) = func_node.child_by_field_name("parameters") {
            self.visit_function_parameters(params, &mut param_names, &mut param_typed_vals);
        }
        if let Some(ret_ty) = func_node.child_by_field_name("return_type") {
            let _ = self.eval_expr(
                ret_ty,
                ExprEvalMode {
                    in_type_annotation: true,
                    ..Default::default()
                },
            );
        }

        if !tp_names.is_empty() {
            self.frames.pop();
        }

        // 2. Pre-scan function body for local variable assignments, `global`/`nonlocal` statements, and nested defs
        if let Some(body) = func_node.child_by_field_name("body") {
            let mut global_vars = HashSet::new();
            let mut nonlocal_vars = HashSet::new();
            let mut assigned_locals = HashSet::new();
            let mut imported_local_names = HashSet::new();
            prescan_function_body_bindings(
                body,
                self.source,
                &mut global_vars,
                &mut nonlocal_vars,
                &mut assigned_locals,
                &mut imported_local_names,
            );

            let mut local_vars = param_names;
            for v in assigned_locals {
                if !global_vars.contains(&v)
                    && !nonlocal_vars.contains(&v)
                    && !imported_local_names.contains(&v)
                {
                    local_vars.insert(v);
                }
            }

            self.frames.push(ScopeFrame::FunctionLike {
                local_vars,
                global_vars,
                type_params: tp_names,
                local_imports: HashMap::new(),
                local_bare_modules: Vec::new(),
                local_typed_vals: param_typed_vals,
            });

            self.walk_block_statements(body);

            self.frames.pop();
        }
        self.scope_chain.pop();
    }

    fn visit_function_parameters(
        &mut self,
        params_node: Node,
        param_names: &mut HashSet<String>,
        param_typed_vals: &mut HashMap<String, ResolvedVal>,
    ) {
        let mut cursor = params_node.walk();
        for param in params_node.named_children(&mut cursor) {
            match param.kind() {
                "identifier" => {
                    let pname = self.source[param.byte_range()].trim();
                    if !pname.is_empty() {
                        param_names.insert(pname.to_string());
                    }
                }
                "default_parameter" => {
                    if let Some(n) = param.child_by_field_name("name") {
                        collect_pattern_identifiers(n, self.source, param_names);
                    }
                    if let Some(val) = param.child_by_field_name("value") {
                        let _ = self.eval_expr(val, ExprEvalMode::default());
                    }
                }
                "typed_parameter" | "typed_default_parameter" => {
                    let mut pname_opt = None;
                    let ty_node = param.child_by_field_name("type");
                    let val_node = param.child_by_field_name("value");

                    let mut pc = param.walk();
                    for sub in param.named_children(&mut pc) {
                        if Some(sub) == ty_node || Some(sub) == val_node || sub.kind() == "comment"
                        {
                            continue;
                        }
                        collect_pattern_identifiers(sub, self.source, param_names);
                        if sub.kind() == "identifier" && pname_opt.is_none() {
                            pname_opt = Some(self.source[sub.byte_range()].trim().to_string());
                        }
                    }

                    if let Some(t_node) = ty_node {
                        let _ = self.eval_expr(
                            t_node,
                            ExprEvalMode {
                                in_type_annotation: true,
                                ..Default::default()
                            },
                        );
                        if let Some(pname) = pname_opt
                            && !matches!(pname.as_str(), "self" | "cls")
                            && let Some(rval) = self.infer_resolved_val_from_type_node(t_node)
                        {
                            param_typed_vals.insert(pname, rval);
                        }
                    }
                    if let Some(v_node) = val_node {
                        let _ = self.eval_expr(v_node, ExprEvalMode::default());
                    }
                }
                "list_splat_pattern" | "dictionary_splat_pattern" => {
                    collect_pattern_identifiers(param, self.source, param_names);
                }
                _ => {}
            }
        }
    }

    fn visit_assignment(&mut self, node: Node) {
        let ty_node = node.child_by_field_name("type");
        let right_node = node.child_by_field_name("right");
        let left_node = node.child_by_field_name("left");

        let mut inferred_val = None;
        if let Some(t_node) = ty_node {
            let _ = self.eval_expr(
                t_node,
                ExprEvalMode {
                    in_type_annotation: true,
                    ..Default::default()
                },
            );
            inferred_val = self.infer_resolved_val_from_type_node(t_node);
        }

        if let Some(r_node) = right_node {
            let rhs_val = self.eval_expr(r_node, ExprEvalMode::default());
            if inferred_val.is_none() {
                inferred_val = rhs_val.and_then(|v| self.normalize_assigned_val(v));
            }
        }

        if let Some(l_node) = left_node {
            if l_node.kind() == "identifier"
                && let Some(rval) = inferred_val
            {
                let vname = self.source[l_node.byte_range()].trim();
                self.record_local_var_type(vname, rval);
            }
            self.visit_lhs_target(l_node);
        }
    }

    fn visit_augmented_assignment(&mut self, node: Node) {
        if let Some(r_node) = node.child_by_field_name("right") {
            let _ = self.eval_expr(r_node, ExprEvalMode::default());
        }
        if let Some(l_node) = node.child_by_field_name("left") {
            self.visit_lhs_target(l_node);
        }
    }

    fn visit_lhs_target(&mut self, lhs: Node) {
        match lhs.kind() {
            "pattern_list"
            | "tuple_pattern"
            | "list_pattern"
            | "tuple"
            | "list"
            | "parenthesized_expression"
            | "list_splat_pattern" => {
                let mut c = lhs.walk();
                for child in lhs.named_children(&mut c) {
                    self.visit_lhs_target(child);
                }
            }
            "identifier" | "attribute" => {
                let _ = self.eval_expr(
                    lhs,
                    ExprEvalMode {
                        is_write_lhs: true,
                        ..Default::default()
                    },
                );
            }
            _ => {
                // e.g. `subscript` `arr[idx] = val` -> both `arr` and `idx` are READ, not reassigned!
                let _ = self.eval_expr(lhs, ExprEvalMode::default());
            }
        }
    }

    fn visit_with_item(&mut self, item: Node) {
        let mut cursor = item.walk();
        for child in item.named_children(&mut cursor) {
            if child.kind() == "as_pattern" {
                let alias = child.child_by_field_name("alias");
                let mut ac = child.walk();
                let ctx_expr = child
                    .named_children(&mut ac)
                    .find(|&c| Some(c) != alias && c.kind() != "comment");
                let mut val = None;
                if let Some(e) = ctx_expr {
                    val = self
                        .eval_expr(e, ExprEvalMode::default())
                        .and_then(|v| self.normalize_assigned_val(v));
                }
                if let Some(a_node) = alias {
                    if a_node.kind() == "identifier"
                        && let Some(rval) = val
                    {
                        let aname = self.source[a_node.byte_range()].trim();
                        self.record_local_var_type(aname, rval);
                    }
                    self.visit_lhs_target(a_node);
                }
            } else {
                let _ = self.eval_expr(child, ExprEvalMode::default());
            }
        }
    }

    fn visit_except_clause(&mut self, clause: Node) {
        let mut cursor = clause.walk();
        for child in clause.named_children(&mut cursor) {
            match child.kind() {
                "comment" => {}
                "block" => self.walk_block_statements(child),
                "as_pattern" => {
                    let alias = child.child_by_field_name("alias");
                    let mut ac = child.walk();
                    for sub in child.named_children(&mut ac) {
                        if Some(sub) == alias || sub.kind() == "comment" {
                            continue;
                        }
                        let _ = self.eval_expr(
                            sub,
                            ExprEvalMode {
                                is_except_target: true,
                                ..Default::default()
                            },
                        );
                    }
                }
                _ => {
                    let _ = self.eval_expr(
                        child,
                        ExprEvalMode {
                            is_except_target: true,
                            ..Default::default()
                        },
                    );
                }
            }
        }
    }

    fn visit_case_clause(&mut self, clause: Node) {
        let guard = clause.child_by_field_name("guard");
        let consequence = clause.child_by_field_name("consequence");
        let mut c = clause.walk();
        for child in clause.named_children(&mut c) {
            if Some(child) == consequence {
                self.walk_block_statements(child);
            } else if Some(child) == guard {
                let _ = self.eval_expr(child, ExprEvalMode::default());
            } else if child.kind() != "comment" {
                self.visit_match_pattern(child);
            }
        }
    }

    fn visit_match_pattern(&mut self, pat: Node) {
        match pat.kind() {
            "class_pattern" => {
                // First child of `class_pattern` (`case Order(status=s):`) is the class dotted_name/identifier!
                let mut c = pat.walk();
                let mut first = true;
                for child in pat.named_children(&mut c) {
                    if child.kind() == "comment" {
                        continue;
                    }
                    if first {
                        first = false;
                        let _ = self.eval_expr(child, ExprEvalMode::default());
                    } else {
                        self.visit_match_pattern(child);
                    }
                }
            }
            "dotted_name" | "attribute" => {
                // Value pattern constant (`case Color.RED:` or `case config.OK:`)
                if !pat.byte_range().is_empty() && self.source[pat.byte_range()].contains('.') {
                    let _ = self.eval_expr(pat, ExprEvalMode::default());
                }
            }
            _ => {
                let mut c = pat.walk();
                for child in pat.named_children(&mut c) {
                    self.visit_match_pattern(child);
                }
            }
        }
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Import Statements (`import ...` and `from ... import ...`)
    // ─────────────────────────────────────────────────────────────────────────

    fn visit_import_statement(&mut self, stmt: Node) {
        let mut cursor = stmt.walk();
        for child in stmt.named_children(&mut cursor) {
            match child.kind() {
                "dotted_name" => {
                    let mod_name = self.source[child.byte_range()].trim();
                    self.record_local_import_binding(None, mod_name, None);
                    if let Some(target_file) = self.index.module_to_file.get(mod_name) {
                        self.emit_hit_for_import(
                            &EntityKey::Module(target_file.clone()),
                            child,
                            stmt,
                        );
                    }
                }
                "aliased_import" => {
                    let Some(name_n) = child.child_by_field_name("name") else {
                        continue;
                    };
                    let mod_name = self.source[name_n.byte_range()].trim();
                    let alias = child
                        .child_by_field_name("alias")
                        .map(|a| self.source[a.byte_range()].trim());
                    self.record_local_import_binding(alias, mod_name, None);
                    if let Some(target_file) = self.index.module_to_file.get(mod_name) {
                        self.emit_hit_for_import(
                            &EntityKey::Module(target_file.clone()),
                            child,
                            stmt,
                        );
                    }
                }
                _ => {}
            }
        }
    }

    fn visit_import_from_statement(&mut self, stmt: Node) {
        let mod_field = stmt.child_by_field_name("module_name");
        let resolved_base_mod = match mod_field {
            Some(m) if m.kind() == "relative_import" => {
                let raw = self.source[m.byte_range()].trim();
                let dots = raw.chars().take_while(|&c| c == '.').count();
                let rest = raw[dots..].trim();
                resolve_relative_module(
                    &self.env.package_parts,
                    dots,
                    if rest.is_empty() { None } else { Some(rest) },
                )
            }
            Some(m) => {
                let raw = self.source[m.byte_range()].trim().to_string();
                self.resolve_non_relative_import_module(&raw)
            }
            None => String::new(),
        };

        // Check if `from <resolved_base_mod> import ...` directly references a queried `module` target!
        if !resolved_base_mod.is_empty()
            && let Some(mod_file) = self.index.module_to_file.get(&resolved_base_mod)
        {
            let anchor_node = mod_field.unwrap_or(stmt);
            self.emit_hit_for_import(&EntityKey::Module(mod_file.clone()), anchor_node, stmt);
        }

        let mut cursor = stmt.walk();
        for child in stmt.named_children(&mut cursor) {
            if Some(child) == mod_field || child.kind() == "comment" {
                continue;
            }
            match child.kind() {
                "wildcard_import" => {
                    if let Some(mod_file) = self.index.module_to_file.get(&resolved_base_mod) {
                        // `from mod import *` imports every top-level / exported target in `mod_file`!
                        for t in self.selected_targets {
                            if t.kind != "module"
                                && lookup_entity_in_module(mod_file, &t.short_name, self.index, 0)
                                    .is_some_and(|val| {
                                        resolved_val_entity_key(&val).as_ref() == Some(&t.key)
                                    })
                            {
                                self.emit_hit_for_import(&t.key, child, stmt);
                            }
                        }
                    }
                }
                "dotted_name" | "identifier" => {
                    let sym = self.source[child.byte_range()].trim();
                    self.handle_from_import_item(&resolved_base_mod, sym, None, child, stmt);
                }
                "aliased_import" => {
                    let Some(name_n) = child.child_by_field_name("name") else {
                        continue;
                    };
                    let sym = self.source[name_n.byte_range()].trim();
                    let alias = child
                        .child_by_field_name("alias")
                        .map(|a| self.source[a.byte_range()].trim());
                    self.handle_from_import_item(&resolved_base_mod, sym, alias, child, stmt);
                }
                _ => {}
            }
        }
    }

    fn resolve_non_relative_import_module(&self, raw_mod: &str) -> String {
        if self.index.module_to_file.contains_key(raw_mod) {
            return raw_mod.to_string();
        }
        // Check sibling script inside the same directory (e.g. `from helper import foo` in non-package dir)
        if let Some(parent_dir) = Path::new(self.file_path).parent() {
            let dir_str = parent_dir.to_string_lossy();
            let cand_path = if dir_str.is_empty() {
                format!("{}.py", raw_mod.replace('.', "/"))
            } else {
                format!("{dir_str}/{}.py", raw_mod.replace('.', "/"))
            };
            if let Some(env) = self.index.envs_by_file.get(&cand_path) {
                return env.module_name.clone();
            }
        }
        raw_mod.to_string()
    }

    fn handle_from_import_item(
        &mut self,
        base_mod: &str,
        sym: &str,
        alias: Option<&str>,
        item_node: Node,
        stmt_node: Node,
    ) {
        self.record_local_import_binding(alias.or(Some(sym)), base_mod, Some(sym));

        let cand_submod = if base_mod.is_empty() {
            sym.to_string()
        } else {
            format!("{base_mod}.{sym}")
        };
        if let Some(sub_file) = self.index.module_to_file.get(&cand_submod) {
            self.emit_hit_for_import(&EntityKey::Module(sub_file.clone()), item_node, stmt_node);
            return;
        }

        if let Some(mod_file) = self.index.module_to_file.get(base_mod)
            && let Some(val) = lookup_entity_in_module(mod_file, sym, self.index, 0)
            && let Some(ekey) = resolved_val_entity_key(&val)
        {
            self.emit_hit_for_import(&ekey, item_node, stmt_node);
        }
    }

    fn record_local_import_binding(
        &mut self,
        bound_alias: Option<&str>,
        base_mod: &str,
        symbol: Option<&str>,
    ) {
        let resolved_mod = self.resolve_non_relative_import_module(base_mod);
        let Some(ScopeFrame::FunctionLike {
            local_imports,
            local_bare_modules,
            ..
        }) = self.frames.last_mut()
        else {
            return;
        };

        match symbol {
            Some(sym) => {
                let bound = bound_alias.unwrap_or(sym).to_string();
                let cand_submod = if resolved_mod.is_empty() {
                    sym.to_string()
                } else {
                    format!("{resolved_mod}.{sym}")
                };
                if self.index.module_to_file.contains_key(&cand_submod) {
                    local_imports.insert(bound, ImportedBinding::Module(cand_submod));
                } else {
                    local_imports.insert(
                        bound,
                        ImportedBinding::Symbol {
                            module: resolved_mod,
                            symbol: sym.to_string(),
                        },
                    );
                }
            }
            None => {
                if let Some(alias) = bound_alias {
                    local_imports.insert(alias.to_string(), ImportedBinding::Module(resolved_mod));
                } else if !resolved_mod.is_empty() && !local_bare_modules.contains(&resolved_mod) {
                    local_bare_modules.push(resolved_mod);
                }
            }
        }
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Expression & Type Annotation Evaluator (Single-Pass Recursive)
    // ─────────────────────────────────────────────────────────────────────────

    fn eval_expr(&mut self, node: Node, mode: ExprEvalMode) -> Option<ResolvedVal> {
        match node.kind() {
            "comment" => None,

            "type" => {
                let mut res = None;
                let mut c = node.walk();
                for child in node.named_children(&mut c) {
                    res = self.eval_expr(
                        child,
                        ExprEvalMode {
                            in_type_annotation: true,
                            ..mode
                        },
                    );
                }
                res
            }

            "string" => {
                // 1. Always evaluate embedded f-string `{...}` interpolations as runtime expressions!
                let mut has_interpolation = false;
                let mut c = node.walk();
                for child in node.named_children(&mut c) {
                    if child.kind() == "interpolation" {
                        has_interpolation = true;
                        let mut ic = child.walk();
                        for expr in child.named_children(&mut ic) {
                            if expr.kind() != "format_specifier" && expr.kind() != "type_conversion"
                            {
                                let _ = self.eval_expr(expr, ExprEvalMode::default());
                            }
                        }
                    }
                }
                // 2. If inside a type annotation (`def f() -> "Order":` or `Optional["Order"]`),
                //    resolve forward-ref type string (excluding PEP 586 `Literal["..."]` string values!).
                if mode.in_type_annotation && !mode.in_literal_type_arg && !has_interpolation {
                    self.eval_forward_ref_type_string(node);
                }
                None
            }

            "identifier" => {
                let ident = self.source[node.byte_range()].trim();
                if ident.is_empty() || matches!(ident, "True" | "False" | "None" | "Ellipsis") {
                    return None;
                }
                let val = self.resolve_bare_identifier(ident)?;
                if let Some(ekey) = resolved_val_entity_key(&val) {
                    let kind = classify_entity_ref_kind(&val, mode);
                    self.maybe_emit_hit(&ekey, node, kind, mode);
                }
                Some(val)
            }

            "dotted_name" => {
                let raw = self.source[node.byte_range()].trim();
                let segs: Vec<&str> = raw.split('.').map(str::trim).collect();
                if segs.is_empty() {
                    return None;
                }
                let mut curr = self.resolve_bare_identifier(segs[0])?;
                if segs.len() == 1 {
                    if let Some(ekey) = resolved_val_entity_key(&curr) {
                        let kind = classify_entity_ref_kind(&curr, mode);
                        self.maybe_emit_hit(&ekey, node, kind, mode);
                    }
                    return Some(curr);
                }
                for (idx, seg) in segs[1..].iter().enumerate() {
                    let is_last = idx + 2 == segs.len();
                    if !is_last && let Some(ekey) = resolved_val_entity_key(&curr) {
                        let inter_mode = if mode.in_type_annotation {
                            ExprEvalMode {
                                in_type_annotation: true,
                                ..Default::default()
                            }
                        } else {
                            ExprEvalMode::default()
                        };
                        self.maybe_emit_hit(
                            &ekey,
                            node,
                            classify_entity_ref_kind(&curr, inter_mode),
                            inter_mode,
                        );
                    }
                    curr = self.resolve_member_on_val(&curr, seg)?;
                }
                if let Some(ekey) = resolved_val_entity_key(&curr) {
                    let kind = classify_entity_ref_kind(&curr, mode);
                    self.maybe_emit_hit(&ekey, node, kind, mode);
                }
                Some(curr)
            }

            "attribute" => {
                let obj_node = node.child_by_field_name("object")?;
                let attr_node = node.child_by_field_name("attribute")?;
                let attr_name = self.source[attr_node.byte_range()].trim();
                if attr_name.is_empty() {
                    return None;
                }
                let obj_mode = if mode.in_type_annotation {
                    ExprEvalMode {
                        in_type_annotation: true,
                        ..Default::default()
                    }
                } else {
                    ExprEvalMode {
                        enclosing_def_span: mode.enclosing_def_span,
                        ..Default::default()
                    }
                };
                let obj_val = self.eval_expr(obj_node, obj_mode)?;
                let Some(member_val) = self.resolve_member_on_val(&obj_val, attr_name) else {
                    if mode.is_direct_callee {
                        return resolve_builtin_container_method(&obj_val, attr_name)
                            .map(|ret| ResolvedVal::BuiltinCallResult(Box::new(ret)));
                    }
                    return None;
                };
                if let Some(ekey) = resolved_val_entity_key(&member_val) {
                    let kind = classify_entity_ref_kind(&member_val, mode);
                    self.maybe_emit_hit(&ekey, attr_node, kind, mode);
                }
                // If `member_val` is a `@property` method accessed as an attribute (not `obj.prop()`),
                // its runtime value is an instance of the property's return type!
                if !mode.is_direct_callee
                    && !mode.is_write_lhs
                    && let ResolvedVal::Method {
                        is_property: true,
                        return_type: Some((mfile, rty)),
                        ..
                    } = &member_val
                    && let Some(ret_val) = self.resolve_type_string_to_val(rty, mfile)
                {
                    return Some(ret_val);
                }
                Some(member_val)
            }

            "call" => {
                let func_node = node.child_by_field_name("function")?;
                if self.matcher.is_ah_callee(func_node, self.source) {
                    return None;
                }

                // Special handling for `super()` / `super(Cls, self)`
                if func_node.kind() == "identifier"
                    && self.source[func_node.byte_range()].trim() == "super"
                {
                    if let Some(args) = node.child_by_field_name("arguments") {
                        self.eval_call_arguments(args);
                    }
                    return Some(ResolvedVal::Super);
                }

                let call_anchor = mode
                    .snippet_anchor
                    .unwrap_or_else(|| unsafe_static_node(node));

                let callee_mode = ExprEvalMode {
                    is_direct_callee: true,
                    is_decorator_callee: mode.is_decorator_callee,
                    is_raise_target: mode.is_raise_target,
                    enclosing_def_span: mode.enclosing_def_span,
                    snippet_anchor: Some(call_anchor),
                    ..Default::default()
                };

                let func_val = self.eval_expr(func_node, callee_mode);

                if let Some(args) = node.child_by_field_name("arguments") {
                    self.eval_call_arguments(args);
                }

                match func_val {
                    Some(ResolvedVal::Class(cid)) => {
                        // Instantiating `ClassName(...)` also invokes `ClassName.__init__` / `__new__` / `__post_init__`!
                        for ctor_method_id in
                            resolve_class_instantiation_methods(&cid, &self.index.classes_by_id)
                        {
                            self.maybe_emit_hit(
                                &EntityKey::Method(ctor_method_id),
                                func_node,
                                RefKind::Call,
                                ExprEvalMode {
                                    snippet_anchor: Some(call_anchor),
                                    ..Default::default()
                                },
                            );
                        }
                        Some(ResolvedVal::Instance { class_id: cid })
                    }
                    Some(ResolvedVal::Instance { class_id })
                    | Some(ResolvedVal::Variable {
                        instance_class: Some(class_id),
                        ..
                    })
                    | Some(ResolvedVal::Attribute {
                        instance_class: Some(class_id),
                        ..
                    }) => {
                        if let Some(call_mid) = resolve_method_on_class_mro(
                            &class_id,
                            "__call__",
                            false,
                            false,
                            &self.index.classes_by_id,
                        ) {
                            self.maybe_emit_hit(
                                &EntityKey::Method(call_mid),
                                func_node,
                                RefKind::Call,
                                ExprEvalMode {
                                    snippet_anchor: Some(call_anchor),
                                    ..Default::default()
                                },
                            );
                        }
                        None
                    }
                    Some(ResolvedVal::Function {
                        return_type: Some((mfile, rty)),
                        ..
                    })
                    | Some(ResolvedVal::Method {
                        return_type: Some((mfile, rty)),
                        ..
                    }) => self.resolve_type_string_to_val(&rty, &mfile),
                    Some(ResolvedVal::BuiltinCallResult(ret_val)) => Some(*ret_val),
                    _ => None,
                }
            }

            "generic_type" => {
                // e.g. `list[Order]`, `Annotated[Order, ah("..."), Depends(fn)]`, `Base[T]` (when in `class Sub(Base[T]):`)
                let mut c = node.walk();
                let mut children = node
                    .named_children(&mut c)
                    .filter(|n| n.kind() != "comment");
                let head_node = children.next()?;
                let head_txt = clean_code_slice(head_node, self.source);
                let is_annotated = head_txt == "Annotated" || head_txt.ends_with(".Annotated");
                let is_literal = head_txt == "Literal" || head_txt.ends_with(".Literal");

                let head_mode = if mode.is_inherit_base {
                    ExprEvalMode {
                        is_inherit_base: true,
                        snippet_anchor: mode.snippet_anchor,
                        ..Default::default()
                    }
                } else {
                    ExprEvalMode {
                        in_type_annotation: mode.in_type_annotation,
                        ..Default::default()
                    }
                };
                let head_val = self.eval_expr(head_node, head_mode);

                for rest in children {
                    if rest.kind() == "type_parameter" {
                        let mut tc = rest.walk();
                        for (idx, targ) in rest
                            .named_children(&mut tc)
                            .filter(|n| n.kind() != "comment")
                            .enumerate()
                        {
                            if is_annotated && idx > 0 {
                                // `Annotated` 2nd+ args are runtime metadata expressions (`Depends(fn)`), NOT types!
                                let inner = if targ.kind() == "type" {
                                    let mut ic = targ.walk();
                                    let first = targ.named_children(&mut ic).next();
                                    first.unwrap_or(targ)
                                } else {
                                    targ
                                };
                                let _ = self.eval_expr(inner, ExprEvalMode::default());
                            } else {
                                let _ = self.eval_expr(
                                    targ,
                                    ExprEvalMode {
                                        in_type_annotation: true,
                                        in_literal_type_arg: mode.in_literal_type_arg || is_literal,
                                        ..Default::default()
                                    },
                                );
                            }
                        }
                    } else {
                        let _ = self.eval_expr(
                            rest,
                            ExprEvalMode {
                                in_type_annotation: true,
                                in_literal_type_arg: mode.in_literal_type_arg || is_literal,
                                ..Default::default()
                            },
                        );
                    }
                }
                head_val
            }

            "subscript" => {
                let val_node = node.child_by_field_name("value")?;
                let head_txt = clean_code_slice(val_node, self.source);
                let is_annotated = head_txt == "Annotated" || head_txt.ends_with(".Annotated");
                let is_literal = head_txt == "Literal" || head_txt.ends_with(".Literal");

                let head_mode = if mode.is_inherit_base {
                    ExprEvalMode {
                        is_inherit_base: true,
                        snippet_anchor: mode.snippet_anchor,
                        ..Default::default()
                    }
                } else {
                    ExprEvalMode {
                        in_type_annotation: mode.in_type_annotation,
                        ..Default::default()
                    }
                };
                let container_val = self.eval_expr(val_node, head_mode);

                let mut is_slice = false;
                let mut c = node.walk();
                let sub_args: Vec<Node> = node
                    .named_children(&mut c)
                    .filter(|&n| n != val_node && n.kind() != "comment")
                    .collect();

                for (idx, arg) in sub_args.into_iter().enumerate() {
                    if arg.kind() == "slice" {
                        is_slice = true;
                    }
                    let arg_is_type = if is_annotated {
                        idx == 0
                    } else {
                        mode.in_type_annotation || mode.is_inherit_base
                    };
                    let _ = self.eval_expr(
                        arg,
                        ExprEvalMode {
                            in_type_annotation: arg_is_type,
                            in_literal_type_arg: arg_is_type
                                && (mode.in_literal_type_arg || is_literal),
                            ..Default::default()
                        },
                    );
                }

                if !mode.in_type_annotation
                    && !mode.is_inherit_base
                    && let Some(cv) = container_val
                {
                    return match cv {
                        ResolvedVal::Collection { elem_class_id }
                        | ResolvedVal::Variable {
                            elem_class: Some(elem_class_id),
                            ..
                        }
                        | ResolvedVal::Attribute {
                            elem_class: Some(elem_class_id),
                            ..
                        } => {
                            if is_slice {
                                Some(ResolvedVal::Collection { elem_class_id })
                            } else {
                                Some(ResolvedVal::Instance {
                                    class_id: elem_class_id,
                                })
                            }
                        }
                        ResolvedVal::DictCollection { val_class_id }
                        | ResolvedVal::Variable {
                            dict_val_class: Some(val_class_id),
                            ..
                        }
                        | ResolvedVal::Attribute {
                            dict_val_class: Some(val_class_id),
                            ..
                        } => Some(ResolvedVal::Instance {
                            class_id: val_class_id,
                        }),
                        // Generic class constructor `MyBox[int](...)`
                        ResolvedVal::Class(cid) => Some(ResolvedVal::Class(cid)),
                        _ => None,
                    };
                }
                container_val
            }

            "named_expression" => {
                // `(x := get_order())`
                let val_res = node
                    .child_by_field_name("value")
                    .and_then(|v| self.eval_expr(v, ExprEvalMode::default()));
                if let Some(name_n) = node.child_by_field_name("name") {
                    if name_n.kind() == "identifier"
                        && let Some(ref rv) = val_res
                        && let Some(norm) = self.normalize_assigned_val(rv.clone())
                    {
                        let vname = self.source[name_n.byte_range()].trim();
                        self.record_local_var_type(vname, norm);
                    }
                    self.visit_lhs_target(name_n);
                }
                val_res
            }

            "lambda" => {
                let mut l_params = HashSet::new();
                if let Some(params) = node.child_by_field_name("parameters") {
                    let mut dummy_types = HashMap::new();
                    self.visit_function_parameters(params, &mut l_params, &mut dummy_types);
                }
                self.frames.push(ScopeFrame::FunctionLike {
                    local_vars: l_params,
                    global_vars: HashSet::new(),
                    type_params: HashSet::new(),
                    local_imports: HashMap::new(),
                    local_bare_modules: Vec::new(),
                    local_typed_vals: HashMap::new(),
                });
                if let Some(body) = node.child_by_field_name("body") {
                    let _ = self.eval_expr(body, ExprEvalMode::default());
                }
                self.frames.pop();
                None
            }

            "list_comprehension"
            | "set_comprehension"
            | "dictionary_comprehension"
            | "generator_expression" => {
                self.eval_comprehension(node);
                None
            }

            "await" | "parenthesized_expression" | "list_splat" | "dictionary_splat" => {
                let mut res = None;
                let mut count = 0usize;
                let mut c = node.walk();
                for child in node.named_children(&mut c) {
                    if child.kind() == "comment" {
                        continue;
                    }
                    count += 1;
                    res = self.eval_expr(child, mode);
                }
                if count == 1 { res } else { None }
            }

            "tuple" => {
                // Note: `except (ErrA, ErrB):` passes `is_except_target: true` to every tuple element!
                let elem_mode = ExprEvalMode {
                    in_type_annotation: mode.in_type_annotation,
                    in_literal_type_arg: mode.in_literal_type_arg,
                    is_except_target: mode.is_except_target,
                    ..Default::default()
                };
                let mut c = node.walk();
                for child in node.named_children(&mut c) {
                    let _ = self.eval_expr(child, elem_mode);
                }
                None
            }

            "union_type" | "binary_operator" if mode.in_type_annotation => {
                let mut c = node.walk();
                for child in node.named_children(&mut c) {
                    let _ = self.eval_expr(
                        child,
                        ExprEvalMode {
                            in_type_annotation: true,
                            ..Default::default()
                        },
                    );
                }
                None
            }

            "boolean_operator" => {
                let left_val = node
                    .child_by_field_name("left")
                    .and_then(|l| self.eval_expr(l, ExprEvalMode::default()));
                let right_val = node
                    .child_by_field_name("right")
                    .and_then(|r| self.eval_expr(r, ExprEvalMode::default()));
                let is_and = node
                    .child_by_field_name("operator")
                    .is_some_and(|op| self.source[op.byte_range()].trim() == "and");
                if is_and {
                    self.prefer_typed_branch_val(right_val, left_val)
                } else {
                    self.prefer_typed_branch_val(left_val, right_val)
                }
            }

            "conditional_expression" => {
                let mut c = node.walk();
                let named: Vec<Node> = node
                    .named_children(&mut c)
                    .filter(|n| n.kind() != "comment")
                    .collect();
                if named.len() == 3 {
                    let conseq = self.eval_expr(named[0], ExprEvalMode::default());
                    let _ = self.eval_expr(named[1], ExprEvalMode::default());
                    let alt = self.eval_expr(named[2], ExprEvalMode::default());
                    self.prefer_typed_branch_val(conseq, alt)
                } else {
                    for child in named {
                        let _ = self.eval_expr(child, ExprEvalMode::default());
                    }
                    None
                }
            }

            _ => {
                let mut c = node.walk();
                for child in node.named_children(&mut c) {
                    let _ = self.eval_expr(child, ExprEvalMode::default());
                }
                None
            }
        }
    }

    fn eval_call_arguments(&mut self, args_node: Node) {
        let mut c = args_node.walk();
        for arg in args_node.named_children(&mut c) {
            if arg.kind() == "comment" {
                continue;
            }
            if arg.kind() == "keyword_argument" {
                // Do NOT evaluate `keyword_argument.name` (`foo(bar=1)`'s `bar` is a keyword name, not a local variable!)
                if let Some(val) = arg.child_by_field_name("value") {
                    let _ = self.eval_expr(
                        val,
                        ExprEvalMode {
                            snippet_anchor: Some(unsafe_static_node(
                                args_node.parent().unwrap_or(args_node),
                            )),
                            ..Default::default()
                        },
                    );
                }
            } else {
                let _ = self.eval_expr(
                    arg,
                    ExprEvalMode {
                        snippet_anchor: Some(unsafe_static_node(
                            args_node.parent().unwrap_or(args_node),
                        )),
                        ..Default::default()
                    },
                );
            }
        }
    }

    fn eval_comprehension(&mut self, comp_node: Node) {
        // In Python 3, the outermost `for_in_clause.right` iterable is evaluated in the ENCLOSING scope,
        // while loop target variables and subsequent clauses/body are evaluated in the comprehension's own scope!
        let mut clauses = Vec::new();
        let mut body_nodes = Vec::new();
        let mut c = comp_node.walk();
        for child in comp_node.named_children(&mut c) {
            match child.kind() {
                "for_in_clause" | "if_clause" => clauses.push(child),
                "comment" => {}
                _ => body_nodes.push(child),
            }
        }

        let mut comp_locals = HashSet::new();
        for cl in &clauses {
            if cl.kind() == "for_in_clause"
                && let Some(left) = cl.child_by_field_name("left")
            {
                collect_pattern_identifiers(left, self.source, &mut comp_locals);
            }
        }

        let mut first_iter_val = None;
        if let Some(first_for) = clauses.first()
            && first_for.kind() == "for_in_clause"
            && let Some(right) = first_for.child_by_field_name("right")
        {
            first_iter_val = self.eval_expr(right, ExprEvalMode::default());
        }

        self.frames.push(ScopeFrame::FunctionLike {
            local_vars: comp_locals,
            global_vars: HashSet::new(),
            type_params: HashSet::new(),
            local_imports: HashMap::new(),
            local_bare_modules: Vec::new(),
            local_typed_vals: HashMap::new(),
        });

        for (idx, cl) in clauses.iter().enumerate() {
            if cl.kind() == "for_in_clause" {
                let iter_val = if idx == 0 {
                    first_iter_val.take()
                } else {
                    cl.child_by_field_name("right")
                        .and_then(|r| self.eval_expr(r, ExprEvalMode::default()))
                };
                if let Some(left) = cl.child_by_field_name("left") {
                    self.bind_loop_target_types(left, iter_val.as_ref());
                }
            } else if cl.kind() == "if_clause" {
                let mut ic = cl.walk();
                for sub in cl.named_children(&mut ic) {
                    let _ = self.eval_expr(sub, ExprEvalMode::default());
                }
            }
        }

        for b in body_nodes {
            let _ = self.eval_expr(b, ExprEvalMode::default());
        }

        self.frames.pop();
    }

    fn eval_forward_ref_type_string(&mut self, str_node: Node) {
        let raw = self.source[str_node.byte_range()].trim();
        let Some(first_quote_idx) = raw.find(['"', '\'']) else {
            return;
        };
        let prefix = &raw[..first_quote_idx];
        // PEP 484 forward references must be Unicode `str` literals (`"..."`, `r"..."`, `u"..."`), NEVER `bytes` (`b"..."`)!
        if prefix.chars().any(|c| matches!(c, 'b' | 'B')) {
            return;
        }
        let unquoted = raw[first_quote_idx..].trim_matches(['"', '\'']).trim();
        if unquoted.is_empty()
            || unquoted.contains(['\n', '\r', ' ']) && !unquoted.contains(['[', '|', ','])
        {
            return;
        }
        let sanitized = mask_literal_string_values_in_type_expr(unquoted);
        // Extract dotted identifier tokens inside the type expression string (e.g. `"Optional[pkg.Order]"` -> `Optional`, `pkg.Order`)
        for token in split_type_expr_tokens(&sanitized) {
            if matches!(
                token,
                "None"
                    | "Any"
                    | "Optional"
                    | "Union"
                    | "List"
                    | "Dict"
                    | "Set"
                    | "Tuple"
                    | "list"
                    | "dict"
                    | "set"
                    | "tuple"
                    | "int"
                    | "str"
                    | "float"
                    | "bool"
                    | "bytes"
            ) {
                continue;
            }
            let segs: Vec<&str> = token.split('.').collect();
            if let Some(mut curr) = self.resolve_bare_identifier(segs[0]) {
                let mut ok = true;
                for seg in &segs[1..] {
                    if let Some(next) = self.resolve_member_on_val(&curr, seg) {
                        curr = next;
                    } else {
                        ok = false;
                        break;
                    }
                }
                if ok && let Some(ekey) = resolved_val_entity_key(&curr) {
                    self.maybe_emit_hit(
                        &ekey,
                        str_node,
                        RefKind::Type,
                        ExprEvalMode {
                            in_type_annotation: true,
                            ..Default::default()
                        },
                    );
                }
            }
        }
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Lexical & Cross-Module Identifier / Member Resolution
    // ─────────────────────────────────────────────────────────────────────────

    fn resolve_bare_identifier(&self, ident: &str) -> Option<ResolvedVal> {
        // `self` / `cls` inside an enclosing class method
        if matches!(ident, "self" | "cls")
            && let Some(cid) = self.current_enclosing_class_id()
        {
            if ident == "cls" {
                return Some(ResolvedVal::Class(cid.to_string()));
            }
            return Some(ResolvedVal::Instance {
                class_id: cid.to_string(),
            });
        }

        // Walk lexical scope stack from innermost to outermost.
        // Python rule: `ClassBody` is ONLY visible if it is the IMMEDIATE innermost frame!
        let mut force_module_global = false;
        for (rev_idx, frame) in self.frames.iter().rev().enumerate() {
            match frame {
                ScopeFrame::ClassBody {
                    class_id,
                    type_params,
                } => {
                    if type_params.contains(ident) {
                        return None;
                    }
                    if rev_idx == 0
                        && let Some(cm) = self.index.classes_by_id.get(class_id)
                        && let Some(val) = lookup_own_class_member(cm, ident, self.index)
                    {
                        return Some(val);
                    }
                }
                ScopeFrame::FunctionLike {
                    local_vars,
                    global_vars,
                    type_params,
                    local_imports,
                    local_bare_modules,
                    local_typed_vals,
                } => {
                    if type_params.contains(ident) {
                        return None;
                    }
                    if global_vars.contains(ident) {
                        force_module_global = true;
                        break;
                    }
                    if let Some(binding) = local_imports.get(ident) {
                        return resolve_imported_binding(binding, self.index);
                    }
                    if local_bare_modules
                        .iter()
                        .any(|m| m == ident || m.starts_with(&format!("{ident}.")))
                    {
                        if let Some(f) = self.index.module_to_file.get(ident) {
                            return Some(ResolvedVal::Module(f.clone()));
                        }
                        return Some(ResolvedVal::NamespacePrefix(ident.to_string()));
                    }
                    if local_vars.contains(ident) {
                        return local_typed_vals.get(ident).cloned();
                    }
                }
            }
        }

        let _ = force_module_global;
        // Fall through to module-level namespace (`self.env`)
        if let Some(val) = lookup_entity_in_module(self.file_path, ident, self.index, 0) {
            return Some(val);
        }

        if self
            .env
            .bare_imported_modules
            .iter()
            .any(|m| m == ident || m.starts_with(&format!("{ident}.")))
        {
            if let Some(f) = self.index.module_to_file.get(ident) {
                return Some(ResolvedVal::Module(f.clone()));
            }
            return Some(ResolvedVal::NamespacePrefix(ident.to_string()));
        }

        None
    }

    fn resolve_member_on_val(&self, base: &ResolvedVal, attr: &str) -> Option<ResolvedVal> {
        match base {
            ResolvedVal::NamespacePrefix(prefix) => {
                let joined = format!("{prefix}.{attr}");
                if let Some(f) = self.index.module_to_file.get(&joined) {
                    return Some(ResolvedVal::Module(f.clone()));
                }
                if self
                    .env
                    .bare_imported_modules
                    .iter()
                    .any(|m| m.starts_with(&format!("{joined}.")))
                {
                    return Some(ResolvedVal::NamespacePrefix(joined));
                }
                None
            }
            ResolvedVal::Module(mod_file) => lookup_entity_in_module(mod_file, attr, self.index, 0),
            ResolvedVal::Super => {
                let cid = self.current_enclosing_class_id()?;
                resolve_member_on_class_mro(cid, attr, true, self.index)
            }
            ResolvedVal::Class(cid) | ResolvedVal::Instance { class_id: cid } => {
                resolve_member_on_class_mro(cid, attr, false, self.index)
            }
            ResolvedVal::Variable {
                instance_class: Some(cid),
                ..
            }
            | ResolvedVal::Attribute {
                instance_class: Some(cid),
                ..
            } => resolve_member_on_class_mro(cid, attr, false, self.index),
            _ => None,
        }
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Local Type Inference Helpers
    // ─────────────────────────────────────────────────────────────────────────

    fn infer_resolved_val_from_type_node(&self, type_node: Node) -> Option<ResolvedVal> {
        if let Some((elem_ty, is_dict_val)) = extract_collection_inner_type(type_node, self.source)
            && let Some(cid) = resolve_class_expr_str(
                &elem_ty,
                self.file_path,
                &self.index.envs_by_file,
                &self.index.module_to_file,
            )
        {
            if is_dict_val {
                return Some(ResolvedVal::DictCollection { val_class_id: cid });
            }
            return Some(ResolvedVal::Collection { elem_class_id: cid });
        }

        if let Some(primary) = extract_primary_nominal_type(type_node, self.source)
            && let Some(cid) = resolve_class_expr_str(
                &primary,
                self.file_path,
                &self.index.envs_by_file,
                &self.index.module_to_file,
            )
        {
            return Some(ResolvedVal::Instance { class_id: cid });
        }
        None
    }

    fn resolve_type_string_to_val(
        &self,
        raw_ty: &str,
        context_mod_file: &str,
    ) -> Option<ResolvedVal> {
        if let Some((elem_ty, is_dict_val)) = super::extract_type_str_collection_inner(raw_ty)
            && let Some(cid) = resolve_class_expr_str(
                &elem_ty,
                context_mod_file,
                &self.index.envs_by_file,
                &self.index.module_to_file,
            )
        {
            return if is_dict_val {
                Some(ResolvedVal::DictCollection { val_class_id: cid })
            } else {
                Some(ResolvedVal::Collection { elem_class_id: cid })
            };
        }
        let primary = super::extract_type_str_primary(raw_ty);
        let lookup = if primary.is_empty() {
            raw_ty
        } else {
            primary.as_str()
        };
        if let Some(cid) = resolve_class_expr_str(
            lookup,
            context_mod_file,
            &self.index.envs_by_file,
            &self.index.module_to_file,
        ) {
            return Some(ResolvedVal::Instance { class_id: cid });
        }
        None
    }

    fn prefer_typed_branch_val(
        &self,
        primary: Option<ResolvedVal>,
        secondary: Option<ResolvedVal>,
    ) -> Option<ResolvedVal> {
        if let Some(ref p) = primary
            && self.normalize_assigned_val(p.clone()).is_some()
        {
            return primary;
        }
        if let Some(ref s) = secondary
            && self.normalize_assigned_val(s.clone()).is_some()
        {
            return secondary;
        }
        primary.or(secondary)
    }

    fn normalize_assigned_val(&self, val: ResolvedVal) -> Option<ResolvedVal> {
        match val {
            ResolvedVal::Instance { .. }
            | ResolvedVal::Collection { .. }
            | ResolvedVal::DictCollection { .. } => Some(val),
            ResolvedVal::Variable {
                instance_class: Some(cid),
                ..
            }
            | ResolvedVal::Attribute {
                instance_class: Some(cid),
                ..
            } => Some(ResolvedVal::Instance { class_id: cid }),
            ResolvedVal::Variable {
                elem_class: Some(ecid),
                ..
            }
            | ResolvedVal::Attribute {
                elem_class: Some(ecid),
                ..
            } => Some(ResolvedVal::Collection {
                elem_class_id: ecid,
            }),
            ResolvedVal::Variable {
                dict_val_class: Some(vcid),
                ..
            }
            | ResolvedVal::Attribute {
                dict_val_class: Some(vcid),
                ..
            } => Some(ResolvedVal::DictCollection { val_class_id: vcid }),
            _ => None,
        }
    }

    fn record_local_var_type(&mut self, var_name: &str, val: ResolvedVal) {
        if var_name.is_empty() || var_name == "_" {
            return;
        }
        if let Some(ScopeFrame::FunctionLike {
            local_vars,
            local_typed_vals,
            ..
        }) = self.frames.last_mut()
            && local_vars.contains(var_name)
        {
            local_typed_vals.insert(var_name.to_string(), val);
        }
    }

    fn bind_loop_target_types(&mut self, left: Node, iter_val: Option<&ResolvedVal>) {
        let Some(iv) = iter_val else {
            return;
        };
        let elem_cid = match iv {
            ResolvedVal::Collection { elem_class_id }
            | ResolvedVal::Variable {
                elem_class: Some(elem_class_id),
                ..
            }
            | ResolvedVal::Attribute {
                elem_class: Some(elem_class_id),
                ..
            } => Some(elem_class_id.clone()),
            _ => None,
        };
        let Some(cid) = elem_cid else {
            return;
        };

        if left.kind() == "identifier" {
            let vname = self.source[left.byte_range()].trim();
            self.record_local_var_type(vname, ResolvedVal::Instance { class_id: cid });
        } else if matches!(left.kind(), "pattern_list" | "tuple_pattern") {
            // `for k, v in mapping.items():` -> bind the last variable `v`!
            let mut c = left.walk();
            let idents: Vec<Node> = left
                .named_children(&mut c)
                .filter(|n| n.kind() == "identifier")
                .collect();
            if idents.len() == 2 {
                let vname = self.source[idents[1].byte_range()].trim();
                self.record_local_var_type(vname, ResolvedVal::Instance { class_id: cid });
            }
        }
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Reference Hit Emission & Snippet Formatting
    // ─────────────────────────────────────────────────────────────────────────

    fn emit_hit_for_import(&mut self, key: &EntityKey, item_node: Node, stmt_node: Node) {
        let Some(indices) = self.key_to_target_indices.get(key) else {
            return;
        };
        let line = item_node.start_position().row + 1;
        let col_byte = item_node.start_position().column;
        let column = self.byte_col_to_char_col(line, col_byte);
        let snippet = self.format_import_snippet(item_node, stmt_node);
        let scope = self.current_scope_label();

        for &target_idx in indices {
            self.hits.push(RawHit {
                target_idx,
                line,
                column,
                kind: RefKind::Import,
                scope: scope.clone(),
                snippet: snippet.clone(),
            });
        }
    }

    fn maybe_emit_hit(&mut self, key: &EntityKey, node: Node, kind: RefKind, mode: ExprEvalMode) {
        let Some(indices) = self.key_to_target_indices.get(key) else {
            return;
        };
        let line = node.start_position().row + 1;
        let col_byte = node.start_position().column;
        let column = self.byte_col_to_char_col(line, col_byte);

        for &target_idx in indices {
            let target = &self.selected_targets[target_idx];

            // 1. Exclude primary LHS self-declaration of `variable` / `attribute` (`X = 1` at `@decl_line`)
            if mode.is_write_lhs
                && target.file_path == self.file_path
                && target.primary_decl_line == Some(line)
            {
                continue;
            }

            // 2. Exclude `@prop.setter` / `@prop.deleter` self-decorator on the property's own setter/deleter definition
            if target.file_path == self.file_path
                && let Some(enc_span) = mode.enclosing_def_span
                && target.def_spans.contains(&enc_span)
            {
                continue;
            }

            let snippet = self.format_expr_snippet(node, kind, mode.snippet_anchor);
            self.hits.push(RawHit {
                target_idx,
                line,
                column,
                kind,
                scope: self.current_scope_label(),
                snippet,
            });
        }
    }

    fn byte_col_to_char_col(&self, line: usize, col_byte: usize) -> usize {
        if let Some(&line_str) = self.lines.get(line.saturating_sub(1)) {
            let clamped = col_byte.min(line_str.len());
            if line_str.is_char_boundary(clamped) {
                return line_str[..clamped].chars().count() + 1;
            }
        }
        col_byte + 1
    }

    fn format_import_snippet(&self, item_node: Node, stmt_node: Node) -> String {
        let full = clean_code_slice(stmt_node, self.source);
        if full.chars().count() <= 140 {
            return full;
        }
        let item_txt = clean_code_slice(item_node, self.source);
        if stmt_node.kind() == "import_from_statement"
            && let Some(mod_n) = stmt_node.child_by_field_name("module_name")
        {
            let mod_txt = clean_code_slice(mod_n, self.source);
            return truncate_chars(&format!("from {mod_txt} import ... {item_txt} ..."), 140);
        }
        truncate_chars(&full, 140)
    }

    fn format_expr_snippet(
        &self,
        node: Node,
        kind: RefKind,
        anchor: Option<Node<'static>>,
    ) -> String {
        let line = node.start_position().row + 1;

        // 1. Class inheritance header (`class Sub(Base1, Base2):`)
        if kind == RefKind::Inherit
            && let Some(cls_node) = anchor
            && cls_node.kind() == "class_definition"
        {
            let end_byte = cls_node
                .child_by_field_name("body")
                .map(|b| b.start_byte())
                .unwrap_or(cls_node.end_byte());
            let start_byte = cls_node.start_byte();
            if start_byte < end_byte && end_byte <= self.source.len() {
                let header =
                    clean_byte_range_without_comments(cls_node, self.source, start_byte, end_byte);
                return truncate_chars(&header, 160);
            }
        }

        // 2. Multi-line call / callback / raise / decorator -> collapse from line's first non-ws token through anchor's end
        if matches!(
            kind,
            RefKind::Call | RefKind::Callback | RefKind::Raise | RefKind::Decorator
        ) && let Some(anc) = anchor
        {
            let anc_start_line = anc.start_position().row + 1;
            let anc_end_line = anc.end_position().row + 1;
            if anc_end_line > anc_start_line {
                let start_line_for_slice = anc_start_line.min(line);
                let line_start = self
                    .line_start_bytes
                    .get(start_line_for_slice - 1)
                    .copied()
                    .unwrap_or(anc.start_byte());
                let end_byte = anc.end_byte().min(self.source.len());
                if line_start < end_byte {
                    let collapsed =
                        clean_byte_range_without_comments(anc, self.source, line_start, end_byte);
                    return truncate_chars(&collapsed, 160);
                }
            }
        }

        // 3. Single physical line (with trailing `# comment` stripped cleanly)
        let raw_line = self
            .lines
            .get(line.saturating_sub(1))
            .copied()
            .unwrap_or("");
        let stripped = strip_trailing_python_comment(raw_line);
        truncate_chars(&collapse_whitespace(stripped), 160)
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Standalone Symbol / MRO / AST Utility Functions
// ─────────────────────────────────────────────────────────────────────────────

fn format_scope_chain(chain: &[(ScopeNodeKind, String)]) -> String {
    if chain.is_empty() {
        return "<module>".to_string();
    }
    let dotted = chain
        .iter()
        .map(|(_, n)| n.as_str())
        .collect::<Vec<_>>()
        .join(".");
    if chain
        .last()
        .is_some_and(|(k, _)| *k == ScopeNodeKind::Class)
    {
        format!("class {dotted}")
    } else {
        dotted
    }
}

fn classify_entity_ref_kind(val: &ResolvedVal, mode: ExprEvalMode) -> RefKind {
    if mode.is_inherit_base {
        return RefKind::Inherit;
    }
    if mode.is_decorator_callee {
        return RefKind::Decorator;
    }
    if mode.is_raise_target {
        return RefKind::Raise;
    }
    if mode.is_except_target {
        return RefKind::Except;
    }
    if mode.in_type_annotation {
        return RefKind::Type;
    }
    if mode.is_direct_callee {
        return RefKind::Call;
    }
    if mode.is_write_lhs {
        return RefKind::Write;
    }
    match val {
        ResolvedVal::Method {
            is_property: true, ..
        } => RefKind::Call,
        ResolvedVal::Function { .. } | ResolvedVal::Method { .. } => RefKind::Callback,
        _ => RefKind::Read,
    }
}

fn resolved_val_entity_key(val: &ResolvedVal) -> Option<EntityKey> {
    match val {
        ResolvedVal::Module(f) => Some(EntityKey::Module(f.clone())),
        ResolvedVal::Class(c) => Some(EntityKey::Class(c.clone())),
        ResolvedVal::Function { id, .. } => Some(EntityKey::Function(id.clone())),
        ResolvedVal::Method { id, .. } => Some(EntityKey::Method(id.clone())),
        ResolvedVal::Variable { id, .. } => Some(EntityKey::Variable(id.clone())),
        ResolvedVal::Attribute { id, .. } => Some(EntityKey::Attribute(id.clone())),
        ResolvedVal::NamespacePrefix(_)
        | ResolvedVal::Super
        | ResolvedVal::Instance { .. }
        | ResolvedVal::Collection { .. }
        | ResolvedVal::DictCollection { .. }
        | ResolvedVal::BuiltinCallResult(_) => None,
    }
}

/// Masks quoted string values inside `Literal[...]` / `*.Literal[...]` within a stringified
/// forward-reference type annotation (e.g. `"Literal['Order', Color.RED] | User"` -> keeps
/// `Literal`, `Color.RED`, and `User`, while blanking `'Order'`).
fn mask_literal_string_values_in_type_expr(expr: &str) -> String {
    let mut out = String::with_capacity(expr.len());
    let chars: Vec<char> = expr.chars().collect();
    let mut i = 0usize;
    let mut literal_bracket_depths: Vec<usize> = Vec::new();
    let mut bracket_depth = 0usize;

    while i < chars.len() {
        let ch = chars[i];
        if (ch == '"' || ch == '\'') && !literal_bracket_depths.is_empty() {
            let quote = ch;
            out.push(' ');
            i += 1;
            let mut escaped = false;
            while i < chars.len() {
                let qc = chars[i];
                out.push(' ');
                i += 1;
                if escaped {
                    escaped = false;
                } else if qc == '\\' {
                    escaped = true;
                } else if qc == quote {
                    break;
                }
            }
            continue;
        }

        if ch.is_alphabetic() || ch == '_' {
            let start = i;
            while i < chars.len()
                && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == '.')
            {
                out.push(chars[i]);
                i += 1;
            }
            let ident: String = chars[start..i].iter().collect();
            let is_lit = ident == "Literal" || ident.ends_with(".Literal");
            let mut look = i;
            while look < chars.len() && chars[look].is_whitespace() {
                look += 1;
            }
            if is_lit && look < chars.len() && chars[look] == '[' {
                while i < look {
                    out.push(chars[i]);
                    i += 1;
                }
                bracket_depth += 1;
                literal_bracket_depths.push(bracket_depth);
                out.push('[');
                i += 1;
            }
            continue;
        }

        if ch == '[' {
            bracket_depth += 1;
            out.push(ch);
            i += 1;
            continue;
        }
        if ch == ']' {
            if literal_bracket_depths.last() == Some(&bracket_depth) {
                literal_bracket_depths.pop();
            }
            bracket_depth = bracket_depth.saturating_sub(1);
            out.push(ch);
            i += 1;
            continue;
        }

        out.push(ch);
        i += 1;
    }

    out
}

fn resolve_builtin_container_method(obj_val: &ResolvedVal, attr_name: &str) -> Option<ResolvedVal> {
    let dict_val_cid = match obj_val {
        ResolvedVal::DictCollection { val_class_id }
        | ResolvedVal::Variable {
            dict_val_class: Some(val_class_id),
            ..
        }
        | ResolvedVal::Attribute {
            dict_val_class: Some(val_class_id),
            ..
        } => Some(val_class_id),
        _ => None,
    };
    if let Some(vcid) = dict_val_cid {
        return match attr_name {
            "values" | "items" => Some(ResolvedVal::Collection {
                elem_class_id: vcid.clone(),
            }),
            "get" | "pop" => Some(ResolvedVal::Instance {
                class_id: vcid.clone(),
            }),
            _ => None,
        };
    }

    if attr_name == "pop" {
        let elem_cid = match obj_val {
            ResolvedVal::Collection { elem_class_id }
            | ResolvedVal::Variable {
                elem_class: Some(elem_class_id),
                ..
            }
            | ResolvedVal::Attribute {
                elem_class: Some(elem_class_id),
                ..
            } => Some(elem_class_id),
            _ => None,
        };
        if let Some(ecid) = elem_cid {
            return Some(ResolvedVal::Instance {
                class_id: ecid.clone(),
            });
        }
    }

    None
}

fn lookup_entity_in_module(
    mod_file: &str,
    symbol: &str,
    index: &RefProjectIndex,
    depth: usize,
) -> Option<ResolvedVal> {
    if depth > 6 {
        return None;
    }
    let env = index.envs_by_file.get(mod_file)?;

    if let Some(fn_id) = env.top_functions.get(symbol) {
        let return_type = env
            .fn_return_types
            .get(fn_id)
            .map(|rty| (mod_file.to_string(), rty.clone()));
        return Some(ResolvedVal::Function {
            id: fn_id.clone(),
            return_type,
        });
    }

    if let Some(cls_id) = env.classes.get(symbol) {
        return Some(ResolvedVal::Class(cls_id.clone()));
    }

    if let Some(var_id) = env.variables.get(symbol) {
        let instance_class = env.var_types.get(symbol).and_then(|ty| {
            resolve_class_expr_str(ty, mod_file, &index.envs_by_file, &index.module_to_file)
        });
        let elem_class = env.var_elem_types.get(symbol).and_then(|ety| {
            resolve_class_expr_str(ety, mod_file, &index.envs_by_file, &index.module_to_file)
        });
        let dict_val_class = env.var_dict_val_types.get(symbol).and_then(|dvty| {
            resolve_class_expr_str(dvty, mod_file, &index.envs_by_file, &index.module_to_file)
        });
        return Some(ResolvedVal::Variable {
            id: var_id.clone(),
            instance_class,
            elem_class,
            dict_val_class,
        });
    }

    if let Some(binding) = env.imported_names.get(symbol) {
        return resolve_imported_binding_depth(binding, index, depth + 1);
    }

    for star_mod in &env.star_imports {
        if let Some(f) = index.module_to_file.get(star_mod)
            && let Some(found) = lookup_entity_in_module(f, symbol, index, depth + 1)
        {
            return Some(found);
        }
    }

    // Check if `<env.module_name>.<symbol>` is a known submodule (when `env` is a package `__init__.py`)
    let sub_mod = if env.module_name.is_empty() {
        symbol.to_string()
    } else {
        format!("{}.{symbol}", env.module_name)
    };
    if let Some(f) = index.module_to_file.get(&sub_mod) {
        return Some(ResolvedVal::Module(f.clone()));
    }

    None
}

fn resolve_imported_binding(
    binding: &ImportedBinding,
    index: &RefProjectIndex,
) -> Option<ResolvedVal> {
    resolve_imported_binding_depth(binding, index, 0)
}

fn resolve_imported_binding_depth(
    binding: &ImportedBinding,
    index: &RefProjectIndex,
    depth: usize,
) -> Option<ResolvedVal> {
    match binding {
        ImportedBinding::Module(mname) => index
            .module_to_file
            .get(mname)
            .map(|f| ResolvedVal::Module(f.clone())),
        ImportedBinding::Symbol { module, symbol } => {
            let f = index.module_to_file.get(module)?;
            lookup_entity_in_module(f, symbol, index, depth)
        }
    }
}

fn lookup_own_class_member(
    cm: &RefClassMeta,
    member: &str,
    index: &RefProjectIndex,
) -> Option<ResolvedVal> {
    if let Some(mid) = cm.methods.get(member) {
        let is_property = cm.property_methods.contains(member);
        let return_type = cm
            .method_return_types
            .get(member)
            .map(|rty| (cm.mod_key.clone(), rty.clone()));
        return Some(ResolvedVal::Method {
            id: mid.clone(),
            is_property,
            return_type,
        });
    }
    if let Some(aid) = cm.attributes.get(member) {
        let instance_class = cm.attr_types.get(member).and_then(|ty| {
            resolve_class_expr_str(ty, &cm.mod_key, &index.envs_by_file, &index.module_to_file)
        });
        let elem_class = cm.attr_elem_types.get(member).and_then(|ety| {
            resolve_class_expr_str(ety, &cm.mod_key, &index.envs_by_file, &index.module_to_file)
        });
        let dict_val_class = cm.attr_dict_val_types.get(member).and_then(|dvty| {
            resolve_class_expr_str(
                dvty,
                &cm.mod_key,
                &index.envs_by_file,
                &index.module_to_file,
            )
        });
        return Some(ResolvedVal::Attribute {
            id: aid.clone(),
            instance_class,
            elem_class,
            dict_val_class,
        });
    }
    if let Some(ncid) = cm.nested_classes.get(member) {
        return Some(ResolvedVal::Class(ncid.clone()));
    }
    None
}

fn ancestor_defines_member(
    start_class_id: &str,
    member: &str,
    classes_by_id: &HashMap<String, RefClassMeta>,
) -> bool {
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    visited.insert(start_class_id.to_string());
    if let Some(cm) = classes_by_id.get(start_class_id) {
        for b in &cm.resolved_bases {
            if visited.insert(b.clone()) {
                queue.push_back(b.clone());
            }
        }
    }
    while let Some(cid) = queue.pop_front() {
        let Some(cm) = classes_by_id.get(&cid) else {
            continue;
        };
        if cm.attributes.contains_key(member) || cm.methods.contains_key(member) {
            return true;
        }
        for b in &cm.resolved_bases {
            if visited.insert(b.clone()) {
                queue.push_back(b.clone());
            }
        }
    }
    false
}

fn resolve_member_on_class_mro(
    start_class_id: &str,
    member: &str,
    skip_start_class: bool,
    index: &RefProjectIndex,
) -> Option<ResolvedVal> {
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();

    if skip_start_class {
        visited.insert(start_class_id.to_string());
        if let Some(cm) = index.classes_by_id.get(start_class_id) {
            for b in &cm.resolved_bases {
                if visited.insert(b.clone()) {
                    queue.push_back(b.clone());
                }
            }
        }
    } else {
        visited.insert(start_class_id.to_string());
        queue.push_back(start_class_id.to_string());
    }

    while let Some(cid) = queue.pop_front() {
        let Some(cm) = index.classes_by_id.get(&cid) else {
            continue;
        };
        if let Some(found) = lookup_own_class_member(cm, member, index) {
            return Some(found);
        }
        for b in &cm.resolved_bases {
            if visited.insert(b.clone()) {
                queue.push_back(b.clone());
            }
        }
    }
    None
}

fn resolve_method_on_class_mro(
    start_class_id: &str,
    method_name: &str,
    skip_start_class: bool,
    require_property: bool,
    classes_by_id: &HashMap<String, RefClassMeta>,
) -> Option<String> {
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();

    if skip_start_class {
        visited.insert(start_class_id.to_string());
        if let Some(cm) = classes_by_id.get(start_class_id) {
            for b in &cm.resolved_bases {
                if visited.insert(b.clone()) {
                    queue.push_back(b.clone());
                }
            }
        }
    } else {
        visited.insert(start_class_id.to_string());
        queue.push_back(start_class_id.to_string());
    }

    while let Some(cid) = queue.pop_front() {
        let Some(cm) = classes_by_id.get(&cid) else {
            continue;
        };
        if let Some(mid) = cm.methods.get(method_name) {
            if !require_property || cm.property_methods.contains(method_name) {
                return Some(mid.clone());
            }
            return None;
        }
        for b in &cm.resolved_bases {
            if visited.insert(b.clone()) {
                queue.push_back(b.clone());
            }
        }
    }
    None
}

fn resolve_class_instantiation_methods(
    class_id: &str,
    classes_by_id: &HashMap<String, RefClassMeta>,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(init_id) =
        resolve_method_on_class_mro(class_id, "__init__", false, false, classes_by_id)
    {
        out.push(init_id);
    } else if let Some(new_id) =
        resolve_method_on_class_mro(class_id, "__new__", false, false, classes_by_id)
    {
        out.push(new_id);
    }
    if out.is_empty()
        && let Some(post_id) =
            resolve_method_on_class_mro(class_id, "__post_init__", false, false, classes_by_id)
    {
        out.push(post_id);
    }
    out
}

fn resolve_class_expr_str(
    raw_type_expr: &str,
    context_mod_file: &str,
    envs_by_file: &HashMap<String, RefModuleEnv>,
    module_to_file: &HashMap<String, String>,
) -> Option<String> {
    let clean = raw_type_expr
        .split('[')
        .next()
        .unwrap_or(raw_type_expr)
        .trim()
        .trim_matches(['"', '\'']);
    if clean.is_empty() {
        return None;
    }
    let env = envs_by_file.get(context_mod_file)?;
    if let Some(cid) = env.classes.get(clean) {
        return Some(cid.clone());
    }

    let segs: Vec<&str> = clean.split('.').collect();
    if segs.len() == 1 {
        return lookup_class_in_mod_env(context_mod_file, segs[0], envs_by_file, module_to_file, 0);
    }

    if let Some(target_mod_file) =
        lookup_module_alias_in_env(context_mod_file, segs[0], envs_by_file, module_to_file, 0)
    {
        let rest = segs[1..].join(".");
        if let Some(t_env) = envs_by_file.get(&target_mod_file)
            && let Some(cid) = t_env.classes.get(&rest)
        {
            return Some(cid.clone());
        }
        return resolve_class_expr_str(&rest, &target_mod_file, envs_by_file, module_to_file);
    }

    for k in (1..segs.len()).rev() {
        let prefix = segs[..k].join(".");
        if env
            .bare_imported_modules
            .iter()
            .any(|m| m == &prefix || m.starts_with(&format!("{prefix}.")))
            && let Some(target_file) = module_to_file.get(&prefix)
        {
            let rest = segs[k..].join(".");
            if let Some(t_env) = envs_by_file.get(target_file)
                && let Some(cid) = t_env.classes.get(&rest)
            {
                return Some(cid.clone());
            }
        }
    }

    None
}

fn lookup_class_in_mod_env(
    mod_file: &str,
    sym: &str,
    envs_by_file: &HashMap<String, RefModuleEnv>,
    module_to_file: &HashMap<String, String>,
    depth: usize,
) -> Option<String> {
    if depth > 6 {
        return None;
    }
    let env = envs_by_file.get(mod_file)?;
    if let Some(cid) = env.classes.get(sym) {
        return Some(cid.clone());
    }
    if let Some(ImportedBinding::Symbol {
        module,
        symbol: inner_sym,
    }) = env.imported_names.get(sym)
        && let Some(f) = module_to_file.get(module)
    {
        return lookup_class_in_mod_env(f, inner_sym, envs_by_file, module_to_file, depth + 1);
    }
    for star_mod in &env.star_imports {
        if let Some(f) = module_to_file.get(star_mod)
            && let Some(cid) =
                lookup_class_in_mod_env(f, sym, envs_by_file, module_to_file, depth + 1)
        {
            return Some(cid);
        }
    }
    None
}

fn lookup_module_alias_in_env(
    mod_file: &str,
    sym: &str,
    envs_by_file: &HashMap<String, RefModuleEnv>,
    module_to_file: &HashMap<String, String>,
    depth: usize,
) -> Option<String> {
    if depth > 6 {
        return None;
    }
    let env = envs_by_file.get(mod_file)?;
    match env.imported_names.get(sym) {
        Some(ImportedBinding::Module(mname)) => return module_to_file.get(mname).cloned(),
        Some(ImportedBinding::Symbol {
            module,
            symbol: inner_sym,
        }) => {
            if let Some(f) = module_to_file.get(module) {
                return lookup_module_alias_in_env(
                    f,
                    inner_sym,
                    envs_by_file,
                    module_to_file,
                    depth + 1,
                );
            }
        }
        None => {}
    }
    let sub_mod = if env.module_name.is_empty() {
        sym.to_string()
    } else {
        format!("{}.{sym}", env.module_name)
    };
    module_to_file.get(&sub_mod).cloned()
}

fn unwrap_type_param_wrapper(mut node: Node) -> Node {
    while node.kind() == "type" {
        let mut c = node.walk();
        if let Some(inner) = node
            .named_children(&mut c)
            .find(|ch| ch.kind() != "comment")
        {
            node = inner;
        } else {
            break;
        }
    }
    node
}

fn find_generic_lhs_type_parameter(lhs_node: Node) -> Option<Node> {
    let inner = unwrap_type_param_wrapper(lhs_node);
    if inner.kind() == "generic_type" {
        let mut c = inner.walk();
        return inner
            .named_children(&mut c)
            .find(|ch| ch.kind() == "type_parameter");
    }
    None
}

fn extract_single_type_param_and_visit_bounds(
    raw_param: Node,
    state: &mut FileWalkState,
    tp_names: &mut HashSet<String>,
) {
    let inner = unwrap_type_param_wrapper(raw_param);
    match inner.kind() {
        "identifier" => {
            let name = state.source[inner.byte_range()].trim();
            if !name.is_empty() {
                tp_names.insert(name.to_string());
            }
        }
        "splat_type" | "list_splat_pattern" | "dictionary_splat_pattern" => {
            let mut c = inner.walk();
            for sub in inner.named_children(&mut c) {
                if sub.kind() == "identifier" {
                    let name = state.source[sub.byte_range()].trim();
                    if !name.is_empty() {
                        tp_names.insert(name.to_string());
                    }
                } else {
                    collect_pattern_identifiers(sub, state.source, tp_names);
                }
            }
        }
        "constrained_type"
        | "assignment"
        | "default_type"
        | "typed_default_parameter"
        | "default_parameter" => {
            let mut c = inner.walk();
            let mut non_comment = inner
                .named_children(&mut c)
                .filter(|ch| ch.kind() != "comment");
            if let Some(lhs_part) = non_comment.next() {
                extract_single_type_param_and_visit_bounds(lhs_part, state, tp_names);
            }
            for rhs_part in non_comment {
                let _ = state.eval_expr(
                    rhs_part,
                    ExprEvalMode {
                        in_type_annotation: true,
                        ..Default::default()
                    },
                );
            }
        }
        _ => {
            let mut c = inner.walk();
            let mut first = true;
            for sub in inner.named_children(&mut c) {
                if sub.kind() == "comment" {
                    continue;
                }
                if first && sub.kind() == "identifier" {
                    let name = state.source[sub.byte_range()].trim();
                    if !name.is_empty() {
                        tp_names.insert(name.to_string());
                    }
                    first = false;
                } else {
                    let _ = state.eval_expr(
                        sub,
                        ExprEvalMode {
                            in_type_annotation: true,
                            ..Default::default()
                        },
                    );
                }
            }
        }
    }
}

fn collect_type_param_names_and_visit_bounds(
    tp_node: Node,
    state: &mut FileWalkState,
    tp_names: &mut HashSet<String>,
) {
    let mut c = tp_node.walk();
    for param in tp_node.named_children(&mut c) {
        if param.kind() == "comment" {
            continue;
        }
        extract_single_type_param_and_visit_bounds(param, state, tp_names);
    }
}

fn prescan_function_body_bindings(
    body: Node,
    source: &str,
    global_vars: &mut HashSet<String>,
    nonlocal_vars: &mut HashSet<String>,
    assigned_locals: &mut HashSet<String>,
    imported_local_names: &mut HashSet<String>,
) {
    let mut stack = vec![body];
    while let Some(node) = stack.pop() {
        match node.kind() {
            // Do not descend into nested `def`, `class`, `lambda`, or comprehensions (each has its own scope!)
            "function_definition" | "class_definition" => {
                if let Some(n) = node.child_by_field_name("name") {
                    let name = source[n.byte_range()].trim();
                    if !name.is_empty() {
                        assigned_locals.insert(name.to_string());
                    }
                }
                // Still inspect decorators/defaults on nested defs? They don't bind locals in outer body, only `def.name` binds!
                continue;
            }
            "decorated_definition" => {
                if let Some(def) = node.child_by_field_name("definition")
                    && let Some(n) = def.child_by_field_name("name")
                {
                    let name = source[n.byte_range()].trim();
                    if !name.is_empty() {
                        assigned_locals.insert(name.to_string());
                    }
                }
                continue;
            }
            "lambda"
            | "list_comprehension"
            | "set_comprehension"
            | "dictionary_comprehension"
            | "generator_expression" => {
                // Note: walrus `:=` inside comprehension leaks into enclosing function in Python 3.8+, collect walrus if any!
                collect_walrus_targets_only(node, source, assigned_locals);
                continue;
            }
            "global_statement" => {
                let mut c = node.walk();
                for child in node.named_children(&mut c) {
                    if child.kind() == "identifier" {
                        global_vars.insert(source[child.byte_range()].trim().to_string());
                    }
                }
                continue;
            }
            "nonlocal_statement" => {
                let mut c = node.walk();
                for child in node.named_children(&mut c) {
                    if child.kind() == "identifier" {
                        nonlocal_vars.insert(source[child.byte_range()].trim().to_string());
                    }
                }
                continue;
            }
            "import_statement" => {
                let mut c = node.walk();
                for child in node.named_children(&mut c) {
                    match child.kind() {
                        "dotted_name" => {
                            let top = source[child.byte_range()]
                                .trim()
                                .split('.')
                                .next()
                                .unwrap_or("");
                            if !top.is_empty() {
                                imported_local_names.insert(top.to_string());
                            }
                        }
                        "aliased_import" => {
                            if let Some(a) = child.child_by_field_name("alias") {
                                imported_local_names
                                    .insert(source[a.byte_range()].trim().to_string());
                            }
                        }
                        _ => {}
                    }
                }
                continue;
            }
            "import_from_statement" => {
                let mod_f = node.child_by_field_name("module_name");
                let mut c = node.walk();
                for child in node.named_children(&mut c) {
                    if Some(child) == mod_f {
                        continue;
                    }
                    match child.kind() {
                        "dotted_name" | "identifier" => {
                            imported_local_names
                                .insert(source[child.byte_range()].trim().to_string());
                        }
                        "aliased_import" => {
                            if let Some(a) = child.child_by_field_name("alias") {
                                imported_local_names
                                    .insert(source[a.byte_range()].trim().to_string());
                            }
                        }
                        _ => {}
                    }
                }
                continue;
            }
            "assignment" | "augmented_assignment" => {
                if let Some(left) = node.child_by_field_name("left") {
                    collect_pattern_identifiers(left, source, assigned_locals);
                }
            }
            "named_expression" => {
                if let Some(n) = node.child_by_field_name("name") {
                    collect_pattern_identifiers(n, source, assigned_locals);
                }
            }
            "for_statement" => {
                if let Some(left) = node.child_by_field_name("left") {
                    collect_pattern_identifiers(left, source, assigned_locals);
                }
            }
            "as_pattern" => {
                if let Some(alias) = node.child_by_field_name("alias") {
                    collect_pattern_identifiers(alias, source, assigned_locals);
                }
            }
            _ => {}
        }

        let mut c = node.walk();
        for child in node.named_children(&mut c) {
            stack.push(child);
        }
    }
}

fn collect_walrus_targets_only(root: Node, source: &str, out: &mut HashSet<String>) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if matches!(
            node.kind(),
            "function_definition" | "class_definition" | "decorated_definition" | "lambda"
        ) {
            continue;
        }
        if node.kind() == "named_expression"
            && let Some(n) = node.child_by_field_name("name")
        {
            collect_pattern_identifiers(n, source, out);
        }
        let mut c = node.walk();
        for child in node.named_children(&mut c) {
            stack.push(child);
        }
    }
}

/// Collects ONLY bound variable names from an assignment/loop/parameter pattern
/// (ignoring `obj.attr` and `arr[idx]`, which mutate attributes/elements without binding a local variable name!).
fn collect_pattern_identifiers(pat: Node, source: &str, out: &mut HashSet<String>) {
    match pat.kind() {
        "identifier" => {
            let name = source[pat.byte_range()].trim();
            if !name.is_empty() && name != "_" {
                out.insert(name.to_string());
            }
        }
        "pattern_list"
        | "tuple_pattern"
        | "list_pattern"
        | "tuple"
        | "list"
        | "parenthesized_expression"
        | "list_splat_pattern"
        | "dictionary_splat_pattern" => {
            let mut c = pat.walk();
            for child in pat.named_children(&mut c) {
                collect_pattern_identifiers(child, source, out);
            }
        }
        _ => {}
    }
}

fn extract_collection_inner_type(type_node: Node, source: &str) -> Option<(String, bool)> {
    let mut node = type_node;
    if node.kind() == "type" {
        let mut c = node.walk();
        node = node
            .named_children(&mut c)
            .find(|n| n.kind() != "comment")?;
    }
    let raw = clean_code_slice(node, source);
    super::extract_type_str_collection_inner(&raw)
}

fn infer_var_primary_type(v: &VariableInfo) -> Option<String> {
    if let Some(ty) = &v.type_annotation
        && ty != "TypeAlias"
    {
        let head = extract_type_str_primary(ty);
        if !head.is_empty() {
            return Some(head);
        }
    }
    if let Some(val) = &v.value {
        let trimmed = val.trim().trim_start_matches("await ").trim();
        if let Some(open_p) = trimmed.find('(') {
            let callee = trimmed[..open_p].trim();
            if !callee.is_empty()
                && callee
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == '.')
            {
                let last = callee.rsplit('.').next().unwrap_or(callee);
                if last.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                    return Some(callee.to_string());
                }
            }
        }
    }
    None
}

fn infer_var_collection_elem_type(v: &VariableInfo) -> Option<String> {
    let ty = v.type_annotation.as_deref()?;
    super::extract_type_str_collection_elem(ty)
}

fn infer_var_dict_val_type(v: &VariableInfo) -> Option<String> {
    let ty = v.type_annotation.as_deref()?;
    super::extract_type_str_collection_inner(ty)
        .and_then(|(val_ty, is_dict)| is_dict.then_some(val_ty))
}

fn extract_type_str_primary(raw: &str) -> String {
    super::extract_type_str_primary(raw)
}

fn is_overload_decorator(decorators: &[String]) -> bool {
    decorators.iter().any(|d| {
        let head = d.split('(').next().unwrap_or(d).trim();
        head == "@overload" || head.ends_with(".overload")
    })
}

fn is_property_decorator(decorators: &[String]) -> bool {
    decorators.iter().any(|d| {
        let head = d.split('(').next().unwrap_or(d).trim();
        head == "@property"
            || head == "@cached_property"
            || head.ends_with(".property")
            || head.ends_with(".cached_property")
            || head.ends_with(".setter")
    })
}

fn is_setter_or_deleter_decorator(decorators: &[String]) -> bool {
    decorators.iter().any(|d| {
        let head = d.split('(').next().unwrap_or(d).trim();
        head.ends_with(".setter") || head.ends_with(".deleter")
    })
}

fn estimate_module_end_line(m: &ModuleInfo) -> usize {
    let mut max_l = 1usize;
    for imp in m
        .imports
        .stdlib
        .iter()
        .chain(m.imports.third_party.iter())
        .chain(m.imports.internal.iter())
    {
        max_l = max_l.max(imp.line);
    }
    for v in &m.variables {
        max_l = max_l.max(v.line);
    }
    for f in &m.functions {
        max_l = max_l.max(f.lines[1]);
    }
    for c in &m.classes {
        max_l = max_l.max(c.lines[1]);
    }
    max_l
}

fn resolve_relative_module(
    current_package_parts: &[String],
    level: usize,
    sub_module: Option<&str>,
) -> String {
    let pop_count = level.saturating_sub(1);
    if pop_count > current_package_parts.len() {
        return sub_module.unwrap_or("").to_string();
    }
    let keep = current_package_parts.len() - pop_count;
    let mut parts: Vec<&str> = current_package_parts[..keep]
        .iter()
        .map(String::as_str)
        .collect();
    if let Some(sub) = sub_module
        && !sub.is_empty()
    {
        parts.push(sub);
    }
    parts.join(".")
}

fn collect_quick_raw_imports(root: Node, source: &str, out: &mut Vec<crate::model::RawImport>) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "import_statement" => {
                let line = node.start_position().row + 1;
                let mut c = node.walk();
                for child in node.named_children(&mut c) {
                    if child.kind() == "dotted_name" {
                        out.push(crate::model::RawImport {
                            level: 0,
                            module: Some(source[child.byte_range()].trim().to_string()),
                            symbol: None,
                            alias: None,
                            line,
                            type_checking_only: false,
                        });
                    } else if child.kind() == "aliased_import" {
                        out.push(crate::model::RawImport {
                            level: 0,
                            module: child
                                .child_by_field_name("name")
                                .map(|n| source[n.byte_range()].trim().to_string()),
                            symbol: None,
                            alias: child
                                .child_by_field_name("alias")
                                .map(|n| source[n.byte_range()].trim().to_string()),
                            line,
                            type_checking_only: false,
                        });
                    }
                }
                continue;
            }
            "import_from_statement" => {
                let line = node.start_position().row + 1;
                let mf = node.child_by_field_name("module_name");
                let (level, module) = match mf {
                    Some(m) if m.kind() == "relative_import" => {
                        let raw = source[m.byte_range()].trim();
                        let dots = raw.chars().take_while(|&c| c == '.').count();
                        let rest = raw[dots..].trim();
                        (
                            dots,
                            if rest.is_empty() {
                                None
                            } else {
                                Some(rest.to_string())
                            },
                        )
                    }
                    Some(m) => (0, Some(source[m.byte_range()].trim().to_string())),
                    None => (0, None),
                };
                let mut c = node.walk();
                for child in node.named_children(&mut c) {
                    if Some(child) == mf {
                        continue;
                    }
                    match child.kind() {
                        "wildcard_import" => out.push(crate::model::RawImport {
                            level,
                            module: module.clone(),
                            symbol: Some("*".to_string()),
                            alias: None,
                            line,
                            type_checking_only: false,
                        }),
                        "dotted_name" | "identifier" => out.push(crate::model::RawImport {
                            level,
                            module: module.clone(),
                            symbol: Some(source[child.byte_range()].trim().to_string()),
                            alias: None,
                            line,
                            type_checking_only: false,
                        }),
                        "aliased_import" => out.push(crate::model::RawImport {
                            level,
                            module: module.clone(),
                            symbol: child
                                .child_by_field_name("name")
                                .map(|n| source[n.byte_range()].trim().to_string()),
                            alias: child
                                .child_by_field_name("alias")
                                .map(|n| source[n.byte_range()].trim().to_string()),
                            line,
                            type_checking_only: false,
                        }),
                        _ => {}
                    }
                }
                continue;
            }
            _ => {}
        }
        let mut c = node.walk();
        for child in node.named_children(&mut c) {
            stack.push(child);
        }
    }
}

fn split_lines_with_offsets(source: &str) -> (Vec<&str>, Vec<usize>) {
    let mut lines = Vec::new();
    let mut starts = Vec::new();
    let bytes = source.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let end = if i > start && bytes[i - 1] == b'\r' {
                i - 1
            } else {
                i
            };
            starts.push(start);
            lines.push(&source[start..end]);
            start = i + 1;
        }
        i += 1;
    }
    if start <= bytes.len() {
        let end = if bytes.len() > start && bytes[bytes.len() - 1] == b'\r' {
            bytes.len() - 1
        } else {
            bytes.len()
        };
        starts.push(start);
        lines.push(&source[start..end]);
    }
    (lines, starts)
}

fn clean_byte_range_without_comments(
    anchor: Node,
    source: &str,
    start_byte: usize,
    end_byte: usize,
) -> String {
    let mut comment_ranges = Vec::new();
    collect_comment_byte_ranges(anchor, &mut comment_ranges);
    comment_ranges.sort_by_key(|r| r.0);

    let mut buf = String::with_capacity(end_byte.saturating_sub(start_byte));
    let mut pos = start_byte;
    for (cs, ce) in comment_ranges {
        if ce <= pos {
            continue;
        }
        if cs >= end_byte {
            break;
        }
        if cs > pos {
            buf.push_str(&source[pos..cs]);
        }
        pos = pos.max(ce.min(end_byte));
    }
    if pos < end_byte {
        buf.push_str(&source[pos..end_byte]);
    }
    collapse_whitespace(&buf)
}

/// Strips a trailing `# ...` comment on a single Python physical line while preserving `#` inside quotes.
fn strip_trailing_python_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\'' || b == b'"' {
            let quote = b;
            let triple = i + 2 < bytes.len() && bytes[i + 1] == quote && bytes[i + 2] == quote;
            if triple {
                i += 3;
                let mut closed = false;
                while i + 2 < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == quote && bytes[i + 1] == quote && bytes[i + 2] == quote {
                        i += 3;
                        closed = true;
                        break;
                    }
                    i += 1;
                }
                if !closed {
                    break;
                }
            } else {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == quote {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            continue;
        }
        if b == b'#' {
            return line[..i].trim_end();
        }
        i += 1;
    }
    line.trim()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let prefix: String = s.chars().take(max_chars.saturating_sub(3)).collect();
    format!("{prefix}...")
}

fn split_type_expr_tokens(s: &str) -> Vec<&str> {
    s.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.'))
        .map(|t| t.trim_matches('.'))
        .filter(|t| !t.is_empty() && !t.starts_with(|c: char| c.is_ascii_digit()))
        .collect()
}

/// Safe lifetime erasure helper used strictly within the synchronous walk of a single `tree_sitter::Tree`
/// (all `Node` handles are dropped before `tree` at the end of `scan_single_file_for_refs`).
fn unsafe_static_node(node: Node<'_>) -> Node<'static> {
    // SAFETY: `Node` is a `Copy` value struct holding pointers into the `Tree` owned by
    // `scan_single_file_for_refs`; `snippet_anchor` never escapes `FileWalkState::eval_expr`.
    unsafe { std::mem::transmute::<Node<'_>, Node<'static>>(node) }
}
