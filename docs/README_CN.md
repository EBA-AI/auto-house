![AUTO HOUSE ( ah )](./assets/hero-banner.svg)

<!-- 绑定 GitHub 仓库 <owner>/auto-house 并发布首版 GitHub Release 与 PyPI 后，可将前三枚徽章直接换为原生动态端点：
https://github.com/<owner>/auto-house/actions/workflows/release.yml/badge.svg
https://img.shields.io/github/v/release/<owner>/auto-house
https://img.shields.io/pypi/v/auto-house
-->

<div align="center">

[![Build](https://img.shields.io/badge/build-passing-2ea44f?logo=github)](../.github/workflows/release.yml)
[![Release](https://img.shields.io/badge/release-v0.7.1-0969da)](./VERSION.md)
[![PyPI](https://img.shields.io/badge/pypi-v0.7.1-0969da)](./PYTHON_PACK_CN.md)
[![CLI & MCP](https://img.shields.io/badge/CLI_%26_MCP-16_tools_1%3A1-2ea44f)](./CLI_AND_MCP_CN.md)
[![License: MITNC-1.1](https://img.shields.io/badge/License-MITNC--1.1-red.svg)](../LICENSE)

[English](../README.md) · **简体中文**

</div>

---

**AutoHouse（ `ah` ）** 用 `< 1ms` AST 全局视野（ 强制 ）、双锚点受控修改与 30 轮持久化时光机，让 AI 接管复杂工程依然精准可控。

## 目录

- [核心亮点](#核心亮点)
- [产品架构](#产品架构)
- [模块分工](#模块分工)
- [快速上手](#快速上手)
- [路线图](#路线图)
- [文档导航](#文档导航)
- [项目作者](#项目作者)
- [许可协议](#许可协议)

---

## 核心亮点

- **`< 1ms` 全局视野**：每轮对话使用内存缓存 AST 结构与调用树（ `-e` / `-t` / `-s` ），告别盲读烧 Token。
- **双锚点精准修改**：强制校验 AST 边界、8 字符锚点与静态门禁（ `-c` ），零误伤写入。
- **零信任全量审计**：单 Subagent 逐文件流式深审（ `-f` ），有改动必重扫直至零问题。
- **30 轮时光机自愈**：`ah -u <ID>` 一键回滚任意回合，自动修复共享盘 `.git` 锁异常。
- **自成一派零残留**：不依赖系统语言环境；模块按需装配，`ah --purge` 一键干净自毁。

![MON Console 与 MANAGE 二级管理界面](./assets/ui-console-pair.svg)

---

## 产品架构

```mermaid
flowchart LR
    subgraph S1["1. 接入与宿主门禁"]
        CLI["终端 CLI ( 16 项指令 )"]
        AGY["Antigravity 4 钩子 + MON 面板"]
        MCP["标准 stdio MCP ( ah --mcp )"]
    end

    subgraph S2["2. IPC 与常驻守护"]
        DMN["鉴权 IPC + 800 MB SHA-256 缓存"]
        MGR["扩展管理 ( -i/-l/-p/--upgrade/--purge )"]
    end

    subgraph S3["3. 原生基座与 [py] AST"]
        FIN["-f 单 Subagent 深审 + Bash 暗改兜底"]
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

---

## 模块分工

非受管语言目录始终**没有任何扫描或修改限制**。

| 模块 | 安装 | 核心职责 | 未安装时表现 |
| :--- | :--- | :--- | :--- |
| **Base 基座** `ah` | `brew` / `install.ps1` | `-f` 全量审计、SHA-256 缓存、30 轮回滚（ `-n` / `-u` ）、`--mcp` | 默认自带 `10` 项基座能力 |
| **Python 包** `[py]` | `ah -l py` | AST 与调用树（ `-e/-t/-s/-r` ）、锚点修改（ `-c` ）、门禁发版（ `-b/-y` ） | 指令保留，调用提示 `ah -l py` |
| **宿主插件** `antigravity` | `ah -p antigravity` | 4 大门禁钩子、内联 TUI 卡片、`MON Console` 面板与规范同步 | CLI / MCP 照常，仅无 IDE 面板 |

---

## 快速上手

### 1. 安装基座

```bash
# macOS 与 Linux（ Homebrew ）
brew install <owner>/tap/auto-house
```

```powershell
# Windows（ PowerShell 5.1+ / pwsh ）
powershell -ExecutionPolicy ByPass -c "irm https://raw.githubusercontent.com/<owner>/auto-house/main/scripts/install.ps1 | iex"
```

### 2. 按需启用语言包、PyPI 注释包与插件

```bash
ah -l py                # 启用 [py] 语言包（ 离线注入 @ah 注释包 + 隔离版 ruff / basedpyright ）
pip install auto-house  # 亦可直接通过 pip 单独安装纯 @ah("...") Python 注释包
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
> **周额度余量利用**：当你的周额度即将重置且剩余较多时，不妨对项目运行一次 `-f` / `ah_final`，将即将清零的余量转化为全项目逐文件深度体检。

---

## 路线图

- [ ] **适配 Codex**：支持 Codex 宿主插件挂载与回合生命周期门禁。
- [ ] **新增 JS / TS 语言包**：支持 JavaScript / TypeScript 的 AST 全局视野、调用树与双锚点修改。

---

## 文档导航

| 文档 | 内容说明 |
| :--- | :--- |
| **[CLI 与 MCP 指令手册](./CLI_AND_MCP_CN.md)** | `16` 项指令对照、TUI 卡片预览、锚点修改与发版用法 |
| **[Python [py] 规范指南](./PYTHON_PACK_CN.md)** | `@ah` 注释包、PEP 与隔离检查器门禁、共享盘 `.git` 自愈 |
| **[UI 设计规范](./DESIGN.md)** | TUI 黑白荧光绿设计令牌与跨平台光学对齐算法 |
| **[VERSION.md](./VERSION.md)** | 各版本核心架构演进与变更记录 |

---

## 项目作者

[youba](mailto:youba@ebaai.win) & [Gemini Carbon](https://antigravity.google/blog/gemini-4-carbon-in-google-antigravity/)

---

## 许可协议

基于 **[MIT + No Capture License（ `MITNC-1.1` ）](../LICENSE)** 发布 — © 2026 EBA AI。
