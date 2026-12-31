# Python `[py]` Language Pack & Runtime Guide

[← Back Home](../README.md) · **English** · [简体中文](./PYTHON_PACK_CN.md)

---

Installing the `[py]` support pack ( `ah -l py` ) activates AutoHouse's `tree-sitter-python` AST engine, offline `@ah` annotation wheel, and isolated `ruff` + `basedpyright` failsafe checkers.

## 1. Strict Managed-Project Scope Isolation

- **Root Markers**: A directory is treated as a managed Python project **only** when it ( or an ancestor up to `.git` ) contains `pyproject.toml`, `setup.py`, `setup.cfg`, `requirements.txt`, or `Pipfile` ( or when scaffolding via `ah -c init` ).
- **Zero Impact Elsewhere**: Non-Python repositories ( Rust, TypeScript, Go, C++, static sites ) and standalone scratch scripts outside Python project roots have **zero** scan or edit restrictions.
- **Per-Round Context & Source-Read Rule ( With Antigravity Plugin )**: Inside a managed Python project, the AI pairs `ah_elements` ( `-e` ) and `ah_tree` ( `-t` ) once per modification turn ( and before code-reading / debugging turns ) with targeted `ah_see` ( `-s` ) on specific symbols or `file.py:L10-L60` line spans ( scripts `<= 80` lines auto-return full source, folded banners list 100% of child defs with `@start-end` line spans, `-sa` returns full source, blind full-file `read_file` is blocked, and `ah_see` is recommended over raw terminal reads for lower token cost and exact AST / anchor precision ), modifies `.py` / `.pyi` files exclusively via `ah_change` ( `-c` ), and may read or edit auxiliary config/doc files ( `pyproject.toml`, `.env`, `README.md` ) freely afterward.

## 2. Offline `@ah("...")` Runtime Package & Isolated Checkers

Running `ah -l py [<PROJECT_OR_PYTHON_PATH>]` provisions two local assets under `~/.autohouse/packs/py/`:

1. **First-Class Runtime Wheel ( `auto-house` via Offline `.whl` or `pip` — Recommended `O(1)` AST Fast Path )**: `ah -l py` automatically injects the embedded wheel offline ( zero PyPI network call required ) into detected `.venv` / `VIRTUAL_ENV` / user Python environments, and standalone Python / CI environments can install the same pure-annotation package via `pip install auto-house`. Files importing `auto_house` run strictly on AutoHouse's **Tier-1 `O(1)` direct AST-child fast path** ( skipping full-file comment-trivia line scanning ), gain `basedpyright` / `mypy` type safety across nested `Annotated[T, ah("...")]` hints, enforce `<= 60`-char validation at `pytest` import time even without the `ah` CLI, and expose zero-overhead runtime reflection via `extract_ah_note(obj)` and `extract_field_ah_notes(cls)`:

```python
from typing import Annotated, ClassVar, Final
from auto_house import ah, extract_ah_note, extract_field_ah_notes

ah("Core multi-currency settlement module")  # Single-line, <= 60 Unicode characters

MAX_RETRY: Annotated[int, ah("Maximum gateway retry attempts")] = 3


@ah("Verify signature and settle transfer")
class SettlementConfig:
    timeout_ms: Final[Annotated[int, ah("Hard RPC timeout in milliseconds")]] = 3000
    region: ClassVar[Annotated[str, ah("Primary settlement region code")]] = "us-east"
    backup_url: Annotated[str, ah("Optional failover endpoint")] | None = None
```

   - **Zero-Dependency Legacy Fallback ( `# @ah: <summary>` )**: Only for external or legacy team repositories where adding `auto-house` is restricted, files without `import auto_house` automatically fall back to a secondary `# @ah: <summary>` comment-line pass ( supporting top-of-file module headers, lines immediately preceding `class` / `def`, and inline variable comments, subject to the same `<= 60`-char single-line gate ).

2. **Isolated Failsafe Checkers ( `~/.autohouse/packs/py/tools/` )**: Provisions `ruff` and `basedpyright` inside a private AutoHouse virtual environment so project and system Python environments stay completely unpolluted.

## 3. Coding Governance, Heuristic Advisories & Escape Hatches

- **Hard Quality Gates ( Enforced on `-c`, `-n`, and `-b` )**:
  - PEP 8 naming ( `CapWords` `N801` classes, `snake_case` `N802` functions/methods ), 4-space indentation ( tabs rejected ), automatic `2` / `1` blank-line normalization, PEP 440/621 `pyproject.toml` validation, single-line `<= 60`-char `@ah("...")`, plus `ruff` and `basedpyright`.
- **Non-Mandatory Cohesion & Version Advisories ( Emitted on `-n` and `-b` )**:
  - Checks partial symbol naming overlap, cross-script dispersion, physical adjacency within the same module, whether higher-frequency shared domain tokens sit at the leading prefix ( e.g. `wallet_open` followed immediately by `wallet_credit` ), internal statement-level logic overlap that could be merged, and whether version metadata ( `pyproject.toml`, `VERSION.md`, `<pkg>/__init__.py` `__version__` ) warrants a bump.
  - Because static heuristics may misidentify edge cases, all overlap and version hints are explicitly **non-mandatory advisories** evaluated autonomously by the AI.
- **Respected Inline Escape Hatches**:
  - Intentional static overrides ( `# noqa: ...`, `# pyright: ignore[...]`, `# type: ignore[...]`, `# ah: ignore` ) are honored across AutoHouse's AST validator, `ruff`, and `basedpyright`.

## 4. Self-Contained Storage & Cross-OS Shared-FS Git Auto-Heal

```text
~/.autohouse/
├── bin/ah                          # Native standalone binary
├── runtime/                        # Unix socket / 128-bit token TCP endpoint, PID, config & turn gates
├── history/                        # 30-round journal, SHA-256 file blobs, -f snapshots & pending release
└── packs/py/                       # pack.json, embedded auto_house-*.whl & isolated ruff / basedpyright venv
```

Before every Round End ( `-n` ) and Build ( `-b` / `-y` ), AutoHouse automatically heals Linux / macOS / Windows shared-mount ( SMB / NFS / WSL ) `.git/` hazards: removes `._*`, `.DS_Store`, `Thumbs.db`, `Desktop.ini`, and `:Zone.Identifier` metadata ghosts inside `.git/`, clears stale `.git/**/*.lock` files after age/stability probing, sets `core.trustctime=false`, and non-destructively rebuilds wedged `.git/index` state via `git reset --mixed HEAD` while preserving 100% of working-tree edits.

## Documentation

| Document | Contents |
| :--- | :--- |
| **[CLI & MCP Reference](./CLI_AND_MCP.md)** | 16 CLI + 17 MCP tools, TUI card previews, anchor edits & release flow |
| **[UI Design Spec](./DESIGN.md)** | Brutalist TUI tokens, emblem geometry & optical centering |
| **[VERSION.md](./VERSION.md)** | Release history and architectural milestones |
