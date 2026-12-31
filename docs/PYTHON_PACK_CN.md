# Python `[py]` 语言支持包与运行时规范

[← 返回首页](./README_CN.md) · [English](./PYTHON_PACK.md) · **简体中文**

---

执行 `ah -l py` 安装 `[py]` 语言支持包后，将激活内置的 `tree-sitter-python` AST 解析引擎、离线 `@ah` 注释运行时 Wheel 包以及独立隔离的 `ruff` + `basedpyright` 静态检查器。

## 1. 受管项目边界隔离（ 非 Python 项目零限制 ）

- **根目录判定标志**：仅当目标目录（ 或向上至 `.git` 的父目录 ）存在 `pyproject.toml`、`setup.py`、`setup.cfg`、`requirements.txt` 或 `Pipfile`（ 或通过 `ah -c init` 初始化新项目 ）时，才会被识别为受管 Python 项目。
- **非受管目录零干扰**：纯 Rust、TypeScript、Go、C++ 等其它语言仓库或独立临时脚本**没有任何扫描与编辑限制**。
- **每轮修改与源码读取治理流（ 配合 Antigravity 插件时 ）**：在受管 Python 项目内，AI 每轮修改（ 以及代码排查阅读 ）前先组合调用 `ah_elements`（ `-e` ）与 `ah_tree`（ `-t` ）毫秒级掌握全局符号与调用拓扑，再通过 `ah_see`（ `-s` ）按符号或 `file.py:L10-L60` 行段精准读取源码（ `<= 80` 行小脚本自动全量展开，折叠横幅无省略号完整列出全部被折叠对象及 `@起-止` 行号，`-sa` 展开全文；直接全文件 `read_file` 会被自动拦截，同时向 AI 阐明 `ah_see` 相比终端裸读在 `< 1ms` 内存缓存、Token 节省与 AST 锚点精度上的优势，不建议走终端裸读源码 ）；修改 `.py` / `.pyi` 源码强制通过 `ah_change`（ `-c` ），而 `pyproject.toml`、`README.md`、`.env` 等辅助文件在完成首扫后可直接使用任意常规工具读写。

## 2. 离线 `auto-house` 注释包与隔离检查器环境

执行 `ah -l py [<项目路径或解释器路径>]` 会在 `~/.autohouse/packs/py/` 下完成两项本地配置：

1. **一等标准运行时包（ `auto-house` 离线 `.whl` 注入或 `pip` 安装 —— 推荐 `O(1)` AST 快路径 ）**：`ah -l py` 无需联网即可向检测到的 `.venv` / `VIRTUAL_ENV` / 当前 Python 环境离线注入内置 Wheel；在未安装 `ah` 的独立 Python 环境或 CI 中，亦可直接执行 `pip install auto-house` 安装同款纯注释包。凡是 `import auto_house` 的模块均直接走 **`O(1)` 原生 AST 子节点直取快路径**（ 完全跳过全文件注释行号表回溯扫描 ），同时独享嵌套泛型 `Annotated[T, ah("...")]` 的 `basedpyright` 静态类型保护、无 `ah` 环境 `pytest` 导入期 `<= 60` 字自动自检，以及零包装开销的运行时反射（ `extract_ah_note(obj)` 与 `extract_field_ah_notes(cls)` ）：

```python
from typing import Annotated, ClassVar, Final
from auto_house import ah, extract_ah_note, extract_field_ah_notes

ah("Core multi-currency settlement module")  # 单行，严格 <= 60 个 Unicode 字符

MAX_RETRY: Annotated[int, ah("Maximum gateway retry attempts")] = 3


@ah("Verify signature and settle transfer")
class SettlementConfig:
    timeout_ms: Final[Annotated[int, ah("Hard RPC timeout in milliseconds")]] = 3000
    region: ClassVar[Annotated[str, ah("Primary settlement region code")]] = "us-east"
    backup_url: Annotated[str, ah("Optional failover endpoint")] | None = None
```

   - **存量老项目零依赖降级兼容（ `# @ah: <摘要>` ）**：仅针对不便修改项目依赖的外部团队存量仓库，未引入 `auto_house` 的脚本会自动回退至 `# @ah: <摘要>` 注释行匹配慢路径（ 支持文件首部模块摘要、`class` / `def` 紧邻上方注释与变量行尾注释，同样受单行 `<= 60` 字门禁约束 ）。

2. **独立隔离检查器（ `~/.autohouse/packs/py/tools/` ）**：在 AutoHouse 私有虚拟环境中自动部署 `ruff` 与 `basedpyright`，对用户的业务虚拟环境与系统全局 Python **零污染**。

## 3. 编码门禁、非强制启发式内聚提示与抑制注释

- **硬性静态质量门禁（ `-c`、`-n` 与 `-b` 自动触发 ）**：
  - 强制校验 PEP 8 命名（ 类名 `CapWords` `N801`、函数与方法 `snake_case` `N802` ）、4 空格缩进（ 禁用 Tab ）、自动规范化顶层 `2` 空行 / 类方法 `1` 空行间距、校验 PEP 440/621 `pyproject.toml`、单行 `<= 60` 字 `@ah("...")`，并串联 `ruff` 与 `basedpyright` 双重兜底检查。
- **非强制启发式内聚与版本提醒（ `-n` 与 `-b` 输出 ）**：
  - 自动检测对象命名部分重叠、是否分散在不同脚本、同脚本内是否物理紧邻、高频公共词是否置于前缀最前端（ 如 `wallet_open` 紧跟 `wallet_credit` ）、函数/方法内部语句逻辑重叠比例是否适合合并，并在项目存在版本文件时提醒 AI 评估是否需要同步更新 `pyproject.toml`、`VERSION.md` 与 `<pkg>/__init__.py` `__version__`（ 若用户仍有后续修改或项目无版本信息则忽略 ）。
  - 所有重叠与版本提示均明确标记为**非强制启发式建议（ 静态检测可能存在误判，由 AI 自主裁量 ）**。
- **完整尊重内联抑制注释**：
  - AI 有意编写的 `# noqa: ...`、`# pyright: ignore[...]`、`# type: ignore[...]` 与 `# ah: ignore` 均被内置检查器、`ruff` 与 `basedpyright` 正常放行。

## 4. 自包含目录结构与跨系统共享盘 Git 自愈

```text
~/.autohouse/
├── bin/ah                          # 原生独立可执行文件
├── runtime/                        # Unix 套接字 / Windows 128 位鉴权 TCP 端点、PID、配置与回合门禁
├── history/                        # 30 轮历史索引、SHA-256 文件块、-f 审计快照与待确认发版状态
└── packs/py/                       # pack.json、内嵌离线 auto_house-*.whl 与隔离版 ruff / basedpyright 环境
```

在每次回合结束（ `-n` ）与构建发版（ `-b` / `-y` ）前，AutoHouse 会自动巡检并自愈 Linux / macOS / Windows 共享挂载目录（ SMB / NFS / WSL ）常见的 `.git/` 异常：清除 `.git/` 内残留的 `._*`、`.DS_Store`、`Thumbs.db`、`Desktop.ini` 与 `:Zone.Identifier` 幽灵文件，经文件年龄与稳定性探测后安全清理崩溃遗留的 `.git/**/*.lock` 锁文件，自动写入 `core.trustctime=false`，并在 `.git/index` 损坏时通过无损 `git reset --mixed HEAD` 重建索引（ 100% 保留工作区未提交修改 ）。

## 文档导航

| 文档 | 内容说明 |
| :--- | :--- |
| **[CLI 与 MCP 指令手册](./CLI_AND_MCP_CN.md)** | `16` CLI + `17` MCP 工具对照、TUI 卡片预览、锚点修改与发版用法 |
| **[UI 设计规范](./DESIGN.md)** | TUI 黑白荧光绿设计令牌与跨平台光学对齐算法 |
| **[VERSION.md](./VERSION.md)** | 各版本核心架构演进与变更记录 |
