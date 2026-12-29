//! Tool wiring — Grok `ToolRegistryBuilder` → `FinalizedToolset`.
//!
//! The toolset is the Grok provider side of the LoopHost contract:
//! `tools_registry()` serves its definitions; `call_tool()` dispatches
//! through `FinalizedToolset::call`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use orz_tools::computer::local::file_system::LocalFs;
use orz_tools::computer::types::{AsyncFileSystem, TerminalBackend};
use orz_tools::implementations::web_search::WebSearchConfig;
use orz_tools::registry::types::{
    FinalizedToolset, SessionContext, ToolRegistryBuilder, ToolServerConfig,
};

use crate::credentials::CredentialReader;

/// 2026-08-11 (direction correction): the web_search client config — the
/// reader supplies the DeepSeek API key (the SAME key as the main
/// transport; the earlier xAI Grok search backend was withdrawn by user
/// adjudication — retrieval must come from the current provider).
/// `ORZ_WEB_SEARCH_BASE_URL`/`ORZ_WEB_SEARCH_MODEL` override the DeepSeek
/// defaults (non-secret configuration). Absent key = Disabled = the client
/// is not injected and the capability probe records it (never a silent
/// fallback).
pub fn web_search_config(reader: &dyn CredentialReader) -> WebSearchConfig {
    match reader.read() {
        Ok(key) => WebSearchConfig::Enabled {
            api_key: key,
            base_url: std::env::var("ORZ_WEB_SEARCH_BASE_URL")
                .unwrap_or_else(|_| "https://api.deepseek.com".to_string()),
            model: std::env::var("ORZ_WEB_SEARCH_MODEL")
                .unwrap_or_else(|_| "deepseek-flash".to_string()),
            extra_headers: Default::default(),
            alpha_test_key: None,
        },
        Err(e) => {
            tracing::warn!("web_search credential read failed: {}", e.message);
            WebSearchConfig::Disabled
        }
    }
}

/// 0ac S3① (2026-09-13, design §10.3 item 1): the retrieval lane's acquire
/// budget. `web_search` runs on a concurrency=1 semaphore shared by the main
/// agent and the retrieval subagent, so a queued call can otherwise burn the
/// whole tool wall-clock with zero observable events. The acquire therefore
/// gets its **own** deadline (`ORZ_RETRIEVAL_SEMAPHORE_WAIT_MS`, default
/// 10_000 ms; `0` disables the bound). A bounded acquire failure is a
/// self-describing `retrieval_lane_busy` cause, not a bare timeout.
///
/// REV-083-18e (2026-09-27): a malformed value is no longer swallowed into
/// the default silently — the parse is strict and the fallback announces
/// itself (`tracing::warn!` with the raw string), matching the house rule
/// that a typo must never silently change a gate/tuning bound. (The CLI's
/// exit-2 contract stays with the guards resolved in `main.rs`.)
const DEFAULT_RETRIEVAL_LANE_WAIT_MS: u64 = 10_000;

/// Pure parse rule (tested without env mutation): trimmed integer, `0` means
/// "no bound". Garbage is an explicit error carrying the raw text.
fn parse_retrieval_lane_wait_ms(raw: &str) -> Result<u64, String> {
    raw.trim()
        .parse::<u64>()
        .map_err(|_| raw.trim().to_string())
}

pub fn retrieval_lane_wait_budget() -> Option<std::time::Duration> {
    let ms = match std::env::var("ORZ_RETRIEVAL_SEMAPHORE_WAIT_MS")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
    {
        None => DEFAULT_RETRIEVAL_LANE_WAIT_MS,
        Some(raw) => match parse_retrieval_lane_wait_ms(&raw) {
            Ok(ms) => ms,
            Err(raw) => {
                tracing::warn!(
                    raw,
                    "ORZ_RETRIEVAL_SEMAPHORE_WAIT_MS is not a number of milliseconds — \
                     falling back to {DEFAULT_RETRIEVAL_LANE_WAIT_MS} ms"
                );
                DEFAULT_RETRIEVAL_LANE_WAIT_MS
            }
        },
    };
    (ms > 0).then(|| std::time::Duration::from_millis(ms))
}

/// GAP-WEB-SEARCH-SEMAPHORE (2026-08-10): the global `web_search` tool
/// family — the exact `web_search` name plus any `web_search_*` variant
/// (ADR-0010 §3.7.7/§11.3: global web_search concurrency is 1; the main
/// agent and the external-retrieval subagent share the same semaphore,
/// while internal and external retrieval sessions still run in parallel).
/// `web_fetch` is deliberately NOT here — the contract limits only
/// `web_search`; the variant prefix mirrors `relay::is_web_retrieval_tool`
/// (the subagent-dispatch match) so a name cannot dodge the semaphore by
/// switching spellings.
pub fn is_web_search_tool(name: &str) -> bool {
    name == "web_search" || name.starts_with("web_search_")
}

/// GAP-RETRIEVAL-TOOLS (2026-08-10): the web_fetch client config — always
/// enabled (direct HTTP fetch, no key dependency); bounded by the
/// fail-closed defaults (SSRF guard, size caps). PDF evidence pipeline
/// (2026-08-11): the cwd-level evidence store is wired so direct fetches of
/// PDFs are ingested inline (ADR-0010 §3.7.6). Other orz-tools hosts that
/// don't configure a root keep the legacy save-to-downloads behavior.
pub fn web_fetch_config_default(
    cwd: &Path,
) -> orz_tools::implementations::grok_build::web_fetch::WebFetchConfig {
    use orz_tools::implementations::grok_build::web_fetch::{WebFetchConfig, WebFetchParams};
    WebFetchConfig::Enabled {
        params: WebFetchParams {
            cache_ttl_secs: None,
            max_cache_entries: None,
            timeout_secs: None,
            max_content_length: None,
            max_markdown_length: None,
            context_window_tokens: None,
            allowed_domains: None,
            proxy_endpoint: None,
            allow_local: None,
            pdf_evidence_root: Some(crate::pdf_evidence::evidence_root(cwd)),
        },
    }
}

/// ORZ-LARGE-FILE-READ-CONTRACT (ADR-0010 §14.22) + TER T1.10 (W-F13a)：
/// the TOML 口子 for the read_file coarse gate — `[toolset.read_file]
/// coarse_gate_bytes` from the effective config (system-managed > managed >
/// user layer merge). Absent / non-integer → `None` (the tool falls back to
/// the env var); out-of-range values are clamped to 8–64 KiB exactly like
/// the env 口子 (64 KiB 档，2026-09-04)。
pub fn read_file_coarse_gate_from_config(config: &toml::Value) -> Option<usize> {
    const READ_COARSE_GATE_MIN: usize = 8 * 1024;
    const READ_COARSE_GATE_MAX: usize = 64 * 1024;
    config
        .get("toolset")
        .and_then(|t| t.get("read_file"))
        .and_then(|r| r.get("coarse_gate_bytes"))
        .and_then(|v| v.as_integer())
        .map(|v| (v.max(0) as usize).clamp(READ_COARSE_GATE_MIN, READ_COARSE_GATE_MAX))
}

/// THIN-HARNESS-REDESIGN §4.6 审查处理 (2026-08-27, 用户裁定) +
/// THIN-HARNESS-REDESIGN-V2 §9.7 (2026-08-29 S5-2)：终端命令分层超时与
/// 中间回报——
/// - 分层默认超时：程序/脚本类 600s、普通命令 300s，由宿主逐调用按命令
///   形态注入（见 [`terminal_tier_default_timeout_ms`]）；模型可传
///   `timeout` 覆盖，上限 900s（`max_timeout_secs`）。TER T1.4
///   （2026-09-04）去硬杀后，这些值只作前台 auto-bg deadline / 上限
///   引用，不再是杀活跃命令的超时点。
/// - 中间回报：`auto_background_on_timeout` 自 TER T1.1（2026-09-03）起由
///   BashParams struct/serde 默认（true）单一提供，不再显式注入；
///   `foreground_block_budget_ms` 自 TER T1.2（2026-09-03）起同样由
///   BashParams struct/serde 默认（180_000）单一提供，本函数不再注入
///   （缺省经 serde 解析即 180_000）。TER T1.4（2026-09-04）：命令在
///   `min(解析超时, 180s 预算)` 先到者处自动后台化并返回一次「运行 +
///   工具自身情况」中间状态；后台化后原解析超时退役，仅 10h 绝对兜底
///   （T1.5 idle+CPU 兜底随后接管）——不再有「满 timeout 杀活跃命令」。
/// - 显式后台面受控重开（0dh S2，2026-10-18；ADR-0010 §14.87，296 批用户
///   裁决「启用 Grok＋三处借鉴」）：本函数显式注入 `hide_background_input:
///   false` 重开 `is_background` 模型面——声明即立即后台化（不烧 180s 前台
///   预算），`requires_expr` 强制 get_task_output/kill_task 同台（保留面
///   `RETAINED_GROK_BUILD_TOOLS` +2）。**BashParams struct/serde 缺省仍为
///   `true`（库层封闭不变）**——封闭态是其他宿主的安全缺省，orz 生产以
///   装配注入显式重开（TER T1.3「宿主装配默认」边界的受控反转）。
///   `allow_background_operator=false` 维持：`&` 不开放，「一次调用 = 一个
///   结果」纪律保持，显式后台走参数不走 shell 操作符。
/// - TER 全面审查 S6（2026-09-04）边界登记（历史）：模型面封闭曾为 orz-host
///   装配缺省；0dh 裁决对 T1.3 面的修订见 ADR §14.87。
/// 外层 ORZ_TOOL_TIMEOUT_SECS=900 维持全局兜底（终端命令实际到不了外层值）。
pub(crate) fn run_terminal_cmd_tool_params() -> Option<serde_json::Map<String, serde_json::Value>> {
    Some(serde_json::Map::from_iter([
        (
            "allow_background_operator".to_string(),
            serde_json::Value::Bool(false),
        ),
        (
            "hide_background_input".to_string(),
            serde_json::Value::Bool(false),
        ),
        ("timeout_secs".to_string(), serde_json::Value::from(600.0)),
        (
            "max_timeout_secs".to_string(),
            serde_json::Value::from(900.0),
        ),
    ]))
}

/// THIN-HARNESS-REDESIGN-V2 §9.7 (2026-08-29 S5-2)：终端命令两档默认超时的
/// 机械分类——程序/脚本类 600_000ms，普通命令 300_000ms。规则（纯函数、
/// 逐 token 归一化，先统一启发式）：
///
/// - 命令首 token（去引号/`./` 前缀、小写）命中解释器/包管理/构建工具
///   集合（python/python3/py/node/npm/npx/yarn/pnpm/ruby/perl/php/go/
///   cargo/rustc/make/cmake/ninja/gradle/mvn/java/javac/gcc/g++/clang/
///   apt/apt-get/pip/pip3/docker/bash/sh/zsh/pwsh/powershell/cmd/pytest）；
/// - 或任一 token 以脚本扩展名结尾（.py/.sh/.js/.ts/.rb/.pl/.php/.ps1/
///   .bat/.cmd）；
/// - 或首 token 以 `./` 开头（工作区脚本/可执行文件）。
///
/// 其余判为普通命令。误判由模型显式 `timeout` 覆盖（可低可高）。
/// TER T1.4（2026-09-04）去硬杀：本函数的值经
/// [`inject_terminal_default_timeout`] 注入后只作前台 auto-bg deadline
/// 引用（主线 180s 预算先到时在 180s 后台化；预算关闭时才以注入值为
/// 后台化点），不再作为杀活跃命令的超时。
pub fn terminal_tier_default_timeout_ms(command: &str) -> u64 {
    const ORDINARY_MS: u64 = 300_000;
    const PROGRAM_MS: u64 = 600_000;

    const PROGRAM_LEADING: &[&str] = &[
        "python",
        "python3",
        "py",
        "node",
        "npm",
        "npx",
        "yarn",
        "pnpm",
        "ruby",
        "perl",
        "php",
        "go",
        "cargo",
        "rustc",
        "make",
        "cmake",
        "ninja",
        "gradle",
        "mvn",
        "java",
        "javac",
        "gcc",
        "g++",
        "clang",
        "apt",
        "apt-get",
        "pip",
        "pip3",
        "docker",
        "bash",
        "sh",
        "zsh",
        "pwsh",
        "powershell",
        "cmd",
        "pytest",
    ];
    const SCRIPT_EXTS: &[&str] = &[
        ".py", ".sh", ".js", ".ts", ".rb", ".pl", ".php", ".ps1", ".bat", ".cmd",
    ];

    let tokens: Vec<&str> = command.split_whitespace().collect();
    let Some(first) = tokens.first() else {
        return ORDINARY_MS;
    };
    let first_norm = first
        .trim_matches(|c| c == '"' || c == '\'')
        .trim_start_matches("./")
        .to_ascii_lowercase();
    if PROGRAM_LEADING.contains(&first_norm.as_str()) {
        return PROGRAM_MS;
    }
    if first.starts_with("./") {
        return PROGRAM_MS;
    }
    if tokens.iter().any(|t| {
        let t = t.trim_matches(|c| c == '"' || c == '\'');
        SCRIPT_EXTS
            .iter()
            .any(|ext| t.to_ascii_lowercase().ends_with(ext))
    }) {
        return PROGRAM_MS;
    }
    ORDINARY_MS
}

/// THIN-HARNESS-REDESIGN-V2 §9.7 (2026-08-29 S5-2)：把两档默认超时注入
/// `run_terminal_cmd` 参数——仅当模型未显式传 `timeout` 时按命令形态
/// 注入（毫秒）；显式传入的任意非 null 值（含 0）原样保留，由工具层再
/// 按 max_timeout_secs 封顶；`null` 视为未传（审查处理 P3-1：语义与
/// BashParams serde 的 `Option` 一致——0 是显式值、null 是缺省）。
/// TER T1.4（2026-09-04）：注入的分层值只作 auto-bg deadline 引用，
/// 不再杀活跃命令。纯函数，供 `call_tool_inner` 执行侧调用。
///
/// 0ea S1（B4，2026-12-29）：`is_background: true` 时不注入——后台的
/// omitted／0 语义是「无上限」（BashParams serde 缺省 None →
/// `resolve_effective_timeout` → `Duration::MAX`，教学文案同承诺）；此前
/// 不看 `is_background` 给后台 `.py` 命令注入 600000，会被当「显式正数
/// 墙钟」600s 杀掉（RUN-892080ab-1 现场）。后台显式正数 timeout 仍原样
/// 保留（模型显式选择的墙钟）。
pub fn inject_terminal_default_timeout(args: serde_json::Value) -> serde_json::Value {
    let timeout_present = args.get("timeout").map(|v| !v.is_null()).unwrap_or(false);
    if timeout_present {
        return args;
    }
    if args_is_background(&args) {
        return args;
    }
    let Some(cmd) = args
        .get("command")
        .and_then(|v| v.as_str())
        .map(str::to_owned)
    else {
        return args;
    };
    let mut args = args;
    args["timeout"] = serde_json::json!(terminal_tier_default_timeout_ms(&cmd));
    args
}

/// 0ea S1（B4）：`is_background` 判读——借 `BashToolInput` 同一个 lenient
/// 反序列化（`true`/`"true"`/`"yes"`/`"1"`/`1` 等形态一致；`null`→false）。
/// 只用于「是否注入前台默认 timeout」的短路；最终参数仍由工具侧严格
/// 反序列化裁决。
fn args_is_background(args: &serde_json::Value) -> bool {
    #[derive(serde::Deserialize)]
    struct BackgroundFlag {
        #[serde(
            default,
            deserialize_with = "orz_tools::types::schema::deserialize_lenient_bool"
        )]
        is_background: bool,
    }
    serde_json::from_value::<BackgroundFlag>(args.clone())
        .map(|f| f.is_background)
        .unwrap_or(false)
}

/// THIN-HARNESS-REDESIGN-V2 §9.7 (2026-08-29 S5-2)：从工具结构化输出映射
/// `mid_run` 事实——`run_terminal_cmd` 自动后台化返回
/// `BackgroundTaskStarted`（命令仍在运行）时填充；其余工具/形态为 None。
/// 纯函数，供 `call_tool_inner` 在构建 `ToolResult` 时调用。
pub fn terminal_mid_run_from_output(
    name: &str,
    output: &orz_tools::types::output::ToolOutput,
) -> Option<orz_loop::host::ToolMidRunStatus> {
    if name != "run_terminal_cmd" {
        return None;
    }
    let orz_tools::types::output::ToolOutput::BackgroundTaskStarted(bg) = output else {
        return None;
    };
    Some(orz_loop::host::ToolMidRunStatus {
        task_id: bg.task_id.clone(),
        pid: bg.pid,
        output_file: bg.output_file.clone(),
        total_bytes: bg.total_bytes,
    })
}

/// TER T1.11 (W-F13b)：run_terminal_cmd **前台完成且输出被截断**时映射
/// 持久化输出检索对象（完整输出落盘路径 = `output_object_id` +
/// 截断前字节）；其余工具/形态为 None（未截断不需要对象指针）。
pub fn terminal_output_object_from_output(
    name: &str,
    output: &orz_tools::types::output::ToolOutput,
) -> Option<orz_loop::host::TerminalOutputObject> {
    if name != "run_terminal_cmd" {
        return None;
    }
    let orz_tools::types::output::ToolOutput::Bash(bash) = output else {
        return None;
    };
    if !bash.truncated {
        return None;
    }
    Some(orz_loop::host::TerminalOutputObject {
        total_bytes: bash.total_bytes as u64,
        output_object_id: bash.output_file.clone(),
    })
}

/// Build a finalized toolset for a session working directory.
///
/// SessionContext is constructed with minimal-but-functional defaults:
/// local terminal backend, local fs rooted at `cwd`, noop notification
/// handle, all optional backends (memory/MCP/LSP/image) disabled. Web
/// retrieval is config-driven (GAP-RETRIEVAL-TOOLS 2026-08-10 / ADR-0006
/// 2026-08-11): web_fetch always enabled, web_search gated on the
/// credential-read config (the caller constructs it once and stores it —
/// single source of truth, no double read).
pub fn build_toolset(
    cwd: &Path,
    web_search_config: &WebSearchConfig,
    read_file_coarse_gate_bytes: Option<usize>,
    backend: Arc<dyn TerminalBackend>,
) -> Result<Arc<FinalizedToolset>, String> {
    let fs: Arc<dyn AsyncFileSystem> = Arc::new(LocalFs);

    // P0-0m GSA-SESSION-VOLUME（ADR-0010 §14.56 D1，2026-09-06）：host 是
    // 唯一知道 `.gsa` 真实落点（含 fallback 链、评测容器把 `.gsa` 挂载为
    // 指向卷目录的符号链接）的角色——装配期做**一次** symlink-aware
    // canonical 解析（D1 单源规则 resources::session_volume_canonical_root，
    // permission.rs 等义镜像共用），解析结果即 SessionVolumeRoot.
    // canonical_root，下层工具沙箱不再各自 canonicalize 再猜。解析失败
    // （`.gsa` 尚不存在等）回退词法路径；窗口判定仍 fail-closed（canonical
    // 不可得时按词法落点判定）。
    let session_volume_root = Some(orz_tools::types::resources::session_volume_canonical_root(
        cwd,
    ));

    let ctx = SessionContext {
        backend,
        fs,
        cwd: cwd.to_path_buf(),
        session_folder: cwd.join(".gsa").join("session"),
        session_env: Arc::new(HashMap::new()),
        notification_handle: Default::default(),
        owner_session_id: None,
        subagent: None,
        parent_scheduler_handle: None,
        skills: Vec::new(),
        state_path: cwd.join(".gsa").join("state.json"),
        session_volume_root,
        memory_backend: None,
        web_search_config: web_search_config.clone(),
        web_fetch_config: web_fetch_config_default(cwd),
        lsp: None,
        image_gen_config: Default::default(),
        video_gen_config: Default::default(),
        app_builder_deployer_config: Default::default(),
        api_key_provider: None,
        auth_provider: None,
        attribution_callback: None,
        system_reminder_tag: "system-reminder",
    };

    let builder = ToolRegistryBuilder::new();
    // finalize only enables the tools listed in the config. The builder
    // pre-registers multiple tool packs (GrokBuild / Codex / OpenCode / …)
    // whose default client names collide — enable the GrokBuild namespace only.
    //
    // THIN-HARNESS-REDESIGN R1 (2026-08-27, §4.1): the main-agent GrokBuild
    // surface is converged to the hard-retained set. Everything else
    // (list_dir / run_tests / search_tool / todo_write / update_goal /
    // scheduler family / …) is either reachable through the retained tools
    // (bash/read/grep) or sealed at the boundary (todo_write / update_goal
    // — code retained, call interface rejected). The inherited-crate
    // implementations are NOT deleted (Slice #13 inherited-crate
    // discipline); this allowlist is the only surface. The scheduler-family
    // ban (2026-08-09) is subsumed: no async-scheduler name is retained.
    const RETAINED_GROK_BUILD_TOOLS: &[&str] = &[
        "run_terminal_cmd",
        "read_file",
        "grep",
        "search_replace",
        "web_search",
        "web_fetch",
        // 0dh S2 (2026-10-18, ADR-0010 §14.87)：显式后台面重开的强制伴随——
        // `requires_expr`（bash 工具，`enabled_background ∧ ¬hide_background_input`
        // 时）要求 BackgroundTaskAction/KillTaskAction 同台。8 工具面纪律的
        // 第二个用户显式例外（+2，296 批裁决授权）。
        "get_task_output",
        "kill_task",
    ];
    let tools: Vec<_> = builder
        .known_tool_ids()
        .into_iter()
        .filter(|id| {
            id.starts_with("GrokBuild:")
                && RETAINED_GROK_BUILD_TOOLS
                    .iter()
                    .any(|t| id.ends_with(&format!(":{t}")))
        })
        .map(|id| {
            // 0dh S2 (2026-10-18, ADR-0010 §14.87)：显式后台面受控重开——
            // `hide_background_input=false` 注入（见 run_terminal_cmd_tool_params）
            // ＋ get_task_output/kill_task 保留同台；`allow_background_operator=false`
            // 维持（`&` 不开放）。auto-background 管线不动（180s 中间回报 +
            // 完成提醒 + 终止命令继续为 auto-bg 承担可观察性）。
            let params = if id.ends_with(":run_terminal_cmd") {
                run_terminal_cmd_tool_params()
            } else if id == "GrokBuild:read_file"
                && let Some(gate) = read_file_coarse_gate_bytes
            {
                Some(serde_json::Map::from_iter([(
                    "coarse_gate_bytes".to_string(),
                    serde_json::Value::from(gate),
                )]))
            } else {
                None
            };
            orz_tools::registry::types::ToolConfig {
                id,
                params,
                name_override: None,
                params_name_overrides: None,
                description_override: None,
                behavior_version: None,
                kind: None,
            }
        })
        .collect();
    let config = ToolServerConfig {
        tools,
        behavior_preset: None,
    };
    builder
        .finalize(config, ctx)
        .map(Arc::new)
        .map_err(|e| format!("toolset finalize failed: {e:?}"))
}

/// Adapt `FinalizedToolset` definitions to the orz-loop `ToolRegistry` view.
/// 354b（0dr §3.1，2026-10-25）：`orz capabilities` 能力清单——工具面
/// 元数据的单一出口（help/guide 同源）。355 批（2026-10-25，审查条目 3）
/// 面补全——此前只枚举 `build_toolset().tool_definitions()`（8 件），漏
/// 真实模型面的另两族：
///
/// - **browser 两件**（browser_read/browser_control）：schema 单一源在
///   host（[`crate::local_browser::browser_read_tool_def`] /
///   [`crate::local_browser::browser_control_tool_def`]）——按「web_search
///   凭据缺席＝Disabled 形态仍在面上」先例列出；声明门
///   （`browser_declared`，检索启用门置位）在独立 CLI 下不可判定 →
///   `availability: "gated"` 如实标注。
/// - **loop 侧四件**（blackboard_read／run_tests／pdf_read／
///   project_doc_index）：声明与 schema 都在 orz-loop 控制器装配处
///   （controller.rs 内联 ToolDef），host 无机器可读单源 → **策展条目**
///   （`schema_source: "curated"`、`params_schema: null`，宁缺毋假——不
///   虚构看起来像派生的 schema）；其中 run_tests/pdf_read/project_doc_index
///   现为 R1 封存（handler 保留、当前声明面不含）→
///   `availability: "sealed"`，blackboard_read 主面无条件声明 →
///   `"declared"`。
///
/// 每条 `{name, kind, params_schema, needs_approval, readonly,
/// one_line_usage, schema_source, availability}`：kind/readonly 来自
/// [`orz_loop::tool::ToolDispatcher::risk_class`] 机械判定（ReadOnly→read、
/// LocalMutation→write、SandboxEscape/NetworkCall→exec）；needs_approval＝
/// 非只读（yolo 姿态是运行态，不进清单）。覆盖范围经
/// [`CAPABILITY_COVERAGE`] 随 Envelope meta `coverage` 如实输出；未覆盖
/// 面（loop 侧其余条件声明工具）登记 0dr 剩余边界。
/// 只读：不写盘、不触网（凭据读取缺席走 Disabled 分支）。
pub fn capability_list(cwd: &Path) -> Result<serde_json::Value, String> {
    let toolset = build_toolset(
        cwd,
        &WebSearchConfig::Disabled,
        None,
        Arc::new(orz_tools::computer::local::LocalTerminalBackend::new()),
    )?;
    let face = |name: &str| match orz_loop::tool::ToolDispatcher::risk_class(name) {
        orz_loop::host::RiskClass::ReadOnly => ("read", true),
        orz_loop::host::RiskClass::LocalMutation => ("write", false),
        orz_loop::host::RiskClass::SandboxEscape | orz_loop::host::RiskClass::NetworkCall => {
            ("exec", false)
        }
    };
    let usage_first_line = |description: Option<&str>| -> String {
        description
            .unwrap_or("")
            .lines()
            .next()
            .unwrap_or("")
            .to_string()
    };
    // ① toolset 八件——schema 派生自 run 同一装配。
    let mut tools: Vec<serde_json::Value> = toolset
        .tool_definitions()
        .into_iter()
        .map(|d| {
            let name = d.function.name.clone();
            let (kind, readonly) = face(&name);
            serde_json::json!({
                "name": name,
                "kind": kind,
                "params_schema": d.function.parameters,
                "needs_approval": !readonly,
                "readonly": readonly,
                "one_line_usage": usage_first_line(d.function.description.as_deref()),
                "schema_source": "derived",
                "availability": "declared",
            })
        })
        .collect();
    // ② browser 两件——host 车道声明的真实 schema，门态如实标注。
    for def in [
        crate::local_browser::browser_read_tool_def(),
        crate::local_browser::browser_control_tool_def(),
    ] {
        let (kind, readonly) = face(&def.name);
        tools.push(serde_json::json!({
            "name": def.name,
            "kind": kind,
            "params_schema": def.parameters,
            "needs_approval": !readonly,
            "readonly": readonly,
            "one_line_usage": usage_first_line(Some(&def.description)),
            "schema_source": "derived",
            "availability": "gated",
        }));
    }
    // ③ loop 侧四件——策展条目（one_line_usage 从实际行为概括；schema
    // 无 host 单源 → params_schema 置 null，不虚构）。
    let curated: &[(&str, &str, &str)] = &[
        (
            "blackboard_read",
            "read",
            "Read one blackboard partition (plan/notes/findings/state/exec/actions/session/entities/deps/processes/env/temporal/rli/journal/guide) — the loop's era-scoped scratch board (0dx: model partitions clear at era switches); PULL face declared unconditionally by the loop controller.",
        ),
        (
            "run_tests",
            "write",
            "Run the workspace test runner via the host-owned fixed command and report a pass/fail summary with a workspace delta; R1-sealed from the declaration face (reachable through run_terminal_cmd).",
        ),
        (
            "pdf_read",
            "read",
            "Read a page range from the local PDF evidence store (fetched-PDF evidence under the workspace); R1-sealed from the declaration face (handler retained).",
        ),
        (
            "project_doc_index",
            "read",
            "Discover and query the workspace project-doc index (retrieval-lane read); R1-sealed from the declaration face (handler retained).",
        ),
        (
            "spawn_scout",
            "read",
            "Spawn a read-only reconnaissance subagent (task/scope/budget) that returns bounded findings with path:line evidence; loop-synthesized (no host handler), declared on the main face since 358.",
        ),
    ];
    for (name, kind, usage) in curated {
        let readonly =
            orz_loop::tool::ToolDispatcher::risk_class(name) == orz_loop::host::RiskClass::ReadOnly;
        // 362 S5（2026-10-26）：`spawn_scout` 的声明由 loop 侧合成；这里
        // 取同一单源的真实 parameters，不再把 schema 置 null。
        let params_schema = if *name == "spawn_scout" {
            orz_loop::spawn_scout_tool_def().parameters
        } else {
            serde_json::Value::Null
        };
        tools.push(serde_json::json!({
            "name": name,
            "kind": kind,
            "params_schema": params_schema,
            "needs_approval": !readonly,
            "readonly": readonly,
            "one_line_usage": usage,
            "schema_source": if *name == "spawn_scout" { "derived" } else { "curated" },
            "availability": if matches!(*name, "blackboard_read" | "spawn_scout") {
                "declared"
            } else {
                "sealed"
            },
        }));
    }
    Ok(serde_json::json!({
        "orz_version": env!("CARGO_PKG_VERSION"),
        "web_search_credentials": false,
        "note": "web_search readiness depends on runtime credentials; listed tools are the declared surface (yolo posture is runtime state, not capability metadata).",
        "tools": tools,
    }))
}

/// 355 批（2026-10-25，审查条目 3）：能力清单的覆盖面说明——随 Envelope
/// meta `coverage` 输出（`--json` 面）。如实口径：①toolset 八件 schema
/// 派生自 run 同一装配；②browser 两件 schema 派生自 host 车道声明，声明
/// 门（检索启用门置位 `browser_declared`）在独立 CLI 不可判定 → gated；
/// ③loop 侧四件为策展条目（schema 声明在 orz-loop controller，host 无
/// 机器可读单源 → params_schema=null；其中三件 R1 封存休眠）；
/// ④未覆盖：host 侧无 schema 单源的其余 loop 侧工具（blackboard_write／
/// context_manage／plan_write／submit 为条件声明；state_read／state_write
/// 无条件声明但 schema 仍只在 loop controller；self_check 自 356 批起无
/// 条件声明）——宁缺毋假，剩余边界登记 0dr（SYSTEM_CONSOLE_DESIGN §3.1）。
/// 356 批（2026-10-25 用户裁决）：self_check 无条件在位，④ 段相应改述。
/// 367 批（2026-10-27）：state 两工具入未覆盖点名（host 无 handler）。
pub const CAPABILITY_COVERAGE: &str = "coverage: (1) the 8 toolset entries are derived from the \
     same build_toolset assembly as a live run (schema = the declared model face); \
     (2) browser_read/browser_control are derived from the host browser-lane declarations, \
     availability=gated — declared per session by the retrieval enable gate, which this \
     standalone CLI cannot observe; \
     (3) blackboard_read/run_tests/pdf_read/project_doc_index are CURATED loop-side \
     entries (schemas live in the loop controller with no host-side machine-readable source, \
     params_schema=null on purpose — nothing fabricated); spawn_scout is loop-synthesized \
     (no host handler) and declared on the main face since 358; 362 S5 takes its schema from \
     the same loop-side declaration (single source, schema_source=derived); run_tests/pdf_read/\
     project_doc_index are R1-sealed from the current declaration face (handlers retained); \
     (4) NOT covered: loop-side tools with no host-side schema source \
     (blackboard_write/context_manage/plan_write/submit — conditional declarations; \
     state_read/state_write — unconditional, schema still loop-side only; \
     self_check — unconditional since 356, schema still loop-side only); \
     boundary registered as 0dr (SYSTEM_CONSOLE_DESIGN §3.1).";

pub struct ToolsetRegistry {
    toolset: Arc<FinalizedToolset>,
    /// local_browser (2026-08-10) + 0t (2026-09-09, ADR-0010 §14.65 /
    /// 设计 §3.1): whether the local-browser lane (`browser_read`) is
    /// declared. 0t 语义 = 静态双族工具面：声明位由检索启用门置位
    /// （`OrzHost::declare_browser_declared`），**不跟随**探活/句柄
    /// readiness——浏览器缺席时调用期按普通失败回传（fail-closed 默认
    /// false：未启用会话无检索工具）。
    browser_declared: bool,
}

impl ToolsetRegistry {
    pub fn new(toolset: Arc<FinalizedToolset>) -> Self {
        Self {
            toolset,
            browser_declared: false,
        }
    }

    pub fn toolset(&self) -> &Arc<FinalizedToolset> {
        &self.toolset
    }

    /// 0t (2026-09-09, S2-R P3 / P2-3): flip the local-browser lane
    /// declaration on/off（检索启用门语义；不再由句柄 readiness 驱动）。
    pub fn set_browser_declared(&mut self, declared: bool) {
        self.browser_declared = declared;
    }
}

impl orz_loop::host::ToolRegistry for ToolsetRegistry {
    fn get(&self, name: &str) -> Option<orz_loop::host::ToolDef> {
        // 0t + S2-R P3 / P1-2b：启用门置位后恒声明（本地浏览器车道 =
        // browser_read + browser_control）；浏览器 readiness 不再裁剪声明
        // 面（调用期懒启动，缺席按普通失败回传）。
        if self.browser_declared {
            match name {
                "browser_read" => return Some(crate::local_browser::browser_read_tool_def()),
                "browser_control" => {
                    return Some(crate::local_browser::browser_control_tool_def());
                }
                _ => {}
            }
        }
        self.toolset
            .tool_definitions()
            .into_iter()
            .find(|d| d.function.name == name)
            .map(|d| orz_loop::host::ToolDef {
                name: d.function.name,
                description: d.function.description.unwrap_or_default(),
                parameters: d.function.parameters,
            })
    }

    fn list(&self) -> Vec<orz_loop::host::ToolDef> {
        let mut defs: Vec<orz_loop::host::ToolDef> = self
            .toolset
            .tool_definitions()
            .into_iter()
            .map(|d| orz_loop::host::ToolDef {
                name: d.function.name,
                description: d.function.description.unwrap_or_default(),
                parameters: d.function.parameters,
            })
            .collect();
        if self.browser_declared {
            if !defs.iter().any(|d| d.name == "browser_read") {
                defs.push(crate::local_browser::browser_read_tool_def());
            }
            if !defs.iter().any(|d| d.name == "browser_control") {
                defs.push(crate::local_browser::browser_control_tool_def());
            }
        }
        defs
    }
}

/// Map a `xai_tool_runtime::ToolError` to the orz-loop contract error.
pub fn map_tool_error(err: &xai_tool_runtime::ToolError) -> orz_loop::host::ToolError {
    // THIN-HARNESS-REDESIGN-V2 §9.6 (2026-08-29 S5-1): 保留工具侧的
    // Timeout 类别——web_search 客户端超时（120s）返回
    // `ToolErrorKind::Timeout`，宿主不得降级为 ExecutionFailed（否则
    // 控制器 timed_out 标记丢失、模型看不到「TIMED OUT」语义）。
    match err.kind {
        xai_tool_runtime::ToolErrorKind::Timeout => {
            orz_loop::host::ToolError::Timeout(err.to_string())
        }
        // 0ac S3①（2026-09-13，设计稿 §10.1）：结构化自报 cause 过桥——
        // `details.cause`（本地分段检索的 `network_no_response` /
        // `capability_unreachable` / `no_progress` …、检索车道 `retrieval_lane_busy`）
        // 不再在桥接处被丢弃；loop 侧按真实码落 `tool_completed.cause`
        // （F-003 验收样本）。无 cause 的旧错误保持原映射（零形状变化）。
        _ => match err
            .details
            .as_ref()
            .and_then(|d| d.get("cause"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|cause| !cause.is_empty())
        {
            Some(cause) => orz_loop::host::ToolError::ExecutionFailedCaused {
                cause: cause.to_string(),
                message: err.to_string(),
            },
            None => orz_loop::host::ToolError::ExecutionFailed(err.to_string()),
        },
    }
}

/// 2026-08-08 blackboard-partition review closure: derive the exit-code
/// semantics of a structured tool output for the orz-loop `ToolResult`
/// contract (the controller's edit-action gate keys on `Some(0)` = the edit
/// actually happened).
///
/// - `bash` carries its real exit code (the terminal-backend captures it).
/// - `search_replace` reports "applied" only via the `EditsApplied` variant;
///   every other variant (`NoMatchesFound`, `MultipleMatchesFound`,
///   `FileNotFound`, `InvalidInput`, `FileAlreadyExists`, `FilenameTooLong`)
///   is an Ok output that changed NOTHING — non-zero, so the "实际变动" gate
///   stays closed for them.
/// - every other successful output is `0`.
pub fn exit_code_from_output(output: &orz_tools::types::output::ToolOutput) -> Option<i32> {
    use orz_tools::types::output::SearchReplaceOutput;
    match output {
        orz_tools::types::output::ToolOutput::Bash(bash) => Some(bash.exit_code),
        orz_tools::types::output::ToolOutput::SearchReplace(sr) => Some(match sr {
            SearchReplaceOutput::EditsApplied(_) => 0,
            _ => 1,
        }),
        _ => Some(0),
    }
}

/// FUS-RETRIEVAL-MECH B-1 (2026-08-13): structured tool metadata for the
/// orz-loop `ToolResult` seam. Only `web_search` carries a payload today —
/// its citation URLs (the candidate pool for the mechanical prefilter).
/// Everything else stays `None`, so no structured data leaves the
/// model-visible text contract except the designed web_search channel.
///
/// 0bv（2026-09-26）：同一 `web_search` 通道增加**浏览器 SERP 车道用量事实**
/// （`browser_serp`）——loop 层据此把车道真实导航数结进同一 SERP 预算账本
/// （单账本并账）。`citations` 空但车道有事实时同样回传（读数是独立面）。
pub fn structured_from_output(
    output: &orz_tools::types::output::ToolOutput,
) -> Option<serde_json::Value> {
    match output {
        orz_tools::types::output::ToolOutput::WebSearch(ws)
            if !ws.citations.is_empty() || ws.browser_serp.is_some() =>
        {
            let mut payload = serde_json::json!({ "citations": ws.citations });
            if let Some(facts) = &ws.browser_serp {
                payload["browser_serp"] =
                    serde_json::to_value(facts).unwrap_or(serde_json::Value::Null);
            }
            Some(payload)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orz_tools::implementations::web_search::WebSearchConfig;

    /// A fake credential reader with a scripted outcome.
    struct FakeReader {
        result: Result<String, crate::credentials::CredentialError>,
    }
    impl crate::credentials::CredentialReader for FakeReader {
        fn read(&self) -> Result<String, crate::credentials::CredentialError> {
            self.result.clone()
        }
    }

    /// THIN-HARNESS-REDESIGN-V2 §9.6 (2026-08-29 S5-1): 工具侧 Timeout
    /// 类别经宿主映射后必须保持为 `ToolError::Timeout`（控制器据此落
    /// timed_out 标记与「TIMED OUT」模型语义）；其余类别保持
    /// ExecutionFailed。
    #[test]
    fn map_tool_error_preserves_timeout_kind() {
        let timeout = xai_tool_runtime::ToolError::timeout(
            xai_tool_runtime::ToolId::new("web_search").expect("valid"),
            "web_search timed out after 120s",
        );
        assert!(
            matches!(
                map_tool_error(&timeout),
                orz_loop::host::ToolError::Timeout(_)
            ),
            "tool-side Timeout must map to host Timeout"
        );
        let exec = xai_tool_runtime::ToolError::execution(
            xai_tool_runtime::ToolId::new("web_search").expect("valid"),
            "boom",
        );
        assert!(
            matches!(
                map_tool_error(&exec),
                orz_loop::host::ToolError::ExecutionFailed(_)
            ),
            "execution errors keep the ExecutionFailed mapping"
        );
    }

    /// 2026-08-11: the web_search config follows the credential reader —
    /// Err = Disabled (tool client not injected, capability probe reports
    /// degraded); Ok = Enabled with the DeepSeek defaults; the non-secret
    /// `ORZ_WEB_SEARCH_BASE_URL`/`ORZ_WEB_SEARCH_MODEL` env overrides still
    /// apply. P2-1 (review 2026-08-10): the env overrides are serialized
    /// via the shared `TESTS_ENV_LOCK` and restored on drop.
    #[tokio::test]
    async fn web_search_config_follows_credential_source() {
        let _env_lock = crate::tests::tests_env_lock().lock().await;
        let _base = crate::tests::EnvVarGuard::new("ORZ_WEB_SEARCH_BASE_URL");
        let _model = crate::tests::EnvVarGuard::new("ORZ_WEB_SEARCH_MODEL");

        // Err → Disabled.
        let err = crate::credentials::CredentialError {
            message: "test: no credential".into(),
        };
        assert!(matches!(
            web_search_config(&FakeReader {
                result: Err(err.clone())
            }),
            WebSearchConfig::Disabled
        ));
        assert!(!web_search_config(&FakeReader { result: Err(err) }).is_enabled());

        // Ok → Enabled with DeepSeek defaults.
        unsafe {
            std::env::remove_var("ORZ_WEB_SEARCH_BASE_URL");
            std::env::remove_var("ORZ_WEB_SEARCH_MODEL");
        }
        match web_search_config(&FakeReader {
            result: Ok("sk-test-key".into()),
        }) {
            WebSearchConfig::Enabled {
                api_key,
                base_url,
                model,
                ..
            } => {
                assert_eq!(api_key, "sk-test-key");
                assert_eq!(base_url, "https://api.deepseek.com");
                assert_eq!(model, "deepseek-flash");
            }
            other => panic!("expected Enabled, got {other:?}"),
        }

        // Overrides respected.
        unsafe {
            std::env::set_var("ORZ_WEB_SEARCH_BASE_URL", "https://example.invalid/v1");
        }
        match web_search_config(&FakeReader {
            result: Ok("sk-test-key".into()),
        }) {
            WebSearchConfig::Enabled { base_url, .. } => {
                assert_eq!(base_url, "https://example.invalid/v1");
            }
            other => panic!("expected Enabled, got {other:?}"),
        }
    }

    /// 2026-08-11: `redacted()` is the only sanctioned exit — serializing
    /// it must never leak the api_key (the DeepSeek key is the main
    /// credential — the discipline matters MORE after the direction
    /// correction). Production wiring regression: both the config level and
    /// the host accessor assert `***REDACTED***` in place of the key.
    #[test]
    fn web_search_config_redacted_never_leaks_key() {
        let config = web_search_config(&FakeReader {
            result: Ok("sk-test-9f8e7d6c5b4a".into()),
        });
        let redacted = config.redacted();
        let json = serde_json::to_string(&redacted).unwrap();
        assert!(json.contains("***REDACTED***"), "{json}");
        assert!(!json.contains("sk-test-9f8e7d6c5b4a"), "{json}");
    }

    /// web_fetch is always enabled (no key dependency).
    #[test]
    fn web_fetch_config_is_always_enabled() {
        assert!(web_fetch_config_default(std::path::Path::new(".")).is_enabled());
    }

    /// 355 批（2026-10-25，审查条目 3）能力清单面补全钉——旧「8 工具」
    /// 口径改判：清单＝toolset 8（derived/declared）∪ browser 2（derived/
    /// gated）∪ loop 侧策展 4（curated；blackboard_read declared、其余三
    /// 件 R1 封存 sealed）。策展条目 params_schema 必须 null（宁缺毋假），
    /// 派生条目必须带真 schema。
    #[tokio::test]
    async fn capability_list_covers_toolset_browser_and_curated_loop_tools() {
        let tmp = std::env::temp_dir().join(format!("orz-capability-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let data = capability_list(&tmp).expect("capability_list builds");
        let tools = data["tools"].as_array().expect("tools array");
        let entry = |name: &str| -> serde_json::Value {
            tools
                .iter()
                .find(|t| t["name"] == name)
                .unwrap_or_else(|| panic!("tool {name} must be listed"))
                .clone()
        };
        // ① toolset 八件：派生 schema、恒在面。
        for name in [
            "run_terminal_cmd",
            "read_file",
            "grep",
            "search_replace",
            "web_search",
            "web_fetch",
            "get_task_output",
            "kill_task",
        ] {
            let e = entry(name);
            assert_eq!(e["schema_source"], "derived", "{name}");
            assert_eq!(e["availability"], "declared", "{name}");
            assert!(
                !e["params_schema"].is_null(),
                "{name} must carry the real schema"
            );
        }
        // ② browser 两件：host 车道真 schema，门控如实标注。
        for name in ["browser_read", "browser_control"] {
            let e = entry(name);
            assert_eq!(e["schema_source"], "derived", "{name}");
            assert_eq!(e["availability"], "gated", "{name}");
            assert_eq!(e["kind"], "read", "{name} is ReadOnly-classed");
            assert_eq!(e["readonly"], true);
            assert!(
                !e["params_schema"].is_null(),
                "{name} must carry the real schema"
            );
        }
        // ③ loop 侧五件：策展——schema 置 null，不虚构。
        let blackboard = entry("blackboard_read");
        assert_eq!(blackboard["schema_source"], "curated");
        assert_eq!(blackboard["availability"], "declared");
        assert_eq!(blackboard["kind"], "read");
        assert_eq!(blackboard["readonly"], true);
        assert!(blackboard["params_schema"].is_null());
        assert!(!blackboard["one_line_usage"].as_str().unwrap().is_empty());
        let scout = entry("spawn_scout");
        assert_eq!(scout["schema_source"], "derived");
        assert_eq!(scout["availability"], "declared");
        assert_eq!(scout["kind"], "read");
        assert_eq!(scout["readonly"], true);
        assert!(!scout["params_schema"].is_null());
        assert_eq!(
            scout["params_schema"]["properties"]["task"]["type"],
            "string"
        );
        assert!(scout["params_schema"]["properties"]["scope"].is_object());
        assert_eq!(
            scout["params_schema"],
            orz_loop::spawn_scout_tool_def().parameters,
            "spawn_scout schema must be the loop single source"
        );
        assert!(!scout["one_line_usage"].as_str().unwrap().is_empty());
        for name in ["run_tests", "pdf_read", "project_doc_index"] {
            let e = entry(name);
            assert_eq!(e["schema_source"], "curated", "{name}");
            assert_eq!(e["availability"], "sealed", "{name}（R1 封存休眠）");
            assert!(e["params_schema"].is_null(), "{name} 不虚构 schema");
        }
        // 机械判定一致性：run_tests = LocalMutation → write、需审批。
        assert_eq!(entry("run_tests")["kind"], "write");
        assert_eq!(entry("run_tests")["readonly"], false);
        assert_eq!(entry("run_tests")["needs_approval"], true);
        // 清单总数＝8+2+5；web_search 凭据面保持如实缺省。
        assert_eq!(tools.len(), 15, "toolset 8 + browser 2 + curated 5");
        assert_eq!(data["web_search_credentials"], false);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 355 批（2026-10-25，审查条目 3）：coverage 单源非空且如实点名四族
    /// 覆盖形态（derived/gated/curated/sealed）与未覆盖边界（0dr）。
    #[test]
    fn capability_coverage_names_every_face_honestly() {
        for needle in [
            "build_toolset",
            "gated",
            "CURATED",
            "spawn_scout",
            "R1-sealed",
            "NOT covered",
            "blackboard_write",
            "0dr",
        ] {
            assert!(
                CAPABILITY_COVERAGE.contains(needle),
                "coverage must mention {needle}"
            );
        }
    }

    /// 355 批（2026-10-25，审查条目 3）：envelope_for 把 coverage 载入
    /// meta（capabilities 面）；None 序列化为 null（inspect 四面形态）。
    #[test]
    fn envelope_for_carries_coverage_in_meta() {
        let with = crate::inspect::envelope_for(
            &serde_json::json!({"x": 1}),
            7,
            Some("cov-text".to_string()),
        );
        assert_eq!(with["meta"]["coverage"], "cov-text");
        assert_eq!(with["meta"]["took_ms"], 7);
        let without = crate::inspect::envelope_for(&serde_json::json!({"x": 1}), 7, None);
        assert_eq!(without["meta"]["coverage"], serde_json::Value::Null);
    }

    /// GAP-WEB-SEARCH-SEMAPHORE (2026-08-10): the semaphore matches the
    /// `web_search` family — the exact name plus `_*` variants (mirror of
    /// `relay::is_web_retrieval_tool`'s search half, so a variant spelling
    /// cannot dodge the gate) — and nothing else. `web_fetch` is NOT gated
    /// (ADR-0010 §3.7.7 limits only web_search).
    #[test]
    fn is_web_search_tool_matches_search_family_only() {
        assert!(is_web_search_tool("web_search"));
        assert!(is_web_search_tool("web_search_arxiv_paper"));
        assert!(is_web_search_tool("web_search_custom"));
        // web_fetch family stays ungated; host/retrieval tools never acquire.
        assert!(!is_web_search_tool("web_fetch"));
        assert!(!is_web_search_tool("web_fetch_page"));
        assert!(!is_web_search_tool("project_doc_index"));
        assert!(!is_web_search_tool("browser_read"));
        assert!(!is_web_search_tool("read_file"));
        assert!(!is_web_search_tool("bash"));
        // Prefix boundary: the underscore separates the family.
        assert!(!is_web_search_tool("web_searchX"));
        assert!(!is_web_search_tool("web_searchx"));
    }

    /// FUS-RETRIEVAL-MECH B-1 (2026-08-13): only `web_search` fills the
    /// structured seam — its citation URLs ride as `{"citations": [...]}`;
    /// empty citations and every other tool stay `None` (no empty pool, no
    /// accidental structured data outside the designed channel).
    #[test]
    fn structured_from_output_carries_web_search_citations_only() {
        use orz_tools::types::output::{TextOutput, ToolOutput, WebSearchOutput};

        let ws = ToolOutput::WebSearch(WebSearchOutput {
            query: "q".into(),
            content: "snippet".into(),
            citations: vec!["https://a.example".into(), "https://b.example".into()],
            allowed_domains: None,
            pre_formatted: None,
            browser_serp: None,
        });
        let structured = structured_from_output(&ws).expect("citations payload");
        assert_eq!(structured["citations"][0], "https://a.example");
        assert_eq!(structured["citations"][1], "https://b.example");
        assert!(structured.get("browser_serp").is_none());

        let empty = ToolOutput::WebSearch(WebSearchOutput {
            query: "q".into(),
            content: "no results".into(),
            citations: vec![],
            allowed_domains: None,
            pre_formatted: None,
            browser_serp: None,
        });
        assert!(structured_from_output(&empty).is_none());

        // 0bv（2026-09-26）：车道用量事实独立于引用池——citations 空但事实
        // 在场时照传（loop 单账本结算的读数面）。
        let facts_only = ToolOutput::WebSearch(WebSearchOutput {
            query: "q".into(),
            content: "browser lane".into(),
            citations: vec![],
            allowed_domains: None,
            pre_formatted: None,
            browser_serp: Some(orz_tools::types::resources::BrowserSerpFacts {
                navigations: 2,
                delivered_by_browser: true,
                engine: Some("bing".into()),
                session_used: 3,
                session_cap: 40,
            }),
        });
        let structured = structured_from_output(&facts_only).expect("lane facts");
        assert_eq!(structured["browser_serp"]["navigations"], 2);
        assert_eq!(structured["browser_serp"]["delivered_by_browser"], true);
        assert_eq!(structured["citations"].as_array().map(Vec::len), Some(0));

        let other = ToolOutput::Text(TextOutput {
            text: "x".into(),
            consumed_completion_task_id: None,
        });
        assert!(structured_from_output(&other).is_none());
    }
}

#[cfg(test)]
mod config_tests {
    use super::*;

    fn parse_gate(toml_src: &str) -> Option<usize> {
        // Document deserializer (`Value::from_str` only parses a single value
        // expression, not a full TOML document with table headers).
        let Ok(value) = toml::from_str::<toml::Value>(toml_src) else {
            return None;
        };
        read_file_coarse_gate_from_config(&value)
    }

    /// ORZ-LARGE-FILE-READ-CONTRACT (P3-1) + TER T1.10 (W-F13a):
    /// `[toolset.read_file] coarse_gate_bytes` parses from the effective
    /// config and is clamped to 8–64 KiB exactly like the env 口子.
    #[test]
    fn read_file_coarse_gate_from_config_parses_and_clamps() {
        assert_eq!(parse_gate(""), None, "absent section");
        assert_eq!(
            parse_gate("[toolset.read_file]\ncoarse_gate_bytes = 8192\n"),
            Some(8 * 1024)
        );
        assert_eq!(
            parse_gate("[toolset.read_file]\ncoarse_gate_bytes = 16384\n"),
            Some(16 * 1024)
        );
        assert_eq!(
            parse_gate("[toolset.read_file]\ncoarse_gate_bytes = 1\n"),
            Some(8 * 1024),
            "below minimum clamps up"
        );
        assert_eq!(
            parse_gate("[toolset.read_file]\ncoarse_gate_bytes = 65536\n"),
            Some(64 * 1024),
            "above maximum clamps down"
        );
        assert_eq!(
            parse_gate("[toolset.read_file]\ncoarse_gate_bytes = 200000\n"),
            Some(64 * 1024),
            "64 KiB is the T1.10 ceiling"
        );
        assert_eq!(
            parse_gate("[toolset.read_file]\ncoarse_gate_bytes = \"16k\"\n"),
            None,
            "non-integer is ignored"
        );
        assert_eq!(
            parse_gate("[toolset]\nread_file = {}\n"),
            None,
            "empty read_file table is ignored"
        );
    }

    /// THIN-HARNESS-REDESIGN §4.6 审查处理 (2026-08-27) +
    /// THIN-HARNESS-REDESIGN-V2 §9.7 (2026-08-29 S5-2) + 0dh S2 (2026-10-18,
    /// ADR-0010 §14.87)：run_terminal_cmd 的分层超时与中间回报配置——
    /// `enabled_background` / `auto_background_on_timeout` 自 TER T1.1 起由
    /// BashParams struct/serde 默认（true）单一提供（此处不注入，缺省即
    /// true），`foreground_block_budget_ms` 自 TER T1.2 起由 BashParams
    /// struct/serde 默认（180_000，满 180s 后台化并返回一次中间状态）
    /// 单一提供（此处不注入，缺省经 serde 解析即 180_000）、
    /// `hide_background_input=false` 自 0dh S2 起显式注入（TER T1.3 封闭面
    /// 受控重开——`is_background` 进模型面 schema；库层缺省 true 不变）、
    /// `allow_background_operator=false`（封掉 `&`）、
    /// `timeout_secs=600`（程序/脚本缺省；普通命令 300s 由宿主逐调用
    /// 注入；TER T1.4 起只作 auto-bg deadline 引用）、
    /// `max_timeout_secs=900`（模型可传上限；TER T1.4 起同样只作上限
    /// 引用）。配置键名与
    /// BashParams serde 字段一致（未知键静默 no-op，必须逐字匹配）。
    #[test]
    fn run_terminal_cmd_params_s5_2_layered_timeout_and_mid_run() {
        let params = run_terminal_cmd_tool_params().expect("params present");
        assert_eq!(
            params.get("foreground_block_budget_ms"),
            None,
            "TER T1.2: budget no longer injected — BashParams resident default is the single source"
        );
        // 单一生效源联检：无注入时把主线 params 交给 BashParams serde，
        // 缺省键必须收敛为 180_000。
        let parsed: orz_tools::implementations::grok_build::bash::BashParams =
            serde_json::from_value(serde_json::Value::Object(params.clone()))
                .expect("mainline params parse into BashParams");
        assert_eq!(
            parsed.foreground_block_budget_ms,
            Some(180_000),
            "TER T1.2: omitted budget must resolve to the 180s resident default"
        );
        assert!(
            !parsed.hide_background_input,
            "0dh S2 (ADR §14.87): explicit injection reopens the is_background model surface"
        );
        assert_eq!(
            params.get("allow_background_operator"),
            Some(&serde_json::Value::Bool(false)),
            "explicit `&` backgrounding stays closed"
        );
        assert_eq!(
            params.get("hide_background_input"),
            Some(&serde_json::Value::Bool(false)),
            "0dh S2: the reopen is an explicit host injection, not a library default flip"
        );
        assert_eq!(
            params.get("timeout_secs"),
            Some(&serde_json::Value::from(600.0)),
            "program/script omit-default command timeout"
        );
        assert_eq!(
            params.get("max_timeout_secs"),
            Some(&serde_json::Value::from(900.0)),
            "model-passed timeout ceiling raised to 900s"
        );
        assert!(
            params.get("enabled_background").is_none()
                && params.get("auto_background_on_timeout").is_none(),
            "TER T1.1/T1.2: flags + budget come from BashParams resident defaults, \
             no redundant mainline injection"
        );
        // 键名逐字匹配 BashParams 字段（未知键会被静默忽略，防拼写漂移）。
        for key in [
            "allow_background_operator",
            "hide_background_input",
            "timeout_secs",
            "max_timeout_secs",
        ] {
            assert!(params.contains_key(key), "param key {key} present");
        }
    }

    /// THIN-HARNESS-REDESIGN-V2 §9.7 (2026-08-29 S5-2)：两档默认超时的
    /// 机械分类——程序/脚本 600s、普通 300s；模型显式 timeout 覆盖不受影响。
    #[test]
    fn terminal_tier_classifies_program_vs_ordinary() {
        // 程序/脚本类 → 600s
        for cmd in [
            "python train.py --epochs 100",
            "python3 -m pytest tests/",
            "node server.js",
            "npm run build",
            "cargo build --release",
            "make -j8",
            "pip install -r requirements.txt",
            "bash setup.sh",
            "sh ./install.sh",
            "powershell -File build.ps1",
            "cmd /c build.bat",
            "docker build -t app .",
            "apt-get install -y r-base",
            "./scripts/run_tests.sh",
            "java -jar app.jar",
            "go test ./...",
            "pytest -q tests/test_x.py",
        ] {
            assert_eq!(
                terminal_tier_default_timeout_ms(cmd),
                600_000,
                "program/script default for: {cmd}"
            );
        }
        // 普通命令 → 300s
        for cmd in [
            "dir",
            "echo hello",
            "ls -la",
            "git status",
            "curl -s https://example.com",
            "sleep 100",
            "wget -O out.bin https://example.com/x",
            "env",
            "",
            "   ",
        ] {
            assert_eq!(
                terminal_tier_default_timeout_ms(cmd),
                300_000,
                "ordinary default for: {cmd:?}"
            );
        }
    }

    /// THIN-HARNESS-REDESIGN-V2 §9.7 (2026-08-29 S5-2)：默认超时注入——
    /// 模型未传 timeout 时按命令形态注入两档；显式 timeout 原样保留。
    #[test]
    fn inject_terminal_default_timeout_respects_class_and_override() {
        let ordinary = inject_terminal_default_timeout(serde_json::json!({
            "command": "echo hello",
            "description": "x",
        }));
        assert_eq!(ordinary["timeout"], serde_json::json!(300_000u64));

        let program = inject_terminal_default_timeout(serde_json::json!({
            "command": "python train.py",
            "description": "x",
        }));
        assert_eq!(program["timeout"], serde_json::json!(600_000u64));

        // 显式 timeout（含 0）不被覆盖。
        let explicit = inject_terminal_default_timeout(serde_json::json!({
            "command": "python train.py",
            "timeout": 120_000,
        }));
        assert_eq!(explicit["timeout"], serde_json::json!(120_000u64));
        let zero = inject_terminal_default_timeout(serde_json::json!({
            "command": "python train.py",
            "timeout": 0,
        }));
        assert_eq!(zero["timeout"], serde_json::json!(0u64));

        // 0ea S1（B4）：后台省略 timeout 不注入（omitted 保持 None＝无上限）。
        let bg = inject_terminal_default_timeout(serde_json::json!({
            "command": "python train.py",
            "description": "x",
            "is_background": true,
        }));
        assert!(
            bg.get("timeout").is_none(),
            "is_background=true 不得注入 600000: {bg}"
        );
        // 模型常见的 lenient 布尔形态（字符串 "true"）同判。
        let bg_str = inject_terminal_default_timeout(serde_json::json!({
            "command": "python train.py",
            "is_background": "true",
        }));
        assert!(bg_str.get("timeout").is_none(), "{bg_str}");
        // 显式 false 仍按命令形态注入。
        let fg = inject_terminal_default_timeout(serde_json::json!({
            "command": "python train.py",
            "is_background": false,
        }));
        assert_eq!(fg["timeout"], serde_json::json!(600_000u64));
        // 后台显式正数 timeout 原样保留（模型显式选择的墙钟）。
        let bg_explicit = inject_terminal_default_timeout(serde_json::json!({
            "command": "python train.py",
            "is_background": true,
            "timeout": 120_000,
        }));
        assert_eq!(bg_explicit["timeout"], serde_json::json!(120_000u64));
        // 后台显式 0（无上限）不被覆盖成缺省注入值。
        let bg_zero = inject_terminal_default_timeout(serde_json::json!({
            "command": "python train.py",
            "is_background": true,
            "timeout": 0,
        }));
        assert_eq!(bg_zero["timeout"], serde_json::json!(0u64));

        // 无 command 时保持原样。
        let no_cmd = inject_terminal_default_timeout(serde_json::json!({}));
        assert!(no_cmd.get("timeout").is_none());
    }

    /// THIN-HARNESS-REDESIGN-V2 §9.7 (2026-08-29 S5-2)：mid_run 结构化映射
    /// ——run_terminal_cmd 自动后台化结果携带 pid/output_file/total_bytes/
    /// task_id；其余工具与形态为 None（无文本判定）。
    #[test]
    fn terminal_mid_run_from_output_maps_backgrounded_start() {
        use orz_tools::types::output::{BackgroundTaskStarted, ToolOutput};
        let bg = ToolOutput::BackgroundTaskStarted(BackgroundTaskStarted {
            task_id: "call-t1".into(),
            task_type: "bash".into(),
            output_file: "/tmp/terminal/call-t1.log".into(),
            status: "running".into(),
            command: "python train.py".into(),
            summary: "still running".into(),
            retrieval_hint: String::new(),
            pre_formatted: Some("report".into()),
            pid: Some(42),
            total_bytes: Some(8192),
        });
        let mid = terminal_mid_run_from_output("run_terminal_cmd", &bg).expect("mid_run");
        assert_eq!(mid.task_id, "call-t1");
        assert_eq!(mid.pid, Some(42));
        assert_eq!(mid.output_file, "/tmp/terminal/call-t1.log");
        assert_eq!(mid.total_bytes, Some(8192));

        assert!(terminal_mid_run_from_output("read_file", &bg).is_none());
        let text = ToolOutput::Text(orz_tools::types::output::TextOutput {
            text: "ok".into(),
            consumed_completion_task_id: None,
        });
        assert!(terminal_mid_run_from_output("run_terminal_cmd", &text).is_none());
    }
}
