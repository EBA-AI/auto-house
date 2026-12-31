![AUTO HOUSE ( ah )](./assets/hero-banner.svg)

<div align="center">

[![Build](https://github.com/eba-ai/auto-house/actions/workflows/release.yml/badge.svg)](https://github.com/eba-ai/auto-house/actions/workflows/release.yml)
[![Release](https://img.shields.io/github/v/release/eba-ai/auto-house?color=0969da)](https://github.com/eba-ai/auto-house/releases)
[![PyPI](https://img.shields.io/pypi/v/auto-house?color=0969da)](https://pypi.org/project/auto-house/)
[![CLI & MCP](https://img.shields.io/badge/CLI_16_%C2%B7_MCP_17-2ea44f)](./CLI_AND_MCP_CN.md)
[![License: MITNC-1.1](https://img.shields.io/badge/License-MITNC--1.1-red.svg)](../LICENSE)

[English](../README.md) · **简体中文**

</div>

---

**AutoHouse（ `ah` ）** 用 `< 1ms` AST 全局视野（ 强制 ）、双锚点受控修改与 30 轮持久化时光机，让 AI 接管复杂工程依然精准可控。

![AutoHouse 16 秒实时门禁治理闭环演示](./assets/ui-live-demo.svg)

## 目录

- [核心亮点](#核心亮点)
- [产品架构](#产品架构)
- [模块分工](#模块分工)
- [快速上手](#快速上手)
- [路线图](#路线图)
- [文档导航](#文档导航)
- [开源致敬](#开源致敬)
- [项目作者](#项目作者)
- [许可协议](#许可协议)

## 核心亮点

- **`< 1ms` 全局视野**：每轮对话使用内存缓存 AST 结构与调用树（ `-e` / `-t` / `-s` ），告别盲读烧 Token。
- **双锚点精准修改**：强制校验 AST 边界、8 字符锚点与静态门禁（ `-c` ），零误伤写入。
- **零信任全量审计**：单 Subagent 逐文件流式深审（ `-f` ），有改动必重扫直至零问题。
- **30 轮时光机自愈**：`ah -u <ID>` 一键回滚任意回合，自动修复共享盘 `.git` 锁异常。
- **自成一派零残留**：不依赖系统语言环境；模块按需装配，`ah --purge` 一键干净自毁。

![MON Console 与 MANAGE 二级管理界面](./assets/ui-console-pair.svg)

## 产品架构

```mermaid
flowchart LR
    subgraph S1["1. 接入与宿主门禁"]
        CLI["终端 CLI ( 16 项指令 )"]
        AGY["Antigravity 4 钩子 + MON 面板"]
        MCP["标准 stdio MCP ( ah --mcp · 17 项 )"]
    end

    subgraph S2["2. IPC 与常驻守护"]
        DMN["鉴权 IPC + 800 MB SHA-256 缓存"]
        MGR["扩展管理 ( -i/-l/-p/--upgrade/--purge )"]
    end

    subgraph S3["3. 原生基座与 [py] AST"]
        FIN["-f 全量深审 + ah_global 定向扫描"]
        TM["30 轮快照块 + 共享盘 .git 锁自愈"]
        AST["[py] 结构 / 调用树 / 折叠 / MRO ( -e/-t/-s/-r )"]
        CHG["[py] 仓库 init + 聚类 add + 8 字锚点 edit"]
    end

    subgraph S4["4. 门禁、回滚与发版"]
        OUT["2-Token @ah_round 卡片 + ah -u ID 回滚"]
        GAT["[py] PEP + @ah<=60 + ruff / basedpyright"]
        REL["[py] 内聚提示 + -b/-y 发版 + 离线 / pip @ah"]
    end

    CLI & AGY & MCP --> DMN
    CLI & AGY --> MGR
    DMN --> FIN & TM & AST & CHG
    FIN & TM --> OUT
    AST & CHG --> GAT
    TM & MGR --> REL
```

## 模块分工

非受管语言目录始终**没有任何扫描或修改限制**。

| 模块 | 安装 | 核心职责 | 未安装时表现 |
| :--- | :--- | :--- | :--- |
| **Base 基座** `ah` | `brew` / `install.ps1` | `-f` 全量审计、`ah_global` 定向检索、SHA-256 缓存、30 轮回滚（ `-n` / `-u` ）、`--mcp` | 默认自带 `10` CLI / `11` MCP 基座能力 |
| **Python 包** `[py]` | `ah -l py` | AST 与调用树（ `-e/-t/-s/-r` ）、锚点修改（ `-c` ）、门禁发版（ `-b/-y` ） | 指令保留，调用提示 `ah -l py` |
| **宿主插件** `antigravity` | `ah -p antigravity` | 4 大门禁钩子、内联 TUI 卡片、`MON Console` 面板与规范同步 | `16` CLI / `17` MCP 照常，仅无 IDE 面板 |

## 快速上手

### 1. 安装基座

```bash
# macOS 与 Linux（ Homebrew ）
brew install eba-ai/tap/auto-house
```

```powershell
# Windows（ PowerShell 5.1+ / pwsh ）
powershell -ExecutionPolicy ByPass -c "irm https://raw.githubusercontent.com/eba-ai/auto-house/main/scripts/install.ps1 | iex"
```

### 2. 按需启用语言包、PyPI 注释包与插件

```bash
ah -l py                # 启用 [py] 语言包（ 离线注入 @ah .whl 开启 O(1) AST 直取快路径 + 隔离版 ruff / basedpyright ）
pip install auto-house  # 独立 Python / CI 环境推荐安装（ 不便改依赖的存量老项目亦兼容 # @ah: 零侵入注释回退 ）
ah -p antigravity       # 一键挂载 Antigravity 插件、MON Console 面板与回合门禁
```

### 3. 常用指令速览

```bash
ah -e ./my-service && ah -t ./my-service     # 扫描项目结构与全局调用拓扑（ [py] ）
ah -st OrderService.submit ./my-service      # 查看折叠源码岛与剪枝调用树（ [py] ）
ah -f ./any-project                          # 跨语言全项目逐文件顺序审计（ 任意项目 ）
ah -n "Add positive amount guard"            # 执行门禁并封存 30 轮回滚快照
ah -u                                        # 查看 30 轮记录（ `ah -u <ID>` 一键回滚 ）
ah --purge                                   # 支持 `ah --purge py|antigravity` 单卸或全量自毁
```

> [!TIP]
> - **周额度余量利用**：当你的周额度即将重置且剩余较多时，不妨对项目运行一次 `-f` / `ah_final`，将即将清零的余量转化为全项目逐文件深度体检。
> - **紧急救场切勿调用**：线上抢修或紧急救场时，请勿调用 `-f` / `ah_final` 与 `ah_global` 命令（ 逐文件全量流式扫描更耗时，紧急定位修改请直接使用毫秒级 `-e` / `-t` / `-s` / `-r` / `-c` ）。

## 路线图

- [ ] **适配 Codex**：支持 Codex 宿主插件挂载与回合生命周期门禁。
- [ ] **新增 JS / TS 语言包**：支持 JavaScript / TypeScript 的 AST 全局视野、调用树与双锚点修改。
- [ ] **Codex 与 Antigravity 共享对话记录**：打通 Codex 与 Antigravity 间的历史对话记录共享与跨宿主上下文续接。

## 文档导航

| 文档 | 内容说明 |
| :--- | :--- |
| **[CLI 与 MCP 指令手册](./CLI_AND_MCP_CN.md)** | `16` CLI + `17` MCP 工具对照、TUI 卡片预览、锚点修改与发版用法 |
| **[Python [py] 规范指南](./PYTHON_PACK_CN.md)** | `@ah` 注释包、PEP 与隔离检查器门禁、共享盘 `.git` 自愈 |
| **[UI 设计规范](./DESIGN.md)** | TUI 黑白荧光绿设计令牌与跨平台光学对齐算法 |
| **[VERSION.md](./VERSION.md)** | 各版本核心架构演进与变更记录 |

## 开源致敬

<p align="center">
  <a href="https://github.com/Debian/apt" title="APT"><img alt="APT" src="./assets/oss/debian.svg" width="90" height="90"></a>
  <a href="https://github.com/python-attrs/attrs" title="attrs"><img alt="attrs" src="./assets/oss/attrs.svg" width="90" height="90"></a>
  <a href="https://github.com/DetachHead/basedpyright" title="Basedpyright"><img alt="Basedpyright" src="./assets/oss/basedpyright.svg" width="90" height="90"></a>
  <a href="https://github.com/oven-sh/bun" title="Bun"><img alt="Bun" src="./assets/oss/bun.svg" width="90" height="90"></a>
  <a href="https://en.cppreference.com/w/c" title="C"><img alt="C" src="./assets/oss/c.svg" width="90" height="90"></a>
  <a href="https://github.com/isocpp" title="C++"><img alt="C++" src="./assets/oss/cplusplus.svg" width="90" height="90"></a>
  <a href="https://github.com/celery/celery" title="Celery"><img alt="Celery" src="./assets/oss/celery.svg" width="90" height="90"></a>
  <a href="https://github.com/clap-rs/clap" title="Clap"><img alt="Clap" src="./assets/oss/clap.svg" width="90" height="90"></a>
  <br>
  <a href="https://github.com/openai/codex" title="Codex"><img alt="Codex" src="./assets/oss/codex.svg" width="90" height="90"></a>
  <a href="https://github.com/conda/conda" title="Conda"><img alt="Conda" src="./assets/oss/conda.svg" width="90" height="90"></a>
  <a href="https://github.com/w3c/csswg-drafts" title="CSS3"><img alt="CSS3" src="./assets/oss/css3.svg" width="90" height="90"></a>
  <a href="https://github.com/curl/curl" title="cURL"><img alt="cURL" src="./assets/oss/curl.svg" width="90" height="90"></a>
  <a href="https://github.com/moby/moby" title="Docker"><img alt="Docker" src="./assets/oss/docker.svg" width="90" height="90"></a>
  <a href="https://github.com/evanw/esbuild" title="esbuild"><img alt="esbuild" src="./assets/oss/esbuild.svg" width="90" height="90"></a>
  <a href="https://github.com/fastapi/fastapi" title="FastAPI"><img alt="FastAPI" src="./assets/oss/fastapi.svg" width="90" height="90"></a>
  <a href="https://github.com/fish-shell/fish-shell" title="Fish"><img alt="Fish" src="./assets/oss/fish.svg" width="90" height="90"></a>
  <br>
  <a href="https://github.com/pallets/flask" title="Flask"><img alt="Flask" src="./assets/oss/flask.svg" width="90" height="90"></a>
  <a href="https://github.com/git/git" title="Git"><img alt="Git" src="./assets/oss/git.svg" width="90" height="90"></a>
  <a href="https://github.com/actions" title="GitHub Actions"><img alt="GitHub Actions" src="./assets/oss/github-actions.svg" width="90" height="90"></a>
  <a href="https://github.com/cli/cli" title="GitHub CLI"><img alt="GitHub CLI" src="./assets/oss/github-cli.svg" width="90" height="90"></a>
  <a href="https://www.gnu.org/software/bash/" title="GNU Bash"><img alt="GNU Bash" src="./assets/oss/bash.svg" width="90" height="90"></a>
  <a href="https://github.com/golang/go" title="Go"><img alt="Go" src="./assets/oss/go.svg" width="90" height="90"></a>
  <a href="https://github.com/gradle/gradle" title="Gradle"><img alt="Gradle" src="./assets/oss/gradle.svg" width="90" height="90"></a>
  <a href="https://github.com/pypa/hatch" title="Hatch"><img alt="Hatch" src="./assets/oss/hatch.svg" width="90" height="90"></a>
  <br>
  <a href="https://github.com/Homebrew/brew" title="Homebrew"><img alt="Homebrew" src="./assets/oss/homebrew.svg" width="90" height="90"></a>
  <a href="https://github.com/whatwg/html" title="HTML5"><img alt="HTML5" src="./assets/oss/html5.svg" width="90" height="90"></a>
  <a href="https://github.com/encode/httpx" title="HTTPX"><img alt="HTTPX" src="./assets/oss/httpx.svg" width="90" height="90"></a>
  <a href="https://github.com/HypothesisWorks/hypothesis" title="Hypothesis"><img alt="Hypothesis" src="./assets/oss/hypothesis.svg" width="90" height="90"></a>
  <a href="https://github.com/tc39/ecma262" title="JavaScript"><img alt="JavaScript" src="./assets/oss/javascript.svg" width="90" height="90"></a>
  <a href="https://github.com/JetBrains/JetBrainsMono" title="JetBrains Mono"><img alt="JetBrains Mono" src="./assets/oss/jetbrains.svg" width="90" height="90"></a>
  <a href="https://github.com/jqlang/jq" title="jq"><img alt="jq" src="./assets/oss/jq.svg" width="90" height="90"></a>
  <a href="https://www.json.org" title="JSON"><img alt="JSON" src="./assets/oss/json.svg" width="90" height="90"></a>
  <br>
  <a href="https://daringfireball.net/projects/markdown/" title="Markdown"><img alt="Markdown" src="./assets/oss/markdown.svg" width="90" height="90"></a>
  <a href="https://github.com/PyO3/maturin" title="Maturin"><img alt="Maturin" src="./assets/oss/maturin.svg" width="90" height="90"></a>
  <a href="https://github.com/modelcontextprotocol" title="MCP"><img alt="MCP" src="./assets/oss/mcp.svg" width="90" height="90"></a>
  <a href="https://github.com/mermaid-js/mermaid" title="Mermaid"><img alt="Mermaid" src="./assets/oss/mermaid.svg" width="90" height="90"></a>
  <a href="https://github.com/python/mypy" title="Mypy"><img alt="Mypy" src="./assets/oss/mypy.svg" width="90" height="90"></a>
  <a href="https://github.com/dotnet/runtime" title=".NET"><img alt=".NET" src="./assets/oss/dotnet.svg" width="90" height="90"></a>
  <a href="https://github.com/vercel/next.js" title="Next.js"><img alt="Next.js" src="./assets/oss/nextjs.svg" width="90" height="90"></a>
  <a href="https://github.com/nodejs/node" title="Node.js"><img alt="Node.js" src="./assets/oss/nodejs.svg" width="90" height="90"></a>
  <br>
  <a href="https://github.com/npm/cli" title="npm"><img alt="npm" src="./assets/oss/npm.svg" width="90" height="90"></a>
  <a href="https://github.com/nuxt/nuxt" title="Nuxt"><img alt="Nuxt" src="./assets/oss/nuxt.svg" width="90" height="90"></a>
  <a href="https://github.com/pandas-dev/pandas" title="Pandas"><img alt="Pandas" src="./assets/oss/pandas.svg" width="90" height="90"></a>
  <a href="https://github.com/pdm-project/pdm" title="PDM"><img alt="PDM" src="./assets/oss/pdm.svg" width="90" height="90"></a>
  <a href="https://github.com/pnpm/pnpm" title="pnpm"><img alt="pnpm" src="./assets/oss/pnpm.svg" width="90" height="90"></a>
  <a href="https://github.com/python-poetry/poetry" title="Poetry"><img alt="Poetry" src="./assets/oss/poetry.svg" width="90" height="90"></a>
  <a href="https://github.com/PowerShell/PowerShell" title="PowerShell"><img alt="PowerShell" src="./assets/oss/powershell.svg" width="90" height="90"></a>
  <a href="https://github.com/protocolbuffers/protobuf" title="Protobuf"><img alt="Protobuf" src="./assets/oss/protobuf.svg" width="90" height="90"></a>
  <br>
  <a href="https://github.com/pydantic/pydantic" title="Pydantic"><img alt="Pydantic" src="./assets/oss/pydantic.svg" width="90" height="90"></a>
  <a href="https://github.com/pypa" title="PyPA"><img alt="PyPA" src="./assets/oss/pypa.svg" width="90" height="90"></a>
  <a href="https://github.com/pypi/warehouse" title="PyPI"><img alt="PyPI" src="./assets/oss/pypi.svg" width="90" height="90"></a>
  <a href="https://github.com/pytest-dev/pytest" title="Pytest"><img alt="Pytest" src="./assets/oss/pytest.svg" width="90" height="90"></a>
  <a href="https://github.com/python/cpython" title="Python"><img alt="Python" src="./assets/oss/python.svg" width="90" height="90"></a>
  <a href="https://github.com/rayon-rs/rayon" title="Rayon"><img alt="Rayon" src="./assets/oss/rayon.svg" width="90" height="90"></a>
  <a href="https://github.com/ruby/ruby" title="Ruby"><img alt="Ruby" src="./assets/oss/ruby.svg" width="90" height="90"></a>
  <a href="https://github.com/rubygems/rubygems" title="RubyGems"><img alt="RubyGems" src="./assets/oss/rubygems.svg" width="90" height="90"></a>
  <br>
  <a href="https://github.com/astral-sh/ruff" title="Ruff"><img alt="Ruff" src="./assets/oss/ruff.svg" width="90" height="90"></a>
  <a href="https://github.com/rust-lang/rust" title="Rust"><img alt="Rust" src="./assets/oss/rust.svg" width="90" height="90"></a>
  <a href="https://github.com/RustCrypto/hashes" title="RustCrypto"><img alt="RustCrypto" src="./assets/oss/rustcrypto.svg" width="90" height="90"></a>
  <a href="https://github.com/serde-rs/serde" title="Serde"><img alt="Serde" src="./assets/oss/serde.svg" width="90" height="90"></a>
  <a href="https://github.com/pypa/setuptools" title="Setuptools"><img alt="Setuptools" src="./assets/oss/setuptools.svg" width="90" height="90"></a>
  <a href="https://github.com/badges/shields" title="Shields.io"><img alt="Shields.io" src="./assets/oss/shields.svg" width="90" height="90"></a>
  <a href="https://github.com/standard-schema/standard-schema" title="Standard Schema"><img alt="Standard Schema" src="./assets/oss/standard-schema.svg" width="90" height="90"></a>
  <a href="https://github.com/apache/subversion" title="Subversion"><img alt="Subversion" src="./assets/oss/subversion.svg" width="90" height="90"></a>
  <br>
  <a href="https://github.com/w3c/svgwg" title="SVG"><img alt="SVG" src="./assets/oss/svg.svg" width="90" height="90"></a>
  <a href="https://github.com/toml-lang/toml" title="TOML"><img alt="TOML" src="./assets/oss/toml.svg" width="90" height="90"></a>
  <a href="https://github.com/tree-sitter/tree-sitter" title="Tree-sitter"><img alt="Tree-sitter" src="./assets/oss/tree-sitter.svg" width="90" height="90"></a>
  <a href="https://github.com/vercel/turborepo" title="Turborepo"><img alt="Turborepo" src="./assets/oss/turborepo.svg" width="90" height="90"></a>
  <a href="https://github.com/fastapi/typer" title="Typer"><img alt="Typer" src="./assets/oss/typer.svg" width="90" height="90"></a>
  <a href="https://github.com/microsoft/TypeScript" title="TypeScript"><img alt="TypeScript" src="./assets/oss/typescript.svg" width="90" height="90"></a>
  <a href="https://github.com/astral-sh/uv" title="uv"><img alt="uv" src="./assets/oss/uv.svg" width="90" height="90"></a>
  <a href="https://github.com/pypa/virtualenv" title="Virtualenv"><img alt="Virtualenv" src="./assets/oss/virtualenv.svg" width="90" height="90"></a>
  <br>
  <a href="https://github.com/microsoft/vscode" title="VS Code"><img alt="VS Code" src="./assets/oss/vscode.svg" width="90" height="90"></a>
  <a href="https://github.com/yaml/yaml-spec" title="YAML"><img alt="YAML" src="./assets/oss/yaml.svg" width="90" height="90"></a>
  <a href="https://github.com/yarnpkg/berry" title="Yarn"><img alt="Yarn" src="./assets/oss/yarn.svg" width="90" height="90"></a>
  <a href="https://github.com/zed-industries/zed" title="Zed"><img alt="Zed" src="./assets/oss/zed.svg" width="90" height="90"></a>
  <a href="https://github.com/ziglang/zig" title="Zig"><img alt="Zig" src="./assets/oss/zig.svg" width="90" height="90"></a>
  <a href="https://github.com/colinhacks/zod" title="Zod"><img alt="Zod" src="./assets/oss/zod.svg" width="90" height="90"></a>
  <a href="https://github.com/zsh-users/zsh" title="Zsh"><img alt="Zsh" src="./assets/oss/zsh.svg" width="90" height="90"></a>
</p>

<p align="center">
  <a href="https://github.com/actions/checkout">actions/checkout</a> · <a href="https://github.com/actions/download-artifact">actions/download-artifact</a> · <a href="https://github.com/actions/setup-python">actions/setup-python</a> · <a href="https://github.com/actions/upload-artifact">actions/upload-artifact</a> · <a href="https://github.com/dtolnay/anyhow">anyhow</a> · <a href="https://github.com/arktypeio/arktype">ArkType</a> · <a href="https://github.com/rust-lang/cargo">Cargo</a> · <a href="https://github.com/rust-cross/cargo-zigbuild">cargo-zigbuild</a> · <a href="https://github.com/pallets/click">Click</a> · <a href="https://github.com/rust-lang/rust-clippy">Clippy</a> · <a href="https://github.com/composer/composer">Composer</a> · <a href="https://github.com/nedbat/coveragepy">Coverage.py</a> · <a href="https://github.com/dtolnay/rust-toolchain">dtolnay/rust-toolchain</a> · <a href="https://github.com/PyCQA/flake8">Flake8</a> · <a href="https://github.com/vercel/geist-font">Geist Mono</a> · <a href="https://github.com/coreutils/coreutils">GNU Coreutils</a> · <a href="https://www.gnu.org/software/gzip/">gzip</a> · <a href="https://github.com/BurntSushi/ripgrep/tree/master/crates/ignore">ignore ( ripgrep )</a> · <a href="https://github.com/rsms/inter">Inter</a> · <a href="https://github.com/json-schema-org/json-schema-spec">JSON Schema</a> · <a href="https://www.jsonrpc.org/specification">JSON-RPC 2.0</a> · <a href="https://github.com/rust-lang/libc">libc</a> · <a href="https://github.com/liberationfonts/liberation-fonts">Liberation Mono</a> · <a href="https://github.com/microsoft/language-server-protocol">LSP</a> · <a href="https://github.com/modelcontextprotocol/ext-apps">MCP Apps ( ext-apps )</a> · <a href="https://github.com/modelcontextprotocol/typescript-sdk">MCP TypeScript SDK</a> · <a href="https://www.mercurial-scm.org">Mercurial</a> · <a href="https://musl.libc.org">musl</a> · <a href="https://github.com/wntrblm/nox">Nox</a> · <a href="https://github.com/parcel-bundler/parcel">Parcel</a> · <a href="https://github.com/PyCQA/pep8-naming">pep8-naming</a> · <a href="https://github.com/python/peps">PEPs</a> · <a href="https://github.com/pypa/pip">pip</a> · <a href="https://github.com/pypa/pipenv">Pipenv</a> · <a href="https://github.com/pypa/build">pypa/build</a> · <a href="https://github.com/pypa/gh-action-pypi-publish">pypa/gh-action-pypi-publish</a> · <a href="https://github.com/microsoft/pyright">Pyright</a> · <a href="https://github.com/semver/semver">SemVer 2.0.0</a> · <a href="https://github.com/serde-rs/json">serde_json</a> · <a href="https://github.com/RustCrypto/hashes">sha2</a> · <a href="https://github.com/spdx/spdx-spec">SPDX</a> · <a href="https://www.gnu.org/software/tar/">tar</a> · <a href="https://github.com/Stebalien/tempfile">tempfile</a> · <a href="https://github.com/tox-dev/tox">tox</a> · <a href="https://github.com/tree-sitter/tree-sitter-python">tree-sitter-python</a> · <a href="https://github.com/fabian-hiller/valibot">Valibot</a> · <a href="https://github.com/webmachinelearning/webmcp">WebMCP</a>
</p>

## 项目作者

[youba](mailto:youba@ebaai.win) & [Gemini Carbon](https://antigravity.google/blog/gemini-4-carbon-in-google-antigravity/)

## 许可协议

基于 **[MIT + No Capture License（ MITNC-1.1 ）](../LICENSE)** 发布 — © 2026 EBA AI。
