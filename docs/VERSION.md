# Version History

[← Back Home](../README.md)

## v0.8.0 ( Current )

- **`MANAGE` Console Full-Stack Self-Upgrade Card & `REINSTALL` Lifecycle Labels**: Added `[1] AUTOHOUSE UPDATE ( ah --upgrade )` to `MON Console -> MANAGE` with on-demand `CHECK & UPGRADE` ( zero background GitHub polling, `< 1s` targeted Homebrew tap Git refresh before `brew upgrade`, automatic offline `.whl` & host-plugin refresh across installed packs and plugins, and explicit `DISK vX.Y.Z · RELOAD MCP` activation telemetry ), renamed post-install action labels on `[2] LANGUAGE SUPPORT PACKS` and `[3] AI HOST PLUGINS` from `SYNC PYTHON` / `SYNC PLUGIN` to `REINSTALL` ( while keeping `INSTALL` when uninstalled ), and hardened standalone `ah -n` `cwd`-fallback `-f` gate verification before quality-gate snapshot refreshes.

## v0.7.9

- **Tap-Qualified Homebrew Self-Upgrade ( `ah --upgrade` )**: Resolved `Formulae found in multiple taps` conflicts when multiple Homebrew taps define `auto-house` by reading `<Cellar>/auto-house/<ver>/INSTALL_RECEIPT.json` ( `source.tap` ) or deriving `<owner>/tap/auto-house` ( e.g. `eba-ai/tap/auto-house` ) during `ah --upgrade`, with automatic bare-formula fallback when custom tap names differ.

## v0.7.8

- **Zero-Ellipsis Folded Symbol Inventory, Exact Line-Span Slicing & Small-Script Auto-Unfold ( `-s` / `ah_see` )**: Removed the 6-symbol `... ( total N defs )` preview cap from `# ... [omitted L...]` banners so 100% of folded definitions are listed with `@start-end` line spans alongside an in-band `# [hint:folded]` drill-down guide, added exact line-range selectors ( `file.py:L90-L130`, `file.py:90-130`, `file.py:L100` ) with `LINE SLICE` badge and `-st` overlap call-tree support, auto-unfolded small scripts ( `<= 80` lines or `< 15` folded lines ) in a single round-trip, and unified `-e` + `-t` + targeted `-s` prompting across MCP schemas, `AGENTS.md` / `SKILL.md`, and `PreToolUse` read-gate notices ( guiding the AI with `ah_see`'s token-efficiency and AST-anchor precision advantages rather than banning terminal usage ).
- **`AH_HOME` Host-Plugin & Shell-RC Isolation Hardening**: Scoped default plugin resolution and `--purge` shell-RC cleanup to honor `AH_HOME`, `AH_RUNTIME_DIR`, `AH_DATA_DIR`, and `AH_PLUGINS_DIR` overrides so isolated test or dev runs never overwrite or delete the host machine's live `~/.gemini/config/plugins/auto-house` bundle or user shell RC files, and added Codex & Antigravity shared conversation history to the bilingual Roadmap.

## v0.7.7

- **Non-Bypassable `<= 60`-Char `# @ah:` Contract Parity**: Removed the `# ah: ignore` length-exemption branch from `# @ah:` legacy comment parsing so zero-dependency `# @ah:` summaries enforce the exact same non-bypassable `<= 60`-char single-line limit as `.whl` `@ah("...")` decorators ( while retaining `# ah: ignore` for PEP 8 naming and indentation overrides ).

## v0.7.6

- **Zero-Read `( mtime, size )` Stat Fast Path & Merkle Call-Graph Cache**: Added `racy-git`-guarded ( `>= 3s` settled timestamp ) metadata short-circuiting in `MemoryCache` and `scanner.rs` so warm `-e` / `-t` / `-s` scans skip `fs::read` and `SHA-256` disk I/O across unchanged files, alongside Merkle tree-digest caching of `ProjectCallGraph` in `daemon.rs`.
- **Two-Tier `.whl` `O(1)` AST Fast Path, `extract_ah_note()` & `# @ah:` Legacy Fallback**: Modules importing `auto_house` run strictly on the `O(1)` direct AST-node fast path ( skipping comment-trivia scanning ) and gain runtime class/function/property reflection via `extract_ah_note()`, while external zero-dependency legacy scripts without `auto_house` automatically fall back to `# @ah: <summary>` comments under the same `<= 60`-char gate.
- **First-Screen 16-Second Animated Workflow Showcase & Tooltip Viewport Clamping**: Added the 100% plugin-authentic Retina vector `@keyframes` live governance demo ( `docs/assets/ui-live-demo.svg` ) to the top of `README.md` and `docs/README_CN.md`, and clamped `#ah-tui-tip` hover panels within `[4px, 100vh - 4px]` ( `max-height: calc(100vh - 8px)` with `0px` pre-measurement reset ) across `mcp_app.html` and `<agent-embed>` `-n End` cards so compact inline iframes never clip bottom tooltip lines.

## v0.7.5

- **EBA AI Organization Migration & Markdown Layout Cleanup**: Migrated canonical GitHub repository, self-upgrade coordinates, Homebrew Tap formula ( `eba-ai/tap/auto-house` ), Windows installer script, and PyPI package URLs to `eba-ai/auto-house`, and removed redundant horizontal dividers above Markdown headings across `README.md` and `docs/*.md`.

## v0.7.4

- **Structured Zero-Argument CLI Overview & Grouped `--help` Layout**: Running bare `ah` now prints a clean, logically grouped command overview ( `AST Inspection & Audit`, `Editing, History & Release`, `Extensions & Distribution`, `Change Modifiers ( -c )`, `Daemon & Runtime` ) with a 4-line `Quick Start` footer instead of a raw `ArgGroup` error wall, and hides internal plumbing flags ( `--hook`, `--daemon` ) from `Usage:`.

## v0.7.3

- **Ubuntu Cloud Cross-Compilation for macOS & PyPI Metadata Refinement**: Switched `apple-darwin` release builds in `release.yml` to `ubuntu-latest` + `cargo-zigbuild` ( eliminating hosted macOS runner queue bottlenecks ), added `cargo-zigbuild` and `Zig` to the `A–Z` Open-Source Acknowledgements wall, and refined the Python `@ah` package summary description for PyPI.

## v0.7.2

- **Goal-Focused Full-Project Sweep ( `ah_global` )**: Added the MCP- & Plugin-exclusive single-goal `ah_global` Subagent sweep and inline `GLB` card, isolated in `global_sweeps.json` so single-objective repository sweeps never lock or unlock `-n` or `-b`, alongside urgent-rescue guidance against running full-project streams during hotfixes.
- **Single-Line Ellipsis & Brutalist TUI Hover Panels**: Added universal single-line `...` truncation with `#ah-tui-tip` zero-delay full-text hover previews across MCP App views and `<agent-embed>` `-n End` cards ( preserving green folded code-frame banners ), plus `2ch` hanging-indent `- ` metadata lists on `MON Console -> HISTORY` rows.
- **State-Lock Concurrency, Windows Cross-Platform & Lifecycle Hardening**: Added cross-process OS file locking ( Unix `flock` / Windows `LockFileEx` ) + atomic `.tmp.<pid>.<nanos>.<seq>` writes across `history.rs` and `final_audit.rs`, retired completed turn gate state on `Stop` allow so subsequent Q&A turns never inherit stale `@ah_round` widget markers, hardened Windows `dev` builds, `cmd.exe` `raw_arg` env-var `--purge` self-delete, and PowerShell 5.1 TLS 1.2 release fetches, added automated `homebrew-tap` formula synchronization in `release.yml`, and added the `78`-icon `A–Z` Open-Source Acknowledgements wall.

## v0.7.1

- **Sequential Full-Project Audit ( `-f` / `ah_final` )**: Added language-agnostic File `1..N` streaming audit backed by the `800 MB` SHA-256 LRU memory cache, `> 20 KB` single-line minified bundle elision ( with 100% raw-byte SHA-256 verification ), single-Subagent zero-trust isolation, and native-edit / Bash disk-diff fallback capture.
- **Modular 3-Layer Architecture**: Decoupled the standalone native Rust base ( `ah` ) from on-demand language support packs ( `ah -l py` ) and IDE host plugins ( `ah -p antigravity` ), with non-disappearing CLI / MCP command discovery and granular or zero-residue `ah --purge`.
- **MON Console & `MANAGE` View**: Added extension version badges, persistent top-flush scrollbar geometry, visibility-aware delta polling ( `0.0%` idle CPU ), and dynamic `AGENTS.md` / `SKILL.md` rule synchronization.

## v0.6.0

- **Two-Step GitHub Build & Release ( `-b` -> `-y` )**: Added cloned-repository remote auto-detection during optional `ah -c init`, PEP 8/440/621 & isolated `ruff` + `basedpyright` failsafe gates, non-mandatory cohesion & version advisories, and Cross-OS ( Linux / macOS / Windows ) shared-FS `.git` auto-healing.

## v0.5.0

- **30-Round Persistent Time Machine ( `-n` / `-u` )**: Added content-addressed SHA-256 file snapshots under `~/.autohouse/history/`, instant round rollback via `ah -u <ID>`, and 2-token `@ah_round` inline TUI diff cards guarded by Antigravity lifecycle hooks.

## v0.1.0 – v0.4.0

- **Core AST & Resident Cache Foundation**: Built the `tree-sitter-python` structural scanner ( `-e` ), global call-topology builder ( `-t` ), folded source inspector ( `-s` ), MRO-aware reference finder ( `-r` ), 8-character head/tail anchor editor ( `-c` ), `<= 60`-char `@ah("...")` runtime package, and SHA-256 resident memory cache daemon.

## Documentation

| Document | Contents |
| :--- | :--- |
| **[CLI & MCP Reference](./CLI_AND_MCP.md)** | 16 CLI + 17 MCP tools, TUI card previews, anchor edits & release flow |
| **[Python [py] Guide](./PYTHON_PACK.md)** | `@ah` runtime, PEP / checker gates, cohesion hints & `.git` auto-heal |
| **[UI Design Spec](./DESIGN.md)** | Brutalist TUI tokens, emblem geometry & optical centering |
