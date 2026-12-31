![AUTO HOUSE ( ah )](./docs/assets/hero-banner.svg)

<div align="center">

[![Build](https://github.com/eba-ai/auto-house/actions/workflows/release.yml/badge.svg)](https://github.com/eba-ai/auto-house/actions/workflows/release.yml)
[![Release](https://img.shields.io/github/v/release/eba-ai/auto-house?color=0969da)](https://github.com/eba-ai/auto-house/releases)
[![PyPI](https://img.shields.io/pypi/v/auto-house?color=0969da)](https://pypi.org/project/auto-house/)
[![CLI & MCP](https://img.shields.io/badge/CLI_16_%C2%B7_MCP_17-2ea44f)](./docs/CLI_AND_MCP.md)
[![License: MITNC-1.1](https://img.shields.io/badge/License-MITNC--1.1-red.svg)](./LICENSE)

**English** · [简体中文](./docs/README_CN.md)

</div>

---

**AutoHouse ( `ah` )** delivers `< 1ms` AST global vision ( mandatory ), anchor-locked edits, and a 30-round persistent time machine so AI agents govern complex codebases with precision.

![AutoHouse 16-Second Live Governance Loop](./docs/assets/ui-live-demo.svg)

## Contents

- [Highlights](#highlights)
- [Architecture](#architecture)
- [Modular Layers](#modular-layers)
- [Quick Start](#quick-start)
- [Roadmap](#roadmap)
- [Documentation](#documentation)
- [Acknowledgements](#acknowledgements)
- [Authors](#authors)
- [License](#license)

## Highlights

- **`< 1ms` AST Vision**: Uses memory-cached AST structure & call trees on every turn ( `-e` / `-t` / `-s` ) to stop blind token burn.
- **Anchor-Locked Edits**: Enforces AST scope, 8-char anchors & static gates before disk writes ( `-c` ).
- **Zero-Trust Full Audit**: Isolated Subagent streams File `1..N` ( `-f` ); any edit forces a fresh pass.
- **30-Round Time Machine**: Instant `ah -u <ID>` rollback plus cross-OS shared-FS `.git` auto-heal.
- **Standalone & Zero-Residue**: Zero runtime dependencies; modular packs & clean `ah --purge` uninstall.

![MON Console and MANAGE View](./docs/assets/ui-console-pair.svg)

## Architecture

```mermaid
flowchart LR
    subgraph S1["1. Entry & Host Gates"]
        CLI["Terminal CLI ( 16 Flags )"]
        AGY["Antigravity 4 Hooks + MON Pane"]
        MCP["stdio MCP ( ah --mcp · 17 Tools )"]
    end

    subgraph S2["2. IPC & Resident Daemon"]
        DMN["Auth IPC + 800 MB SHA-256 Cache"]
        MGR["Ext Engine ( -i/-l/-p/--upgrade/--purge )"]
    end

    subgraph S3["3. Core Base & [py] AST"]
        FIN["-f Audit + ah_global Sweep + Bash Catch"]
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

## Modular Layers

Unmanaged directories always have **zero** scan or edit restrictions.

| Layer | Install | Core Scope | When Not Installed |
| :--- | :--- | :--- | :--- |
| **Base** `ah` | `brew` / `install.ps1` | `-f` audit, `ah_global` sweep, SHA-256 cache, 30-round rollback ( `-n` / `-u` ) & `--mcp` | Active out of the box ( `10` CLI / `11` MCP core tools ) |
| **Python Pack** `[py]` | `ah -l py` | Python AST & call tree ( `-e/-t/-s/-r` ), anchor edits ( `-c` ), PEP/checker gates & release ( `-b/-y` ) | Tools stay visible; invoking prints `ah -l py` hint |
| **Host Plugin** `antigravity` | `ah -p antigravity` | 4 turn-gate hooks, inline TUI cards, `MON Console` & dynamic rule sync | All `16` CLI & `17` `--mcp` tools work normally without IDE UI |

## Quick Start

### 1. Install Base

```bash
# macOS & Linux ( Homebrew )
brew install eba-ai/tap/auto-house
```

```powershell
# Windows ( PowerShell 5.1+ / pwsh )
powershell -ExecutionPolicy ByPass -c "irm https://raw.githubusercontent.com/eba-ai/auto-house/main/scripts/install.ps1 | iex"
```

### 2. Optional Pack, PyPI Runtime & Plugin

```bash
ah -l py                # Enable [py] pack ( offline @ah .whl for O(1) AST fast path + isolated ruff / basedpyright )
pip install auto-house  # Recommended in standalone/CI Python envs ( # @ah: comment fallback also supported for zero-dep legacy repos )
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
> - **Expiring Weekly Quota?** When your Weekly Usage limit is about to reset with plenty of quota remaining, run `-f` / `ah_final` to turn unused tokens into a full-project File `1..N` deep audit.
> - **Urgent Rescue / Hotfix?** Do **not** invoke `-f` / `ah_final` or `ah_global` during urgent troubleshooting or hotfixes ( sequential File `1..N` streaming is significantly more time-consuming — stick to sub-millisecond `-e` / `-t` / `-s` / `-r` / `-c` ).

## Roadmap

- [ ] **Codex Host Support**: Host plugin integration & turn-gate hooks for Codex.
- [ ] **JS / TS Language Pack**: AST structural vision, call-flow topology & anchor-locked edits for JavaScript / TypeScript.
- [ ] **Codex & Antigravity Shared Conversation History**: Cross-host conversation history & context handoff between Codex and Antigravity.

## Documentation

| Document | Contents |
| :--- | :--- |
| **[CLI & MCP Reference](./docs/CLI_AND_MCP.md)** | 16 CLI + 17 MCP tools, TUI card previews, anchor edits & release flow |
| **[Python [py] Guide](./docs/PYTHON_PACK.md)** | `@ah` runtime, PEP / checker gates, cohesion hints & `.git` auto-heal |
| **[UI Design Spec](./docs/DESIGN.md)** | Brutalist TUI tokens, emblem geometry & optical centering |
| **[VERSION.md](./docs/VERSION.md)** | Release history and architectural milestones |

## Acknowledgements

<p align="center">
  <a href="https://github.com/Debian/apt" title="APT"><img alt="APT" src="./docs/assets/oss/debian.svg" width="90" height="90"></a>
  <a href="https://github.com/python-attrs/attrs" title="attrs"><img alt="attrs" src="./docs/assets/oss/attrs.svg" width="90" height="90"></a>
  <a href="https://github.com/DetachHead/basedpyright" title="Basedpyright"><img alt="Basedpyright" src="./docs/assets/oss/basedpyright.svg" width="90" height="90"></a>
  <a href="https://github.com/oven-sh/bun" title="Bun"><img alt="Bun" src="./docs/assets/oss/bun.svg" width="90" height="90"></a>
  <a href="https://en.cppreference.com/w/c" title="C"><img alt="C" src="./docs/assets/oss/c.svg" width="90" height="90"></a>
  <a href="https://github.com/isocpp" title="C++"><img alt="C++" src="./docs/assets/oss/cplusplus.svg" width="90" height="90"></a>
  <a href="https://github.com/celery/celery" title="Celery"><img alt="Celery" src="./docs/assets/oss/celery.svg" width="90" height="90"></a>
  <a href="https://github.com/clap-rs/clap" title="Clap"><img alt="Clap" src="./docs/assets/oss/clap.svg" width="90" height="90"></a>
  <br>
  <a href="https://github.com/openai/codex" title="Codex"><img alt="Codex" src="./docs/assets/oss/codex.svg" width="90" height="90"></a>
  <a href="https://github.com/conda/conda" title="Conda"><img alt="Conda" src="./docs/assets/oss/conda.svg" width="90" height="90"></a>
  <a href="https://github.com/w3c/csswg-drafts" title="CSS3"><img alt="CSS3" src="./docs/assets/oss/css3.svg" width="90" height="90"></a>
  <a href="https://github.com/curl/curl" title="cURL"><img alt="cURL" src="./docs/assets/oss/curl.svg" width="90" height="90"></a>
  <a href="https://github.com/moby/moby" title="Docker"><img alt="Docker" src="./docs/assets/oss/docker.svg" width="90" height="90"></a>
  <a href="https://github.com/evanw/esbuild" title="esbuild"><img alt="esbuild" src="./docs/assets/oss/esbuild.svg" width="90" height="90"></a>
  <a href="https://github.com/fastapi/fastapi" title="FastAPI"><img alt="FastAPI" src="./docs/assets/oss/fastapi.svg" width="90" height="90"></a>
  <a href="https://github.com/fish-shell/fish-shell" title="Fish"><img alt="Fish" src="./docs/assets/oss/fish.svg" width="90" height="90"></a>
  <br>
  <a href="https://github.com/pallets/flask" title="Flask"><img alt="Flask" src="./docs/assets/oss/flask.svg" width="90" height="90"></a>
  <a href="https://github.com/git/git" title="Git"><img alt="Git" src="./docs/assets/oss/git.svg" width="90" height="90"></a>
  <a href="https://github.com/actions" title="GitHub Actions"><img alt="GitHub Actions" src="./docs/assets/oss/github-actions.svg" width="90" height="90"></a>
  <a href="https://github.com/cli/cli" title="GitHub CLI"><img alt="GitHub CLI" src="./docs/assets/oss/github-cli.svg" width="90" height="90"></a>
  <a href="https://www.gnu.org/software/bash/" title="GNU Bash"><img alt="GNU Bash" src="./docs/assets/oss/bash.svg" width="90" height="90"></a>
  <a href="https://github.com/golang/go" title="Go"><img alt="Go" src="./docs/assets/oss/go.svg" width="90" height="90"></a>
  <a href="https://github.com/gradle/gradle" title="Gradle"><img alt="Gradle" src="./docs/assets/oss/gradle.svg" width="90" height="90"></a>
  <a href="https://github.com/pypa/hatch" title="Hatch"><img alt="Hatch" src="./docs/assets/oss/hatch.svg" width="90" height="90"></a>
  <br>
  <a href="https://github.com/Homebrew/brew" title="Homebrew"><img alt="Homebrew" src="./docs/assets/oss/homebrew.svg" width="90" height="90"></a>
  <a href="https://github.com/whatwg/html" title="HTML5"><img alt="HTML5" src="./docs/assets/oss/html5.svg" width="90" height="90"></a>
  <a href="https://github.com/encode/httpx" title="HTTPX"><img alt="HTTPX" src="./docs/assets/oss/httpx.svg" width="90" height="90"></a>
  <a href="https://github.com/HypothesisWorks/hypothesis" title="Hypothesis"><img alt="Hypothesis" src="./docs/assets/oss/hypothesis.svg" width="90" height="90"></a>
  <a href="https://github.com/tc39/ecma262" title="JavaScript"><img alt="JavaScript" src="./docs/assets/oss/javascript.svg" width="90" height="90"></a>
  <a href="https://github.com/JetBrains/JetBrainsMono" title="JetBrains Mono"><img alt="JetBrains Mono" src="./docs/assets/oss/jetbrains.svg" width="90" height="90"></a>
  <a href="https://github.com/jqlang/jq" title="jq"><img alt="jq" src="./docs/assets/oss/jq.svg" width="90" height="90"></a>
  <a href="https://www.json.org" title="JSON"><img alt="JSON" src="./docs/assets/oss/json.svg" width="90" height="90"></a>
  <br>
  <a href="https://daringfireball.net/projects/markdown/" title="Markdown"><img alt="Markdown" src="./docs/assets/oss/markdown.svg" width="90" height="90"></a>
  <a href="https://github.com/PyO3/maturin" title="Maturin"><img alt="Maturin" src="./docs/assets/oss/maturin.svg" width="90" height="90"></a>
  <a href="https://github.com/modelcontextprotocol" title="MCP"><img alt="MCP" src="./docs/assets/oss/mcp.svg" width="90" height="90"></a>
  <a href="https://github.com/mermaid-js/mermaid" title="Mermaid"><img alt="Mermaid" src="./docs/assets/oss/mermaid.svg" width="90" height="90"></a>
  <a href="https://github.com/python/mypy" title="Mypy"><img alt="Mypy" src="./docs/assets/oss/mypy.svg" width="90" height="90"></a>
  <a href="https://github.com/dotnet/runtime" title=".NET"><img alt=".NET" src="./docs/assets/oss/dotnet.svg" width="90" height="90"></a>
  <a href="https://github.com/vercel/next.js" title="Next.js"><img alt="Next.js" src="./docs/assets/oss/nextjs.svg" width="90" height="90"></a>
  <a href="https://github.com/nodejs/node" title="Node.js"><img alt="Node.js" src="./docs/assets/oss/nodejs.svg" width="90" height="90"></a>
  <br>
  <a href="https://github.com/npm/cli" title="npm"><img alt="npm" src="./docs/assets/oss/npm.svg" width="90" height="90"></a>
  <a href="https://github.com/nuxt/nuxt" title="Nuxt"><img alt="Nuxt" src="./docs/assets/oss/nuxt.svg" width="90" height="90"></a>
  <a href="https://github.com/pandas-dev/pandas" title="Pandas"><img alt="Pandas" src="./docs/assets/oss/pandas.svg" width="90" height="90"></a>
  <a href="https://github.com/pdm-project/pdm" title="PDM"><img alt="PDM" src="./docs/assets/oss/pdm.svg" width="90" height="90"></a>
  <a href="https://github.com/pnpm/pnpm" title="pnpm"><img alt="pnpm" src="./docs/assets/oss/pnpm.svg" width="90" height="90"></a>
  <a href="https://github.com/python-poetry/poetry" title="Poetry"><img alt="Poetry" src="./docs/assets/oss/poetry.svg" width="90" height="90"></a>
  <a href="https://github.com/PowerShell/PowerShell" title="PowerShell"><img alt="PowerShell" src="./docs/assets/oss/powershell.svg" width="90" height="90"></a>
  <a href="https://github.com/protocolbuffers/protobuf" title="Protobuf"><img alt="Protobuf" src="./docs/assets/oss/protobuf.svg" width="90" height="90"></a>
  <br>
  <a href="https://github.com/pydantic/pydantic" title="Pydantic"><img alt="Pydantic" src="./docs/assets/oss/pydantic.svg" width="90" height="90"></a>
  <a href="https://github.com/pypa" title="PyPA"><img alt="PyPA" src="./docs/assets/oss/pypa.svg" width="90" height="90"></a>
  <a href="https://github.com/pypi/warehouse" title="PyPI"><img alt="PyPI" src="./docs/assets/oss/pypi.svg" width="90" height="90"></a>
  <a href="https://github.com/pytest-dev/pytest" title="Pytest"><img alt="Pytest" src="./docs/assets/oss/pytest.svg" width="90" height="90"></a>
  <a href="https://github.com/python/cpython" title="Python"><img alt="Python" src="./docs/assets/oss/python.svg" width="90" height="90"></a>
  <a href="https://github.com/rayon-rs/rayon" title="Rayon"><img alt="Rayon" src="./docs/assets/oss/rayon.svg" width="90" height="90"></a>
  <a href="https://github.com/ruby/ruby" title="Ruby"><img alt="Ruby" src="./docs/assets/oss/ruby.svg" width="90" height="90"></a>
  <a href="https://github.com/rubygems/rubygems" title="RubyGems"><img alt="RubyGems" src="./docs/assets/oss/rubygems.svg" width="90" height="90"></a>
  <br>
  <a href="https://github.com/astral-sh/ruff" title="Ruff"><img alt="Ruff" src="./docs/assets/oss/ruff.svg" width="90" height="90"></a>
  <a href="https://github.com/rust-lang/rust" title="Rust"><img alt="Rust" src="./docs/assets/oss/rust.svg" width="90" height="90"></a>
  <a href="https://github.com/RustCrypto/hashes" title="RustCrypto"><img alt="RustCrypto" src="./docs/assets/oss/rustcrypto.svg" width="90" height="90"></a>
  <a href="https://github.com/serde-rs/serde" title="Serde"><img alt="Serde" src="./docs/assets/oss/serde.svg" width="90" height="90"></a>
  <a href="https://github.com/pypa/setuptools" title="Setuptools"><img alt="Setuptools" src="./docs/assets/oss/setuptools.svg" width="90" height="90"></a>
  <a href="https://github.com/badges/shields" title="Shields.io"><img alt="Shields.io" src="./docs/assets/oss/shields.svg" width="90" height="90"></a>
  <a href="https://github.com/standard-schema/standard-schema" title="Standard Schema"><img alt="Standard Schema" src="./docs/assets/oss/standard-schema.svg" width="90" height="90"></a>
  <a href="https://github.com/apache/subversion" title="Subversion"><img alt="Subversion" src="./docs/assets/oss/subversion.svg" width="90" height="90"></a>
  <br>
  <a href="https://github.com/w3c/svgwg" title="SVG"><img alt="SVG" src="./docs/assets/oss/svg.svg" width="90" height="90"></a>
  <a href="https://github.com/toml-lang/toml" title="TOML"><img alt="TOML" src="./docs/assets/oss/toml.svg" width="90" height="90"></a>
  <a href="https://github.com/tree-sitter/tree-sitter" title="Tree-sitter"><img alt="Tree-sitter" src="./docs/assets/oss/tree-sitter.svg" width="90" height="90"></a>
  <a href="https://github.com/vercel/turborepo" title="Turborepo"><img alt="Turborepo" src="./docs/assets/oss/turborepo.svg" width="90" height="90"></a>
  <a href="https://github.com/fastapi/typer" title="Typer"><img alt="Typer" src="./docs/assets/oss/typer.svg" width="90" height="90"></a>
  <a href="https://github.com/microsoft/TypeScript" title="TypeScript"><img alt="TypeScript" src="./docs/assets/oss/typescript.svg" width="90" height="90"></a>
  <a href="https://github.com/astral-sh/uv" title="uv"><img alt="uv" src="./docs/assets/oss/uv.svg" width="90" height="90"></a>
  <a href="https://github.com/pypa/virtualenv" title="Virtualenv"><img alt="Virtualenv" src="./docs/assets/oss/virtualenv.svg" width="90" height="90"></a>
  <br>
  <a href="https://github.com/microsoft/vscode" title="VS Code"><img alt="VS Code" src="./docs/assets/oss/vscode.svg" width="90" height="90"></a>
  <a href="https://github.com/yaml/yaml-spec" title="YAML"><img alt="YAML" src="./docs/assets/oss/yaml.svg" width="90" height="90"></a>
  <a href="https://github.com/yarnpkg/berry" title="Yarn"><img alt="Yarn" src="./docs/assets/oss/yarn.svg" width="90" height="90"></a>
  <a href="https://github.com/zed-industries/zed" title="Zed"><img alt="Zed" src="./docs/assets/oss/zed.svg" width="90" height="90"></a>
  <a href="https://github.com/ziglang/zig" title="Zig"><img alt="Zig" src="./docs/assets/oss/zig.svg" width="90" height="90"></a>
  <a href="https://github.com/colinhacks/zod" title="Zod"><img alt="Zod" src="./docs/assets/oss/zod.svg" width="90" height="90"></a>
  <a href="https://github.com/zsh-users/zsh" title="Zsh"><img alt="Zsh" src="./docs/assets/oss/zsh.svg" width="90" height="90"></a>
</p>

<p align="center">
  <a href="https://github.com/actions/checkout">actions/checkout</a> · <a href="https://github.com/actions/download-artifact">actions/download-artifact</a> · <a href="https://github.com/actions/setup-python">actions/setup-python</a> · <a href="https://github.com/actions/upload-artifact">actions/upload-artifact</a> · <a href="https://github.com/dtolnay/anyhow">anyhow</a> · <a href="https://github.com/arktypeio/arktype">ArkType</a> · <a href="https://github.com/rust-lang/cargo">Cargo</a> · <a href="https://github.com/rust-cross/cargo-zigbuild">cargo-zigbuild</a> · <a href="https://github.com/pallets/click">Click</a> · <a href="https://github.com/rust-lang/rust-clippy">Clippy</a> · <a href="https://github.com/composer/composer">Composer</a> · <a href="https://github.com/nedbat/coveragepy">Coverage.py</a> · <a href="https://github.com/dtolnay/rust-toolchain">dtolnay/rust-toolchain</a> · <a href="https://github.com/PyCQA/flake8">Flake8</a> · <a href="https://github.com/vercel/geist-font">Geist Mono</a> · <a href="https://github.com/coreutils/coreutils">GNU Coreutils</a> · <a href="https://www.gnu.org/software/gzip/">gzip</a> · <a href="https://github.com/BurntSushi/ripgrep/tree/master/crates/ignore">ignore ( ripgrep )</a> · <a href="https://github.com/rsms/inter">Inter</a> · <a href="https://github.com/json-schema-org/json-schema-spec">JSON Schema</a> · <a href="https://www.jsonrpc.org/specification">JSON-RPC 2.0</a> · <a href="https://github.com/rust-lang/libc">libc</a> · <a href="https://github.com/liberationfonts/liberation-fonts">Liberation Mono</a> · <a href="https://github.com/microsoft/language-server-protocol">LSP</a> · <a href="https://github.com/modelcontextprotocol/ext-apps">MCP Apps ( ext-apps )</a> · <a href="https://github.com/modelcontextprotocol/typescript-sdk">MCP TypeScript SDK</a> · <a href="https://www.mercurial-scm.org">Mercurial</a> · <a href="https://musl.libc.org">musl</a> · <a href="https://github.com/wntrblm/nox">Nox</a> · <a href="https://github.com/parcel-bundler/parcel">Parcel</a> · <a href="https://github.com/PyCQA/pep8-naming">pep8-naming</a> · <a href="https://github.com/python/peps">PEPs</a> · <a href="https://github.com/pypa/pip">pip</a> · <a href="https://github.com/pypa/pipenv">Pipenv</a> · <a href="https://github.com/pypa/build">pypa/build</a> · <a href="https://github.com/pypa/gh-action-pypi-publish">pypa/gh-action-pypi-publish</a> · <a href="https://github.com/microsoft/pyright">Pyright</a> · <a href="https://github.com/semver/semver">SemVer 2.0.0</a> · <a href="https://github.com/serde-rs/json">serde_json</a> · <a href="https://github.com/RustCrypto/hashes">sha2</a> · <a href="https://github.com/spdx/spdx-spec">SPDX</a> · <a href="https://www.gnu.org/software/tar/">tar</a> · <a href="https://github.com/Stebalien/tempfile">tempfile</a> · <a href="https://github.com/tox-dev/tox">tox</a> · <a href="https://github.com/tree-sitter/tree-sitter-python">tree-sitter-python</a> · <a href="https://github.com/fabian-hiller/valibot">Valibot</a> · <a href="https://github.com/webmachinelearning/webmcp">WebMCP</a>
</p>

## Authors

[youba](mailto:youba@ebaai.win) & [Gemini Carbon](https://antigravity.google/blog/gemini-4-carbon-in-google-antigravity/)

## License

Released under the **[MIT + No Capture License ( MITNC-1.1 )](./LICENSE)** — © 2026 EBA AI.
