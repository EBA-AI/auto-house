# AutoHouse CLI 与 MCP 1:1 指令手册

[← 返回首页](./README_CN.md) · [English](./CLI_AND_MCP.md) · **简体中文**

---

`ah` 终端 CLI 的全部 `16` 项指令在 `ah --mcp` 中均有严格 1:1 对应工具，外加 `1` 项仅面向 MCP 与宿主插件的单目标全库检索工具 `ah_global`（ 共 `17` 项 MCP 工具；所有 CLI 指令均可附加 `-j` / `--json` 输出结构化 JSON ）。

> [!NOTE]
> **指令不消失、缺包即提示策略**：即便尚未安装任何语言支持包或宿主插件，全部 **16** 项 CLI 参数与 **17** 项 MCP 工具在 `ah --help` 和 `tools/list` 中始终完整可见、绝不隐藏。在未装 `[py]` 时调用 Python 专属指令会立即返回明确引导：``Language support pack `py` ( Python ) is not installed yet ( run `ah -l py` or install `py` in MON Console -> MANAGE first )``。

## 1. Base 基座通用工具（ 10 CLI / 11 MCP —— 不装任何语言包与插件即可直接使用 ）

| CLI 指令 | MCP 工具名 | Antigravity UI | 核心职责 |
| :--- | :--- | :--- | :--- |
| `ah -f [<PATH>] [--final-reset]` | `ah_final` | 对话流 `-f` 卡片 | 跨语言全项目逐文件 SHA-256 缓存流式审计，未零修改读至 `is_last_file: true` 前硬锁死 `-n` 与 `-b` |
| *( 仅 MCP 与插件 )* | `ah_global` | 对话流 `GLB` 卡片 | 单目标宗旨 Subagent 全项目流式检索，除指定 `goal` 外一概忽略（ 绝不锁定或解锁 `-n` 与 `-b` ） |
| `ah -n [NOTE]` | `ah_end` / `@ah_round` | 末尾 `<agent-embed>` | 封存当前修改回合至 30 轮历史库（ 若命中已装语言包项目则同步执行静态门禁与 Git 自愈 ） |
| `ah -u [<ID>] [--force]` | `ah_undo` | 侧边栏 `HISTORY` | 查看最近 30 轮持久化修改记录，或一键回退工作区代码至 `<ID>` 之前 |
| `ah -i` | `ah_installed` | 侧边栏 `[2]` 胶囊 | 查询当前已安装的语言支持包列表 |
| `ah -l [<LANG>] [PY_SCOPE]` | `ah_language` | 侧边栏 `MANAGE` | 查看扩展目录，或安装/重装语言包、离线运行时 Wheel 与隔离版检查器 |
| `ah -p [<HOST>]` | `ah_plugin` | 侧边栏 `MANAGE` | 查看或安装/重装 AI 宿主插件（ 如 `antigravity` ） |
| `ah --monitor` | `ah_monitor` | 侧边栏 `MON Console` | 输出或渲染内存守护进程、已装语言包与 30 轮红绿 Diff 监控快照 |
| `ah --status` / `-m <MB>` / `--stop` | `ah_daemon` | 侧边栏 `[1]` 仪表 | 查询 SHA-256 缓存占用、动态调整内存上限（ 默认 `800 MB` ）或停止进程（ 默认闲置 `45` 分钟自动退出 ） |
| `ah --upgrade` | `ah_upgrade` | 侧边栏 `MANAGE` | 通过 Homebrew 或强制 SHA-256 校验的 GitHub Releases 自升级 `ah` 并自动同步已装语言包与插件 |
| `ah --purge [<TARGET>] [-y]` | `ah_purge` | 侧边栏两步 `PURGE` | 精准卸载单个语言包（ `py` ）/ 插件（ `antigravity` ），或全量零残留自毁卸载整个软件 |

## 2. Python `[py]` 语言包工具（ 6 项 —— 执行 `ah -l py` 后激活 ）

| CLI 指令 | MCP 工具名 | Antigravity UI | 核心职责 |
| :--- | :--- | :--- | :--- |
| `ah -e <PATH>` | `ah_elements` | 对话流 `-e` 卡片 | 扫描包、分类导入、全局变量、类、属性、方法、`!raises` 异常契约与 `<= 60` 字 `@ah` 摘要 |
| `ah -t <PATH>` | `ah_tree` | 对话流 `-t` 卡片 | 构建跨模块全局调用拓扑树（ 含 `@ref` 共享子树去重与 `↺` 递归环标记 ） |
| `ah -s / -sa / -st / -sat` | `ah_see` | 对话流 `-s` 卡片 | 查看指定符号、`file.py:L10-L60` 精确行段切片、默认折叠子定义逻辑岛（ 无省略号完整列出全部被折叠对象与 `@起-止` 行号；`<= 80` 行小脚本自动全量展开 ）或完整源码（ `-a` ），可组合剪枝调用树（ `-t` ） |
| `ah -r <SYM> <PATH>` | `ah_refs` | 对话流 `-r` 矩阵 | 跨模块词法作用域与类继承 MRO 精确符号引用定位（ 零注释/字符串误报 ） |
| `ah -c init\|pkg\|script\|add\|edit` | `ah_change` | 对话流 `-c` Diff | 可选克隆仓库模板初始化、建包、建脚本、兄弟紧邻新增与 8 字符双锚点局部编辑 |
| `ah -b [--check-only]` / `ah -y` | `ah_build` | 对话流 `-b` 流水线 | PEP 8 空行格式化、全套静态 + `ruff` / `basedpyright` 门禁、打包 `dist/` 及两步式 GitHub 发版 |

## 3. 对话流内联可视化卡片预览（ Antigravity 插件 ）

### `-e Elements` 结构扫描与 `-t Tree` 调用拓扑
![Elements and Call Tree Cards](./assets/ui-elements-tree.svg)

### `-c Change` 双锚点红绿 Diff 与 `-n End` 回合封版卡片
![Scoped Change Diff and Round End Summary](./assets/ui-change-end.svg)

### `-b Build` 四阶段静态门禁与两步式发版流水线
![AST Formatting and Build Gate](./assets/ui-build-gate.svg)

## 4. 常用工作流示例

### 可选项目初始化与双锚点局部修改（ 需已安装 `[py]` ）

```bash
# 可选：在已 clone 的 GitHub 空仓库中初始化标准项目（ 自动读取 origin 写入 [project.urls] ）
ah -c init ./ebaai-server-core --author-name "youba" --author-email "youba@ebaai.win" --summary "Core API service"

# 创建子包与模块脚本
ah -c pkg ebaai_server_core/ledger ./ebaai-server-core --summary "Ledger domain package"
ah -c script ebaai_server_core/ledger/wallet.py ./ebaai-server-core --summary "Wallet operations" <<'EOF'
@ah("Open initialized wallet record")
def wallet_open(uid: int) -> dict[str, int]:
    return {"uid": uid, "balance": 0}
EOF

# 锚定 `wallet_open` 紧邻插入同前缀函数，并执行 8 字符首尾双锚点修改
ah -c add wallet_open ./ebaai-server-core <<'EOF'
@ah("Credit positive amount into wallet")
def wallet_credit(wallet: dict[str, int], cents: int) -> int:
    wallet["balance"] += cents
    return wallet["balance"]
EOF

ah -c edit wallet_credit ./ebaai-server-core --lines 13-14 --head 'wallet["' --tail 'alance"]' <<'EOF'
    if cents <= 0:
        raise ValueError("cents must be positive")
    wallet["balance"] += cents
    return wallet["balance"]
EOF
```

### 跨语言全项目逐文件顺序审计闭环（ `-f` ）

```bash
# 不限是否为 Python 项目；依托 SHA-256 缓存按 780 行 / 40 KB 切片从头读到尾。
# 一旦启动，未零修改读完 `is_last_file: true` 前硬锁死 `-n` 与 `-b`（ Antigravity 下自动隔离至单 Subagent 并兜底捕获原生与 Bash 修改 ）。
ah -f ./any-project
ah -f --final-reset ./any-project
```

> [!TIP]
> - **周额度余量利用**：当你的周额度即将重置且剩余较多时，不妨对项目运行一次 `-f` / `ah_final`，将即将清零的余量转化为全项目逐文件深度体检。
> - **紧急救场切勿调用**：线上抢修或紧急救场时，请勿调用 `-f` / `ah_final` 与 `ah_global` 命令（ 逐文件全量流式扫描更耗时，紧急定位修改请直接使用毫秒级 `-e` / `-t` / `-s` / `-r` / `-c` ）。

### 两步式 GitHub 构建发版（ `-b` -> `-y` ）

```bash
ah -b --check-only ./ebaai-server-core   # 仅跑空行规范化 + PEP / @ah / ruff / basedpyright 静态门禁
ah -b ./ebaai-server-core                # 第一步：校验版本号高于 HEAD + 打包 dist/ + Git 自愈 + git add -A 待确认
ah -y ./ebaai-server-core                # 第二步：自动提交 "Upgrade to <版本号>" 并 git push
```

### 按对象精准卸载或全量零残留自毁卸载（ `--purge` ）

> [!WARNING]
> 为防止单字母手误清零长期历史记录，`--purge` **严禁缩写**（ `-p` 仅归属 `--plugin` ）。

```bash
ah --purge py            # 仅卸载 [py] 语言包、隔离检查器与已注入 Wheel，并从已装插件中剥离 [py] 规则
ah --purge antigravity   # 仅卸载 Antigravity 插件目录（ 保留语言包与 30 轮修改历史 ）
ah --purge -y            # 全量自毁：停守护进程、卸语言包与插件、清 PATH 与 ~/.autohouse 并删除 ah 自身
```

## 文档导航

| 文档 | 内容说明 |
| :--- | :--- |
| **[Python [py] 规范指南](./PYTHON_PACK_CN.md)** | `@ah` 注释包、PEP 与隔离检查器门禁、共享盘 `.git` 自愈 |
| **[UI 设计规范](./DESIGN.md)** | TUI 黑白荧光绿设计令牌与跨平台光学对齐算法 |
| **[VERSION.md](./VERSION.md)** | 各版本核心架构演进与变更记录 |
