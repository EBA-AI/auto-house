use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use auto_house::cache::MemoryCache;
use auto_house::daemon::DaemonStatus;
use auto_house::formatter::format_project_compact;
use auto_house::model::ProjectScanResult;
use auto_house::parser::parse_python_source;
use auto_house::scanner::scan_project;
use tempfile::TempDir;

fn short_ipc_tempdir() -> TempDir {
    let base = if cfg!(unix) {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    };
    tempfile::Builder::new()
        .prefix("ah_t_")
        .tempdir_in(base)
        .unwrap()
}

fn seed_py_pack_dir(home: &std::path::Path) {
    let py_dir = home.join("packs").join("py");
    fs::create_dir_all(&py_dir).unwrap();
    fs::write(
        py_dir.join("pack.json"),
        r#"{"code":"py","name":"Python","version":"0.7.0","installed_unix_ms":1,"source":"embedded"}"#,
    )
    .unwrap();
}

#[test]
fn test_ah_annotations_and_strict_no_legacy_fallback() {
    let src = r#"#!/usr/bin/env python3
# -*- coding: utf-8 -*-
'''旧版模块三引号文档：绝不应再被提取'''

import os
import pandas as pd
from typing import TYPE_CHECKING, Annotated, Optional
from auto_house import ah

ah("订单处理核心模块")

if TYPE_CHECKING:
    from decimal import Decimal

__all__ = ['OrderService', 'create_order']

API_ENDPOINT: Annotated[str, ah("订单网关地址（含#号）")] = "https://api.example.com/v1/#orders"  # 旧#注释应被忽略
RETRY_CONFIG: dict[str, float] = {  # 未用 Annotated ah 的变量不应有注释
    "max_retries": 3,
    "backoff": 1.5,
}
NO_COMMENT_VAR = ["item_a"]

@ah("创建订单顶层异步接口")
@router.post(
    "/orders",  # 路由路径
    status_code=201,
)
async def create_order(req: OrderReq, timeout: int = 30) -> Order:
    '''旧版函数三引号注释应彻底忽略'''
    def _nested_helper():
        raise RuntimeError("inner error should not leak")

    if timeout <= 0:
        raise ValueError("invalid timeout")
    try:
        pass
    except Exception as exc:
        raise CustomOrderError("failed") from exc


@dataclass(frozen=True)
@ah("订单业务服务类")
class OrderService(BaseService, Generic[T]):
    '''旧版类三引号注释应彻底忽略'''
    default_currency: Annotated[str, ah("默认结算币种")] = "CNY"
    max_items: Annotated[int, Field(gt=0), ah("最大商品条目数")]
    legacy_attr: int = 1  # 旧属性#注释应彻底忽略

    @ah("初始化订单服务实例")
    def __init__(self, db: Session) -> None:
        """旧版构造函数三引号注释应彻底忽略"""
        self.db: Annotated[Session, ah("数据库会话句柄")] = db  # 旧#注释忽略
        self.repo = OrderRepo(db)  # 无 Annotated ah 则无注释

    @staticmethod
    def helper(self_looking_arg: int) -> int:
        '''无 @ah 的方法注释应为 None'''
        return self_looking_arg

    def stream_items(self):
        yield 1


if __name__ == '__main__':
    TEMP_LOCAL = 123
"#;

    let parsed = parse_python_source(src).expect("should parse @ah annotated Python source");

    // Module summary comes strictly from `ah("订单处理核心模块")`, ignoring '''...'''
    assert_eq!(parsed.docstring.as_deref(), Some("订单处理核心模块"));
    assert!(parsed.has_main_entry);
    assert_eq!(
        parsed.exports_all,
        Some(vec!["OrderService".to_string(), "create_order".to_string()])
    );

    // Module variables: Annotated[str, ah(...)] unwraps to `str` + comment; legacy `#` is ignored!
    assert_eq!(parsed.variables.len(), 3);
    assert_eq!(parsed.variables[0].name, "API_ENDPOINT");
    assert_eq!(parsed.variables[0].type_annotation.as_deref(), Some("str"));
    assert_eq!(
        parsed.variables[0].comment.as_deref(),
        Some("订单网关地址（含#号）")
    );
    assert_eq!(parsed.variables[1].name, "RETRY_CONFIG");
    assert_eq!(parsed.variables[1].comment, None);
    assert_eq!(parsed.variables[2].name, "NO_COMMENT_VAR");
    assert_eq!(parsed.variables[2].comment, None);

    // Function: `@ah(...)` becomes docstring and is NOT duplicated in `decorators`
    assert_eq!(parsed.functions.len(), 1);
    let func = &parsed.functions[0];
    assert_eq!(func.name, "create_order");
    assert!(func.is_async);
    assert_eq!(func.docstring.as_deref(), Some("创建订单顶层异步接口"));
    assert_eq!(
        func.decorators,
        vec!["@router.post(\"/orders\", status_code=201)"]
    );
    assert_eq!(func.raises, vec!["ValueError", "CustomOrderError"]);

    // Class: `@ah(...)` extracted regardless of position relative to `@dataclass`
    assert_eq!(parsed.classes.len(), 1);
    let cls = &parsed.classes[0];
    assert_eq!(cls.name, "OrderService");
    assert_eq!(cls.docstring.as_deref(), Some("订单业务服务类"));
    assert_eq!(cls.decorators, vec!["@dataclass(frozen=True)"]);
    assert_eq!(cls.class_attributes.len(), 3);
    assert_eq!(
        cls.class_attributes[0].type_annotation.as_deref(),
        Some("str")
    );
    assert_eq!(
        cls.class_attributes[0].comment.as_deref(),
        Some("默认结算币种")
    );
    // Multi-metadata Annotated preserves `Field(gt=0)` while stripping `ah(...)`
    assert_eq!(
        cls.class_attributes[1].type_annotation.as_deref(),
        Some("Annotated[int, Field(gt=0)]")
    );
    assert_eq!(
        cls.class_attributes[1].comment.as_deref(),
        Some("最大商品条目数")
    );
    assert_eq!(cls.class_attributes[2].comment, None);

    // Instance attributes
    assert_eq!(cls.instance_attributes.len(), 2);
    assert_eq!(cls.instance_attributes[0].name, "db");
    assert_eq!(
        cls.instance_attributes[0].type_annotation.as_deref(),
        Some("Session")
    );
    assert_eq!(
        cls.instance_attributes[0].comment.as_deref(),
        Some("数据库会话句柄")
    );
    assert_eq!(cls.instance_attributes[1].name, "repo");
    assert_eq!(cls.instance_attributes[1].comment, None);

    // Methods: `__init__` has `@ah`, `helper` has legacy '''...''' which must be None!
    assert_eq!(cls.methods.len(), 3);
    assert_eq!(
        cls.methods[0].docstring.as_deref(),
        Some("初始化订单服务实例")
    );
    assert_eq!(cls.methods[1].docstring, None);
    assert!(cls.methods[2].is_generator);
}

#[test]
fn test_strict_60_char_single_line_validation_and_cli_rejection() {
    // Exact 60 Unicode chars (Chinese) -> allowed
    let exact_60 = "中".repeat(60);
    let ok_src =
        format!("from auto_house import ah\n@ah(\"{exact_60}\")\ndef ok_fn():\n    pass\n");
    let ok_parsed = parse_python_source(&ok_src).expect("60 chars must succeed");
    assert_eq!(
        ok_parsed.functions[0].docstring.as_deref(),
        Some(exact_60.as_str())
    );

    // 61 Unicode chars -> rejected!
    let over_61 = "中".repeat(61);
    let over_src =
        format!("from auto_house import ah\n@ah(\"{over_61}\")\ndef bad_fn():\n    pass\n");
    let err_over = parse_python_source(&over_src).unwrap_err().to_string();
    assert!(
        err_over.contains("exceeds 60 characters (got 61 chars)"),
        "unexpected error: {err_over}"
    );

    // Newline (escaped `\n` or multiline string) -> rejected!
    let nl_src = "from auto_house import ah\n@ah(\"第一行\\n第二行\")\ndef bad():\n    pass\n";
    assert!(
        parse_python_source(nl_src)
            .unwrap_err()
            .to_string()
            .contains("newlines are forbidden")
    );

    // Empty / whitespace -> rejected!
    let empty_src = "from auto_house import ah\n@ah(\"   \")\ndef bad():\n    pass\n";
    assert!(
        parse_python_source(empty_src)
            .unwrap_err()
            .to_string()
            .contains("cannot be empty")
    );

    // Dynamic f-string -> rejected!
    let fstr_src = "from auto_house import ah\n@ah(f\"动态{x}\")\ndef bad():\n    pass\n";
    assert!(
        parse_python_source(fstr_src)
            .unwrap_err()
            .to_string()
            .contains("f-string interpolation is forbidden")
    );

    // Misplaced `ah("...")` inside function or class body -> rejected with helpful decorator hint!
    let misplaced_fn = "from auto_house import ah\ndef foo():\n    ah(\"写进函数体内部了\")\n";
    assert!(
        parse_python_source(misplaced_fn)
            .unwrap_err()
            .to_string()
            .contains("place @ah(\"...\") as a decorator above `def` instead")
    );

    // CLI exits non-zero with file & line error when scanning a project with >60 char `@ah`
    let dir = TempDir::new().unwrap();
    seed_py_pack_dir(dir.path());
    fs::write(dir.path().join("bad_mod.py"), &over_src).unwrap();
    let ah_bin = env!("CARGO_BIN_EXE_ah");
    let cli_out = Command::new(ah_bin)
        .env("AH_HOME", dir.path())
        .args(["--no-daemon", "-e"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(!cli_out.status.success());
    let stderr = String::from_utf8_lossy(&cli_out.stderr);
    assert!(stderr.contains("bad_mod.py"), "stderr: {stderr}");
    assert!(stderr.contains("exceeds 60 characters"), "stderr: {stderr}");
}

#[test]
fn test_project_packages_and_ai_compact_format_compression() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    fs::create_dir_all(root.join("app/services")).unwrap();
    fs::create_dir_all(root.join("app/models")).unwrap();
    fs::create_dir_all(root.join(".venv/lib/site-packages/fakepkg")).unwrap();

    fs::write(
        root.join(".venv/lib/site-packages/fakepkg/__init__.py"),
        "SHOULD_BE_IGNORED = True\n",
    )
    .unwrap();
    fs::write(root.join("app/._order.py"), b"\x00\x05\x16\x07binary").unwrap();

    fs::write(
        root.join("main.py"),
        "from auto_house import ah\nah('入口脚本')\nimport sys\nfrom app.services.order import run_order\n\nif __name__ == '__main__':\n    pass\n",
    )
    .unwrap();
    fs::write(
        root.join("app/__init__.py"),
        "from typing import Annotated\nfrom auto_house import ah\nah('App根包')\nVERSION: Annotated[str, ah('版本号')] = '1.0'\n",
    )
    .unwrap();
    fs::write(root.join("app/models/__init__.py"), "").unwrap();
    fs::write(
        root.join("app/models/user.py"),
        "from typing import Annotated\nfrom pydantic import BaseModel\nfrom auto_house import ah\n@ah('用户模型')\nclass User(BaseModel):\n    id: Annotated[int, ah('用户主键')]\n",
    )
    .unwrap();
    fs::write(root.join("app/services/__init__.py"), "").unwrap();
    fs::write(
        root.join("app/services/order.py"),
        "import json\nimport httpx\nfrom auto_house import ah\nfrom ..models.user import User as UserModel\n\n@trace_call\n@ah('执行订单')\nasync def run_order(u: UserModel) -> bool:\n    '''旧docstring不输出'''\n    raise ValueError('bad')\n",
    )
    .unwrap();

    let cache = Mutex::new(MemoryCache::new(100));
    let res = scan_project(root, &cache).unwrap();

    assert_eq!(res.summary.package_count, 4);
    assert_eq!(res.summary.module_count, 6);

    let ai_text = format_project_compact(&res);
    let pretty_json = serde_json::to_string_pretty(&res).unwrap();

    // Verify all critical structural elements and inline `# <ah summary>` appear in AI compact output
    assert!(ai_text.contains("[pkg app.services]"));
    assert!(ai_text.contains("deps.3rd: auto_house, httpx"));
    assert!(ai_text.contains("use.int: app.models.user:User as UserModel @4"));
    assert!(ai_text.contains("var VERSION: str = '1.0' @4  # 版本号"));
    assert!(ai_text.contains("class User(BaseModel) @4-6  # 用户模型"));
    assert!(ai_text.contains("attr id: int @6  # 用户主键"));
    assert!(ai_text.contains("@trace_call"));
    assert!(!ai_text.contains("@ah("));
    assert!(!ai_text.contains("旧docstring不输出"));
    assert!(ai_text.contains(
        "async def run_order(u: UserModel) -> bool @6-10 !raises[ValueError]  # 执行订单"
    ));
    assert!(ai_text.contains("[mod main.py] (main) [main]  # 入口脚本"));

    // AI compact text must be drastically smaller than pretty JSON (> 55% byte reduction)
    assert!(
        ai_text.len() * 2 < pretty_json.len(),
        "Expected major compression: compact={} bytes vs json={} bytes",
        ai_text.len(),
        pretty_json.len()
    );
}

#[test]
fn test_lru_byte_budget_eviction() {
    let parsed_a = Arc::new(parse_python_source("A = 1\n").unwrap());
    let parsed_b = Arc::new(parse_python_source("B = 2\n").unwrap());
    let parsed_c = Arc::new(parse_python_source("C = 3\n").unwrap());

    let single_est = parsed_a.estimated_heap_bytes() + 120;
    let mut cache = MemoryCache::with_max_bytes(single_est * 2);

    let p1 = PathBuf::from("a.py");
    let p2 = PathBuf::from("b.py");
    let p3 = PathBuf::from("c.py");

    cache.insert(p1.clone(), [1u8; 32], parsed_a);
    cache.insert(p2.clone(), [2u8; 32], parsed_b);
    assert!(cache.get_if_fresh(&p1, &[1u8; 32]).is_some());

    cache.insert(p3, [3u8; 32], parsed_c);
    assert!(cache.stats().used_bytes <= cache.stats().max_bytes);
    assert!(cache.stats().total_evictions >= 1);
    assert!(cache.get_if_fresh(&p1, &[1u8; 32]).is_some());
    assert!(cache.get_if_fresh(&p2, &[2u8; 32]).is_none());
}

#[test]
fn test_cli_default_compact_and_json_modes_plus_idle_shutdown() {
    let ah_bin = env!("CARGO_BIN_EXE_ah");
    let proj_dir = TempDir::new().unwrap();
    let home_dir = short_ipc_tempdir();
    seed_py_pack_dir(home_dir.path());

    fs::write(
        proj_dir.path().join("alpha.py"),
        "from typing import Annotated\nfrom auto_house import ah\nX: Annotated[int, ah('初始X')] = 10\n",
    )
    .unwrap();
    fs::write(
        proj_dir.path().join("beta.py"),
        "from auto_house import ah\n@ah('问候函数')\ndef greet(name: str) -> str:\n    return name\n",
    )
    .unwrap();

    // 1. Default CLI output (`ah -e <path>`) -> AI ultra-compact text!
    let out1 = Command::new(ah_bin)
        .env("AH_HOME", home_dir.path())
        .env("AH_IDLE_TIMEOUT_SECS", "2")
        .arg("-e")
        .arg(proj_dir.path())
        .output()
        .unwrap();
    assert!(
        out1.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let text1 = String::from_utf8_lossy(&out1.stdout);
    assert!(text1.contains("cache: 0hit/2miss"));
    assert!(text1.contains("var X: int = 10 @3  # 初始X"));
    assert!(text1.contains("def greet(name: str) -> str @2-4  # 问候函数"));

    // 2. Programmatic JSON mode (`ah --elements <path> --json`) -> hits 100% SHA-256 memory cache!
    let out2 = Command::new(ah_bin)
        .env("AH_HOME", home_dir.path())
        .env("AH_IDLE_TIMEOUT_SECS", "2")
        .args(["--elements"])
        .arg(proj_dir.path())
        .arg("--json")
        .output()
        .unwrap();
    assert!(out2.status.success());
    let scan2: ProjectScanResult = serde_json::from_slice(&out2.stdout).unwrap();
    assert_eq!(scan2.summary.cache_hits, 2);
    assert_eq!(scan2.summary.cache_misses, 0);

    // 3. Modify ONLY `alpha.py` -> `beta.py` hits cache, `alpha.py` re-parsed
    fs::write(
        proj_dir.path().join("alpha.py"),
        "from typing import Annotated\nfrom auto_house import ah\nX: Annotated[int, ah('修改后的X')] = 99\n",
    )
    .unwrap();
    let out3 = Command::new(ah_bin)
        .env("AH_HOME", home_dir.path())
        .env("AH_IDLE_TIMEOUT_SECS", "2")
        .arg("-e")
        .arg(proj_dir.path())
        .arg("-j")
        .output()
        .unwrap();
    assert!(out3.status.success());
    let scan3: ProjectScanResult = serde_json::from_slice(&out3.stdout).unwrap();
    assert_eq!(scan3.summary.cache_hits, 1);
    assert_eq!(scan3.summary.cache_misses, 1);

    // 4. Verify 800 MB default budget, then test live memory update (`ah -m 512 -j`)
    let def_status_out = Command::new(ah_bin)
        .env("AH_HOME", home_dir.path())
        .env("AH_IDLE_TIMEOUT_SECS", "2")
        .args(["--status", "-j"])
        .output()
        .unwrap();
    assert!(def_status_out.status.success());
    let def_status: DaemonStatus = serde_json::from_slice(&def_status_out.stdout).unwrap();
    assert_eq!(def_status.max_memory_mb, 800);

    let mem_out = Command::new(ah_bin)
        .env("AH_HOME", home_dir.path())
        .env("AH_IDLE_TIMEOUT_SECS", "2")
        .args(["-m", "512", "-j"])
        .output()
        .unwrap();
    assert!(mem_out.status.success());
    let status_after_mem: DaemonStatus = serde_json::from_slice(&mem_out.stdout).unwrap();
    assert!(status_after_mem.running);
    assert_eq!(status_after_mem.max_memory_mb, 512);

    // 5. Wait > 2s idle -> daemon releases memory and self-terminates
    thread::sleep(Duration::from_millis(2400));

    let status_out = Command::new(ah_bin)
        .env("AH_HOME", home_dir.path())
        .env("AH_IDLE_TIMEOUT_SECS", "2")
        .args(["--status", "--json"])
        .output()
        .unwrap();
    assert!(status_out.status.success());
    let final_status: DaemonStatus = serde_json::from_slice(&status_out.stdout).unwrap();
    assert!(!final_status.running);
    assert_eq!(final_status.max_memory_mb, 512);
}

#[test]
fn test_windows_tcp_loopback_authenticated_ipc_transport() {
    let ah_bin = env!("CARGO_BIN_EXE_ah");
    let proj_dir = TempDir::new().unwrap();
    let home_dir = TempDir::new().unwrap();
    seed_py_pack_dir(home_dir.path());

    fs::write(
        proj_dir.path().join("win_mod.py"),
        "from typing import Annotated\nfrom auto_house import ah\nPORT: Annotated[int, ah('服务端口')] = 8080\n",
    )
    .unwrap();

    // Force Windows TCP + 128-bit session token IPC transport (`AH_IPC_TCP=1`)
    let out1 = Command::new(ah_bin)
        .env("AH_HOME", home_dir.path())
        .env("AH_IPC_TCP", "1")
        .env("AH_IDLE_TIMEOUT_SECS", "15")
        .arg("-e")
        .arg(proj_dir.path())
        .output()
        .unwrap();
    assert!(
        out1.status.success(),
        "TCP IPC scan failed: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let text1 = String::from_utf8_lossy(&out1.stdout);
    assert!(text1.contains("cache: 0hit/1miss"));
    assert!(text1.contains("var PORT: int = 8080 @3  # 服务端口"));

    let st_out = Command::new(ah_bin)
        .env("AH_HOME", home_dir.path())
        .env("AH_IPC_TCP", "1")
        .arg("--status")
        .output()
        .unwrap();
    assert!(st_out.status.success());
    let st_text = String::from_utf8_lossy(&st_out.stdout);
    assert!(st_text.contains("daemon: running"));
    assert!(st_text.contains("tcp://127.0.0.1:"));

    let out2 = Command::new(ah_bin)
        .env("AH_HOME", home_dir.path())
        .env("AH_IPC_TCP", "1")
        .arg("-e")
        .arg(proj_dir.path())
        .output()
        .unwrap();
    assert!(out2.status.success());
    assert!(String::from_utf8_lossy(&out2.stdout).contains("cache: 1hit/0miss"));

    let stop_out = Command::new(ah_bin)
        .env("AH_HOME", home_dir.path())
        .env("AH_IPC_TCP", "1")
        .arg("--stop")
        .output()
        .unwrap();
    assert!(stop_out.status.success());
    assert!(String::from_utf8_lossy(&stop_out.stdout).contains("daemon: stopped"));
}

#[test]
fn test_real_world_optimizations_type_alias_ctor_priority_and_summarization() {
    let src = r#"
from typing import TYPE_CHECKING, Annotated, Literal
from auto_house import ah
import re

type EffectCode = Annotated[str, ah("效果代码别名")]
type Pair[T] = tuple[T, T]

if TYPE_CHECKING:
    type TaskCode = str
    type OnlyInTypeChecking = int
else:
    TaskCode = Literal["a", "b",]

ONE_TUPLE = (0,)
TWO_TUPLE = ("a", "b",)
PRESERVE_SPACES = "keep   three   spaces,)"
BIG_FROZEN = frozenset({
    "alpha_01", "alpha_02", "alpha_03", "alpha_04", "alpha_05",
    "alpha_06", "alpha_07", "alpha_08", "alpha_09", "alpha_10",
    "alpha_11", "alpha_12", "alpha_13", "alpha_14", "alpha_15",
},)
LONG_REGEX = re.compile(
    r"^(?:very_long_pattern_segment_one|very_long_pattern_segment_two|very_long_pattern_segment_three|"
    r"very_long_pattern_segment_four|very_long_pattern_segment_five|very_long_pattern_segment_six)$",
    re.IGNORECASE,
)
LONG_UA = (
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) "
    "AppleWebKit/537.36 (KHTML, like Gecko) "
    "Chrome/136.0.0.0 Safari/537.36 AutoHouse/1.0.0-extra-padding-to-exceed-140-chars"
)

@dataclass
class Slot:
    rotating: Annotated[bool, ah("是否轮换中")] = False

    def _prune_before_init(self) -> None:
        self._pending = retained_local_var
        self._last_err = f"{exc}"
        self.rotating = True
        self._lazy_only = 42

    def __init__(self) -> None:
        self._pending: Annotated[deque[str], ah("构造器初始队列")] = deque()
        self._last_err: Annotated[str, ah("最近一次错误")] | None = None
"#;

    let parsed = parse_python_source(src).expect("should parse Python 3.12+ constructs");

    let find_var = |name: &str| {
        parsed
            .variables
            .iter()
            .find(|v| v.name == name)
            .unwrap_or_else(|| panic!("missing variable {name}"))
    };

    // 1. PEP 695 `type X = Annotated[str, ah(...)]` unwraps to `str` + comment!
    let eff = find_var("EffectCode");
    assert_eq!(eff.type_annotation.as_deref(), Some("TypeAlias"));
    assert_eq!(eff.value.as_deref(), Some("str"));
    assert_eq!(eff.comment.as_deref(), Some("效果代码别名"));

    let pair = find_var("Pair");
    assert_eq!(pair.type_annotation.as_deref(), Some("TypeAlias"));
    assert_eq!(pair.value.as_deref(), Some("tuple[T, T]"));

    let task_vars: Vec<_> = parsed
        .variables
        .iter()
        .filter(|v| v.name == "TaskCode")
        .collect();
    assert_eq!(task_vars.len(), 1);
    assert_eq!(task_vars[0].value.as_deref(), Some("Literal[\"a\", \"b\"]"));
    assert_eq!(
        find_var("OnlyInTypeChecking").type_annotation.as_deref(),
        Some("TypeAlias")
    );

    assert_eq!(find_var("ONE_TUPLE").value.as_deref(), Some("(0,)"));
    assert_eq!(
        find_var("TWO_TUPLE").value.as_deref(),
        Some("(\"a\", \"b\")")
    );
    assert_eq!(
        find_var("PRESERVE_SPACES").value.as_deref(),
        Some("\"keep   three   spaces,)\"")
    );

    assert_eq!(
        find_var("BIG_FROZEN").value.as_deref(),
        Some("frozenset(<set: 15 items>)")
    );
    let regex_val = find_var("LONG_REGEX").value.as_deref().unwrap();
    assert!(
        regex_val.starts_with("re.compile(<str:") && regex_val.ends_with(", re.IGNORECASE)"),
        "unexpected regex summary: {regex_val}"
    );
    let ua_val = find_var("LONG_UA").value.as_deref().unwrap();
    assert!(
        ua_val.starts_with("<str:") && ua_val.ends_with("bytes>"),
        "unexpected parenthesized string summary: {ua_val}"
    );

    let cls = &parsed.classes[0];
    assert_eq!(cls.class_attributes.len(), 1);
    assert_eq!(cls.class_attributes[0].name, "rotating");
    assert_eq!(
        cls.class_attributes[0].type_annotation.as_deref(),
        Some("bool")
    );
    assert_eq!(
        cls.class_attributes[0].comment.as_deref(),
        Some("是否轮换中")
    );

    assert!(
        !cls.instance_attributes.iter().any(|a| a.name == "rotating"),
        "class_attributes should not be duplicated in instance_attributes"
    );

    let pending = cls
        .instance_attributes
        .iter()
        .find(|a| a.name == "_pending")
        .unwrap();
    assert_eq!(pending.type_annotation.as_deref(), Some("deque[str]"));
    assert_eq!(pending.value.as_deref(), Some("deque()"));
    assert_eq!(pending.comment.as_deref(), Some("构造器初始队列"));

    let last_err = cls
        .instance_attributes
        .iter()
        .find(|a| a.name == "_last_err")
        .unwrap();
    assert_eq!(last_err.type_annotation.as_deref(), Some("str | None"));
    assert_eq!(last_err.comment.as_deref(), Some("最近一次错误"));
    assert_eq!(last_err.value.as_deref(), Some("None"));

    assert!(
        cls.instance_attributes
            .iter()
            .any(|a| a.name == "_lazy_only")
    );
}

#[test]
fn test_monorepo_packages_sibling_scripts_pep695_generics_and_smart_raises() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    fs::create_dir_all(root.join("packages/contracts/src/my_contracts")).unwrap();
    fs::create_dir_all(root.join("packages/core/src/my_core")).unwrap();
    fs::create_dir_all(root.join("tools/runner")).unwrap();
    fs::create_dir_all(root.join("examples/v1/demo_app")).unwrap();
    fs::create_dir_all(root.join("examples/v2/demo_app")).unwrap();

    fs::write(
        root.join("packages/contracts/src/my_contracts/__init__.py"),
        "class DomainError(Exception):\n    pass\n",
    )
    .unwrap();
    fs::write(
        root.join("packages/core/src/my_core/__init__.py"),
        r#"from auto_house import ah
from my_contracts import DomainError

@ah("提取列表首元素")
def first[T](items: list[T]) -> T:
    '''旧三引号注释不应输出'''
    try:
        return items[0]
    except IndexError as e:
        raise TypeError("long detailed failure message").with_traceback(e.__traceback__)

@ah("泛型容器盒")
class Box[T]:
    def unwrap(self, last: Exception | None) -> T:
        raise last if last else DomainError("missing")
"#,
    )
    .unwrap();

    fs::write(root.join("tools/runner/helper_mod.py"), "MAGIC = 1\n").unwrap();
    fs::write(
        root.join("tools/runner/main_script.py"),
        "from helper_mod import MAGIC\n",
    )
    .unwrap();

    fs::write(root.join("examples/v1/demo_app/__init__.py"), "V = 1\n").unwrap();
    fs::write(root.join("examples/v2/demo_app/__init__.py"), "V = 2\n").unwrap();

    let cache = Mutex::new(MemoryCache::new(100));
    let res = scan_project(root, &cache).unwrap();

    let total_mods_in_pkgs: usize = res.packages.values().map(|p| p.module_count).sum();
    assert_eq!(res.summary.module_count, 6);
    assert_eq!(total_mods_in_pkgs, 6);

    let core_pkg = res
        .packages
        .get("my_core")
        .expect("should resolve packages/core/src/my_core as package my_core");
    assert_eq!(core_pkg.imported_libraries.internal, vec!["my_contracts"]);
    assert_eq!(core_pkg.imported_libraries.third_party, vec!["auto_house"]);

    let core_mod = &core_pkg.modules["__init__.py"];
    let fn_first = &core_mod.functions[0];
    assert_eq!(fn_first.name, "first");
    assert_eq!(fn_first.type_params.as_deref(), Some("[T]"));
    assert_eq!(fn_first.raises, vec!["TypeError"]);
    assert_eq!(fn_first.docstring.as_deref(), Some("提取列表首元素"));

    let cls_box = &core_mod.classes[0];
    assert_eq!(cls_box.name, "Box");
    assert_eq!(cls_box.type_params.as_deref(), Some("[T]"));
    assert_eq!(cls_box.docstring.as_deref(), Some("泛型容器盒"));
    assert_eq!(cls_box.methods[0].raises, vec!["last", "DomainError"]);

    let runner_pkg = res.packages.get("tools.runner").unwrap();
    assert!(runner_pkg.imported_libraries.third_party.is_empty());
    assert_eq!(
        runner_pkg.modules["main_script.py"].imports.internal[0].module,
        "tools.runner.helper_mod"
    );

    let compact = format_project_compact(&res);
    assert!(
        compact.contains(
            "def first[T](items: list[T]) -> T @4-10 !raises[TypeError]  # 提取列表首元素"
        )
    );
    assert!(compact.contains("class Box[T] @12-15  # 泛型容器盒"));
    assert!(!compact.contains("旧三引号注释不应输出"));
}

#[test]
fn test_match_case_tuple_splat_recovery_and_cli_flag_orders() {
    let src = r#"from typing import Annotated
from auto_house import ah

match mode:
    case "fast" | "turbo":
        BATCH_SIZE: Annotated[int, ah("批处理大小")] = 128
    case [first, *rest]:
        FALLBACK = True

g: Annotated[tuple, ah("未加括号的元组字符串解包")] = 1, *"ten"
Ø = set()

def gen():
    yield 1

async def fetch():
    return True
"#;

    let parsed = parse_python_source(src).unwrap();
    let var_names: Vec<&str> = parsed.variables.iter().map(|v| v.name.as_str()).collect();
    assert_eq!(var_names, vec!["BATCH_SIZE", "FALLBACK", "g", "Ø"]);

    let g_var = parsed.variables.iter().find(|v| v.name == "g").unwrap();
    assert_eq!(g_var.line, 10);
    assert_eq!(g_var.type_annotation.as_deref(), Some("tuple"));
    assert_eq!(g_var.comment.as_deref(), Some("未加括号的元组字符串解包"));

    let fn_names: Vec<&str> = parsed.functions.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(fn_names, vec!["gen", "fetch"]);
    assert_eq!(parsed.functions[0].lines, [13, 14]);
    assert!(parsed.functions[0].is_generator);
    assert!(parsed.functions[1].is_async);

    let tmp = TempDir::new().unwrap();
    seed_py_pack_dir(tmp.path());
    let py_file = tmp.path().join("sample.py");
    fs::write(&py_file, src).unwrap();
    let ah_bin = env!("CARGO_BIN_EXE_ah");

    for args in [
        vec![
            "--no-daemon".to_string(),
            "-e".to_string(),
            "-j".to_string(),
            py_file.display().to_string(),
        ],
        vec![
            "--no-daemon".to_string(),
            "-ej".to_string(),
            py_file.display().to_string(),
        ],
        vec![
            "--no-daemon".to_string(),
            "-j".to_string(),
            format!("--elements={}", py_file.display()),
        ],
    ] {
        let out = Command::new(ah_bin)
            .env("AH_HOME", tmp.path())
            .args(&args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "CLI args {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let parsed_json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(parsed_json["summary"]["function_count"], 2);
        assert_eq!(parsed_json["summary"]["variable_count"], 4);
    }
}

#[test]
fn test_tree_topology_cycles_dedup_and_depends() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("app")).unwrap();
    fs::write(root.join("app/__init__.py"), "").unwrap();

    // `app/repo.py`: Base class + OrderRepo + pure disconnected cycle + isolated unused helper
    fs::write(
        root.join("app/repo.py"),
        r#"from auto_house import ah

@ah("仓储基类")
class BaseRepo:
    @ah("底层连接初始化")
    def __init__(self) -> None:
        self._connect_low()

    def _connect_low(self) -> None:
        pass

@ah("订单仓储")
class OrderRepo(BaseRepo):
    @ah("构造订单仓储")
    def __init__(self) -> None:
        super().__init__()

    @ah("持久化订单记录")
    def save(self) -> bool:
        return self.is_healthy

    @property
    @ah("健康检查属性")
    def is_healthy(self) -> bool:
        return True

def unused_isolated_leaf() -> int:
    return 42

def orphan_cycle_a() -> None:
    orphan_cycle_b()

def orphan_cycle_b() -> None:
    orphan_cycle_a()
"#,
    )
    .unwrap();

    // `app/service.py`: OrderService composing OrderRepo + Depends auth helper + shared sub-tree
    fs::write(
        root.join("app/service.py"),
        r#"from auto_house import ah
from .repo import OrderRepo

@ah("鉴权校验回调")
def verify_token() -> int:
    return 1

@ah("无关旁支任务")
def unrelated_side_job() -> None:
    pass

@ah("订单业务服务")
class OrderService:
    def __init__(self) -> None:
        self.repo = OrderRepo()

    @ah("提交订单主流程")
    def submit(self) -> bool:
        return self.repo.save()
"#,
    )
    .unwrap();

    // `app/api.py`: Two FastAPI-style routes sharing `OrderService.submit`
    fs::write(
        root.join("app/api.py"),
        r#"from typing import Annotated
from auto_house import ah
from .service import OrderService, unrelated_side_job, verify_token

@app.post("/orders/create")
@ah("创建订单路由")
async def create_order_api(uid: Annotated[int, Depends(verify_token)]) -> bool:
    unrelated_side_job()
    svc = OrderService()
    return svc.submit()

@app.post("/orders/retry")
@ah("重试订单路由")
async def retry_order_api(svc: OrderService) -> bool:
    return svc.submit()
"#,
    )
    .unwrap();

    // `main.py`: Top-level script execution (including `[*splat_call()]`)
    fs::write(
        root.join("main.py"),
        r#"from auto_house import ah
from app.service import OrderService, unrelated_side_job

ah("主启动脚本")
BOOT_TAG = "v1"

def local_setup() -> list[int]:
    BODY_LINE = 123
    unrelated_side_job()
    return [1]

_ = [*local_setup()]

if __name__ == "__main__":
    OrderService().submit()
"#,
    )
    .unwrap();

    let ah_bin = env!("CARGO_BIN_EXE_ah");
    let isolated_data_tmp = TempDir::new().unwrap();
    let isolated_data_dir = isolated_data_tmp.path().to_path_buf();
    seed_py_pack_dir(&isolated_data_dir);

    // 1. Test `ah -t <PATH>` compact AI output
    let t_out = Command::new(ah_bin)
        .env("AH_DATA_DIR", &isolated_data_dir)
        .args(["--no-daemon", "-t"])
        .arg(root)
        .output()
        .unwrap();
    assert!(
        t_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&t_out.stderr)
    );
    let tree_txt = String::from_utf8_lossy(&t_out.stdout);

    // Script root `[script] main.py`, route `[entry]`, `super().__init__`, `@property`, `Depends(verify_token)`, `-> @ref`, cycle `↺`
    assert!(
        tree_txt.contains("[script] main.py  # 主启动脚本"),
        "tree:\n{tree_txt}"
    );
    assert!(
        tree_txt.contains("[entry] app.api.create_order_api"),
        "tree:\n{tree_txt}"
    );
    assert!(
        tree_txt.contains("app.service.verify_token"),
        "Depends callback missing:\n{tree_txt}"
    );
    assert!(
        tree_txt.contains("app.repo.BaseRepo.__init__"),
        "super().__init__ missing:\n{tree_txt}"
    );
    assert!(
        tree_txt.contains("app.repo.OrderRepo.is_healthy"),
        "@property call missing:\n{tree_txt}"
    );
    assert!(
        tree_txt.contains("-> @ref"),
        "expected @ref deduplication:\n{tree_txt}"
    );
    assert!(
        tree_txt.contains("↺"),
        "expected cycle marker ↺:\n{tree_txt}"
    );
    assert!(
        !tree_txt.contains("unused_isolated_leaf"),
        "isolated leaf should be omitted:\n{tree_txt}"
    );

    // 2. Test `ah -s main.py <PATH>`: small scripts (`<= 80` lines) auto-unfold (`[full]`) in 1 round-trip,
    //    while `> 80`-line scripts fold with `# [hint:folded]`, 100% `@start-end` symbol inventory (zero `...` truncation),
    //    and exact `file.py:L<start>-L<end>` line-span slicing!
    let s_small = Command::new(ah_bin)
        .env("AH_DATA_DIR", &isolated_data_dir)
        .args(["--no-daemon", "-s", "main.py"])
        .arg(root)
        .output()
        .unwrap();
    assert!(s_small.status.success());
    let small_txt = String::from_utf8_lossy(&s_small.stdout);
    assert!(
        small_txt.contains("[full]"),
        "small <=80-line script should auto-unfold:\n{small_txt}"
    );
    assert!(small_txt.contains("BOOT_TAG = \"v1\""));
    assert!(small_txt.contains("BODY_LINE = 123"));
    assert!(small_txt.contains("_ = [*local_setup()]"));
    assert!(small_txt.contains("OrderService().submit()"));

    // Build a >80-line 12-function script (`sew.py`, ~105 lines) to verify:
    // (a) zero-ellipsis full `@start-end` listing across all 12 folded functions + `# [hint:folded]`,
    // (b) exact line-range slicing (`sew.py:L75-L86`, `sew.py:75-86`, `sew.py:L78`) + `-st` overlap call tree,
    // (c) clean error reporting on invalid line ranges (`L0-L5`, `L30-L10`).
    let mut big_sew = String::from("from app.service import OrderService\n\nTOP_CFG = 1\n\n");
    for idx in 1..=12 {
        let body_marker = if idx == 10 {
            "    HAIR_BIND_SLOT = \"head_back\"\n    OrderService().submit()\n"
        } else {
            "    val = idx_seed + 1\n    val += 2\n"
        };
        big_sew.push_str(&format!(
            "def step_{idx:02}(idx_seed: int) -> int:\n{body_marker}    out = idx_seed * {idx}\n    return out\n\n\n"
        ));
    }
    big_sew.push_str("FINAL_RUN = step_10(TOP_CFG)\n");
    fs::write(root.join("sew.py"), &big_sew).unwrap();
    assert!(
        big_sew.lines().count() > 80,
        "expected >80 lines in sew.py, got {}",
        big_sew.lines().count()
    );

    let s_big_folded = Command::new(ah_bin)
        .env("AH_DATA_DIR", &isolated_data_dir)
        .args(["--no-daemon", "-s", "sew.py"])
        .arg(root)
        .output()
        .unwrap();
    assert!(s_big_folded.status.success());
    let big_folded_txt = String::from_utf8_lossy(&s_big_folded.stdout);
    assert!(
        big_folded_txt.contains("[folded]") && big_folded_txt.contains("# [hint:folded]"),
        "expected [folded] + # [hint:folded]:\n{big_folded_txt}"
    );
    assert!(
        !big_folded_txt.contains("HAIR_BIND_SLOT"),
        "folded >80-line script should fold inner bodies:\n{big_folded_txt}"
    );
    assert!(
        !big_folded_txt.contains("total 12 defs"),
        "folded symbol list must never truncate with `... ( total N defs )`:\n{big_folded_txt}"
    );
    for idx in 1..=12 {
        let needle = format!("def step_{idx:02} @");
        assert!(
            big_folded_txt.contains(&needle),
            "missing folded symbol + @start-end span `{needle}` in:\n{big_folded_txt}"
        );
    }

    // Exact line-range slicing (`L<start>-L<end>`, `<start>-<end>`, single-line `L<line>`, and `-st` overlap tree)
    let step10_line = big_sew
        .lines()
        .position(|l| l.contains("HAIR_BIND_SLOT"))
        .unwrap()
        + 1;
    let slice_spec = format!(
        "sew.py:L{}-L{}",
        step10_line.saturating_sub(2),
        step10_line + 3
    );
    let s_slice = Command::new(ah_bin)
        .env("AH_DATA_DIR", &isolated_data_dir)
        .args(["--no-daemon", "-st", &slice_spec])
        .arg(root)
        .output()
        .unwrap();
    assert!(
        s_slice.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&s_slice.stderr)
    );
    let slice_txt = String::from_utf8_lossy(&s_slice.stdout);
    assert!(
        slice_txt.contains("[lines] [full]") && slice_txt.contains("HAIR_BIND_SLOT = \"head_back\""),
        "expected exact line slice:\n{slice_txt}"
    );
    assert!(
        !slice_txt.contains("TOP_CFG = 1"),
        "line slice must not re-dump top of file:\n{slice_txt}"
    );
    assert!(
        slice_txt.contains("step_10") && slice_txt.contains("OrderService.submit"),
        "expected -st overlapping callable tree on line slice:\n{slice_txt}"
    );

    let bare_num_spec = format!("sew.py:{}..{}", step10_line, step10_line + 1);
    let s_bare_slice = Command::new(ah_bin)
        .env("AH_DATA_DIR", &isolated_data_dir)
        .args(["--no-daemon", "-s", &bare_num_spec])
        .arg(root)
        .output()
        .unwrap();
    assert!(s_bare_slice.status.success());
    assert!(
        String::from_utf8_lossy(&s_bare_slice.stdout).contains("HAIR_BIND_SLOT"),
        "expected bare `start..end` slice support"
    );

    let single_line_spec = format!("sew.py:L{step10_line}");
    let s_single = Command::new(ah_bin)
        .env("AH_DATA_DIR", &isolated_data_dir)
        .args(["--no-daemon", "-s", &single_line_spec])
        .arg(root)
        .output()
        .unwrap();
    assert!(s_single.status.success());
    assert!(String::from_utf8_lossy(&s_single.stdout).contains("HAIR_BIND_SLOT"));

    let bad_zero = Command::new(ah_bin)
        .env("AH_DATA_DIR", &isolated_data_dir)
        .args(["--no-daemon", "-s", "sew.py:L0-L5"])
        .arg(root)
        .output()
        .unwrap();
    assert!(!bad_zero.status.success());
    let bad_rev = Command::new(ah_bin)
        .env("AH_DATA_DIR", &isolated_data_dir)
        .args(["--no-daemon", "-s", "sew.py:L30-L10"])
        .arg(root)
        .output()
        .unwrap();
    assert!(!bad_rev.status.success());
    fs::remove_file(root.join("sew.py")).unwrap();

    // Wrong class prefix (`BaseRepo.submit`) suggests `app.service.OrderService.submit` via trailing symbol match
    let wrong_cls = Command::new(ah_bin)
        .env("AH_DATA_DIR", &isolated_data_dir)
        .args(["--no-daemon", "-s", "BaseRepo.submit"])
        .arg(root)
        .output()
        .unwrap();
    assert!(!wrong_cls.status.success());
    assert!(
        String::from_utf8_lossy(&wrong_cls.stderr).contains("OrderService.submit"),
        "expected trailing-symbol suggestion: {}",
        String::from_utf8_lossy(&wrong_cls.stderr)
    );

    let s_full = Command::new(ah_bin)
        .env("AH_DATA_DIR", &isolated_data_dir)
        .args(["--no-daemon", "-sa", "main.py"])
        .arg(root)
        .output()
        .unwrap();
    assert!(s_full.status.success());
    let full_txt = String::from_utf8_lossy(&s_full.stdout);
    assert!(full_txt.contains("[full]"));
    assert!(full_txt.contains("BODY_LINE = 123"));

    // 3. Test `ah -s OrderService <PATH>` (class folding: folds methods, shows class header)
    let s_cls = Command::new(ah_bin)
        .env("AH_DATA_DIR", &isolated_data_dir)
        .args(["--no-daemon", "-s", "OrderService"])
        .arg(root)
        .output()
        .unwrap();
    assert!(s_cls.status.success());
    let cls_txt = String::from_utf8_lossy(&s_cls.stdout);
    assert!(cls_txt.contains("class OrderService:"));
    assert!(
        cls_txt.contains("omitted"),
        "class methods should fold:\n{cls_txt}"
    );
    assert!(!cls_txt.contains("self.repo.save()"));

    // 4. Test `ah -st OrderService.submit <PATH>` (source + targeted pruned upstream-to-downstream tree!)
    let st_out = Command::new(ah_bin)
        .env("AH_DATA_DIR", &isolated_data_dir)
        .args(["--no-daemon", "-st", "OrderService.submit"])
        .arg(root)
        .output()
        .unwrap();
    assert!(
        st_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&st_out.stderr)
    );
    let st_txt = String::from_utf8_lossy(&st_out.stdout);
    // Source of `submit` appears at top
    assert!(st_txt.contains("def submit(self) -> bool:"));
    assert!(st_txt.contains("return self.repo.save()"));
    // Targeted tree contains top origins `main.py`, `create_order_api`, `retry_order_api`, highlights `★ app.service.OrderService.submit`, and expands downstream `OrderRepo.save` -> `is_healthy`!
    assert!(st_txt.contains("★ app.service.OrderService.submit"));
    assert!(st_txt.contains("app.repo.OrderRepo.save"));
    assert!(st_txt.contains("app.repo.OrderRepo.is_healthy"));
    // Unrelated sibling branch `unrelated_side_job` & `orphan_cycle_a` MUST be pruned from targeted tree!
    assert!(
        !st_txt.contains("unrelated_side_job"),
        "unrelated side branch should be pruned in -st:\n{st_txt}"
    );
    assert!(!st_txt.contains("orphan_cycle_a"));

    // 5. Test swapped argument order `ah -t <PATH> -s OrderRepo.save -j` (flat graph JSON!)
    let st_json_out = Command::new(ah_bin)
        .env("AH_DATA_DIR", &isolated_data_dir)
        .arg("--no-daemon")
        .arg("-t")
        .arg(root)
        .args(["-s", "OrderRepo.save", "-j"])
        .output()
        .unwrap();
    assert!(
        st_json_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&st_json_out.stderr)
    );
    let jval: serde_json::Value = serde_json::from_slice(&st_json_out.stdout).unwrap();
    assert_eq!(jval["see"][0]["id"], "app.repo.OrderRepo.save");
    assert!(jval["tree"]["roots"].as_array().unwrap().len() >= 3);
    assert!(jval["tree"]["nodes"]["app.repo.OrderRepo.save"]["is_target"] == true);
    assert!(jval["tree"]["edges"].is_array());
}

#[test]
fn test_refs_all_target_kinds_ref_kinds_and_shadowing_immunity() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("app")).unwrap();
    fs::write(root.join("app/__init__.py"), "").unwrap();

    // 1. `app/config.py`: module variable + exception + decorator + unused dead variable
    fs::write(
        root.join("app/config.py"),
        r#"from typing import Annotated
from auto_house import ah

ah("全局配置模块")

COUNTRY_PROXIES: Annotated[list[str], ah("国家代理池列表")] = ["http://127.0.0.1:8080"]
DEAD_UNUSED_VAR = 999

@ah("订单鉴权异常")
class OrderAuthError(Exception):
    pass

OrderAuthError = OrderAuthError  # 同模块定义后重绑定包装（如 attrs 的 Attribute = _add_hash(Attribute)）不应制造同名 variable 冲突！

@ah("操作审计装饰器")
def audit_log(fn):
    return fn

def reload_proxies() -> None:
    global COUNTRY_PROXIES
    # 注释里提到 COUNTRY_PROXIES 绝不应算作引用
    msg = "字符串里的 COUNTRY_PROXIES 也绝不应算作引用"
    COUNTRY_PROXIES = ["http://127.0.0.1:9090"]
    _ = msg
"#,
    )
    .unwrap();

    // 2. `app/models.py`: base class + subclass + attributes + @property + @setter + multiline __init__
    fs::write(
        root.join("app/models.py"),
        r#"from typing import Annotated
from auto_house import ah
from .config import COUNTRY_PROXIES, OrderAuthError, audit_log

class BaseOrder:
    status: Annotated[str, ah("订单状态字段")] = "created"

    def __init__(self, amount: int) -> None:
        self.amount = amount

classVipText = "OrderAuthError in string"

class VipOrder(
    BaseOrder,
):
    @property
    def label(self) -> str:
        return f"{self.status}:{self.amount}"

    @label.setter
    def label(self, val: str) -> None:
        self.status = val

    @audit_log
    def pay(self, token: str) -> "VipOrder":
        if not token:
            raise OrderAuthError(
                "missing vip token",
            )
        _ = COUNTRY_PROXIES[0]
        self.status = "paid"
        return self

def shadow_trap(COUNTRY_PROXIES: list[str]) -> int:
    # 参数名遮蔽了全局变量 COUNTRY_PROXIES，此处读取的是局部参数而非 app.config.COUNTRY_PROXIES！
    comp = [OrderAuthError for OrderAuthError in COUNTRY_PROXIES]
    return len(comp)
"#,
    )
    .unwrap();

    // 3. `app/api.py`: callback + type annotation (including Annotated[..., Depends(...)]) + try/except + multi-line call
    fs::write(
        root.join("app/api.py"),
        r#"from typing import Annotated
from . import config as cfg
from .models import BaseOrder, VipOrder

def check_quota() -> bool:
    return bool(cfg.COUNTRY_PROXIES)

def handle_checkout(
    order: VipOrder,
    ok: Annotated[bool, Depends(check_quota)],
) -> BaseOrder:
    try:
        order.label = "processing"
        res = order.pay(
            token="secret-123",
        )
        _ = res.label
        return res
    except cfg.OrderAuthError as exc:
        _ = exc
        return VipOrder(
            amount=0,
        )
"#,
    )
    .unwrap();

    let ah_bin = env!("CARGO_BIN_EXE_ah");
    let refs_home = TempDir::new().unwrap();
    seed_py_pack_dir(refs_home.path());

    // A. Variable references (`COUNTRY_PROXIES`):
    // Must include: `reload_proxies` [write], `models.py` [import] + `VipOrder.pay` [read], `api.py` `check_quota` [read] via `cfg.COUNTRY_PROXIES`.
    // Must EXCLUDE: `config.py @6` self-declaration, comment/string lines, and `shadow_trap` parameter/comprehension!
    let r_var = Command::new(ah_bin)
        .env("AH_HOME", refs_home.path())
        .args(["--no-daemon", "-rj", "COUNTRY_PROXIES"])
        .arg(root)
        .output()
        .unwrap();
    assert!(
        r_var.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&r_var.stderr)
    );
    let j_var: serde_json::Value = serde_json::from_slice(&r_var.stdout).unwrap();
    let t_var = &j_var["targets"][0];
    assert_eq!(t_var["id"], "app.config.COUNTRY_PROXIES");
    assert_eq!(t_var["kind"], "variable");
    assert_eq!(t_var["summary"], "国家代理池列表");
    let var_refs = t_var["references"].as_array().unwrap();
    assert_eq!(var_refs.len(), 4, "unexpected var refs: {var_refs:#?}");
    assert!(
        var_refs
            .iter()
            .any(|r| r["scope"] == "reload_proxies" && r["kind"] == "write")
    );
    assert!(
        var_refs
            .iter()
            .any(|r| r["file_path"] == "app/models.py" && r["kind"] == "import")
    );
    assert!(
        var_refs
            .iter()
            .any(|r| r["scope"] == "VipOrder.pay" && r["kind"] == "read")
    );
    assert!(
        var_refs
            .iter()
            .any(|r| r["scope"] == "check_quota" && r["kind"] == "read")
    );
    assert!(!var_refs.iter().any(|r| r["scope"] == "shadow_trap"));

    // B. Dead variable (`DEAD_UNUSED_VAR`) -> 0 references!
    let r_dead = Command::new(ah_bin)
        .env("AH_HOME", refs_home.path())
        .args(["--no-daemon", "-r", "DEAD_UNUSED_VAR"])
        .arg(root)
        .output()
        .unwrap();
    assert!(r_dead.status.success());
    let dead_txt = String::from_utf8_lossy(&r_dead.stdout);
    assert!(
        dead_txt.contains("refs: 0 | files: 0"),
        "dead_txt:\n{dead_txt}"
    );
    assert!(
        dead_txt.contains("(no references)"),
        "dead_txt:\n{dead_txt}"
    );

    // C. Exception class (`OrderAuthError`) -> `config.py` post-def wrap [write], [import], [raise] (collapsed multi-line!), [except] (via `cfg.OrderAuthError`), NO comprehension shadow!
    let r_exc = Command::new(ah_bin)
        .env("AH_HOME", refs_home.path())
        .args(["--no-daemon", "-rj", "OrderAuthError"])
        .arg(root)
        .output()
        .unwrap();
    assert!(
        r_exc.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&r_exc.stderr)
    );
    let j_exc: serde_json::Value = serde_json::from_slice(&r_exc.stdout).unwrap();
    let exc_refs = j_exc["targets"][0]["references"].as_array().unwrap();
    assert_eq!(exc_refs.len(), 4, "exc_refs: {exc_refs:#?}");
    assert!(
        exc_refs
            .iter()
            .any(|r| r["kind"] == "write" && r["file_path"] == "app/config.py")
    );
    assert!(
        exc_refs
            .iter()
            .any(|r| r["kind"] == "import" && r["file_path"] == "app/models.py")
    );
    assert!(exc_refs.iter().any(|r| {
        r["kind"] == "raise"
            && r["scope"] == "VipOrder.pay"
            && r["snippet"]
                .as_str()
                .unwrap()
                .contains("\"missing vip token\"")
    }));
    assert!(
        exc_refs
            .iter()
            .any(|r| r["kind"] == "except" && r["scope"] == "handle_checkout")
    );

    // D. Base class (`BaseOrder`) -> [inherit] (collapsed `class VipOrder(BaseOrder):`), [import], [type] (`-> BaseOrder`)
    let r_base = Command::new(ah_bin)
        .env("AH_HOME", refs_home.path())
        .args(["--no-daemon", "-rj", "BaseOrder"])
        .arg(root)
        .output()
        .unwrap();
    assert!(r_base.status.success());
    let j_base: serde_json::Value = serde_json::from_slice(&r_base.stdout).unwrap();
    let base_refs = j_base["targets"][0]["references"].as_array().unwrap();
    assert!(base_refs.iter().any(|r| {
        r["kind"] == "inherit"
            && r["scope"] == "class VipOrder"
            && r["snippet"] == "class VipOrder(BaseOrder):"
    }));
    assert!(
        base_refs
            .iter()
            .any(|r| r["kind"] == "type" && r["scope"] == "handle_checkout")
    );

    // E. Inherited constructor (`BaseOrder.__init__`) -> invoked when `VipOrder(amount=0)` is instantiated in `handle_checkout`!
    let r_ctor = Command::new(ah_bin)
        .env("AH_HOME", refs_home.path())
        .args(["--no-daemon", "-rj", "BaseOrder.__init__"])
        .arg(root)
        .output()
        .unwrap();
    assert!(r_ctor.status.success());
    let j_ctor: serde_json::Value = serde_json::from_slice(&r_ctor.stdout).unwrap();
    let ctor_refs = j_ctor["targets"][0]["references"].as_array().unwrap();
    assert_eq!(ctor_refs.len(), 1, "ctor_refs: {ctor_refs:#?}");
    assert_eq!(ctor_refs[0]["kind"], "call");
    assert_eq!(ctor_refs[0]["scope"], "handle_checkout");
    assert!(
        ctor_refs[0]["snippet"]
            .as_str()
            .unwrap()
            .contains("VipOrder(amount=0)")
    );

    // F. Multi-target query (`audit_log,check_quota,VipOrder.label,BaseOrder.status,config.py`)
    let r_multi = Command::new(ah_bin)
        .env("AH_HOME", refs_home.path())
        .args([
            "--no-daemon",
            "-rj",
            "audit_log,check_quota,VipOrder.label,BaseOrder.status,config.py",
        ])
        .arg(root)
        .output()
        .unwrap();
    assert!(
        r_multi.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&r_multi.stderr)
    );
    let j_multi: serde_json::Value = serde_json::from_slice(&r_multi.stdout).unwrap();
    let targets = j_multi["targets"].as_array().unwrap();
    assert_eq!(targets.len(), 5);

    // 1) `audit_log` -> [import] + [decorator] in `VipOrder.pay`
    assert!(
        targets[0]["references"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["kind"] == "decorator" && r["scope"] == "VipOrder.pay")
    );

    // 2) `check_quota` -> [callback] inside `Annotated[bool, Depends(check_quota)]`!
    assert!(
        targets[1]["references"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["kind"] == "callback" && r["scope"] == "handle_checkout")
    );

    // 3) `VipOrder.label` (@property + @label.setter merged into 1 method target!) ->
    // `order.label = "processing"` [write] AND `_ = res.label` [call] (via forward-ref return type `"VipOrder"` of `order.pay`!),
    // WITHOUT `@label.setter` self-decorator leak!
    let label_refs = targets[2]["references"].as_array().unwrap();
    assert_eq!(label_refs.len(), 2, "label_refs: {label_refs:#?}");
    assert!(
        label_refs
            .iter()
            .any(|r| r["kind"] == "write" && r["scope"] == "handle_checkout")
    );
    assert!(
        label_refs
            .iter()
            .any(|r| r["kind"] == "call" && r["scope"] == "handle_checkout")
    );

    // 4) `BaseOrder.status` (inherited attribute accessed on `VipOrder` via `self.status`)
    let status_refs = targets[3]["references"].as_array().unwrap();
    assert_eq!(status_refs.len(), 3, "status_refs: {status_refs:#?}");
    assert!(
        status_refs
            .iter()
            .any(|r| r["scope"] == "VipOrder.label" && r["kind"] == "read")
    );
    assert!(status_refs.iter().filter(|r| r["kind"] == "write").count() == 2);

    // 5) `config.py` (module target) -> imported in `models.py` & `api.py`, read via `cfg.COUNTRY_PROXIES` & `cfg.OrderAuthError`
    let mod_refs = targets[4]["references"].as_array().unwrap();
    assert!(mod_refs.len() >= 4, "mod_refs: {mod_refs:#?}");
}

#[test]
fn test_change_scaffold_cluster_add_anchor_edit_and_build_gate() {
    use std::io::Write as _;
    use std::process::Stdio;

    let tmp = TempDir::new().unwrap();
    let proj = tmp.path().join("wallet-core");
    let ah_bin = env!("CARGO_BIN_EXE_ah");

    let isolated_data_tmp = TempDir::new().unwrap();
    let isolated_data_dir = isolated_data_tmp.path().to_path_buf();
    seed_py_pack_dir(&isolated_data_dir);
    let run_with_stdin = |args: &[&str], stdin_data: Option<&str>| -> std::process::Output {
        let mut cmd = Command::new(ah_bin);
        cmd.env("AH_DATA_DIR", &isolated_data_dir)
            .arg("--no-daemon")
            .args(args);
        if let Some(body) = stdin_data {
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = cmd.spawn().unwrap();
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(body.as_bytes())
                .unwrap();
            child.wait_with_output().unwrap()
        } else {
            cmd.stdin(Stdio::null()).output().unwrap()
        }
    };

    // 1. `ah -c init`: scaffold standardized project
    let out_init = run_with_stdin(
        &[
            "-c",
            "init",
            proj.to_str().unwrap(),
            "--author-name",
            "AutoHouse Dev",
            "--author-email",
            "dev@autohouse.local",
            "--summary",
            "钱包核心网关包",
            "-j",
        ],
        None,
    );
    assert!(
        out_init.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&out_init.stderr)
    );
    assert!(proj.join("pyproject.toml").is_file());
    assert!(proj.join(".gitignore").is_file());
    assert!(proj.join("wallet_core/__init__.py").is_file());

    // 2. `ah -c pkg`: create sub-package `wallet_core/ledger`
    let out_pkg = run_with_stdin(
        &[
            "-c",
            "pkg",
            "wallet_core/ledger",
            proj.to_str().unwrap(),
            "--summary",
            "账本子包",
        ],
        None,
    );
    assert!(
        out_pkg.status.success(),
        "pkg failed: {}",
        String::from_utf8_lossy(&out_pkg.stderr)
    );
    assert!(proj.join("wallet_core/ledger/__init__.py").is_file());

    // 3. `ah -c script`: create `wallet_core/service.py` with initial clustered `wallet_create` + empty `WalletVault`
    let initial_script = r#"WALLET_FEE = 10
def wallet_create(uid: int) -> int:
    return uid + WALLET_FEE
def count_total(n: int) -> int:
    return n
class WalletVault:
    pass
"#;
    let out_script = run_with_stdin(
        &[
            "-c",
            "script",
            "wallet_core/service.py",
            proj.to_str().unwrap(),
            "--summary",
            "钱包业务服务模块",
        ],
        Some(initial_script),
    );
    assert!(
        out_script.status.success(),
        "script failed: {}",
        String::from_utf8_lossy(&out_script.stderr)
    );
    let svc_txt = fs::read_to_string(proj.join("wallet_core/service.py")).unwrap();
    // Formatter automatically inserted PEP 8 2-blank-line spacing between top-level functions & class!
    assert!(
        svc_txt.contains("return uid + WALLET_FEE\n\n\ndef count_total"),
        "expected 2 blank lines:\n{svc_txt}"
    );

    // 4. `ah -c add` anchored on `wallet_create` -> clusters `wallet_transfer` immediately AFTER `wallet_create` (BEFORE `count_total`!)
    let out_add_fn = run_with_stdin(
        &["-c", "add", "wallet_create", proj.to_str().unwrap()],
        Some(
            "@ah(\"同域聚类紧邻的钱包转账函数\")\ndef wallet_transfer(uid: int, amt: int) -> int:\n    return uid + amt\n",
        ),
    );
    assert!(
        out_add_fn.status.success(),
        "add fn failed: {}",
        String::from_utf8_lossy(&out_add_fn.stderr)
    );
    let svc_after_cluster = fs::read_to_string(proj.join("wallet_core/service.py")).unwrap();
    let pos_create = svc_after_cluster.find("def wallet_create").unwrap();
    let pos_transfer = svc_after_cluster.find("def wallet_transfer").unwrap();
    let pos_count = svc_after_cluster.find("def count_total").unwrap();
    assert!(
        pos_create < pos_transfer && pos_transfer < pos_count,
        "expected wallet_transfer clustered between wallet_create and count_total:\n{svc_after_cluster}"
    );

    // 5. `ah -c add` inside `WalletVault` class -> auto-indents unindented method & replaces placeholder `pass`!
    let out_add_method = run_with_stdin(
        &["-c", "add", "WalletVault", proj.to_str().unwrap()],
        Some(
            "def vault_lock(self) -> bool:\n    return True\n\ndef vault_unlock(self) -> bool:\n    return False\n",
        ),
    );
    assert!(
        out_add_method.status.success(),
        "add method failed: {}",
        String::from_utf8_lossy(&out_add_method.stderr)
    );
    let svc_with_methods = fs::read_to_string(proj.join("wallet_core/service.py")).unwrap();
    assert!(
        !svc_with_methods.contains("    pass"),
        "pass should be replaced:\n{svc_with_methods}"
    );
    assert!(
        svc_with_methods.contains(
            "    def vault_lock(self) -> bool:\n        return True\n\n    def vault_unlock"
        ),
        "expected 4-space indent + 1 blank line between methods:\n{svc_with_methods}"
    );

    // 6. `ah -c edit` Negative Guardrails:
    // Find exact lines of `wallet_transfer`
    let lines_vec: Vec<&str> = svc_with_methods.lines().collect();
    let wt_def_idx = lines_vec
        .iter()
        .position(|l| l.starts_with("def wallet_transfer"))
        .unwrap();
    let wt_body_line = wt_def_idx + 2; // 1-based line of `    return uid + amt`
    assert_eq!(lines_vec[wt_body_line - 1].trim(), "return uid + amt");

    // 6a. Editing inside `wallet_transfer` WITHOUT object name (`<module>` target) MUST fail!
    let bad_no_obj = run_with_stdin(
        &[
            "-c",
            "edit",
            "wallet_core/service.py",
            proj.to_str().unwrap(),
            "--lines",
            &wt_body_line.to_string(),
            "--head",
            "return u",
            "--tail",
            "id + amt",
        ],
        Some("    return uid + amt - 1\n"),
    );
    assert!(!bad_no_obj.status.success());
    assert!(
        String::from_utf8_lossy(&bad_no_obj.stderr).contains("overlap object `wallet_transfer`"),
        "stderr: {}",
        String::from_utf8_lossy(&bad_no_obj.stderr)
    );

    // 6b. Editing with WRONG `head` (8 chars) MUST fail without modifying disk!
    let bad_head = run_with_stdin(
        &[
            "-c",
            "edit",
            "wallet_transfer",
            proj.to_str().unwrap(),
            "--lines",
            &wt_body_line.to_string(),
            "--head",
            "WRONG_HD",
            "--tail",
            "id + amt",
        ],
        Some("    return uid + amt - 1\n"),
    );
    assert!(!bad_head.status.success());
    assert!(String::from_utf8_lossy(&bad_head.stderr).contains("Head anchor mismatch"));

    // 6c. Editing with WRONG `tail` (8 chars) MUST fail!
    let bad_tail = run_with_stdin(
        &[
            "-c",
            "edit",
            "wallet_transfer",
            proj.to_str().unwrap(),
            "--lines",
            &wt_body_line.to_string(),
            "--head",
            "return u",
            "--tail",
            "WRONG_TL",
        ],
        Some("    return uid + amt - 1\n"),
    );
    assert!(!bad_tail.status.success());
    assert!(String::from_utf8_lossy(&bad_tail.stderr).contains("Tail anchor mismatch"));

    // 6d. Editing out-of-scope line range (crossing into `count_total`) MUST fail!
    let bad_scope = run_with_stdin(
        &[
            "-c",
            "edit",
            "wallet_transfer",
            proj.to_str().unwrap(),
            "--lines",
            &format!("{wt_body_line}-{}", wt_body_line + 4),
            "--head",
            "return u",
            "--tail",
            "return n",
        ],
        Some("    return 0\n"),
    );
    assert!(!bad_scope.status.success());
    assert!(String::from_utf8_lossy(&bad_scope.stderr).contains("Scope violation"));

    // 6e. Editing with syntax error MUST abort BEFORE touching disk!
    let bad_syntax = run_with_stdin(
        &[
            "-c",
            "edit",
            "wallet_transfer",
            proj.to_str().unwrap(),
            "--lines",
            &wt_body_line.to_string(),
            "--head",
            "return u",
            "--tail",
            "id + amt",
        ],
        Some("    return (\n"),
    );
    assert!(!bad_syntax.status.success());
    assert_eq!(
        fs::read_to_string(proj.join("wallet_core/service.py")).unwrap(),
        svc_with_methods,
        "disk file must remain completely untouched after aborted edit!"
    );

    // 6f. Valid anchor-verified edit succeeds and returns structured red/green diff!
    let ok_edit = run_with_stdin(
        &[
            "-c",
            "edit",
            "wallet_transfer",
            proj.to_str().unwrap(),
            "--lines",
            &wt_body_line.to_string(),
            "--head",
            "return u",
            "--tail",
            "id + amt",
            "-j",
        ],
        Some("    fee = WALLET_FEE\n    return uid + amt - fee\n"),
    );
    assert!(
        ok_edit.status.success(),
        "ok_edit failed: {}",
        String::from_utf8_lossy(&ok_edit.stderr)
    );
    let edit_json: serde_json::Value = serde_json::from_slice(&ok_edit.stdout).unwrap();
    assert_eq!(edit_json["added_lines"], 2);
    assert_eq!(edit_json["removed_lines"], 1);
    assert!(!edit_json["diff_hunks"].as_array().unwrap().is_empty());

    // 7. `ah -b --check-only`: inject messy extra blank lines & trailing spaces, verify idempotent normalization!
    let mut messy = fs::read_to_string(proj.join("wallet_core/service.py")).unwrap();
    messy.push_str("\n\n\n\ndef trailing_fn() -> int:   \n    return 1\n\n\n");
    fs::write(proj.join("wallet_core/service.py"), &messy).unwrap();

    let b1 = run_with_stdin(&["-b", "--check-only", "-j", proj.to_str().unwrap()], None);
    assert!(
        b1.status.success(),
        "b1 failed: {}",
        String::from_utf8_lossy(&b1.stderr)
    );
    let b1_json: serde_json::Value = serde_json::from_slice(&b1.stdout).unwrap();
    assert_eq!(b1_json["formatted_files"].as_array().unwrap().len(), 1);

    // Second run MUST be 100% idempotent (`formatted_files` == 0)!
    let b2 = run_with_stdin(&["-b", "--check-only", "-j", proj.to_str().unwrap()], None);
    assert!(b2.status.success());
    let b2_json: serde_json::Value = serde_json::from_slice(&b2.stdout).unwrap();
    assert_eq!(b2_json["formatted_files"].as_array().unwrap().len(), 0);
}

#[test]
fn test_mcp_stdio_server_plugin_install_and_antigravity_turn_hooks() {
    use std::io::{BufRead, BufReader, Write as _};
    use std::process::Stdio;

    let runtime_tmp = short_ipc_tempdir();
    seed_py_pack_dir(runtime_tmp.path());
    let work_tmp = TempDir::new().unwrap();
    let proj_dir = work_tmp.path().join("mcp-demo");
    let plugins_root = work_tmp.path().join("plugins");
    let plugin_data = work_tmp.path().join("plugin_data");

    let ah_bin = env!("CARGO_BIN_EXE_ah");

    // 1. Test `ah -plugin antigravity --plugin-dir <DIR>` (including single-dash `-plugin` normalization!)
    let p_out = Command::new(ah_bin)
        .env("AH_RUNTIME_DIR", runtime_tmp.path())
        .args(["-plugin", "antigravity", "--plugin-dir"])
        .arg(&plugins_root)
        .arg("-j")
        .output()
        .unwrap();
    assert!(
        p_out.status.success(),
        "plugin install failed: {}",
        String::from_utf8_lossy(&p_out.stderr)
    );
    let p_json: serde_json::Value = serde_json::from_slice(&p_out.stdout).unwrap();
    assert_eq!(p_json["plugin_name"], "auto-house");
    let p_bundle = plugins_root.join("auto-house");
    assert!(p_bundle.join("plugin.json").is_file());
    assert!(p_bundle.join("mcp_config.json").is_file());
    assert!(p_bundle.join("hooks.json").is_file());
    assert!(p_bundle.join("assets/logo.svg").is_file());
    assert!(p_bundle.join("rules/AGENTS.md").is_file());
    assert!(p_bundle.join("skills/auto-house/SKILL.md").is_file());

    // `rules/AGENTS.md` must NOT start with YAML frontmatter (`---`) per Antigravity plugin rules spec
    let agents_md = fs::read_to_string(p_bundle.join("rules/AGENTS.md")).unwrap();
    assert!(!agents_md.starts_with("---"));
    assert!(agents_md.contains("wallet_a"));

    // `skills/auto-house/SKILL.md` MUST have valid YAML frontmatter where every non-indented line between `---` delimiters contains `key: value`
    let skill_md = fs::read_to_string(p_bundle.join("skills/auto-house/SKILL.md")).unwrap();
    let fm_body = skill_md
        .strip_prefix("---\n")
        .expect("SKILL.md must start with YAML frontmatter")
        .split("\n---\n")
        .next()
        .expect("SKILL.md must close YAML frontmatter");
    for fm_line in fm_body.lines() {
        if !fm_line.starts_with(' ') {
            assert!(
                fm_line.starts_with("name: ") || fm_line.starts_with("description: \""),
                "Unexpected top-level YAML frontmatter line: {fm_line}"
            );
        }
    }

    // 2. Test Antigravity Turn Gate Hooks (`pre-invocation` -> `pre-tool-use` -> `post-tool-use`)
    let call_hook = |event: &str, payload: serde_json::Value| -> serde_json::Value {
        let mut child = Command::new(ah_bin)
            .args(["--hook", event])
            .env("PLUGIN_DATA", &plugin_data)
            .env("AH_RUNTIME_DIR", runtime_tmp.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(serde_json::to_string(&payload).unwrap().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        serde_json::from_slice(&out.stdout).unwrap()
    };

    // Prepare 3 realistic project directories in `work_tmp`:
    // - `non_py_proj`: Non-Python frontend repo (`package.json` + `.git`, zero Python root markers)
    // - `py_proj_a`: Official Python project A (`pyproject.toml` + `sub/`)
    // - `py_proj_b`: Official Python project B (`requirements.txt`)
    let non_py_proj = work_tmp.path().join("web-frontend");
    fs::create_dir_all(non_py_proj.join(".git")).unwrap();
    fs::create_dir_all(non_py_proj.join("scripts")).unwrap();
    fs::write(non_py_proj.join("package.json"), "{}").unwrap();

    let py_proj_a = work_tmp.path().join("py-service-a");
    fs::create_dir_all(py_proj_a.join("sub")).unwrap();
    fs::write(py_proj_a.join("pyproject.toml"), "[project]\nname = 'a'\n").unwrap();

    let py_proj_b = work_tmp.path().join("py-service-b");
    fs::create_dir_all(&py_proj_b).unwrap();
    fs::write(py_proj_b.join("requirements.txt"), "httpx>=0.27\n").unwrap();

    let pa_str = py_proj_a.to_str().unwrap();
    let pa_sub_str = py_proj_a.join("sub").to_str().unwrap().to_string();
    let pb_str = py_proj_b.to_str().unwrap();
    let non_py_str = non_py_proj.to_str().unwrap();

    // Start of Turn 1 (`invocationNum` omitted = proto3 default `0`)
    let _ = call_hook(
        "pre-invocation",
        serde_json::json!({ "conversationId": "conv-1" }),
    );

    // (A) Non-Python project (`web-frontend`): ZERO restrictions on both `.ts` AND helper `.py` files without scanning!
    let allow_non_py_ts = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-1",
            "toolCall": { "name": "edit_file", "args": { "Path": format!("{non_py_str}/src/index.ts") } }
        }),
    );
    assert_eq!(allow_non_py_ts["decision"], "allow");

    let allow_non_py_script = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-1",
            "toolCall": { "name": "write_file", "args": { "Path": format!("{non_py_str}/scripts/gen_icons.py") } }
        }),
    );
    assert_eq!(allow_non_py_script["decision"], "allow");

    // (B) Official Python Project A (`pyproject.toml`):
    //     Before `-e` + `-t`, BOTH `.py` AND auxiliary non-`.py` (`README.md`) edits are DENIED!
    let deny_pa_py_before = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-1",
            "toolCall": { "name": "edit_file", "args": { "Path": format!("{pa_str}/app.py") } }
        }),
    );
    assert_eq!(deny_pa_py_before["decision"], "deny");

    let deny_pa_md_before = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-1",
            "toolCall": { "name": "edit_file", "args": { "Path": format!("{pa_str}/README.md") } }
        }),
    );
    assert_eq!(deny_pa_md_before["decision"], "deny");

    let deny_pa_change_before = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-1",
            "toolCall": {
                "name": "auto-house_ah_ah_change",
                "args": { "action": "edit", "project_path": pa_str }
            }
        }),
    );
    assert_eq!(deny_pa_change_before["decision"], "deny");

    // Call `ah_elements` only on `py_proj_a` -> still DENIED (missing `ah_tree`)!
    let _ = call_hook(
        "post-tool-use",
        serde_json::json!({
            "conversationId": "conv-1",
            "toolCall": {
                "name": "auto-house_ah_ah_elements",
                "args": { "project_path": pa_str }
            }
        }),
    );
    let still_deny_md = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-1",
            "toolCall": { "name": "edit_file", "args": { "Path": format!("{pa_str}/README.md") } }
        }),
    );
    assert_eq!(still_deny_md["decision"], "deny");

    // Lazy partial subfolder `ah_tree` on `py_proj_a/sub` does NOT unlock `py_proj_a` root!
    let _ = call_hook(
        "post-tool-use",
        serde_json::json!({
            "conversationId": "conv-1",
            "toolCall": {
                "name": "auto-house_ah_ah_tree",
                "args": { "project_path": pa_sub_str }
            }
        }),
    );
    let still_deny_partial = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-1",
            "toolCall": {
                "name": "auto-house_ah_ah_change",
                "args": { "action": "add", "project_path": pa_str }
            }
        }),
    );
    assert_eq!(still_deny_partial["decision"], "deny");

    // Call `ah_tree` on `py_proj_a` root -> NOW `py_proj_a` is unlocked for Turn 1:
    // - Non-`.py` files (`README.md`) in `py_proj_a` are ALLOWED via native `edit_file`!
    // - `.py` files in `py_proj_a` are STILL DENIED via native `edit_file`, and ALLOWED via `ah_change`!
    let _ = call_hook(
        "post-tool-use",
        serde_json::json!({
            "conversationId": "conv-1",
            "toolCall": {
                "name": "auto-house_ah_ah_tree",
                "args": { "project_path": pa_str }
            }
        }),
    );
    let _ = call_hook(
        "pre-invocation",
        serde_json::json!({ "conversationId": "conv-1", "invocationNum": 2 }),
    );
    let allow_pa_md_after = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-1",
            "toolCall": { "name": "edit_file", "args": { "Path": format!("{pa_str}/README.md") } }
        }),
    );
    assert_eq!(allow_pa_md_after["decision"], "allow");

    let still_deny_pa_native_py = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-1",
            "toolCall": { "name": "edit_file", "args": { "Path": format!("{pa_str}/app.py") } }
        }),
    );
    assert_eq!(still_deny_pa_native_py["decision"], "deny");

    let allow_pa_change = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-1",
            "toolCall": {
                "name": "auto-house_ah_ah_change",
                "args": { "action": "edit", "project_path": pa_str }
            }
        }),
    );
    assert_eq!(allow_pa_change["decision"], "allow");

    // (C) Cross-project isolation ("扫 A 改 B"): `py_proj_b` (`requirements.txt`) was NOT scanned yet -> DENIED!
    let deny_pb_cross = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-1",
            "toolCall": { "name": "edit_file", "args": { "Path": format!("{pb_str}/Dockerfile") } }
        }),
    );
    assert_eq!(deny_pb_cross["decision"], "deny");

    // Scan `py_proj_b` via Lazy MCP `call_mcp_tool` -> unlocks `py_proj_b` (`Dockerfile` via `edit_file` + `.py` via `ah_change`)!
    let _ = call_hook(
        "post-tool-use",
        serde_json::json!({
            "conversationId": "conv-1",
            "toolCall": {
                "name": "call_mcp_tool",
                "args": {
                    "ServerName": "auto-house_ah",
                    "ToolName": "ah_elements",
                    "Arguments": { "project_path": pb_str }
                }
            }
        }),
    );
    let _ = call_hook(
        "post-tool-use",
        serde_json::json!({
            "conversationId": "conv-1",
            "toolCall": {
                "name": "call_mcp_tool",
                "args": {
                    "ServerName": "auto-house_ah",
                    "ToolName": "ah_tree",
                    "Arguments": { "project_path": pb_str }
                }
            }
        }),
    );
    let allow_pb_dockerfile = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-1",
            "toolCall": { "name": "edit_file", "args": { "Path": format!("{pb_str}/Dockerfile") } }
        }),
    );
    assert_eq!(allow_pb_dockerfile["decision"], "allow");

    let allow_pb_lazy_change = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-1",
            "toolCall": {
                "name": "call_mcp_tool",
                "args": {
                    "ServerName": "auto-house_ah",
                    "ToolName": "ah_change",
                    "Arguments": { "action": "edit", "project_path": pb_str }
                }
            }
        }),
    );
    assert_eq!(allow_pb_lazy_change["decision"], "allow");

    // (D) Start of Turn 2 (`invocationNum: 0`) -> resets ALL roots back to DENY, while `init` on a new folder is allowed!
    let _ = call_hook(
        "pre-invocation",
        serde_json::json!({ "conversationId": "conv-1", "invocationNum": 0 }),
    );
    let deny_turn_2_after_reset = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-1",
            "toolCall": { "name": "edit_file", "args": { "Path": format!("{pa_str}/README.md") } }
        }),
    );
    assert_eq!(deny_turn_2_after_reset["decision"], "deny");

    let brand_new_dir = work_tmp.path().join("fresh-new-py");
    let allow_init_new = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-1",
            "toolCall": {
                "name": "call_mcp_tool",
                "args": {
                    "ServerName": "auto-house_ah",
                    "ToolName": "ah_change",
                    "Arguments": { "action": "init", "project_path": brand_new_dir.to_str().unwrap() }
                }
            }
        }),
    );
    assert_eq!(allow_init_new["decision"], "allow");

    // 3. Test Standalone `ah --mcp` Server (JSON-RPC 2.0 over stdio + MCP App UI resources + full tool lifecycle!)
    let mut mcp = Command::new(ah_bin)
        .arg("--mcp")
        .env("AH_RUNTIME_DIR", runtime_tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut mcp_in = mcp.stdin.take().unwrap();
    let mut mcp_out = BufReader::new(mcp.stdout.take().unwrap());

    let mut rpc = |req: serde_json::Value| -> serde_json::Value {
        writeln!(mcp_in, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        mcp_in.flush().unwrap();
        let mut line = String::new();
        mcp_out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };

    // `initialize` returns embedded workflow instructions
    let init_resp = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "protocolVersion": "2025-03-26" }
    }));
    let instructions = init_resp["result"]["instructions"].as_str().unwrap();
    assert!(instructions.contains("wallet_a"));
    assert!(instructions.contains("ah_elements"));

    // `tools/list` exposes all 19 tools ( 16 1:1 CLI/MCP + 1 `ah_global` + 2 internal UI app endpoints )
    let tools_resp = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list"
    }));
    assert_eq!(tools_resp["result"]["tools"].as_array().unwrap().len(), 19);

    // `resources/read` serves `text/html;profile=mcp-app` with injected view kind & clipboardWrite permission
    let res_read = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "resources/read",
        "params": { "uri": "ui://auto-house/tree.html" }
    }));
    let html_txt = res_read["result"]["contents"][0]["text"].as_str().unwrap();
    assert_eq!(
        res_read["result"]["contents"][0]["mimeType"],
        "text/html;profile=mcp-app"
    );
    assert!(html_txt.contains("window.__AH_VIEW_KIND__ = \"tree\";"));
    assert!(html_txt.contains("data-view=\"tree\""));
    assert!(!html_txt.contains("pollLangOnly"));
    assert!(!html_txt.contains("wrapCjkRuns"));
    assert!(!html_txt.contains("--ah-cjk-shift"));

    let mon_read = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 31,
        "method": "resources/read",
        "params": { "uri": "ui://auto-house/monitor.html" }
    }));
    let mon_html = mon_read["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(mon_html.contains("data-view=\"monitor\""));
    assert!(mon_html.contains("overflow-y: scroll"));
    assert!(mon_html.contains("window.__ahCopyId"));
    assert!(mon_html.contains(".rh-id .ah-opt-glyph"));
    assert!(!mon_html.contains(".round-item.is-latest .rh-id {"));
    assert!(!mon_html.contains("window.__ahSetLang"));
    assert!(!mon_html.contains("ah-lang-switch"));
    assert!(!mon_html.contains("lastAutoExpandedTopId"));
    assert!(
        mon_read["result"]["contents"][0]["_meta"]["ui"]["permissions"]["clipboardWrite"]
            .is_object()
    );

    // Call `ah_change` (`init`) + `ah_elements` + `ah_end` + `ah_app_poll` via MCP!
    let chg_resp = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": {
            "name": "ah_change",
            "arguments": {
                "action": "init",
                "project_path": proj_dir.to_str().unwrap(),
                "author_name": "AutoHouse Dev",
                "author_email": "dev@autohouse.local",
                "summary": "MCP test project"
            }
        }
    }));
    assert_eq!(chg_resp["result"]["isError"], false);
    assert_eq!(chg_resp["result"]["structuredContent"]["ui_kind"], "change");

    let el_resp = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "tools/call",
        "params": {
            "name": "ah_elements",
            "arguments": { "project_path": proj_dir.to_str().unwrap() }
        }
    }));
    assert_eq!(el_resp["result"]["isError"], false);
    assert!(
        el_resp["result"]["structuredContent"]["elements_preview"]
            .as_str()
            .unwrap()
            .contains("[pkg mcp_demo]")
    );

    let end_resp = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 6,
        "method": "tools/call",
        "params": {
            "name": "ah_end",
            "arguments": { "note": "initial scaffold" }
        }
    }));
    assert_eq!(end_resp["result"]["isError"], false);
    assert_eq!(
        end_resp["result"]["structuredContent"]["sealed"], true,
        "end_resp: {end_resp}"
    );

    let poll_resp = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/call",
        "params": { "name": "ah_app_poll", "arguments": {} }
    }));
    assert_eq!(
        poll_resp["result"]["structuredContent"]["rounds_report"]["rounds"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    drop(mcp_in);
    let _ = mcp.wait();
    let _ = Command::new(ah_bin)
        .arg("--stop")
        .env("AH_RUNTIME_DIR", runtime_tmp.path())
        .output();
}

#[test]
fn test_language_switch_30_round_history_time_machine_undo_and_post_invocation_summary() {
    use std::io::Write as _;
    use std::process::Stdio;

    let data_tmp = TempDir::new().unwrap();
    seed_py_pack_dir(data_tmp.path());
    let work_tmp = TempDir::new().unwrap();
    let plugins_dir = work_tmp.path().join("plugins");
    let proj_dir = work_tmp.path().join("time_machine_demo");
    let ah_bin = env!("CARGO_BIN_EXE_ah");

    let run_ah = |args: &[&str], stdin_data: Option<&str>| -> std::process::Output {
        let mut cmd = Command::new(ah_bin);
        cmd.env("AH_DATA_DIR", data_tmp.path())
            .env("AH_RUNTIME_DIR", data_tmp.path())
            .arg("--no-daemon")
            .args(args);
        if let Some(body) = stdin_data {
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = cmd.spawn().unwrap();
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(body.as_bytes())
                .unwrap();
            child.wait_with_output().unwrap()
        } else {
            cmd.stdin(Stdio::null()).output().unwrap()
        }
    };

    // 1. Pure-English plugin install (`rules/AGENTS.md` + `SKILL.md` contain zero Chinese, and legacy `-l cn` UI locale is rejected)
    let removed_cn_locale = run_ah(&["-l", "cn"], None);
    assert!(!removed_cn_locale.status.success());

    let p_install = run_ah(
        &[
            "-p",
            "antigravity",
            "--plugin-dir",
            plugins_dir.to_str().unwrap(),
        ],
        None,
    );
    assert!(p_install.status.success());
    let agents_en = fs::read_to_string(plugins_dir.join("auto-house/rules/AGENTS.md")).unwrap();
    assert!(agents_en.contains("Scope — Managed Language Projects Only"));
    assert!(!agents_en.contains("ah_language"));

    // 2. Round 1 (`init` + `script` -> `-n`), Round 2 (`add` -> `-n`), Round 3 (`edit` -> `-n`)
    let r1_init = run_ah(
        &[
            "-c",
            "init",
            proj_dir.to_str().unwrap(),
            "--author-name",
            "AutoHouse Dev",
            "--author-email",
            "dev@autohouse.local",
            "--summary",
            "Time machine pkg",
        ],
        None,
    );
    assert!(r1_init.status.success());
    let r1_script = run_ah(
        &["-c", "script", "core.py", proj_dir.to_str().unwrap()],
        Some("VAL = 1\n\n\ndef compute() -> int:\n    return VAL\n"),
    );
    assert!(r1_script.status.success());
    let core_py = proj_dir.join("core.py");
    let state_after_r1 = fs::read_to_string(&core_py).unwrap();

    let seal_r1 = run_ah(&["-n", "round 1 init", "-j"], None);
    assert!(seal_r1.status.success());
    let r1_json: serde_json::Value = serde_json::from_slice(&seal_r1.stdout).unwrap();
    assert_eq!(r1_json["sealed"], true);
    let r1_id = r1_json["round"]["id"].as_str().unwrap().to_string();
    assert!(r1_id.starts_with("r1-"));

    // Round 2: create a second file `extra.py` and add a function to `core.py`
    let r2_extra = run_ah(
        &["-c", "script", "extra.py", proj_dir.to_str().unwrap()],
        Some("EXTRA = True\n"),
    );
    assert!(r2_extra.status.success());
    let r2_add = run_ah(
        &["-c", "add", "compute", proj_dir.to_str().unwrap()],
        Some("def compute_v2() -> int:\n    return VAL + 10\n"),
    );
    assert!(r2_add.status.success());
    let seal_r2 = run_ah(&["-n", "round 2 add", "-j"], None);
    assert!(seal_r2.status.success());
    let r2_id =
        serde_json::from_slice::<serde_json::Value>(&seal_r2.stdout).unwrap()["round"]["id"]
            .as_str()
            .unwrap()
            .to_string();
    assert!(proj_dir.join("extra.py").is_file());

    // Round 3: edit `VAL = 1` -> `VAL = 99`
    let cur_before_r3 = fs::read_to_string(&core_py).unwrap();
    let val_line_r3 = cur_before_r3
        .lines()
        .position(|l| l.starts_with("VAL = "))
        .unwrap()
        + 1;
    let r3_edit = run_ah(
        &[
            "-c",
            "edit",
            "VAL",
            proj_dir.to_str().unwrap(),
            "--lines",
            &val_line_r3.to_string(),
            "--head",
            "VAL = 1",
            "--tail",
            "VAL = 1",
        ],
        Some("VAL = 99\n"),
    );
    assert!(
        r3_edit.status.success(),
        "r3_edit stderr: {}",
        String::from_utf8_lossy(&r3_edit.stderr)
    );
    let seal_r3 = run_ah(&["-n", "round 3 edit", "-j"], None);
    assert!(seal_r3.status.success());

    // `ah -u -j` (no ID) lists all 3 rounds newest-first
    let list_out = run_ah(&["-u", "-j"], None);
    assert!(list_out.status.success());
    let list_json: serde_json::Value = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(list_json["rounds"].as_array().unwrap().len(), 3);
    assert_eq!(list_json["max_rounds"], 30);

    // Dirty external edit protection: modify `core.py` manually -> `ah -u <r2_id>` refuses without `--force`!
    fs::write(&core_py, "DIRTY_EXTERNAL = 777\n").unwrap();
    let dirty_undo = run_ah(&["-u", &r2_id], None);
    assert!(!dirty_undo.status.success());
    assert!(String::from_utf8_lossy(&dirty_undo.stderr).contains("--force"));

    // With `--force`, `ah -u <r2_id> --force` rolls back Round 3 AND Round 2:
    // - `extra.py` (created in Round 2) is deleted!
    // - `core.py` returns byte-for-byte to `state_after_r1`!
    // - Only Round 1 remains in `ah -u -j`!
    let ok_undo = run_ah(&["-u", &r2_id, "--force", "-j"], None);
    assert!(
        ok_undo.status.success(),
        "undo stderr: {}",
        String::from_utf8_lossy(&ok_undo.stderr)
    );
    let undo_json: serde_json::Value = serde_json::from_slice(&ok_undo.stdout).unwrap();
    assert_eq!(undo_json["undone_rounds"].as_array().unwrap().len(), 2);
    assert_eq!(undo_json["remaining_rounds"], 1);
    assert!(!proj_dir.join("extra.py").exists());
    assert_eq!(fs::read_to_string(&core_py).unwrap(), state_after_r1);

    // 3. 30-Round Retention Cap & Orphan Blob Garbage Collection
    for idx in 2..=34 {
        let cur = fs::read_to_string(&core_py).unwrap();
        let (val_idx0, val_line_str) = cur
            .lines()
            .enumerate()
            .find(|(_, l)| l.starts_with("VAL = "))
            .unwrap();
        let val_line_trimmed = val_line_str.trim();
        let edit_i = run_ah(
            &[
                "-c",
                "edit",
                "VAL",
                proj_dir.to_str().unwrap(),
                "--lines",
                &(val_idx0 + 1).to_string(),
                "--head",
                &val_line_trimmed[..val_line_trimmed.len().min(8)],
                "--tail",
                &val_line_trimmed[val_line_trimmed.len().saturating_sub(8)..],
            ],
            Some(&format!("VAL = {idx}\n")),
        );
        assert!(
            edit_i.status.success(),
            "edit_i stderr: {}",
            String::from_utf8_lossy(&edit_i.stderr)
        );
        let seal_i = run_ah(&["-n"], None);
        assert!(seal_i.status.success());
    }
    let capped_out = run_ah(&["-u", "-j"], None);
    let capped_json: serde_json::Value = serde_json::from_slice(&capped_out.stdout).unwrap();
    assert_eq!(capped_json["max_rounds"], 30);
    assert_eq!(capped_json["rounds"].as_array().unwrap().len(), 30);

    // 4. Antigravity `PostInvocation` Final-Reply Auto-Seal + `metadata.user_markdown` Summary & `Stop` Hook
    let call_hook = |event: &str, payload: serde_json::Value| -> serde_json::Value {
        let mut child = Command::new(ah_bin)
            .args(["--hook", event])
            .env("AH_DATA_DIR", data_tmp.path())
            .env("AH_RUNTIME_DIR", data_tmp.path())
            .env("PLUGIN_DATA", data_tmp.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(serde_json::to_string(&payload).unwrap().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        serde_json::from_slice(&out.stdout).unwrap()
    };

    // Stage an auxiliary `README.md` edit via `pre-tool-use` + disk write + `post-tool-use` AND verify
    // that an intra-turn background task wakeup (`SYSTEM_MESSAGE` firing `PreInvocation` with `invocationNum: 0`)
    // PRESERVES `TurnGateState` (`elements_roots`, `tree_roots`, `turn_touched_project`) rather than wiping it!
    let readme_path = proj_dir.join("README.md");
    fs::write(&readme_path, "# Demo\n").unwrap();
    let transcript_path = work_tmp.path().join("transcript.jsonl");
    let artifact_dir = work_tmp.path().join("conv-artifacts");
    fs::create_dir_all(&artifact_dir).unwrap();
    fs::write(
        &transcript_path,
        "{\"step_index\":10,\"type\":\"USER_INPUT\",\"created_at\":\"2026-12-27T16:40:00Z\",\"content\":\"update readme\"}\n",
    )
    .unwrap();

    let _ = call_hook(
        "pre-invocation",
        serde_json::json!({
            "conversationId": "conv-hook",
            "invocationNum": 0,
            "transcriptPath": transcript_path.to_str().unwrap()
        }),
    );
    let _ = call_hook(
        "post-tool-use",
        serde_json::json!({
            "conversationId": "conv-hook",
            "toolCall": { "name": "auto-house_ah_ah_elements", "args": { "project_path": proj_dir.to_str().unwrap() } }
        }),
    );
    let _ = call_hook(
        "post-tool-use",
        serde_json::json!({
            "conversationId": "conv-hook",
            "toolCall": { "name": "auto-house_ah_ah_tree", "args": { "project_path": proj_dir.to_str().unwrap() } }
        }),
    );
    let pre_md = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-hook",
            "toolCall": { "name": "edit_file", "args": { "Path": readme_path.to_str().unwrap() } }
        }),
    );
    assert_eq!(pre_md["decision"], "allow");
    fs::write(&readme_path, "# Demo\nUpdated line 1\nUpdated line 2\n").unwrap();
    let _ = call_hook(
        "post-tool-use",
        serde_json::json!({
            "conversationId": "conv-hook",
            "toolCall": { "name": "edit_file", "args": { "Path": readme_path.to_str().unwrap() } }
        }),
    );

    // Simulate background `run_command` task finishing and waking the agent with `<SYSTEM_MESSAGE>` (`invocationNum: 0`, SAME `USER_INPUT` step 10!)
    fs::write(
        &transcript_path,
        concat!(
            "{\"step_index\":10,\"type\":\"USER_INPUT\",\"created_at\":\"2026-12-27T16:40:00Z\",\"content\":\"update readme\"}\n",
            "{\"step_index\":11,\"type\":\"PLANNER_RESPONSE\",\"content\":\"running build\",\"tool_calls\":[{\"id\":\"1\",\"name\":\"run_command\"}]}\n",
            "{\"step_index\":12,\"type\":\"SYSTEM_MESSAGE\",\"content\":\"Task finished with code 0\"}\n"
        ),
    )
    .unwrap();
    let _ = call_hook(
        "pre-invocation",
        serde_json::json!({
            "conversationId": "conv-hook",
            "invocationNum": 0,
            "transcriptPath": transcript_path.to_str().unwrap()
        }),
    );
    // After async wakeup in the same user turn, `-e` + `-t` scan gate AND `turn_touched_project` MUST still be preserved!
    let post_wakeup_edit_check = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-hook",
            "toolCall": {
                "name": "auto-house_ah_ah_change",
                "args": { "action": "edit", "project_path": proj_dir.to_str().unwrap() }
            }
        }),
    );
    assert_eq!(
        post_wakeup_edit_check["decision"], "allow",
        "Background task wakeup inside the same user turn must preserve -e/-t scan gate: {post_wakeup_edit_check}"
    );

    // 4z. Multi-conversation concurrent isolation regression test (`Vertex...` Q&A leak):
    // While `conv-hook` has unsealed staged Python project edits sitting in `active.json`,
    // a concurrent Q&A conversation (`conv-vertex-qa`) starts a turn, runs `search_web` (0 Python edits),
    // and finishes (`Stop` hook). `conv-vertex-qa` MUST receive `"allow"` (never `"continue"`!)
    // and MUST NOT steal or seal `conv-hook`'s staged edits!
    let qa_transcript = work_tmp.path().join("transcript_qa.jsonl");
    let qa_artifacts = work_tmp.path().join("qa-artifacts");
    fs::create_dir_all(&qa_artifacts).unwrap();
    fs::write(
        &qa_transcript,
        concat!(
            "{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"Is GitHub Organization free?\"}\n",
            "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"content\":\"Yes, GitHub Free for organizations is $0/month.\"}\n"
        ),
    )
    .unwrap();
    let _ = call_hook(
        "pre-invocation",
        serde_json::json!({ "conversationId": "conv-vertex-qa", "invocationNum": 0 }),
    );
    let _ = call_hook(
        "post-tool-use",
        serde_json::json!({
            "conversationId": "conv-vertex-qa",
            "toolCall": { "name": "search_web", "args": { "query": "GitHub Free organization" } }
        }),
    );
    let qa_stop_while_other_staged = call_hook(
        "stop",
        serde_json::json!({
            "conversationId": "conv-vertex-qa",
            "hookEventName": "Stop",
            "fullyIdle": true,
            "terminationReason": "NO_TOOL_CALL",
            "continuationActive": false,
            "artifactDirectoryPath": qa_artifacts.to_str().unwrap(),
            "transcriptPath": qa_transcript.to_str().unwrap()
        }),
    );
    assert_eq!(
        qa_stop_while_other_staged["decision"], "allow",
        "Concurrent Q&A conversation must NEVER be blocked by another conversation's staged files: {qa_stop_while_other_staged}"
    );

    // Also start a third Q&A conversation (`conv-other-qa`) BEFORE `conv-hook` seals its round,
    // so we verify that `conv-hook` sealing a new round `seq >= round_seq_at_turn_start` does NOT leak into `conv-other-qa` either!
    let _ = call_hook(
        "pre-invocation",
        serde_json::json!({ "conversationId": "conv-other-qa", "invocationNum": 0 }),
    );

    // 4a. Simulate AI in `conv-hook` forgetting `@ah_round` & `<agent-embed>` on normal stop -> `Stop` hook MUST catch `conv-hook` (`decision == "continue"`)!
    fs::write(
        &transcript_path,
        concat!(
            "{\"step_index\":10,\"type\":\"USER_INPUT\",\"created_at\":\"2026-12-27T16:40:00Z\",\"content\":\"update readme\"}\n",
            "{\"step_index\":11,\"type\":\"PLANNER_RESPONSE\",\"content\":\"editing\",\"tool_calls\":[{\"id\":\"1\",\"name\":\"edit_file\"}]}\n",
            "{\"step_index\":13,\"type\":\"PLANNER_RESPONSE\",\"content\":\"All done without embed.\"}\n"
        ),
    )
    .unwrap();

    let stop_remind = call_hook(
        "stop",
        serde_json::json!({
            "conversationId": "conv-hook",
            "terminationReason": "NO_TOOL_CALL",
            "continuationActive": false,
            "artifactDirectoryPath": artifact_dir.to_str().unwrap(),
            "transcriptPath": transcript_path.to_str().unwrap()
        }),
    );
    assert_eq!(stop_remind["decision"], "continue");
    let remind_reason = stop_remind["reason"].as_str().unwrap();
    assert!(
        remind_reason.contains("@ah_round"),
        "reason: {remind_reason}"
    );
    assert!(
        remind_reason.contains("<agent-embed"),
        "reason: {remind_reason}"
    );

    // 4b. AI in `conv-hook` calls `write_file` with 2-token `"@ah_round: update readme"` -> `PreToolUse` seals round & overwrites `Content`!
    let widget_file = artifact_dir.join("ah_round_demo.html");
    let overwrite_out = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-hook",
            "toolCall": {
                "name": "write_file",
                "args": {
                    "Path": widget_file.to_str().unwrap(),
                    "Content": "@ah_round: update readme",
                    "Overwrite": true
                }
            }
        }),
    );
    assert_eq!(overwrite_out["decision"], "allow");
    let html_overwritten = overwrite_out["overwrite"]["Content"].as_str().unwrap();
    assert!(html_overwritten.starts_with("<!DOCTYPE html>"));
    assert!(html_overwritten.contains(r#"<span class="ah-mode">End</span>"#));
    assert!(!html_overwritten.contains(r#"<span class="ah-mode">Round</span>"#));
    assert!(html_overwritten.contains("max-height: 320px"));
    assert!(!html_overwritten.contains("CLICK TO EXPAND"));
    assert!(html_overwritten.contains("README.md"));
    assert!(html_overwritten.contains("Updated line 1"));
    assert!(html_overwritten.contains("update readme"));
    assert!(html_overwritten.contains("ah -u"));

    // Verify `conv-other-qa` (whose turn started BEFORE `conv-hook` sealed its round!) STILL receives `"allow"` on `Stop`!
    let other_qa_stop_after_seal = call_hook(
        "stop",
        serde_json::json!({
            "conversationId": "conv-other-qa",
            "hookEventName": "Stop",
            "fullyIdle": true,
            "terminationReason": "NO_TOOL_CALL",
            "continuationActive": false,
            "artifactDirectoryPath": qa_artifacts.to_str().unwrap(),
            "transcriptPath": qa_transcript.to_str().unwrap()
        }),
    );
    assert_eq!(
        other_qa_stop_after_seal["decision"], "allow",
        "Sibling conversation started before another conversation sealed must NEVER be blocked: {other_qa_stop_after_seal}"
    );

    // 4c. AI emits final reply containing `<agent-embed ...>` -> `Stop` hook allows clean completion!
    fs::write(
        &transcript_path,
        format!(
            concat!(
                "{{\"step_index\":10,\"type\":\"USER_INPUT\",\"created_at\":\"2026-12-27T16:40:00Z\",\"content\":\"update readme\"}}\n",
                "{{\"step_index\":14,\"type\":\"PLANNER_RESPONSE\",\"content\":\"Done.\\n\\n<agent-embed src=\\\"file:///{}\\\"></agent-embed>\"}}\n"
            ),
            widget_file.to_string_lossy().replace('\\', "/").trim_start_matches('/')
        ),
    )
    .unwrap();
    let stop_ok = call_hook(
        "stop",
        serde_json::json!({
            "conversationId": "conv-hook",
            "terminationReason": "NO_TOOL_CALL",
            "continuationActive": true,
            "artifactDirectoryPath": artifact_dir.to_str().unwrap(),
            "transcriptPath": transcript_path.to_str().unwrap()
        }),
    );
    assert_eq!(stop_ok["decision"], "allow");

    // 4d. A genuinely NEW user message (`step_index: 20`, even with identical text!) MUST reset `TurnGateState`!
    fs::write(
        &transcript_path,
        concat!(
            "{\"step_index\":10,\"type\":\"USER_INPUT\",\"created_at\":\"2026-12-27T16:40:00Z\",\"content\":\"update readme\"}\n",
            "{\"step_index\":20,\"type\":\"USER_INPUT\",\"created_at\":\"2026-12-27T16:45:00Z\",\"content\":\"update readme\"}\n"
        ),
    )
    .unwrap();
    let _ = call_hook(
        "pre-invocation",
        serde_json::json!({
            "conversationId": "conv-hook",
            "invocationNum": 0,
            "transcriptPath": transcript_path.to_str().unwrap()
        }),
    );
    let new_turn_requires_rescan = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-hook",
            "toolCall": {
                "name": "auto-house_ah_ah_change",
                "args": { "action": "edit", "project_path": proj_dir.to_str().unwrap() }
            }
        }),
    );
    assert_eq!(new_turn_requires_rescan["decision"], "deny");
}

#[cfg(unix)]
#[test]
fn test_v050_cloned_github_init_pep_gates_zed_failsafes_cohesion_and_two_step_git_release() {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;

    let data_tmp = TempDir::new().unwrap();
    seed_py_pack_dir(data_tmp.path());
    let work_tmp = TempDir::new().unwrap();
    let ah_bin = env!("CARGO_BIN_EXE_ah");

    // Set up a mock bin directory containing instant deterministic `uv`, `ruff`, and `basedpyright` shims.
    let mock_bin = work_tmp.path().join("mock_bin");
    fs::create_dir_all(&mock_bin).unwrap();
    let write_executable = |name: &str, body: &str| -> std::path::PathBuf {
        let p = mock_bin.join(name);
        fs::write(&p, body).unwrap();
        let mut perms = fs::metadata(&p).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&p, perms).unwrap();
        p
    };

    // Mock `uv`: creates `dist/release_demo-<ver>-py3-none-any.whl`
    let _uv_bin = write_executable(
        "uv",
        "#!/bin/sh\nmkdir -p dist\ntouch dist/release_demo-0.0.0-py3-none-any.whl\nexit 0\n",
    );
    // Mock `ruff`: fails if any `.py` file contains `TRIGGER_RUFF` without `# noqa` on the same line
    let ruff_bin = write_executable(
        "ruff",
        "#!/bin/sh\nif grep -rn 'TRIGGER_RUFF' . --include='*.py' 2>/dev/null | grep -v '# noqa' >/dev/null 2>&1; then\n  echo 'core.py:1:1: F821 Undefined name TRIGGER_RUFF'\n  exit 1\nfi\nexit 0\n",
    );
    // Mock `basedpyright`: fails if any `.py` file contains `TRIGGER_PYRIGHT` without `# pyright: ignore` or `# type: ignore`
    let pyright_bin = write_executable(
        "basedpyright",
        "#!/bin/sh\nif grep -rn 'TRIGGER_PYRIGHT' . --include='*.py' 2>/dev/null | grep -Ev '# (pyright|type): ignore' >/dev/null 2>&1; then\n  echo 'core.py:1:1 - error: Type mismatch TRIGGER_PYRIGHT'\n  exit 1\nfi\nexit 0\n",
    );

    let orig_path = std::env::var("PATH").unwrap_or_default();
    let merged_path = format!("{}:{orig_path}", mock_bin.display());

    let run_ah = |args: &[&str], stdin_data: Option<&str>| -> std::process::Output {
        let mut cmd = Command::new(ah_bin);
        cmd.env("AH_DATA_DIR", data_tmp.path())
            .env("AH_RUNTIME_DIR", data_tmp.path())
            .env("AH_RUFF_BIN", &ruff_bin)
            .env("AH_BASEDPYRIGHT_BIN", &pyright_bin)
            .env("PATH", &merged_path)
            .arg("--no-daemon")
            .args(args);
        if let Some(body) = stdin_data {
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = cmd.spawn().unwrap();
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(body.as_bytes())
                .unwrap();
            child.wait_with_output().unwrap()
        } else {
            cmd.stdin(Stdio::null()).output().unwrap()
        }
    };

    // ── A. `init` Mandatory Author Gate & Cloned GitHub `[project.urls]` Auto-Binding ──
    let cloned_proj = work_tmp.path().join("release-demo");
    fs::create_dir_all(&cloned_proj).unwrap();

    // Missing `author_name` / `author_email` MUST fail and instruct AI to ask the user
    let missing_author = run_ah(&["-c", "init", cloned_proj.to_str().unwrap()], None);
    assert!(!missing_author.status.success());
    let missing_err = String::from_utf8_lossy(&missing_author.stderr);
    assert!(
        missing_err.contains("author_name")
            && missing_err.to_ascii_lowercase().contains("ask the user"),
        "unexpected missing author error: {missing_err}"
    );

    // Simulate an empty GitHub repo cloned locally (`git init` + `git remote add origin git@github.com:autohouse-org/release-demo.git`)
    assert!(
        Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(&cloned_proj)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .args([
                "remote",
                "add",
                "origin",
                "git@github.com:autohouse-org/release-demo.git",
            ])
            .current_dir(&cloned_proj)
            .status()
            .unwrap()
            .success()
    );

    let ok_init = run_ah(
        &[
            "-c",
            "init",
            cloned_proj.to_str().unwrap(),
            "--author-name",
            "AutoHouse Bot",
            "--author-email",
            "bot@autohouse.dev",
            "--summary",
            "Automated release showcase",
            "-j",
        ],
        None,
    );
    assert!(
        ok_init.status.success(),
        "init stderr: {}",
        String::from_utf8_lossy(&ok_init.stderr)
    );
    let init_json: serde_json::Value = serde_json::from_slice(&ok_init.stdout).unwrap();
    assert_eq!(
        init_json["github_repository_url"],
        "https://github.com/autohouse-org/release-demo.git"
    );
    let init_hint = init_json["hint"]
        .as_str()
        .expect("init must emit non-.py direct-edit hint");
    assert!(init_hint.contains("no `ah` function needed"));
    assert_editorial_paren_spacing("init hint", init_hint, false);
    let pyproject = fs::read_to_string(cloned_proj.join("pyproject.toml")).unwrap();
    assert!(pyproject.contains("name = \"AutoHouse Bot\", email = \"bot@autohouse.dev\""));
    assert!(pyproject.contains("[project.urls]"));
    assert!(
        pyproject.contains("Repository = \"https://github.com/autohouse-org/release-demo.git\"")
    );
    assert!(
        pyproject.contains("Issues = \"https://github.com/autohouse-org/release-demo/issues\"")
    );
    assert!(pyproject.contains("[tool.ruff]"));
    assert!(pyproject.contains("[tool.basedpyright]"));

    // ── B. PEP 8 Naming (`N801`/`N802`), Tab Indentation & `# noqa` Override ──
    let bad_fn = run_ah(
        &[
            "-c",
            "script",
            "release_demo/bad.py",
            cloned_proj.to_str().unwrap(),
        ],
        Some("def badCamelFunc() -> int:\n    return 1\n"),
    );
    assert!(!bad_fn.status.success());
    assert!(String::from_utf8_lossy(&bad_fn.stderr).contains("N802"));

    let bad_cls = run_ah(
        &[
            "-c",
            "script",
            "release_demo/bad_cls.py",
            cloned_proj.to_str().unwrap(),
        ],
        Some("class bad_snake_class:\n    pass\n"),
    );
    assert!(!bad_cls.status.success());
    assert!(String::from_utf8_lossy(&bad_cls.stderr).contains("N801"));

    let bad_tab = run_ah(
        &[
            "-c",
            "script",
            "release_demo/tab.py",
            cloned_proj.to_str().unwrap(),
        ],
        Some("def tab_fn() -> int:\n\treturn 1\n"),
    );
    assert!(!bad_tab.status.success());
    assert!(String::from_utf8_lossy(&bad_tab.stderr).contains("tab indentation"));

    // Intentional `# noqa: N802` inline suppression MUST be honored!
    let ok_noqa = run_ah(
        &[
            "-c",
            "script",
            "release_demo/core.py",
            cloned_proj.to_str().unwrap(),
        ],
        Some(
            "def legacyCamelBridge() -> int:  # noqa: N802\n    return 1\n\n\ndef wallet_open() -> int:\n    return 10\n\n\ndef order_interrupt() -> int:\n    return 0\n\n\ndef wallet_credit() -> int:\n    return 20\n\n\ndef wallet_debit() -> int:\n    return 5\n\n\ndef wallet_settle() -> int:\n    return 15\n",
        ),
    );
    assert!(
        ok_noqa.status.success(),
        "noqa script failed: {}",
        String::from_utf8_lossy(&ok_noqa.stderr)
    );

    // ── C. AST Structural Cohesion Advisories (`[hint:cohesion]`) ──
    let elem_out = run_ah(&["-e", cloned_proj.to_str().unwrap()], None);
    assert!(elem_out.status.success());
    let elem_txt = String::from_utf8_lossy(&elem_out.stdout);
    assert!(
        elem_txt.contains("# [hint:cohesion]") && elem_txt.contains("wallet_*"),
        "expected [hint:cohesion] for split & unencapsulated wallet_* functions:\n{elem_txt}"
    );

    // ── D. Zed `ruff` & `basedpyright` Failsafes on Round End (`-n`) + `# noqa` / `# pyright: ignore` ──
    let core_py = cloned_proj.join("release_demo/core.py");
    fs::write(
        &core_py,
        "def wallet_open() -> int:\n    x = 'TRIGGER_RUFF'\n    y = 'TRIGGER_PYRIGHT'\n    return len(x) + len(y)\n",
    )
    .unwrap();
    // Re-stage `core.py` via `ah -c script --overwrite` so `active.json` tracks it for `-n`
    let restage_fail = run_ah(
        &[
            "-c",
            "script",
            "release_demo/core.py",
            cloned_proj.to_str().unwrap(),
            "--overwrite",
        ],
        Some(
            "def wallet_open() -> int:\n    x = \"TRIGGER_RUFF\"\n    y = \"TRIGGER_PYRIGHT\"\n    return len(x) + len(y)\n",
        ),
    );
    assert!(restage_fail.status.success());

    // `ah -n` MUST fail because mock `ruff` flags `TRIGGER_RUFF`!
    let end_ruff_fail = run_ah(&["-n", "should fail ruff"], None);
    assert!(!end_ruff_fail.status.success());
    assert!(
        String::from_utf8_lossy(&end_ruff_fail.stderr).contains("Ruff failsafe check failed"),
        "unexpected ruff error: {}",
        String::from_utf8_lossy(&end_ruff_fail.stderr)
    );

    // Fix `ruff` with `# noqa: F821`, leaving `TRIGGER_PYRIGHT` unignored -> `ah -n` MUST now fail on `[basedpyright]`!
    let _ = run_ah(
        &[
            "-c",
            "script",
            "release_demo/core.py",
            cloned_proj.to_str().unwrap(),
            "--overwrite",
        ],
        Some(
            "def wallet_open() -> int:\n    x = \"TRIGGER_RUFF\"  # noqa: F821\n    y = \"TRIGGER_PYRIGHT\"\n    return len(x) + len(y)\n",
        ),
    );
    let end_pyright_fail = run_ah(&["-n", "should fail basedpyright"], None);
    assert!(!end_pyright_fail.status.success());
    assert!(
        String::from_utf8_lossy(&end_pyright_fail.stderr)
            .contains("Basedpyright failsafe check failed"),
        "unexpected basedpyright error: {}",
        String::from_utf8_lossy(&end_pyright_fail.stderr)
    );

    // Add `# pyright: ignore[reportAssignmentType]` -> `ah -n -j` MUST pass both failsafes and seal!
    let _ = run_ah(
        &[
            "-c",
            "script",
            "release_demo/core.py",
            cloned_proj.to_str().unwrap(),
            "--overwrite",
        ],
        Some(
            "def wallet_open() -> int:\n    x = \"TRIGGER_RUFF\"  # noqa: F821\n    y = \"TRIGGER_PYRIGHT\"  # pyright: ignore[reportAssignmentType]\n    return len(x) + len(y)\n",
        ),
    );
    let end_ok = run_ah(&["-n", "clean with inline ignores", "-j"], None);
    assert!(
        end_ok.status.success(),
        "end_ok stderr: {}",
        String::from_utf8_lossy(&end_ok.stderr)
    );
    let end_json: serde_json::Value = serde_json::from_slice(&end_ok.stdout).unwrap();
    assert_eq!(end_json["sealed"], true);
    assert_eq!(end_json["ruff_status"], "passed");
    assert_eq!(end_json["basedpyright_status"], "passed");

    // ── E. Two-Step GitHub Build & Push (`ah -b` -> `git status` -> `ah -y`) + Version Bump Guard ──
    let bare_origin = work_tmp.path().join("bare-origin.git");
    assert!(
        Command::new("git")
            .args(["init", "--bare", "-b", "main"])
            .arg(&bare_origin)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .args(["remote", "set-url", "origin", bare_origin.to_str().unwrap()])
            .current_dir(&cloned_proj)
            .status()
            .unwrap()
            .success()
    );

    // Pre-check: if `[project].version` is removed from `pyproject.toml`, `ah -b` MUST abort BEFORE `git add`!
    let orig_pyproject = fs::read_to_string(cloned_proj.join("pyproject.toml")).unwrap();
    let no_ver_pyproject = orig_pyproject.replace("version = \"0.1.0\"\n", "");
    fs::write(cloned_proj.join("pyproject.toml"), &no_ver_pyproject).unwrap();
    let build_no_ver = run_ah(&["-b", cloned_proj.to_str().unwrap()], None);
    assert!(!build_no_ver.status.success());
    assert!(String::from_utf8_lossy(&build_no_ver.stderr).contains("aborted before `git add`"));
    // Restore `pyproject.toml` (`version = "0.1.0"`)
    fs::write(cloned_proj.join("pyproject.toml"), &orig_pyproject).unwrap();

    // Step 1: `ah -b <cloned_proj> -j` builds wheel, runs `git add -A`, and returns `awaiting_confirmation` + `Upgrade to 0.1.0`
    let build_step1 = run_ah(&["-b", cloned_proj.to_str().unwrap(), "-j"], None);
    assert!(
        build_step1.status.success(),
        "build_step1 stderr: {}",
        String::from_utf8_lossy(&build_step1.stderr)
    );
    let b1_json: serde_json::Value = serde_json::from_slice(&build_step1.stdout).unwrap();
    assert_eq!(b1_json["version"], "0.1.0");
    assert_eq!(b1_json["git_release_state"], "awaiting_confirmation");
    assert_eq!(b1_json["git_commit_message"], "Upgrade to 0.1.0");
    assert!(!b1_json["git_status_lines"].as_array().unwrap().is_empty());

    // Step 2: `ah -y -j` commits `"Upgrade to 0.1.0"` (falling back to `[project].authors` even with empty Git identity!) and pushes to `bare_origin`!
    let empty_home = work_tmp.path().join("empty_home");
    fs::create_dir_all(&empty_home).unwrap();
    let confirm_step2 = Command::new(ah_bin)
        .env("AH_DATA_DIR", data_tmp.path())
        .env("AH_RUNTIME_DIR", data_tmp.path())
        .env("AH_RUFF_BIN", &ruff_bin)
        .env("AH_BASEDPYRIGHT_BIN", &pyright_bin)
        .env("PATH", &merged_path)
        .env("HOME", &empty_home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["--no-daemon", "-y", "-j"])
        .output()
        .unwrap();
    assert!(
        confirm_step2.status.success(),
        "ah -y failed: {}",
        String::from_utf8_lossy(&confirm_step2.stderr)
    );
    let y_json: serde_json::Value = serde_json::from_slice(&confirm_step2.stdout).unwrap();
    assert_eq!(y_json["git_release_state"], "pushed");
    assert_eq!(y_json["git_commit_message"], "Upgrade to 0.1.0");
    assert!(!y_json["git_commit_hash"].as_str().unwrap().is_empty());

    // Verify commit landed in `bare_origin.git`!
    let bare_log = Command::new("git")
        .arg("-C")
        .arg(&bare_origin)
        .args(["log", "-1", "--pretty=%s|%an|%ae"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&bare_log.stdout).trim(),
        "Upgrade to 0.1.0|AutoHouse Bot|bot@autohouse.dev"
    );

    // Modify code WITHOUT bumping `0.1.0` -> next `ah -b` MUST reject and tell AI to bump `[project].version`!
    let _ = run_ah(
        &["-c", "add", "wallet_open", cloned_proj.to_str().unwrap()],
        Some("def wallet_close() -> int:\n    return 0\n"),
    );
    let unbumped_build = run_ah(&["-b", cloned_proj.to_str().unwrap()], None);
    assert!(!unbumped_build.status.success());
    assert!(
        String::from_utf8_lossy(&unbumped_build.stderr).contains("has not been incremented"),
        "expected unbumped version guard error, got: {}",
        String::from_utf8_lossy(&unbumped_build.stderr)
    );

    // Bump `0.1.0` -> `0.2.0` -> `ah -b` + `ah -y` pushes `"Upgrade to 0.2.0"` cleanly!
    fs::write(
        cloned_proj.join("pyproject.toml"),
        orig_pyproject.replace("version = \"0.1.0\"", "version = \"0.2.0\""),
    )
    .unwrap();
    let b2 = run_ah(&["-b", cloned_proj.to_str().unwrap(), "-j"], None);
    assert!(
        b2.status.success(),
        "b2 stderr: {}",
        String::from_utf8_lossy(&b2.stderr)
    );
    let y2 = Command::new(ah_bin)
        .env("AH_DATA_DIR", data_tmp.path())
        .env("AH_RUNTIME_DIR", data_tmp.path())
        .env("AH_RUFF_BIN", &ruff_bin)
        .env("AH_BASEDPYRIGHT_BIN", &pyright_bin)
        .env("PATH", &merged_path)
        .env("HOME", &empty_home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["--no-daemon", "-y", cloned_proj.to_str().unwrap(), "-j"])
        .output()
        .unwrap();
    assert!(
        y2.status.success(),
        "y2 stderr: {}",
        String::from_utf8_lossy(&y2.stderr)
    );
    let bare_log_v2 = Command::new("git")
        .arg("-C")
        .arg(&bare_origin)
        .args(["log", "-1", "--pretty=%s"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&bare_log_v2.stdout).trim(),
        "Upgrade to 0.2.0"
    );
}

fn strip_backtick_code_and_md_links(line: &str, is_markdown: bool) -> String {
    let mut no_code = String::with_capacity(line.len());
    let mut in_tick = false;
    for ch in line.chars() {
        if ch == '`' {
            in_tick = !in_tick;
            no_code.push(' ');
        } else if !in_tick {
            no_code.push(ch);
        }
    }
    if !is_markdown {
        return no_code;
    }
    // Strip CSS media-query attributes `media="..."` inside Markdown HTML `<source>` tags
    let no_code = {
        let mut s = no_code;
        while let Some(pos) = s.find("media=\"") {
            let after = pos + "media=\"".len();
            if let Some(end_rel) = s[after..].find('"') {
                s.replace_range(pos..=after + end_rel, " ");
            } else {
                break;
            }
        }
        s
    };
    // Strip Markdown `[label](url)` link targets `](...)`
    let chars: Vec<char> = no_code.chars().collect();
    let mut out = String::with_capacity(no_code.len());
    let mut i = 0;
    while i < chars.len() {
        if i + 1 < chars.len() && chars[i] == ']' && chars[i + 1] == '(' {
            out.push(']');
            i += 2;
            while i < chars.len() && chars[i] != ')' {
                i += 1;
            }
            if i < chars.len() && chars[i] == ')' {
                i += 1;
            }
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn assert_editorial_paren_spacing(surface: &str, text: &str, is_markdown: bool) {
    let mut in_fence = false;
    for (idx, raw_line) in text.lines().enumerate() {
        let lineno = idx + 1;
        if is_markdown && raw_line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let cleaned = strip_backtick_code_and_md_links(raw_line, is_markdown);
        let chars: Vec<char> = cleaned.chars().collect();
        for (ci, &ch) in chars.iter().enumerate() {
            let prev = if ci > 0 { Some(chars[ci - 1]) } else { None };
            let next = chars.get(ci + 1).copied();
            if ch == '(' || ch == '（' {
                let empty_pair = matches!(next, Some(')') | Some('）'));
                assert!(
                    empty_pair || next == Some(' '),
                    "[{surface}:{lineno}] Editorial parenthesis contract violated — opening `{ch}` must be followed by an inner space `( a )`:\n  {raw_line}"
                );
            } else if ch == ')' || ch == '）' {
                let empty_pair = matches!(prev, Some('(') | Some('（'));
                assert!(
                    empty_pair || prev == Some(' '),
                    "[{surface}:{lineno}] Editorial parenthesis contract violated — closing `{ch}` must be preceded by an inner space `( a )`:\n  {raw_line}"
                );
            }
        }
    }
}

#[test]
fn test_editorial_parenthesis_inner_spacing_contract() {
    use std::io::{BufRead, BufReader, Write as _};
    use std::process::Stdio;

    let ah_bin = env!("CARGO_BIN_EXE_ah");
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));

    // 1. Enforce across `ah --help` output (every single line of CLI help!)
    let help_out = Command::new(ah_bin).arg("--help").output().unwrap();
    assert!(help_out.status.success());
    let help_txt = String::from_utf8_lossy(&help_out.stdout);
    assert_editorial_paren_spacing("ah --help", &help_txt, false);

    // 2. Enforce across root and `docs/` Markdown specifications
    for doc_name in [
        "README.md",
        "docs/README_CN.md",
        "docs/VERSION.md",
        "docs/DESIGN.md",
        "docs/CLI_AND_MCP.md",
        "docs/CLI_AND_MCP_CN.md",
        "docs/PYTHON_PACK.md",
        "docs/PYTHON_PACK_CN.md",
    ] {
        let doc_txt = fs::read_to_string(manifest_dir.join(doc_name)).unwrap();
        assert_editorial_paren_spacing(doc_name, &doc_txt, true);
    }

    // 3. Enforce across installed Antigravity plugin (`plugin.json`, `README.md`, `rules/AGENTS.md`, `skills/auto-house/SKILL.md`)
    let tmp = TempDir::new().unwrap();
    seed_py_pack_dir(tmp.path());
    let plugins_dir = tmp.path().join("plugins");
    let p_out = Command::new(ah_bin)
        .env("AH_RUNTIME_DIR", tmp.path())
        .args(["-p", "antigravity", "--plugin-dir"])
        .arg(&plugins_dir)
        .output()
        .unwrap();
    assert!(p_out.status.success());
    assert_editorial_paren_spacing(
        "ah -p antigravity stdout",
        &String::from_utf8_lossy(&p_out.stdout),
        true,
    );

    let bundle = plugins_dir.join("auto-house");
    let plugin_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(bundle.join("plugin.json")).unwrap()).unwrap();
    assert_editorial_paren_spacing(
        "plugin.json description",
        plugin_json["description"].as_str().unwrap(),
        false,
    );
    for rel in ["README.md", "rules/AGENTS.md", "skills/auto-house/SKILL.md"] {
        let txt = fs::read_to_string(bundle.join(rel)).unwrap();
        assert_editorial_paren_spacing(&format!("plugin/{rel}"), &txt, true);
    }

    // 4. Enforce across MCP `initialize` (`instructions`), `prompts/list`, and `tools/list` (`title`, `description`, `inputSchema.properties[*].description`)
    let mut mcp = Command::new(ah_bin)
        .arg("--mcp")
        .env("AH_RUNTIME_DIR", tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut mcp_in = mcp.stdin.take().unwrap();
    let mut mcp_out = BufReader::new(mcp.stdout.take().unwrap());
    let mut rpc = |req: serde_json::Value| -> serde_json::Value {
        writeln!(mcp_in, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        mcp_in.flush().unwrap();
        let mut line = String::new();
        mcp_out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };

    let init_resp = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "protocolVersion": "2025-03-26" }
    }));
    assert_editorial_paren_spacing(
        "MCP initialize.instructions",
        init_resp["result"]["instructions"].as_str().unwrap(),
        true,
    );

    let prompts_resp = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "prompts/list"
    }));
    for p in prompts_resp["result"]["prompts"].as_array().unwrap() {
        if let Some(d) = p["description"].as_str() {
            assert_editorial_paren_spacing("MCP prompt.description", d, false);
        }
    }

    let tools_resp = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/list"
    }));
    for tool in tools_resp["result"]["tools"].as_array().unwrap() {
        let tname = tool["name"].as_str().unwrap_or("tool");
        if let Some(title) = tool["title"].as_str() {
            assert_editorial_paren_spacing(&format!("MCP {tname}.title"), title, false);
        }
        if let Some(desc) = tool["description"].as_str() {
            assert_editorial_paren_spacing(&format!("MCP {tname}.description"), desc, false);
        }
        if let Some(props) = tool["inputSchema"]["properties"].as_object() {
            for (pname, pval) in props {
                if let Some(pdesc) = pval["description"].as_str() {
                    assert_editorial_paren_spacing(
                        &format!("MCP {tname}.{pname}.description"),
                        pdesc,
                        false,
                    );
                }
            }
        }
    }
    drop(mcp_in);
    let _ = mcp.wait();

    // 5. Enforce across UI copy table `var TR = { ... }` in `src/assets/mcp_app.html`
    let app_html = fs::read_to_string(manifest_dir.join("src/assets/mcp_app.html")).unwrap();
    let tr_start = app_html.find("var TR = {").unwrap();
    let tr_end = app_html[tr_start..]
        .find("var dg = window.__AH_VIEW_KIND__")
        .unwrap()
        + tr_start;
    let tr_block = &app_html[tr_start..tr_end];
    for (idx, ln) in tr_block.lines().enumerate() {
        // Extract `"..."` and `` `...` `` string literals inside TR
        let bytes = ln.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let q = bytes[i];
            if q == b'"' || q == b'`' {
                let start = i + 1;
                i += 1;
                while i < bytes.len() && bytes[i] != q {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                if i <= bytes.len() {
                    let raw_str = &ln[start..i.min(bytes.len())];
                    // Strip JS template interpolations `${...}`
                    let mut stripped = String::with_capacity(raw_str.len());
                    let mut chars = raw_str.chars().peekable();
                    while let Some(c) = chars.next() {
                        if c == '$' && chars.peek() == Some(&'{') {
                            let _ = chars.next();
                            for ic in chars.by_ref() {
                                if ic == '}' {
                                    break;
                                }
                            }
                            stripped.push('X');
                        } else {
                            stripped.push(c);
                        }
                    }
                    assert_editorial_paren_spacing(
                        &format!("mcp_app.html TR+{}", idx + 1),
                        &stripped,
                        false,
                    );
                }
            }
            i += 1;
        }
    }
}

#[cfg(unix)]
#[test]
fn test_shared_fs_git_lock_appledouble_and_corrupt_index_auto_heal_on_end_and_build() {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;

    let data_tmp = TempDir::new().unwrap();
    seed_py_pack_dir(data_tmp.path());
    let work_tmp = TempDir::new().unwrap();
    let ah_bin = env!("CARGO_BIN_EXE_ah");

    // Mock instant `uv` builder for deterministic offline wheel packaging
    let mock_bin = work_tmp.path().join("mock_bin");
    fs::create_dir_all(&mock_bin).unwrap();
    let uv_p = mock_bin.join("uv");
    fs::write(
        &uv_p,
        "#!/bin/sh\nmkdir -p dist\ntouch dist/shared_demo-0.0.0-py3-none-any.whl\nexit 0\n",
    )
    .unwrap();
    let mut perms = fs::metadata(&uv_p).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&uv_p, perms).unwrap();
    let merged_path = format!(
        "{}:{}",
        mock_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let bare_origin = work_tmp.path().join("shared-bare.git");
    assert!(
        Command::new("git")
            .args(["init", "--bare", "-b", "main"])
            .arg(&bare_origin)
            .status()
            .unwrap()
            .success()
    );

    let shared_proj = work_tmp.path().join("shared-demo");
    fs::create_dir_all(&shared_proj).unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(&shared_proj)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .args(["remote", "add", "origin", bare_origin.to_str().unwrap()])
            .current_dir(&shared_proj)
            .status()
            .unwrap()
            .success()
    );

    let run_ah = |args: &[&str], stdin_data: Option<&str>| -> std::process::Output {
        let mut cmd = Command::new(ah_bin);
        cmd.current_dir(&shared_proj)
            .env("AH_DATA_DIR", data_tmp.path())
            .env("AH_RUNTIME_DIR", data_tmp.path())
            .env("AH_GIT_LOCK_GRACE_MS", "25")
            .env("AH_WINDOWS_GIT_FLAGS", "1")
            .env("AH_RUFF_BIN", "skip")
            .env("AH_BASEDPYRIGHT_BIN", "skip")
            .env("PATH", &merged_path)
            .arg("--no-daemon")
            .args(args);
        if let Some(body) = stdin_data {
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = cmd.spawn().unwrap();
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(body.as_bytes())
                .unwrap();
            child.wait_with_output().unwrap()
        } else {
            cmd.stdin(Stdio::null()).output().unwrap()
        }
    };

    // Initialize project ( verifying `._*` is included in `.gitignore` ) and commit initial v0.1.0 baseline
    let init_out = run_ah(
        &[
            "-c",
            "init",
            shared_proj.to_str().unwrap(),
            "--author-name",
            "Shared Dev",
            "--author-email",
            "shared@autohouse.dev",
            "--summary",
            "Linux-Mac shared mount test",
        ],
        None,
    );
    assert!(init_out.status.success());
    let init_compact = String::from_utf8_lossy(&init_out.stdout);
    assert!(
        init_compact.contains("hint: Edit `pyproject.toml`")
            && init_compact.contains("no `ah` function needed"),
        "expected post-init direct-edit hint in compact stdout:\n{init_compact}"
    );
    let gitignore_txt = fs::read_to_string(shared_proj.join(".gitignore")).unwrap();
    assert!(gitignore_txt.contains("\n._*\n"));
    assert!(gitignore_txt.contains("\nThumbs.db\n"));
    assert!(gitignore_txt.contains("\nDesktop.ini\n"));

    assert!(
        run_ah(&["-b", shared_proj.to_str().unwrap()], None)
            .status
            .success()
    );
    assert!(
        run_ah(&["-y", shared_proj.to_str().unwrap()], None)
            .status
            .success()
    );
    let _ = run_ah(&["-n", "baseline"], None);

    // Bump version to 0.2.0 and modify Python code in working tree
    let pyproj = fs::read_to_string(shared_proj.join("pyproject.toml")).unwrap();
    fs::write(
        shared_proj.join("pyproject.toml"),
        pyproj.replace("version = \"0.1.0\"", "version = \"0.2.0\""),
    )
    .unwrap();
    let script_out = run_ah(
        &[
            "-c",
            "script",
            "shared_demo/core.py",
            shared_proj.to_str().unwrap(),
        ],
        Some("def shared_ping() -> str:\n    return \"alive-on-smb\"\n"),
    );
    assert!(script_out.status.success());

    // ── 1. Inject Linux <-> Mac <-> Windows SMB anomalies: stale `.lock`s + macOS `._*` + Windows `Thumbs.db`/`Desktop.ini`/`:Zone.Identifier` + truncated `.git/index` ──
    let git_dir = shared_proj.join(".git");
    let inject_smb_corruption = || {
        fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        fs::write(git_dir.join("index.lock"), b"").unwrap();
        fs::write(git_dir.join("HEAD.lock"), b"").unwrap();
        fs::write(git_dir.join("refs/heads/main.lock"), b"").unwrap();
        fs::write(git_dir.join("refs/heads/._main"), b"Mac AppleDouble junk").unwrap();
        fs::write(git_dir.join("Thumbs.db"), b"Windows Explorer thumb cache").unwrap();
        fs::write(git_dir.join("refs/heads/Desktop.ini"), b"[.ShellClassInfo]").unwrap();
        fs::write(
            git_dir.join("HEAD:Zone.Identifier"),
            b"[ZoneTransfer]\r\nZoneId=3",
        )
        .unwrap();
        fs::write(git_dir.join("index"), b"SMB_TRUNCATED_CORRUPT_INDEX").unwrap();
    };
    inject_smb_corruption();

    // Confirm raw `git add .` is genuinely bricked before AutoHouse heals it!
    let raw_git_add_broken = Command::new("git")
        .arg("-C")
        .arg(&shared_proj)
        .args(["add", "."])
        .output()
        .unwrap();
    assert!(!raw_git_add_broken.status.success());

    // `ah -n` MUST auto-heal all locks, purge `._main`, rebuild `.git/index` via non-destructive `git reset`, and preserve working-tree edits!
    let end_healed = run_ah(&["-n", "healed round end", "-j"], None);
    assert!(
        end_healed.status.success(),
        "ah -n failed to heal: {}",
        String::from_utf8_lossy(&end_healed.stderr)
    );
    assert!(!git_dir.join("index.lock").exists());
    assert!(!git_dir.join("HEAD.lock").exists());
    assert!(!git_dir.join("refs/heads/main.lock").exists());
    assert!(!git_dir.join("refs/heads/._main").exists());
    assert!(!git_dir.join("Thumbs.db").exists());
    assert!(!git_dir.join("refs/heads/Desktop.ini").exists());
    assert!(!git_dir.join("HEAD:Zone.Identifier").exists());
    assert!(
        fs::read_to_string(shared_proj.join("shared_demo/core.py"))
            .unwrap()
            .contains("alive-on-smb"),
        "Working-tree edits MUST never be lost during index reset!"
    );
    let end_json: serde_json::Value = serde_json::from_slice(&end_healed.stdout).unwrap();
    let healed_list = serde_json::to_string(&end_json["git_healed"]).unwrap();
    assert!(
        healed_list.contains("index.lock"),
        "healed_list: {healed_list}"
    );
    assert!(healed_list.contains("purged"), "healed_list: {healed_list}");
    assert!(
        healed_list.contains("rebuilt"),
        "healed_list: {healed_list}"
    );

    // Raw `git add --dry-run -A` now succeeds immediately!
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(&shared_proj)
            .args(["add", "--dry-run", "-A"])
            .status()
            .unwrap()
            .success()
    );

    // ── 2. Standalone `ah -n` with 0 staged AutoHouse files STILL heals current directory's Git locks & index! ──
    inject_smb_corruption();
    let standalone_end = run_ah(&["-n", "-j"], None);
    assert!(standalone_end.status.success());
    let standalone_json: serde_json::Value =
        serde_json::from_slice(&standalone_end.stdout).unwrap();
    assert_eq!(standalone_json["sealed"], false);
    assert!(!standalone_json["git_healed"].as_array().unwrap().is_empty());
    assert!(!git_dir.join("index.lock").exists());

    // ── 3. `ah -b` AND `ah -y` both auto-heal SMB lock & index corruption mid-release! ──
    inject_smb_corruption();
    let build_healed = run_ah(&["-b", shared_proj.to_str().unwrap(), "-j"], None);
    assert!(
        build_healed.status.success(),
        "ah -b failed to heal: {}",
        String::from_utf8_lossy(&build_healed.stderr)
    );
    let b_json: serde_json::Value = serde_json::from_slice(&build_healed.stdout).unwrap();
    assert_eq!(b_json["git_release_state"], "awaiting_confirmation");
    assert_eq!(b_json["git_commit_message"], "Upgrade to 0.2.0");
    assert!(!b_json["git_healed"].as_array().unwrap().is_empty());

    // Inject SMB lock + corrupt index AGAIN right between `ah -b` and `ah -y`!
    inject_smb_corruption();
    let confirm_healed = run_ah(&["-y", shared_proj.to_str().unwrap(), "-j"], None);
    assert!(
        confirm_healed.status.success(),
        "ah -y failed to heal & re-stage: {}",
        String::from_utf8_lossy(&confirm_healed.stderr)
    );
    let y_json: serde_json::Value = serde_json::from_slice(&confirm_healed.stdout).unwrap();
    assert_eq!(y_json["git_release_state"], "pushed");
    assert!(!y_json["git_healed"].as_array().unwrap().is_empty());

    let bare_head_msg = Command::new("git")
        .arg("-C")
        .arg(&bare_origin)
        .args(["log", "-1", "--pretty=%s"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&bare_head_msg.stdout).trim(),
        "Upgrade to 0.2.0"
    );
}

#[test]
fn test_v060_installed_language_packs_cli_mcp_console_ui_and_legacy_plugin_cleanup() {
    use std::io::{BufRead, BufReader, Write as _};
    use std::process::Stdio;

    let tmp = TempDir::new().unwrap();
    seed_py_pack_dir(tmp.path());
    let ah_bin = env!("CARGO_BIN_EXE_ah");

    // 1. CLI `ah -i` / `ah --installed` & `ah -ij`
    let out_i = Command::new(ah_bin)
        .env("AH_RUNTIME_DIR", tmp.path())
        .arg("-i")
        .output()
        .unwrap();
    assert!(out_i.status.success());
    let txt_i = String::from_utf8_lossy(&out_i.stdout);
    assert!(
        txt_i.contains("# [installed] auto-house"),
        "txt_i:\n{txt_i}"
    );
    assert!(txt_i.contains("[py] Python"), "txt_i:\n{txt_i}");
    assert!(
        txt_i.contains("from auto_house import ah"),
        "txt_i:\n{txt_i}"
    );
    assert_editorial_paren_spacing("ah -i stdout", &txt_i, false);

    let out_ij = Command::new(ah_bin)
        .env("AH_RUNTIME_DIR", tmp.path())
        .args(["--installed", "-j"])
        .output()
        .unwrap();
    assert!(out_ij.status.success());
    let json_ij: serde_json::Value = serde_json::from_slice(&out_ij.stdout).unwrap();
    assert_eq!(json_ij["platform"], "auto-house");
    assert_eq!(json_ij["installed_codes"], serde_json::json!(["py"]));
    assert_eq!(json_ij["languages"][0]["code"], "py");
    assert_eq!(json_ij["languages"][0]["name"], "Python");
    assert_eq!(
        json_ij["languages"][0]["annotation_import"],
        "from auto_house import ah"
    );

    // 2. MCP `ah_installed` (no conversation-stream UI card) & `ah_app_poll` (`MON Console` ONLY displays `py`)
    let mut mcp = Command::new(ah_bin)
        .arg("--mcp")
        .env("AH_RUNTIME_DIR", tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut mcp_in = mcp.stdin.take().unwrap();
    let mut mcp_out = BufReader::new(mcp.stdout.take().unwrap());
    let mut rpc = |req: serde_json::Value| -> serde_json::Value {
        writeln!(mcp_in, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        mcp_in.flush().unwrap();
        let mut line = String::new();
        mcp_out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };

    let tools_resp = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list"
    }));
    let inst_tool = tools_resp["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "ah_installed")
        .expect("ah_installed tool must exist");
    assert!(
        inst_tool.get("_meta").is_none(),
        "ah_installed must NOT attach an inline conversation-stream UI card"
    );

    let inst_call = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": { "name": "ah_installed", "arguments": {} }
    }));
    assert_eq!(inst_call["result"]["isError"], false);
    assert_eq!(
        inst_call["result"]["structuredContent"]["installed_codes"],
        serde_json::json!(["py"])
    );

    let poll_call = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": { "name": "ah_app_poll", "arguments": {} }
    }));
    assert_eq!(
        poll_call["result"]["structuredContent"]["installed"]["installed_codes"],
        serde_json::json!(["py"])
    );

    let mon_res = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "resources/read",
        "params": { "uri": "ui://auto-house/monitor.html" }
    }));
    let mon_html = mon_res["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(mon_html.contains("[2] INSTALLED LANGUAGE PACKS"));
    assert!(mon_html.contains("lang-pill"));
    assert!(mon_html.contains("[3] ROUND MODIFICATION HISTORY"));

    drop(mcp_in);
    let _ = mcp.wait();

    // 3. `ah -p antigravity` installs `auto-house` AND automatically removes legacy `auto-handle-py`
    let plugins_dir = tmp.path().join("plugins");
    let legacy_bundle = plugins_dir.join("auto-handle-py");
    fs::create_dir_all(&legacy_bundle).unwrap();
    fs::write(legacy_bundle.join("plugin.json"), "{}").unwrap();

    let p_out = Command::new(ah_bin)
        .env("AH_RUNTIME_DIR", tmp.path())
        .args(["-p", "antigravity", "--plugin-dir"])
        .arg(&plugins_dir)
        .output()
        .unwrap();
    assert!(p_out.status.success());
    assert!(
        !legacy_bundle.exists(),
        "legacy auto-handle-py plugin directory must be removed automatically"
    );
    assert!(plugins_dir.join("auto-house/plugin.json").is_file());
    assert!(
        plugins_dir
            .join("auto-house/skills/auto-house/SKILL.md")
            .is_file()
    );
}

#[test]
fn test_v070_dynamic_language_packs_wheel_injection_plugin_sync_console_extensions_upgrade_and_purge()
 {
    use std::io::{BufRead, BufReader, Write as _};
    use std::process::Stdio;

    let home_tmp = short_ipc_tempdir();
    let work_tmp = TempDir::new().unwrap();
    let plugins_dir = work_tmp.path().join("plugins");
    let ah_bin = env!("CARGO_BIN_EXE_ah");

    // ── Phase 1: Fresh install starts with 0 language packs & zero hook restrictions ──
    let out_i0 = Command::new(ah_bin)
        .env("AH_HOME", home_tmp.path())
        .args(["-i", "-j"])
        .output()
        .unwrap();
    assert!(out_i0.status.success());
    let j_i0: serde_json::Value = serde_json::from_slice(&out_i0.stdout).unwrap();
    assert_eq!(j_i0["installed_codes"], serde_json::json!([]));

    let out_i0_txt = Command::new(ah_bin)
        .env("AH_HOME", home_tmp.path())
        .arg("-i")
        .output()
        .unwrap();
    assert!(out_i0_txt.status.success());
    assert_editorial_paren_spacing(
        "ah -i (empty)",
        &String::from_utf8_lossy(&out_i0_txt.stdout),
        false,
    );

    // `ah -e` before `ah -l py` prompts user to run `ah -l py`
    let py_proj = work_tmp.path().join("py_proj");
    fs::create_dir_all(&py_proj).unwrap();
    fs::write(
        py_proj.join("pyproject.toml"),
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(py_proj.join("app.py"), "X = 1\n").unwrap();

    let out_e_uninstalled = Command::new(ah_bin)
        .env("AH_HOME", home_tmp.path())
        .arg("--no-daemon")
        .arg("-e")
        .arg(&py_proj)
        .output()
        .unwrap();
    assert!(!out_e_uninstalled.status.success());
    assert!(
        String::from_utf8_lossy(&out_e_uninstalled.stderr).contains("ah -l py"),
        "expected ah -l py hint, got: {}",
        String::from_utf8_lossy(&out_e_uninstalled.stderr)
    );

    // `PreToolUse` allows direct native `write_file` on `.py` when `[py]` is NOT installed
    let run_pre_hook = |home: &std::path::Path| -> serde_json::Value {
        let mut child = Command::new(ah_bin)
            .args(["--hook", "pre-tool-use"])
            .env("AH_HOME", home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let payload = serde_json::json!({
            "conversationId": "conv-v070",
            "toolCall": {
                "name": "write_file",
                "args": {
                    "Path": py_proj.join("app.py").to_string_lossy(),
                    "Content": "X = 2\n"
                }
            }
        });
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(serde_json::to_string(&payload).unwrap().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        serde_json::from_slice(&out.stdout).unwrap()
    };
    assert_eq!(run_pre_hook(home_tmp.path())["decision"], "allow");

    // Order A: Install Antigravity plugin FIRST while 0 languages are installed
    let out_p0 = Command::new(ah_bin)
        .env("AH_HOME", home_tmp.path())
        .args(["-p", "antigravity", "--plugin-dir"])
        .arg(&plugins_dir)
        .arg("-j")
        .output()
        .unwrap();
    assert!(out_p0.status.success());
    let j_p0: serde_json::Value = serde_json::from_slice(&out_p0.stdout).unwrap();
    assert!(
        j_p0.get("synced_languages").is_none() || j_p0["synced_languages"] == serde_json::json!([])
    );
    let agents_before = fs::read_to_string(plugins_dir.join("auto-house/rules/AGENTS.md")).unwrap();
    assert!(agents_before.contains("none currently installed"));
    assert!(!agents_before.contains("### Language Pack `[py]`"));
    assert_editorial_paren_spacing("AGENTS.md (0 packs)", &agents_before, true);

    // ── Phase 2: `ah -l py <venv>` offline PEP 427 wheel injection + automatic plugin sync ──
    let venv_dir = work_tmp.path().join("isolated_venv");
    let py_host = if cfg!(windows) { "python" } else { "python3" };
    let venv_created = Command::new(py_host)
        .args(["-m", "venv"])
        .arg(&venv_dir)
        .status()
        .is_ok_and(|s| s.success());

    let venv_py = if cfg!(windows) {
        venv_dir.join("Scripts").join("python.exe")
    } else {
        venv_dir.join("bin").join("python3")
    };

    let mut l_cmd = Command::new(ah_bin);
    l_cmd
        .env("AH_HOME", home_tmp.path())
        .env("AH_OFFLINE", "1")
        .args(["-l", "py"]);
    if venv_created && venv_py.is_file() {
        l_cmd.env("AH_PYTHON_BIN", &venv_py);
    } else {
        l_cmd.env("AH_SKIP_PYTHON_PIP", "1");
    }
    let out_l = l_cmd
        .arg("--plugin-dir")
        .arg(&plugins_dir)
        .arg("-j")
        .output()
        .unwrap();
    assert!(
        out_l.status.success(),
        "ah -l py failed: {}",
        String::from_utf8_lossy(&out_l.stderr)
    );
    let j_l: serde_json::Value = serde_json::from_slice(&out_l.stdout).unwrap();
    assert_eq!(j_l["code"], "py");
    assert_eq!(j_l["synced_plugins"], serde_json::json!(["antigravity"]));
    assert!(
        home_tmp
            .path()
            .join(format!(
                "packs/py/auto_house-{}-py3-none-any.whl",
                env!("CARGO_PKG_VERSION")
            ))
            .is_file()
    );

    if venv_created && venv_py.is_file() {
        // Verify pure `@ah` annotation wheel works in isolated venv WITHOUT PyPI and has NO CLI helpers
        let py_chk = Command::new(&venv_py)
            .args([
                "-c",
                "import auto_house; from auto_house import ah; assert ah('offline_ok').summary == 'offline_ok'; assert not hasattr(auto_house, 'find_ah_binary'); assert not hasattr(auto_house, 'run_ah')",
            ])
            .output()
            .unwrap();
        assert!(
            py_chk.status.success(),
            "venv import failed: {}",
            String::from_utf8_lossy(&py_chk.stderr)
        );
    }

    // Already-installed Antigravity plugin MUST now automatically include `[py]` standards!
    let agents_after = fs::read_to_string(plugins_dir.join("auto-house/rules/AGENTS.md")).unwrap();
    assert!(agents_after.contains("### Language Pack `[py]`"));
    assert_eq!(run_pre_hook(home_tmp.path())["decision"], "deny");

    // Verify `ah -l` catalog compact formatting obeys editorial parenthesis rule
    let out_cat_txt = Command::new(ah_bin)
        .env("AH_HOME", home_tmp.path())
        .arg("-l")
        .arg("--plugin-dir")
        .arg(&plugins_dir)
        .output()
        .unwrap();
    assert!(out_cat_txt.status.success());
    assert_editorial_paren_spacing(
        "ah -l catalog",
        &String::from_utf8_lossy(&out_cat_txt.stdout),
        false,
    );

    // ── Phase 3: MCP `ah_app_poll` version + `ah_app_manage` + Console Secondary View ──
    // Also verify `AH_HOME` isolation never overwrites or deletes a real host `$HOME/.gemini/config/plugins/auto-house` or `$HOME/.zshrc`!
    let mock_host_home = TempDir::new().unwrap();
    let mock_host_plugin = mock_host_home
        .path()
        .join(".gemini/config/plugins/auto-house");
    fs::create_dir_all(&mock_host_plugin).unwrap();
    fs::write(mock_host_plugin.join("plugin.json"), r#"{"name":"auto-house"}"#).unwrap();
    let sentinel_mcp_cfg = r#"{"mcpServers":{"ah":{"command":"/opt/homebrew/bin/ah","args":["--mcp"]}}}"#;
    fs::write(mock_host_plugin.join("mcp_config.json"), sentinel_mcp_cfg).unwrap();
    let sentinel_zshrc = "export PATH=\"$HOME/.autohouse/bin:$PATH\" # auto-house\n";
    fs::write(mock_host_home.path().join(".zshrc"), sentinel_zshrc).unwrap();

    let mut mcp = Command::new(ah_bin)
        .arg("--mcp")
        .env("HOME", mock_host_home.path())
        .env("USERPROFILE", mock_host_home.path())
        .env("AH_HOME", home_tmp.path())
        .env("AH_OFFLINE", "1")
        .env("AH_SKIP_PYTHON_PIP", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut mcp_in = mcp.stdin.take().unwrap();
    let mut mcp_out = BufReader::new(mcp.stdout.take().unwrap());
    let mut rpc = |req: serde_json::Value| -> serde_json::Value {
        writeln!(mcp_in, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        mcp_in.flush().unwrap();
        let mut line = String::new();
        mcp_out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };

    let poll_resp = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": "ah_app_poll", "arguments": {} }
    }));
    assert_eq!(
        poll_resp["result"]["structuredContent"]["version"],
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(
        poll_resp["result"]["structuredContent"]["catalog"]["github_repo"],
        "eba-ai/auto-house"
    );
    assert_eq!(
        poll_resp["result"]["structuredContent"]["catalog"]["languages"][0]["installed"],
        true
    );

    let mon_res = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "resources/read",
        "params": { "uri": "ui://auto-house/monitor.html" }
    }));
    let mon_html = mon_res["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(mon_html.contains("ah-ver-badge"));
    assert!(mon_html.contains("extNavBtn: \"MANAGE →\""));
    assert!(mon_html.contains("min-height: calc(100vh + 1px)"));
    assert!(!mon_html.contains("manageBtn:"));
    assert!(mon_html.contains("← MONITOR"));
    assert!(mon_html.contains("ah_app_manage"));
    assert!(mon_html.contains("[1] AUTOHOUSE UPDATE ( ah --upgrade )"));
    assert!(!mon_html.contains("AutoHouse Core"));
    assert!(mon_html.contains("CHECK & UPGRADE"));
    assert!(mon_html.contains("btnReinstall: \"REINSTALL\""));
    assert!(!mon_html.contains("SYNC PLUGIN"));
    assert!(!mon_html.contains("SYNC PYTHON"));
    assert!(mon_html.contains("CONFIRM PURGE?"));

    let manage_upgrade = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 25,
        "method": "tools/call",
        "params": {
            "name": "ah_app_manage",
            "arguments": { "action": "upgrade_base", "target": "ah" }
        }
    }));
    assert_eq!(manage_upgrade["result"]["isError"], false);
    assert_eq!(
        manage_upgrade["result"]["structuredContent"]["upgrade_report"]["status"],
        "offline"
    );
    assert_eq!(
        manage_upgrade["result"]["structuredContent"]["catalog"]["install_channel"],
        "standalone"
    );

    let manage_purge = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "ah_app_manage",
            "arguments": { "action": "purge_language", "target": "py" }
        }
    }));
    assert_eq!(manage_purge["result"]["isError"], false);
    assert_eq!(
        manage_purge["result"]["structuredContent"]["installed"]["installed_codes"],
        serde_json::json!([])
    );

    let manage_reinstall = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": {
            "name": "ah_app_manage",
            "arguments": { "action": "install_language", "target": "py" }
        }
    }));
    assert_eq!(manage_reinstall["result"]["isError"], false);
    assert_eq!(
        manage_reinstall["result"]["structuredContent"]["installed"]["installed_codes"],
        serde_json::json!(["py"])
    );
    drop(mcp_in);
    let _ = mcp.wait();

    assert_eq!(
        fs::read_to_string(mock_host_plugin.join("mcp_config.json")).unwrap(),
        sentinel_mcp_cfg,
        "AH_HOME-isolated ah_app_manage must never overwrite host $HOME/.gemini/config/plugins/auto-house"
    );
    let iso_purge_home = TempDir::new().unwrap();
    let iso_bin_dir = iso_purge_home.path().join("bin");
    fs::create_dir_all(&iso_bin_dir).unwrap();
    let iso_copied_ah = iso_bin_dir.join(if cfg!(windows) { "ah.exe" } else { "ah" });
    fs::copy(ah_bin, &iso_copied_ah).unwrap();
    let iso_full_purge = Command::new(&iso_copied_ah)
        .env("HOME", mock_host_home.path())
        .env("USERPROFILE", mock_host_home.path())
        .env("AH_HOME", iso_purge_home.path())
        .env("AH_SKIP_PYTHON_PIP", "1")
        .args(["--purge", "-y"])
        .output()
        .unwrap();
    assert!(iso_full_purge.status.success());
    assert_eq!(
        fs::read_to_string(mock_host_plugin.join("mcp_config.json")).unwrap(),
        sentinel_mcp_cfg,
        "AH_HOME-isolated `ah --purge -y` must never delete host $HOME/.gemini/config/plugins/auto-house"
    );
    assert_eq!(
        fs::read_to_string(mock_host_home.path().join(".zshrc")).unwrap(),
        sentinel_zshrc,
        "AH_HOME-isolated `ah --purge -y` must never mutate host $HOME/.zshrc"
    );

    // ── Phase 4: Isolated `packs/py/tools` checker auto-provisioning + Targeted `ah --purge py` & `ah --purge antigravity` ──
    let mut l_chk_cmd = Command::new(ah_bin);
    l_chk_cmd
        .env("AH_HOME", home_tmp.path())
        .env("AH_OFFLINE", "1")
        .env("AH_IGNORE_SYSTEM_CHECKERS", "1")
        .env("AH_CHECKER_MOCK_INSTALL", "1")
        .args(["-l", "py", "--plugin-dir"])
        .arg(&plugins_dir)
        .arg("-j");
    if venv_created && venv_py.is_file() {
        l_chk_cmd.env("AH_PYTHON_BIN", &venv_py);
    } else {
        l_chk_cmd.env("AH_PYTHON_BIN", "skip");
    }
    let out_l_chk = l_chk_cmd.output().unwrap();
    assert!(out_l_chk.status.success());
    let j_l_chk: serde_json::Value = serde_json::from_slice(&out_l_chk.stdout).unwrap();
    assert_eq!(
        j_l_chk["provisioned_checkers"],
        serde_json::json!(["ruff", "basedpyright"])
    );
    assert!(
        j_l_chk["ruff_bin"]
            .as_str()
            .unwrap()
            .contains("packs/py/tools")
            || j_l_chk["ruff_bin"]
                .as_str()
                .unwrap()
                .contains("packs\\py\\tools")
    );
    assert!(
        j_l_chk["basedpyright_bin"]
            .as_str()
            .unwrap()
            .contains("packs/py/tools")
            || j_l_chk["basedpyright_bin"]
                .as_str()
                .unwrap()
                .contains("packs\\py\\tools")
    );

    // Verify `ah -b --check-only` picks up the provisioned checkers inside `packs/py/tools` (`ruff=passed | basedpyright=passed`)!
    let chk_build = Command::new(ah_bin)
        .env("AH_HOME", home_tmp.path())
        .env("AH_IGNORE_SYSTEM_CHECKERS", "1")
        .args(["--no-daemon", "-b", "--check-only"])
        .arg(&py_proj)
        .output()
        .unwrap();
    assert!(
        chk_build.status.success(),
        "check-only build failed: {}",
        String::from_utf8_lossy(&chk_build.stderr)
    );
    let chk_build_txt = String::from_utf8_lossy(&chk_build.stdout);
    assert!(
        chk_build_txt.contains("ruff=passed | basedpyright=passed"),
        "expected provisioned checkers to run, got:\n{chk_build_txt}"
    );

    let mut purge_py_cmd = Command::new(ah_bin);
    purge_py_cmd
        .env("AH_HOME", home_tmp.path())
        .args(["--purge", "py", "--plugin-dir"])
        .arg(&plugins_dir);
    if venv_created && venv_py.is_file() {
        purge_py_cmd.env("AH_PYTHON_BIN", &venv_py);
    } else {
        purge_py_cmd.env("AH_SKIP_PYTHON_PIP", "1");
    }
    let out_purge_py = purge_py_cmd.output().unwrap();
    assert!(out_purge_py.status.success());
    let purge_py_txt = String::from_utf8_lossy(&out_purge_py.stdout);
    assert!(purge_py_txt.contains("# [purge:language] target: py"));
    assert_editorial_paren_spacing("ah --purge py", &purge_py_txt, false);
    assert!(!home_tmp.path().join("packs/py").exists());

    if venv_created && venv_py.is_file() {
        let py_gone = Command::new(&venv_py)
            .args(["-c", "import auto_house"])
            .output()
            .unwrap();
        assert!(
            !py_gone.status.success(),
            "`auto_house` should have been uninstalled from venv by `ah --purge py`"
        );
    }

    let agents_stripped =
        fs::read_to_string(plugins_dir.join("auto-house/rules/AGENTS.md")).unwrap();
    assert!(!agents_stripped.contains("### Language Pack `[py]`"));

    // Targeted `ah --purge antigravity` removes plugin while preserving language packs
    let _ = Command::new(ah_bin)
        .env("AH_HOME", home_tmp.path())
        .env("AH_OFFLINE", "1")
        .env("AH_SKIP_PYTHON_PIP", "1")
        .args(["-l", "py", "--plugin-dir"])
        .arg(&plugins_dir)
        .output()
        .unwrap();
    let out_purge_plug = Command::new(ah_bin)
        .env("AH_HOME", home_tmp.path())
        .args(["--purge", "antigravity", "--plugin-dir"])
        .arg(&plugins_dir)
        .output()
        .unwrap();
    assert!(out_purge_plug.status.success());
    assert!(!plugins_dir.join("auto-house").exists());
    assert!(home_tmp.path().join("packs/py/pack.json").is_file());

    // Order B: `py` already installed -> `ah -p antigravity` installs plugin pre-loaded with `[py]`
    let out_p_after_l = Command::new(ah_bin)
        .env("AH_HOME", home_tmp.path())
        .args(["-p", "antigravity", "--plugin-dir"])
        .arg(&plugins_dir)
        .output()
        .unwrap();
    assert!(out_p_after_l.status.success());
    let agents_order_b =
        fs::read_to_string(plugins_dir.join("auto-house/rules/AGENTS.md")).unwrap();
    assert!(agents_order_b.contains("### Language Pack `[py]`"));

    // ── Phase 5: `ah --upgrade` & Full Self-Destruct `ah --purge -y` on a Sandboxed Binary Copy ──
    let sandbox_home = short_ipc_tempdir();
    let sb_autohouse = sandbox_home.path().join(".autohouse");
    let sb_bin_dir = sb_autohouse.join("bin");
    fs::create_dir_all(&sb_bin_dir).unwrap();
    let exe_name = if cfg!(windows) { "ah.exe" } else { "ah" };
    let copied_ah = sb_bin_dir.join(exe_name);
    fs::copy(ah_bin, &copied_ah).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&copied_ah).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&copied_ah, perms).unwrap();
    }

    let up_standalone = Command::new(&copied_ah)
        .env("HOME", sandbox_home.path())
        .env("AH_GITHUB_REPO", "")
        .env_remove("AH_HOME")
        .env_remove("AH_RUNTIME_DIR")
        .env_remove("AH_DATA_DIR")
        .arg("--upgrade")
        .output()
        .unwrap();
    assert!(up_standalone.status.success());
    let up_txt = String::from_utf8_lossy(&up_standalone.stdout);
    assert!(up_txt.contains("status: unconfigured"), "up_txt:\n{up_txt}");
    assert_editorial_paren_spacing("ah --upgrade", &up_txt, false);

    let up_brew = Command::new(&copied_ah)
        .env("HOME", sandbox_home.path())
        .env("AH_SIMULATE_HOMEBREW", "1")
        .env("AH_UPGRADE_DRY_RUN", "1")
        .args(["--upgrade", "-j"])
        .output()
        .unwrap();
    assert!(up_brew.status.success());
    let j_up_brew: serde_json::Value = serde_json::from_slice(&up_brew.stdout).unwrap();
    assert_eq!(j_up_brew["channel"], "homebrew");
    assert_eq!(j_up_brew["status"], "delegated_brew");
    assert!(
        j_up_brew["message"]
            .as_str()
            .unwrap_or("")
            .contains("brew upgrade eba-ai/tap/auto-house"),
        "expected tap-qualified brew upgrade fallback, got: {}",
        j_up_brew["message"]
    );

    // Verify `INSTALL_RECEIPT.json` (`source.tap`) inside a Homebrew Cellar keg takes precedence over repo-derived tap
    let fake_keg = sandbox_home.path().join("Cellar/auto-house/0.7.8");
    let fake_keg_bin = fake_keg.join("bin");
    fs::create_dir_all(&fake_keg_bin).unwrap();
    let fake_cellar_ah = fake_keg_bin.join(exe_name);
    fs::copy(&copied_ah, &fake_cellar_ah).unwrap();
    fs::write(
        fake_keg.join("INSTALL_RECEIPT.json"),
        r#"{"source":{"tap":"custom-org/custom-tap","spec":"stable"}}"#,
    )
    .unwrap();
    let up_receipt = Command::new(&fake_cellar_ah)
        .env("HOME", sandbox_home.path())
        .env("AH_UPGRADE_DRY_RUN", "1")
        .args(["--upgrade", "-j"])
        .output()
        .unwrap();
    assert!(up_receipt.status.success());
    let j_up_receipt: serde_json::Value = serde_json::from_slice(&up_receipt.stdout).unwrap();
    assert!(
        j_up_receipt["message"]
            .as_str()
            .unwrap_or("")
            .contains("brew upgrade custom-org/custom-tap/auto-house"),
        "expected INSTALL_RECEIPT.json tap resolution, got: {}",
        j_up_receipt["message"]
    );
    let _ = fs::remove_dir_all(sandbox_home.path().join("Cellar"));

    fs::write(
        sandbox_home.path().join(".zshrc"),
        "export KEEP_TOP=1\nexport PATH=\"$HOME/.autohouse/bin:$PATH\" # auto-house\nexport KEEP_BOT=2\n",
    )
    .unwrap();
    fs::create_dir_all(sandbox_home.path().join(".cache/auto-house")).unwrap();
    fs::write(
        sandbox_home.path().join(".cache/auto-house/legacy.txt"),
        "old",
    )
    .unwrap();
    let _ = Command::new(&copied_ah)
        .env("HOME", sandbox_home.path())
        .env("AH_OFFLINE", "1")
        .env_remove("AH_HOME")
        .env_remove("AH_RUNTIME_DIR")
        .env_remove("AH_DATA_DIR")
        .env("AH_SKIP_PYTHON_PIP", "1")
        .args(["-l", "py"])
        .output()
        .unwrap();
    let _ = Command::new(&copied_ah)
        .env("HOME", sandbox_home.path())
        .env_remove("AH_HOME")
        .env_remove("AH_RUNTIME_DIR")
        .env_remove("AH_DATA_DIR")
        .args(["-p", "antigravity"])
        .output()
        .unwrap();
    let _ = Command::new(&copied_ah)
        .env("HOME", sandbox_home.path())
        .env_remove("AH_HOME")
        .env_remove("AH_RUNTIME_DIR")
        .env_remove("AH_DATA_DIR")
        .arg("-e")
        .arg(&py_proj)
        .output()
        .unwrap();
    assert!(
        sandbox_home
            .path()
            .join(".gemini/config/plugins/auto-house/plugin.json")
            .is_file()
    );

    let unsafe_purge = Command::new(&copied_ah)
        .env("HOME", sandbox_home.path())
        .env_remove("AH_HOME")
        .env_remove("AH_RUNTIME_DIR")
        .env_remove("AH_DATA_DIR")
        .arg("--purge")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!unsafe_purge.status.success());
    assert!(copied_ah.is_file());

    let dash_p_list = Command::new(&copied_ah)
        .env("HOME", sandbox_home.path())
        .env_remove("AH_HOME")
        .env_remove("AH_RUNTIME_DIR")
        .env_remove("AH_DATA_DIR")
        .arg("-p")
        .output()
        .unwrap();
    assert!(dash_p_list.status.success());
    assert!(String::from_utf8_lossy(&dash_p_list.stdout).contains("# [extensions]"));

    let full_purge = Command::new(&copied_ah)
        .env("HOME", sandbox_home.path())
        .env_remove("AH_HOME")
        .env_remove("AH_RUNTIME_DIR")
        .env_remove("AH_DATA_DIR")
        .env("AH_SKIP_PYTHON_PIP", "1")
        .args(["--purge", "-y", "-j"])
        .output()
        .unwrap();
    assert!(
        full_purge.status.success(),
        "full purge failed: {}",
        String::from_utf8_lossy(&full_purge.stderr)
    );
    let j_purge: serde_json::Value = serde_json::from_slice(&full_purge.stdout).unwrap();
    assert_eq!(j_purge["scope"], "full");
    assert_eq!(j_purge["daemon_stopped"], true);

    let zshrc_after = fs::read_to_string(sandbox_home.path().join(".zshrc")).unwrap();
    assert_eq!(zshrc_after, "export KEEP_TOP=1\nexport KEEP_BOT=2\n");
    assert!(
        !sandbox_home
            .path()
            .join(".gemini/config/plugins/auto-house")
            .exists()
    );
    assert!(!sandbox_home.path().join(".cache/auto-house").exists());
    #[cfg(windows)]
    {
        let deadline = std::time::Instant::now() + Duration::from_secs(4);
        while (copied_ah.exists() || sb_autohouse.exists()) && std::time::Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(50));
        }
    }
    assert!(
        !copied_ah.exists(),
        "copied `ah` binary must have unlinked itself during full `--purge -y`"
    );
    assert!(
        !sb_autohouse.exists(),
        "`~/.autohouse` root must be completely deleted after full `--purge -y`"
    );
}

#[test]
fn test_v071_init_version_files_advisory_heuristics_version_prompt_delta_poll_and_cli_mcp_parity() {
    use std::io::{BufRead, BufReader, Write as _};
    use std::process::Stdio;

    let home_tmp = short_ipc_tempdir();
    seed_py_pack_dir(home_tmp.path());
    let work_tmp = TempDir::new().unwrap();
    let ah_bin = env!("CARGO_BIN_EXE_ah");

    let run_ah = |args: &[&str], stdin_body: Option<&str>| -> std::process::Output {
        let mut cmd = Command::new(ah_bin);
        cmd.env("AH_HOME", home_tmp.path())
            .env("AH_RUFF_BIN", "skip")
            .env("AH_BASEDPYRIGHT_BIN", "skip")
            .env("AH_SKIP_PYTHON_PIP", "1")
            .arg("--no-daemon")
            .args(args);
        if let Some(body) = stdin_body {
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = cmd.spawn().unwrap();
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(body.as_bytes())
                .unwrap();
            child.wait_with_output().unwrap()
        } else {
            cmd.stdin(Stdio::null()).output().unwrap()
        }
    };

    // 1. `ah -c init` writes `VERSION.md` ( `## 0.1.0` ) and `<pkg>/__init__.py` `__version__ = "0.1.0"`
    let proj = work_tmp.path().join("billing-core");
    let out_init = run_ah(
        &[
            "-c",
            "init",
            proj.to_str().unwrap(),
            "--author-name",
            "youba",
            "--author-email",
            "youba@ebaai.win",
            "--summary",
            "Core billing module",
        ],
        None,
    );
    assert!(
        out_init.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&out_init.stderr)
    );
    let version_md = fs::read_to_string(proj.join("VERSION.md")).unwrap();
    assert!(version_md.contains("## 0.1.0"));
    let init_py = fs::read_to_string(proj.join("billing_core/__init__.py")).unwrap();
    assert!(init_py.contains("__version__ = \"0.1.0\""));

    // 2. Seed scripts exercising all 4 non-mandatory advisory heuristics:
    //    - Intra-script non-adjacent overlap (`invoice_create`, `tax_rate_lookup`, `invoice_cancel`)
    //    - High-frequency token not front-loaded (`archive_invoice` where `invoice` appears 4x vs `archive` 1x)
    //    - Internal logic overlap (~85% identical body between `invoice_create` and `invoice_cancel`)
    //    - Cross-script overlap (`invoice_export` in `billing_core/export_ops.py`)
    let ledger_code = r#"def invoice_create(amount: int, fee: int) -> int:
    if amount <= 0:
        raise ValueError("invalid")
    subtotal = amount + fee
    discount = subtotal // 20
    net_value = subtotal - discount
    return net_value


def tax_rate_lookup(region: str) -> int:
    return len(region)


def invoice_cancel(amount: int, fee: int) -> int:
    if amount <= 0:
        raise ValueError("invalid")
    subtotal = amount + fee
    discount = subtotal // 20
    net_value = subtotal - discount
    return net_value


def archive_invoice(code: str) -> str:
    return code.strip()
"#;
    assert!(
        run_ah(
            &[
                "-c",
                "script",
                "billing_core/ledger_ops.py",
                proj.to_str().unwrap(),
            ],
            Some(ledger_code),
        )
        .status
        .success()
    );

    let export_code = r#"def invoice_export(tag: str) -> str:
    return tag.upper()
"#;
    assert!(
        run_ah(
            &[
                "-c",
                "script",
                "billing_core/export_ops.py",
                proj.to_str().unwrap(),
            ],
            Some(export_code),
        )
        .status
        .success()
    );

    // 3. Round End (`-n`) emits all 4 heuristic advisories + non-mandatory disclaimer + version reminder!
    let out_end = run_ah(&["-n", "Add invoice routines"], None);
    assert!(out_end.status.success());
    let end_txt = String::from_utf8_lossy(&out_end.stdout);
    assert!(
        end_txt.contains("non-mandatory heuristic"),
        "end_txt:\n{end_txt}"
    );
    assert!(
        end_txt.contains("split across non-adjacent")
            || end_txt.contains("share naming token `invoice`"),
        "expected adjacency advisory:\n{end_txt}"
    );
    assert!(
        end_txt.contains("places higher-frequency shared token `invoice`"),
        "expected prefix front-loading advisory:\n{end_txt}"
    );
    assert!(
        end_txt.contains("cross-script naming overlap on token `invoice`"),
        "expected cross-script overlap advisory:\n{end_txt}"
    );
    assert!(
        end_txt.contains("internal logic overlap"),
        "expected internal logic overlap advisory:\n{end_txt}"
    );
    assert!(
        end_txt.contains("[hint:version]") && end_txt.contains("`0.1.0`"),
        "expected version reminder when project has version info:\n{end_txt}"
    );

    // 4. Build (`-b --check-only`) also emits the non-mandatory structural advisories without blocking!
    let out_build = run_ah(&["-b", "--check-only", proj.to_str().unwrap()], None);
    assert!(out_build.status.success());
    let build_txt = String::from_utf8_lossy(&out_build.stdout);
    assert!(build_txt.contains("non-mandatory heuristic"));
    assert!(build_txt.contains("internal logic overlap"));

    // 5. Project WITHOUT version metadata (`requirements.txt`-only) omits `[hint:version]` on Round End!
    let unversioned_proj = work_tmp.path().join("no-ver-proj");
    fs::create_dir_all(&unversioned_proj).unwrap();
    fs::write(unversioned_proj.join("requirements.txt"), "\n").unwrap();
    assert!(
        run_ah(
            &[
                "-c",
                "script",
                "worker.py",
                unversioned_proj.to_str().unwrap(),
            ],
            Some("def task_run(v: int) -> int:\n    return v + 1\n"),
        )
        .status
        .success()
    );
    let out_end_nover = run_ah(&["-n", "Unversioned edit"], None);
    assert!(out_end_nover.status.success());
    let end_nover_txt = String::from_utf8_lossy(&out_end_nover.stdout);
    assert!(
        !end_nover_txt.contains("[hint:version]"),
        "unversioned project must NOT emit [hint:version]:\n{end_nover_txt}"
    );

    // 6. CLI `--monitor` & MCP parity tools (`ah_language`, `ah_plugin`, `ah_upgrade`, `ah_purge`, `ah_daemon`, delta `ah_app_poll`, `autoResize: dg !== "monitor"`)
    let mon_cli = Command::new(ah_bin)
        .env("AH_HOME", home_tmp.path())
        .args(["--monitor", "-j"])
        .output()
        .unwrap();
    assert!(mon_cli.status.success());
    let mon_cli_j: serde_json::Value = serde_json::from_slice(&mon_cli.stdout).unwrap();
    assert_eq!(mon_cli_j["ui_kind"], "monitor");
    assert!(mon_cli_j["poll_sig"].as_str().is_some());

    let mut mcp = Command::new(ah_bin)
        .arg("--mcp")
        .env("AH_HOME", home_tmp.path())
        .env("AH_OFFLINE", "1")
        .env("AH_SKIP_PYTHON_PIP", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut mcp_in = mcp.stdin.take().unwrap();
    let mut mcp_out = BufReader::new(mcp.stdout.take().unwrap());
    let mut rpc = |req: serde_json::Value| -> serde_json::Value {
        writeln!(mcp_in, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        mcp_in.flush().unwrap();
        let mut line = String::new();
        mcp_out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };

    let poll1 = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": "ah_app_poll", "arguments": {} }
    }));
    let sig1 = poll1["result"]["structuredContent"]["poll_sig"]
        .as_str()
        .unwrap()
        .to_string();

    // Delta poll with matching `known_sig` returns ultra-lightweight `unchanged: true`!
    let poll2 = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": { "name": "ah_app_poll", "arguments": { "known_sig": sig1 } }
    }));
    assert_eq!(poll2["result"]["structuredContent"]["unchanged"], true);

    let daemon_st = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": { "name": "ah_daemon", "arguments": { "action": "status" } }
    }));
    assert_eq!(daemon_st["result"]["isError"], false);

    let lang_cat = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": { "name": "ah_language", "arguments": {} }
    }));
    assert_eq!(lang_cat["result"]["isError"], false);

    let upg_mcp = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "tools/call",
        "params": { "name": "ah_upgrade", "arguments": {} }
    }));
    assert_eq!(upg_mcp["result"]["isError"], false);

    let mon_res = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 6,
        "method": "resources/read",
        "params": { "uri": "ui://auto-house/monitor.html" }
    }));
    let mon_html = mon_res["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(mon_html.contains("autoResize: dg !== \"monitor\""));

    drop(mcp_in);
    let _ = mcp.wait();
}

#[test]
fn test_final_audit_edge_cases_mcp_parse_recovery_script_without_ah_and_style_convergence() {
    use std::io::{BufRead, BufReader, Read as _, Write as _};
    use std::process::Stdio;

    let home_tmp = TempDir::new().unwrap();
    seed_py_pack_dir(home_tmp.path());
    let work_tmp = TempDir::new().unwrap();
    let ah_bin = env!("CARGO_BIN_EXE_ah");

    let run_ah = |args: &[&str], stdin_txt: Option<&str>| -> std::process::Output {
        let mut cmd = Command::new(ah_bin);
        cmd.env("AH_HOME", home_tmp.path())
            .env("AH_SKIP_PYTHON_PIP", "1")
            .env("AH_IGNORE_SYSTEM_CHECKERS", "1")
            .arg("--no-daemon")
            .args(args);
        if stdin_txt.is_some() {
            cmd.stdin(Stdio::piped());
        }
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        if let Some(txt) = stdin_txt {
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(txt.as_bytes())
                .unwrap();
        }
        child.wait_with_output().unwrap()
    };

    // 1. `ah -c script .` (directory without filename) must fail cleanly without panicking!
    let bad_script_dir = run_ah(&["-c", "script", "."], Some("x = 1\n"));
    assert!(!bad_script_dir.status.success());
    let bad_stderr = String::from_utf8_lossy(&bad_script_dir.stderr);
    assert!(
        bad_stderr.contains("requires a target `.py` file path"),
        "stderr: {bad_stderr}"
    );
    assert!(!bad_stderr.contains("panicked"));

    // 2. `ah -c script` without `--summary` and without `@ah(...)` must NOT inject unused `from auto_house import ah`,
    //    and subsequent `ah -c add` using `@ah(...)` MUST automatically inject `from auto_house import ah`!
    let proj = work_tmp.path().join("edge-proj");
    assert!(
        run_ah(
            &[
                "-c",
                "init",
                proj.to_str().unwrap(),
                "--author-name",
                "Audit User",
                "--author-email",
                "audit@example.com",
            ],
            None,
        )
        .status
        .success()
    );
    let init_py_txt = fs::read_to_string(proj.join("edge_proj/__init__.py")).unwrap();
    assert_eq!(init_py_txt, "__version__ = \"0.1.0\"\n");

    let init_pyproject = fs::read_to_string(proj.join("pyproject.toml")).unwrap();
    assert!(init_pyproject.contains("reportUnusedCallResult = false"));

    assert!(
        run_ah(
            &["-c", "script", "edge_proj/plain.py", proj.to_str().unwrap()],
            Some("def util_compute(v: int) -> int:\n    return v * 2\n"),
        )
        .status
        .success()
    );
    let plain_before = fs::read_to_string(proj.join("edge_proj/plain.py")).unwrap();
    assert!(
        !plain_before.contains("from auto_house import ah"),
        "must not inject unused import:\n{plain_before}"
    );

    assert!(
        run_ah(
            &["-c", "add", "util_compute", proj.to_str().unwrap()],
            Some("@ah(\"Compute tripled integer value\")\ndef util_triple(v: int) -> int:\n    return v * 3\n"),
        )
        .status
        .success()
    );
    let plain_after = fs::read_to_string(proj.join("edge_proj/plain.py")).unwrap();
    assert!(plain_after.contains("from auto_house import ah"));
    assert!(plain_after.contains("def util_triple"));

    // 2b. `.pyi` stub creation (`ah -c script`), symbol `add`, anchor `edit`, `-e`, `-s`, and `-b --check-only`
    assert!(
        run_ah(
            &[
                "-c",
                "script",
                "edge_proj/plain.pyi",
                proj.to_str().unwrap()
            ],
            Some("def util_compute(v: int) -> int: ...\n"),
        )
        .status
        .success()
    );
    assert!(
        proj.join("edge_proj/plain.pyi").is_file(),
        ".pyi stub must NOT be mangled to .pyi.py"
    );
    assert!(!proj.join("edge_proj/plain.pyi.py").exists());
    assert!(
        run_ah(
            &[
                "-c",
                "add",
                "edge_proj/plain.pyi:util_compute",
                proj.to_str().unwrap()
            ],
            Some("def util_triple(v: int) -> int: ...\n"),
        )
        .status
        .success()
    );
    let pyi_txt = fs::read_to_string(proj.join("edge_proj/plain.pyi")).unwrap();
    assert!(pyi_txt.contains("def util_triple(v: int) -> int: ..."));
    let see_pyi = run_ah(&["-s", "edge_proj/plain.pyi", proj.to_str().unwrap()], None);
    assert!(
        see_pyi.status.success(),
        "ah -s on .pyi failed: {}",
        String::from_utf8_lossy(&see_pyi.stderr)
    );
    assert!(String::from_utf8_lossy(&see_pyi.stdout).contains("util_triple"));

    // 3. Multiline triple-quoted string ending with `#` on line 1 + `#` inside URL literals in overlap detector
    let tricky_src = "\
def sync_alpha(endpoint: str, payload: dict[str, int]) -> str:
    \"\"\"Multiline docstring with 'single' and '''triple''' quotes ending in #
    second line of docstring.
    \"\"\"
    url = endpoint + \"/api/#v1\"
    total = sum(payload.values())
    tag = f\"{url}:{total}\"
    return tag.strip()


def sync_beta(endpoint: str, payload: dict[str, int]) -> str:
    \"\"\"Another docstring ending in ##\"\"\"
    url = endpoint + \"/api/#v2\"
    total = sum(payload.values())
    tag = f\"{url}:{total}\"
    return tag.strip()


def run_entry() -> str:
    banner = \"\"\"header line ending with #
    footer line\"\"\"
    return banner + sync_alpha(\"https://example.com\", {\"a\": 1})
";
    assert!(
        run_ah(
            &[
                "-c",
                "script",
                "edge_proj/tricky.py",
                proj.to_str().unwrap()
            ],
            Some(tricky_src),
        )
        .status
        .success()
    );

    let refs_out = run_ah(&["-r", "sync_alpha", proj.to_str().unwrap()], None);
    assert!(refs_out.status.success());
    let refs_txt = String::from_utf8_lossy(&refs_out.stdout);
    assert!(refs_txt.contains("sync_alpha"), "refs_txt:\n{refs_txt}");

    let check_out = run_ah(&["-b", "--check-only", proj.to_str().unwrap()], None);
    assert!(check_out.status.success());
    let check_txt = String::from_utf8_lossy(&check_out.stdout);
    assert!(
        check_txt.contains("internal logic overlap") && check_txt.contains("sync_alpha"),
        "expected logic overlap across URL-with-# statements:\n{check_txt}"
    );

    // 4. Symmetric CLI flag conflict rejection
    for bad_args in [
        &["--mcp", "-l", "py"][..],
        &["--stop", "--monitor"][..],
        &["-m", "256", "--upgrade"][..],
        &["-f", "-n"][..],
        &["-f", "-b"][..],
    ] {
        let out = Command::new(ah_bin).args(bad_args).output().unwrap();
        assert!(
            !out.status.success(),
            "expected CLI conflict rejection for {bad_args:?}"
        );
    }

    // 5. MCP `stdio` server resilience: survives malformed JSON (`-32700 Parse error`) and case-insensitive `CONTENT-LENGTH:`
    let mut mcp = Command::new(ah_bin)
        .arg("--mcp")
        .env("AH_HOME", home_tmp.path())
        .env("AH_OFFLINE", "1")
        .env("AH_SKIP_PYTHON_PIP", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut mcp_in = mcp.stdin.take().unwrap();
    let mut mcp_out = BufReader::new(mcp.stdout.take().unwrap());

    writeln!(mcp_in, "{{malformed_json_line").unwrap();
    mcp_in.flush().unwrap();
    let mut err_line = String::new();
    mcp_out.read_line(&mut err_line).unwrap();
    let err_j: serde_json::Value = serde_json::from_str(&err_line).unwrap();
    assert_eq!(err_j["error"]["code"], -32700);

    // Regression A1: newline-delimited JSON-RPC frame where byte index 15 sits mid-UTF-8 codepoint MUST NOT panic!
    writeln!(
        mcp_in,
        r#"{{"id":"中文测","jsonrpc":"2.0","method":"ping"}}"#
    )
    .unwrap();
    mcp_in.flush().unwrap();
    let mut utf8_resp_line = String::new();
    mcp_out.read_line(&mut utf8_resp_line).unwrap();
    let utf8_resp_j: serde_json::Value = serde_json::from_str(&utf8_resp_line).unwrap();
    assert_eq!(utf8_resp_j["id"], "中文测");
    assert_eq!(utf8_resp_j["result"], serde_json::json!({}));

    // Server must still be alive and handle uppercase `CONTENT-LENGTH:` framing right after!
    let ping_body = r#"{"jsonrpc":"2.0","id":42,"method":"ping"}"#;
    write!(
        mcp_in,
        "CONTENT-LENGTH: {}\r\n\r\n{}",
        ping_body.len(),
        ping_body
    )
    .unwrap();
    mcp_in.flush().unwrap();

    let mut hdr_line = String::new();
    mcp_out.read_line(&mut hdr_line).unwrap();
    let resp_len: usize = hdr_line
        .trim()
        .strip_prefix("Content-Length:")
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let mut blank_line = String::new();
    mcp_out.read_line(&mut blank_line).unwrap();
    let mut resp_buf = vec![0u8; resp_len];
    mcp_out.read_exact(&mut resp_buf).unwrap();
    let ping_j: serde_json::Value = serde_json::from_slice(&resp_buf).unwrap();
    assert_eq!(ping_j["id"], 42);
    assert_eq!(ping_j["result"], serde_json::json!({}));

    drop(mcp_in);
    let _ = mcp.wait();
}

#[test]
fn test_v072_final_sequential_audit_chunking_gate_lock_post_edit_invalidation_and_subagent_hooks() {
    use std::io::{BufRead, BufReader, Write as _};
    use std::process::Stdio;

    let home_tmp = TempDir::new().unwrap();
    seed_py_pack_dir(home_tmp.path());
    let work_tmp = TempDir::new().unwrap();
    let other_cwd = TempDir::new().unwrap();
    let ah_bin = env!("CARGO_BIN_EXE_ah");

    let run_ah_in =
        |cwd: &std::path::Path, args: &[&str], stdin_txt: Option<&str>| -> std::process::Output {
            let mut cmd = Command::new(ah_bin);
            cmd.current_dir(cwd)
                .env("AH_HOME", home_tmp.path())
                .env("AH_DATA_DIR", home_tmp.path())
                .env("AH_RUNTIME_DIR", home_tmp.path())
                .env("AH_SKIP_PYTHON_PIP", "1")
                .env("AH_RUFF_BIN", "skip")
                .env("AH_BASEDPYRIGHT_BIN", "skip")
                .arg("--no-daemon")
                .args(args);
            if stdin_txt.is_some() {
                cmd.stdin(Stdio::piped());
            } else {
                cmd.stdin(Stdio::null());
            }
            cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
            let mut child = cmd.spawn().unwrap();
            if let Some(txt) = stdin_txt {
                child
                    .stdin
                    .as_mut()
                    .unwrap()
                    .write_all(txt.as_bytes())
                    .unwrap();
            }
            child.wait_with_output().unwrap()
        };

    let proj = work_tmp.path().join("audit-demo");
    assert!(
        run_ah_in(
            work_tmp.path(),
            &[
                "-c",
                "init",
                proj.to_str().unwrap(),
                "--author-name",
                "Audit Bot",
                "--author-email",
                "audit@autohouse.dev",
                "--summary",
                "Sequential final audit project",
            ],
            None,
        )
        .status
        .success()
    );

    // Add a regular module `audit_demo/core.py` ( starting with docstring + `from __future__ import annotations`! )
    // and a `1,050`-line tail module `z_tail_large.py` ( alphabetical last file -> 2 slices: 780 + 270! )
    assert!(
        run_ah_in(
            &proj,
            &["-c", "script", "audit_demo/core.py", proj.to_str().unwrap()],
            Some("\"\"\"Core ledger module.\"\"\"\n\nfrom __future__ import annotations\n\n\ndef ledger_balance(v: int) -> int:\n    return v + 10\n"),
        )
        .status
        .success()
    );
    // Verify `ah -c add` with `@ah(...)` injects `from auto_house import ah` AFTER `from __future__ import annotations`!
    assert!(
        run_ah_in(
            &proj,
            &["-c", "add", "ledger_balance", proj.to_str().unwrap()],
            Some("@ah(\"Compute integer ledger bonus\")\ndef ledger_bonus(v: int) -> int:\n    return v + 5\n"),
        )
        .status
        .success()
    );
    let core_src_after_inject = fs::read_to_string(proj.join("audit_demo/core.py")).unwrap();
    let future_pos = core_src_after_inject
        .find("from __future__ import annotations")
        .unwrap();
    let ah_imp_pos = core_src_after_inject
        .find("from auto_house import ah")
        .unwrap();
    assert!(
        ah_imp_pos > future_pos,
        "`from auto_house import ah` must appear AFTER `from __future__ import annotations`:\n{core_src_after_inject}"
    );

    let mut large_lines = String::with_capacity(32_000);
    for idx in 1..=1050 {
        large_lines.push_str(&format!("ROW_{idx:04} = {idx}\n"));
    }
    fs::write(proj.join("z_tail_large.py"), &large_lines).unwrap();

    // Seed ignored / binary / lockfile noise that MUST NOT appear in `-f` traversal
    let mut gi = fs::read_to_string(proj.join(".gitignore")).unwrap();
    gi.push_str("\nsecret_local.txt\n");
    fs::write(proj.join(".gitignore"), gi).unwrap();
    fs::write(proj.join("secret_local.txt"), "SHOULD_BE_GITIGNORED\n").unwrap();
    fs::create_dir_all(proj.join(".venv")).unwrap();
    fs::write(proj.join(".venv/ignored.py"), "VENV_NOISE = 1\n").unwrap();
    fs::write(proj.join("Cargo.lock"), "# lockfile noise\n").unwrap();
    fs::write(proj.join("bundle.min.js"), "var minified=1;\n").unwrap();
    fs::write(proj.join("binary.bin"), b"\x00\x01\x02BINARY").unwrap();

    // Seal baseline round BEFORE calling `-f` ( proving `-n` works normally with zero friction when `-f` was not invoked! )
    let baseline_end = run_ah_in(&proj, &["-n", "baseline before -f"], None);
    assert!(
        baseline_end.status.success(),
        "baseline -n failed: {}",
        String::from_utf8_lossy(&baseline_end.stderr)
    );

    // ── 1. First `ah -f` call outputs File 1 (`is_last_file: false`) + high-token warning, and LOCKS `-n` and `-b`! ──
    let step1_txt_out = run_ah_in(&proj, &["-f", proj.to_str().unwrap()], None);
    assert!(
        step1_txt_out.status.success(),
        "step1 stderr: {}",
        String::from_utf8_lossy(&step1_txt_out.stderr)
    );
    let step1_txt = String::from_utf8_lossy(&step1_txt_out.stdout);
    assert!(step1_txt.contains("# [final] pass #1 | file 1/"));
    assert!(step1_txt.contains("is_last_file: false"));
    assert!(step1_txt.contains("# [warning:high-token]"));
    assert!(step1_txt.contains("# [gate:locked]"));
    assert_editorial_paren_spacing(
        "ah -f step1 header",
        step1_txt
            .lines()
            .take(4)
            .collect::<Vec<_>>()
            .join("\n")
            .as_str(),
        true,
    );

    // Both `ah -n` ( even from an unrelated CWD! ) and `ah -b --check-only` MUST be blocked while `-f` is InProgress!
    let blocked_end_mid = run_ah_in(other_cwd.path(), &["-n"], None);
    assert!(!blocked_end_mid.status.success());
    assert!(
        String::from_utf8_lossy(&blocked_end_mid.stderr).contains("sequential audit lock active"),
        "expected -f lock on -n, got: {}",
        String::from_utf8_lossy(&blocked_end_mid.stderr)
    );

    let blocked_build_mid = run_ah_in(&proj, &["-b", "--check-only", proj.to_str().unwrap()], None);
    assert!(!blocked_build_mid.status.success());
    assert!(
        String::from_utf8_lossy(&blocked_build_mid.stderr).contains("sequential audit lock active"),
        "expected -f lock on -b, got: {}",
        String::from_utf8_lossy(&blocked_build_mid.stderr)
    );

    // ── 2. Step sequentially through remaining files; verify `z_tail_large.py` splits into Part 1/2 ( L1-L800 ) and Part 2/2 ( L801-L1050 ) ──
    let mut visited_paths: Vec<(String, usize, usize, usize, usize, bool)> = Vec::new();
    loop {
        let out_j = run_ah_in(&proj, &["-f", proj.to_str().unwrap(), "-j"], None);
        assert!(
            out_j.status.success(),
            "step stderr: {}",
            String::from_utf8_lossy(&out_j.stderr)
        );
        let j: serde_json::Value = serde_json::from_slice(&out_j.stdout).unwrap();
        let fp = j["file_path"].as_str().unwrap().to_string();
        let p_idx = j["part_index"].as_u64().unwrap() as usize;
        let p_tot = j["total_parts"].as_u64().unwrap() as usize;
        let s_ln = j["start_line"].as_u64().unwrap() as usize;
        let e_ln = j["end_line"].as_u64().unwrap() as usize;
        let is_last = j["is_last_file"].as_bool().unwrap();
        visited_paths.push((fp.clone(), p_idx, p_tot, s_ln, e_ln, is_last));

        if fp == "z_tail_large.py" && p_idx == 1 {
            assert_eq!(p_tot, 2);
            assert_eq!((s_ln, e_ln), (1, 780));
            assert!(
                !is_last,
                "Part 1/2 of the final file must NOT mark is_last_file: true!"
            );
            // Gate MUST STILL BE LOCKED on Part 1/2 of the final file!
            assert!(
                !run_ah_in(&proj, &["-n"], None).status.success(),
                "-n must remain locked after Part 1/2 of final file"
            );
            assert!(
                !run_ah_in(&proj, &["-b", "--check-only", proj.to_str().unwrap()], None)
                    .status
                    .success(),
                "-b must remain locked after Part 1/2 of final file"
            );
        }

        if is_last {
            assert_eq!(fp, "z_tail_large.py");
            assert_eq!((p_idx, p_tot), (2, 2));
            assert_eq!((s_ln, e_ln), (781, 1050));
            assert!(j["content"].as_str().unwrap().contains("ROW_1050 = 1050"));
            break;
        }
        assert!(visited_paths.len() <= 20, "unexpected infinite loop in -f");
    }

    assert!(
        !visited_paths.iter().any(|(p, ..)| {
            p.contains("secret_local")
                || p.contains(".venv")
                || p == "Cargo.lock"
                || p == "bundle.min.js"
                || p == "binary.bin"
        }),
        "ignored/binary/minified/lockfile entries leaked into -f: {visited_paths:?}"
    );

    // Overshoot idempotency check: calling `ah -f` once more after `is_last_file: true` ( without `--final-reset` and with 0 edits )
    // MUST stay at `is_last_file: true` (`cycle_number == 1`) and MUST NOT re-lock `-b` or `-n`!
    let overshoot_out = run_ah_in(&proj, &["-f", proj.to_str().unwrap(), "-j"], None);
    assert!(overshoot_out.status.success());
    let overshoot_j: serde_json::Value = serde_json::from_slice(&overshoot_out.stdout).unwrap();
    assert_eq!(overshoot_j["is_last_file"], true);
    assert_eq!(overshoot_j["cycle_number"], 1);
    assert_eq!(overshoot_j["gate_status"], "unlocked_clean");

    // ── 3. Post-`-f` Non-Python Edit Invalidation: modify `README.md` directly on disk -> BOTH `-b` and `-n` REJECT & force Pass #2! ──
    fs::write(
        proj.join("README.md"),
        "# Audit Demo\nEdited after Pass #1!\n",
    )
    .unwrap();

    let inv_build = run_ah_in(&proj, &["-b", "--check-only", proj.to_str().unwrap()], None);
    assert!(!inv_build.status.success());
    let inv_build_err = String::from_utf8_lossy(&inv_build.stderr);
    assert!(
        inv_build_err.contains("invalidated") && inv_build_err.contains("README.md"),
        "expected README.md post-audit invalidation on -b, got:\n{inv_build_err}"
    );

    let inv_end = run_ah_in(&proj, &["-n"], None);
    assert!(!inv_end.status.success());
    let inv_end_err = String::from_utf8_lossy(&inv_end.stderr);
    assert!(
        inv_end_err.contains("invalidated") && inv_end_err.contains("README.md"),
        "expected README.md post-audit invalidation on -n, got:\n{inv_end_err}"
    );

    // Next `ah -f` automatically restarts at Pass #2 (`cycle_number: 2`, `file_index: 1`)!
    let mut pass2_steps = 0usize;
    loop {
        let out_j = run_ah_in(&proj, &["-f", proj.to_str().unwrap(), "-j"], None);
        assert!(out_j.status.success());
        let j: serde_json::Value = serde_json::from_slice(&out_j.stdout).unwrap();
        pass2_steps += 1;
        assert_eq!(j["cycle_number"], 2);
        if pass2_steps == 1 {
            assert_eq!(j["file_index"], 1);
            assert!(
                j["restarted_reason"]
                    .as_str()
                    .unwrap_or("")
                    .contains("README.md")
            );
        }
        if j["is_last_file"].as_bool().unwrap() {
            break;
        }
    }

    // ── 4. Post-`-f` Python `ah -c` Edit Invalidation: modify `audit_demo/core.py` via `ah -c add` -> invalidates Pass #2! ──
    assert!(
        run_ah_in(
            &proj,
            &["-c", "add", "ledger_balance", proj.to_str().unwrap()],
            Some("def ledger_fee(v: int) -> int:\n    return max(1, v // 100)\n"),
        )
        .status
        .success()
    );
    let inv_after_py = run_ah_in(&proj, &["-n"], None);
    assert!(!inv_after_py.status.success());
    assert!(
        String::from_utf8_lossy(&inv_after_py.stderr).contains("audit_demo/core.py"),
        "expected core.py invalidation, got: {}",
        String::from_utf8_lossy(&inv_after_py.stderr)
    );

    // Complete Pass #3 to `is_last_file: true` with ZERO subsequent edits -> `-b --check-only` AND `-n` BOTH SUCCEED!
    loop {
        let out_j = run_ah_in(&proj, &["-f", proj.to_str().unwrap(), "-j"], None);
        assert!(out_j.status.success());
        let j: serde_json::Value = serde_json::from_slice(&out_j.stdout).unwrap();
        assert_eq!(j["cycle_number"], 3);
        if j["is_last_file"].as_bool().unwrap() {
            break;
        }
    }

    let ok_build = run_ah_in(&proj, &["-b", "--check-only", proj.to_str().unwrap()], None);
    assert!(
        ok_build.status.success(),
        "expected -b --check-only to unlock after clean Pass #3: {}",
        String::from_utf8_lossy(&ok_build.stderr)
    );
    let ok_end = run_ah_in(&proj, &["-n", "sealed after clean Pass #3", "-j"], None);
    assert!(
        ok_end.status.success(),
        "expected -n to unlock after clean Pass #3: {}",
        String::from_utf8_lossy(&ok_end.stderr)
    );
    let ok_end_j: serde_json::Value = serde_json::from_slice(&ok_end.stdout).unwrap();
    assert_eq!(ok_end_j["sealed"], true);

    // Verify `-f` session cleared after `-n` sealed: normal subsequent edit + `-n` WITHOUT `-f` succeeds normally!
    assert!(
        run_ah_in(
            &proj,
            &["-c", "add", "ledger_fee", proj.to_str().unwrap()],
            Some("def ledger_reset() -> int:\n    return 0\n"),
        )
        .status
        .success()
    );
    assert!(
        run_ah_in(&proj, &["-n", "normal round without -f"], None)
            .status
            .success(),
        "subsequent normal round without -f must not be locked!"
    );

    // ── 5. MCP `ah_final` + `ui://auto-house/final.html` + Antigravity Main-vs-Subagent Hook Enforcement ──
    let mut mcp = Command::new(ah_bin)
        .arg("--mcp")
        .env("AH_HOME", home_tmp.path())
        .env("AH_DATA_DIR", home_tmp.path())
        .env("AH_RUNTIME_DIR", home_tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut mcp_in = mcp.stdin.take().unwrap();
    let mut mcp_out = BufReader::new(mcp.stdout.take().unwrap());
    let mut rpc = |req: serde_json::Value| -> serde_json::Value {
        writeln!(mcp_in, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        mcp_in.flush().unwrap();
        let mut line = String::new();
        mcp_out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };

    let final_ui_res = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "resources/read",
        "params": { "uri": "ui://auto-house/final.html" }
    }));
    let final_html = final_ui_res["result"]["contents"][0]["text"]
        .as_str()
        .unwrap();
    assert!(final_html.contains("data-view=\"final\""));
    assert!(final_html.contains("renderFinalView"));

    // Create realistic Main Conversation vs Subagent `transcript.jsonl` files
    let main_transcript = work_tmp.path().join("main_transcript.jsonl");
    fs::write(
        &main_transcript,
        concat!(
            "{\"step_index\":0,\"source\":\"USER\",\"type\":\"USER_INPUT\",\"created_at\":\"2026-12-28T06:30:00Z\",\"content\":\"Run full -f audit\"}\n",
            "{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"content\":\"spawning subagent\"}\n"
        ),
    )
    .unwrap();

    let sub_transcript = work_tmp.path().join("sub_transcript.jsonl");
    fs::write(
        &sub_transcript,
        concat!(
            "{\"step_index\":0,\"source\":\"SYSTEM\",\"type\":\"SYSTEM_MESSAGE\",\"content\":\"[Message] sender=conv-main Audit project with ah_final\"}\n",
            "{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"content\":\"calling ah_final\"}\n"
        ),
    )
    .unwrap();

    let call_hook = |event: &str, payload: serde_json::Value| -> serde_json::Value {
        let mut child = Command::new(ah_bin)
            .args(["--hook", event])
            .env("AH_HOME", home_tmp.path())
            .env("AH_DATA_DIR", home_tmp.path())
            .env("AH_RUNTIME_DIR", home_tmp.path())
            .env("PLUGIN_DATA", home_tmp.path())
            .env("AH_RUFF_BIN", "skip")
            .env("AH_BASEDPYRIGHT_BIN", "skip")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(serde_json::to_string(&payload).unwrap().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        serde_json::from_slice(&out.stdout).unwrap()
    };

    // (A) Main Conversation calling `ah_final` directly ( or via `call_mcp_tool` ) -> DENIED!
    let main_deny_final = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-main-f",
            "transcriptPath": main_transcript.to_str().unwrap(),
            "toolCall": {
                "name": "call_mcp_tool",
                "args": {
                    "ServerName": "auto-house_ah",
                    "ToolName": "ah_final",
                    "Arguments": { "project_path": proj.to_str().unwrap() }
                }
            }
        }),
    );
    assert_eq!(main_deny_final["decision"], "deny");
    assert!(
        main_deny_final["reason"]
            .as_str()
            .unwrap()
            .contains("invoke_subagent"),
        "expected invoke_subagent instruction: {main_deny_final}"
    );

    // (B) Subagent calling `ah_final` -> ALLOWED!
    let sub_allow_final = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-sub-1",
            "transcriptPath": sub_transcript.to_str().unwrap(),
            "toolCall": {
                "name": "auto-house_ah_ah_final",
                "args": { "project_path": proj.to_str().unwrap() }
            }
        }),
    );
    assert_eq!(sub_allow_final["decision"], "allow");

    // Execute 1 real `ah_final` MCP call ( leaving session InProgress at File 1 ) + fire `post-tool-use` on `conv-sub-1`
    let mcp_f1 = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "ah_final",
            "arguments": { "project_path": proj.to_str().unwrap() }
        }
    }));
    assert_eq!(mcp_f1["result"]["isError"], false);
    assert_eq!(mcp_f1["result"]["structuredContent"]["ui_kind"], "final");
    assert_eq!(mcp_f1["result"]["structuredContent"]["is_last_file"], false);

    let _ = call_hook(
        "post-tool-use",
        serde_json::json!({
            "conversationId": "conv-sub-1",
            "transcriptPath": sub_transcript.to_str().unwrap(),
            "toolCall": {
                "name": "auto-house_ah_ah_final",
                "args": { "project_path": proj.to_str().unwrap() }
            }
        }),
    );

    // (C) Audit Subagent attempting to modify workspace files (`ah_change` or `edit_file`) during `-f` -> DENIED,
    //     while writing temporary audit notes inside own `<brain>/conv-sub-1/scratch/` OR parent `<brain>/conv-main-f/scratch/` -> ALLOWED!
    let brain_root = work_tmp.path().join("brain");
    let sub_art_dir = brain_root.join("conv-sub-1");
    let parent_art_dir = brain_root.join("conv-main-f");
    fs::create_dir_all(sub_art_dir.join("scratch")).unwrap();
    fs::create_dir_all(parent_art_dir.join("scratch")).unwrap();
    let sub_allow_scratch = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-sub-1",
            "artifactDirectoryPath": sub_art_dir.to_str().unwrap(),
            "transcriptPath": sub_transcript.to_str().unwrap(),
            "toolCall": {
                "name": "write_file",
                "args": {
                    "Path": sub_art_dir.join("scratch/audit_notes.md").to_str().unwrap(),
                    "Content": "# Audit Scratch Notes\n"
                }
            }
        }),
    );
    assert_eq!(sub_allow_scratch["decision"], "allow");

    let sub_allow_parent_scratch = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-sub-1",
            "artifactDirectoryPath": sub_art_dir.to_str().unwrap(),
            "transcriptPath": sub_transcript.to_str().unwrap(),
            "toolCall": {
                "name": "write_file",
                "args": {
                    "Path": parent_art_dir.join("scratch/parent_ledger.md").to_str().unwrap(),
                    "Content": "# Parent Compaction-Proof Audit Ledger\n"
                }
            }
        }),
    );
    assert_eq!(
        sub_allow_parent_scratch["decision"], "allow",
        "parent conversation scratch/ write should be allowed: {sub_allow_parent_scratch}"
    );

    let sub_deny_non_scratch_artifact = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-sub-1",
            "artifactDirectoryPath": sub_art_dir.to_str().unwrap(),
            "transcriptPath": sub_transcript.to_str().unwrap(),
            "toolCall": {
                "name": "write_file",
                "args": {
                    "Path": parent_art_dir.join("report.md").to_str().unwrap(),
                    "Content": "# Non-scratch write\n"
                }
            }
        }),
    );
    assert_eq!(sub_deny_non_scratch_artifact["decision"], "deny");

    let sub_deny_edit = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-sub-1",
            "artifactDirectoryPath": sub_art_dir.to_str().unwrap(),
            "transcriptPath": sub_transcript.to_str().unwrap(),
            "toolCall": {
                "name": "edit_file",
                "args": { "Path": proj.join("README.md").to_str().unwrap() }
            }
        }),
    );
    assert_eq!(sub_deny_edit["decision"], "deny");
    assert!(
        sub_deny_edit["reason"]
            .as_str()
            .unwrap()
            .contains("read-only audit subagent")
    );

    // (D) Audit Subagent attempting to Stop early before `is_last_file: true` -> `"continue"`!
    let sub_early_stop = call_hook(
        "stop",
        serde_json::json!({
            "conversationId": "conv-sub-1",
            "hookEventName": "Stop",
            "fullyIdle": true,
            "terminationReason": "NO_TOOL_CALL",
            "continuationActive": false,
            "transcriptPath": sub_transcript.to_str().unwrap()
        }),
    );
    assert_eq!(sub_early_stop["decision"], "continue");
    assert!(
        sub_early_stop["reason"]
            .as_str()
            .unwrap()
            .contains("is_last_file: true")
    );

    // Finish reading remaining steps via MCP `ah_final` until `is_last_file: true`
    loop {
        let resp = rpc(serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "ah_final",
                "arguments": { "project_path": proj.to_str().unwrap() }
            }
        }));
        assert_eq!(resp["result"]["isError"], false);
        if resp["result"]["structuredContent"]["is_last_file"]
            .as_bool()
            .unwrap()
        {
            break;
        }
    }

    // Subagent `Stop` hook now returns `"allow"` ( never asks subagent for `@ah_round` )!
    let sub_done_stop = call_hook(
        "stop",
        serde_json::json!({
            "conversationId": "conv-sub-1",
            "hookEventName": "Stop",
            "fullyIdle": true,
            "terminationReason": "NO_TOOL_CALL",
            "continuationActive": false,
            "transcriptPath": sub_transcript.to_str().unwrap()
        }),
    );
    assert_eq!(sub_done_stop["decision"], "allow");

    // (E) Main Conversation scans `-e` + `-t`, then modifies `README.md` via `edit_file` AFTER Subagent 1 finished!
    let _ = call_hook(
        "pre-invocation",
        serde_json::json!({
            "conversationId": "conv-main-f",
            "invocationNum": 0,
            "transcriptPath": main_transcript.to_str().unwrap()
        }),
    );
    for scan_tool in ["auto-house_ah_ah_elements", "auto-house_ah_ah_tree"] {
        let _ = call_hook(
            "post-tool-use",
            serde_json::json!({
                "conversationId": "conv-main-f",
                "transcriptPath": main_transcript.to_str().unwrap(),
                "toolCall": {
                    "name": scan_tool,
                    "args": { "project_path": proj.to_str().unwrap() }
                }
            }),
        );
    }
    let readme_p = proj.join("README.md");
    assert_eq!(
        call_hook(
            "pre-tool-use",
            serde_json::json!({
                "conversationId": "conv-main-f",
                "transcriptPath": main_transcript.to_str().unwrap(),
                "toolCall": { "name": "edit_file", "args": { "Path": readme_p.to_str().unwrap() } }
            }),
        )["decision"],
        "allow"
    );
    fs::write(
        &readme_p,
        "# Audit Demo\nMain Agent fixed finding from Subagent 1!\n",
    )
    .unwrap();
    let _ = call_hook(
        "post-tool-use",
        serde_json::json!({
            "conversationId": "conv-main-f",
            "transcriptPath": main_transcript.to_str().unwrap(),
            "toolCall": { "name": "edit_file", "args": { "Path": readme_p.to_str().unwrap() } }
        }),
    );

    // Main Conversation trying `@ah_round` (`write_file`) OR `ah_build` BEFORE spawning Subagent 2 -> DENIED!
    let widget_path = work_tmp.path().join("ah_round_main.html");
    let deny_round_after_edit = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-main-f",
            "transcriptPath": main_transcript.to_str().unwrap(),
            "toolCall": {
                "name": "write_file",
                "args": {
                    "Path": widget_path.to_str().unwrap(),
                    "Content": "@ah_round",
                    "Overwrite": true
                }
            }
        }),
    );
    assert_eq!(deny_round_after_edit["decision"], "deny");
    assert!(
        deny_round_after_edit["reason"]
            .as_str()
            .unwrap()
            .contains("invalidated"),
        "expected post-audit edit invalidation on @ah_round: {deny_round_after_edit}"
    );

    let deny_build_after_edit = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-main-f",
            "transcriptPath": main_transcript.to_str().unwrap(),
            "toolCall": {
                "name": "auto-house_ah_ah_build",
                "args": { "project_path": proj.to_str().unwrap(), "check_only": true }
            }
        }),
    );
    assert_eq!(deny_build_after_edit["decision"], "deny");

    // (F) Subagent 2 runs a fresh full `ah_final` pass (`cycle_number == 2`) through `is_last_file: true` -> Main Conversation `@ah_round` SUCCEEDS!
    loop {
        let resp = rpc(serde_json::json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "ah_final",
                "arguments": { "project_path": proj.to_str().unwrap() }
            }
        }));
        assert_eq!(resp["result"]["isError"], false);
        assert_eq!(resp["result"]["structuredContent"]["cycle_number"], 2);
        if resp["result"]["structuredContent"]["is_last_file"]
            .as_bool()
            .unwrap()
        {
            break;
        }
    }

    let allow_round_after_pass2 = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-main-f",
            "transcriptPath": main_transcript.to_str().unwrap(),
            "toolCall": {
                "name": "write_file",
                "args": {
                    "Path": widget_path.to_str().unwrap(),
                    "Content": "@ah_round",
                    "Overwrite": true
                }
            }
        }),
    );
    assert_eq!(
        allow_round_after_pass2["decision"], "allow",
        "expected @ah_round to unlock after Subagent 2 clean pass: {allow_round_after_pass2}"
    );
    assert!(
        allow_round_after_pass2["overwrite"]["Content"]
            .as_str()
            .unwrap()
            .contains("AutoHouse End")
    );

    drop(mcp_in);
    let _ = mcp.wait();

    // ── 6. Resident Daemon SHA-256 Cache Hit Verification on `-f`, Embedded Single-Line Minified Vendor Elision,
    //       and `ah_change` Path Traversal / Dotted-Directory / `PreToolUse` Probe Protections ──
    let daemon_proj = work_tmp.path().join("j.doe").join("cached-audit-proj");
    assert!(
        run_ah_in(
            work_tmp.path(),
            &[
                "-c",
                "init",
                daemon_proj.to_str().unwrap(),
                "--author-name",
                "Cache Bot",
                "--author-email",
                "cache@autohouse.dev",
            ],
            None,
        )
        .status
        .success()
    );

    // Regression A3a: absolute target inside a parent path containing `.` (`j.doe`) must NOT mangle `.` -> `/`!
    let abs_sub_pkg = daemon_proj.join("cached_audit_proj").join("sub_mod");
    let pkg_abs_out = run_ah_in(
        &daemon_proj,
        &[
            "-c",
            "pkg",
            abs_sub_pkg.to_str().unwrap(),
            daemon_proj.to_str().unwrap(),
            "-j",
        ],
        None,
    );
    assert!(
        pkg_abs_out.status.success(),
        "abs pkg in dotted parent failed: {}",
        String::from_utf8_lossy(&pkg_abs_out.stderr)
    );
    let pkg_abs_j: serde_json::Value = serde_json::from_slice(&pkg_abs_out.stdout).unwrap();
    assert_eq!(
        pkg_abs_j["file_path"],
        "cached_audit_proj/sub_mod/__init__.py"
    );
    assert!(abs_sub_pkg.join("__init__.py").is_file());

    // Regression A3b: out-of-root `../escape` in `pkg` and `script` MUST be rejected!
    assert!(
        !run_ah_in(
            &daemon_proj,
            &["-c", "pkg", "../escaped_pkg", daemon_proj.to_str().unwrap()],
            None,
        )
        .status
        .success(),
        "`-c pkg ../escaped_pkg` must be blocked"
    );
    assert!(
        !run_ah_in(
            &daemon_proj,
            &[
                "-c",
                "script",
                "../escaped_script.py",
                daemon_proj.to_str().unwrap()
            ],
            Some("X = 1\n"),
        )
        .status
        .success(),
        "`-c script ../escaped_script.py` must be blocked"
    );

    // Regression A3c: `PreToolUse` must block `ah_change` targeting a managed project via extensionless `script`, `.pyi`, or `pkg`
    // even when `project_path` points to an unmanaged directory!
    for bypass_args in [
        serde_json::json!({
            "action": "script",
            "project_path": other_cwd.path().to_str().unwrap(),
            "target": daemon_proj.join("sneaky_mod").to_str().unwrap()
        }),
        serde_json::json!({
            "action": "add",
            "project_path": other_cwd.path().to_str().unwrap(),
            "target": daemon_proj.join("cached_audit_proj/__init__.pyi").to_str().unwrap()
        }),
        serde_json::json!({
            "action": "pkg",
            "project_path": other_cwd.path().to_str().unwrap(),
            "target": daemon_proj.join("sneaky_pkg").to_str().unwrap()
        }),
    ] {
        let bypass_res = call_hook(
            "pre-tool-use",
            serde_json::json!({
                "conversationId": "conv-fresh-unscanned",
                "transcriptPath": main_transcript.to_str().unwrap(),
                "toolCall": {
                    "name": "auto-house_ah_ah_change",
                    "args": bypass_args
                }
            }),
        );
        assert_eq!(
            bypass_res["decision"], "deny",
            "expected PreToolUse scan gate to catch managed target in {bypass_args}: {bypass_res}"
        );
    }

    // Seed an HTML file with a 25 KB single-line embedded minified vendor JS payload
    let vendor_middle_a = "a".repeat(24_500);
    let html_with_vendor = format!(
        "<!doctype html>\n<html>\n<script>window.__VENDOR__=\"{vendor_middle_a}\";</script>\n</html>\n"
    );
    fs::write(daemon_proj.join("z_widget.html"), &html_with_vendor).unwrap();
    assert!(
        run_ah_in(&daemon_proj, &["-n", "seed cached-audit-proj"], None)
            .status
            .success()
    );

    // Run `ah -f` WITHOUT `--no-daemon` so it exercises the resident SHA-256 memory cache daemon!
    let run_ah_daemon = |args: &[&str]| -> std::process::Output {
        Command::new(ah_bin)
            .current_dir(&daemon_proj)
            .env("AH_HOME", home_tmp.path())
            .env("AH_DATA_DIR", home_tmp.path())
            .env("AH_RUNTIME_DIR", home_tmp.path())
            .env("AH_IDLE_TIMEOUT_SECS", "15")
            .args(args)
            .output()
            .unwrap()
    };

    let d_step1_out = run_ah_daemon(&["-f", daemon_proj.to_str().unwrap(), "--final-reset", "-j"]);
    assert!(
        d_step1_out.status.success(),
        "daemon -f step1 failed: {}",
        String::from_utf8_lossy(&d_step1_out.stderr)
    );
    let d_step1_j: serde_json::Value = serde_json::from_slice(&d_step1_out.stdout).unwrap();
    let total_daemon_files = d_step1_j["total_files"].as_u64().unwrap() as usize;
    assert!(total_daemon_files >= 5);

    // Query daemon `--status -j`: daemon MUST be running with `cached_files >= total_daemon_files`!
    let st_out = run_ah_daemon(&["--status", "-j"]);
    assert!(st_out.status.success());
    let st_j: serde_json::Value = serde_json::from_slice(&st_out.stdout).unwrap();
    assert_eq!(st_j["running"], true);
    assert!(
        st_j["cached_files"].as_u64().unwrap() as usize >= total_daemon_files,
        "expected daemon cached_files >= {total_daemon_files}, got: {st_j}"
    );

    // Advance remaining `-f` steps via daemon: every subsequent step MUST achieve 100% SHA-256 memory cache hits (`cache_misses == 0`)!
    let mut saw_elided_vendor = false;
    loop {
        let step_out = run_ah_daemon(&["-f", daemon_proj.to_str().unwrap(), "-j"]);
        assert!(step_out.status.success());
        let sj: serde_json::Value = serde_json::from_slice(&step_out.stdout).unwrap();
        assert_eq!(
            sj["cache_hits"].as_u64().unwrap() as usize,
            total_daemon_files,
            "expected 100% SHA-256 cache hits on daemon -f step: {sj}"
        );
        assert_eq!(sj["cache_misses"], 0);
        if sj["file_path"] == "z_widget.html" {
            let body = sj["content"].as_str().unwrap();
            assert!(
                body.contains("ah -f: elided") && body.len() < 2_000,
                "expected 25 KB single-line vendor script to be elided: len={}",
                body.len()
            );
            saw_elided_vendor = true;
        }
        if sj["is_last_file"].as_bool().unwrap() {
            break;
        }
    }
    assert!(saw_elided_vendor, "expected to visit z_widget.html");

    // Mutate 1 single character INSIDE the elided middle of `z_widget.html` -> raw file SHA-256 gate MUST still invalidate `-f`!
    let mut vendor_middle_b = vendor_middle_a;
    vendor_middle_b.replace_range(12_000..12_001, "b");
    fs::write(
        daemon_proj.join("z_widget.html"),
        format!(
            "<!doctype html>\n<html>\n<script>window.__VENDOR__=\"{vendor_middle_b}\";</script>\n</html>\n"
        ),
    )
    .unwrap();
    let inv_elided = run_ah_in(&daemon_proj, &["-n"], None);
    assert!(
        !inv_elided.status.success()
            && String::from_utf8_lossy(&inv_elided.stderr).contains("z_widget.html"),
        "modifying 1 byte inside an elided vendor line must still invalidate -f!"
    );

    // Regression Pass-4 (`normalize_path_preserving_tail` `missing_dir/..` traversal & gate-bypass protection):
    // (1) `ah -c script missing_dir/../../outside.py` and `ah -c pkg missing_dir/../../outside_pkg` MUST be rejected!
    let esc_script = run_ah_in(
        &daemon_proj,
        &[
            "-c",
            "script",
            "missing_dir/../../outside_escape.py",
            daemon_proj.to_str().unwrap(),
        ],
        Some("X = 1\n"),
    );
    assert!(
        !esc_script.status.success()
            && String::from_utf8_lossy(&esc_script.stderr).contains("escapes outside project root"),
        "expected missing_dir/../../outside_escape.py to be rejected: {}",
        String::from_utf8_lossy(&esc_script.stderr)
    );
    let esc_pkg = run_ah_in(
        &daemon_proj,
        &[
            "-c",
            "pkg",
            "missing_dir/../../outside_pkg",
            daemon_proj.to_str().unwrap(),
        ],
        None,
    );
    assert!(
        !esc_pkg.status.success()
            && String::from_utf8_lossy(&esc_pkg.stderr).contains("escapes outside project root"),
        "expected missing_dir/../../outside_pkg to be rejected: {}",
        String::from_utf8_lossy(&esc_pkg.stderr)
    );

    // (2) Native `write_file` targeting `<unmanaged_parent>/missing_dir/../cached-audit-proj/app.py` MUST be denied by `PreToolUse`!
    let sneaky_native_py = daemon_proj
        .parent()
        .unwrap()
        .join("missing_dir/../cached-audit-proj/app.py");
    let sneaky_native_res = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-fresh-unscanned",
            "transcriptPath": main_transcript.to_str().unwrap(),
            "toolCall": {
                "name": "write_file",
                "args": {
                    "Path": sneaky_native_py.to_str().unwrap(),
                    "Content": "BYPASS = 1\n"
                }
            }
        }),
    );
    assert_eq!(
        sneaky_native_res["decision"], "deny",
        "expected PreToolUse to block missing_dir/.. native .py write: {sneaky_native_res}"
    );

    // (3) Active `-f` audit Subagent calling `write_file` via `<scratch>/missing_dir/../../../../.../<audited_proj>/README.md` MUST be denied!
    let sneaky_scratch_escape = format!(
        "{}/missing_dir/../../../../../../../../../../../../{}",
        sub_art_dir.join("scratch").display(),
        daemon_proj
            .join("README.md")
            .to_string_lossy()
            .trim_start_matches('/')
    );
    let sneaky_scratch_res = call_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-sub-1",
            "artifactDirectoryPath": sub_art_dir.to_str().unwrap(),
            "transcriptPath": sub_transcript.to_str().unwrap(),
            "toolCall": {
                "name": "write_file",
                "args": {
                    "Path": sneaky_scratch_escape,
                    "Content": "# Escaped scratch\n"
                }
            }
        }),
    );
    assert_eq!(
        sneaky_scratch_res["decision"], "deny",
        "expected PreToolUse to block audit subagent scratch missing_dir/.. escape: {sneaky_scratch_res}"
    );

    // Regression Pass-5a: passive daemon status polls (`ah --status -j`) MUST NOT reset `idle_seconds` to 0!
    std::thread::sleep(std::time::Duration::from_millis(1150));
    let idle_st1 = run_ah_daemon(&["--status", "-j"]);
    assert!(idle_st1.status.success());
    let idle_j1: serde_json::Value = serde_json::from_slice(&idle_st1.stdout).unwrap();
    assert!(
        idle_j1["idle_seconds"].as_u64().unwrap_or(0) >= 1,
        "expected passive --status poll not to reset idle_seconds to 0: {idle_j1}"
    );
    let idle_st2 = run_ah_daemon(&["--status", "-j"]);
    let idle_j2: serde_json::Value = serde_json::from_slice(&idle_st2.stdout).unwrap();
    assert!(
        idle_j2["idle_seconds"].as_u64().unwrap_or(0) >= 1,
        "expected repeated passive --status poll to preserve idle_seconds >= 1: {idle_j2}"
    );

    // Regression Pass-5b (Unix symlink security): dangling out-of-root symlinks & symlink cycles MUST NOT escape containment!
    #[cfg(unix)]
    {
        let outside_victim = work_tmp.path().join("dangling_outside_victim.py");
        let dangling_in_proj = daemon_proj.join("dangling_escape.py");
        std::os::unix::fs::symlink(&outside_victim, &dangling_in_proj).unwrap();

        let esc_dangling = run_ah_in(
            &daemon_proj,
            &[
                "-c",
                "script",
                "dangling_escape.py",
                daemon_proj.to_str().unwrap(),
            ],
            Some("ESCAPED = 1\n"),
        );
        assert!(
            !esc_dangling.status.success()
                && String::from_utf8_lossy(&esc_dangling.stderr)
                    .contains("escapes outside project root"),
            "expected dangling symlink outside root to be rejected: {}",
            String::from_utf8_lossy(&esc_dangling.stderr)
        );
        assert!(
            !outside_victim.exists(),
            "outside_victim.py must NOT be created through dangling symlink!"
        );
        let _ = fs::remove_file(&dangling_in_proj);

        // Audit subagent scratch dangling symlink pointing into audited project MUST be denied!
        let scratch_dangling = sub_art_dir.join("scratch/dangling_note.md");
        std::os::unix::fs::symlink(daemon_proj.join("NEW_FROM_SCRATCH.md"), &scratch_dangling)
            .unwrap();
        let scratch_dangling_res = call_hook(
            "pre-tool-use",
            serde_json::json!({
                "conversationId": "conv-sub-1",
                "artifactDirectoryPath": sub_art_dir.to_str().unwrap(),
                "transcriptPath": sub_transcript.to_str().unwrap(),
                "toolCall": {
                    "name": "write_file",
                    "args": {
                        "Path": scratch_dangling.to_str().unwrap(),
                        "Content": "# Dangling scratch escape\n"
                    }
                }
            }),
        );
        assert_eq!(
            scratch_dangling_res["decision"], "deny",
            "expected dangling scratch symlink into audited project to be denied: {scratch_dangling_res}"
        );
        let _ = fs::remove_file(&scratch_dangling);

        // Cyclic symlinks (`cycle_a -> cycle_b -> cycle_a`) must terminate cleanly in bounded hops!
        let cyc_a = work_tmp.path().join("cycle_a.py");
        let cyc_b = work_tmp.path().join("cycle_b.py");
        std::os::unix::fs::symlink(&cyc_b, &cyc_a).unwrap();
        std::os::unix::fs::symlink(&cyc_a, &cyc_b).unwrap();
        let norm_cyc = auto_house::lang::normalize_path_preserving_tail(&cyc_a);
        assert!(!norm_cyc.is_empty());
        let _ = fs::remove_file(&cyc_a);
        let _ = fs::remove_file(&cyc_b);
    }

    let _ = run_ah_daemon(&["--stop"]);

    // ── 7. Language-Agnostic ( Pure Non-Python ) `-f` Closed-Loop Enforcement Across Native `edit_file` AND Unrecorded Bash `run_command` ──
    let rust_proj = work_tmp.path().join("pure-rust-demo");
    fs::create_dir_all(rust_proj.join("src")).unwrap();
    fs::write(
        rust_proj.join("Cargo.toml"),
        "[package]\nname = \"pure-rust-demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        rust_proj.join("src/lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
    )
    .unwrap();

    let rust_main_transcript = work_tmp.path().join("rust_main_transcript.jsonl");
    fs::write(
        &rust_main_transcript,
        concat!(
            "{\"step_index\":0,\"source\":\"USER\",\"type\":\"USER_INPUT\",\"created_at\":\"2026-12-28T10:10:00Z\",\"content\":\"Audit pure-rust-demo with -f\"}\n",
            "{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"content\":\"spawning subagent\"}\n"
        ),
    )
    .unwrap();
    let rust_sub_transcript = work_tmp.path().join("rust_sub_transcript.jsonl");
    fs::write(
        &rust_sub_transcript,
        concat!(
            "{\"step_index\":0,\"source\":\"SYSTEM\",\"type\":\"METADATA\",\"content\":\"header notice without sender\"}\n",
            "{\"step_index\":1,\"source\":\"SYSTEM\",\"type\":\"SYSTEM_MESSAGE\",\"content\":\"[Message] timestamp=2026-12-28T10:10:05Z sender=conv-rust-main priority=HIGH content=Audit pure-rust-demo\"}\n",
            "{\"step_index\":2,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"content\":\"running ah_final\"}\n"
        ),
    )
    .unwrap();

    // Initialize `conv-rust-main` turn state
    let _ = call_hook(
        "pre-invocation",
        serde_json::json!({
            "conversationId": "conv-rust-main",
            "invocationNum": 0,
            "transcriptPath": rust_main_transcript.to_str().unwrap()
        }),
    );

    // Subagent 1 runs `-f` through `is_last_file: true` on `pure-rust-demo` ( NO Python files, NO `-e` / `-t`! )
    loop {
        let out_j = run_ah_in(&rust_proj, &["-f", rust_proj.to_str().unwrap(), "-j"], None);
        assert!(out_j.status.success());
        let _ = call_hook(
            "post-tool-use",
            serde_json::json!({
                "conversationId": "conv-rust-sub-1",
                "transcriptPath": rust_sub_transcript.to_str().unwrap(),
                "toolCall": {
                    "name": "auto-house_ah_ah_final",
                    "args": { "project_path": rust_proj.to_str().unwrap() }
                }
            }),
        );
        let j: serde_json::Value = serde_json::from_slice(&out_j.stdout).unwrap();
        assert_eq!(j["cycle_number"], 1);
        if j["is_last_file"].as_bool().unwrap() {
            break;
        }
    }

    // (7a) Native `edit_file` on pure non-Python project `src/lib.rs` -> allowed without `-e`/`-t`,
    //      CAPTURED by `PostToolUse`, and `Stop` hook on `conv-rust-main` FORCES a fresh `-f` pass!
    let rust_lib = rust_proj.join("src/lib.rs");
    assert_eq!(
        call_hook(
            "pre-tool-use",
            serde_json::json!({
                "conversationId": "conv-rust-main",
                "transcriptPath": rust_main_transcript.to_str().unwrap(),
                "toolCall": { "name": "edit_file", "args": { "Path": rust_lib.to_str().unwrap() } }
            }),
        )["decision"],
        "allow"
    );
    fs::write(
        &rust_lib,
        "pub fn add(a: i32, b: i32) -> i32 {\n    a.saturating_add(b)\n}\n",
    )
    .unwrap();
    let _ = call_hook(
        "post-tool-use",
        serde_json::json!({
            "conversationId": "conv-rust-main",
            "transcriptPath": rust_main_transcript.to_str().unwrap(),
            "toolCall": { "name": "edit_file", "args": { "Path": rust_lib.to_str().unwrap() } }
        }),
    );

    // Unrelated sibling conversation `conv-unrelated-chat` MUST NOT be hijacked!
    assert_eq!(
        call_hook(
            "stop",
            serde_json::json!({
                "conversationId": "conv-unrelated-chat",
                "hookEventName": "Stop",
                "fullyIdle": true,
                "terminationReason": "NO_TOOL_CALL",
                "continuationActive": false,
                "transcriptPath": rust_main_transcript.to_str().unwrap()
            }),
        )["decision"],
        "allow"
    );

    // `conv-rust-main` trying to Stop without re-running `-f` after native `edit_file` -> `"continue"`!
    let stop_after_native = call_hook(
        "stop",
        serde_json::json!({
            "conversationId": "conv-rust-main",
            "hookEventName": "Stop",
            "fullyIdle": true,
            "terminationReason": "NO_TOOL_CALL",
            "continuationActive": false,
            "transcriptPath": rust_main_transcript.to_str().unwrap()
        }),
    );
    assert_eq!(stop_after_native["decision"], "continue");
    assert!(
        stop_after_native["reason"]
            .as_str()
            .unwrap()
            .contains("src/lib.rs"),
        "expected native edit on non-Python project to block Stop until fresh -f: {stop_after_native}"
    );

    // Subagent 2 completes Pass #2 (`cycle_number == 2`) -> `Stop` hook unlocks!
    loop {
        let out_j = run_ah_in(&rust_proj, &["-f", rust_proj.to_str().unwrap(), "-j"], None);
        assert!(out_j.status.success());
        let j: serde_json::Value = serde_json::from_slice(&out_j.stdout).unwrap();
        assert_eq!(j["cycle_number"], 2);
        if j["is_last_file"].as_bool().unwrap() {
            break;
        }
    }
    assert_eq!(
        call_hook(
            "stop",
            serde_json::json!({
                "conversationId": "conv-rust-main",
                "hookEventName": "Stop",
                "fullyIdle": true,
                "terminationReason": "NO_TOOL_CALL",
                "continuationActive": false,
                "transcriptPath": rust_main_transcript.to_str().unwrap()
            }),
        )["decision"],
        "allow"
    );

    // (7b) Unrecorded Bash `run_command` modifies `src/lib.rs` on disk ( ZERO `Path` in toolCall args! ) ->
    //      SHA-256 fallback capture in `PostToolUse` + `Stop` detects `src/lib.rs` and FORCES Pass #3!
    fs::write(
        &rust_lib,
        "pub fn add(a: i32, b: i32) -> i32 {\n    a.wrapping_add(b)\n}\n",
    )
    .unwrap();
    let _ = call_hook(
        "post-tool-use",
        serde_json::json!({
            "conversationId": "conv-rust-main",
            "transcriptPath": rust_main_transcript.to_str().unwrap(),
            "toolCall": {
                "name": "run_command",
                "args": { "CommandLine": "sed -i '' 's/saturating_add/wrapping_add/' src/lib.rs" }
            }
        }),
    );

    let stop_after_bash = call_hook(
        "stop",
        serde_json::json!({
            "conversationId": "conv-rust-main",
            "hookEventName": "Stop",
            "fullyIdle": true,
            "terminationReason": "NO_TOOL_CALL",
            "continuationActive": false,
            "transcriptPath": rust_main_transcript.to_str().unwrap()
        }),
    );
    assert_eq!(stop_after_bash["decision"], "continue");
    assert!(
        stop_after_bash["reason"]
            .as_str()
            .unwrap()
            .contains("src/lib.rs"),
        "expected unrecorded Bash edit to be caught by SHA-256 fallback capture: {stop_after_bash}"
    );

    // Subagent 3 completes Pass #3 (`cycle_number == 3`) with zero subsequent edits -> `Stop` hook returns `"allow"`!
    loop {
        let out_j = run_ah_in(&rust_proj, &["-f", rust_proj.to_str().unwrap(), "-j"], None);
        assert!(out_j.status.success());
        let j: serde_json::Value = serde_json::from_slice(&out_j.stdout).unwrap();
        assert_eq!(j["cycle_number"], 3);
        if j["is_last_file"].as_bool().unwrap() {
            break;
        }
    }
    assert_eq!(
        call_hook(
            "stop",
            serde_json::json!({
                "conversationId": "conv-rust-main",
                "hookEventName": "Stop",
                "fullyIdle": true,
                "terminationReason": "NO_TOOL_CALL",
                "continuationActive": false,
                "transcriptPath": rust_main_transcript.to_str().unwrap()
            }),
        )["decision"],
        "allow"
    );

    // (7c) Regression Pass-7:
    //   1. Writing a file in the ANCESTOR directory (`work_tmp/NOTES.md`, outside `pure-rust-demo`) MUST NOT invalidate `pure-rust-demo`!
    let ancestor_notes = work_tmp.path().join("NOTES.md");
    fs::write(&ancestor_notes, "# Workspace-level notes\n").unwrap();
    let _ = call_hook(
        "post-tool-use",
        serde_json::json!({
            "conversationId": "conv-unrelated-chat",
            "transcriptPath": rust_main_transcript.to_str().unwrap(),
            "toolCall": {
                "name": "write_file",
                "args": { "Path": ancestor_notes.to_str().unwrap(), "Content": "# Workspace-level notes\n" }
            }
        }),
    );
    assert_eq!(
        call_hook(
            "stop",
            serde_json::json!({
                "conversationId": "conv-unrelated-chat",
                "hookEventName": "Stop",
                "fullyIdle": true,
                "terminationReason": "NO_TOOL_CALL",
                "continuationActive": false,
                "transcriptPath": rust_main_transcript.to_str().unwrap()
            }),
        )["decision"],
        "allow"
    );
    assert_eq!(
        call_hook(
            "stop",
            serde_json::json!({
                "conversationId": "conv-rust-main",
                "hookEventName": "Stop",
                "fullyIdle": true,
                "terminationReason": "NO_TOOL_CALL",
                "continuationActive": false,
                "transcriptPath": rust_main_transcript.to_str().unwrap()
            }),
        )["decision"],
        "allow",
        "ancestor NOTES.md write must NOT invalidate child pure-rust-demo -f session!"
    );

    //   2. A fresh user turn (`pre-invocation`) in `conv-unrelated-chat` MUST NOT wipe `conv-rust-main`'s `CompletedClean` session!
    let other_fresh_transcript = work_tmp.path().join("other_fresh_transcript.jsonl");
    fs::write(
        &other_fresh_transcript,
        "{\"step_index\":0,\"source\":\"USER\",\"type\":\"USER_INPUT\",\"created_at\":\"2026-12-28T10:45:00Z\",\"content\":\"Hello from sibling conversation\"}\n",
    )
    .unwrap();
    let _ = call_hook(
        "pre-invocation",
        serde_json::json!({
            "conversationId": "conv-unrelated-chat",
            "invocationNum": 0,
            "transcriptPath": other_fresh_transcript.to_str().unwrap()
        }),
    );

    //   3. External/disk mutation on `pure-rust-demo/src/lib.rs` followed by `run_command` in `conv-unrelated-chat`
    //      MUST NOT hijack `conv-unrelated-chat`, while STILL blocking `conv-rust-main` at `Stop`!
    fs::write(
        &rust_lib,
        "pub fn add(a: i32, b: i32) -> i32 {\n    a.checked_add(b).unwrap_or(0)\n}\n",
    )
    .unwrap();
    let _ = call_hook(
        "post-tool-use",
        serde_json::json!({
            "conversationId": "conv-unrelated-chat",
            "transcriptPath": other_fresh_transcript.to_str().unwrap(),
            "toolCall": {
                "name": "run_command",
                "args": { "CommandLine": "echo ok" }
            }
        }),
    );
    assert_eq!(
        call_hook(
            "stop",
            serde_json::json!({
                "conversationId": "conv-unrelated-chat",
                "hookEventName": "Stop",
                "fullyIdle": true,
                "terminationReason": "NO_TOOL_CALL",
                "continuationActive": false,
                "transcriptPath": other_fresh_transcript.to_str().unwrap()
            }),
        )["decision"],
        "allow",
        "sibling conv-unrelated-chat running `echo ok` must NOT be hijacked by conv-rust-main's project!"
    );

    let owner_stop_after_disk_diff = call_hook(
        "stop",
        serde_json::json!({
            "conversationId": "conv-rust-main",
            "hookEventName": "Stop",
            "fullyIdle": true,
            "terminationReason": "NO_TOOL_CALL",
            "continuationActive": false,
            "transcriptPath": rust_main_transcript.to_str().unwrap()
        }),
    );
    assert_eq!(
        owner_stop_after_disk_diff["decision"], "continue",
        "conv-rust-main's -f session must still be preserved and block Stop after disk mutation: {owner_stop_after_disk_diff}"
    );

    // ── 8. Bare Base Installation ( Zero Language Packs & Zero Host Plugins ): Commands Never Disappear, Base Works, `[py]` Prompts ──
    let bare_home = TempDir::new().unwrap();
    let zero_arg_out = Command::new(ah_bin)
        .env("AH_HOME", bare_home.path())
        .output()
        .unwrap();
    assert!(
        zero_arg_out.status.success(),
        "bare `ah` with zero arguments should exit 0 with clean help overview"
    );
    let zero_arg_txt = String::from_utf8_lossy(&zero_arg_out.stdout);
    assert!(zero_arg_txt.contains("Usage: ah <FLAG> [OPTIONS] [ARGS]..."));
    assert!(zero_arg_txt.contains("AST Inspection & Audit:"));
    assert!(zero_arg_txt.contains("Quick Start:"));
    assert!(
        !zero_arg_txt.contains("--hook") && !zero_arg_txt.contains("<--elements|"),
        "bare `ah` must never leak hidden internal flags or raw ArgGroup walls"
    );

    let missing_flag_out = Command::new(ah_bin)
        .env("AH_HOME", bare_home.path())
        .arg("--json")
        .output()
        .unwrap();
    assert!(!missing_flag_out.status.success());
    let missing_flag_err = String::from_utf8_lossy(&missing_flag_out.stderr);
    assert!(missing_flag_err.contains("missing command flag"));
    assert!(!missing_flag_err.contains("--hook"));

    let bare_help = Command::new(ah_bin)
        .env("AH_HOME", bare_home.path())
        .arg("--help")
        .output()
        .unwrap();
    assert!(bare_help.status.success());
    let bare_help_txt = String::from_utf8_lossy(&bare_help.stdout);
    for flag in [
        "-e",
        "-t",
        "-s",
        "-r",
        "-f",
        "-c",
        "-b",
        "-n",
        "-u",
        "-i",
        "-l",
        "-p",
        "--monitor",
        "--upgrade",
        "--purge",
    ] {
        assert!(
            bare_help_txt.contains(flag),
            "CLI flag `{flag}` must NOT disappear when no language pack/plugin is installed"
        );
    }

    // Base `-i` and `-f` succeed out-of-the-box without `[py]` or any plugin
    let bare_inst = Command::new(ah_bin)
        .env("AH_HOME", bare_home.path())
        .arg("-i")
        .output()
        .unwrap();
    assert!(bare_inst.status.success());
    assert!(
        String::from_utf8_lossy(&bare_inst.stdout).contains("MON Console -> MANAGE"),
        "expected MON Console -> MANAGE hint on bare -i: {}",
        String::from_utf8_lossy(&bare_inst.stdout)
    );

    let bare_f = Command::new(ah_bin)
        .env("AH_HOME", bare_home.path())
        .args(["--no-daemon", "-f", rust_proj.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        bare_f.status.success(),
        "Base -f must work without any language pack installed: {}",
        String::from_utf8_lossy(&bare_f.stderr)
    );

    // Calling `[py]`-dependent `-e` without `[py]` installed prints actionable install guidance
    let bare_e = Command::new(ah_bin)
        .env("AH_HOME", bare_home.path())
        .args(["--no-daemon", "-e", rust_proj.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!bare_e.status.success());
    let bare_e_err = String::from_utf8_lossy(&bare_e.stderr);
    assert!(
        bare_e_err.contains("ah -l py") && bare_e_err.contains("MON Console -> MANAGE"),
        "expected actionable install hint when [py] is missing, got: {bare_e_err}"
    );
}

#[test]
fn test_read_file_gate_ui_error_non_hanging_and_scroll_track() {
    use std::io::{BufRead, BufReader, Write as _};
    use std::process::Stdio;

    let ah_bin = env!("CARGO_BIN_EXE_ah");
    let tmp = TempDir::new().unwrap();
    let rt_dir = tmp.path().join("rt");
    fs::create_dir_all(&rt_dir).unwrap();
    seed_py_pack_dir(&rt_dir);

    let proj = tmp.path().join("svc_proj");
    fs::create_dir_all(proj.join("svc")).unwrap();
    fs::write(
        proj.join("pyproject.toml"),
        "[project]\nname = \"svc\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        proj.join("svc").join("core.py"),
        "def run_job(x: int) -> int:\n    return x + 1\n",
    )
    .unwrap();

    let scratch_py = tmp.path().join("unmanaged_scratch").join("helper.py");
    fs::create_dir_all(scratch_py.parent().unwrap()).unwrap();
    fs::write(&scratch_py, "print('ok')\n").unwrap();

    let run_hook = |event: &str, payload: serde_json::Value| -> serde_json::Value {
        let mut child = Command::new(ah_bin)
            .env("AH_RUNTIME_DIR", &rt_dir)
            .args(["--hook", event])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(serde_json::to_string(&payload).unwrap().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        serde_json::from_slice(&out.stdout).unwrap()
    };

    // 1. `PreToolUse` blocks native `read_file` on managed `.py` files with friendly Guardrail notice
    let deny_py_read = run_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-read-gate",
            "toolCall": {
                "name": "read_file",
                "args": {
                    "Path": proj.join("svc").join("core.py").to_str().unwrap()
                }
            }
        }),
    );
    assert_eq!(deny_py_read["decision"], "deny");
    let deny_reason = deny_py_read["reason"].as_str().unwrap_or("");
    assert!(
        deny_reason.contains("[AutoHouse Guardrail Active — Not a Tool Error]")
            && deny_reason.contains("ah_elements")
            && deny_reason.contains("ah_tree")
            && deny_reason.contains("ah_see")
            && deny_reason.contains(":L10-L60"),
        "expected friendly guardrail read_file denial guiding AI to -e + -t + ah_see together, got: {deny_reason}"
    );

    // 2. `PreToolUse` allows `read_file` on auxiliary non-`.py` files (`pyproject.toml`) AND unmanaged `.py` scratch files
    let allow_toml_read = run_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-read-gate",
            "toolCall": {
                "name": "read_file",
                "args": {
                    "Path": proj.join("pyproject.toml").to_str().unwrap()
                }
            }
        }),
    );
    assert_eq!(allow_toml_read["decision"], "allow");

    let allow_scratch_read = run_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-read-gate",
            "toolCall": {
                "name": "read_file",
                "args": {
                    "Path": scratch_py.to_str().unwrap()
                }
            }
        }),
    );
    assert_eq!(allow_scratch_read["decision"], "allow");

    // 3. `PreToolUse` denial of `ah_change` (when `-e` + `-t` not run yet) records denial for UI watchdog probe
    let before_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let deny_chg = run_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-read-gate",
            "toolCall": {
                "name": "call_mcp_tool",
                "args": {
                    "ToolName": "ah_change",
                    "Arguments": {
                        "action": "edit",
                        "project_path": proj.to_str().unwrap(),
                        "file_path": "svc/core.py",
                        "target": "run_job",
                        "start_line": 2,
                        "end_line": 2,
                        "head": "return x",
                        "tail": "rn x + 1",
                        "code": "    return x + 2"
                    }
                }
            }
        }),
    );
    assert_eq!(deny_chg["decision"], "deny");

    // 4. Verify MCP `ah_change` anchor mismatch returns `isError: false` + `structuredContent.ui_error`
    //    (so Antigravity always dispatches `ontoolresult` and never freezes the card on `RUNNING`),
    //    AND `ah_app_poll` `probe_gate_kind` surfaces `PreToolUse` denials,
    //    AND `resources/read` HTML includes `.scroll-track` to prevent horizontal-scroll background truncation!
    let mut mcp = Command::new(ah_bin)
        .arg("--mcp")
        .env("AH_RUNTIME_DIR", &rt_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut mcp_in = mcp.stdin.take().unwrap();
    let mut mcp_out = BufReader::new(mcp.stdout.take().unwrap());

    let mut rpc = |req: serde_json::Value| -> serde_json::Value {
        writeln!(mcp_in, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        mcp_in.flush().unwrap();
        let mut line = String::new();
        mcp_out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };

    let _ = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "1.0" }
        }
    }));

    let bad_anchor_resp = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "ah_change",
            "arguments": {
                "action": "edit",
                "project_path": proj.to_str().unwrap(),
                "file_path": "svc/core.py",
                "target": "run_job",
                "start_line": 2,
                "end_line": 2,
                "head": "WRONG_HD",
                "tail": "rn x + 1",
                "code": "    return x + 2"
            }
        }
    }));
    assert_eq!(bad_anchor_resp["result"]["isError"], false);
    assert_eq!(
        bad_anchor_resp["result"]["structuredContent"]["ui_kind"],
        "change"
    );
    assert!(
        bad_anchor_resp["result"]["structuredContent"]["ui_error"]
            .as_str()
            .unwrap_or("")
            .contains("Head anchor mismatch")
    );
    assert!(
        bad_anchor_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("[AutoHouse Guardrail — Tool Healthy;")
    );

    let probe_resp = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "ah_app_poll",
            "arguments": {
                "probe_gate_kind": "change",
                "since_ms": before_ms
            }
        }
    }));
    assert_eq!(
        probe_resp["result"]["structuredContent"]["gate_denied"],
        true
    );
    assert!(
        probe_resp["result"]["structuredContent"]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("[AutoHouse Guardrail Active — Not a Tool Error]")
    );

    let res_html = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "resources/read",
        "params": { "uri": "ui://auto-house/change.html" }
    }));
    let html_txt = res_html["result"]["contents"][0]["text"]
        .as_str()
        .unwrap_or("");
    assert!(
        html_txt.contains(".scroll-track") && html_txt.contains("guardrail-strip"),
        "expected .scroll-track and .guardrail-strip in MCP App HTML"
    );

    drop(mcp_in);
    let _ = mcp.wait();
    let _ = Command::new(ah_bin)
        .env("AH_RUNTIME_DIR", &rt_dir)
        .arg("--stop")
        .output();
}

#[test]
fn test_three_stage_final_audit_subagent_prompt_overwrite_preserve_and_signoff() {
    use std::io::Write as _;
    use std::process::Stdio;

    let tmp = short_ipc_tempdir();
    let rt_dir = tmp.path().join("rt_3stage");
    fs::create_dir_all(&rt_dir).unwrap();
    seed_py_pack_dir(&rt_dir);

    let proj = tmp.path().join("three_stage_proj");
    fs::create_dir_all(proj.join("pkg")).unwrap();
    fs::write(
        proj.join("pyproject.toml"),
        "[project]\nname = \"three-stage-proj\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(proj.join("README.md"), "# Three Stage Demo\n").unwrap();
    fs::write(
        proj.join("pkg").join("__init__.py"),
        "__version__ = \"0.1.0\"\n\n\ndef add_one(val: int) -> int:\n    return val + 1\n",
    )
    .unwrap();

    let artifact_dir = tmp.path().join("brain_artifacts");
    fs::create_dir_all(&artifact_dir).unwrap();
    let transcript = tmp.path().join("main_transcript.jsonl");
    fs::write(
        &transcript,
        "{\"step_index\":1,\"type\":\"USER_INPUT\",\"content\":\"-f\"}\n",
    )
    .unwrap();

    let ah_bin = env!("CARGO_BIN_EXE_ah");
    let proj_str = proj.to_str().unwrap();

    let run_hook = |event: &str, payload: serde_json::Value| -> serde_json::Value {
        let mut child = Command::new(ah_bin)
            .args(["--hook", event])
            .env("AH_RUNTIME_DIR", &rt_dir)
            .env("PLUGIN_DATA", &rt_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(serde_json::to_string(&payload).unwrap().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        serde_json::from_slice(&out.stdout).unwrap()
    };

    let run_final_until_done = || -> serde_json::Value {
        loop {
            let out = Command::new(ah_bin)
                .env("AH_RUNTIME_DIR", &rt_dir)
                .args(["--no-daemon", "-f", "-j", proj_str])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "ah -f failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            if v["is_last_file"].as_bool() == Some(true) {
                return v;
            }
        }
    };

    // 0. Non-`-f` subagents (`browser` or general `self` helper) MUST NOT be overwritten
    let browser_sub = run_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-3stage",
            "transcriptPath": transcript.to_str().unwrap(),
            "artifactDirectoryPath": artifact_dir.to_str().unwrap(),
            "toolCall": {
                "name": "invoke_subagent",
                "args": {
                    "TypeName": "browser",
                    "Role": "Web Previewer",
                    "Prompt": format!("Open localhost and check ah_final docs for {proj_str}")
                }
            }
        }),
    );
    assert_eq!(browser_sub["decision"], "allow");
    assert!(browser_sub.get("overwrite").is_none());

    let normal_self_sub = run_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-3stage",
            "transcriptPath": transcript.to_str().unwrap(),
            "artifactDirectoryPath": artifact_dir.to_str().unwrap(),
            "toolCall": {
                "name": "invoke_subagent",
                "args": {
                    "TypeName": "self",
                    "Role": "Docs Researcher",
                    "Prompt": format!("Summarize architecture notes in {proj_str}")
                }
            }
        }),
    );
    assert_eq!(normal_self_sub["decision"], "allow");
    assert!(normal_self_sub.get("overwrite").is_none());

    // 1. PASS #1 (Initial Clean-Room Pass): Main AI's Prompt IS always overwritten + one-shot PreInvocation notice
    //    explains why AND informs Main AI that Pass #2+ will no longer overwrite custom prompts!
    let stage1_sub = run_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-3stage",
            "transcriptPath": transcript.to_str().unwrap(),
            "artifactDirectoryPath": artifact_dir.to_str().unwrap(),
            "toolCall": {
                "name": "invoke_subagent",
                "args": {
                    "TypeName": "self",
                    "Role": "Final Auditor",
                    "Prompt": format!("Focus only on performance in {proj_str} using ah_final")
                }
            }
        }),
    );
    assert_eq!(stage1_sub["decision"], "allow");
    let stage1_overwritten = stage1_sub["overwrite"]["Prompt"].as_str().unwrap();
    assert!(
        stage1_overwritten.contains("MANDATORY CLEAN-ROOM PROTOCOL")
            && !stage1_overwritten.contains("Focus only on performance"),
        "Pass #1 must replace biased prompt with fixed clean-room template, got: {stage1_overwritten}"
    );

    let pre_inv_1 = run_hook(
        "pre-invocation",
        serde_json::json!({
            "conversationId": "conv-3stage",
            "invocationNum": 1,
            "transcriptPath": transcript.to_str().unwrap()
        }),
    );
    let notice_1 = pre_inv_1["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap();
    assert!(
        notice_1.contains("OVERWRITTEN")
            && notice_1.contains("Pass #1")
            && notice_1.contains("NO LONGER overwrite"),
        "Pass #1 notice: {notice_1}"
    );

    // Debounce check: second `PreInvocation` emits no duplicate notice
    let pre_inv_1b = run_hook(
        "pre-invocation",
        serde_json::json!({
            "conversationId": "conv-3stage",
            "invocationNum": 2,
            "transcriptPath": transcript.to_str().unwrap()
        }),
    );
    assert!(pre_inv_1b.get("injectSteps").is_none());

    let last_stage1 = run_final_until_done();
    assert_eq!(last_stage1["gate_status"], "unlocked_clean");
    // Pass #1 with 0 edits unlocks `-b` immediately in 1 pass!
    let b_ok_1 = Command::new(ah_bin)
        .env("AH_RUNTIME_DIR", &rt_dir)
        .args(["--no-daemon", "-b", "--check-only", proj_str])
        .output()
        .unwrap();
    assert!(
        b_ok_1.status.success(),
        "Pass #1 clean pass must unlock -b in 1 pass: {}",
        String::from_utf8_lossy(&b_ok_1.stderr)
    );

    // 2. Native modification (`edit_file` on `README.md`) invalidates `-f` and locks `-n` / `-b` & `Stop`!
    fs::write(
        proj.join("README.md"),
        "# Three Stage Demo\n\nUpdated via native edit_file.\n",
    )
    .unwrap();
    let _ = run_hook(
        "post-tool-use",
        serde_json::json!({
            "conversationId": "conv-3stage",
            "transcriptPath": transcript.to_str().unwrap(),
            "toolCall": {
                "name": "edit_file",
                "args": { "Path": proj.join("README.md").to_str().unwrap() }
            }
        }),
    );

    let b_locked_after_native = Command::new(ah_bin)
        .env("AH_RUNTIME_DIR", &rt_dir)
        .args(["--no-daemon", "-b", "--check-only", proj_str])
        .output()
        .unwrap();
    assert!(!b_locked_after_native.status.success());
    let b_locked_msg = String::from_utf8_lossy(&b_locked_after_native.stderr);
    assert!(
        b_locked_msg.contains("WILL NOT OVERWRITE"),
        "expected WILL NOT OVERWRITE guidance after edit, got: {b_locked_msg}"
    );

    // 3. PASS #2 (Custom-Prompt Review after edit): Main AI's custom `Prompt` is NOT overwritten!
    let custom_fix_prompt = format!(
        "I updated README.md to clarify usage; verify that fix while running ah_final on {proj_str}"
    );
    let stage2_sub = run_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-3stage",
            "transcriptPath": transcript.to_str().unwrap(),
            "artifactDirectoryPath": artifact_dir.to_str().unwrap(),
            "toolCall": {
                "name": "invoke_subagent",
                "args": {
                    "TypeName": "self",
                    "Role": "Targeted Fix Reviewer",
                    "Prompt": custom_fix_prompt
                }
            }
        }),
    );
    assert_eq!(stage2_sub["decision"], "allow");
    assert!(
        stage2_sub.get("overwrite").is_none(),
        "Pass #2 custom prompt must NOT be overwritten! got: {stage2_sub}"
    );

    let pre_inv_2 = run_hook(
        "pre-invocation",
        serde_json::json!({
            "conversationId": "conv-3stage",
            "invocationNum": 3,
            "transcriptPath": transcript.to_str().unwrap()
        }),
    );
    let notice_2 = pre_inv_2["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap();
    assert!(
        notice_2.contains("NOT OVERWRITTEN")
            && notice_2.contains("Pass #2")
            && notice_2.contains("@ah_final:"),
        "Pass #2 notice: {notice_2}"
    );

    // Pass #2 completes File 1..N with 0 further edits -> `gate_status == "awaiting_clean_room_signoff"`,
    // so `-b` AND `Stop` hook remain locked until a promptless `@ah_final:<proj_str>` pass runs!
    let last_stage2 = run_final_until_done();
    assert_eq!(last_stage2["gate_status"], "awaiting_clean_room_signoff");

    let b_still_locked = Command::new(ah_bin)
        .env("AH_RUNTIME_DIR", &rt_dir)
        .args(["--no-daemon", "-b", "--check-only", proj_str])
        .output()
        .unwrap();
    assert!(!b_still_locked.status.success());
    let b_signoff_msg = String::from_utf8_lossy(&b_still_locked.stderr);
    assert!(
        b_signoff_msg.contains("@ah_final:")
            && b_signoff_msg.contains("promptless Clean-Room confirmation pass"),
        "expected promptless @ah_final sign-off requirement, got: {b_signoff_msg}"
    );

    let stop_stage2 = run_hook(
        "stop",
        serde_json::json!({
            "conversationId": "conv-3stage",
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true,
            "continuationActive": false,
            "executionNum": 0,
            "transcriptPath": transcript.to_str().unwrap()
        }),
    );
    assert_eq!(stop_stage2["decision"], "continue");
    assert!(
        stop_stage2["reason"]
            .as_str()
            .unwrap_or("")
            .contains("@ah_final:")
    );

    // 4. PASS #3 (Consecutive Custom-Prompt Pass with 0 edits!): From Pass #2 onward, ANY round may pass a custom
    //    `Prompt` without being overwritten!
    let second_custom_angle =
        format!("Also double-check edge cases in add_one while running ah_final on {proj_str}");
    let pass3_custom_sub = run_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-3stage",
            "transcriptPath": transcript.to_str().unwrap(),
            "artifactDirectoryPath": artifact_dir.to_str().unwrap(),
            "toolCall": {
                "name": "invoke_subagent",
                "args": {
                    "TypeName": "self",
                    "Role": "Second Angle Reviewer",
                    "Prompt": second_custom_angle
                }
            }
        }),
    );
    assert_eq!(pass3_custom_sub["decision"], "allow");
    assert!(
        pass3_custom_sub.get("overwrite").is_none(),
        "Pass #3 consecutive custom prompt must ALSO NOT be overwritten! got: {pass3_custom_sub}"
    );
    let last_pass3_custom = run_final_until_done();
    assert_eq!(last_pass3_custom["cycle_number"], 3);
    assert_eq!(
        last_pass3_custom["gate_status"],
        "awaiting_clean_room_signoff"
    );

    // 5. PASS #4 (Final Promptless Clean-Room Sign-Off via `@ah_final:<proj_str>`):
    //    Plugin expands `@ah_final:<proj_str>` into built-in zero-bias Clean-Room template, restarts from File 1
    //    even without `--final-reset`, and unlocks `-b` & `Stop`!
    let pass4_signoff_sub = run_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-3stage",
            "transcriptPath": transcript.to_str().unwrap(),
            "artifactDirectoryPath": artifact_dir.to_str().unwrap(),
            "toolCall": {
                "name": "invoke_subagent",
                "args": {
                    "TypeName": "self",
                    "Role": "Promptless Final Auditor",
                    "Prompt": format!("@ah_final:{proj_str}")
                }
            }
        }),
    );
    assert_eq!(pass4_signoff_sub["decision"], "allow");
    let pass4_expanded = pass4_signoff_sub["overwrite"]["Prompt"].as_str().unwrap();
    assert!(pass4_expanded.contains("MANDATORY CLEAN-ROOM PROTOCOL"));

    let pre_inv_4 = run_hook(
        "pre-invocation",
        serde_json::json!({
            "conversationId": "conv-3stage",
            "invocationNum": 4,
            "transcriptPath": transcript.to_str().unwrap()
        }),
    );
    let notice_4 = pre_inv_4["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap();
    assert!(
        notice_4.contains("PROMPTLESS CLEAN-ROOM") && notice_4.contains("Pass #4"),
        "Pass #4 notice: {notice_4}"
    );

    let step1_pass4_out = Command::new(ah_bin)
        .env("AH_RUNTIME_DIR", &rt_dir)
        .args(["--no-daemon", "-f", "-j", proj_str])
        .output()
        .unwrap();
    assert!(step1_pass4_out.status.success());
    let step1_pass4: serde_json::Value = serde_json::from_slice(&step1_pass4_out.stdout).unwrap();
    assert_eq!(step1_pass4["cycle_number"], 4);
    assert_eq!(step1_pass4["file_index"], 1);
    assert_eq!(step1_pass4["is_last_file"], false);

    let last_pass4 = run_final_until_done();
    assert_eq!(last_pass4["cycle_number"], 4);
    assert_eq!(last_pass4["gate_status"], "unlocked_clean");

    let b_unlocked_4 = Command::new(ah_bin)
        .env("AH_RUNTIME_DIR", &rt_dir)
        .args(["--no-daemon", "-b", "--check-only", proj_str])
        .output()
        .unwrap();
    assert!(
        b_unlocked_4.status.success(),
        "Promptless Clean-Room sign-off must unlock -b: {}",
        String::from_utf8_lossy(&b_unlocked_4.stderr)
    );

    // 6. Direct 2-pass shortcut check: after another edit, passing `@ah_final:<proj_str>` directly (no custom prompt!)
    //    expands into Clean-Room and unlocks `-b` right away without needing an extra pass!
    fs::write(
        proj.join("README.md"),
        "# Three Stage Demo\n\nSecond edit shortcut check.\n",
    )
    .unwrap();
    let pass5_direct_clean = run_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-3stage",
            "transcriptPath": transcript.to_str().unwrap(),
            "artifactDirectoryPath": artifact_dir.to_str().unwrap(),
            "toolCall": {
                "name": "invoke_subagent",
                "args": {
                    "TypeName": "self",
                    "Role": "Direct Clean-Room Verifier",
                    "Prompt": format!("@ah_final:{proj_str}")
                }
            }
        }),
    );
    assert!(
        pass5_direct_clean["overwrite"]["Prompt"]
            .as_str()
            .unwrap()
            .contains("MANDATORY CLEAN-ROOM PROTOCOL")
    );
    let last_pass5 = run_final_until_done();
    assert_eq!(last_pass5["cycle_number"], 5);
    assert_eq!(last_pass5["gate_status"], "unlocked_clean");

    let stop_unlocked = run_hook(
        "stop",
        serde_json::json!({
            "conversationId": "conv-3stage",
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true,
            "continuationActive": true,
            "executionNum": 1,
            "transcriptPath": transcript.to_str().unwrap()
        }),
    );
    assert_eq!(stop_unlocked["decision"], "allow");
}

#[test]
fn test_antigravity_conversation_titles_in_monitor_history_and_live_rename() {
    use std::io::{BufRead, BufReader, Write as _};
    use std::process::Stdio;

    let tmp = short_ipc_tempdir();
    let rt_dir = tmp.path().join("rt");
    fs::create_dir_all(&rt_dir).unwrap();
    seed_py_pack_dir(&rt_dir);

    let agy_dir = tmp.path().join("antigravity_mock");
    let ann_dir = agy_dir.join("annotations");
    fs::create_dir_all(&ann_dir).unwrap();

    // 1. Custom `.pbtxt` title for `cid_custom` (including UTF-8 + octal escape `\302\267` = `·`)
    let cid_custom = "04aabaf9-bf32-4f62-9240-7f582d1d5999";
    fs::write(
        ann_dir.join(format!("{cid_custom}.pbtxt")),
        b"last_user_view_time:{seconds:1798471062  nanos:935000000}  title:\"eba \\302\\267 core\"  permission_preset:AGENT_PERMISSION_PRESET_TURBO",
    )
    .unwrap();

    // 2. Binary `agyhub_summaries_proto.pb` fallback entry for `cid_summary` (no `.pbtxt` file)
    let cid_summary = "37354afa-13ab-4a90-8ad8-feafe84a0af5";
    let summary_title = "Vertex AI Error 429 Explained";
    let mut sub_val = Vec::new();
    sub_val.push(0x0a);
    sub_val.push(summary_title.len() as u8);
    sub_val.extend_from_slice(summary_title.as_bytes());

    let mut map_entry = Vec::new();
    map_entry.push(0x0a);
    map_entry.push(cid_summary.len() as u8);
    map_entry.extend_from_slice(cid_summary.as_bytes());
    map_entry.push(0x12);
    map_entry.push(sub_val.len() as u8);
    map_entry.extend_from_slice(&sub_val);

    let mut pb_bytes = Vec::new();
    pb_bytes.push(0x0a);
    pb_bytes.push(map_entry.len() as u8);
    pb_bytes.extend_from_slice(&map_entry);
    fs::write(agy_dir.join("agyhub_summaries_proto.pb"), &pb_bytes).unwrap();

    let proj = tmp.path().join("conv_title_proj");
    fs::create_dir_all(proj.join("svc")).unwrap();
    fs::write(
        proj.join("pyproject.toml"),
        "[project]\nname = \"conv-title-proj\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(proj.join("svc").join("__init__.py"), "VAL = 0\n").unwrap();

    let ah_bin = env!("CARGO_BIN_EXE_ah");

    let seal_with_conv = |cid_opt: Option<&str>, new_val: i32| {
        let mut edit_cmd = Command::new(ah_bin);
        edit_cmd
            .env("AH_RUNTIME_DIR", &rt_dir)
            .env("AH_ANTIGRAVITY_DIR", &agy_dir)
            .arg("--no-daemon")
            .args([
                "-c",
                "edit",
                "VAL",
                proj.to_str().unwrap(),
                "--lines",
                "1",
                "--head",
                &format!("VAL = {}", new_val - 1),
                "--tail",
                &format!("VAL = {}", new_val - 1),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(c) = cid_opt {
            edit_cmd.env("AH_CONV_ID", c);
        }
        let mut ch = edit_cmd.spawn().unwrap();
        ch.stdin
            .take()
            .unwrap()
            .write_all(format!("VAL = {new_val}\n").as_bytes())
            .unwrap();
        let eo = ch.wait_with_output().unwrap();
        assert!(
            eo.status.success(),
            "edit failed: {}",
            String::from_utf8_lossy(&eo.stderr)
        );

        let mut seal_cmd = Command::new(ah_bin);
        seal_cmd
            .env("AH_RUNTIME_DIR", &rt_dir)
            .env("AH_ANTIGRAVITY_DIR", &agy_dir)
            .arg("--no-daemon")
            .args(["-n", "-j"]);
        if let Some(c) = cid_opt {
            seal_cmd.env("AH_CONV_ID", c);
        }
        let so = seal_cmd.output().unwrap();
        assert!(
            so.status.success(),
            "seal failed: {}",
            String::from_utf8_lossy(&so.stderr)
        );
    };

    // Seal 3 rounds: CLI (`None`), summary-only (`cid_summary`), and custom `.pbtxt` (`cid_custom`)
    seal_with_conv(None, 1);
    seal_with_conv(Some(cid_summary), 2);
    seal_with_conv(Some(cid_custom), 3);

    // Verify `ah -u` compact CLI output includes `conv="..."`
    let cli_u = Command::new(ah_bin)
        .env("AH_RUNTIME_DIR", &rt_dir)
        .env("AH_ANTIGRAVITY_DIR", &agy_dir)
        .arg("--no-daemon")
        .arg("-u")
        .output()
        .unwrap();
    assert!(cli_u.status.success());
    let cli_txt = String::from_utf8_lossy(&cli_u.stdout);
    assert!(cli_txt.contains("conv=\"eba · core\""), "got: {cli_txt}");
    assert!(
        cli_txt.contains("conv=\"Vertex AI Error 429 Explained\""),
        "got: {cli_txt}"
    );
    assert!(cli_txt.contains("conv=\"CLI\""), "got: {cli_txt}");

    // Verify MCP `ah_app_poll` resolves all 3 conversation labels AND detects live `.pbtxt` rename!
    let mut mcp = Command::new(ah_bin)
        .arg("--mcp")
        .env("AH_RUNTIME_DIR", &rt_dir)
        .env("AH_ANTIGRAVITY_DIR", &agy_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut mcp_in = mcp.stdin.take().unwrap();
    let mut mcp_out = BufReader::new(mcp.stdout.take().unwrap());

    let mut rpc = |req: serde_json::Value| -> serde_json::Value {
        writeln!(mcp_in, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        mcp_in.flush().unwrap();
        let mut line = String::new();
        mcp_out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };

    let _ = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } }
    }));

    let poll_1 = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": { "name": "ah_app_poll", "arguments": {} }
    }));
    let sc_1 = &poll_1["result"]["structuredContent"];
    let sig_1 = sc_1["poll_sig"].as_str().unwrap().to_string();
    let rounds_1 = sc_1["rounds_report"]["rounds"].as_array().unwrap();
    assert_eq!(rounds_1.len(), 3);
    assert_eq!(rounds_1[0]["conv_title"], "eba · core");
    assert_eq!(rounds_1[1]["conv_title"], "Vertex AI Error 429 Explained");
    assert_eq!(rounds_1[2]["conv_title"], "CLI");

    // Unchanged poll returns `unchanged: true`
    let poll_same = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": { "name": "ah_app_poll", "arguments": { "known_sig": sig_1 } }
    }));
    assert_eq!(poll_same["result"]["structuredContent"]["unchanged"], true);

    // Simulate user renaming the conversation in Antigravity (`eba · core` -> `eba-renamed-v2`)
    std::thread::sleep(std::time::Duration::from_millis(15));
    fs::write(
        ann_dir.join(format!("{cid_custom}.pbtxt")),
        b"title:\"eba-renamed-v2\"  last_user_view_time:{seconds:1798471999}",
    )
    .unwrap();

    let poll_renamed = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": { "name": "ah_app_poll", "arguments": { "known_sig": sig_1 } }
    }));
    let sc_2 = &poll_renamed["result"]["structuredContent"];
    assert_ne!(
        sc_2["unchanged"], true,
        "live .pbtxt rename must invalidate poll_sig"
    );
    assert_eq!(
        sc_2["rounds_report"]["rounds"][0]["conv_title"],
        "eba-renamed-v2"
    );

    // Verify MON Console HTML embeds `.conv-pill` badge rendering
    let mon_html = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "resources/read",
        "params": { "uri": "ui://auto-house/monitor.html" }
    }));
    let html_str = mon_html["result"]["contents"][0]["text"]
        .as_str()
        .unwrap_or("");
    assert!(html_str.contains("conv-pill") && html_str.contains("convHint"));
    assert!(html_str.contains("errTitle: \"Guardrail Intercepted\","));
    assert!(html_str.contains("ah-opt-box"));
    assert!(!html_str.contains("}, 1500);"));
    assert!(html_str.contains("${convPillHtml}${isLatest"));

    drop(mcp_in);
    let _ = mcp.wait();
    let _ = Command::new(ah_bin)
        .env("AH_RUNTIME_DIR", &rt_dir)
        .arg("--stop")
        .output();
}

#[test]
fn test_stage1_clean_room_audit_fixes_types_undo_staging_paths_and_git_pushed_mode() {
    use auto_house::formatter::format_build_compact;
    use auto_house::lang::{
        has_target_symbol_colon, relativize_selector_path_to_root, split_target_file_and_symbol,
    };
    use auto_house::model::BuildReport;

    // 1. Windows drive-letter & non-ASCII UTF-8 `file:symbol` splitting + root relativization (`Defect 5` & `Stage 2 Defect 3`)
    assert!(!has_target_symbol_colon(r"C:\proj\mod.py"));
    assert_eq!(split_target_file_and_symbol(r"C:\proj\mod.py"), None);
    assert!(has_target_symbol_colon(r"C:\proj\mod.py:OrderRepo.save"));
    assert_eq!(
        split_target_file_and_symbol(r"C:\proj\mod.py:OrderRepo.save"),
        Some((r"C:\proj\mod.py", "OrderRepo.save"))
    );
    assert_eq!(
        relativize_selector_path_to_root(r"c:\proj\pkg\mod.py", r"C:\proj"),
        "pkg/mod.py"
    );
    assert_eq!(
        split_target_file_and_symbol("/中/mod.py:my_fn"),
        Some(("/中/mod.py", "my_fn"))
    );

    // 2. `"git-pushed"` mode label precedence over `rep.packaged` (`Defect 6`)
    let pushed_rep = BuildReport {
        project_root: "/tmp/demo".to_string(),
        version: Some("0.2.0".to_string()),
        checked_files: 3,
        formatted_files: Vec::new(),
        packaged: true,
        check_only: false,
        builder: None,
        artifacts: vec!["dist/demo-0.2.0-py3-none-any.whl".to_string()],
        duration_ms: 12,
        ruff_status: Some("passed".to_string()),
        basedpyright_status: Some("passed".to_string()),
        git_healed: Vec::new(),
        cohesion_hints: Vec::new(),
        git_remote_url: Some("https://github.com/eba/demo.git".to_string()),
        git_branch: Some("main".to_string()),
        git_release_state: Some("pushed".to_string()),
        git_commit_message: Some("Upgrade to 0.2.0".to_string()),
        git_status_lines: Vec::new(),
        git_commit_hash: Some("abc1234".to_string()),
        note: None,
    };
    let pushed_compact = format_build_compact(&pushed_rep);
    assert!(
        pushed_compact.contains("mode: git-pushed"),
        "expected mode: git-pushed, got:\n{pushed_compact}"
    );

    // 3. Complex PEP 604 / forward-ref string / `Annotated` / `CACHED_REPO or OrderRepo()` type resolution
    //    AND end-to-end non-ASCII absolute `/tmp/.../中/service.py:OrderRepo.repo_save` `-s`/`-r`/`-c`!
    let data_tmp = short_ipc_tempdir();
    seed_py_pack_dir(data_tmp.path());
    let proj_tmp = TempDir::new().unwrap();
    let proj_buf = proj_tmp.path().join("中");
    fs::create_dir_all(&proj_buf).unwrap();
    let proj = proj_buf.as_path();
    fs::write(
        proj.join("pyproject.toml"),
        "[project]\nname = \"type-demo\"\nversion = \"0.1.0\"\nrequires-python = \">=3.11\"\n",
    )
    .unwrap();
    fs::write(
        proj.join("service.py"),
        "\
import typing
from typing import Annotated, Final, Optional, Union
from auto_house import ah


class OrderItem:
    def item_touch(self) -> int:
        return 1


class OrderRepo:
    cached_items: Optional[tuple[OrderItem, int]] = None
    items_by_id: dict[str, OrderItem] = {}

    @property
    def items_prop(self) -> Optional[list[OrderItem]]:
        return None

    @property
    def item_map_prop(self) -> dict[str, OrderItem]:
        return {}

    def repo_save(self) -> int:
        if self.cached_items is not None:
            for c_it in self.cached_items:
                c_it.item_touch()
        for _, d_it in self.items_by_id.items():
            d_it.item_touch()
        return 2


MODULE_ITEMS: None | list[OrderItem] = None
ITEMS_BY_ID: dict[str, OrderItem] = {}
CACHED_REPO = None


def get_items() -> list[OrderItem]:
    return []


def get_item_map() -> dict[str, OrderItem]:
    return {}


def make_repo() -> Annotated[OrderRepo, ah(\"A | B, C\")]:
    return OrderRepo()


def run_order_flow(
    lead_none_repo: None | OrderRepo,
    fwd_str_repo: \"OrderRepo | None\",
    wrapped_union_repo: Final[OrderRepo | None],
    qual_opt_repo: typing.Optional[OrderRepo],
    primitive_meta: Annotated[int, ah(\"count | total, v1\")] = 0,
) -> int:
    items_lead_none: \"None | list[OrderItem]\" = []
    items_union_opt: Union[None, list[OrderItem]] = None
    items_tuple_opt: Optional[tuple[OrderItem, int]] = None
    built_repo = make_repo()
    fallback_repo = CACHED_REPO or OrderRepo()
    fallback_repo.repo_save()
    if lead_none_repo is not None:
        lead_none_repo.repo_save()
    if fwd_str_repo is not None:
        fwd_str_repo.repo_save()
    if wrapped_union_repo is not None:
        wrapped_union_repo.repo_save()
    if qual_opt_repo is not None:
        qual_opt_repo.repo_save()
    for m_it in MODULE_ITEMS or []:
        m_it.item_touch()
    for it in items_lead_none or []:
        it.item_touch()
    for u_it in items_union_opt or []:
        u_it.item_touch()
    if items_tuple_opt is not None:
        for t_it in items_tuple_opt:
            t_it.item_touch()
    for f_it in get_items():
        f_it.item_touch()
    for p_it in built_repo.items_prop or []:
        p_it.item_touch()
    for _, cm_it in get_item_map().items():
        cm_it.item_touch()
    for pv_it in built_repo.item_map_prop.values():
        pv_it.item_touch()
    picked_it = (ITEMS_BY_ID or {}).get(\"k\")
    if picked_it is not None:
        picked_it.item_touch()
    get_item_map()[\"k\"].item_touch()
    ITEMS_BY_ID[\"k\"].item_touch()
    return built_repo.repo_save() + primitive_meta
",
    )
    .unwrap();

    let ah_bin = env!("CARGO_BIN_EXE_ah");
    let abs_save_selector = format!("{}:OrderRepo.repo_save", proj.join("service.py").display());
    let see_abs = Command::new(ah_bin)
        .env("AH_DATA_DIR", data_tmp.path())
        .env("AH_RUNTIME_DIR", data_tmp.path())
        .args([
            "--no-daemon",
            "-s",
            &abs_save_selector,
            proj.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        see_abs.status.success(),
        "see_abs stderr: {}",
        String::from_utf8_lossy(&see_abs.stderr)
    );

    let refs_save = Command::new(ah_bin)
        .env("AH_DATA_DIR", data_tmp.path())
        .env("AH_RUNTIME_DIR", data_tmp.path())
        .args([
            "--no-daemon",
            "-r",
            &abs_save_selector,
            proj.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        refs_save.status.success(),
        "refs_save stderr: {}",
        String::from_utf8_lossy(&refs_save.stderr)
    );
    let refs_save_txt = String::from_utf8_lossy(&refs_save.stdout);
    assert!(
        refs_save_txt.contains("refs: 6"),
        "expected all 6 OrderRepo.repo_save call sites resolved:\n{refs_save_txt}"
    );

    let refs_touch = Command::new(ah_bin)
        .env("AH_DATA_DIR", data_tmp.path())
        .env("AH_RUNTIME_DIR", data_tmp.path())
        .args([
            "--no-daemon",
            "-r",
            "OrderItem.item_touch",
            proj.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(refs_touch.status.success());
    let refs_touch_txt = String::from_utf8_lossy(&refs_touch.stdout);
    assert!(
        refs_touch_txt.contains("refs: 13"),
        "expected all 13 collection/dict/return/chained OrderItem.item_touch call sites resolved:\n{refs_touch_txt}"
    );

    let tree_out = Command::new(ah_bin)
        .env("AH_DATA_DIR", data_tmp.path())
        .env("AH_RUNTIME_DIR", data_tmp.path())
        .args(["--no-daemon", "-t", proj.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(tree_out.status.success());
    let tree_txt = String::from_utf8_lossy(&tree_out.stdout);
    assert!(
        tree_txt.contains("OrderRepo.repo_save"),
        "expected OrderRepo.repo_save in call tree:\n{tree_txt}"
    );

    // 4. `ah -u staging` dirty-file protection without `--force` AND post-seal `ah -u staging` (`Defect 4`)
    let add_out = {
        use std::io::Write as _;
        use std::process::Stdio;
        let mut child = Command::new(ah_bin)
            .env("AH_DATA_DIR", data_tmp.path())
            .env("AH_RUNTIME_DIR", data_tmp.path())
            .args([
                "--no-daemon",
                "-c",
                "add",
                "service.py",
                proj.to_str().unwrap(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"def extra_stage_one() -> int:\n    return 11\n")
            .unwrap();
        child.wait_with_output().unwrap()
    };
    assert!(
        add_out.status.success(),
        "add_out stderr: {}",
        String::from_utf8_lossy(&add_out.stderr)
    );

    // Mutate `service.py` manually outside AutoHouse while `rounds` is still empty -> `ah -u staging` MUST abort without `--force`!
    let staged_src = fs::read_to_string(proj.join("service.py")).unwrap();
    fs::write(
        proj.join("service.py"),
        format!("{staged_src}\n# unrecorded manual tweak\n"),
    )
    .unwrap();
    let dirty_undo = Command::new(ah_bin)
        .env("AH_DATA_DIR", data_tmp.path())
        .env("AH_RUNTIME_DIR", data_tmp.path())
        .args(["--no-daemon", "-u", "staging"])
        .output()
        .unwrap();
    assert!(
        !dirty_undo.status.success(),
        "expected dirty staging undo without --force to abort"
    );
    assert!(
        String::from_utf8_lossy(&dirty_undo.stderr).contains("pass `--force` to overwrite"),
        "stderr: {}",
        String::from_utf8_lossy(&dirty_undo.stderr)
    );

    // Restore exact staged bytes, seal Round #1, stage a 2nd edit, and verify `ah -u staging` reverts ONLY staging while preserving Round #1!
    fs::write(proj.join("service.py"), &staged_src).unwrap();
    let seal_r1 = Command::new(ah_bin)
        .env("AH_DATA_DIR", data_tmp.path())
        .env("AH_RUNTIME_DIR", data_tmp.path())
        .env("AH_RUFF_BIN", "skip")
        .env("AH_BASEDPYRIGHT_BIN", "skip")
        .args(["--no-daemon", "-n", "seal r1"])
        .output()
        .unwrap();
    assert!(
        seal_r1.status.success(),
        "seal_r1 stderr: {}",
        String::from_utf8_lossy(&seal_r1.stderr)
    );

    let abs_add_selector = format!("{}:extra_stage_one", proj.join("service.py").display());
    let add_out2 = {
        use std::io::Write as _;
        use std::process::Stdio;
        let mut child = Command::new(ah_bin)
            .env("AH_DATA_DIR", data_tmp.path())
            .env("AH_RUNTIME_DIR", data_tmp.path())
            .args([
                "--no-daemon",
                "-c",
                "add",
                &abs_add_selector,
                proj.to_str().unwrap(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"def extra_stage_two() -> int:\n    return 22\n")
            .unwrap();
        child.wait_with_output().unwrap()
    };
    assert!(add_out2.status.success());
    assert!(
        fs::read_to_string(proj.join("service.py"))
            .unwrap()
            .contains("extra_stage_two")
    );

    let undo_staging_after_r1 = Command::new(ah_bin)
        .env("AH_DATA_DIR", data_tmp.path())
        .env("AH_RUNTIME_DIR", data_tmp.path())
        .args(["--no-daemon", "-u", "staging"])
        .output()
        .unwrap();
    assert!(
        undo_staging_after_r1.status.success(),
        "undo staging after sealed round failed: {}",
        String::from_utf8_lossy(&undo_staging_after_r1.stderr)
    );
    let after_revert = fs::read_to_string(proj.join("service.py")).unwrap();
    assert!(after_revert.contains("extra_stage_one"));
    assert!(!after_revert.contains("extra_stage_two"));

    // 5. Re-exported package alias prefilter soundness (`import pkg; pkg.public_flow(...)`) (`Pass #1 Defect #1`)
    fs::create_dir_all(proj.join("facade_pkg")).unwrap();
    fs::write(
        proj.join("facade_pkg").join("__init__.py"),
        "from service import extra_stage_one as public_stage_alias\n",
    )
    .unwrap();
    fs::write(
        proj.join("consumer_app.py"),
        "import facade_pkg\n\n\ndef invoke_via_reexport() -> int:\n    return facade_pkg.public_stage_alias()\n",
    )
    .unwrap();
    let refs_reexport = Command::new(ah_bin)
        .env("AH_DATA_DIR", data_tmp.path())
        .env("AH_RUNTIME_DIR", data_tmp.path())
        .args([
            "--no-daemon",
            "-r",
            "extra_stage_one",
            proj.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(refs_reexport.status.success());
    let refs_reexport_txt = String::from_utf8_lossy(&refs_reexport.stdout);
    assert!(
        refs_reexport_txt.contains("consumer_app.py")
            && refs_reexport_txt.contains("public_stage_alias()"),
        "expected downstream aliased package re-export caller in consumer_app.py:\n{refs_reexport_txt}"
    );

    // 6. Homebrew stable symlink preference + quote-aware `[project].authors` parsing (`Pass #1 Defects #2 & #3`)
    let fake_brew = proj_tmp.path().join("fake_homebrew");
    let cellar_bin = fake_brew.join("Cellar/auto-house/0.7.1/bin");
    let stable_bin = fake_brew.join("bin");
    fs::create_dir_all(&cellar_bin).unwrap();
    fs::create_dir_all(&stable_bin).unwrap();
    let cellar_ah = cellar_bin.join("ah");
    let stable_ah = stable_bin.join("ah");
    fs::write(&cellar_ah, b"stub").unwrap();
    fs::write(&stable_ah, b"stub").unwrap();
    assert_eq!(
        auto_house::lang::prefer_stable_exe_path(&cellar_ah, &cellar_ah),
        stable_ah
    );

    let author_proj = proj_tmp.path().join("author_quote_proj");
    fs::create_dir_all(&author_proj).unwrap();
    let bad_ctrl_init = Command::new(ah_bin)
        .env("AH_DATA_DIR", data_tmp.path())
        .env("AH_RUNTIME_DIR", data_tmp.path())
        .args([
            "--no-daemon",
            "-c",
            "init",
            author_proj.to_str().unwrap(),
            "--author-name",
            "Bad\nAuthor",
            "--author-email",
            "dev@example.com",
        ])
        .output()
        .unwrap();
    assert!(!bad_ctrl_init.status.success());

    let ok_complex_author = Command::new(ah_bin)
        .env("AH_DATA_DIR", data_tmp.path())
        .env("AH_RUNTIME_DIR", data_tmp.path())
        .args([
            "--no-daemon",
            "-c",
            "init",
            author_proj.to_str().unwrap(),
            "--author-name",
            "Doe, Jane [Bot] \"#1\"",
            "--author-email",
            "jane@example.com",
        ])
        .output()
        .unwrap();
    assert!(
        ok_complex_author.status.success(),
        "complex author init failed: {}",
        String::from_utf8_lossy(&ok_complex_author.stderr)
    );
    assert_eq!(
        auto_house::tidy::extract_pyproject_first_author(&author_proj),
        Some((
            "Doe, Jane [Bot] \"#1\"".to_string(),
            "jane@example.com".to_string()
        ))
    );

    // 7. Pass #2 Audit Fixes:
    //    - SemVer strictly-newer guard prevents accidental downgrade on `ah --upgrade` (`Defect #2`)
    //    - `ah -s` merges `@property` + `@*.setter` and `@overload` definitions without `"Ambiguous target"` (`Defect #1`)
    //    - `Literal["OrderItem"]`, `"Literal['OrderItem'] | None"`, and `b"OrderItem"` emit 0 false-positive `[type]` hits (`Defect #3`)
    assert!(auto_house::dist::is_semver_strictly_newer("0.7.2", "0.7.1"));
    assert!(!auto_house::dist::is_semver_strictly_newer(
        "0.7.1", "0.7.1"
    ));
    assert!(!auto_house::dist::is_semver_strictly_newer(
        "0.7.0", "0.7.1"
    ));
    assert!(!auto_house::dist::is_semver_strictly_newer(
        "0.7.1-rc1",
        "0.7.1"
    ));
    assert!(auto_house::dist::is_semver_strictly_newer(
        "0.7.1",
        "0.7.1-rc1"
    ));

    fs::write(
        proj.join("prop_overload.py"),
        "\
from typing import Literal, overload


class UniqueTagTarget:
    pass


class PropHolder:
    def __init__(self) -> None:
        self._label = \"x\"

    @property
    def label(self) -> str:
        return self._label

    @label.setter
    def label(self, val: str) -> None:
        self._label = val


@overload
def parse_tag(raw: str) -> str: ...


@overload
def parse_tag(raw: int) -> int: ...


def parse_tag(raw: str | int) -> str | int:
    return raw


def check_literals(
    mode_a: Literal[\"UniqueTagTarget\", \"extra_stage_one\"],
    mode_b: \"Literal['UniqueTagTarget'] | None\" = None,
    raw_bytes: b\"UniqueTagTarget\" = b\"\",  # noqa: F821
) -> None:
    _ = (mode_a, mode_b, raw_bytes)
",
    )
    .unwrap();

    let see_prop = Command::new(ah_bin)
        .env("AH_DATA_DIR", data_tmp.path())
        .env("AH_RUNTIME_DIR", data_tmp.path())
        .args([
            "--no-daemon",
            "-sa",
            "PropHolder.label",
            proj.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        see_prop.status.success(),
        "ah -sa PropHolder.label failed with ambiguity: {}",
        String::from_utf8_lossy(&see_prop.stderr)
    );
    let see_prop_txt = String::from_utf8_lossy(&see_prop.stdout);
    assert!(see_prop_txt.contains("@property") && see_prop_txt.contains("@label.setter"));

    let see_ov = Command::new(ah_bin)
        .env("AH_DATA_DIR", data_tmp.path())
        .env("AH_RUNTIME_DIR", data_tmp.path())
        .args(["--no-daemon", "-s", "parse_tag", proj.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        see_ov.status.success(),
        "ah -s parse_tag failed with ambiguity: {}",
        String::from_utf8_lossy(&see_ov.stderr)
    );

    let refs_lit = Command::new(ah_bin)
        .env("AH_DATA_DIR", data_tmp.path())
        .env("AH_RUNTIME_DIR", data_tmp.path())
        .args([
            "--no-daemon",
            "-r",
            "UniqueTagTarget",
            proj.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(refs_lit.status.success());
    let refs_lit_txt = String::from_utf8_lossy(&refs_lit.stdout);
    assert!(
        refs_lit_txt.contains("refs: 0"),
        "Literal string values and bytes literals must emit 0 false-positive [type] refs:\n{refs_lit_txt}"
    );

    // 8. MCP UI `purge_plugin` notice & MCP full `ah_purge(confirm: true)` response-flush + self-exit (releasing Windows exe lock)
    {
        use std::io::{BufRead, BufReader, Write as _};
        use std::process::Stdio;

        let mcp_sb_home = short_ipc_tempdir();
        let mcp_sb_ah_dir = mcp_sb_home.path().join(".autohouse/bin");
        fs::create_dir_all(&mcp_sb_ah_dir).unwrap();
        let exe_name = if cfg!(windows) { "ah.exe" } else { "ah" };
        let copied_mcp_ah = mcp_sb_ah_dir.join(exe_name);
        fs::copy(ah_bin, &copied_mcp_ah).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&copied_mcp_ah).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&copied_mcp_ah, perms).unwrap();
        }

        let _ = Command::new(&copied_mcp_ah)
            .env("HOME", mcp_sb_home.path())
            .env_remove("AH_HOME")
            .env_remove("AH_RUNTIME_DIR")
            .env_remove("AH_DATA_DIR")
            .args(["-p", "antigravity"])
            .output()
            .unwrap();

        let mut mcp_child = Command::new(&copied_mcp_ah)
            .arg("--mcp")
            .env("HOME", mcp_sb_home.path())
            .env_remove("AH_HOME")
            .env_remove("AH_RUNTIME_DIR")
            .env_remove("AH_DATA_DIR")
            .env("AH_SKIP_PYTHON_PIP", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut child_in = mcp_child.stdin.take().unwrap();
        let mut child_out = BufReader::new(mcp_child.stdout.take().unwrap());

        let mut send_rpc = |req: serde_json::Value| -> serde_json::Value {
            writeln!(child_in, "{}", serde_json::to_string(&req).unwrap()).unwrap();
            child_in.flush().unwrap();
            let mut line = String::new();
            child_out.read_line(&mut line).unwrap();
            serde_json::from_str(&line).unwrap()
        };

        let p_notice_resp = send_rpc(serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "ah_app_manage",
                "arguments": { "action": "purge_plugin", "target": "antigravity" }
            }
        }));
        let manage_notice = p_notice_resp["result"]["structuredContent"]["flash_notice"]
            .as_str()
            .unwrap_or("");
        assert!(
            manage_notice.contains("restart or refresh Antigravity plugins")
                && manage_notice.contains("click INSTALL to restore now"),
            "manage_notice: {manage_notice}"
        );
        assert_editorial_paren_spacing("purge_plugin notice", manage_notice, false);

        // Full self-destruct via MCP while keeping `child_in` (`stdin`) open: server MUST flush response AND exit on its own!
        let full_purge_resp = send_rpc(serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "ah_purge",
                "arguments": { "confirm": true }
            }
        }));
        assert_eq!(
            full_purge_resp["result"]["structuredContent"]["scope"],
            "full"
        );
        let exit_st = mcp_child.wait().unwrap();
        assert!(
            exit_st.success(),
            "MCP server must exit cleanly after full ah_purge"
        );
        #[cfg(windows)]
        {
            let deadline = std::time::Instant::now() + Duration::from_secs(4);
            while copied_mcp_ah.exists() && std::time::Instant::now() < deadline {
                thread::sleep(Duration::from_millis(50));
            }
        }
        assert!(
            !copied_mcp_ah.exists(),
            "copied ah binary must be self-deleted"
        );
        drop(child_in);
    }
}

#[test]
fn test_ah_global_goal_sweep_mcp_hooks_and_non_unlocking_final_gate() {
    use std::io::{BufRead, BufReader, Write as _};
    use std::process::Stdio;

    let ah_bin = env!("CARGO_BIN_EXE_ah");
    let home_tmp = short_ipc_tempdir();
    let proj_tmp = TempDir::new().unwrap();
    fs::write(
        proj_tmp.path().join("alpha.txt"),
        "uses hatch and maturin\n",
    )
    .unwrap();
    fs::write(proj_tmp.path().join("beta.txt"), "uses uv and poetry\n").unwrap();

    // 1. Start `-f` (`ah -f`) on File 1 of 2 so `-n` and `-b` become HARD-LOCKED (`1/2` files, `is_last_file: false`)
    let f1 = Command::new(ah_bin)
        .env("AH_HOME", home_tmp.path())
        .arg("-f")
        .arg(proj_tmp.path())
        .arg("-j")
        .output()
        .unwrap();
    assert!(f1.status.success());
    let f1_json: serde_json::Value = serde_json::from_slice(&f1.stdout).unwrap();
    assert_eq!(f1_json["is_last_file"], false);
    assert_eq!(f1_json["gate_status"], "locked_in_progress");

    // 2. Launch `ah --mcp` and verify `ah_global` requires `goal` on Step 1, streams File 1..2 to `is_last_file: true`,
    //    serves `ui://auto-house/global.html`, exposes `ah_global` in `prompts/list` + `prompts/get`,
    //    and NEVER unlocks the active `-f` gate on `-n` or `-b`!
    let mut mcp = Command::new(ah_bin)
        .arg("--mcp")
        .env("AH_HOME", home_tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut mcp_in = mcp.stdin.take().unwrap();
    let mut mcp_out = BufReader::new(mcp.stdout.take().unwrap());
    let mut rpc = |req: serde_json::Value| -> serde_json::Value {
        writeln!(mcp_in, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        mcp_in.flush().unwrap();
        let mut line = String::new();
        mcp_out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };

    let missing_goal = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "ah_global",
            "arguments": { "project_path": proj_tmp.path() }
        }
    }));
    assert_eq!(
        missing_goal["result"]["isError"], false,
        "Inline MCP App tools must return isError:false + structuredContent.ui_error so Antigravity iframe never hangs on RUNNING!"
    );
    assert_eq!(
        missing_goal["result"]["structuredContent"]["ui_kind"],
        serde_json::json!("global")
    );
    assert!(
        missing_goal["result"]["structuredContent"]["ui_error"]
            .as_str()
            .unwrap_or("")
            .contains("Missing `goal`")
    );
    assert!(
        missing_goal["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("Missing `goal`")
    );

    let g1 = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "ah_global",
            "arguments": {
                "project_path": proj_tmp.path(),
                "goal": "Extract all referenced build tools"
            }
        }
    }));
    assert_eq!(g1["result"]["isError"], false);
    assert_eq!(
        g1["result"]["structuredContent"]["ui_kind"],
        serde_json::json!("global")
    );
    assert_eq!(g1["result"]["structuredContent"]["is_last_file"], false);
    assert_eq!(
        g1["result"]["structuredContent"]["goal"],
        "Extract all referenced build tools"
    );
    assert_editorial_paren_spacing(
        "ah_global step 1 compact",
        g1["result"]["content"][0]["text"].as_str().unwrap(),
        true,
    );

    // Step 2 inherits `goal` automatically and completes `is_last_file: true`
    let g2 = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "ah_global",
            "arguments": { "project_path": proj_tmp.path() }
        }
    }));
    assert_eq!(g2["result"]["isError"], false);
    assert_eq!(g2["result"]["structuredContent"]["is_last_file"], true);
    assert_eq!(
        g2["result"]["structuredContent"]["sweep_status"],
        "completed"
    );

    let ui_res = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "resources/read",
        "params": { "uri": "ui://auto-house/global.html" }
    }));
    let ui_html = ui_res["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(ui_html.contains("window.__AH_VIEW_KIND__ = \"global\";"));

    let prompt_get = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "prompts/get",
        "params": {
            "name": "ah_global",
            "arguments": {
                "project_path": proj_tmp.path(),
                "goal": "List every open-source tool"
            }
        }
    }));
    assert!(
        prompt_get["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("List every open-source tool")
    );

    // CRITICAL: Completing `ah_global` to `is_last_file: true` MUST NOT unlock `-n` while `-f` is still locked!
    let end_blocked = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 6,
        "method": "tools/call",
        "params": {
            "name": "ah_end",
            "arguments": {}
        }
    }));
    assert_eq!(
        end_blocked["result"]["isError"], true,
        "ah_global completion must NEVER unlock an active ah_final (-f) lock on -n!"
    );

    let _ = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/call",
        "params": {
            "name": "ah_daemon",
            "arguments": { "action": "stop" }
        }
    }));
    drop(mcp_in);
    let _ = mcp.wait();

    // 3. Verify Antigravity hooks:
    //    - Main Conversation direct `ah_global` call is DENIED;
    //    - `invoke_subagent` with `@ah_global:<path>|<goal>` preserves `<goal>` verbatim ( never overwritten into generic bug audit! );
    //    - Main Conversation `Stop` on a clean project ( with only `ah_global` active ) is ALLOWED ( `ah_global` never locks Main `Stop` / `-n` / `-b` ).
    let clean_proj = TempDir::new().unwrap();
    fs::write(clean_proj.path().join("only.txt"), "hello\n").unwrap();

    let run_hook = |event: &str, payload: serde_json::Value| -> serde_json::Value {
        let mut child = Command::new(ah_bin)
            .env("AH_HOME", home_tmp.path())
            .args(["--hook", event])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(serde_json::to_string(&payload).unwrap().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        serde_json::from_slice(&out.stdout).unwrap()
    };

    let main_direct = run_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-main-glb",
            "isSubagent": false,
            "toolCall": {
                "name": "call_mcp_tool",
                "args": {
                    "ServerName": "auto-house_ah",
                    "ToolName": "ah_global",
                    "Arguments": {
                        "project_path": clean_proj.path(),
                        "goal": "Find OSS tools"
                    }
                }
            }
        }),
    );
    assert_eq!(main_direct["decision"], "deny");

    let sentinel = format!(
        "@ah_global:{}|Inventory every open-source build tool",
        clean_proj.path().display()
    );
    let sub_intercept = run_hook(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-main-glb",
            "isSubagent": false,
            "toolCall": {
                "name": "invoke_subagent",
                "args": {
                    "TypeName": "self",
                    "Role": "OSS Global Sweeper",
                    "Prompt": sentinel
                }
            }
        }),
    );
    assert_eq!(sub_intercept["decision"], "allow");
    let expanded_p = sub_intercept["overwrite"]["Prompt"].as_str().unwrap();
    assert!(
        expanded_p.contains("Inventory every open-source build tool"),
        "ah_global must preserve the exact target goal verbatim: {expanded_p}"
    );

    let main_stop = run_hook(
        "stop",
        serde_json::json!({
            "conversationId": "conv-main-glb",
            "isSubagent": false,
            "hookEventName": "Stop",
            "fullyIdle": true,
            "terminationReason": "NO_TOOL_CALL"
        }),
    );
    assert_eq!(
        main_stop["decision"], "allow",
        "ah_global must never lock Main Conversation Stop!"
    );
}

#[test]
fn test_audit_hardening_detached_head_dynamic_version_pep695_and_per_file_cache() {
    // 1. SemVer 2.0.0 §11 numeric-aware pre-release ordering
    assert!(auto_house::dist::is_semver_strictly_newer(
        "0.7.2-rc.10",
        "0.7.2-rc.2"
    ));
    assert!(!auto_house::dist::is_semver_strictly_newer(
        "0.7.2-rc.2",
        "0.7.2-rc.10"
    ));
    assert!(auto_house::dist::is_semver_strictly_newer(
        "0.7.2",
        "0.7.2-rc.10"
    ));
    assert!(auto_house::dist::is_semver_strictly_newer(
        "0.7.2-rc.1.1",
        "0.7.2-rc.1"
    ));

    // 2. Multi-line `dynamic = [\n  "version",\n]` + dynamic `HEAD` `__version__` check + detached `HEAD` guard
    let git_proj = TempDir::new().unwrap();
    let pkg_dir = git_proj.path().join("demo_pkg");
    fs::create_dir_all(&pkg_dir).unwrap();
    fs::write(
        git_proj.path().join("pyproject.toml"),
        r#"[build-system]
requires = ["setuptools>=61"]
build-backend = "setuptools.build_meta"

[project]
name = "demo-pkg"
dynamic = [
    "readme",
    "version", # PEP 621 multi-line dynamic version
]
"#,
    )
    .unwrap();
    fs::write(
        pkg_dir.join("__init__.py"),
        "__version__ = \"0.2.0\"\n\n\ndef greet() -> str:\n    return \"hi\"\n",
    )
    .unwrap();

    assert_eq!(
        auto_house::tidy::read_project_version(git_proj.path()).as_deref(),
        Some("0.2.0")
    );

    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(git_proj.path())
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&["init", "-b", "main"]);
    run_git(&["config", "user.name", "Tester"]);
    run_git(&["config", "user.email", "tester@example.com"]);
    run_git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/example/demo-pkg.git",
    ]);
    run_git(&["add", "-A"]);
    run_git(&["commit", "-m", "Initial 0.2.0"]);

    let ah_bin = env!("CARGO_BIN_EXE_ah");
    let iso_home = short_ipc_tempdir();
    seed_py_pack_dir(iso_home.path());

    // Modify code without bumping `__version__ = "0.2.0"` -> `ah -b` must reject unbumped dynamic version!
    fs::write(
        pkg_dir.join("__init__.py"),
        "__version__ = \"0.2.0\"\n\n\ndef greet() -> str:\n    return \"hello\"\n",
    )
    .unwrap();
    let unbumped_out = Command::new(ah_bin)
        .env("AH_HOME", iso_home.path())
        .env("AH_OFFLINE", "1")
        .args(["-b", git_proj.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!unbumped_out.status.success());
    let unbumped_err = String::from_utf8_lossy(&unbumped_out.stderr);
    assert!(
        unbumped_err.contains("has not been incremented since Git HEAD"),
        "unexpected error: {unbumped_err}"
    );

    // Bump `__version__ = "0.3.0"`, detach HEAD, and confirm `ah -b` rejects detached HEAD before `git add`!
    fs::write(
        pkg_dir.join("__init__.py"),
        "__version__ = \"0.3.0\"\n\n\ndef greet() -> str:\n    return \"hello\"\n",
    )
    .unwrap();
    run_git(&["checkout", "--detach", "HEAD"]);
    let detached_out = Command::new(ah_bin)
        .env("AH_HOME", iso_home.path())
        .env("AH_OFFLINE", "1")
        .args(["-b", git_proj.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!detached_out.status.success());
    let detached_err = String::from_utf8_lossy(&detached_out.stderr);
    assert!(
        detached_err.contains("Detached Git HEAD detected"),
        "unexpected error: {detached_err}"
    );
    let cache = Mutex::new(MemoryCache::new(64));

    // 3. PEP 695 bounded `[T: Bound]`, variadic `[*Ts, **P]`, generic class superclass `class Sub[T](Base[T]):`,
    //    and generic `type Alias[T: Bound] = list[T]` shadowing vs true outer references
    let pep695_proj = TempDir::new().unwrap();
    fs::write(
        pep695_proj.path().join("pyproject.toml"),
        "[project]\nname = \"pep695-demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        pep695_proj.path().join("generics.py"),
        r#"class T:
    pass


class Base[U]:
    pass


class BoundedOnly[T: Base[float]]:
    item: T


class Sub[T](Base[T]):
    value: T


def transform[T: Base[str], *Ts, **P](item: T) -> T:
    return item


type Bucket[T: Base[bytes]] = list[T]
"#,
    )
    .unwrap();
    let (scan, parsed_map) =
        auto_house::scanner::scan_project_with_parsed(pep695_proj.path(), &cache).unwrap();
    let t_refs =
        auto_house::refs::build_refs_report(&scan, &parsed_map, &["T".to_string()]).unwrap();
    assert_eq!(
        t_refs.summary.total_refs, 0,
        "PEP 695 type parameters named `T` in class/def/type-alias must shadow outer `class T`: {:?}",
        t_refs.targets
    );
    let base_refs =
        auto_house::refs::build_refs_report(&scan, &parsed_map, &["Base".to_string()]).unwrap();
    assert_eq!(
        base_refs.summary.total_refs, 4,
        "All 4 true outer `Base` references ( 3 PEP 695 bounds + 1 superclass `Base[T]` ) must be captured: {:?}",
        base_refs.targets
    );

    // 4. Per-file cache invalidation on `ah -c edit` ( retains untouched sibling ASTs in MemoryCache )
    let cache_proj = TempDir::new().unwrap();
    fs::write(
        cache_proj.path().join("pyproject.toml"),
        "[project]\nname = \"cache-demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        cache_proj.path().join("a.py"),
        "def alpha() -> int:\n    return 1\n",
    )
    .unwrap();
    fs::write(
        cache_proj.path().join("b.py"),
        "def beta() -> int:\n    return 2\n",
    )
    .unwrap();
    fs::write(
        cache_proj.path().join("c.py"),
        "def gamma() -> int:\n    return 3\n",
    )
    .unwrap();

    let first_e = Command::new(ah_bin)
        .env("AH_HOME", iso_home.path())
        .args(["-e", cache_proj.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(first_e.status.success());
    let first_stdout = String::from_utf8_lossy(&first_e.stdout);
    assert!(
        first_stdout.contains("cache: 0hit/3miss"),
        "unexpected first scan output: {first_stdout}"
    );

    let mut edit_child = Command::new(ah_bin)
        .env("AH_HOME", iso_home.path())
        .args([
            "-c",
            "edit",
            "alpha",
            cache_proj.path().to_str().unwrap(),
            "--lines",
            "2-2",
            "--head",
            "return 1",
            "--tail",
            "return 1",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        edit_child
            .stdin
            .take()
            .unwrap()
            .write_all(b"    return 10\n")
            .unwrap();
    }
    let edit_out = edit_child.wait_with_output().unwrap();
    assert!(
        edit_out.status.success(),
        "ah -c edit failed: {}",
        String::from_utf8_lossy(&edit_out.stderr)
    );

    let second_e = Command::new(ah_bin)
        .env("AH_HOME", iso_home.path())
        .args(["-e", cache_proj.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(second_e.status.success());
    let second_stdout = String::from_utf8_lossy(&second_e.stdout);
    assert!(
        second_stdout.contains("cache: 2hit/1miss"),
        "Editing `a.py` must preserve cached ASTs for `b.py` and `c.py`: {second_stdout}"
    );

    let _ = Command::new(ah_bin)
        .env("AH_HOME", iso_home.path())
        .arg("--stop")
        .output();
}

#[test]
fn test_state_lock_concurrency_oss_svg_fills_and_python_readme_contract() {
    let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));

    // 1. Every OSS tile SVG under `docs/assets/oss/*.svg` must declare explicit high-contrast fill/stroke (no default black `#000000` on `#1a1a1a`).
    let oss_dir = repo_root.join("docs/assets/oss");
    let mut svg_count = 0usize;
    for entry in fs::read_dir(&oss_dir).unwrap() {
        let p = entry.unwrap().path();
        if p.extension().and_then(|s| s.to_str()) != Some("svg") {
            continue;
        }
        svg_count += 1;
        let raw = fs::read_to_string(&p).unwrap();
        let after_bg = raw
            .split_once("stroke=\"#2e2e2e\" stroke-width=\"1\"/>")
            .map(|(_, rest)| rest)
            .unwrap_or(&raw);
        let before_label = after_bg
            .rsplit_once("<text ")
            .map(|(body, _)| body)
            .unwrap_or(after_bg);
        assert!(
            before_label.contains("fill=\"")
                || before_label.contains("stroke=\"")
                || before_label.contains("fill:")
                || before_label.contains("stroke:")
                || before_label.contains("<image "),
            "OSS logo `{}` lacks explicit fill/stroke/image and would render invisible black on `#1a1a1a`",
            p.display()
        );
    }
    assert!(svg_count >= 78, "expected >= 78 OSS SVGs, got {svg_count}");

    // 2. `python/pyproject.toml` must declare `readme = "README.md"` and `python/README.md` must exist for PyPI metadata.
    let py_toml = fs::read_to_string(repo_root.join("python/pyproject.toml")).unwrap();
    assert!(
        py_toml.contains("readme = \"README.md\""),
        "python/pyproject.toml missing `readme = \"README.md\"`"
    );
    let py_readme = fs::read_to_string(repo_root.join("python/README.md")).unwrap();
    assert!(py_readme.contains("from auto_house import ah"));

    // 3. Cross-process concurrent read-modify-write lock test on `staging/active.json` and `final_audits.json`.
    let ah_bin = env!("CARGO_BIN_EXE_ah");
    let iso_home = tempfile::tempdir().unwrap();
    seed_py_pack_dir(iso_home.path());
    let proj = tempfile::tempdir().unwrap();
    fs::write(
        proj.path().join("pyproject.toml"),
        "[project]\nname = \"conc-demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();

    let mut children = Vec::new();
    for idx in 0..8usize {
        let mut child = Command::new(ah_bin)
            .env("AH_HOME", iso_home.path())
            .args([
                "--no-daemon",
                "-c",
                "script",
                &format!("mod_{idx}.py"),
                proj.path().to_str().unwrap(),
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        {
            use std::io::Write;
            let body = format!("def fn_{idx}() -> int:\n    return {idx}\n");
            child
                .stdin
                .take()
                .unwrap()
                .write_all(body.as_bytes())
                .unwrap();
        }
        children.push(child);
    }
    for ch in children {
        let out = ch.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "concurrent `ah -c script` failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let undo_list = Command::new(ah_bin)
        .env("AH_HOME", iso_home.path())
        .args(["--no-daemon", "-u", "-j"])
        .output()
        .unwrap();
    assert!(undo_list.status.success());
    let undo_json: serde_json::Value = serde_json::from_slice(&undo_list.stdout).unwrap();
    assert_eq!(
        undo_json["pending_staged_files"], 8,
        "all 8 concurrent `ah -c script` mutations must survive without lost updates: {undo_json}"
    );

    // Concurrent `ah --no-daemon -f` steps must serialize cursor advancement cleanly without corrupting `final_audits.json`.
    let mut final_children = Vec::new();
    for _ in 0..4usize {
        final_children.push(
            Command::new(ah_bin)
                .env("AH_HOME", iso_home.path())
                .args(["--no-daemon", "-f", proj.path().to_str().unwrap(), "-j"])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap(),
        );
    }
    let mut seen_steps = std::collections::BTreeSet::new();
    for ch in final_children {
        let out = ch.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "concurrent `ah -f` failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rep: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        seen_steps.insert(rep["completed_steps"].as_u64().unwrap());
    }
    assert_eq!(
        seen_steps.len(),
        4,
        "4 concurrent `ah -f` steps on a 9-file project must advance monotonically to 4 distinct steps: {seen_steps:?}"
    );

    // 4. Cross-artifact version parity contract across Rust crate, Homebrew formula, Python pack, UI, and changelogs.
    let pkg_ver = env!("CARGO_PKG_VERSION");
    assert_eq!(auto_house::python::PYTHON_PACK_VERSION, pkg_ver);
    assert!(
        py_toml.contains(&format!("version = \"{pkg_ver}\"")),
        "python/pyproject.toml version mismatch with {pkg_ver}"
    );
    let py_init = fs::read_to_string(repo_root.join("python/src/auto_house/__init__.py")).unwrap();
    assert!(
        py_init.contains(&format!("__version__: Final[str] = \"{pkg_ver}\"")),
        "python __init__.py __version__ mismatch with {pkg_ver}"
    );
    let formula = fs::read_to_string(repo_root.join("Formula/auto-house.rb")).unwrap();
    assert!(
        formula.contains(&format!("version \"{pkg_ver}\"")),
        "Formula/auto-house.rb version mismatch with {pkg_ver}"
    );
    let docs_ver = fs::read_to_string(repo_root.join("docs/VERSION.md")).unwrap();
    assert!(
        docs_ver.contains(&format!("## v{pkg_ver} ( Current )")),
        "docs/VERSION.md missing current header for v{pkg_ver}"
    );
    let py_ver_md = fs::read_to_string(repo_root.join("python/VERSION.md")).unwrap();
    assert!(
        py_ver_md.contains(&format!("## {pkg_ver}")),
        "python/VERSION.md missing header for {pkg_ver}"
    );
    let mcp_html = fs::read_to_string(repo_root.join("src/assets/mcp_app.html")).unwrap();
    assert!(
        mcp_html.contains(&format!("version: \"{pkg_ver}\"")),
        "mcp_app.html fallback version mismatch with {pkg_ver}"
    );

    // 5. `Stop` hook turn-retirement regression: after Turn 1 seals `@ah_round` and emits `<agent-embed>` (Stop -> allow),
    // a subsequent pure Q&A Turn 2 (even if `PreInvocation` ran before `transcript.jsonl` flushed the new `USER_INPUT`)
    // must NOT inherit Turn 1's `round_widget_path` or fire a bogus `<agent-embed>` reminder!
    let stop_proj = tempfile::tempdir().unwrap();
    fs::write(
        stop_proj.path().join("pyproject.toml"),
        "[project]\nname = \"stop-retire-demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let mut create_py = Command::new(ah_bin)
        .env("AH_HOME", iso_home.path())
        .args([
            "--no-daemon",
            "-c",
            "script",
            "app.py",
            stop_proj.path().to_str().unwrap(),
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        create_py
            .stdin
            .take()
            .unwrap()
            .write_all(b"def app_ping() -> int:\n    return 1\n")
            .unwrap();
    }
    assert!(create_py.wait_with_output().unwrap().status.success());

    let brain_dir = iso_home.path().join("brain").join("conv-stop-retire");
    let logs_dir = brain_dir.join(".system_generated").join("logs");
    fs::create_dir_all(&logs_dir).unwrap();
    let transcript_path = logs_dir.join("transcript.jsonl");
    let widget_path = brain_dir.join("ah_round_1.html");

    let run_hook_json = |hook_name: &str, payload: serde_json::Value| -> serde_json::Value {
        let mut child = Command::new(ah_bin)
            .env("AH_HOME", iso_home.path())
            .env("PLUGIN_DATA", iso_home.path().join("plugin_data"))
            .args(["--hook", hook_name])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        {
            use std::io::Write;
            child
                .stdin
                .take()
                .unwrap()
                .write_all(serde_json::to_vec(&payload).unwrap().as_slice())
                .unwrap();
        }
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "hook `{hook_name}` failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };

    fs::write(
        &transcript_path,
        "{\"type\":\"USER_INPUT\",\"step_index\":1,\"created_at\":\"2026-12-30T03:00:00Z\"}\n",
    )
    .unwrap();
    let _ = run_hook_json(
        "pre-invocation",
        serde_json::json!({
            "conversationId": "conv-stop-retire",
            "invocationNum": 0,
            "transcriptPath": transcript_path
        }),
    );
    let _ = run_hook_json(
        "post-tool-use",
        serde_json::json!({
            "conversationId": "conv-stop-retire",
            "transcriptPath": transcript_path,
            "toolCall": {
                "name": "ah_elements",
                "args": { "project_path": stop_proj.path() }
            }
        }),
    );
    let _ = run_hook_json(
        "post-tool-use",
        serde_json::json!({
            "conversationId": "conv-stop-retire",
            "transcriptPath": transcript_path,
            "toolCall": {
                "name": "ah_tree",
                "args": { "project_path": stop_proj.path() }
            }
        }),
    );
    let _ = run_hook_json(
        "post-tool-use",
        serde_json::json!({
            "conversationId": "conv-stop-retire",
            "transcriptPath": transcript_path,
            "toolCall": {
                "name": "ah_change",
                "args": {
                    "action": "script",
                    "target": "app.py",
                    "project_path": stop_proj.path()
                }
            }
        }),
    );
    let pre_round = run_hook_json(
        "pre-tool-use",
        serde_json::json!({
            "conversationId": "conv-stop-retire",
            "transcriptPath": transcript_path,
            "toolCall": {
                "name": "write_file",
                "args": {
                    "Path": widget_path,
                    "Content": "@ah_round",
                    "Overwrite": true
                }
            }
        }),
    );
    assert_eq!(pre_round["decision"], "allow");
    let embed_line = format!(
        "{{\"type\":\"PLANNER_RESPONSE\",\"content\":\"Done.\\n\\n<agent-embed src=\\\"file:///{}\\\"></agent-embed>\"}}\n",
        widget_path.to_string_lossy().trim_start_matches('/')
    );
    fs::write(
        &transcript_path,
        format!(
            "{{\"type\":\"USER_INPUT\",\"step_index\":1,\"created_at\":\"2026-12-30T03:00:00Z\"}}\n{embed_line}"
        ),
    )
    .unwrap();
    let stop_turn1 = run_hook_json(
        "stop",
        serde_json::json!({
            "hookEventName": "Stop",
            "fullyIdle": true,
            "conversationId": "conv-stop-retire",
            "terminationReason": "NO_TOOL_CALL",
            "continuationActive": false,
            "artifactDirectoryPath": brain_dir,
            "transcriptPath": transcript_path
        }),
    );
    assert_eq!(stop_turn1["decision"], "allow");

    // Turn 2: pure Q&A reply WITHOUT `pre-invocation` seeing the new `USER_INPUT` early and WITHOUT `<agent-embed>`:
    fs::write(
        &transcript_path,
        format!(
            "{{\"type\":\"USER_INPUT\",\"step_index\":1,\"created_at\":\"2026-12-30T03:00:00Z\"}}\n{embed_line}{{\"type\":\"USER_INPUT\",\"step_index\":5,\"created_at\":\"2026-12-30T03:05:00Z\"}}\n{{\"type\":\"PLANNER_RESPONSE\",\"content\":\"Version is 0.7.2.\"}}\n"
        ),
    )
    .unwrap();
    let stop_turn2 = run_hook_json(
        "stop",
        serde_json::json!({
            "hookEventName": "Stop",
            "fullyIdle": true,
            "conversationId": "conv-stop-retire",
            "terminationReason": "NO_TOOL_CALL",
            "continuationActive": false,
            "artifactDirectoryPath": brain_dir,
            "transcriptPath": transcript_path
        }),
    );
    assert_eq!(
        stop_turn2["decision"], "allow",
        "Pure Q&A Turn 2 must NOT inherit Turn 1's retired `round_widget_path`: {stop_turn2}"
    );

    // 6. `extract_dunder_version` identifier-boundary & forward-annotation resilience + Windows build/TLS contracts.
    assert_eq!(
        auto_house::tidy::extract_dunder_version(
            "__version__schema = \"v2\"\n__version__: str\nif __version__ == \"0.0.0\":\n    pass\n__version__ = \"1.2.3\"\n"
        ),
        Some("1.2.3".to_string())
    );
    assert_eq!(
        auto_house::tidy::extract_dunder_version("__version__: Final[str] = '0.7.2'\n"),
        Some("0.7.2".to_string())
    );
    assert_eq!(
        auto_house::tidy::extract_dunder_version("__version__schema = \"v2\"\n"),
        None
    );
    let root_cargo_toml = fs::read_to_string(repo_root.join("Cargo.toml")).unwrap();
    assert!(
        !root_cargo_toml.contains("split-debuginfo = \"unpacked\""),
        "Cargo.toml must not set unconditional `split-debuginfo = \"unpacked\"` (unsupported on Windows MSVC/GNU)"
    );
    let install_ps1 = fs::read_to_string(repo_root.join("scripts/install.ps1")).unwrap();
    assert!(
        install_ps1.contains("SecurityProtocolType]::Tls12"),
        "scripts/install.ps1 must enable TLS 1.2 for Windows PowerShell 5.1"
    );
}

#[test]
fn test_stat_fast_path_callgraph_cache_and_two_tier_ah_annotations() {
    use auto_house::cache::FileStatStamp;
    use auto_house::daemon::execute_tree_local;
    use auto_house::parser::parse_python_source;
    use std::time::{Duration, SystemTime};

    // 1. Tier-1 `.whl` O(1) AST Direct Fast Path (`from auto_house import ah`):
    //    Extracts `@ah("...")` & `Annotated[T, ah("...")]` directly and skips `# @ah:` comment scanning.
    let tier1_src = "\
from typing import Annotated
from auto_house import ah

ah(\"Tier-1 runtime wheel module\")

LIMIT: Annotated[int, ah(\"Tier-1 limit\")] = 10  # @ah: Ignored comment in Tier-1

# @ah: Ignored comment on Tier-1 function
def plain_helper(x: int) -> int:
    return x + 1

@ah(\"Tier-1 decorated function\")
def fast_entry(x: int) -> int:
    return plain_helper(x)
";
    let p1 = parse_python_source(tier1_src).unwrap();
    assert_eq!(p1.docstring.as_deref(), Some("Tier-1 runtime wheel module"));
    assert_eq!(p1.variables[0].comment.as_deref(), Some("Tier-1 limit"));
    assert_eq!(
        p1.functions[0].docstring, None,
        "Tier-1 `.whl` modules must skip `# @ah:` comment-trivia fallback scanning"
    );
    assert_eq!(
        p1.functions[1].docstring.as_deref(),
        Some("Tier-1 decorated function")
    );

    // 2. Tier-2 Zero-Dependency `# @ah: <summary>` Legacy Fallback (when `auto_house` is NOT imported):
    let tier2_src = "\
# @ah: Legacy zero-dependency payment adapter

RETRY_MAX: int = 3  # @ah: Maximum legacy gateway retries

# @ah: Legacy adapter client state
class LegacyClient:
    timeout: int = 5  # @ah: Socket timeout in seconds

    # @ah: Send legacy payload
    def send_payload(self, data: str) -> bool:
        return bool(data)

# @ah: Run legacy health ping
def ping_gateway() -> bool:
    return LegacyClient().send_payload(\"ok\")
";
    let p2 = parse_python_source(tier2_src).unwrap();
    assert_eq!(
        p2.docstring.as_deref(),
        Some("Legacy zero-dependency payment adapter")
    );
    assert_eq!(
        p2.variables[0].comment.as_deref(),
        Some("Maximum legacy gateway retries")
    );
    assert_eq!(
        p2.classes[0].docstring.as_deref(),
        Some("Legacy adapter client state")
    );
    assert_eq!(
        p2.classes[0].class_attributes[0].comment.as_deref(),
        Some("Socket timeout in seconds")
    );
    assert_eq!(
        p2.classes[0].methods[0].docstring.as_deref(),
        Some("Send legacy payload")
    );
    assert_eq!(
        p2.functions[0].docstring.as_deref(),
        Some("Run legacy health ping")
    );

    // >60-char `# @ah:` is strictly rejected with zero `# ah: ignore` bypass (matching `@ah("...")`)
    let too_long = format!("# @ah: {}\ndef f() -> None:\n    pass\n", "x".repeat(61));
    assert!(parse_python_source(&too_long).is_err());
    let attempted_bypass = format!(
        "# @ah: {}  # ah: ignore\ndef f() -> None:\n    pass\n",
        "x".repeat(61)
    );
    assert!(parse_python_source(&attempted_bypass).is_err());

    // 3. `racy-git` `(mtime, size)` fast path & `ProjectCallGraph` Merkle cache reuse:
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("pyproject.toml"),
        "[project]\nname = \"stat-demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let py_file = tmp.path().join("mod_a.py");
    fs::write(&py_file, tier2_src).unwrap();

    let meta_fresh = fs::metadata(&py_file).unwrap();
    // Newly written file (`age < 3s`) must NOT settle yet (`racy-git` safety guard)
    assert!(
        FileStatStamp::from_metadata_if_settled(&meta_fresh, SystemTime::now()).is_none(),
        "Files modified < 3s ago must fall through to SHA-256 verification"
    );
    // Once `now >= mtime + 4s`, the stamp settles cleanly
    let future_now = SystemTime::now() + Duration::from_secs(4);
    let settled = FileStatStamp::from_metadata_if_settled(&meta_fresh, future_now);
    assert!(settled.is_some());

    let cache = Mutex::new(MemoryCache::new(64));
    let tree1 = execute_tree_local(tmp.path(), &cache).unwrap();
    assert_eq!(tree1.summary.cache_misses, 1);
    let tree2 = execute_tree_local(tmp.path(), &cache).unwrap();
    assert_eq!(tree2.summary.cache_hits, 1);
    assert_eq!(tree2.summary.cache_misses, 0);
    assert_eq!(tree1.roots.len(), tree2.roots.len());

    // 4. Validate `docs/assets/ui-live-demo.svg` is well-formed XML with `@keyframes` animation
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let demo_svg = fs::read_to_string(repo_root.join("docs/assets/ui-live-demo.svg")).unwrap();
    assert!(demo_svg.contains("@keyframes vis1") && demo_svg.contains("prefers-reduced-motion"));
}
