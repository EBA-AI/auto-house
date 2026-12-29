![AUTO HOUSE ( ah )](./docs/assets/hero-banner.svg)

<!-- Once <owner>/auto-house and PyPI auto-house are published, swap the first three badge URLs to live endpoints:
https://github.com/<owner>/auto-house/actions/workflows/release.yml/badge.svg
https://img.shields.io/github/v/release/<owner>/auto-house
https://img.shields.io/pypi/v/auto-house
-->

<div align="center">

[![Build](https://img.shields.io/badge/build-passing-2ea44f?logo=github)](./.github/workflows/release.yml)
[![Release](https://img.shields.io/badge/release-v0.7.1-0969da)](./docs/VERSION.md)
[![PyPI](https://img.shields.io/badge/pypi-v0.7.1-0969da)](./docs/PYTHON_PACK.md)
[![CLI & MCP](https://img.shields.io/badge/CLI_%26_MCP-16_tools_1%3A1-2ea44f)](./docs/CLI_AND_MCP.md)
[![License: MITNC-1.1](https://img.shields.io/badge/License-MITNC--1.1-red.svg)](./LICENSE)

**English** · [简体中文](./docs/README_CN.md)

</div>

---

**AutoHouse ( `ah` )** delivers `< 1ms` AST global vision ( mandatory ), anchor-locked edits, and a 30-round persistent time machine so AI agents govern complex codebases with precision.

## Contents

- [Highlights](#highlights)
- [Architecture](#architecture)
- [Modular Layers](#modular-layers)
- [Quick Start](#quick-start)
- [Roadmap](#roadmap)
- [Documentation](#documentation)
- [Authors](#authors)
- [License](#license)

---

## Highlights

- **`< 1ms` AST Vision**: Uses memory-cached AST structure & call trees on every turn ( `-e` / `-t` / `-s` ) to stop blind token burn.
- **Anchor-Locked Edits**: Enforces AST scope, 8-char anchors & static gates before disk writes ( `-c` ).
- **Zero-Trust Full Audit**: Isolated Subagent streams File `1..N` ( `-f` ); any edit forces a fresh pass.
- **30-Round Time Machine**: Instant `ah -u <ID>` rollback plus cross-OS shared-FS `.git` auto-heal.
- **Standalone & Zero-Residue**: Zero runtime dependencies; modular packs & clean `ah --purge` uninstall.

![MON Console and MANAGE View](./docs/assets/ui-console-pair.svg)

---

## Architecture

```mermaid
flowchart LR
    subgraph S1["1. Entry & Host Gates"]
        CLI["Terminal CLI ( 16 Flags )"]
        AGY["Antigravity 4 Hooks + MON Pane"]
        MCP["stdio MCP ( ah --mcp 1:1 )"]
    end

    subgraph S2["2. IPC & Resident Daemon"]
        DMN["Auth IPC + 800 MB SHA-256 Cache"]
        MGR["Ext Engine ( -i/-l/-p/--upgrade/--purge )"]
    end

    subgraph S3["3. Core Base & [py] AST"]
        FIN["-f Subagent Audit + Bash Diff Catch"]
        TM["30-Round Blobs + Shared-FS .git Heal"]
        AST["[py] AST / Tree / Fold / MRO ( -e/-t/-s/-r )"]
        CHG["[py] Repo init + Clustered add + Anchor edit"]
    end

    subgraph S4["4. Gates, Rollback & Runtime"]
        OUT["2-Token @ah_round Card + ah -u ID Rollback"]
        GAT["[py] PEP + @ah<=60 + ruff / basedpyright"]
        REL["[py] Cohesion Hints + -b/-y + Offline / pip @ah"]
    end

    CLI & AGY & MCP --> DMN
    CLI & AGY --> MGR
    DMN --> FIN & TM & AST & CHG
    FIN & TM --> OUT
    AST & CHG --> GAT
    TM & MGR --> REL
```

---

## Modular Layers

Unmanaged directories always have **zero** scan or edit restrictions.

| Layer | Install | Core Scope | When Not Installed |
| :--- | :--- | :--- | :--- |
| **Base** `ah` | `brew` / `install.ps1` | `-f` audit, SHA-256 cache, 30-round rollback ( `-n` / `-u` ), `--mcp` & manager | Active out of the box ( `10` core tools ready ) |
| **Python Pack** `[py]` | `ah -l py` | Python AST & call tree ( `-e/-t/-s/-r` ), anchor edits ( `-c` ), PEP/checker gates & release ( `-b/-y` ) | Tools stay visible; invoking prints `ah -l py` hint |
| **Host Plugin** `antigravity` | `ah -p antigravity` | 4 turn-gate hooks, inline TUI cards, `MON Console` & dynamic rule sync | All `16` CLI & `--mcp` tools work normally without IDE UI |

---

## Quick Start

### 1. Install Base

```bash
# macOS & Linux ( Homebrew )
brew install <owner>/tap/auto-house
```

```powershell
# Windows ( PowerShell 5.1+ / pwsh )
powershell -ExecutionPolicy ByPass -c "irm https://raw.githubusercontent.com/<owner>/auto-house/main/scripts/install.ps1 | iex"
```

### 2. Optional Pack, PyPI Runtime & Plugin

```bash
ah -l py                # Enable [py] pack ( injects @ah wheel offline + isolated ruff / basedpyright )
pip install auto-house  # Or install the pure @ah("...") annotation package directly via pip
ah -p antigravity       # Mount Antigravity MCP config, turn-gate hooks & MON Console
```

### 3. Essential Commands

```bash
ah -e ./my-service && ah -t ./my-service     # Global AST structure + call topology ( [py] )
ah -st OrderService.submit ./my-service      # Folded source + pruned call tree ( [py] )
ah -f ./any-project                          # Sequential full-project audit step ( any language )
ah -n "Refactor settlement fee guard"        # Run gates & seal 30-round rollback snapshot
ah -u                                        # List 30 rounds ( roll back via `ah -u <ID>` )
ah --purge                                   # Granular `ah --purge py|antigravity` or full self-destruct
```

> [!TIP]
> **Expiring Weekly Quota?** When your Weekly Usage limit is about to reset with plenty of quota remaining, run `-f` / `ah_final` to turn unused tokens into a full-project File `1..N` deep audit.

---

## Roadmap

- [ ] **Codex Host Support**: Host plugin integration & turn-gate hooks for Codex.
- [ ] **JS / TS Language Pack**: AST structural vision, call-flow topology & anchor-locked edits for JavaScript / TypeScript.

---

## Documentation

| Document | Contents |
| :--- | :--- |
| **[CLI & MCP Reference](./docs/CLI_AND_MCP.md)** | 16-tool matrix, TUI card previews, anchor edits & release flow |
| **[Python [py] Guide](./docs/PYTHON_PACK.md)** | `@ah` runtime, PEP / checker gates, cohesion hints & `.git` auto-heal |
| **[UI Design Spec](./docs/DESIGN.md)** | Brutalist TUI tokens, emblem geometry & optical centering |
| **[VERSION.md](./docs/VERSION.md)** | Release history and architectural milestones |

---

## Authors

[youba](mailto:youba@ebaai.win) & [Gemini Carbon](https://antigravity.google/blog/gemini-4-carbon-in-google-antigravity/)

---

## License

Released under the **[MIT + No Capture License ( `MITNC-1.1` )](./LICENSE)** — © 2026 EBA AI.
