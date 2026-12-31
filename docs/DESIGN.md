# AutoHouse ( `ah` ) UI Design Specification

[← Back Home](../README.md)

---

`AutoHouse` adopts a **Brutalist TUI-Editorial** visual system engineered for high-density AI-autonomous IDE cards and persistent side-pane telemetry consoles.

## 1. Brand Emblem ( `AutoHouse / a` )

- **Geometry**: `256×256` square canvas ( `0px` outer radius, zero tail dot ) featuring the modular **45°-chamfered geometric lowercase `a`** ( `174×126` glyph centered with exact `41px` left/right and `65px` top/bottom margins, `24×24` 45° corner cuts, and `90×24` rectangular inner counter ).
- **Color & Structure**:
  - Pure monochrome white slab `#fafafa` ( borderless `0px` tile in dark mode; `1px` `--oc-border` hairline in light mode so edges stay crisp against `#f5f5f5` ).
  - High-contrast carbon ink `#0c0c0c` glyph ( `M59 65H191L215 89V191H65L41 167V137L65 113H173V89H59V65ZM83 137V161H173V137H83Z`, `fill-rule="evenodd"` ), omitting `crispEdges` so the three 45° diagonal chamfers render smoothly at all sizes.
- **Scaling & Optical Header Axis**: Rendered at `256×256` in the generated plugin bundle `assets/logo.svg` and `18×18` in every MCP App header bar on a strict `18px` horizontal axis alongside the `18px` CLI flag badge, unified single-baseline `Mode · Title` heading, and `18px` right-hand CLI command readout.

## 2. Core Principles

1. **AI-Autonomous Read-Only Telemetry**: All panels are pure high-density read-only telemetry views ( `max-height: 320px` scroll-bounded code, element, tree, audit, and diff frames ). No `"Open in Editor"` jump buttons are rendered anywhere in `-e`, `-t`, `-s`, `-r`, `-f`, `GLB`, `-c`, or `-b` so human review friction stays minimal while the AI manages code end-to-end.
2. **Strict `0px` Geometry & `1px` Hairline Grids**: Cards, badges, tables, code frames, and round accordions use `border-radius: 0` with zero blur or glow shadows. Multi-cell metric strips collapse shared internal borders via `gap: 1px; background: var(--oc-border)`.
3. **Cross-Platform Live-DOM Baseline Optical Centering**: All `18px` header text slots use full `18px` line-boxes ( avoiding `line-height: 1` upward bias and `g / j / p / q / y` descender clipping ) paired with a runtime `0×0` live-DOM baseline probe + `CanvasRenderingContext2D.measureText()` ( exact badge glyph ink bounds for `.ah-flag`, and `"HX"` cap-height spine for `Mode · Title` headings and `.ah-cli` readouts, re-evaluated after host webfont injection and `ResizeObserver` ) so header glyphs align to `0.00px` optical center across macOS, Windows, and Linux.
4. **Monochrome Canvas + Fluorescent Green Punctuation**: 95% of surface area stays on an 11-step neutral grey scale. Color appears strictly as functional telemetry:
   - Fluorescent Phosphor Green ( `--oc-link` `#00ff66` dark / `#00a843` light text & `#00e868` badge fill, paired with `#0c0c0c` ink `--oc-on-link` on solid badges ): active CLI flag square, `2px` left TUI rail, pixel-wave progress blocks, and segmented memory gauge.
   - Emerald ( `--oc-ok` ): AST/`@ah` pass badges, `# @ah` summaries, and Diff `+` additions.
   - Ice Cyan ( `--oc-cyan` ): `[entry]` call-tree entrypoints and `[mod]` headers.
   - Amber ( `--oc-warn` ): `[script]` tags, `★` focus markers, `var`/`attr` declarations, and `[write]`/`[raise]` reference kinds.
   - Crimson ( `--oc-err` ): gate blocks, `!raises`, `↺` cycle markers, and Diff `-` deletions.
5. **Pure-English Monospace Typography & Editorial Parenthesis Rule**:
   - All CLI diagnostics, MCP instructions, plugin lifecycle hooks, MCP App cards, and `<agent-embed>` round widgets use pure-English monospace typography so every glyph shares a uniform OpenType metric spine with zero cross-script baseline drift.
   - Every half-width `( a )` and full-width `（ a ）` parenthesis across UI copy, CLI `--help`, MCP schemas, `README.md`, `docs/*.md`, SVG previews, and plugin manifests/prompts MUST carry one inner space on both sides ( code syntax, CSS/JS functions, Markdown link targets, and legal `LICENSE` text excluded ).

## 3. Color Tokens ( `Dark` / `Light` )

| Token | Dark ( `:root` ) | Light ( `[data-theme="light"]` ) | Usage |
| :--- | :---: | :---: | :--- |
| `--oc-bg` | `#0c0c0c` | `#fbfbfb` | Code/diff canvas, metric cell ground |
| `--oc-surface` | `#161616` | `#ffffff` | Card body surface |
| `--oc-weak` | `#1a1a1a` | `#f5f5f5` | Halftone header band, TUI command & round header |
| `--oc-weaker` | `#242424` | `#eeeeee` | Neutral tags, unlit memory gauge segments |
| `--oc-border` | `#2e2e2e` | `#e0e0e0` | Primary `1px` structural grid & dividers |
| `--oc-border-strong` | `#4b4b4b` | `#d2d2d2` | Emphasized status borders |
| `--oc-faint` | `#6a6a6a` | `#888888` | Line-number gutters, separators |
| `--oc-muted` | `#8f8f8f` | `#6b6b6b` | `[1]` bracketed metric labels, secondary metadata |
| `--oc-text` | `#aeaeae` | `#5c5c5c` | Default body & code context text |
| `--oc-strong` | `#fafafa` | `#161616` | Primary titles, metric values, active round IDs |
| `--oc-inv` | `#0c0c0c` | `#ffffff` | Inverted foreground token |
| `--oc-link` | `#00ff66` | `#00a843` | Fluorescent green primary accent, `2px` TUI rail, pixel wave |
| `--oc-flag-bg` | `#00ff66` | `#00e868` | Solid fluorescent green CLI flag square fill |
| `--oc-on-link` | `#0c0c0c` | `#0c0c0c` | High-contrast ink foreground on solid fluorescent green |
| `--oc-cyan` | `#38bdf8` | `#0284c7` | `[entry]` call-tree node & `[mod]` header tag |
| `--oc-ok` | `#54d483` | `#239f50` | Gate pass, Diff `+` ( `12%` mixed row tint ) |
| `--oc-warn` | `#f4b434` | `#eb980a` | Script roots, `★` focus node, `var`/`attr` |
| `--oc-err` | `#ed5a5a` | `#db2424` | Gate block, `↺` cycle, Diff `-` ( `12%` mixed row tint ) |

## 4. Typography & IDE Density Scale

- **Font Stack**: `"Geist Mono", "JetBrains Mono", "SFMono-Regular", Menlo, Monaco, Consolas, ui-monospace, monospace` ( `font-variant-numeric: tabular-nums` )
- **Type Scale**:
  - `10px`: Bracketed metric headers ( `[1] PKGS` ), reference kind tags ( `[call]` ), round status badges.
  - `10.5px–11px`: `18px`-locked CLI flags, CLI command readouts, line gutters ( `38px–44px` fixed width ), timestamps.
  - `11.5px–12px`: Card titles, `-e` element outlines, `-t` AST call trees, `-s` source slices, and `-c` dual-column Unified Diffs ( `line-height: 1.5` ).
  - `13.5px`: Tabular metric counters ( `font-weight: 700`, `letter-spacing: -0.02em` ).

## 5. Signature Views & Motion

- **Sticky Console Header, Persistent Right Scrollbar & 30-Round Accordion ( `ah_monitor` )**:
  - The top `MON Console` header bar uses `position: sticky; top: 0` so it stays pinned while scrolling, pairs the root platform version badge ( e.g. `v0.8.0` ) right beside a uniform-width ( `71px` ) `MANAGE →` / `← MONITOR` secondary-view toggle on the `18px` right-hand header axis ( `6px` gap, zero horizontal badge drift across view switches ), and enforces a permanent `8px` right scrollbar track and thumb ( `overflow-y: scroll; scrollbar-gutter: stable` with `min-height: calc(100vh + 1px)` on `body` ) across both primary and secondary views so expanding rounds or switching views never hides the scrollbar thumb or shifts horizontal layout.
  - Below `[1] SHA-256 RESIDENT MEMORY DAEMON` ( 16 discrete gauge blocks ) and `[2] INSTALLED LANGUAGE PACKS` ( displaying active language pack pills such as `py` alongside `ah -i`, or `NONE` when zero packs are installed; shown strictly inside the plugin console and never inside conversation-stream tool cards ), `[3] ROUND MODIFICATION HISTORY ( MAX 30 )` lists up to 30 persistent modification rounds on a single non-wrapping row with Round ID ( e.g. `r12-8f3a1c` ), source conversation pill, file count + project/note summary ( truncated via `...` ), right-pinned compact timestamp, and `+added / -removed` stats. All rounds ( including `LATEST` ) are collapsed by default until clicked; clicking any Round ID badge in the row header copies the ID directly to the clipboard without toggling the accordion.
  - **Manage Secondary View ( `MANAGE` )**: Inside `MON Console`, clicking `MANAGE →` opens the management view exposing `[1] AUTOHOUSE UPDATE` ( displaying active release channel `Homebrew` / `Standalone`, binary path, version badge `ACTIVE` / `UP TO DATE` / `DISK vX.Y.Z · RELOAD MCP`, and an on-demand `CHECK & UPGRADE` trigger that performs zero background network polling until clicked, upgrades `ah`, and automatically refreshes all installed language packs and host plugins ), `[2] LANGUAGE SUPPORT PACKS` ( independent pack version, detected Python interpreter paths, one-click `INSTALL` when uninstalled or `REINSTALL` offline `.whl` injection when installed, and two-step confirmed `PURGE` ), and `[3] AI HOST PLUGINS` ( installed plugin version, synced language rules, one-click `INSTALL` when uninstalled or `REINSTALL` when installed, and two-step confirmed `PURGE` ).
- **Single-Line Ellipsis & Brutalist TUI Hover Tooltips ( `#ah-tui-tip` )**:
  - Single-row headers, CLI readouts, metric cells, sub-headers, reference rows, `HIGH TOKEN` rows, `GLB` `GOAL` rows ( rendered in non-bold `font-weight: 400` `.mon-goal` to minimize visual noise ), `MANAGE` metadata paths, `HISTORY` rows, and `-n End` `<agent-embed>` headers stay strictly on one line with `...` ( `white-space: nowrap; overflow: hidden; text-overflow: ellipsis` ) and reveal their full untruncated content ( including paths pre-shortened via `…/` ) on zero-delay hover inside `#ah-tui-tip` ( `background: var(--oc-bg)`, `border-radius: 0`, `1px solid var(--oc-border-strong)`, `border-left: 2px solid var(--oc-link)`, clamped within `[4px, 100vh - 4px]` with `max-height: calc(100vh - 8px)` and `0px` pre-measurement reset so compact inline iframes never clip bottom tooltip lines ).
  - Exclusively on `MON Console -> HISTORY` rows, `#ah-tui-tip` formats `.ah-tip-hd` as a vertical `- ` list with `2ch` hanging indentation ( `- <round_id>`, `- <file_count>`, `- <full_project_path>`, `- <MM-DD HH:MM:SS>` without `·` separators ) above any optional round note; all other tooltips use concise single-line context headers ( `GOAL`, `HIGH TOKEN`, `COMMAND`, `FILE`, `NOTE`, `SOURCE`, etc. ).
  - Green code-frame fold/omission banners inside `.code-box` ( `.omit-ln` `# ... [omitted L...]` listing 100% of folded symbols with `@start-end` line spans and zero `...` symbol-count truncation, `.tree-ln.muted` truncation notices in `-e`, `-t`, `-f`, and `GLB`, plus `LINE SLICE` target badges for `file.py:L<start>-L<end>` slices in `-s` ) are structural code-fold markers and are intentionally excluded from single-line hover ellipsis conversion.
- **Full Element Outline Frame ( `ah_elements` / `-e` )**: Renders all scanned `[pkg]`, `[mod]`, imports, module variables, functions, classes, attributes, methods, `!raises`, and `<= 60`-char `@ah` summaries inside a `max-height: 320px` syntax-colored terminal frame.
- **TUI Executing Block ( `ontoolinput` )**: Left `2px solid var(--oc-link)` terminal rail, `$ ah ...` prompt with a `7×13px` blinking solid block cursor ( `█` ), and an 8-cell fluorescent green pixel-wave indicator.
- **Expanded `<agent-embed>` End-of-Turn Widget ( `-n End`, `@ah_round` + `PreToolUse` Overwrite + `Stop` Guard )**: At the end of a modification turn in Antigravity, the AI emits a 2-token `"@ah_round"` placeholder via `write_file`; AutoHouse's `PreToolUse` hook automatically seals the round and overwrites `Content` with a native `<agent-embed>` `-n End` HTML card ( expanded by default to display per-file Red/Green Unified Diffs under `6px × 9px` padded, `2px` status-railed `.rf-hdr` file headers matching `MON Console` `.round-file-hdr` inside a `max-height: 320px` scroll-bounded frame ), guarded by the `Stop` hook so it is never forgotten.
- **First-Screen 16-Second Live Governance Loop Showcase ( `docs/assets/ui-live-demo.svg` )**: Self-contained Retina vector CSS `@keyframes` showcase rendered at `1080×416` with `0px` corners, a 4-cell top stage stepper + `2px` `--oc-link` sweeping timeline rail, cycling through 100% authentic live plugin views ( `[01] GUARDRAIL INTERCEPTED` -> `[02] < 1ms AST + CALL TREE` -> `[03] ANCHOR-VERIFIED DIFF` -> `[04] 2-TOKEN SEAL & UNDO` ) while honoring `prefers-reduced-motion: reduce`.

## Documentation

| Document | Contents |
| :--- | :--- |
| **[CLI & MCP Reference](./CLI_AND_MCP.md)** | 16 CLI + 17 MCP tools, TUI card previews, anchor edits & release flow |
| **[Python [py] Guide](./PYTHON_PACK.md)** | `@ah` runtime, PEP / checker gates, cohesion hints & `.git` auto-heal |
| **[VERSION.md](./VERSION.md)** | Release history and architectural milestones |
