# AutoHouse CLI & MCP 1-to-1 Reference

[← Back Home](../README.md) · **English** · [简体中文](./CLI_AND_MCP_CN.md)

---

Every CLI capability in `ah` ( `16` flags ) has an exact 1-to-1 counterpart in `ah --mcp`, plus `1` MCP- & Plugin-exclusive goal-focused Subagent sweep tool ( `ah_global`, `17` MCP tools total; add `-j` / `--json` to any CLI command for structured JSON ).

> [!NOTE]
> **Non-Disappearing Command Policy**: All **16** CLI flags and **17** MCP tools remain permanently visible in `ah --help` and MCP `tools/list` even before any language pack or plugin is installed. Calling a `[py]`-scoped command without `[py]` installed never crashes or hides — it returns an explicit hint: ``Language support pack `py` ( Python ) is not installed yet ( run `ah -l py` or install `py` in MON Console -> MANAGE first )``.

## 1. Base Platform Tools ( 10 CLI / 11 MCP Tools — Work Without Language Packs or Plugins )

| CLI Command | MCP Tool | UI Surface | Responsibility |
| :--- | :--- | :--- | :--- |
| `ah -f [<PATH>] [--final-reset]` | `ah_final` | Inline `-f` Card | Stream SHA-256-cached sequential full-project audit across any language & lock `-n` / `-b` until `is_last_file: true` |
| *( MCP & Plugin only )* | `ah_global` | Inline `GLB` Card | Stream single-goal Subagent File `1..N` sweep strictly for one target `goal` ( never locks or unlocks `-n` / `-b` ) |
| `ah -n [NOTE]` | `ah_end` / `@ah_round` | `<agent-embed>` `-n` | Seal modification round into 30-round history ( runs quality & Git auto-heal gates when a language pack is active ) |
| `ah -u [<ID>] [--force]` | `ah_undo` | Console `HISTORY` | List latest 30 persistent modification rounds or roll back workspace files to prior to `<ID>` |
| `ah -i` | `ah_installed` | Console `[2]` Pill | Query currently installed language support packs |
| `ah -l [<LANG>] [PY_SCOPE]` | `ah_language` | Console `MANAGE` | List extensions catalog or install/reinstall a language pack, offline wheel & isolated checkers |
| `ah -p [<HOST>]` | `ah_plugin` | Console `MANAGE` | List or install/reinstall an AI host plugin bundle ( e.g. `antigravity` ) |
| `ah --monitor` | `ah_monitor` | Side-Pane `MON` | Output or render live memory daemon, installed packs & 30-round diff history |
| `ah --status` / `-m <MB>` / `--stop` | `ah_daemon` | Console `[1]` Gauge | Query resident SHA-256 cache telemetry, resize memory cap ( default `800 MB` ), or stop daemon ( auto-exits after `45m` idle ) |
| `ah --upgrade` | `ah_upgrade` | Console `MANAGE` | Self-upgrade `ah` via Homebrew or SHA-256-verified GitHub Releases & refresh active packs/plugins |
| `ah --purge [<TARGET>] [-y]` | `ah_purge` | Console `PURGE` | Uninstall one language pack ( `py` ), one plugin ( `antigravity` ), or self-destruct AutoHouse with zero residue |

## 2. Python `[py]` Pack Tools ( 6 Tools — Activated via `ah -l py` )

| CLI Command | MCP Tool | UI Surface | Responsibility |
| :--- | :--- | :--- | :--- |
| `ah -e <PATH>` | `ah_elements` | Inline `-e` Card | Scan packages, categorized imports, variables, classes, methods, `!raises` & `<= 60`-char `@ah` summaries |
| `ah -t <PATH>` | `ah_tree` | Inline `-t` Card | Build cross-module call-flow topology tree with `@ref` deduplication & `↺` cycle markers |
| `ah -s / -sa / -st / -sat` | `ah_see` | Inline `-s` Card | Inspect symbol / `file.py:L10-L60` line-span slices, child-folded logic islands ( listing 100% of folded defs with `@start-end`; scripts `<= 80` lines auto-unfold ), or full source ( `-a` ), optionally with pruned call tree ( `-t` ) |
| `ah -r <SYM> <PATH>` | `ah_refs` | Inline `-r` Card | Locate exact AST lexical & MRO symbol references ( zero string/comment false positives ) |
| `ah -c init\|pkg\|script\|add\|edit` | `ah_change` | Inline `-c` Diff | Optional cloned-repo `init`, `pkg`, `script`, sibling-clustered `add` & 8-char anchor-verified `edit` |
| `ah -b [--check-only]` / `ah -y` | `ah_build` | Inline `-b` Pipeline | Format PEP 8 spacing, run static + `ruff` / `basedpyright` gates, build `dist/` & two-step GitHub release |

## 3. Visual Inline Telemetry Cards ( Antigravity Plugin )

### `-e Elements` & `-t Tree`
![Elements and Call Tree Cards](./assets/ui-elements-tree.svg)

### `-c Change` Scoped Diff & `-n End` Round Summary
![Scoped Change Diff and Round End Summary](./assets/ui-change-end.svg)

### `-b Build` Four-Stage Gate & Two-Step Release
![AST Formatting and Build Gate](./assets/ui-build-gate.svg)

## 4. Command Recipes

### Optional Cloned-GitHub Project Initialization & Scoped Edits ( Requires `[py]` )

```bash
# Optional: initialize inside an empty cloned GitHub repo ( auto-populates [project.urls] from git remote )
ah -c init ./my-service --author-name "Jane Doe" --author-email "jane@example.com" --summary "Core settlement API"

# Create package + module from stdin Heredoc
ah -c pkg my_service/ledger ./my-service --summary "Ledger domain package"
ah -c script my_service/ledger/wallet.py ./my-service --summary "Wallet settlement operations" <<'EOF'
@ah("Open initialized wallet record")
def wallet_open(uid: int) -> dict[str, int]:
    return {"uid": uid, "balance": 0}
EOF

# Cluster sibling function right after `wallet_open`, then apply an 8-char anchor-verified edit
ah -c add wallet_open ./my-service <<'EOF'
@ah("Credit positive amount into wallet")
def wallet_credit(wallet: dict[str, int], cents: int) -> int:
    wallet["balance"] += cents
    return wallet["balance"]
EOF

ah -c edit wallet_credit ./my-service --lines 13-14 --head 'wallet["' --tail 'alance"]' <<'EOF'
    if cents <= 0:
        raise ValueError("cents must be positive")
    wallet["balance"] += cents
    return wallet["balance"]
EOF
```

### Language-Agnostic Sequential Full-Project Audit Loop ( `-f` )

```bash
# Streams every readable project file in 780-line / 40 KB SHA-256-cached slices.
# Locks `-n` and `-b` until `is_last_file: true` is reached with zero subsequent modifications.
ah -f ./any-project
ah -f --final-reset ./any-project
```

> [!TIP]
> - **Expiring Weekly Quota?** When your Weekly Usage limit is about to reset with plenty of quota remaining, run `-f` / `ah_final` to turn unused tokens into a full-project File `1..N` deep audit.
> - **Urgent Rescue / Hotfix?** Do **not** invoke `-f` / `ah_final` or `ah_global` during urgent troubleshooting or hotfixes ( sequential File `1..N` streaming is significantly more time-consuming — stick to sub-millisecond `-e` / `-t` / `-s` / `-r` / `-c` ).

### Two-Step GitHub Build & Push ( `-b` -> `-y` )

```bash
ah -b --check-only ./my-service   # Static PEP / @ah / ruff / basedpyright gate check only
ah -b ./my-service                # Step 1: verify version > HEAD, build dist/, heal .git & stage git add -A
ah -y ./my-service                # Step 2: commit "Upgrade to <version>" and git push
```

### Targeted or Complete Zero-Residue Purge ( `--purge` )

> [!WARNING]
> `--purge` intentionally has **no** short flag ( `-p` belongs exclusively to `--plugin` ).

```bash
ah --purge py            # Remove [py] pack, isolated checkers & injected wheel; strip [py] rules from plugins
ah --purge antigravity   # Remove Antigravity plugin bundle only ( keeps language packs & 30-round history )
ah --purge -y            # Full self-destruct: stop daemon, remove packs/plugins/PATH/~/.autohouse & unlink ah
```

## Documentation

| Document | Contents |
| :--- | :--- |
| **[Python [py] Guide](./PYTHON_PACK.md)** | `@ah` runtime, PEP / checker gates, cohesion hints & `.git` auto-heal |
| **[UI Design Spec](./DESIGN.md)** | Brutalist TUI tokens, emblem geometry & optical centering |
| **[VERSION.md](./VERSION.md)** | Release history and architectural milestones |
