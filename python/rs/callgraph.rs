use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use crate::model::{
    ClassInfo, ImportEntry, ModuleInfo, ParsedFileData, ProjectScanResult, RawCallSite,
    TargetedTreeReport, TreeNodeInfo, TreeReport, TreeSummary, VariableInfo,
};
use crate::see::TargetGraphSelector;

#[derive(Debug, Clone)]
struct ClassMeta {
    mod_key: String,
    raw_bases: Vec<String>,
    resolved_bases: Vec<String>,
    /// `method_name -> method_node_id`
    methods: HashMap<String, String>,
    /// Methods invoked via attribute read (`@property`, `@cached_property`, `@*.setter`)
    property_methods: HashSet<String>,
    /// `attr_name -> raw_type_or_ctor_expr`
    attr_types: HashMap<String, String>,
}

#[derive(Debug, Clone)]
enum ImportedBinding {
    /// `import pkg.mod as m` or `from pkg import submod as m` (where `pkg.submod` is a module)
    Module(String),
    /// `from pkg.mod import Symbol as alias`
    Symbol { module: String, symbol: String },
}

#[derive(Debug, Clone, Default)]
struct ModuleEnv {
    file_path: String,
    module_name: String,
    mod_id_prefix: String,
    script_node_id: String,
    /// `fn_name -> node_id`
    top_functions: HashMap<String, String>,
    /// `ClassPath (e.g. "OrderService" or "Outer.Inner") -> class_id`
    classes: HashMap<String, String>,
    /// `var_name -> raw_type_expr`
    var_types: HashMap<String, String>,
    /// `bound_local_name -> ImportedBinding`
    imported_names: HashMap<String, ImportedBinding>,
    /// Bare `import a.b.c` module names (without `as`)
    bare_imported_modules: Vec<String>,
    /// `from pkg.mod import *` target module names
    star_imports: Vec<String>,
}

#[derive(Debug)]
pub struct ProjectCallGraph {
    pub project_root: String,
    pub cache_hits: usize,
    pub cache_misses: usize,
    pub scan_duration_ms: u64,
    /// All callable nodes (`script`s, `function`s, `method`s) indexed by canonical `NodeId`.
    pub nodes: BTreeMap<String, TreeNodeInfo>,
    /// Ordered, deduplicated outgoing internal calls per `NodeId` (excluding self-loops `u -> u`).
    pub out_edges: HashMap<String, Vec<String>>,
    /// Reverse callers per `NodeId` (excluding self-loops).
    pub rev_edges: HashMap<String, Vec<String>>,
    /// Nodes that invoke themselves directly (`u -> u`).
    pub self_recursive: HashSet<String>,
    /// Lookup from `(file_path, start_line)` -> `NodeId` for functions/methods.
    callable_by_loc: HashMap<(String, usize), String>,
    /// Lookup from `(file_path, class_prefix)` -> `Vec<NodeId>` for all methods inside a class.
    methods_by_class: HashMap<(String, String), Vec<String>>,
    /// Lookup from `file_path` -> all `NodeId`s (script + functions + methods) defined in that file.
    nodes_by_file: HashMap<String, Vec<String>>,
}

impl ProjectCallGraph {
    pub fn build(
        scan: &ProjectScanResult,
        parsed_files: &BTreeMap<String, Arc<ParsedFileData>>,
    ) -> Self {
        let mut mod_name_counts = HashMap::<String, usize>::new();
        for pkg in scan.packages.values() {
            for m in pkg.modules.values() {
                *mod_name_counts.entry(m.module_name.clone()).or_insert(0) += 1;
            }
        }

        let mut nodes = BTreeMap::<String, TreeNodeInfo>::new();
        let mut classes_by_id = HashMap::<String, ClassMeta>::new();
        let mut envs_by_file = HashMap::<String, ModuleEnv>::new();
        // Maps `module_name` (and `module_name.__init__`) -> `file_path` (when unambiguous or primary)
        let mut module_to_file = HashMap::<String, String>::new();

        let mut callable_by_loc = HashMap::<(String, usize), String>::new();
        let mut methods_by_class = HashMap::<(String, String), Vec<String>>::new();
        let mut nodes_by_file = HashMap::<String, Vec<String>>::new();

        // Pass 1: Register all modules, scripts, functions, classes, and methods.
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

                let script_id = m.file_path.clone();
                let max_line = estimate_module_end_line(m);
                nodes.insert(
                    script_id.clone(),
                    TreeNodeInfo {
                        kind: "script".to_string(),
                        display_name: m.file_path.clone(),
                        file_path: m.file_path.clone(),
                        lines: [1, max_line],
                        summary: m.docstring.clone(),
                        is_entry: m.has_main_entry,
                        is_target: false,
                    },
                );
                nodes_by_file
                    .entry(m.file_path.clone())
                    .or_default()
                    .push(script_id.clone());

                let mut env = ModuleEnv {
                    file_path: m.file_path.clone(),
                    module_name: m.module_name.clone(),
                    mod_id_prefix: mod_id_prefix.clone(),
                    script_node_id: script_id,
                    ..Default::default()
                };

                // Module-level variable types
                for v in &m.variables {
                    if let Some(t) = infer_var_info_type(v) {
                        env.var_types.insert(v.name.clone(), t);
                    }
                }
                if let Some(pf) = parsed_files.get(&m.file_path) {
                    for (vname, vty) in &pf.script_var_types {
                        env.var_types
                            .entry(vname.clone())
                            .or_insert_with(|| vty.clone());
                    }
                }

                // Top-level functions
                for f in &m.functions {
                    let fn_id = format!("{mod_id_prefix}.{}", f.name);
                    env.top_functions.insert(f.name.clone(), fn_id.clone());
                    callable_by_loc.insert((m.file_path.clone(), f.lines[0]), fn_id.clone());
                    nodes_by_file
                        .entry(m.file_path.clone())
                        .or_default()
                        .push(fn_id.clone());

                    nodes.insert(
                        fn_id.clone(),
                        TreeNodeInfo {
                            kind: "function".to_string(),
                            display_name: fn_id,
                            file_path: m.file_path.clone(),
                            lines: f.lines,
                            summary: f.docstring.clone(),
                            is_entry: has_framework_entry_decorator(&f.decorators),
                            is_target: false,
                        },
                    );
                }

                // Classes (including nested classes)
                for cls in &m.classes {
                    register_class_recursive(
                        cls,
                        m,
                        &mod_id_prefix,
                        "",
                        &mut env,
                        &mut nodes,
                        &mut classes_by_id,
                        &mut callable_by_loc,
                        &mut methods_by_class,
                        &mut nodes_by_file,
                    );
                }

                envs_by_file.insert(m.file_path.clone(), env);
            }
        }

        // Pass 2: Populate internal import bindings per module.
        for pkg in scan.packages.values() {
            for m in pkg.modules.values() {
                if let Some(env) = envs_by_file.get_mut(&m.file_path) {
                    populate_import_bindings(env, &m.imports.internal, &module_to_file);
                }
            }
        }

        // Pass 3: Resolve class inheritance (`bases`) to internal `ClassId`s.
        let class_ids: Vec<String> = classes_by_id.keys().cloned().collect();
        for cid in class_ids {
            let (mod_key, raw_bases) = {
                let c = &classes_by_id[&cid];
                (c.mod_key.clone(), c.raw_bases.clone())
            };
            let mut resolved = Vec::new();
            for raw_b in &raw_bases {
                let base_head = raw_b.split('[').next().unwrap_or(raw_b).trim();
                if base_head.is_empty() {
                    continue;
                }
                if let Some(target_cid) = resolve_class_expr(
                    base_head,
                    &mod_key,
                    &envs_by_file,
                    &module_to_file,
                    &classes_by_id,
                ) && target_cid != cid
                    && !resolved.contains(&target_cid)
                {
                    resolved.push(target_cid);
                }
            }
            if let Some(c_mut) = classes_by_id.get_mut(&cid) {
                c_mut.resolved_bases = resolved;
            }
        }

        // Pass 4: Resolve all call sites across scripts, functions, and methods!
        let mut out_edges: HashMap<String, Vec<String>> = HashMap::new();
        let mut rev_edges: HashMap<String, Vec<String>> = HashMap::new();
        let mut self_recursive: HashSet<String> = HashSet::new();

        for (file_path, pf) in parsed_files {
            let Some(env) = envs_by_file.get(file_path) else {
                continue;
            };

            // 4a. Script top-level calls
            if !pf.script_calls.is_empty() {
                let caller_id = env.script_node_id.clone();
                let empty_locals = HashMap::new();
                let empty_local_defs = HashSet::new();
                for site in &pf.script_calls {
                    let targets = resolve_call_site(
                        site,
                        env,
                        None,
                        &empty_locals,
                        &empty_local_defs,
                        &envs_by_file,
                        &module_to_file,
                        &classes_by_id,
                    );
                    for callee_id in targets {
                        add_directed_edge(
                            &caller_id,
                            &callee_id,
                            &mut out_edges,
                            &mut rev_edges,
                            &mut self_recursive,
                        );
                    }
                }
            }

            // 4b. Function & Method call scopes
            for scope in &pf.function_call_scopes {
                let caller_id =
                    if let Some(id) = callable_by_loc.get(&(file_path.clone(), scope.start_line)) {
                        id.clone()
                    } else if scope.class_chain.is_empty() {
                        format!("{}.{}", env.mod_id_prefix, scope.func_name)
                    } else {
                        format!(
                            "{}.{}.{}",
                            env.mod_id_prefix,
                            scope.class_chain.join("."),
                            scope.func_name
                        )
                    };

                if !nodes.contains_key(&caller_id) {
                    continue;
                }

                let current_class_id = if scope.class_chain.is_empty() {
                    None
                } else {
                    let cls_path = scope.class_chain.join(".");
                    env.classes.get(&cls_path).cloned()
                };

                let mut local_map = HashMap::new();
                for (k, v) in &scope.local_types {
                    local_map.insert(k.clone(), v.clone());
                }
                let local_defs: HashSet<&str> =
                    scope.local_defs.iter().map(String::as_str).collect();

                for site in &scope.calls {
                    let targets = resolve_call_site(
                        site,
                        env,
                        current_class_id.as_deref(),
                        &local_map,
                        &local_defs,
                        &envs_by_file,
                        &module_to_file,
                        &classes_by_id,
                    );
                    for callee_id in targets {
                        add_directed_edge(
                            &caller_id,
                            &callee_id,
                            &mut out_edges,
                            &mut rev_edges,
                            &mut self_recursive,
                        );
                    }
                }
            }
        }

        Self {
            project_root: scan.project_root.clone(),
            cache_hits: scan.summary.cache_hits,
            cache_misses: scan.summary.cache_misses,
            scan_duration_ms: scan.summary.scan_duration_ms,
            nodes,
            out_edges,
            rev_edges,
            self_recursive,
            callable_by_loc,
            methods_by_class,
            nodes_by_file,
        }
    }

    /// Builds the full-project `-t` / `--tree` report:
    /// - Starts from all uncalled roots (`in_degree == 0`) that participate in a call chain or are explicit entries;
    /// - Picks cycle-entry roots for any disconnected pure cycles so 100% of edges are covered;
    /// - Omits trivial 0-caller, 0-callee isolated symbols from cluttering the call tree.
    pub fn build_global_tree_report(&self) -> TreeReport {
        let mut roots = Vec::new();
        let mut isolated_omitted_count = 0usize;

        // Deterministic sort order for roots: scripts with calls/main first by file_path, then functions/methods by (file_path, start_line).
        let mut ordered_node_ids: Vec<&String> = self.nodes.keys().collect();
        ordered_node_ids.sort_by_key(|id| {
            let n = &self.nodes[*id];
            let kind_rank = if n.kind == "script" { 0u8 } else { 1u8 };
            (&n.file_path, kind_rank, n.lines[0], *id)
        });

        for id in &ordered_node_ids {
            let node = &self.nodes[*id];
            let in_deg = self.rev_edges.get(*id).map_or(0, Vec::len);
            let out_deg = self.out_edges.get(*id).map_or(0, Vec::len);
            let is_self_rec = self.self_recursive.contains(*id);

            if in_deg == 0 {
                if out_deg > 0 || is_self_rec || node.is_entry {
                    roots.push((*id).clone());
                } else if node.kind != "script" {
                    isolated_omitted_count += 1;
                }
            }
        }

        // Cover any disconnected pure cycles (`A -> B -> A` where every member has `in_deg >= 1`).
        let mut visited = HashSet::new();
        for r in &roots {
            self.mark_reachable_forward(r, &mut visited);
        }

        for id in &ordered_node_ids {
            let out_deg = self.out_edges.get(*id).map_or(0, Vec::len);
            if out_deg > 0 && !visited.contains(*id) {
                roots.push((*id).clone());
                self.mark_reachable_forward(id, &mut visited);
            }
        }

        // Include every active node (roots + all reachable callees) and their edges.
        let mut active_nodes = BTreeMap::new();
        for id in &visited {
            if let Some(info) = self.nodes.get(id) {
                active_nodes.insert(id.clone(), info.clone());
            }
        }
        // Also ensure zero-callee `[entry]` roots are in `active_nodes`.
        for r in &roots {
            if let Some(info) = self.nodes.get(r) {
                active_nodes
                    .entry(r.clone())
                    .or_insert_with(|| info.clone());
            }
        }

        let mut edges = Vec::new();
        for id in active_nodes.keys() {
            if let Some(callees) = self.out_edges.get(id) {
                for c in callees {
                    if active_nodes.contains_key(c) {
                        edges.push([id.clone(), c.clone()]);
                    }
                }
            }
            if self.self_recursive.contains(id) {
                edges.push([id.clone(), id.clone()]);
            }
        }

        TreeReport {
            project_root: self.project_root.clone(),
            summary: TreeSummary {
                root_count: roots.len(),
                active_node_count: active_nodes.len(),
                edge_count: edges.len(),
                isolated_omitted_count,
                cache_hits: self.cache_hits,
                cache_misses: self.cache_misses,
                scan_duration_ms: self.scan_duration_ms,
            },
            roots,
            nodes: active_nodes,
            edges,
        }
    }

    /// Builds a targeted `-s <TARGET> -t` subgraph containing:
    /// - Every top-level uncalled origin that has a directed path reaching `<TARGET>`;
    /// - Only the upstream ancestor edges that lead to `<TARGET>` (pruning unrelated side branches);
    /// - `<TARGET>` itself (guaranteed present and marked `is_target = true`);
    /// - All downstream descendants called by `<TARGET>` all the way to their terminal leaves.
    pub fn build_targeted_tree_report(
        &self,
        selectors: &[TargetGraphSelector],
    ) -> TargetedTreeReport {
        let mut target_set = BTreeSet::<String>::new();

        for sel in selectors {
            match sel {
                TargetGraphSelector::Callable {
                    file_path,
                    start_line,
                } => {
                    if let Some(nid) = self.callable_by_loc.get(&(file_path.clone(), *start_line)) {
                        target_set.insert(nid.clone());
                    }
                }
                TargetGraphSelector::Class {
                    file_path,
                    class_prefix,
                } => {
                    if let Some(m_ids) = self
                        .methods_by_class
                        .get(&(file_path.clone(), class_prefix.clone()))
                    {
                        for mid in m_ids {
                            target_set.insert(mid.clone());
                        }
                    }
                }
                TargetGraphSelector::Script { file_path } => {
                    if let Some(nids) = self.nodes_by_file.get(file_path) {
                        for nid in nids {
                            // Include the script node if it has calls/entry, plus all functions/methods in that script
                            if let Some(info) = self.nodes.get(nid)
                                && (info.kind != "script"
                                    || info.is_entry
                                    || self.out_edges.get(nid).is_some_and(|e| !e.is_empty()))
                            {
                                target_set.insert(nid.clone());
                            }
                        }
                        if target_set.is_empty() && self.nodes.contains_key(file_path) {
                            target_set.insert(file_path.clone());
                        }
                    }
                }
                TargetGraphSelector::LineRange {
                    file_path,
                    lines: [range_s, range_e],
                } => {
                    let before_len = target_set.len();
                    if let Some(nids) = self.nodes_by_file.get(file_path) {
                        for nid in nids {
                            if let Some(info) = self.nodes.get(nid)
                                && info.kind != "script"
                                && info.lines[0] <= *range_e
                                && info.lines[1] >= *range_s
                            {
                                target_set.insert(nid.clone());
                            }
                        }
                    }
                    if target_set.len() == before_len && self.nodes.contains_key(file_path) {
                        target_set.insert(file_path.clone());
                    }
                }
            }
        }

        // 1. Backward BFS: every node `u` that can reach at least one `t in target_set`.
        let mut can_reach_target: HashSet<String> = target_set.iter().cloned().collect();
        let mut bq: VecDeque<String> = target_set.iter().cloned().collect();
        while let Some(curr) = bq.pop_front() {
            if let Some(callers) = self.rev_edges.get(&curr) {
                for caller in callers {
                    if can_reach_target.insert(caller.clone()) {
                        bq.push_back(caller.clone());
                    }
                }
            }
        }

        // 2. Forward BFS: every node `w` reachable downstream from any `t in target_set`.
        let mut downstream_of_target: HashSet<String> = target_set.iter().cloned().collect();
        let mut fq: VecDeque<String> = target_set.iter().cloned().collect();
        while let Some(curr) = fq.pop_front() {
            if let Some(callees) = self.out_edges.get(&curr) {
                for callee in callees {
                    if downstream_of_target.insert(callee.clone()) {
                        fq.push_back(callee.clone());
                    }
                }
            }
        }

        // 3. Identify uncalled roots (`in_degree == 0`) inside `can_reach_target`.
        let mut ordered_ancestors: Vec<&String> = can_reach_target.iter().collect();
        ordered_ancestors.sort_by_key(|id| {
            let n = &self.nodes[*id];
            let kind_rank = if n.kind == "script" { 0u8 } else { 1u8 };
            (&n.file_path, kind_rank, n.lines[0], *id)
        });

        let mut roots = Vec::new();
        for id in &ordered_ancestors {
            let in_deg = self.rev_edges.get(*id).map_or(0, Vec::len);
            if in_deg == 0 {
                roots.push((*id).clone());
            }
        }

        // Handle targets trapped inside a closed cycle with no external `in_degree == 0` caller.
        let mut covered_targets = HashSet::new();
        for r in &roots {
            self.collect_reachable_in_set(r, &can_reach_target, &mut covered_targets);
        }
        for id in &ordered_ancestors {
            if !covered_targets.contains(*id) {
                roots.push((*id).clone());
                self.collect_reachable_in_set(id, &can_reach_target, &mut covered_targets);
            }
        }

        // 4. Pruned edge set:
        //    - An edge `u -> v` is kept if:
        //      (a) `u` is in `can_reach_target` AND `v` is in `can_reach_target` (upstream path toward target), OR
        //      (b) `u` is in `downstream_of_target` AND `v` is in `downstream_of_target` (full downstream expansion from target to leaves).
        let active_set: HashSet<String> = can_reach_target
            .union(&downstream_of_target)
            .cloned()
            .collect();

        let mut sub_nodes = BTreeMap::new();
        for id in &active_set {
            if let Some(info) = self.nodes.get(id) {
                let mut cloned = info.clone();
                cloned.is_target = target_set.contains(id);
                sub_nodes.insert(id.clone(), cloned);
            }
        }

        let mut edges = Vec::new();
        for id in sub_nodes.keys() {
            let u_up = can_reach_target.contains(id);
            let u_down = downstream_of_target.contains(id);
            if let Some(callees) = self.out_edges.get(id) {
                for v in callees {
                    let keep = (u_up && can_reach_target.contains(v))
                        || (u_down && downstream_of_target.contains(v));
                    if keep && sub_nodes.contains_key(v) {
                        edges.push([id.clone(), v.clone()]);
                    }
                }
            }
            if self.self_recursive.contains(id) {
                edges.push([id.clone(), id.clone()]);
            }
        }

        TargetedTreeReport {
            target_ids: target_set.into_iter().collect(),
            roots,
            nodes: sub_nodes,
            edges,
            cache_hits: self.cache_hits,
            cache_misses: self.cache_misses,
            scan_duration_ms: self.scan_duration_ms,
        }
    }

    fn mark_reachable_forward(&self, start: &str, visited: &mut HashSet<String>) {
        let mut q = VecDeque::new();
        if visited.insert(start.to_string()) {
            q.push_back(start.to_string());
        }
        while let Some(u) = q.pop_front() {
            if let Some(callees) = self.out_edges.get(&u) {
                for v in callees {
                    if visited.insert(v.clone()) {
                        q.push_back(v.clone());
                    }
                }
            }
        }
    }

    fn collect_reachable_in_set(
        &self,
        start: &str,
        allowed: &HashSet<String>,
        visited: &mut HashSet<String>,
    ) {
        let mut q = VecDeque::new();
        if allowed.contains(start) && visited.insert(start.to_string()) {
            q.push_back(start.to_string());
        }
        while let Some(u) = q.pop_front() {
            if let Some(callees) = self.out_edges.get(&u) {
                for v in callees {
                    if allowed.contains(v) && visited.insert(v.clone()) {
                        q.push_back(v.clone());
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn register_class_recursive(
    cls: &ClassInfo,
    m: &ModuleInfo,
    mod_id_prefix: &str,
    parent_cls_path: &str,
    env: &mut ModuleEnv,
    nodes: &mut BTreeMap<String, TreeNodeInfo>,
    classes_by_id: &mut HashMap<String, ClassMeta>,
    callable_by_loc: &mut HashMap<(String, usize), String>,
    methods_by_class: &mut HashMap<(String, String), Vec<String>>,
    nodes_by_file: &mut HashMap<String, Vec<String>>,
) {
    let cls_path = if parent_cls_path.is_empty() {
        cls.name.clone()
    } else {
        format!("{parent_cls_path}.{}", cls.name)
    };
    let class_id = format!("{mod_id_prefix}.{cls_path}");
    env.classes.insert(cls_path.clone(), class_id.clone());

    let mut attr_types = HashMap::new();
    for a in cls
        .class_attributes
        .iter()
        .chain(cls.instance_attributes.iter())
    {
        if let Some(t) = infer_var_info_type(a) {
            attr_types.entry(a.name.clone()).or_insert(t);
        }
    }

    let mut methods_map = HashMap::new();
    let mut property_methods = HashSet::new();
    let mut own_and_nested_method_ids = Vec::new();

    for method in &cls.methods {
        let method_id = format!("{class_id}.{}", method.name);
        methods_map.insert(method.name.clone(), method_id.clone());
        if is_property_decorator(&method.decorators) {
            property_methods.insert(method.name.clone());
        }
        callable_by_loc.insert((m.file_path.clone(), method.lines[0]), method_id.clone());
        nodes_by_file
            .entry(m.file_path.clone())
            .or_default()
            .push(method_id.clone());
        own_and_nested_method_ids.push(method_id.clone());

        nodes.insert(
            method_id.clone(),
            TreeNodeInfo {
                kind: "method".to_string(),
                display_name: method_id,
                file_path: m.file_path.clone(),
                lines: method.lines,
                summary: method.docstring.clone(),
                is_entry: has_framework_entry_decorator(&method.decorators),
                is_target: false,
            },
        );
    }

    classes_by_id.insert(
        class_id,
        ClassMeta {
            mod_key: m.file_path.clone(),
            raw_bases: cls.bases.clone(),
            resolved_bases: Vec::new(),
            methods: methods_map,
            property_methods,
            attr_types,
        },
    );

    for nested in &cls.nested_classes {
        register_class_recursive(
            nested,
            m,
            mod_id_prefix,
            &cls_path,
            env,
            nodes,
            classes_by_id,
            callable_by_loc,
            methods_by_class,
            nodes_by_file,
        );
        if let Some(sub_m) =
            methods_by_class.get(&(m.file_path.clone(), format!("{cls_path}.{}", nested.name)))
        {
            own_and_nested_method_ids.extend(sub_m.iter().cloned());
        }
    }

    methods_by_class.insert((m.file_path.clone(), cls_path), own_and_nested_method_ids);
}

fn populate_import_bindings(
    env: &mut ModuleEnv,
    internal_imports: &[ImportEntry],
    module_to_file: &HashMap<String, String>,
) {
    for imp in internal_imports {
        match &imp.symbol {
            Some(sym) if sym == "*" => {
                if !imp.module.is_empty() {
                    env.star_imports.push(imp.module.clone());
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
                    env.imported_names
                        .insert(bound, ImportedBinding::Module(candidate_submod));
                } else {
                    env.imported_names.insert(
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
                    env.imported_names
                        .insert(alias.clone(), ImportedBinding::Module(imp.module.clone()));
                } else if !imp.module.is_empty() {
                    env.bare_imported_modules.push(imp.module.clone());
                }
            }
        }
    }
}

fn add_directed_edge(
    caller: &str,
    callee: &str,
    out_edges: &mut HashMap<String, Vec<String>>,
    rev_edges: &mut HashMap<String, Vec<String>>,
    self_recursive: &mut HashSet<String>,
) {
    if caller == callee {
        self_recursive.insert(caller.to_string());
        return;
    }
    let out_list = out_edges.entry(caller.to_string()).or_default();
    if !out_list.iter().any(|x| x == callee) {
        out_list.push(callee.to_string());
        rev_edges
            .entry(callee.to_string())
            .or_default()
            .push(caller.to_string());
    }
}

#[derive(Debug, Clone)]
enum ResolvedSymbol {
    Function(String),
    Class(String),
    TypedVar { mod_file: String, type_expr: String },
    ModuleFile(String),
}

/// Resolves a single `symbol` inside `target_mod_file` (following up to 4 hops of `__init__.py` re-exports).
fn lookup_symbol_in_module(
    mod_file: &str,
    symbol: &str,
    envs_by_file: &HashMap<String, ModuleEnv>,
    module_to_file: &HashMap<String, String>,
    depth: usize,
) -> Option<ResolvedSymbol> {
    if depth > 4 {
        return None;
    }
    let env = envs_by_file.get(mod_file)?;

    if let Some(fn_id) = env.top_functions.get(symbol) {
        return Some(ResolvedSymbol::Function(fn_id.clone()));
    }
    if let Some(cls_id) = env.classes.get(symbol) {
        return Some(ResolvedSymbol::Class(cls_id.clone()));
    }
    if let Some(ty) = env.var_types.get(symbol) {
        return Some(ResolvedSymbol::TypedVar {
            mod_file: mod_file.to_string(),
            type_expr: ty.clone(),
        });
    }
    if let Some(binding) = env.imported_names.get(symbol) {
        match binding {
            ImportedBinding::Module(mname) => {
                if let Some(f) = module_to_file.get(mname) {
                    return Some(ResolvedSymbol::ModuleFile(f.clone()));
                }
            }
            ImportedBinding::Symbol {
                module,
                symbol: inner_sym,
            } => {
                if let Some(f) = module_to_file.get(module) {
                    return lookup_symbol_in_module(
                        f,
                        inner_sym,
                        envs_by_file,
                        module_to_file,
                        depth + 1,
                    );
                }
            }
        }
    }
    for star_mod in &env.star_imports {
        if let Some(f) = module_to_file.get(star_mod)
            && let Some(found) =
                lookup_symbol_in_module(f, symbol, envs_by_file, module_to_file, depth + 1)
        {
            return Some(found);
        }
    }
    // Check if `<env.module_name>.<symbol>` is a known submodule (when `env` is a package `__init__.py`)
    let sub_mod = format!("{}.{symbol}", env.module_name);
    if let Some(f) = module_to_file.get(&sub_mod) {
        return Some(ResolvedSymbol::ModuleFile(f.clone()));
    }
    None
}

fn resolve_class_expr(
    raw_type_expr: &str,
    context_mod_file: &str,
    envs_by_file: &HashMap<String, ModuleEnv>,
    module_to_file: &HashMap<String, String>,
    classes_by_id: &HashMap<String, ClassMeta>,
) -> Option<String> {
    let clean = raw_type_expr
        .split('[')
        .next()
        .unwrap_or(raw_type_expr)
        .trim();
    if clean.is_empty() {
        return None;
    }
    let env = envs_by_file.get(context_mod_file)?;
    if let Some(cid) = env.classes.get(clean) {
        return Some(cid.clone());
    }

    let segs: Vec<&str> = clean.split('.').collect();
    if segs.len() == 1 {
        if let Some(ResolvedSymbol::Class(cid)) =
            lookup_symbol_in_module(context_mod_file, segs[0], envs_by_file, module_to_file, 0)
        {
            return Some(cid);
        }
        return None;
    }

    // Multi-segment `mod_alias.ClassName` or `pkg.mod.Outer.Inner`
    if let Some(ResolvedSymbol::ModuleFile(target_file)) =
        lookup_symbol_in_module(context_mod_file, segs[0], envs_by_file, module_to_file, 0)
    {
        let rest = segs[1..].join(".");
        if let Some(t_env) = envs_by_file.get(&target_file)
            && let Some(cid) = t_env.classes.get(&rest)
        {
            return Some(cid.clone());
        }
        return resolve_class_expr(
            &rest,
            &target_file,
            envs_by_file,
            module_to_file,
            classes_by_id,
        );
    }

    // Check bare `import a.b` prefix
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

    let _ = classes_by_id;
    None
}

fn resolve_method_on_class_mro(
    start_class_id: &str,
    method_name: &str,
    skip_start_class: bool,
    require_property: bool,
    classes_by_id: &HashMap<String, ClassMeta>,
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

fn lookup_attr_type_on_class_mro(
    start_class_id: &str,
    attr_name: &str,
    classes_by_id: &HashMap<String, ClassMeta>,
) -> Option<(String, String)> {
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    visited.insert(start_class_id.to_string());
    queue.push_back(start_class_id.to_string());

    while let Some(cid) = queue.pop_front() {
        let Some(cm) = classes_by_id.get(&cid) else {
            continue;
        };
        if let Some(ty) = cm.attr_types.get(attr_name) {
            return Some((cm.mod_key.clone(), ty.clone()));
        }
        for b in &cm.resolved_bases {
            if visited.insert(b.clone()) {
                queue.push_back(b.clone());
            }
        }
    }
    None
}

fn resolve_class_instantiation_targets(
    class_id: &str,
    classes_by_id: &HashMap<String, ClassMeta>,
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
    // Also link `__post_init__` when `@dataclass` omits explicit `__init__`
    if out.is_empty()
        && let Some(post_id) =
            resolve_method_on_class_mro(class_id, "__post_init__", false, false, classes_by_id)
    {
        out.push(post_id);
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn resolve_call_site(
    site: &RawCallSite,
    env: &ModuleEnv,
    current_class_id: Option<&str>,
    local_types: &HashMap<String, String>,
    local_defs: &HashSet<&str>,
    envs_by_file: &HashMap<String, ModuleEnv>,
    module_to_file: &HashMap<String, String>,
    classes_by_id: &HashMap<String, ClassMeta>,
) -> Vec<String> {
    let segs: Vec<&str> = site.callee.split('.').collect();
    if segs.is_empty() {
        return Vec::new();
    }

    // 1. Single-segment bare identifier: `foo()` or callback `Depends(foo)`
    if segs.len() == 1 {
        if site.is_attr_access || local_defs.contains(segs[0]) {
            return Vec::new();
        }
        if segs[0] == "cls"
            && site.is_direct_call
            && let Some(cid) = current_class_id
        {
            return resolve_class_instantiation_targets(cid, classes_by_id);
        }
        if let Some(sym) =
            lookup_symbol_in_module(&env.file_path, segs[0], envs_by_file, module_to_file, 0)
        {
            return finish_symbol_resolution(
                sym,
                &[],
                site,
                envs_by_file,
                module_to_file,
                classes_by_id,
            );
        }
        return Vec::new();
    }

    // 2. `super().method(...)`
    if segs[0] == "super()" {
        if segs.len() == 2
            && let Some(cid) = current_class_id
            && let Some(mid) =
                resolve_method_on_class_mro(cid, segs[1], true, site.is_attr_access, classes_by_id)
        {
            return vec![mid];
        }
        return Vec::new();
    }

    // 3. `self.xxx` or `cls.xxx` inside an enclosing class method
    if matches!(segs[0], "self" | "cls")
        && let Some(cid) = current_class_id
    {
        return resolve_chain_from_class_instance(
            cid,
            &segs[1..],
            site,
            envs_by_file,
            module_to_file,
            classes_by_id,
        );
    }

    // 4. Local parameter / local variable with inferred class type: `svc.submit(...)`
    if let Some(raw_ty) = local_types.get(segs[0])
        && let Some(cid) = resolve_class_expr(
            raw_ty,
            &env.file_path,
            envs_by_file,
            module_to_file,
            classes_by_id,
        )
    {
        return resolve_chain_from_class_instance(
            &cid,
            &segs[1..],
            site,
            envs_by_file,
            module_to_file,
            classes_by_id,
        );
    }

    // 5. Nested class or static/class method in current module (`ZPayClient.query_order`, `Outer.Inner()`)
    for split_idx in (1..=segs.len()).rev() {
        let cand_cls = segs[..split_idx].join(".");
        if let Some(cid) = env.classes.get(&cand_cls) {
            return resolve_from_class_symbol(
                cid,
                &segs[split_idx..],
                site,
                envs_by_file,
                module_to_file,
                classes_by_id,
            );
        }
    }

    // 6. Symbol or module alias imported/defined in current module (`data.Process.login`, `client_global.send`)
    if let Some(sym) =
        lookup_symbol_in_module(&env.file_path, segs[0], envs_by_file, module_to_file, 0)
    {
        return finish_symbol_resolution(
            sym,
            &segs[1..],
            site,
            envs_by_file,
            module_to_file,
            classes_by_id,
        );
    }

    // 7. Bare `import pkg.sub` dotted module prefix (`pkg.sub.func()`)
    for k in (1..segs.len()).rev() {
        let mod_prefix = segs[..k].join(".");
        if env
            .bare_imported_modules
            .iter()
            .any(|m| m == &mod_prefix || m.starts_with(&format!("{mod_prefix}.")))
            && let Some(target_file) = module_to_file.get(&mod_prefix)
        {
            return finish_symbol_resolution(
                ResolvedSymbol::ModuleFile(target_file.clone()),
                &segs[k..],
                site,
                envs_by_file,
                module_to_file,
                classes_by_id,
            );
        }
    }

    Vec::new()
}

fn finish_symbol_resolution(
    sym: ResolvedSymbol,
    rest: &[&str],
    site: &RawCallSite,
    envs_by_file: &HashMap<String, ModuleEnv>,
    module_to_file: &HashMap<String, String>,
    classes_by_id: &HashMap<String, ClassMeta>,
) -> Vec<String> {
    match sym {
        ResolvedSymbol::Function(fn_id) => {
            if rest.is_empty() && !site.is_attr_access {
                vec![fn_id]
            } else {
                Vec::new()
            }
        }
        ResolvedSymbol::Class(cid) => resolve_from_class_symbol(
            &cid,
            rest,
            site,
            envs_by_file,
            module_to_file,
            classes_by_id,
        ),
        ResolvedSymbol::TypedVar {
            mod_file,
            type_expr,
        } => {
            if let Some(cid) = resolve_class_expr(
                &type_expr,
                &mod_file,
                envs_by_file,
                module_to_file,
                classes_by_id,
            ) {
                if rest.is_empty() {
                    if site.is_direct_call
                        && let Some(call_m) = resolve_method_on_class_mro(
                            &cid,
                            "__call__",
                            false,
                            false,
                            classes_by_id,
                        )
                    {
                        return vec![call_m];
                    }
                    return Vec::new();
                }
                return resolve_chain_from_class_instance(
                    &cid,
                    rest,
                    site,
                    envs_by_file,
                    module_to_file,
                    classes_by_id,
                );
            }
            Vec::new()
        }
        ResolvedSymbol::ModuleFile(target_file) => {
            if rest.is_empty() {
                return Vec::new();
            }
            // First check nested class prefixes in `target_file`
            if let Some(t_env) = envs_by_file.get(&target_file) {
                for split_idx in (1..=rest.len()).rev() {
                    let cand_cls = rest[..split_idx].join(".");
                    if let Some(cid) = t_env.classes.get(&cand_cls) {
                        return resolve_from_class_symbol(
                            cid,
                            &rest[split_idx..],
                            site,
                            envs_by_file,
                            module_to_file,
                            classes_by_id,
                        );
                    }
                }
            }
            if let Some(next_sym) =
                lookup_symbol_in_module(&target_file, rest[0], envs_by_file, module_to_file, 0)
            {
                return finish_symbol_resolution(
                    next_sym,
                    &rest[1..],
                    site,
                    envs_by_file,
                    module_to_file,
                    classes_by_id,
                );
            }
            Vec::new()
        }
    }
}

fn resolve_from_class_symbol(
    cid: &str,
    rest: &[&str],
    site: &RawCallSite,
    envs_by_file: &HashMap<String, ModuleEnv>,
    module_to_file: &HashMap<String, String>,
    classes_by_id: &HashMap<String, ClassMeta>,
) -> Vec<String> {
    if rest.is_empty() {
        // `ClassName(...)` direct instantiation -> `__init__` / `__new__` / `__post_init__`.
        // Bare `ClassName` passed as argument (e.g. `isinstance(x, ClassName)`) is NOT a call!
        if site.is_direct_call {
            return resolve_class_instantiation_targets(cid, classes_by_id);
        }
        return Vec::new();
    }
    resolve_chain_from_class_instance(cid, rest, site, envs_by_file, module_to_file, classes_by_id)
}

fn resolve_chain_from_class_instance(
    start_cid: &str,
    rest: &[&str],
    site: &RawCallSite,
    envs_by_file: &HashMap<String, ModuleEnv>,
    module_to_file: &HashMap<String, String>,
    classes_by_id: &HashMap<String, ClassMeta>,
) -> Vec<String> {
    if rest.is_empty() {
        return Vec::new();
    }
    if rest.len() == 1 {
        if let Some(mid) = resolve_method_on_class_mro(
            start_cid,
            rest[0],
            false,
            site.is_attr_access,
            classes_by_id,
        ) {
            return vec![mid];
        }
        // Check if `self.callable_attr()` invokes `__call__` on a typed attribute
        if site.is_direct_call
            && let Some((attr_mod, attr_ty)) =
                lookup_attr_type_on_class_mro(start_cid, rest[0], classes_by_id)
            && let Some(target_cid) = resolve_class_expr(
                &attr_ty,
                &attr_mod,
                envs_by_file,
                module_to_file,
                classes_by_id,
            )
            && let Some(call_m) =
                resolve_method_on_class_mro(&target_cid, "__call__", false, false, classes_by_id)
        {
            return vec![call_m];
        }
        return Vec::new();
    }

    // Multi-hop attribute chain `self.repo.save(...)`
    let mut curr_cid = start_cid.to_string();
    for attr in &rest[..rest.len() - 1] {
        let Some((attr_mod, attr_ty)) =
            lookup_attr_type_on_class_mro(&curr_cid, attr, classes_by_id)
        else {
            return Vec::new();
        };
        let Some(next_cid) = resolve_class_expr(
            &attr_ty,
            &attr_mod,
            envs_by_file,
            module_to_file,
            classes_by_id,
        ) else {
            return Vec::new();
        };
        curr_cid = next_cid;
    }

    let last_method = rest[rest.len() - 1];
    if let Some(mid) = resolve_method_on_class_mro(
        &curr_cid,
        last_method,
        false,
        site.is_attr_access,
        classes_by_id,
    ) {
        return vec![mid];
    }
    Vec::new()
}

fn infer_var_info_type(v: &VariableInfo) -> Option<String> {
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
        if let Some(open_paren) = trimmed.find('(') {
            let callee = trimmed[..open_paren].trim();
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

fn extract_type_str_primary(raw: &str) -> String {
    super::extract_type_str_primary(raw)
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

fn has_framework_entry_decorator(decorators: &[String]) -> bool {
    const ROUTE_VERBS: &[&str] = &[
        ".get",
        ".post",
        ".put",
        ".delete",
        ".patch",
        ".options",
        ".head",
        ".websocket",
        ".api_route",
        ".route",
        ".command",
        ".task",
        ".periodic_task",
        ".on_event",
        ".exception_handler",
        ".middleware",
    ];
    decorators.iter().any(|d| {
        let head = d.split('(').next().unwrap_or(d).trim();
        head == "@shared_task" || ROUTE_VERBS.iter().any(|v| head.ends_with(v))
    })
}

fn estimate_module_end_line(m: &ModuleInfo) -> usize {
    let mut max_l = 1usize;
    for v in &m.variables {
        max_l = max_l.max(v.line);
    }
    for f in &m.functions {
        max_l = max_l.max(f.lines[1]);
    }
    for c in &m.classes {
        max_l = max_l.max(c.lines[1]);
    }
    for imp in m
        .imports
        .stdlib
        .iter()
        .chain(m.imports.third_party.iter())
        .chain(m.imports.internal.iter())
    {
        max_l = max_l.max(imp.line);
    }
    max_l
}
