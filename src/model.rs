use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectScanResult {
    pub project_root: String,
    pub summary: ScanSummary,
    pub packages: BTreeMap<String, PackageInfo>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScanSummary {
    pub package_count: usize,
    pub module_count: usize,
    pub class_count: usize,
    pub function_count: usize,
    pub method_count: usize,
    pub variable_count: usize,
    pub cache_hits: usize,
    pub cache_misses: usize,
    pub scan_duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageInfo {
    pub package_dir: String,
    pub has_init_py: bool,
    pub module_count: usize,
    pub imported_libraries: PackageImportsSummary,
    pub modules: BTreeMap<String, ModuleInfo>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PackageImportsSummary {
    pub stdlib: Vec<String>,
    pub third_party: Vec<String>,
    pub internal: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModuleInfo {
    pub file_path: String,
    pub module_name: String,
    pub docstring: Option<String>,
    pub has_main_entry: bool,
    pub exports_all: Option<Vec<String>>,
    pub imports: ModuleImports,
    pub variables: Vec<VariableInfo>,
    pub functions: Vec<FunctionInfo>,
    pub classes: Vec<ClassInfo>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModuleImports {
    pub stdlib: Vec<ImportEntry>,
    pub third_party: Vec<ImportEntry>,
    pub internal: Vec<ImportEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImportEntry {
    pub module: String,
    pub symbol: Option<String>,
    pub alias: Option<String>,
    pub line: usize,
    #[serde(skip_serializing_if = "is_false", default)]
    pub type_checking_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VariableInfo {
    pub name: String,
    #[serde(rename = "type")]
    pub type_annotation: Option<String>,
    pub value: Option<String>,
    pub comment: Option<String>,
    pub line: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionInfo {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub type_params: Option<String>,
    pub lines: [usize; 2],
    pub is_async: bool,
    #[serde(skip_serializing_if = "is_false", default)]
    pub is_generator: bool,
    pub decorators: Vec<String>,
    pub params: Vec<String>,
    pub return_type: Option<String>,
    pub raises: Vec<String>,
    pub docstring: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClassInfo {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub type_params: Option<String>,
    pub lines: [usize; 2],
    pub bases: Vec<String>,
    pub decorators: Vec<String>,
    pub docstring: Option<String>,
    pub class_attributes: Vec<VariableInfo>,
    pub instance_attributes: Vec<VariableInfo>,
    pub methods: Vec<FunctionInfo>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub nested_classes: Vec<ClassInfo>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Raw intermediate module parse result before cross-project internal vs third-party import classification.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ParsedFileData {
    pub docstring: Option<String>,
    pub has_main_entry: bool,
    pub exports_all: Option<Vec<String>>,
    pub raw_imports: Vec<RawImport>,
    pub variables: Vec<VariableInfo>,
    pub functions: Vec<FunctionInfo>,
    pub classes: Vec<ClassInfo>,
    #[serde(default)]
    pub script_calls: Vec<RawCallSite>,
    #[serde(default)]
    pub script_var_types: Vec<(String, String)>,
    #[serde(default)]
    pub function_call_scopes: Vec<FunctionCallScope>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RawCallSite {
    /// Normalized callee expression, e.g. `"foo"`, `"self.bar"`, `"super().baz"`, `"data.Process.login"`.
    pub callee: String,
    /// True if invoked directly with `(...)`; false if passed as callback value (`Depends(fn)`) or attribute read.
    pub is_direct_call: bool,
    /// True if `callee` is an attribute read (`self.prop` / `obj.prop`) that only triggers `@property` methods.
    pub is_attr_access: bool,
    pub line: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FunctionCallScope {
    /// Enclosing class chain (`[]` for top-level functions, `["OrderService"]` for methods, `["Outer", "Inner"]` for nested class methods).
    pub class_chain: Vec<String>,
    pub func_name: String,
    /// Matches `FunctionInfo.lines[0]` (1-based outer start line including decorators).
    pub start_line: usize,
    /// Inferred `(var_name, type_expr)` bindings from parameter annotations and local assignments (`x = Cls()`, `x: Cls`).
    pub local_types: Vec<(String, String)>,
    /// Names of nested local `def` / `class` definitions inside this function body to avoid cross-file false matches.
    pub local_defs: Vec<String>,
    pub calls: Vec<RawCallSite>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Feature 2 (`-t` / `--tree` and `-s` / `--see` + `-a` / `--all`) Output Models
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TreeReport {
    pub project_root: String,
    pub summary: TreeSummary,
    pub roots: Vec<String>,
    pub nodes: BTreeMap<String, TreeNodeInfo>,
    pub edges: Vec<[String; 2]>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TreeSummary {
    pub root_count: usize,
    pub active_node_count: usize,
    pub edge_count: usize,
    pub isolated_omitted_count: usize,
    pub cache_hits: usize,
    pub cache_misses: usize,
    pub scan_duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TreeNodeInfo {
    /// `"script"`, `"function"`, or `"method"`
    pub kind: String,
    pub display_name: String,
    pub file_path: String,
    pub lines: [usize; 2],
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "is_false", default)]
    pub is_entry: bool,
    #[serde(skip_serializing_if = "is_false", default)]
    pub is_target: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeeReport {
    pub project_root: String,
    pub show_all: bool,
    pub targets: Vec<SeeTargetItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeeTargetItem {
    pub id: String,
    /// `"script"`, `"class"`, `"function"`, or `"method"`
    pub kind: String,
    pub file_path: String,
    pub lines: [usize; 2],
    pub folded: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub summary: Option<String>,
    pub rendered_source: String,
    pub segments: Vec<SourceSegment>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub omitted: Vec<OmittedSpan>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceSegment {
    pub lines: [usize; 2],
    pub code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OmittedSpan {
    pub lines: [usize; 2],
    pub symbols: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeeAndTreeReport {
    pub project_root: String,
    pub show_all: bool,
    pub see: Vec<SeeTargetItem>,
    pub tree: TargetedTreeReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetedTreeReport {
    pub target_ids: Vec<String>,
    pub roots: Vec<String>,
    pub nodes: BTreeMap<String, TreeNodeInfo>,
    pub edges: Vec<[String; 2]>,
    pub cache_hits: usize,
    pub cache_misses: usize,
    pub scan_duration_ms: u64,
}

// ─────────────────────────────────────────────────────────────────────────────
// Feature 3 (`-r` / `--refs`) Exact Symbol & Call-Site Reference Models
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefsReport {
    pub project_root: String,
    pub summary: RefsSummary,
    pub targets: Vec<RefTargetReport>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RefsSummary {
    pub target_count: usize,
    pub total_refs: usize,
    pub file_count: usize,
    pub cache_hits: usize,
    pub cache_misses: usize,
    pub scan_duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefTargetReport {
    pub id: String,
    /// `"module"`, `"class"`, `"function"`, `"method"`, `"variable"`, or `"attribute"`
    pub kind: String,
    pub file_path: String,
    pub lines: [usize; 2],
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub summary: Option<String>,
    pub ref_count: usize,
    pub file_count: usize,
    pub references: Vec<RefSiteItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefSiteItem {
    pub file_path: String,
    pub line: usize,
    pub column: usize,
    /// `"import"`, `"inherit"`, `"decorator"`, `"call"`, `"callback"`, `"type"`, `"raise"`, `"except"`, `"write"`, or `"read"`
    pub kind: String,
    /// Enclosing scope inside `file_path`: `"<module>"`, `"class Foo"`, `"func_name"`, or `"Foo.method_name"`
    pub scope: String,
    pub snippet: String,
}

// ─────────────────────────────────────────────────────────────────────────────
// Feature 4 (`-c` / `--change`, `-b` / `--build`, `-p` / `--plugin`) Models
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangeReport {
    pub action: String,
    pub project_root: String,
    pub file_path: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub github_repository_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub hint: Option<String>,
    pub created_files: Vec<String>,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub total_lines: usize,
    pub formatted: bool,
    pub diff_hunks: Vec<DiffHunk>,
    pub unified_diff: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffHunk {
    pub header: String,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffLine {
    /// `"context"`, `"add"`, or `"del"`
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub old_line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub new_line: Option<usize>,
    pub content: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BuildReport {
    pub project_root: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub version: Option<String>,
    pub checked_files: usize,
    pub formatted_files: Vec<String>,
    pub check_only: bool,
    pub packaged: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub builder: Option<String>,
    pub artifacts: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub ruff_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub basedpyright_status: Option<String>,
    /// `"awaiting_confirmation"`, `"pushed"`, or `"clean"` when bound to a Git remote
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub git_release_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub git_remote_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub git_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub git_commit_message: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub git_status_lines: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub git_commit_hash: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub git_healed: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub cohesion_hints: Vec<String>,
    pub duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginInstallReport {
    pub target_host: String,
    pub plugin_name: String,
    pub plugin_dir: String,
    pub ah_executable: String,
    pub written_files: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub synced_languages: Vec<String>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Feature 5 (`-n` / `--end`, `-u` / `--undo`) Models
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoundFileEntry {
    pub abs_path: String,
    pub display_path: String,
    /// `"created"`, `"modified"`, or `"deleted"`
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub before_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub after_sha256: Option<String>,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub unified_diff: String,
    pub diff_hunks: Vec<DiffHunk>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoundRecord {
    pub seq: u64,
    pub id: String,
    pub timestamp_unix_ms: u64,
    pub project_root: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub conv_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub conv_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub note: Option<String>,
    pub files_changed: usize,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub files: Vec<RoundFileEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RoundEndReport {
    pub sealed: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub round: Option<RoundRecord>,
    pub total_recorded_rounds: usize,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub formatted_files: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub ruff_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub basedpyright_status: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub git_healed: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub cohesion_hints: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub version_hints: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoundsReport {
    pub max_rounds: usize,
    pub pending_staged_files: usize,
    pub rounds: Vec<RoundRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoReport {
    pub target_round_id: String,
    pub undone_rounds: Vec<String>,
    pub restored_files: Vec<String>,
    pub deleted_files: Vec<String>,
    pub remaining_rounds: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LanguagePackInfo {
    /// Short language pack identifier, e.g. `"py"`
    pub code: String,
    /// Human-readable language name, e.g. `"Python"`
    pub name: String,
    pub version: String,
    pub status: String,
    pub extensions: Vec<String>,
    pub root_markers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub runtime_package: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub annotation_import: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledLanguagesReport {
    pub platform: String,
    pub version: String,
    pub installed_codes: Vec<String>,
    pub languages: Vec<LanguagePackInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LanguageCatalogEntry {
    pub code: String,
    pub name: String,
    pub version: String,
    pub installed: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub installed_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub source: Option<String>,
    pub extensions: Vec<String>,
    pub root_markers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub runtime_package: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub annotation_import: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub detected_interpreters: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub injected_interpreters: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub wheel_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub ruff_bin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub basedpyright_bin: Option<String>,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginCatalogEntry {
    pub host: String,
    pub name: String,
    pub version: String,
    pub installed: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub installed_version: Option<String>,
    pub plugin_dir: String,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub synced_languages: Vec<String>,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtensionsCatalogReport {
    pub platform: String,
    pub version: String,
    pub home_dir: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub github_repo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub install_channel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub homebrew_formula: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub executable: Option<String>,
    pub languages: Vec<LanguageCatalogEntry>,
    pub plugins: Vec<PluginCatalogEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LanguageInstallReport {
    pub code: String,
    pub name: String,
    pub version: String,
    pub pack_dir: String,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub wheel_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub ruff_bin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub basedpyright_bin: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub provisioned_checkers: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub detected_interpreters: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub injected_interpreters: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub synced_plugins: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PurgeReport {
    /// `"language"`, `"plugin"`, or `"full"`
    pub scope: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub target: Option<String>,
    pub daemon_stopped: bool,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub uninjected_interpreters: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub removed_paths: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub cleaned_shell_configs: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub synced_plugins: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub binary_action: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FinalStepReport {
    pub project_root: String,
    pub cycle_number: u32,
    pub file_path: String,
    pub file_index: usize,
    pub total_files: usize,
    pub part_index: usize,
    pub total_parts: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub file_total_lines: usize,
    pub is_file_complete: bool,
    pub is_last_file: bool,
    pub completed_steps: usize,
    pub total_steps: usize,
    pub remaining_files: usize,
    pub remaining_steps: usize,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub restarted_reason: Option<String>,
    pub gate_status: String,
    #[serde(default)]
    pub cache_hits: usize,
    #[serde(default)]
    pub cache_misses: usize,
    #[serde(default)]
    pub scan_duration_ms: u64,
    pub high_token_warning: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlobalStepReport {
    pub project_root: String,
    pub cycle_number: u32,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub goal: Option<String>,
    pub file_path: String,
    pub file_index: usize,
    pub total_files: usize,
    pub part_index: usize,
    pub total_parts: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub file_total_lines: usize,
    pub is_file_complete: bool,
    pub is_last_file: bool,
    pub completed_steps: usize,
    pub total_steps: usize,
    pub remaining_files: usize,
    pub remaining_steps: usize,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub restarted_reason: Option<String>,
    pub sweep_status: String,
    #[serde(default)]
    pub cache_hits: usize,
    #[serde(default)]
    pub cache_misses: usize,
    #[serde(default)]
    pub scan_duration_ms: u64,
    pub high_token_warning: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpgradeReport {
    pub current_version: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub latest_version: Option<String>,
    pub channel: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub github_repo: Option<String>,
    pub executable: String,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub synced_languages: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub synced_plugins: Vec<String>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawImport {
    /// Leading dots count for relative imports (`from .foo import bar` -> level = 1, module = Some("foo")).
    pub level: usize,
    pub module: Option<String>,
    pub symbol: Option<String>,
    pub alias: Option<String>,
    pub line: usize,
    pub type_checking_only: bool,
}

impl ParsedFileData {
    /// Approximate in-memory heap footprint in bytes for LRU cache budget accounting.
    pub fn estimated_heap_bytes(&self) -> usize {
        let mut total = std::mem::size_of::<Self>();
        total += opt_str_bytes(&self.docstring);
        if let Some(exports) = &self.exports_all {
            total += exports.capacity() * std::mem::size_of::<String>();
            total += exports.iter().map(|s| s.capacity()).sum::<usize>();
        }
        total += self.raw_imports.capacity() * std::mem::size_of::<RawImport>();
        for imp in &self.raw_imports {
            total +=
                opt_str_bytes(&imp.module) + opt_str_bytes(&imp.symbol) + opt_str_bytes(&imp.alias);
        }
        total += self.variables.capacity() * std::mem::size_of::<VariableInfo>();
        for v in &self.variables {
            total += var_heap_bytes(v);
        }
        total += self.functions.capacity() * std::mem::size_of::<FunctionInfo>();
        for f in &self.functions {
            total += fn_heap_bytes(f);
        }
        total += self.classes.capacity() * std::mem::size_of::<ClassInfo>();
        for c in &self.classes {
            total += class_heap_bytes(c);
        }
        total += self.script_calls.capacity() * std::mem::size_of::<RawCallSite>();
        for call in &self.script_calls {
            total += call.callee.capacity();
        }
        total += self.script_var_types.capacity() * std::mem::size_of::<(String, String)>();
        for (k, v) in &self.script_var_types {
            total += k.capacity() + v.capacity();
        }
        total += self.function_call_scopes.capacity() * std::mem::size_of::<FunctionCallScope>();
        for sc in &self.function_call_scopes {
            total += sc
                .class_chain
                .iter()
                .map(|s| std::mem::size_of::<String>() + s.capacity())
                .sum::<usize>()
                + sc.func_name.capacity()
                + sc.local_types
                    .iter()
                    .map(|(k, v)| {
                        std::mem::size_of::<(String, String)>() + k.capacity() + v.capacity()
                    })
                    .sum::<usize>()
                + sc.local_defs
                    .iter()
                    .map(|s| std::mem::size_of::<String>() + s.capacity())
                    .sum::<usize>()
                + sc.calls
                    .iter()
                    .map(|c| std::mem::size_of::<RawCallSite>() + c.callee.capacity())
                    .sum::<usize>();
        }
        total
    }
}

fn opt_str_bytes(s: &Option<String>) -> usize {
    s.as_ref().map_or(0, |v| v.capacity())
}

fn var_heap_bytes(v: &VariableInfo) -> usize {
    v.name.capacity()
        + opt_str_bytes(&v.type_annotation)
        + opt_str_bytes(&v.value)
        + opt_str_bytes(&v.comment)
}

fn fn_heap_bytes(f: &FunctionInfo) -> usize {
    f.name.capacity()
        + opt_str_bytes(&f.type_params)
        + f.decorators
            .iter()
            .map(|s| std::mem::size_of::<String>() + s.capacity())
            .sum::<usize>()
        + f.params
            .iter()
            .map(|s| std::mem::size_of::<String>() + s.capacity())
            .sum::<usize>()
        + opt_str_bytes(&f.return_type)
        + f.raises
            .iter()
            .map(|s| std::mem::size_of::<String>() + s.capacity())
            .sum::<usize>()
        + opt_str_bytes(&f.docstring)
}

fn class_heap_bytes(c: &ClassInfo) -> usize {
    c.name.capacity()
        + opt_str_bytes(&c.type_params)
        + c.bases
            .iter()
            .map(|s| std::mem::size_of::<String>() + s.capacity())
            .sum::<usize>()
        + c.decorators
            .iter()
            .map(|s| std::mem::size_of::<String>() + s.capacity())
            .sum::<usize>()
        + opt_str_bytes(&c.docstring)
        + c.class_attributes
            .iter()
            .map(|v| std::mem::size_of::<VariableInfo>() + var_heap_bytes(v))
            .sum::<usize>()
        + c.instance_attributes
            .iter()
            .map(|v| std::mem::size_of::<VariableInfo>() + var_heap_bytes(v))
            .sum::<usize>()
        + c.methods
            .iter()
            .map(|m| std::mem::size_of::<FunctionInfo>() + fn_heap_bytes(m))
            .sum::<usize>()
        + c.nested_classes
            .iter()
            .map(|nc| std::mem::size_of::<ClassInfo>() + class_heap_bytes(nc))
            .sum::<usize>()
}
