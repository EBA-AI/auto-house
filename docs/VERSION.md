# Version History

[← Back Home](../README.md)

---

## v0.7.1 ( Current )

- **Sequential Full-Project Audit Loop ( `-f` / `ah_final` )**: Added language-agnostic File `1..N` streaming audit backed by the `800 MB` SHA-256 LRU memory cache, `> 20 KB` single-line minified bundle elision ( with 100% raw-byte SHA-256 verification ), single-Subagent zero-trust isolation, and native-edit / Bash disk-diff fallback capture.
- **Modular 3-Layer Architecture**: Decoupled the standalone native Rust base ( `ah` ) from on-demand language support packs ( `ah -l py` ) and IDE host plugins ( `ah -p antigravity` ), with non-disappearing CLI / MCP command discovery and granular or zero-residue `ah --purge`.
- **MON Console & `MANAGE` View**: Added extension version badges, persistent top-flush scrollbar geometry, visibility-aware delta polling ( `0.0%` idle CPU ), and dynamic `AGENTS.md` / `SKILL.md` rule synchronization.

## v0.6.0

- **Two-Step GitHub Build & Release ( `-b` -> `-y` )**: Added cloned-repository remote auto-detection during optional `ah -c init`, PEP 8/440/621 & isolated `ruff` + `basedpyright` failsafe gates, non-mandatory cohesion & version advisories, and Cross-OS ( Linux / macOS / Windows ) shared-FS `.git` auto-healing.

## v0.5.0

- **30-Round Persistent Time Machine ( `-n` / `-u` )**: Added content-addressed SHA-256 file snapshots under `~/.autohouse/history/`, instant round rollback via `ah -u <ID>`, and 2-token `@ah_round` inline TUI diff cards guarded by Antigravity lifecycle hooks.

## v0.1.0 – v0.4.0

- **Core AST & Resident Cache Foundation**: Built the `tree-sitter-python` structural scanner ( `-e` ), global call-topology builder ( `-t` ), folded source inspector ( `-s` ), MRO-aware reference finder ( `-r` ), 8-character head/tail anchor editor ( `-c` ), `<= 60`-char `@ah("...")` runtime package, and SHA-256 resident memory cache daemon.

---

## Documentation

| Document | Contents |
| :--- | :--- |
| **[CLI & MCP Reference](./CLI_AND_MCP.md)** | 16-tool matrix, TUI card previews, anchor edits & release flow |
| **[Python [py] Guide](./PYTHON_PACK.md)** | `@ah` runtime, PEP / checker gates, cohesion hints & `.git` auto-heal |
| **[UI Design Spec](./DESIGN.md)** | Brutalist TUI tokens, emblem geometry & optical centering |
