//! ACP JSON-RPC stdio server — the entry point for the agent communication protocol.
//!
//! Uses `agent-client-protocol` 0.10.4 + `xai-acp-lib` for gateway/channels.
//! Implements `session/new` and `session/prompt` methods.
//! Delegates agent turns to `orz_loop::AgentLoopController` via the `LoopHost` trait.
//!
//! Phase 1: scaffold — session/new + session/prompt with stub gateway.
//! Full ACP lifecycle (tool calls, permissions, notifications) in Phase 2.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use orz_assurance::lif::{DomainSpike, TemporalSessionSnapshot};
use orz_assurance::{EventTrack, EventType, JournalRecorderError, Redaction, RunEvent};
use orz_loop::AgentLoopController;
use orz_loop::acaf::AcafClient;
use orz_loop::blackboard::{Blackboard, ExternalRetSection, InternalRetSection};
use orz_loop::controller::RetrievalMode;
use orz_loop::gateway::model::{Message, Role};
use orz_loop::orientation::OrientationSessionState;
use orz_loop::prompt::{STATUS_LINE_PREFIX, is_generated_injected_block};
use orz_workspace::permission::PermissionHookTransport;

use agent_client_protocol as acp;
use flate2::Compression;
use flate2::write::GzEncoder;
use fs2::FileExt;
use serde::{Deserialize, Serialize};

use crate::permission::PermissionPolicy;
use crate::session::{SessionError, bootstrap_session};
use crate::session_ops::{CloseReason, ReleaseOutcome, SessionHost, SessionOutcome, SessionState};

/// Errors from the ACP server layer.
#[derive(Debug, thiserror::Error)]
pub enum AcpError {
    #[error("session error: {0}")]
    Session(#[from] SessionError),
    #[error("agent loop error: {0}")]
    AgentLoop(#[from] orz_loop::controller::AgentLoopError),
    #[error("session not found: {0}")]
    SessionNotFound(String),
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    #[error("host error: {0}")]
    Host(String),
    /// 0dk S2（332）：传输无关的会话生命周期错误（close/state/delete）。
    /// 线格式由 ACP 适配器映射到 -32010..-32014 + `data` 四要素。
    #[error("session lifecycle: {0}")]
    SessionLifecycle(#[from] crate::session_ops::SessionError),
}

/// 0dk S2（332）：会话表默认上限（设计 §8）。
pub const DEFAULT_SESSION_CAP: usize = 32;
/// `ORZ_SESSION_CAP`：正整数＝上限，`0`＝不限；非法值回落默认并告警。
pub const SESSION_CAP_ENV: &str = "ORZ_SESSION_CAP";

fn session_cap_from_env() -> usize {
    let Ok(raw) = std::env::var(SESSION_CAP_ENV) else {
        return DEFAULT_SESSION_CAP;
    };
    match raw.trim().parse::<usize>() {
        Ok(cap) => cap,
        Err(_) => {
            tracing::warn!(
                value = raw,
                default = DEFAULT_SESSION_CAP,
                "{SESSION_CAP_ENV} must be a non-negative integer; using default"
            );
            DEFAULT_SESSION_CAP
        }
    }
}

/// Journal-recording error → ACP error (the ACP layer has no journal variant;
/// `SessionError::Journal` wraps the recorder error, mirroring `session.rs`).
fn acp_journal_error(e: JournalRecorderError) -> AcpError {
    AcpError::Session(SessionError::Journal(e))
}

/// 会话轴原点墙钟（P2-13 B1）：conversation-relative `t` = wall −
/// session_started_at（跨 prompt 单调）。
fn now_epoch_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Grill protocol template: `{cwd}/.gsa/grill/SKILL.md` when present, else
/// the built-in default (design §3 — 模板可覆盖，改模板不发版).
fn load_grill_template(cwd: &Path) -> String {
    let custom = cwd.join(".gsa").join("grill").join("SKILL.md");
    match std::fs::read_to_string(&custom) {
        Ok(s) if !s.trim().is_empty() => s,
        _ => DEFAULT_GRILL_TEMPLATE.to_string(),
    }
}

/// Append one grill round to the session JSONL (`{episode, turn,
/// user_input, response, error?, timestamp}`). Best-effort sync write —
/// grill turns are user-paced; a failed write must not fail the turn (the
/// conversation itself is the source of truth), but the failure is
/// surfaced via tracing (2026-08-08 review D2-9).
fn append_grill_record(
    log_path: &Path,
    episode: u32,
    turn: u64,
    user_input: &str,
    response: &str,
    error: Option<&str>,
) {
    if let Some(parent) = log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
    {
        Ok(mut f) => {
            let mut record = serde_json::json!({
                "episode": episode,
                "turn": turn,
                "user_input": user_input,
                "response": response,
                "timestamp": orz_assurance::clock::now(),
            });
            if let Some(err) = error {
                record["error"] = serde_json::json!(err);
            }
            // 0p S2 复审 P2 修复（B5 第 5 漏斗，2026-09-07）：grill 会话
            // 记录落卷（`.gsa/grill/*.jsonl`）接 orz-secrets 机械脱敏。
            orz_secrets::redact_json_string_values(&mut record);
            let _ = writeln!(f, "{record}");
        }
        Err(e) => tracing::warn!("grill JSONL append failed: {e}"),
    }
}

/// Terminal record — `/grill-finish` archives the session with the
/// "shared understanding reached" summary + locked decision list.
fn append_grill_terminal(log_path: &Path, episode: u32, summary: &str) {
    if let Some(parent) = log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
    {
        Ok(mut f) => {
            let mut record = serde_json::json!({
                "terminal": "finished",
                "episode": episode,
                "summary": summary,
                "timestamp": orz_assurance::clock::now(),
            });
            // 0p S2 复审 P2 修复（B5 第 5 漏斗，2026-09-07）：同 grill 记录。
            orz_secrets::redact_json_string_values(&mut record);
            let _ = writeln!(f, "{}", record);
        }
        Err(e) => tracing::warn!("grill JSONL terminal append failed: {e}"),
    }
}

/// Chain-aware event recorder for host-authored runs (restore). Mirrors the
/// loop's `EventWriter` (seal → record → advance) for the few events a
/// host-initiated run writes after bootstrap's `run_preflight`.
struct RunRecorder<'a> {
    journal: &'a JournalRecorder,
    run_id: String,
    manifest_sha256: String,
    seq: u64,
    prev_hash: Option<String>,
}

impl<'a> RunRecorder<'a> {
    fn new(
        journal: &'a JournalRecorder,
        run_id: &str,
        manifest_sha256: &str,
        seq: u64,
        prev_hash: Option<String>,
    ) -> Self {
        Self {
            journal,
            run_id: run_id.to_string(),
            manifest_sha256: manifest_sha256.to_string(),
            seq,
            prev_hash,
        }
    }

    async fn record(
        &mut self,
        event_type: EventType,
        payload: serde_json::Value,
    ) -> Result<(), JournalRecorderError> {
        let event = RunEvent::new_v02(
            self.run_id.clone(),
            self.seq,
            event_type,
            self.manifest_sha256.clone(),
            self.prev_hash.clone(),
            EventTrack::V02.payload_schema_id().into(),
            payload,
            Redaction::None,
            orz_assurance::clock::now(),
        );
        // 0v-C（2026-09-12）：不在漏斗外预封印——记录器先做 payload 脱敏
        // （sk-shape / URL 归一化等确定性改写）再封印，并返回**落盘**哈希。
        // 链只能串这个哈希（调用方自算的是未改写形态，重放报
        // `previous hash mismatch`）。
        // Only advance the chain link after the write is accepted (a refused
        // append must not pollute the caller's bookkeeping — 2026-08-04
        // review P2-7 precedent).
        match self.journal.record_async(event).await {
            Ok(event_hash) => {
                self.prev_hash = Some(event_hash);
                self.seq += 1;
                Ok(())
            }
            Err(JournalRecorderError::DegradedDropped {
                sequence,
                event_type,
            }) => {
                // 0z S2 review F-C-4 (2026-09-13): a degraded-mode refusal is
                // the skeleton contract, not an integrity violation — the run
                // must still reach its enumerable terminal shape. For a
                // terminal event the writer either landed it (skeleton filter
                // admits terminal rows) or wrote the TERMINAL.json sidecar;
                // for any other event the row was intentionally not written.
                // Either way the caller's chain bookkeeping stays untouched
                // and the run proceeds (mirror of EventWriter::record in
                // orz-loop/controller.rs).
                tracing::warn!(
                    sequence,
                    event_type,
                    "RunRecorder: journal degraded mode dropped an event;                      chain bookkeeping untouched"
                );
                Ok(())
            }
            Err(e) => Err(e),
        }
    }
}

/// Payload-friendly scope strings: worktree-relative, `/`-separated (the
/// store's own manifest format). Only relative paths reach this on a
/// success path — the store rejects absolute paths and `..` escapes
/// fail-closed before any write — so the caller's paths are joined
/// verbatim. (2026-08-05 review P3-4: future protocol entries must filter
/// empty/absolute scope items before calling.)
fn scope_strings(scope: &[PathBuf]) -> Vec<String> {
    scope
        .iter()
        .map(|p| {
            p.components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/")
        })
        .collect()
}

/// Per-session metadata. Journals are per-**run** (one per prompt), so the
/// session itself holds no journal — each `session/prompt` bootstraps a fresh
/// run with its own hash-chained journal.
struct StoredSession {
    base_dir: PathBuf,
    /// 318 P1-A7: OS-held advisory lease for this session's writable
    /// attachment. Dropped (and released by the OS) on close_session or
    /// process death, so a second process cannot race the same journals.
    _lease: std::fs::File,
    trust_policy: crate::session::TrustPolicy,
    /// Per-session permission policy (slice #16): a codex thread created with
    /// `sandbox: "read-only"` runs every prompt under `PermissionPolicy::ReadOnly`
    /// — session == thread on the codex surface, so the policy rides the
    /// session object and coexists with Interactive threads sharing the server.
    policy: PermissionPolicy,
    /// Prompt counter — each prompt gets a unique run id (`RUN-{suffix}-{n}`).
    prompt_count: u64,
    /// Restore counter — each user-initiated restore is its own run with a
    /// distinct prefix (`RST-{suffix}-{n}`), so it can neither collide with
    /// prompt run ids nor desync the TUI's `run_dir_for_next_prompt` (which
    /// derives the next prompt's dir from the prompt counter; slice #8).
    restore_count: u64,
    /// GAP-INQUIRY-SPLIT (2026-08-09): session-level orientation state
    /// (ADR-0010 §4.2 — 7-round counter, persisted across prompts AND
    /// process restarts via the `{cwd}/.gsa/orientation/<session8>.json`
    /// sidecar; only an actual fire resets it). Taken out during a run,
    /// written back afterwards.
    orientation: Option<OrientationSessionState>,
    /// GAP-RETRIEVAL-TOOLS (2026-08-10) + 0t (2026-09-09, ADR-0010 §14.65):
    /// the retrieval enable-gate + activation snapshot — persisted across
    /// prompts AND process restarts via
    /// `{cwd}/.gsa/activations/<session8>.json`. Taken out during a run,
    /// written back afterwards (orientation pattern). 三值检索模式已退役，
    /// 快照只承载独立启用门（retrieval_enabled）；per-role activation
    /// state rides the same file (S4).
    activation_snapshot: Option<StoredActivationSnapshot>,
    /// local_browser (2026-08-10): the session's browser lane handle —
    /// survives across runs (the process stays up on its isolated profile;
    /// re-injected into each run's host by the capability probe). Shut down
    /// (process tree kill + profile-dir best-effort delete) on
    /// `close_session`.
    browser: Option<crate::local_browser::SharedBrowser>,
    /// 0dh S2-R (2026-10-18, ADR-0010 §14.87): the session's terminal
    /// backend — the terminal actor is the sole owner of background-task
    /// state (task table, output cursors, per-call Job handles), so it must
    /// outlive the per-prompt host rebuild for background tasks to survive
    /// across runs. Mirrors the browser lane: re-injected into each run's
    /// host by `build_host`; torn down on `close_session` (backend cancel →
    /// actor `shutdown_all` reaps session-owned tasks) or when the host
    /// process exits (OS closes the Job handles → KILL_ON_JOB_CLOSE).
    terminal_backend: Arc<orz_tools::computer::local::LocalTerminalBackend>,
    /// GAP-CONVERSATION-RESTORE (2026-08-10) + P2-13 B1 会话化基础
    /// (2026-09-03): the session continuation — conversation messages +
    /// 黑板 live 视图 + LIF 会话轴（round/域机器/会话起始墙钟）。跨
    /// prompt 与进程重启经 `{cwd}/.gsa/conversations/<session8>.json`
    /// 侧车持久化（in-session copy = authoritative；sidecar best-effort）。
    /// Taken out during a run, written back on success (orientation
    /// pattern——失败 run 不写回，下一 prompt 回退侧车 pre-run 内容)。
    continuation: Option<StoredConversation>,
    /// 0di（2026-10-18，ADR-0010 §14.88）：会话级中途补充队列——运行中经
    /// ext 方法 `_orz/queue_append` 排队的用户输入；`build_host` 注入每轮
    /// host（`OrzHost::with_supplement_queue`），loop 主车道 loop-top drain
    /// （下一次 LLM 调用边界投递）。队列跨 run 存活（cancel 不清队）；
    /// close_session/进程退出即灭（会话域锚点与 terminal backend 一致）。
    supplement_queue: Arc<crate::SupplementQueue>,
    /// 0dk S2（332）：LRU 驱逐刻度——prompt 起点刷新。`close` 与容量驱逐
    /// 只按「最近一次 prompt」排序，创建时刻只作同刻兜底。
    last_prompt_at: Instant,
    /// 0dk S2（332）：close/evict 已登记。prompt 与第二次 close 必须让路
    /// （返回 busy/invalid_state），保证「不半关闭」（设计 §6.3）。
    closing: bool,
}

/// GAP-RETRIEVAL-TOOLS (2026-08-10) + 0t (2026-09-09, ADR-0010 §14.65):
/// the persisted retrieval enable-gate + activation snapshot. 三值检索模式
/// γ 退役后只持久化 `retrieval_enabled`（独立启用门）；旧侧车中的
/// `retrieval_mode` 字段经 [`legacy_retrieval_mode`] 兼容读取（非 off 旧值
/// ⇒ 启用），新写不再产出该字段。S4 (activation persistence) fills
/// `next_seq`/`activations`. Same sidecar discipline as the orientation
/// counter: best-effort persist, corrupt → warn, take-out only after every
/// fallible step.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredActivationSnapshot {
    schema_version: String,
    session_id: String,
    /// 0t + 2026-10-17 用户令: 独立检索启用门（**缺省开**；显式关仍可）。
    /// 旧侧车（无此字段）由 [`load_activation_sidecar`] 按 legacy
    /// `retrieval_mode` 归一化；会话创建时该字段一律由调用方传入的门值
    /// 覆盖（即每个会话的最终门值＝本次解析值，侧车只作存档）。
    #[serde(default)]
    retrieval_enabled: bool,
    /// DEPRECATED 兼容字段：只读旧侧车的 `retrieval_mode` 旧值；新侧车
    /// 不写（skip_serializing_if）。不再有 lane 语义，仅用于启用门归一化。
    #[serde(
        default,
        rename = "retrieval_mode",
        skip_serializing_if = "Option::is_none"
    )]
    legacy_retrieval_mode: Option<RetrievalMode>,
    /// S4: per-role activation sequence counters (`activation_id` suffixes).
    #[serde(default)]
    next_seq: HashMap<String, u32>,
    /// S4: live (non-Closed) activation states.
    #[serde(default)]
    activations: Vec<serde_json::Value>,
    /// THIN-HARNESS-REDESIGN R2a 审查处理 (P3-1, 2026-08-27)：检索分区
    /// 随快照持久化——PULL 模式下子代理全文不进主对话，跨 run 后分区是
    /// 模型唯一可追溯视图（journal/.gsa 对模型不可见）；下一 prompt /
    /// 进程重启时由 controller 重建。`None` = 该会话尚未产生该分区。
    #[serde(default)]
    internal_ret: Option<InternalRetSection>,
    #[serde(default)]
    external_ret: Option<ExternalRetSection>,
}

impl StoredActivationSnapshot {
    fn for_session(session_id: &str) -> Self {
        StoredActivationSnapshot {
            schema_version: "0.1.0-draft".to_string(),
            session_id: session_id.to_string(),
            // 2026-10-17 用户令：新会话缺省门值＝单源解析（缺省开）。
            retrieval_enabled: crate::retrieval_gate::retrieval_enabled_from_env(),
            legacy_retrieval_mode: None,
            next_seq: HashMap::new(),
            activations: Vec::new(),
            internal_ret: None,
            external_ret: None,
        }
    }
}

/// GAP-RETRIEVAL-TOOLS (2026-08-10): sidecar path for the session-level
/// activation snapshot — `{cwd}/.gsa/activations/<session8>.json` (mirrors
/// the orientation sidecar; an A-class `.gsa` write point, ADR-0009).
fn activation_sidecar_path(base_dir: &Path, session_id: &str) -> PathBuf {
    let suffix: String = session_id.chars().take(8).collect();
    base_dir
        .join(".gsa")
        .join("activations")
        .join(format!("{suffix}.json"))
}

/// Load the persisted activation snapshot. `None` = no sidecar yet.
/// Corrupt → warn, not silently discarded (orientation sidecar pattern).
fn load_activation_sidecar(base_dir: &Path, session_id: &str) -> Option<StoredActivationSnapshot> {
    let path = activation_sidecar_path(base_dir, session_id);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let raw: Option<serde_json::Value> = serde_json::from_str(&text).ok();
            let has_explicit_enable = raw
                .as_ref()
                .and_then(|v| v.get("retrieval_enabled"))
                .is_some();
            match serde_json::from_str::<StoredActivationSnapshot>(&text) {
                Ok(mut state) => {
                    // 0t (ADR-0010 §14.65): 旧侧车（无 retrieval_enabled 字段）
                    // 按 legacy retrieval_mode 归一化启用门——非 off 旧值 ⇒
                    // enabled（值不再区分车道）。
                    if !has_explicit_enable {
                        state.retrieval_enabled = state
                            .legacy_retrieval_mode
                            .as_ref()
                            .is_some_and(|m| m.enables_retrieval());
                    }
                    Some(state)
                }
                Err(e) => {
                    tracing::warn!(
                        "activation sidecar corrupt ({}): {e} — starting fresh",
                        path.display()
                    );
                    None
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            tracing::warn!(
                "activation sidecar unreadable ({}): {e} — starting fresh",
                path.display()
            );
            None
        }
    }
}

/// Persist the activation snapshot — best-effort (a read-only workspace must
/// never fail the run); failures are WARNED (orientation sidecar pattern).
/// 0p S2 B5（2026-09-07，ADR-0010 §14.61 设计 B5）：`.gsa` 侧车持久化的
/// 统一脱敏出口——序列化为 JSON 后对全部字符串值做 orz-secrets 机械脱敏
/// （sk-shape 等结构化形态 + 占位符替换，确定性），再落盘。key 不落卷是
/// 两段门放开的前提不变量；脱敏失败 = 不写盘（fail-closed，不落明文）。
fn scrubbed_json_pretty<T: serde::Serialize>(value: &T) -> Option<String> {
    let mut json = serde_json::to_value(value).ok()?;
    orz_secrets::redact_json_string_values(&mut json);
    serde_json::to_string_pretty(&json).ok()
}

fn persist_activation_sidecar(base_dir: &Path, session_id: &str, state: &StoredActivationSnapshot) {
    // 334（§3.3/§4.9）：删除墓碑是权威事实——在途 run 的收尾写也不得让
    // 已删会话的 activation 侧车复活。
    if session_tombstoned(base_dir, session_id) {
        tracing::warn!(
            session_id,
            "activation sidecar write skipped: session deleted (tombstone)"
        );
        return;
    }
    let path = activation_sidecar_path(base_dir, session_id);
    if let Some(parent) = path.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        tracing::warn!(
            "activation sidecar dir create failed ({}): {e}",
            parent.display()
        );
        return;
    }
    match scrubbed_json_pretty(state) {
        Some(json) => {
            if let Err(e) = std::fs::write(&path, json) {
                tracing::warn!("activation sidecar write failed ({}): {e}", path.display());
            }
        }
        None => tracing::warn!("activation sidecar scrub/serialize failed — not written"),
    }
}

/// GAP-CONVERSATION-RESTORE (2026-08-10): the session conversation sidecar —
/// `{cwd}/.gsa/conversations/<session8>.json` (same sidecar discipline as the
/// orientation/activation sidecars; an A-class `.gsa` write point, ADR-0009).
///
/// Privacy boundary: the file holds the FULL conversation in clear text,
/// including `reasoning_content` (DeepSeek multi-turn replay requires the
/// reasoning back on assistant declaration messages — missing it 400s, the
/// F-01 lesson). The sidecar is NOT the journal evidence face: ADR-0010
/// §5.4.6 restricts reasoning/credential/private-transcript text only from
/// the journal; this file is a local session artifact outside the run
/// evidence chain, retained by the 7-day retention sweep.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredConversation {
    schema_version: String,
    session_id: String,
    messages: Vec<Message>,
    /// P2-10 F2 §3.5 (I4, ADR-0010 §14.47): domain-switch spikes archived
    /// with the session sidecar — optional (`serde(default)` keeps old
    /// sidecars parseable, zero migration), cleared with the 7-day
    /// retention sweep, and rebuilt into the LIF engine's domain machine
    /// on cross-prompt restore. Subagent lanes never persist this.
    /// B1（2026-09-03）：新写入同时落 `lif`（精确机器快照）；本字段保留
    /// 为旧读者/旧侧车兼容（内容 = lif.spikes 的冗余投影）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    temporal_spikes: Option<Vec<DomainSpike>>,
    /// B1（2026-09-03，R5 conversation-relative 轴）：会话起始墙钟秒
    /// （epoch seconds）——LIF `t` 轴与会话相对的原点（t = wall −
    /// session_started_at，跨 prompt 单调）。`None` = legacy 侧车无
    /// 原点（沿用 run 起点近似）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_started_at: Option<f64>,
    /// B1：LIF 会话轴快照（决策轮计数 + 域机器 + spike 时间线），下个
    /// prompt 精确续接轮号与域机器。`None` = 尚无决策轮/legacy。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lif: Option<TemporalSessionSnapshot>,
    /// B1（P2-13 / 设计 §6）：黑板 live 视图随会话延续（每个成功 prompt
    /// 续载而非重建）。`None` = 尚无黑板内容（首 prompt 前/legacy）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    blackboard: Option<Blackboard>,
    /// 0bf ③（2026-09-22，用户令「和疲劳度绑在一起做加权，一起算一个
    /// 总值」）：**会话级负担档位**——已投递键（`["50", ...]`）。0bf 起
    /// 单键取代 0be 的 `fatigue_tiers_notified`/`complexity_tiers_notified`
    /// 两键（同梯档位 50/70/90：总值＝水位＋繁杂度增益）；旧侧车无本键 =
    /// 空（legacy 过渡面：可能重发一次，如实记录于 0bf 报告）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    burden_tiers_notified: Vec<String>,
    /// 动态上下文滑块 S1 修订批（v7，2026-09-15，设计 §3.5.1，用户裁定
    /// DP-16）：**会话级提醒水位**——已 fire 的实际上下文刻度键
    /// （`["500k", "900k"]`）。与黑板同族（先例 `fatigue_tiers_notified`）：
    /// 每级每会话一次、跨 prompt 延续、新会话从零开始、恢复不重发。
    /// prompt 起始经 `with_context_scale_notified` 注入 loop，run 成功后由
    /// controller 回写（SUCCESS-ONLY，同疲劳档位语义）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    context_scale_notified: Vec<String>,
    /// 0di（2026-10-18，ADR-0010 §14.88）：撤回审计日志——每次 recall 一条，
    /// 随侧车持久化（审计随工件：会话卷是 local session artifact、非 run
    /// evidence chain，recall 不建 RST run）。serde default＝旧侧车零迁移。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    recall_log: Vec<RecallRecord>,
    /// 2026-10-21 恢复修复：本对话源自 journal 机械重构（归档回退/无侧车
    /// 会话），不是原始侧车的零变换拷贝。装载时据此按当前重构规则重放一次
    /// journal——修正旧版本按字符串序排 run、保留无结果 tool_calls 的历史
    /// 产物；journal 已随归档删除时退化为就地配对修复。
    #[serde(default, skip_serializing_if = "is_false")]
    reconstructed_from_journal: bool,
    /// 0dx（2026-10-31，CONTEXT-CHECKPOINT-ERA）：本时代累计用量（调用数/
    /// prompt tokens）——run 尾 SUCCESS 写回时把 meter 增量计入（折叠时
    /// 清零换元）；旧侧车无此键 = 零（serde default，零迁移）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    era_usage: Option<orz_loop::era::EraUsage>,
    /// 0dx：待落账的时代事件载荷——裸 `/checkpoint` 不拉起 run，折叠产出的
    /// `era_boundary` 载荷随侧车待命，下一 run 的 `run_started` 后落账
    /// （SUCCESS 消费即清；失败 run 随续接包回退保留）。旧侧车无此键 = None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_era_event: Option<serde_json::Value>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// 0di：单次撤回的审计行（设计稿 D4）。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct RecallRecord {
    /// 撤回时刻（epoch 秒，浮点——与 session_started_at 同尺）。
    recalled_at: f64,
    /// 被撤回的用户消息序数（1-based，截断时的目标）。
    ordinal: u32,
    /// 截断移除的消息总数（含目标用户消息自身）。
    removed_messages: usize,
    /// 撤回后剩余消息数。
    remaining_messages: usize,
    /// 撤回时一并丢弃的未投递补充条数。
    dropped_supplements: usize,
}

impl StoredConversation {
    /// 全新会话（首 prompt 前）或 legacy 侧车缺字段时的补全构造：
    /// 黑板/lif/时间线为空，会话轴原点在缺失时取调用方给的当前墙钟。
    fn empty(session_id: &str, session_started_at: Option<f64>) -> Self {
        StoredConversation {
            schema_version: "0.2.0-draft".to_string(),
            session_id: session_id.to_string(),
            messages: Vec::new(),
            temporal_spikes: None,
            session_started_at,
            lif: None,
            blackboard: None,
            burden_tiers_notified: Vec::new(),
            context_scale_notified: Vec::new(),
            recall_log: Vec::new(),
            reconstructed_from_journal: false,
            era_usage: None,
            pending_era_event: None,
        }
    }

    /// run 成功后的完整续接包（对话 + LIF 快照 + 黑板 live 快照）。
    fn full(
        session_id: &str,
        messages: Vec<Message>,
        temporal: &TemporalSessionSnapshot,
        session_started_at: Option<f64>,
        blackboard: &Blackboard,
    ) -> Self {
        StoredConversation {
            schema_version: "0.2.0-draft".to_string(),
            session_id: session_id.to_string(),
            messages,
            // legacy 冗余投影（lif.spikes 同源），供旧读者与既有测试。
            temporal_spikes: if temporal.spikes.is_empty() {
                None
            } else {
                Some(temporal.spikes.clone())
            },
            session_started_at,
            lif: Some(temporal.clone()),
            blackboard: Some(blackboard.clone()),
            // 0bf ③：负担档位在 run 成功后由调用方回写（SUCCESS-ONLY）。
            burden_tiers_notified: Vec::new(),
            // v7（S1 修订批）：水位在 run 成功后由调用方按 controller 回写。
            context_scale_notified: Vec::new(),
            // 0di：recall 审计日志只在 recall 臂写入；run 写回臂不携带
            //（full 构造只装 messages/lif/blackboard，recall_log 由调用方
            // 从被截断的 continuation 转移）。
            recall_log: Vec::new(),
            reconstructed_from_journal: false,
            // 0dx：时代账面/待命载荷由调用方转移（take-out 现场带回）。
            era_usage: None,
            pending_era_event: None,
        }
    }
}

/// GAP-INQUIRY-SPLIT (2026-08-09): sidecar path for the session-level
/// orientation counter — `{cwd}/.gsa/orientation/<session8>.json` (mirrors
/// the grill log pattern; an A-class `.gsa` write point, ADR-0009).
fn orientation_sidecar_path(base_dir: &Path, session_id: &str) -> PathBuf {
    let suffix: String = session_id.chars().take(8).collect();
    base_dir
        .join(".gsa")
        .join("orientation")
        .join(format!("{suffix}.json"))
}

/// Load the persisted orientation counter (ADR-0010 §4.2 — recovery resumes
/// counting; only an actual fire resets). `None` = no sidecar yet.
/// Review P2-1 (2026-08-10): a corrupt sidecar is WARNED, not silently
/// discarded — silent failure would look like "restart resets the counter"
/// to an operator who never sees a crash.
fn load_orientation_sidecar(base_dir: &Path, session_id: &str) -> Option<OrientationSessionState> {
    let path = orientation_sidecar_path(base_dir, session_id);
    match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(state) => Some(state),
            Err(e) => {
                tracing::warn!(
                    "orientation sidecar corrupt ({}): {e} — starting the counter at 0",
                    path.display()
                );
                None
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            tracing::warn!(
                "orientation sidecar unreadable ({}): {e} — starting the counter at 0",
                path.display()
            );
            None
        }
    }
}

/// Persist the orientation counter — best-effort (a read-only workspace must
/// never fail the run; the in-session write is the authoritative path).
/// Review P2-1: failures are WARNED (same pattern as the grill JSONL).
fn persist_orientation_sidecar(base_dir: &Path, session_id: &str, state: &OrientationSessionState) {
    // 334（§3.3/§4.9）：同 activation——墓碑优先于在途 run 的收尾写。
    if session_tombstoned(base_dir, session_id) {
        tracing::warn!(
            session_id,
            "orientation sidecar write skipped: session deleted (tombstone)"
        );
        return;
    }
    let path = orientation_sidecar_path(base_dir, session_id);
    if let Some(parent) = path.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        tracing::warn!(
            "orientation sidecar dir create failed ({}): {e}",
            parent.display()
        );
        return;
    }
    match scrubbed_json_pretty(state) {
        Some(json) => {
            if let Err(e) = std::fs::write(&path, json) {
                tracing::warn!("orientation sidecar write failed ({}): {e}", path.display());
            }
        }
        None => tracing::warn!("orientation sidecar scrub/serialize failed — not written"),
    }
}

/// GAP-CONVERSATION-RESTORE (2026-08-10): sidecar path for the session
/// conversation — `{cwd}/.gsa/conversations/<session8>.json`.
fn conversation_sidecar_path(base_dir: &Path, session_id: &str) -> PathBuf {
    let suffix: String = session_id.chars().take(8).collect();
    base_dir
        .join(".gsa")
        .join("conversations")
        .join(format!("{suffix}.json"))
}

/// First unused ordinal for a durable run family (`RUN-<s8>-<n>` or
/// `RST-<s8>-<n>`). The run directory is the truth: a missing/corrupt sidecar
/// must never reset the counter and reuse an existing journal directory.
fn next_run_ordinal(base_dir: &Path, prefix: &str) -> Result<u64, String> {
    let runs = base_dir.join(".gsa").join("runs");
    let entries = match std::fs::read_dir(&runs) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => {
            return Err(format!(
                "cannot enumerate run ordinals ({}): {e}",
                runs.display()
            ));
        }
    };
    let mut max: Option<u64> = None;
    for entry in entries {
        let entry =
            entry.map_err(|e| format!("cannot read run entry ({}): {e}", runs.display()))?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Some(suffix) = name.strip_prefix(prefix) else {
            continue;
        };
        let Ok(ordinal) = suffix.parse::<u64>() else {
            continue;
        };
        max = Some(max.map_or(ordinal, |current| current.max(ordinal)));
    }
    Ok(max.map_or(0, |n| n.saturating_add(1)))
}

fn next_prompt_count(base_dir: &Path, session_id: &str) -> Result<u64, String> {
    let suffix: String = session_id.chars().take(8).collect();
    next_run_ordinal(base_dir, &format!("RUN-{suffix}-"))
}

fn next_restore_count(base_dir: &Path, session_id: &str) -> Result<u64, String> {
    let suffix: String = session_id.chars().take(8).collect();
    next_run_ordinal(base_dir, &format!("RST-{suffix}-"))
}

/// Session ids become path components through their 8-char prefix. Reject the
/// forms that can escape `conversations/` or alias an unrelated session before
/// any filesystem access.
fn validate_session_id(session_id: &str) -> Result<(), AcpError> {
    if session_id.is_empty()
        || session_id.len() > 128
        || session_id.contains('\0')
        || session_id.contains('/')
        || session_id.contains('\\')
        || session_id.contains("..")
        || session_id.contains(':')
        || session_id.contains('*')
        || session_id.contains('?')
        || session_id.contains('<')
        || session_id.contains('>')
        || session_id.contains('|')
        || session_id.contains('"')
        || session_id.chars().any(|c| c.is_control())
    {
        return Err(AcpError::InvalidRequest(format!(
            "invalid session id: {session_id:?}"
        )));
    }
    Ok(())
}

fn session_lease_path(base_dir: &Path, session_id: &str) -> PathBuf {
    // Use the full id here so this lock precisely represents one attachment.
    // The separate persistent s8-owner claim below intentionally rejects a
    // different full id before it can touch the legacy shared namespace.
    base_dir
        .join(".gsa")
        .join("sessions")
        .join(format!("{session_id}.lease"))
}

/// Persistent owner of the legacy 8-character storage namespace.
///
/// Conversation/orientation/activation sidecars and run journals predate the
/// full-id lease and are still keyed by `s8`.  The owner claim makes that
/// namespace single-owner while preserving the 8-character CLI surface.
#[derive(Debug, Serialize, Deserialize)]
struct SessionPrefixOwner {
    schema: String,
    session8: String,
    session_id: String,
}

fn session_prefix_owner_path(base_dir: &Path, session_id: &str) -> PathBuf {
    base_dir
        .join(".gsa")
        .join("sessions")
        .join(format!("{}.owner.json", session_key(session_id)))
}

fn session_prefix_owner_lock_path(base_dir: &Path, session_id: &str) -> PathBuf {
    base_dir
        .join(".gsa")
        .join("sessions")
        .join(format!("{}.owner.lock", session_key(session_id)))
}

fn legacy_artifact_session_ids(base_dir: &Path, session_id: &str) -> Vec<String> {
    let session8 = session_key(session_id);
    let mut ids = Vec::new();
    let mut collect_json_id = |path: PathBuf| {
        let Ok(bytes) = std::fs::read(path) else {
            return;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            return;
        };
        if let Some(id) = value.get("session_id").and_then(|v| v.as_str())
            && id != session8
            && !ids.iter().any(|known| known == id)
        {
            ids.push(id.to_string());
        }
    };

    collect_json_id(conversation_sidecar_path(base_dir, session_id));
    collect_json_id(orientation_sidecar_path(base_dir, session_id));
    collect_json_id(activation_sidecar_path(base_dir, session_id));
    collect_json_id(session_closed_marker_path(base_dir, session_id));
    collect_json_id(session_tombstone_path(base_dir, session_id));

    // A hygiene sweep can leave the archive as the only recoverable identity
    // evidence.  Read it before allowing a new full id to claim the same s8.
    if let Some(document) = read_archive_document(base_dir, &session8) {
        let conversation = document.get("conversation").unwrap_or(&document);
        if let Some(id) = conversation.get("session_id").and_then(|v| v.as_str())
            && id != session8
            && !ids.iter().any(|known| known == id)
        {
            ids.push(id.to_string());
        }
    }
    ids
}

/// Claim the shared `s8` namespace for one full session id.
///
/// The separate lock serializes first attachment by colliding full-id leases.
/// Existing pre-claim workspaces are migrated from embedded sidecar/archive
/// identities.  Ambiguous evidence and a different existing owner both fail
/// closed before any shared sidecar or run ordinal is read or written.
fn claim_session_prefix(base_dir: &Path, session_id: &str) -> Result<(), AcpError> {
    let owner_path = session_prefix_owner_path(base_dir, session_id);
    let lock_path = session_prefix_owner_lock_path(base_dir, session_id);
    let Some(parent) = lock_path.parent() else {
        return Err(AcpError::Host(
            "session owner path has no parent".to_string(),
        ));
    };
    std::fs::create_dir_all(parent).map_err(|e| {
        AcpError::Host(format!(
            "cannot create session owner dir ({}): {e}",
            parent.display()
        ))
    })?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| {
            AcpError::Host(format!(
                "cannot open session owner lock ({}): {e}",
                lock_path.display()
            ))
        })?;
    lock.lock_exclusive().map_err(|e| {
        AcpError::Host(format!(
            "cannot lock session owner claim ({}): {e}",
            lock_path.display()
        ))
    })?;

    if owner_path.is_file() {
        let bytes = std::fs::read(&owner_path).map_err(|e| {
            AcpError::Host(format!(
                "cannot read session owner claim ({}): {e}",
                owner_path.display()
            ))
        })?;
        let owner: SessionPrefixOwner = serde_json::from_slice(&bytes).map_err(|e| {
            AcpError::Host(format!(
                "session owner claim is corrupt ({}): {e}; attach refused",
                owner_path.display()
            ))
        })?;
        if owner.schema != "orz-session-prefix-owner-v1"
            || owner.session8 != session_key(session_id)
        {
            return Err(AcpError::Host(format!(
                "session owner claim is invalid ({}); attach refused",
                owner_path.display()
            )));
        }
        if owner.session_id != session_id {
            return Err(AcpError::InvalidRequest(format!(
                "session prefix collision: {} is owned by {}; refusing attachment of {session_id}",
                owner.session8, owner.session_id
            )));
        }
        return Ok(());
    }

    let legacy_ids = legacy_artifact_session_ids(base_dir, session_id);
    if legacy_ids.iter().any(|id| id != session_id) || legacy_ids.len() > 1 {
        return Err(AcpError::InvalidRequest(format!(
            "session prefix collision: {} has legacy artifacts owned by {}; refusing attachment of {session_id}",
            session_key(session_id),
            legacy_ids.join(", ")
        )));
    }

    let owner = SessionPrefixOwner {
        schema: "orz-session-prefix-owner-v1".to_string(),
        session8: session_key(session_id),
        session_id: session_id.to_string(),
    };
    let bytes = serde_json::to_vec_pretty(&owner)
        .map_err(|e| AcpError::Host(format!("cannot serialize session owner claim: {e}")))?;
    let tmp = owner_path.with_file_name(format!(
        ".{}.tmp.{}",
        owner_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("session-owner"),
        std::process::id()
    ));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, &owner_path)
    })();
    if let Err(e) = write_result {
        let _ = std::fs::remove_file(&tmp);
        return Err(AcpError::Host(format!(
            "cannot persist session owner claim ({}): {e}",
            owner_path.display()
        )));
    }
    Ok(())
}

/// Take an exclusive OS lock for a writable attachment. The lock is released
/// when the returned `File` is dropped or the process dies.
fn acquire_session_lease(base_dir: &Path, session_id: &str) -> Result<std::fs::File, AcpError> {
    let path = session_lease_path(base_dir, session_id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            AcpError::Host(format!(
                "cannot create session lease dir ({}): {e}",
                parent.display()
            ))
        })?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| {
            AcpError::Host(format!(
                "cannot open session lease ({}): {e}",
                path.display()
            ))
        })?;
    file.try_lock_exclusive().map_err(|e| {
        AcpError::InvalidRequest(format!(
            "session {session_id} is attached to another orz process (lease {}): {e}",
            path.display()
        ))
    })?;
    Ok(file)
}

// ─────────────────────────────────────────────────────────────────────────
// 0dk S2（332 批）：会话生命周期的持久标记
//
// 设计 §6/§7 要求 close 后「侧车保留、内存移除」，delete 后「不复活」。
// 进程内存不是真相：另一个进程（CLI `delete-session`、桥维护子进程）看不到
// 本进程的 map，所以两种边界各留一个小标记：
//   `.gsa/sessions/<s8>.closed`  — close/evict 已发生（幂等 close 的依据）
//   `.gsa/sessions/<s8>.deleted` — delete 已发生（prompt/load 一律 not_found）
// 键用 8 位前缀：CLI 删除面只有 s8，且 `<s8>` 也是侧车/journal 的既有键。
// 标记不是 journal——journal 是「一 run 一链」的完整性单元，会话级事件
// 混写会破坏 verifier 的单终态约束；close/delete 的审计事实由标记 + tracing
// 承载，run journal 面不动（332 审计档登记）。
// ─────────────────────────────────────────────────────────────────────────

/// Session id → 8 位展示/文件键（与侧车、journal 段同口径）。
fn session_key(session_id: &str) -> String {
    session_id.chars().take(8).collect()
}

fn session_closed_marker_path(base_dir: &Path, session_id: &str) -> PathBuf {
    base_dir
        .join(".gsa")
        .join("sessions")
        .join(format!("{}.closed", session_key(session_id)))
}

fn session_tombstone_path(base_dir: &Path, session_id: &str) -> PathBuf {
    base_dir
        .join(".gsa")
        .join("sessions")
        .join(format!("{}.deleted", session_key(session_id)))
}

fn write_session_closed_marker(
    base_dir: &Path,
    session_id: &str,
    reason: crate::session_ops::CloseReason,
) -> std::io::Result<()> {
    let path = session_closed_marker_path(base_dir, session_id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = serde_json::json!({
        "schema": "orz-session-state-v1",
        "session_id": session_id,
        "state": "closed",
        "reason": reason.as_str(),
        "closed_at": now_epoch_secs(),
    });
    std::fs::write(&path, serde_json::to_vec_pretty(&body).unwrap_or_default())
}

fn clear_session_closed_marker(base_dir: &Path, session_id: &str) {
    let path = session_closed_marker_path(base_dir, session_id);
    if path.is_file() {
        let _ = std::fs::remove_file(path);
    }
}

fn session_closed_marker_exists(base_dir: &Path, session_id: &str) -> bool {
    session_closed_marker_path(base_dir, session_id).is_file()
}

/// 334（§5.13）：`.closed` 标记只是幂等 close 的缓存，不是墓碑——超过
/// 30 天可清（会话仍可从侧车 load）。`.deleted` 墓碑**不自动清**：它是
/// 「删除不复活」的安全事实，宁可留小文件也不冒复活风险。
fn prune_closed_markers(base_dir: &Path) {
    let dir = base_dir.join(".gsa").join("sessions");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let cutoff = std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(30 * 24 * 3600))
        .unwrap_or(std::time::UNIX_EPOCH);
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("closed") {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        if modified < cutoff {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// 删除墓碑：先写它、再删数据（顺序不可反——反了就有「删到一半又被
/// prompt 物化回来」的窗口）。写入失败 ⇒ 调用方必须放弃删除。
fn write_session_tombstone(base_dir: &Path, session_id: &str, source: &str) -> std::io::Result<()> {
    let path = session_tombstone_path(base_dir, session_id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = serde_json::json!({
        "schema": "orz-session-state-v1",
        "session_id": session_id,
        "state": "deleted",
        "source": source,
        "deleted_at": now_epoch_secs(),
    });
    std::fs::write(&path, serde_json::to_vec_pretty(&body).unwrap_or_default())
}

fn session_tombstoned(base_dir: &Path, session_id: &str) -> bool {
    session_tombstone_path(base_dir, session_id).is_file()
}

/// 另一进程是否持 lease。**不创建** lease 文件（close 一个未知 id 不得在
/// 磁盘上留下痕迹）；打不开也按「被占」fail-closed。
fn session_lease_held_elsewhere(base_dir: &Path, session_id: &str) -> bool {
    let path = session_lease_path(base_dir, session_id);
    if !path.is_file() {
        return false;
    }
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
    else {
        return true;
    };
    match file.try_lock_exclusive() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(_) => true,
    }
}

/// Sessions currently leased by any process, keyed by their 8-char display
/// prefix. Scans the lease directory because the lease filename uses the full
/// session id while the sweep only knows the prefix. Public since 333:
/// `orz doctor` reports live leases without opening a second implementation.
pub fn leased_sessions(base_dir: &Path) -> Vec<String> {
    let dir = base_dir.join(".gsa").join("sessions");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut sessions = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("lease") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
        else {
            continue;
        };
        if file.try_lock_exclusive().is_err() {
            let s8: String = stem.chars().take(8).collect();
            sessions.push(s8);
        } else {
            let _ = file.unlock();
        }
    }
    sessions
}

/// Load the persisted conversation (cross-prompt AND cross-process recovery —
/// a process restart that re-creates the same `session_id` resumes the
/// conversation). `None` = no sidecar yet (brand-new session); a corrupt
/// sidecar is WARNED and discarded (same discipline as the orientation
/// counter — silent failure would look like "restart loses the history").
fn load_conversation_sidecar(base_dir: &Path, session_id: &str) -> Option<StoredConversation> {
    let path = conversation_sidecar_path(base_dir, session_id);
    match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<StoredConversation>(&text) {
            // Review P3-3 (three-agent 2026-08-10): the envelope's
            // `session_id` is checked against the requester — an 8-char
            // prefix collision (or a hand-moved file) must not restore
            // another session's conversation.
            Ok(stored) if stored.session_id == session_id => Some(stored),
            Ok(stored) => {
                tracing::warn!(
                    "conversation sidecar session mismatch ({}): expected {session_id}, found {} — starting a fresh conversation",
                    path.display(),
                    stored.session_id
                );
                None
            }
            Err(e) => {
                tracing::warn!(
                    "conversation sidecar corrupt ({}): {e} — starting a fresh conversation",
                    path.display()
                );
                None
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            tracing::warn!(
                "conversation sidecar unreadable ({}): {e} — starting a fresh conversation",
                path.display()
            );
            None
        }
    }
}

/// Load the only supported legacy identity split for an explicit attach.
///
/// Some pre-0.9.9 conversations contain only their 8-character file key in
/// the envelope while both orientation and activation sidecars retain the
/// same full ACP id.  A prefix alone is never enough to migrate: both
/// independent companions must agree with the requested full id.  The
/// returned boolean tells the caller to rewrite the conversation envelope
/// after the lease has been acquired.
fn load_conversation_sidecar_for_attach(
    base_dir: &Path,
    session_id: &str,
) -> Option<(StoredConversation, bool)> {
    let path = conversation_sidecar_path(base_dir, session_id);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!(
                "conversation sidecar unreadable ({}): {e} — attach refused",
                path.display()
            );
            return None;
        }
    };
    let mut stored = match serde_json::from_str::<StoredConversation>(&text) {
        Ok(stored) => stored,
        Err(e) => {
            tracing::warn!(
                "conversation sidecar corrupt ({}): {e} — attach refused",
                path.display()
            );
            return None;
        }
    };
    if stored.session_id == session_id {
        return Some((stored, false));
    }

    let session8 = session_key(session_id);
    let orientation = load_orientation_sidecar(base_dir, session_id);
    let activation = load_activation_sidecar(base_dir, session_id);
    let companions_match = stored.session_id == session8
        && session_id.len() > session8.len()
        && session_id.starts_with(&session8)
        && orientation
            .as_ref()
            .is_some_and(|state| state.session_id == session_id)
        && activation
            .as_ref()
            .is_some_and(|state| state.session_id == session_id);
    if companions_match {
        tracing::warn!(
            session_id,
            legacy_session_id = stored.session_id,
            "guarded legacy conversation identity migration accepted"
        );
        stored.session_id = session_id.to_string();
        Some((stored, true))
    } else {
        tracing::warn!(
            "conversation sidecar session mismatch ({}): expected {session_id}, found {}; companion ids do not prove a safe migration — attach refused",
            path.display(),
            stored.session_id
        );
        None
    }
}

/// 诊断面（2026-10-23 真机 c23e0aaa）：会话侧车文件**存在但解析失败**时
/// 返回 serde 错误；文件缺失或可解析时返回 `None`。`session/load` 用它把
/// 「损坏」与「不存在」分开——此前两者都报 `SessionNotFound`，前端按
/// `session_not_found` 渲染成「该会话已删除或从未创建」，而真机恢复阻塞
/// 的实际原因是侧车损坏（RLI 快照 NaN 落成 null 毒化信封），文案撒了谎。
/// 只读：不改写文件（fail-closed，修复交给用户显式回档/修复版本装载）。
fn conversation_sidecar_parse_error(base_dir: &Path, session_id: &str) -> Option<String> {
    let path = conversation_sidecar_path(base_dir, session_id);
    let text = std::fs::read_to_string(&path).ok()?;
    match serde_json::from_str::<StoredConversation>(&text) {
        Ok(_) => None,
        Err(e) => Some(format!("{}: {e}", path.display())),
    }
}

/// Persist the session continuation envelope（对话 + 黑板 live 视图与 LIF
/// 会话轴）——best-effort：只读工作区绝不因侧车写失败中断 run，in-session
/// 副本为权威写入，侧车为回退（orientation/activation 同纪律）。空对话
/// 不落盘（全新会话在首个成功 prompt 前没有文件，`load` 的 NotFound →
/// `None` 自然覆盖）。
fn persist_conversation_sidecar(
    base_dir: &Path,
    continuation: &StoredConversation,
) -> Result<(), String> {
    // 0di：撤回把会话截断到空（撤回首条用户消息之前）时**必须**落盘——
    // 空跳过会让重启复活已撤回的尾巴。recall_log 非空＝撤回面在案，空
    // 状态是真实语义；其余空续接包维持跳过（全新会话在首个成功 prompt
    // 前没有文件，`load` 的 NotFound → `None` 自然覆盖）。
    if continuation.messages.is_empty() && continuation.recall_log.is_empty() {
        return Ok(());
    }
    // 0dk S2（332）：删除后禁止侧车重写——最后一个在途 run 的收尾写入
    // 也不得让已删会话复活（设计 §7）。删除是权威事实，这里静默跳过。
    if session_tombstoned(base_dir, &continuation.session_id) {
        tracing::warn!(
            session_id = continuation.session_id,
            "conversation sidecar write skipped: session deleted (tombstone)"
        );
        return Ok(());
    }
    let path = conversation_sidecar_path(base_dir, &continuation.session_id);
    if let Some(parent) = path.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        tracing::warn!(
            "conversation sidecar dir create failed ({}): {e}",
            parent.display()
        );
        return Err(format!(
            "conversation sidecar dir create failed ({}): {e}",
            parent.display()
        ));
    }
    match scrubbed_json_pretty(continuation) {
        Some(json) => {
            // Atomic replace: a truncated sidecar would be treated as
            // corrupt on the next start and silently discard the
            // conversation. The temp file is fsynced before rename; the old
            // sidecar survives every failure before that point.
            let tmp = path.with_file_name(format!(
                ".{}.tmp.{}",
                path.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("conversation"),
                std::process::id()
            ));
            let write_result = (|| -> std::io::Result<()> {
                let mut file = std::fs::File::create(&tmp)?;
                file.write_all(json.as_bytes())?;
                file.sync_all()?;
                drop(file);
                std::fs::rename(&tmp, &path)
            })();
            if let Err(e) = write_result {
                let _ = std::fs::remove_file(&tmp);
                tracing::warn!(
                    "conversation sidecar atomic write failed ({}): {e}",
                    path.display()
                );
                return Err(format!(
                    "conversation sidecar write failed ({}): {e}",
                    path.display()
                ));
            }
        }
        None => {
            let reason = "conversation sidecar scrub/serialize failed — not written".to_string();
            tracing::warn!("{reason}");
            return Err(reason);
        }
    }
    Ok(())
}

/// 会话存档产物（blocking 打包阶段的结果）。`None` = 无可归档内容（从未
/// 有成功 prompt 的会话）或源 sidecar 损坏（warn 后跳过，不产生事件——
/// B3 复审登记为不可恢复静默边界）。
struct PackagedSessionArchive {
    archive_id: String,
    /// 专用 ARC run id：`ARC-<session8>-<prompt_count>`。
    run_id: String,
    path: PathBuf,
    digest: String,
    status: String,
    attempts: u32,
    fatigue_pct: u64,
    /// 动态上下文滑块 S1（2026-09-15，设计 §3.5 DP-11④）：本次归档时该会话
    /// 的**全量会话 token 估算**（chars/2，与 orz-loop `estimate_messages_tokens`
    /// 同口径）——写成功后落 `.gsa/archives/<session8>.milestones.json`，作为
    /// 「上次归档读数」，使增量归档按里程碑幂等（不重复打包同一刻度）。
    conversation_tokens: u64,
}

/// 动态上下文滑块 S1（2026-09-15，设计 §3.5 / DP-11④）：增量归档里程碑
/// 步长——实际上下文每跨 500K 一次。0dd（2026-10-16，设计 §2/D2）后唯一
/// 消费者＝无头车道（`headless_session_archive`，0ak）：交互车道 run 尾
/// 半边已随用户主权裁决退役（close 归档不受此判据管辖）。
const ARCHIVE_INCREMENT_TOKENS: u64 = 500_000;

/// 0di（ADR-0010 §14.88）：撤回预览列表单条预览的字符上限（菜单面只作
/// 识别用；全文经 recall 响应的 recall_text 回输入框）。
const RECALL_PREVIEW_CHARS: usize = 120;

/// 归档票：会话关闭时若仍有 run 在进行，先把归档挂起，待该 run 收尾
/// （sidecar 更新落盘后）再补触发——保证存档包含会话最后一段内容
/// （B3 复审 P2-3）。0dd（2026-10-16）后 ACP 票全为 close 道——原
/// `incremental` 里程碑旗标随 run 尾增量归档退役一并撤除。
struct PendingArchiveTicket {
    session_id: String,
    base_dir: PathBuf,
    prompt_count: u64,
    trust_policy: crate::session::TrustPolicy,
    /// 0cy：收尾包是否收集足迹全量快照（close 票恒 `true`＝当刻全量）。
    include_footprint: bool,
}

/// P2-13 B3（2026-09-03，ADR-0010 §14.52 / 设计 §11.3/§12 R3）：会话关闭/
/// 归档 = 对话 + 黑板 live 视图合成**单一 gzip 包**
/// （`.gsa/archives/<session8>.json.gz`——沿用 conversations sidecar 的
/// 8 字符前缀约定，设计 §11.3 的 `<session>` 字面按此口径执行，B3 复审
/// 登记）——纯打包、零内容变换、sha256 digest；tmp+rename 原子写（替换
/// 既有归档时为 remove+rename、非严格原子，B3 复审登记）；原 sidecar 保留
/// 至 retention 清扫。成功后以专用 `ARC-` run journal 记录
/// `session_archive` v0.2 事件（每条会话存档一次）。best-effort：失败只
/// warn、绝不阻断会话关闭。同步文件 IO + gzip 放入 blocking 池执行，
/// 避免阻塞 async worker。
/// 归档主实现（`incremental` = 本次是否为里程碑增量归档）。
///
/// 动态上下文滑块 S1（2026-09-15，设计 §3.5）：包内改为**信封**结构——
/// `{"schema":"session-archive-package-v0.3","conversation":<sidecar 原文>,"archive_keys":{…},"footprint":{…}}`；
/// `conversation` 成员是把磁盘 sidecar 的**原始字节原样嵌为 JSON 成员值**
/// （不 parse→re-serialize，保证「纯打包零内容变换」不变量仍成立），
/// `archive_keys` 为三键互标段（机械派生，见 `build_archive_keys`）。
/// `explicit_runs`（0ak，GAP-INCREMENTAL-ARCHIVE-HEADLESS）：除按
/// `RUN-{session8}-` 前缀扫描外，显式纳入的 run id——无头 run id
/// （`RUN-CLI-{ts}`）不携带会话段，前缀扫描不中，由调用方注入本次 run；
/// ACP 车道传 `&[]`（行为零变化）。
async fn archive_session_package(
    base_dir: &Path,
    session_id: &str,
    prompt_count: u64,
    trust_policy: crate::session::TrustPolicy,
    incremental: bool,
    include_footprint: bool,
    explicit_runs: &[String],
) -> Option<PackagedSessionArchive> {
    // 侧车缺失 ⇒ None（无可归档内容，与既有语义一致）；重构路径走
    // `archive_raw_session_package`（0br S3 按需归档）。
    let raw = std::fs::read(conversation_sidecar_path(base_dir, session_id)).ok()?;
    // 0cy：收尾侧（close/headless）随包收集足迹全量快照（不删源；删改只在
    // 启动侧扫描——设计稿 §2/D1）。
    let footprint = if include_footprint {
        let suffix: String = session_id.chars().take(8).collect();
        Some(collect_session_footprint(base_dir, &suffix, false).to_json(base_dir))
    } else {
        None
    };
    archive_raw_session_package(
        base_dir,
        session_id,
        Some(raw),
        prompt_count,
        trust_policy,
        incremental,
        explicit_runs,
        footprint,
    )
    .await
}

/// 打包任意「原始 sidecar 字节」的共享包装：同步打包 → 里程碑水位 →
/// ARC journal 事件。`archive_session_package`（磁盘侧车）与按需归档的
/// journal 重构路径共用，禁两套实现。
async fn archive_raw_session_package(
    base_dir: &Path,
    session_id: &str,
    raw: Option<Vec<u8>>,
    prompt_count: u64,
    trust_policy: crate::session::TrustPolicy,
    incremental: bool,
    explicit_runs: &[String],
    footprint: Option<serde_json::Value>,
) -> Option<PackagedSessionArchive> {
    let base_dir = base_dir.to_path_buf();
    let session_id = session_id.to_string();
    let package_base_dir = base_dir.clone();
    let package_session_id = session_id.clone();
    let explicit = explicit_runs.to_vec();
    let packaged = tokio::task::spawn_blocking(move || {
        package_archive_raw(
            &package_base_dir,
            &package_session_id,
            raw.as_deref(),
            prompt_count,
            &explicit,
            footprint.as_ref(),
        )
    })
    .await;
    let Some(pkg) = packaged.ok().flatten() else {
        // 任务 panic 或无可归档内容/源损坏：无成品可记事件。
        return None;
    };

    // `session_archive` v0.2 事件 → 专用 ARC run journal（run_preflight 由
    // bootstrap 写入）——每条会话存档一次；journal 失败只 warn（包已落盘，
    // 存档动作本身不因审计面失败回滚）。
    let mut payload = serde_json::json!({
        "archive_id": pkg.archive_id,
        "path": pkg.path.display().to_string(),
        "digest": pkg.digest,
        "status": pkg.status.clone(),
        "attempts": pkg.attempts,
    });
    if pkg.fatigue_pct > 0 {
        payload["fatigue_pct"] = serde_json::Value::from(pkg.fatigue_pct);
    }
    if incremental {
        payload["incremental"] = serde_json::Value::Bool(true);
    }
    // 动态上下文滑块 S1（设计 §3.5 DP-11④）：包落盘成功即更新「上次归档
    // 读数」（单调水位）——增量归档的幂等锚点；失败不动水位（无头道下次
    // 收尾重判；0dd 后交互车道 run 尾不再消费此判据）。best-effort：写失败
    // 只 warn。
    if pkg.status == "completed" {
        record_archived_tokens(&base_dir, &session_id, pkg.conversation_tokens);
    }
    let run_id = pkg.run_id.clone();
    match bootstrap_session(&run_id, Some(base_dir), trust_policy).await {
        Ok(handle) => {
            let mut recorder = RunRecorder::new(
                &handle.journal,
                &handle.run_id,
                &handle.run_manifest_sha256,
                handle.next_sequence,
                handle.last_event_sha256.clone(),
            );
            let mut recorded = recorder.record(EventType::SessionArchive, payload).await;
            if recorded.is_ok() {
                recorded = recorder
                    .record(
                        EventType::RunFinished,
                        serde_json::json!({"status": pkg.status}),
                    )
                    .await;
            }
            let _ = handle.journal.shutdown_async().await;
            if let Err(e) = recorded {
                tracing::warn!("session archive journal failed ({run_id}): {e}");
            }
        }
        Err(e) => {
            tracing::warn!("session archive journal bootstrap failed ({run_id}): {e}");
        }
    }
    Some(pkg)
}

/// 0br S3（2026-09-25 用户令：Web 工作台「归档活跃会话」动作）：对既有会话
/// 侧车执行一次即时归档。与关闭/里程碑归档共用同一原语
/// （`archive_session_package`：gzip 信封＋三键段＋里程碑水位＋ARC
/// journal 事件），禁第二套实现。`session8` 沿会话 id 前 8 字符口径
/// （sidecar／包名同尺，见 `conversation_sidecar_path`）。无侧车 ⇒
/// Err（无可归档内容）；侧车损坏/写盘失败 ⇒ Err（桥如实回传，不静默）。
/// 成功消息＝归档路径＋digest 前缀＋会话 token 读数。
pub async fn archive_session_on_demand(base_dir: &Path, session8: &str) -> Result<String, String> {
    // 批三（2026-09-25 用户令「归档当前全部会话」）：侧车缺失时回退
    // journal 重构——无头 `-p` 会话按 §14.68 未跨里程碑不落侧车，但其
    // 对话事实完整在 run journal（prompt_submitted／model_output）；机械
    // 重构为对话包并注入 reconstructed_from_journal 标记（如实标注，
    // 非零变换侧车拷贝）。黑板/LIF 该类会话本就没有，零损失。
    let (raw, reconstructed_runs) = match std::fs::read(conversation_sidecar_path(
        base_dir, session8,
    )) {
        Ok(bytes) => (bytes, None),
        Err(_) => {
            let (conv, runs) = reconstruct_conversation_from_journal(base_dir, session8)
                    .ok_or_else(|| {
                        format!(
                            "会话 {session8} 无侧车且 journal 无可重构对话事实（无 prompt/输出）——无可归档内容"
                        )
                    })?;
            let mut conv_value =
                serde_json::to_value(&conv).map_err(|e| format!("重构序列化失败: {e}"))?;
            // 如实标注：本包对话源自 journal 重构，非零变换侧车拷贝。
            conv_value["reconstructed_from_journal"] = serde_json::Value::Bool(true);
            let raw = serde_json::to_string(&conv_value)
                .map_err(|e| format!("重构序列化失败: {e}"))?
                .into_bytes();
            (raw, Some(runs))
        }
    };
    // 重构路径把纳入的 run 显式传给三键段（无头 run id `RUN-CLI-{s8}` 不
    // 携带 `RUN-{s8}-` 会话段，前缀扫描不中——与 0ak 显式注入同口径）。
    let mut explicit: Vec<String> = reconstructed_runs.clone().unwrap_or_default();
    let cli_run = format!("RUN-CLI-{session8}");
    if base_dir.join(".gsa").join("runs").join(&cli_run).is_dir()
        && !explicit.iter().any(|run| run == &cli_run)
    {
        explicit.push(cli_run);
    }
    let Some(pkg) = archive_raw_session_package(
        base_dir,
        session8,
        Some(raw),
        1,
        crate::session::TrustPolicy::Enforce,
        false,
        &explicit,
        None,
    )
    .await
    else {
        return Err(format!("会话 {session8} 归档失败：内容无法解析"));
    };
    if pkg.status != "completed" {
        return Err(format!(
            "会话 {session8} 归档写盘失败（{attempts} 次尝试）",
            attempts = pkg.attempts
        ));
    }
    let recon_note = match reconstructed_runs {
        Some(runs) => format!("；journal 重构（{} 次运行）", runs.len()),
        None => String::new(),
    };
    Ok(format!(
        "{}（sha256:{}…，tokens={}{}）",
        pkg.path.display(),
        &pkg.digest[..pkg.digest.len().min(16)],
        pkg.conversation_tokens,
        recon_note
    ))
}

/// 归档产物目录（与 `package_archive_raw` 同一构造，禁第二套口径）。
fn on_demand_archives_dir(base_dir: &Path) -> PathBuf {
    archives_root(base_dir)
}

// ---------------------------------------------------------------------------
// 0cy（2026-10-11）：.gsa 会话卫生——收卷（rollup）与启动侧遗留扫描（sweep）。
//
// 设计稿：docs/GSA_SESSION_HYGIENE_DESIGN_2026-10-11.md（D1–D8 裁决在案）。
// 语义：新会话启动＝**唯一删改路径**——非存活、非当前的会话足迹被收卷进
// `archives/<s8>.json.gz`（信封 v0.3，`footprint` 全量快照），活区清空；
// 收尾侧（close/headless/on-demand）只升级包（收集足迹），不删源；共享
// 滚动件（`ledger/current.md`、`session/terminal/*.log`）归「最近被收卷
// 会话」（winner），winner 是当前会话（恢复场景）或无候选人时保留。
// ---------------------------------------------------------------------------

/// 0cy：归档根——`ORZ_GSA_ARCHIVE_ROOT` 覆盖（绝对路径原样；相对路径对
/// 工作区根解析），缺省 `{base}/.gsa/archives`。净室重跑可由宿主把归档根
/// 移出工作区（设计稿 §6/D6）。
pub fn archives_root(base_dir: &Path) -> PathBuf {
    resolve_archives_root(
        base_dir,
        std::env::var("ORZ_GSA_ARCHIVE_ROOT").ok().as_deref(),
    )
}

/// 归档根解析（纯函数，env 值注入——钉子免 env 竞态；D6 口径）。
fn resolve_archives_root(base_dir: &Path, env_value: Option<&str>) -> PathBuf {
    if let Some(raw) = env_value {
        let raw = raw.trim();
        if !raw.is_empty() {
            let p = PathBuf::from(raw);
            return if p.is_absolute() { p } else { base_dir.join(p) };
        }
    }
    base_dir.join(".gsa").join("archives")
}

/// 0cy：会话卫生开关——`ORZ_GSA_HYGIENE=0|off|false` 关断启动侧扫描
/// （逃生舱；缺省开）。测试走注入变体（`*_with`），不触 env。
fn hygiene_enabled() -> bool {
    hygiene_enabled_from(std::env::var("ORZ_GSA_HYGIENE").ok().as_deref())
}

/// 开关解析（纯函数，env 值注入——钉子免 env 竞态）。
fn hygiene_enabled_from(value: Option<&str>) -> bool {
    match value {
        Some(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false"
        ),
        None => true,
    }
}

/// 归档包读取上限（与 web 只读投影同口径：64 MiB 压缩 / 128 MiB 解压）。
const HYGIENE_ARCHIVE_MAX_COMPRESSED_BYTES: u64 = 64 * 1024 * 1024;
const HYGIENE_ARCHIVE_MAX_RAW_BYTES: u64 = 128 * 1024 * 1024;
/// 足迹单件上限（防病态膨胀；超限 ⇒ incomplete ⇒ 不删源）。
const FOOTPRINT_FILE_CAP_BYTES: u64 = 32 * 1024 * 1024;
/// 足迹单会话总量上限（同上：超限 ⇒ incomplete ⇒ 不删源）。
const FOOTPRINT_TOTAL_CAP_BYTES: usize = 128 * 1024 * 1024;

/// 足迹单件（文本面）。
#[derive(Debug, Clone)]
struct FootprintFile {
    path: PathBuf,
    text: String,
}

/// run 目录足迹（相对文件名 → 文本）。
#[derive(Debug, Clone)]
struct FootprintRun {
    id: String,
    dir: PathBuf,
    files: Vec<(String, String)>,
}

/// 会话足迹收集结果（`incomplete` ⇒ 禁止删源——宁留不丢）。
#[derive(Debug, Default, Clone)]
struct SessionFootprint {
    ledger: Option<FootprintFile>,
    orientation: Option<FootprintFile>,
    activation: Option<FootprintFile>,
    grill: Vec<FootprintFile>,
    runs: Vec<FootprintRun>,
    compaction: Vec<FootprintFile>,
    blocks: Vec<FootprintFile>,
    terminal: Vec<FootprintFile>,
    incomplete: bool,
}

fn footprint_rel(base_dir: &Path, path: &Path) -> String {
    path.strip_prefix(base_dir)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn footprint_file_json(base_dir: &Path, f: &FootprintFile) -> serde_json::Value {
    serde_json::json!({ "path": footprint_rel(base_dir, &f.path), "text": f.text })
}

fn footprint_bytes(fp: &SessionFootprint) -> usize {
    let mut bytes = 0usize;
    for f in fp
        .grill
        .iter()
        .chain(fp.compaction.iter())
        .chain(fp.blocks.iter())
        .chain(fp.terminal.iter())
    {
        bytes += f.text.len();
    }
    for opt in [
        fp.ledger.as_ref(),
        fp.orientation.as_ref(),
        fp.activation.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        bytes += opt.text.len();
    }
    for run in &fp.runs {
        for (_, text) in &run.files {
            bytes += text.len();
        }
    }
    bytes
}

impl SessionFootprint {
    fn is_empty(&self) -> bool {
        self.ledger.is_none()
            && self.orientation.is_none()
            && self.activation.is_none()
            && self.grill.is_empty()
            && self.runs.is_empty()
            && self.compaction.is_empty()
            && self.blocks.is_empty()
            && self.terminal.is_empty()
    }

    fn to_json(&self, base_dir: &Path) -> serde_json::Value {
        let runs: Vec<serde_json::Value> = self
            .runs
            .iter()
            .map(|r| {
                serde_json::json!({
                    "id": r.id,
                    "path": footprint_rel(base_dir, &r.dir),
                    "files": r.files.iter()
                        .map(|(name, text)| serde_json::json!({"name": name, "text": text}))
                        .collect::<Vec<_>>(),
                })
            })
            .collect();
        serde_json::json!({
            // 355 批（2026-10-25，353 §9.1 漏网收口）：北京时间秒级 RFC3339
            // （`+08:00`）。消费面勘定：footprint 的 `collected_at` 无任何
            // 字符串比较/前缀匹配消费点（merge_footprint 整键覆盖、包内
            // 段仅供人读），偏移改写不影响任何行为。
            "collected_at": orz_assurance::clock::to_beijing_opts(
                chrono::Utc::now(),
                chrono::SecondsFormat::Secs,
            ),
            "ledger": self.ledger.as_ref().map(|f| footprint_file_json(base_dir, f)),
            "orientation": self.orientation.as_ref().map(|f| footprint_file_json(base_dir, f)),
            "activation": self.activation.as_ref().map(|f| footprint_file_json(base_dir, f)),
            "grill": self.grill.iter().map(|f| footprint_file_json(base_dir, f)).collect::<Vec<_>>(),
            "runs": runs,
            "compaction": self.compaction.iter().map(|f| footprint_file_json(base_dir, f)).collect::<Vec<_>>(),
            "blocks": self.blocks.iter().map(|f| footprint_file_json(base_dir, f)).collect::<Vec<_>>(),
            "terminal": self.terminal.iter().map(|f| footprint_file_json(base_dir, f)).collect::<Vec<_>>(),
            "counts": {
                "runs": self.runs.len(),
                "compaction": self.compaction.len(),
                "blocks": self.blocks.len(),
                "grill": self.grill.len(),
                "terminal": self.terminal.len(),
                "bytes": footprint_bytes(self),
            },
        })
    }
}

/// 足迹读取结果：不存在／不可读（⇒ incomplete，不删源）／文本。
enum FootprintRead {
    Absent,
    Unreadable,
    Text(String),
}

fn read_footprint_file(path: &Path) -> FootprintRead {
    if let Ok(meta) = std::fs::metadata(path)
        && meta.len() > FOOTPRINT_FILE_CAP_BYTES
    {
        tracing::warn!(
            "footprint file over cap ({} bytes, cap {}): {}",
            meta.len(),
            FOOTPRINT_FILE_CAP_BYTES,
            path.display()
        );
        return FootprintRead::Unreadable;
    }
    match std::fs::read(path) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(text) => FootprintRead::Text(text),
            Err(_) => {
                tracing::warn!("footprint file not UTF-8: {}", path.display());
                FootprintRead::Unreadable
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => FootprintRead::Absent,
        Err(e) => {
            tracing::warn!("footprint file unreadable ({}): {e}", path.display());
            FootprintRead::Unreadable
        }
    }
}

fn read_to_footprint(path: PathBuf, incomplete: &mut bool) -> Option<FootprintFile> {
    match read_footprint_file(&path) {
        FootprintRead::Text(text) => Some(FootprintFile { path, text }),
        FootprintRead::Unreadable => {
            *incomplete = true;
            None
        }
        FootprintRead::Absent => None,
    }
}

/// run 目录名 → 会话 8 前缀（`RUN-<s8>-*`／`RST-<s8>-*`／`RUN-CLI-<s8>`）。
/// `ARC-*`（存档回执）、`RUN-PLAN-*`（--plan 车道）与其它一律 None。
fn run_dir_session(name: &str) -> Option<String> {
    let rest = name
        .strip_prefix("RUN-")
        .or_else(|| name.strip_prefix("RST-"))?;
    if rest.starts_with("PLAN-") {
        return None;
    }
    if let Some(cli) = rest.strip_prefix("CLI-") {
        return (!cli.is_empty()).then(|| cli.to_string());
    }
    let (session, ordinal) = rest.rsplit_once('-')?;
    if session.is_empty() || ordinal.parse::<u64>().is_err() {
        return None;
    }
    Some(session.to_string())
}

/// 该 run 目录是否归会话 `s8`（与 `reconstruct_conversation_from_journal`／
/// `delete_session_on_demand` 同一归属口径）。
fn run_attributable(name: &str, s8: &str) -> bool {
    name.starts_with(&format!("RUN-{s8}-"))
        || name.starts_with(&format!("RST-{s8}-"))
        || name == format!("RUN-CLI-{s8}")
}

/// `compaction-<run_id>-<seq>.md` → 会话 8 前缀。
fn compaction_file_session(name: &str) -> Option<String> {
    let rest = name.strip_prefix("compaction-")?.strip_suffix(".md")?;
    let (run_id, _seq) = rest.rsplit_once('-')?;
    run_dir_session(run_id)
}

/// 回放块档名 → 会话 8 前缀（`<s8>-block-NNNN.md`／`<s8>-clear.md`）。
fn blocks_file_session(name: &str) -> Option<String> {
    if let Some(rest) = name.strip_suffix("-clear.md") {
        return (!rest.is_empty() && !rest.contains("-block-")).then(|| rest.to_string());
    }
    let idx = name.find("-block-")?;
    (!name[..idx].is_empty()).then(|| name[..idx].to_string())
}

fn collect_run_files(
    root: &Path,
    dir: &Path,
    depth: u32,
    out: &mut Vec<(String, String)>,
    incomplete: &mut bool,
) {
    if depth > 5 {
        *incomplete = true;
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        *incomplete = true;
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_run_files(root, &path, depth + 1, out, incomplete);
            continue;
        }
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let name = rel.to_string_lossy().replace('\\', "/");
        match read_footprint_file(&path) {
            FootprintRead::Text(text) => out.push((name, text)),
            FootprintRead::Unreadable => *incomplete = true,
            FootprintRead::Absent => {}
        }
    }
}

fn collect_run_dir(id: &str, dir: &Path, incomplete: &mut bool) -> FootprintRun {
    let mut files: Vec<(String, String)> = Vec::new();
    collect_run_files(dir, dir, 0, &mut files, incomplete);
    FootprintRun {
        id: id.to_string(),
        dir: dir.to_path_buf(),
        files,
    }
}

/// 收集会话足迹（设计稿 §3.1 清单）。`include_shared` 仅对 winner 会话为真
/// （共享滚动件：台账与终端溢出日志）。
fn collect_session_footprint(
    base_dir: &Path,
    session8: &str,
    include_shared: bool,
) -> SessionFootprint {
    let gsa = base_dir.join(".gsa");
    let mut incomplete = false;
    let mut fp = SessionFootprint::default();
    fp.orientation = read_to_footprint(
        gsa.join("orientation").join(format!("{session8}.json")),
        &mut incomplete,
    );
    fp.activation = read_to_footprint(
        gsa.join("activations").join(format!("{session8}.json")),
        &mut incomplete,
    );
    // grill：会话前缀的 jsonl（SKILL.md 模板除外）。
    if let Ok(entries) = std::fs::read_dir(gsa.join("grill")) {
        let prefix = format!("{session8}-");
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension().map(|e| e == "jsonl").unwrap_or(false)
                    && p.file_stem()
                        .and_then(|s| s.to_str())
                        .map(|s| s == session8 || s.starts_with(&prefix))
                        .unwrap_or(false)
            })
            .collect();
        paths.sort();
        for path in paths {
            if let Some(f) = read_to_footprint(path, &mut incomplete) {
                fp.grill.push(f);
            }
        }
    }
    // runs：RUN-/RST-/RUN-CLI-（ARC- 回执豁免——不入足迹、不删）。
    if let Ok(entries) = std::fs::read_dir(gsa.join("runs")) {
        let mut dirs: Vec<(String, PathBuf)> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .filter_map(|p| {
                let name = p.file_name()?.to_str()?.to_string();
                run_attributable(&name, session8).then_some((name, p))
            })
            .collect();
        dirs.sort_by(|a, b| a.0.cmp(&b.0));
        for (id, dir) in dirs {
            fp.runs.push(collect_run_dir(&id, &dir, &mut incomplete));
        }
    }
    // compaction/*.md（按 run 归属）。
    if let Ok(entries) = std::fs::read_dir(gsa.join("compaction")) {
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| compaction_file_session(n).as_deref() == Some(session8))
                        .unwrap_or(false)
            })
            .collect();
        paths.sort();
        for path in paths {
            if let Some(f) = read_to_footprint(path, &mut incomplete) {
                fp.compaction.push(f);
            }
        }
    }
    // compaction/blocks/<s8>-*（回放块档）。
    if let Ok(entries) = std::fs::read_dir(gsa.join("compaction").join("blocks")) {
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| blocks_file_session(n).as_deref() == Some(session8))
                        .unwrap_or(false)
            })
            .collect();
        paths.sort();
        for path in paths {
            if let Some(f) = read_to_footprint(path, &mut incomplete) {
                fp.blocks.push(f);
            }
        }
    }
    // 共享滚动件（仅 winner）。
    if include_shared {
        fp.ledger = read_to_footprint(gsa.join("ledger").join("current.md"), &mut incomplete);
        if let Ok(entries) = std::fs::read_dir(gsa.join("session").join("terminal")) {
            let mut paths: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file() && p.extension().map(|e| e == "log").unwrap_or(false))
                .collect();
            paths.sort();
            for path in paths {
                if let Some(f) = read_to_footprint(path, &mut incomplete) {
                    fp.terminal.push(f);
                }
            }
        }
    }
    if footprint_bytes(&fp) > FOOTPRINT_TOTAL_CAP_BYTES {
        tracing::warn!(
            "session footprint over total cap ({} > {}): {session8}",
            footprint_bytes(&fp),
            FOOTPRINT_TOTAL_CAP_BYTES
        );
        incomplete = true;
    }
    fp.incomplete = incomplete;
    fp
}

/// 列表成员按 key 归并（旧在前、盘面/新值覆盖同 key、新独有追加）。
fn merge_keyed_list(
    old: Option<&serde_json::Value>,
    new: Option<&serde_json::Value>,
    key: &str,
) -> serde_json::Value {
    let list_of = |v: Option<&serde_json::Value>| -> Vec<serde_json::Value> {
        v.and_then(|v| v.as_array()).cloned().unwrap_or_default()
    };
    let mut out: Vec<serde_json::Value> = Vec::new();
    let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for item in list_of(old).into_iter().chain(list_of(new)) {
        let k = item
            .get(key)
            .and_then(|k| k.as_str())
            .unwrap_or_default()
            .to_string();
        if let Some(&i) = index.get(&k) {
            out[i] = item;
        } else {
            index.insert(k, out.len());
            out.push(item);
        }
    }
    serde_json::Value::Array(out)
}

/// 重算 footprint counts（合并后与成员面保持一致）。
fn footprint_counts(v: &serde_json::Value) -> serde_json::Value {
    let list_len = |k: &str| {
        v.get(k)
            .and_then(|x| x.as_array())
            .map(|a| a.len())
            .unwrap_or(0)
    };
    let mut bytes = 0usize;
    for key in ["grill", "compaction", "blocks", "terminal"] {
        for item in v.get(key).and_then(|x| x.as_array()).into_iter().flatten() {
            bytes += item
                .get("text")
                .and_then(|t| t.as_str())
                .map(str::len)
                .unwrap_or(0);
        }
    }
    for key in ["ledger", "orientation", "activation"] {
        if let Some(t) = v
            .get(key)
            .and_then(|x| x.get("text"))
            .and_then(|t| t.as_str())
        {
            bytes += t.len();
        }
    }
    if let Some(runs) = v.get("runs").and_then(|x| x.as_array()) {
        for run in runs {
            for f in run
                .get("files")
                .and_then(|x| x.as_array())
                .into_iter()
                .flatten()
            {
                bytes += f
                    .get("text")
                    .and_then(|t| t.as_str())
                    .map(str::len)
                    .unwrap_or(0);
            }
        }
    }
    serde_json::json!({
        "runs": list_len("runs"),
        "compaction": list_len("compaction"),
        "blocks": list_len("blocks"),
        "grill": list_len("grill"),
        "terminal": list_len("terminal"),
        "bytes": bytes,
    })
}

/// 合并旧包 footprint 与新收集结果：按 key 归并、盘面覆盖——旧成员不因
/// 重包而丢（设计稿 §4.2；覆盖「删源中途崩溃重试」「close 后恢复再收卷」）。
fn merge_footprint(old: &serde_json::Value, new: serde_json::Value) -> serde_json::Value {
    let Some(new_obj) = new.as_object() else {
        return new;
    };
    let mut out = new_obj.clone();
    for key in ["ledger", "orientation", "activation"] {
        let keep_new = out.get(key).map(|v| !v.is_null()).unwrap_or(false);
        if !keep_new
            && let Some(v) = old.get(key)
            && !v.is_null()
        {
            out.insert(key.to_string(), v.clone());
        }
    }
    for key in ["grill", "compaction", "blocks", "terminal"] {
        let merged = merge_keyed_list(old.get(key), new_obj.get(key), "path");
        out.insert(key.to_string(), merged);
    }
    let runs = merge_keyed_list(old.get("runs"), new_obj.get("runs"), "id");
    out.insert("runs".to_string(), runs);
    let counts = footprint_counts(&serde_json::Value::Object(out.clone()));
    out.insert("counts".to_string(), counts);
    serde_json::Value::Object(out)
}

/// 读取归档包全文（gzip → JSON），带压缩/解压双上限；不存在/损坏 ⇒ None。
fn read_archive_document(base_dir: &Path, session8: &str) -> Option<serde_json::Value> {
    use std::io::Read;
    let path = archives_root(base_dir).join(format!("{session8}.json.gz"));
    let meta = std::fs::metadata(&path).ok()?;
    if meta.len() > HYGIENE_ARCHIVE_MAX_COMPRESSED_BYTES {
        tracing::warn!("archive package over compressed cap: {}", path.display());
        return None;
    }
    let file = std::fs::File::open(&path).ok()?;
    let mut decoder = flate2::read::GzDecoder::new(file);
    let mut raw = Vec::new();
    if std::io::Read::by_ref(&mut decoder)
        .take(HYGIENE_ARCHIVE_MAX_RAW_BYTES + 1)
        .read_to_end(&mut raw)
        .is_err()
    {
        tracing::warn!("archive package gunzip failed: {}", path.display());
        return None;
    }
    if raw.len() as u64 > HYGIENE_ARCHIVE_MAX_RAW_BYTES {
        tracing::warn!("archive package over raw cap: {}", path.display());
        return None;
    }
    serde_json::from_slice(&raw).ok()
}

/// 单会话收集与扫描结果（best-effort 报告面）。
#[derive(Debug, Default, Clone)]
struct RollupOutcome {
    packaged: bool,
    archive_path: Option<PathBuf>,
    deleted: usize,
    notes: Vec<String>,
}

/// 删除足迹源（包写成功后才调用）。返回删除成功条目数；失败逐件 warn。
fn delete_session_sources(
    base_dir: &Path,
    session8: &str,
    fp: &SessionFootprint,
    include_shared: bool,
) -> usize {
    fn remove_file_counted(path: &Path) -> usize {
        match std::fs::remove_file(path) {
            Ok(_) => 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
            Err(e) => {
                tracing::warn!("session hygiene delete failed ({}): {e}", path.display());
                0
            }
        }
    }
    fn remove_dir_counted(path: &Path) -> usize {
        match std::fs::remove_dir_all(path) {
            Ok(_) => 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
            Err(e) => {
                tracing::warn!("session hygiene delete failed ({}): {e}", path.display());
                0
            }
        }
    }
    let mut deleted = 0usize;
    if let Some(f) = &fp.orientation {
        deleted += remove_file_counted(&f.path);
    }
    if let Some(f) = &fp.activation {
        deleted += remove_file_counted(&f.path);
    }
    for f in fp
        .grill
        .iter()
        .chain(fp.compaction.iter())
        .chain(fp.blocks.iter())
    {
        deleted += remove_file_counted(&f.path);
    }
    if include_shared {
        if let Some(f) = &fp.ledger {
            deleted += remove_file_counted(&f.path);
        }
        for f in &fp.terminal {
            deleted += remove_file_counted(&f.path);
        }
    }
    for run in &fp.runs {
        deleted += remove_dir_counted(&run.dir);
    }
    deleted += remove_file_counted(&conversation_sidecar_path(base_dir, session8));
    deleted += remove_file_counted(&archive_milestone_path(base_dir, session8));
    deleted
}

/// 收卷单会话：收集足迹 → 合并旧包 → 原子写 → 成功后删源（先写后删）。
async fn rollup_session(
    base_dir: &Path,
    session8: &str,
    trust_policy: crate::session::TrustPolicy,
    include_shared: bool,
) -> RollupOutcome {
    let mut outcome = RollupOutcome::default();
    let mut fp = collect_session_footprint(base_dir, session8, include_shared);
    // 对话原文：磁盘侧车 → journal 重构 → 旧包 conversation 回填。
    let old_doc = read_archive_document(base_dir, session8);
    let mut explicit: Vec<String> = Vec::new();
    let sidecar_path = conversation_sidecar_path(base_dir, session8);
    let mut raw: Option<Vec<u8>> = match std::fs::read(&sidecar_path) {
        Ok(bytes) => {
            // 侧车损坏（半写/截断）⇒ 视为缺席：走 journal 重构回退；重构也
            // 不成且足迹为空才早退（不删源）。解析通过才算「可打包原文」。
            if serde_json::from_slice::<StoredConversation>(&bytes).is_ok() {
                Some(bytes)
            } else {
                outcome.notes.push("侧车损坏——改走 journal 重构".into());
                None
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            tracing::warn!(
                "conversation sidecar unreadable ({}): {e}",
                sidecar_path.display()
            );
            fp.incomplete = true;
            None
        }
    };
    if raw.is_none()
        && let Some((conv, runs)) = reconstruct_conversation_from_journal(base_dir, session8)
    {
        if let Ok(mut value) = serde_json::to_value(&conv) {
            value["reconstructed_from_journal"] = serde_json::Value::Bool(true);
            if let Ok(bytes) = serde_json::to_vec(&value) {
                raw = Some(bytes);
            }
        }
        explicit = runs;
    }
    if raw.is_none()
        && let Some(conv) = old_doc
            .as_ref()
            .and_then(|d| d.get("conversation"))
            .filter(|c| !c.is_null())
        && let Ok(bytes) = serde_json::to_vec(conv)
    {
        raw = Some(bytes);
        outcome.notes.push("conversation 由旧包回填".into());
    }
    if raw.is_none() && fp.is_empty() {
        outcome.notes.push("无可收卷内容".into());
        return outcome;
    }
    // footprint：旧包成员与新收集结果归并（防重包丢旧）。
    let new_fp = fp.to_json(base_dir);
    let footprint_json = match old_doc
        .as_ref()
        .and_then(|d| d.get("footprint"))
        .filter(|f| !f.is_null())
    {
        Some(old_fp) => merge_footprint(old_fp, new_fp),
        None => new_fp,
    };
    let prompt_count = fp.runs.len() as u64;
    let pkg = archive_raw_session_package(
        base_dir,
        session8,
        raw,
        prompt_count,
        trust_policy,
        false,
        &explicit,
        Some(footprint_json),
    )
    .await;
    let Some(pkg) = pkg else {
        outcome.notes.push("打包失败（无成品）——源保留".into());
        return outcome;
    };
    outcome.archive_path = Some(pkg.path.clone());
    if pkg.status != "completed" {
        outcome.notes.push("包写盘失败（含重试）——源保留".into());
        return outcome;
    }
    outcome.packaged = true;
    if fp.incomplete {
        outcome.notes.push("足迹收集不完整——禁止删源".into());
        return outcome;
    }
    outcome.deleted = delete_session_sources(base_dir, session8, &fp, include_shared);
    outcome
}

/// 启动侧遗留扫描报告（best-effort 面）。
#[derive(Debug, Default, Clone)]
pub struct SweepReport {
    pub disabled: bool,
    pub swept: Vec<String>,
    pub shared_moved_to: Option<String>,
    pub shared_kept: bool,
    pub notes: Vec<String>,
    pub errors: Vec<String>,
}

/// 0cy：启动侧遗留扫描（生产入口——env 开关与惯例信任策略）。
pub async fn sweep_session_leftovers(
    base_dir: &Path,
    keep_session: Option<&str>,
    live_sessions: &[String],
) -> SweepReport {
    sweep_session_leftovers_with(
        base_dir,
        keep_session,
        live_sessions,
        hygiene_enabled(),
        crate::session::TrustPolicy::Enforce,
    )
    .await
}

/// 0cy：启动侧遗留扫描（注入变体；钉子用，不触 env）。
pub(crate) async fn sweep_session_leftovers_with(
    base_dir: &Path,
    keep_session: Option<&str>,
    live_sessions: &[String],
    enabled: bool,
    trust_policy: crate::session::TrustPolicy,
) -> SweepReport {
    let mut report = SweepReport::default();
    if !enabled {
        report.disabled = true;
        return report;
    }
    let candidates = scan_session_footprints(base_dir);
    // keep / live 归一为 8 字符会话语（磁盘命名口径——调用方可能给全长 id，
    // 例如 ACP 的 `sess-<uuid>`；不归一会在「同会话重启」时误扫自己）。
    let keep8: Option<String> = keep_session.map(|k| k.chars().take(8).collect());
    let live8: Vec<String> = live_sessions
        .iter()
        .map(|l| l.chars().take(8).collect())
        .collect();
    let lease_live: Vec<String> = leased_sessions(base_dir);
    let swept: Vec<String> = candidates
        .keys()
        .filter(|s| keep8.as_deref() != Some(s.as_str()))
        .filter(|s| !live8.iter().any(|l| l == *s))
        .filter(|s| !lease_live.iter().any(|l| l == *s))
        .cloned()
        .collect();
    // 共享滚动件归属：被扫集合 ∪（当前会话，若其已有足迹）中 mtime 最新者；
    // 存在其他存活会话时一律保留（不夺活会话的台账/日志）。
    let keep_is_candidate = keep8
        .as_deref()
        .map(|k| candidates.contains_key(k))
        .unwrap_or(false);
    let other_live = live8.iter().any(|l| Some(l.as_str()) != keep8.as_deref())
        || lease_live
            .iter()
            .any(|l| Some(l.as_str()) != keep8.as_deref());
    let mut winner: Option<(String, std::time::SystemTime)> = None;
    if !other_live {
        for (s8, mtime) in candidates.iter() {
            let eligible =
                swept.contains(s8) || (keep_is_candidate && keep8.as_deref() == Some(s8.as_str()));
            // 平手取后者（候选按 id 升序迭代 ⇒ 确定性；mtime 同刻仅见于
            // 同一文件系统时钟粒度内写入）。
            if eligible && winner.as_ref().map(|(_, t)| mtime >= t).unwrap_or(true) {
                winner = Some((s8.clone(), *mtime));
            }
        }
    }
    let winner_id = winner.map(|(s, _)| s);
    report.shared_kept = winner_id.is_none();
    for s8 in &swept {
        let include_shared = winner_id.as_deref() == Some(s8.as_str());
        let outcome = rollup_session(base_dir, s8, trust_policy, include_shared).await;
        if outcome.packaged {
            report.swept.push(s8.clone());
            if include_shared {
                report.shared_moved_to = Some(s8.clone());
            }
        } else {
            report
                .errors
                .push(format!("{s8}: {}", outcome.notes.join("；")));
        }
    }
    report
}

/// 扫描活区中的会话 8 前缀全集（含 mtime 最新值）——来源：侧车族文件名、
/// run 目录名、压缩摘要与回放块档文件名（设计稿 §3.1）。
fn scan_session_footprints(
    base_dir: &Path,
) -> std::collections::BTreeMap<String, std::time::SystemTime> {
    fn note(
        map: &mut std::collections::BTreeMap<String, std::time::SystemTime>,
        s8: &str,
        time: std::time::SystemTime,
    ) {
        map.entry(s8.to_string())
            .and_modify(|t| {
                if time > *t {
                    *t = time;
                }
            })
            .or_insert(time);
    }
    fn file_time(path: &Path) -> Option<std::time::SystemTime> {
        path.metadata().ok().and_then(|m| m.modified().ok())
    }
    let gsa = base_dir.join(".gsa");
    let mut map: std::collections::BTreeMap<String, std::time::SystemTime> =
        std::collections::BTreeMap::new();
    for dir_name in ["conversations", "orientation", "activations", "grill"] {
        let Ok(entries) = std::fs::read_dir(gsa.join(dir_name)) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if dir_name == "grill" && !path.extension().map(|e| e == "jsonl").unwrap_or(false) {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if let Some(mtime) = file_time(&path) {
                note(&mut map, stem, mtime);
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(gsa.join("runs")) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(s8) = run_dir_session(name) else {
                continue;
            };
            if let Some(mtime) = file_time(&path) {
                note(&mut map, &s8, mtime);
            }
        }
    }
    let compaction = gsa.join("compaction");
    if let Ok(entries) = std::fs::read_dir(&compaction) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(s8) = compaction_file_session(name) else {
                continue;
            };
            if let Some(mtime) = file_time(&path) {
                note(&mut map, &s8, mtime);
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(compaction.join("blocks")) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(s8) = blocks_file_session(name) else {
                continue;
            };
            if let Some(mtime) = file_time(&path) {
                note(&mut map, &s8, mtime);
            }
        }
    }
    map
}

/// 0cy：按需把归档包内足迹恢复回活区（回档语义；**只补缺件，绝不覆盖**）。
/// 返回（恢复件数，备注）。路径以包内成员自带 `path`（工作区相对面）为准。
fn restore_session_from_archive(
    base_dir: &Path,
    session8: &str,
    doc: &serde_json::Value,
) -> (usize, Vec<String>) {
    fn write_if_absent(base_dir: &Path, rel: &str, text: &str) -> bool {
        let path = base_dir.join(rel);
        if path.exists() {
            return false;
        }
        if let Some(parent) = path.parent()
            && std::fs::create_dir_all(parent).is_err()
        {
            return false;
        }
        std::fs::write(&path, text).is_ok()
    }
    let mut restored = 0usize;
    let mut notes: Vec<String> = Vec::new();
    if let Some(conv) = doc.get("conversation").filter(|c| !c.is_null())
        && let Ok(text) = serde_json::to_string_pretty(conv)
        && write_if_absent(
            base_dir,
            &format!(".gsa/conversations/{session8}.json"),
            &text,
        )
    {
        restored += 1;
    }
    let Some(fp) = doc.get("footprint").filter(|f| !f.is_null()) else {
        return (restored, notes);
    };
    for key in ["ledger", "orientation", "activation"] {
        let Some(member) = fp.get(key).filter(|m| !m.is_null()) else {
            continue;
        };
        let (Some(rel), Some(text)) = (
            member.get("path").and_then(|p| p.as_str()),
            member.get("text").and_then(|t| t.as_str()),
        ) else {
            continue;
        };
        if write_if_absent(base_dir, rel, text) {
            restored += 1;
        }
    }
    for key in ["grill", "compaction", "blocks", "terminal"] {
        for item in fp.get(key).and_then(|x| x.as_array()).into_iter().flatten() {
            let (Some(rel), Some(text)) = (
                item.get("path").and_then(|p| p.as_str()),
                item.get("text").and_then(|t| t.as_str()),
            ) else {
                continue;
            };
            if write_if_absent(base_dir, rel, text) {
                restored += 1;
            }
        }
    }
    for run in fp
        .get("runs")
        .and_then(|x| x.as_array())
        .into_iter()
        .flatten()
    {
        let Some(rel_dir) = run.get("path").and_then(|p| p.as_str()) else {
            continue;
        };
        for file in run
            .get("files")
            .and_then(|x| x.as_array())
            .into_iter()
            .flatten()
        {
            let (Some(name), Some(text)) = (
                file.get("name").and_then(|n| n.as_str()),
                file.get("text").and_then(|t| t.as_str()),
            ) else {
                continue;
            };
            let rel = format!("{}/{}", rel_dir.trim_end_matches('/'), name);
            if write_if_absent(base_dir, &rel, text) {
                restored += 1;
            }
        }
    }
    if restored == 0 {
        notes.push("活区无缺件（或包内无足迹段）".into());
    }
    (restored, notes)
}

/// 0br S3 批六（2026-09-25 第七用户令：Web 工作台「回档」）：移除会话的
/// 归档包（`{s8}.json.gz`＋里程碑水位），会话随即按分组规则回到活跃组。
/// 0cy 升级（设计稿 §7/D7）：**删包前按需恢复**——收卷后的会话其活区
/// 足迹已随包移出，回档＝把包内缺件（对话/台账/定向/激活/runs/压缩档/
/// 回放块/grill/终端日志）补回活区，**只补缺件、绝不覆盖**；包不可读 ⇒
/// Err 拒绝移除（防丢；宁拒不删）。包缺失 ⇒ Err（与桥 404 同口径）。
pub async fn unarchive_session_on_demand(
    base_dir: &Path,
    session8: &str,
) -> Result<String, String> {
    require_session8(session8)?;
    let archives_dir = on_demand_archives_dir(base_dir);
    let pkg = archives_dir.join(format!("{session8}.json.gz"));
    if !pkg.is_file() {
        return Err(format!("会话 {session8} 的归档包不存在（或已清扫）"));
    }
    let Some(doc) = read_archive_document(base_dir, session8) else {
        return Err(format!(
            "会话 {session8} 的归档包无法解析——拒绝移除以免数据丢失"
        ));
    };
    let (restored, notes) = restore_session_from_archive(base_dir, session8, &doc);
    std::fs::remove_file(&pkg).map_err(|e| format!("移除归档包失败: {e}"))?;
    let mut removed = 1u32;
    let milestones = archives_dir.join(format!("{session8}.milestones.json"));
    if milestones.is_file() {
        let _ = std::fs::remove_file(&milestones);
        removed += 1;
    }
    let note_text = if notes.is_empty() {
        String::new()
    } else {
        format!("；{}", notes.join("；"))
    };
    Ok(format!(
        "已移除归档包 {session8}.json.gz（{removed} 件）——会话回活跃组，数据保留；按需恢复 {restored} 件{note_text}"
    ))
}

/// 0br S3 批六（2026-09-25 第七用户令：Web 工作台「删除」）：彻底移除
/// 一个会话在本工作区 `.gsa` 下的全部数据——归档包＋里程碑水位＋对话
/// 侧车＋会话名下的全部 run journal（`RUN-{s8}-*` ∪ `RST-{s8}-*` ∪
/// `ARC-{s8}-*` ∪ `RUN-CLI-{s8}`，与重构归档同一口径再并 ARC 面）。
/// 0cy 扩面（设计稿 §7/D7）：＋定向/激活/grill/压缩摘要档/回放块档；
/// 共享滚动件（台账/终端日志）不属单会话，本操作不动。不可恢复——调用方
/// （桥/UI）必须先取得用户确认。任何一件都不存在 ⇒ Err（无数据可删）。
pub async fn delete_session_on_demand(base_dir: &Path, session8: &str) -> Result<String, String> {
    require_session8(session8)?;
    let archives_dir = on_demand_archives_dir(base_dir);
    let mut paths: Vec<PathBuf> = Vec::new();
    let pkg = archives_dir.join(format!("{session8}.json.gz"));
    if pkg.is_file() {
        paths.push(pkg);
    }
    let milestones = archives_dir.join(format!("{session8}.milestones.json"));
    if milestones.is_file() {
        paths.push(milestones);
    }
    let sidecar = conversation_sidecar_path(base_dir, session8);
    if sidecar.is_file() {
        paths.push(sidecar);
    }
    if let Ok(entries) = std::fs::read_dir(base_dir.join(".gsa").join("runs")) {
        let mut run_ids: Vec<String> = entries
            .flatten()
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| {
                name.starts_with(&format!("RUN-{session8}-"))
                    || name.starts_with(&format!("RST-{session8}-"))
                    || name.starts_with(&format!("ARC-{session8}-"))
                    // RUN-CLI 面无尾分隔符（RUN-CLI-{s8}）——必须精确匹配，
                    // 前缀匹配会误吞近似会话（钉子实证 RUN-CLI-6ab7de011）。
                    || name == &format!("RUN-CLI-{session8}")
            })
            .collect();
        run_ids.sort();
        paths.extend(
            run_ids
                .iter()
                .map(|id| base_dir.join(".gsa").join("runs").join(id)),
        );
    }
    // 0cy 扩面：定向/激活/grill/压缩摘要档/回放块档一并在「彻底删除」
    // 口径内（共享台账/终端日志不属单会话，不动）。
    let gsa = base_dir.join(".gsa");
    let orientation = gsa.join("orientation").join(format!("{session8}.json"));
    if orientation.is_file() {
        paths.push(orientation);
    }
    let activation = gsa.join("activations").join(format!("{session8}.json"));
    if activation.is_file() {
        paths.push(activation);
    }
    // 0dk S2（332）：close 的持久标记也在删除口径内（否则「已删会话」的
    // closed 标记会先于墓碑命中，close 幂等查询会把删除面说成 closed）。
    let closed_marker = session_closed_marker_path(base_dir, session8);
    if closed_marker.is_file() {
        paths.push(closed_marker);
    }
    // The destructive CLI remains keyed by s8. Deleting that namespace also
    // removes its full-id owner claim; the tombstone written below prevents
    // the deleted namespace from being silently re-created.
    let owner = session_prefix_owner_path(base_dir, session8);
    if owner.is_file() {
        paths.push(owner);
    }
    // 334（§3.3/§5.13）：lease 文件也在「彻底移除」口径内。只清未被任何
    // 进程持有的 lease（名字是完整 session id + `.lease`，按 s8 前缀扫描）。
    // 被持有的 lease 不删——那是另一个进程的存活会话，调用方应先被拒。
    if let Ok(entries) = std::fs::read_dir(gsa.join("sessions")) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("lease") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if stem.starts_with(session8) && !session_lease_held_elsewhere(base_dir, stem) {
                paths.push(path);
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(gsa.join("grill")) {
        let prefix = format!("{session8}-");
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file()
                && path.extension().map(|e| e == "jsonl").unwrap_or(false)
                && path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(|s| s == session8 || s.starts_with(&prefix))
                    .unwrap_or(false)
            {
                paths.push(path);
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(gsa.join("compaction")) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file()
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| compaction_file_session(n).as_deref() == Some(session8))
                    .unwrap_or(false)
            {
                paths.push(path);
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(gsa.join("compaction").join("blocks")) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file()
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| blocks_file_session(n).as_deref() == Some(session8))
                    .unwrap_or(false)
            {
                paths.push(path);
            }
        }
    }
    if paths.is_empty() {
        // 保留既有「无数据可删除」口径（CLI/测试依赖）；墓碑是否已存在
        // 由 `handle_session_delete` 区分 already=true。
        return Err(format!("会话 {session8} 在本工作区无数据可删除"));
    }
    // 0dk S2（332）：先立墓碑、再删数据。顺序反了就有「删到一半又被
    // prompt 物化回来」的窗口；墓碑写不成 ⇒ 拒绝删除（fail-closed）。
    if let Err(e) = write_session_tombstone(base_dir, session8, "cli_delete") {
        return Err(format!("写入删除墓碑失败（已拒绝删除，避免会话复活）: {e}"));
    }
    // 334（§3.3）：逐件记录失败、最后汇总，不再首个 `?` 中断。部分失败时
    // 墓碑已写（会话不会复活），下一次调用会继续清理剩余件——可重试。
    let mut failures: Vec<String> = Vec::new();
    for path in &paths {
        let result = if path.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        };
        if let Err(e) = result
            && e.kind() != std::io::ErrorKind::NotFound
        {
            failures.push(format!("{}: {e}", path.display()));
        }
    }
    if !failures.is_empty() {
        return Err(format!(
            "会话 {session8} 删除未完成：{} 件失败（墓碑已写入，可重试清理）: {}",
            failures.len(),
            failures.join("; ")
        ));
    }
    Ok(format!(
        "已彻底删除会话 {session8}（共 {} 件：归档包/水位/侧车/运行 journal/lease）",
        paths.len()
    ))
}

/// 334（§3.3）：CLI 删除门——跨进程 lease 探测。`orz delete-session` 在
/// 任何文件操作前必须过这一关：另一个 orz 进程（TUI/桥/`-p`）正在写该
/// 会话时，删除会半删/留墓碑并让在途 run 写入失败。返回 `lease_conflict`
/// 语义的错误，由 CLI 以非零退出码上浮。
pub async fn delete_session_checked(base_dir: &Path, session8: &str) -> Result<String, String> {
    require_session8(session8)?;
    if leased_sessions(base_dir).iter().any(|s| s == session8) {
        return Err(format!(
            "lease_conflict: 会话 {session8} 正被另一个 orz 进程持有（lease 未释放）；\
             请先关闭占用该会话的窗口/进程，或使用 Web「关闭会话」后再删除"
        ));
    }
    let was_deleted = session_tombstoned(base_dir, session8);
    match delete_session_on_demand(base_dir, session8).await {
        Ok(message) => Ok(message),
        // 墓碑已在、且已无残留：幂等删除对 CLI 是成功（exit 0），不是错误。
        Err(detail) if was_deleted && detail.contains("无数据可删除") => {
            Ok(format!("会话 {session8} 已删除，无残留数据"))
        }
        Err(detail) => Err(detail),
    }
}

/// 删除/回档面的会话段门：严格 8 位小写十六进制（会话 id＝UUID 前 8 字
/// 符）。破坏性操作取最严口径——其余形态一律拒绝，不进入文件系统。
fn require_session8(session8: &str) -> Result<(), String> {
    if session8.len() == 8
        && session8
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        Ok(())
    } else {
        Err(format!("无效的会话标识: {session8}"))
    }
}

/// 从 run journal 机械重构会话对话（0br S3 批三，仅按需归档的无侧车
/// 回退路径）：`prompt_submitted` → 用户消息、`model_output`（有正文或
/// 工具调用）→ 助手消息。run 面＝`RUN-{s8}-*` 前缀 ∪ `RUN-CLI-{s8}` 精确
/// （与三键段 journal 键同一口径），按 **run 序号数值**排序、run 内 sequence
/// 序。零对话事实 ⇒ `None`。产出即「重构事实」，非零变换侧车拷贝。
///
/// 2026-10-21 恢复修复（两个真机 P0）：
/// 1. 旧实现按字符串排序 run id，`RUN-…-10` 排在 `RUN-…-2` 之前——十轮以上
///    的会话被拼成时间乱序（真机 `RUN-c23e0aaa-*` 实测）。现按末尾序号数值
///    排序，无序号形态（`RUN-CLI-<s8>`）稳定置后。
/// 2. 旧实现把 `model_output.tool_calls` 原样写入重构对话，但 journal 的
///    `tool_completed` **不携带工具结果正文**——重构产物必然是一串没有
///    `tool` 回应的 assistant 声明，下一次 prompt 被 provider 以
///    “tool_calls must be followed by tool messages” 拒绝。重构面不再保留
///    调用声明，只保留有正文的助手消息；工具事实仍在 journal，模型需要时
///    重新调用。调用方在包内保留 `reconstructed_from_journal` 标记，装载
///    路径据此可重放修正。
fn reconstruct_conversation_from_journal(
    base_dir: &Path,
    session8: &str,
) -> Option<(StoredConversation, Vec<String>)> {
    let runs_dir = base_dir.join(".gsa").join("runs");
    let mut ids: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&runs_dir) {
        ids.extend(
            entries
                .flatten()
                .filter(|e| e.path().is_dir())
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|name| {
                    name.starts_with(&format!("RUN-{session8}-"))
                        || name == &format!("RUN-CLI-{session8}")
                }),
        );
    }
    ids.sort_by_key(|id| run_sort_key(id));
    if ids.is_empty() {
        return None;
    }

    let mut messages: Vec<Message> = Vec::new();
    let mut assistant_rounds = 0u64;
    let mut any_success = false;
    let mut started_at: Option<f64> = None;
    let mut context_scale_notified: Vec<String> = Vec::new();
    let mut previous_run_prompt: Option<String> = None;
    let mut previous_run_finished = false;
    for run_id in &ids {
        let Ok(text) = std::fs::read_to_string(runs_dir.join(run_id).join("events.jsonl")) else {
            continue;
        };
        let events: Vec<serde_json::Value> = text
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .collect();
        if started_at.is_none() {
            started_at = events
                .first()
                .and_then(|ev| ev.get("timestamp"))
                .and_then(serde_json::Value::as_str)
                .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                .map(|t| t.timestamp() as f64);
        }
        let run_finished = events.iter().any(|ev| {
            ev.get("event_type").and_then(serde_json::Value::as_str) == Some("run_finished")
        });
        let mut run_users: Vec<Message> = Vec::new();
        let mut run_assistants: Vec<Message> = Vec::new();
        let mut run_assistant_rounds = 0u64;
        let mut run_context_scale: Vec<String> = Vec::new();
        for ev in &events {
            match ev.get("event_type").and_then(serde_json::Value::as_str) {
                Some("prompt_submitted") => {
                    let prompt = ev
                        .get("payload")
                        .and_then(|p| p.get("prompt"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default();
                    if !prompt.trim().is_empty() {
                        run_users.push(Message {
                            role: Role::User,
                            content: prompt.to_string(),
                            tool_call_id: None,
                            tool_calls: Vec::new(),
                            reasoning_content: None,
                            round: None,
                        });
                    }
                }
                Some("model_output") => {
                    let payload = ev.get("payload");
                    let content = payload
                        .and_then(|p| p.get("text"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let has_text = !content.trim().is_empty();
                    let has_calls = payload
                        .and_then(|p| p.get("tool_calls"))
                        .and_then(serde_json::Value::as_array)
                        .is_some_and(|calls| !calls.is_empty());
                    if has_text || has_calls {
                        run_assistant_rounds += 1;
                    }
                    // 工具声明不重放（journal 没有结果正文，重放必成孤立声明）；
                    // 只有正文进入重构对话。
                    if has_text {
                        run_assistants.push(Message {
                            role: Role::Assistant,
                            content,
                            tool_call_id: None,
                            tool_calls: Vec::new(),
                            reasoning_content: None,
                            round: None,
                        });
                    }
                }
                // v7 会话级水位：成功 run 的机械审查事实里带已 fire 的
                // `context_scale:<key>`。旧重构丢失水位 ⇒ 恢复后同一档位
                // 重发（真机 RUN-c23e0aaa-18 的 192k/256k 重发即此）。
                Some("mechanical_audit_update") => {
                    let payload = ev.get("payload");
                    if payload
                        .and_then(|p| p.get("kind"))
                        .and_then(serde_json::Value::as_str)
                        == Some("context_scale")
                        && let Some(key) = payload
                            .and_then(|p| p.get("payload"))
                            .and_then(|p| p.get("key"))
                            .and_then(serde_json::Value::as_str)
                            .and_then(|key| key.strip_prefix("context_scale:"))
                        && !run_context_scale.iter().any(|seen| seen == key)
                    {
                        run_context_scale.push(key.to_string());
                    }
                }
                _ => {}
            }
        }
        let first_prompt = run_users.first().map(|message| message.content.clone());
        // 失败 run 若是成功 run 的“同问重试”（prompt 与前一个已成功 run
        // 相同），不再把重复 user 塞进历史；其余失败 run 的**用户输入**保留
        // （它是用户事实，且丢失会让“继续”答非所问），但**助手输出**一律
        // 丢弃（SUCCESS-ONLY）。
        let retry_of_success = !run_finished
            && previous_run_finished
            && previous_run_prompt.as_deref() == first_prompt.as_deref();
        if !retry_of_success {
            for message in run_users {
                if messages.last().is_some_and(|previous| {
                    previous.role == Role::User && previous.content == message.content
                }) {
                    continue;
                }
                messages.push(message);
            }
        }
        if run_finished {
            any_success = true;
            assistant_rounds += run_assistant_rounds;
            messages.extend(run_assistants);
            for key in run_context_scale {
                if !context_scale_notified.iter().any(|seen| seen == &key) {
                    context_scale_notified.push(key);
                }
            }
        }
        previous_run_prompt = first_prompt;
        previous_run_finished = run_finished;
    }
    if messages.is_empty() {
        return None;
    }
    let snapshot = TemporalSessionSnapshot {
        round: assistant_rounds,
        has_success: any_success,
        current_domain: orz_assurance::lif::Domain::Normal,
        entry_round: 0,
        spikes: Vec::new(),
        rli_shadow: None,
    };
    let mut conversation = StoredConversation::full(
        session8,
        messages,
        &snapshot,
        started_at,
        &Blackboard::default(),
    );
    conversation.blackboard = None; // 重构面无黑板事实，不落默认空黑板
    conversation.context_scale_notified = context_scale_notified;
    conversation.reconstructed_from_journal = true;
    Some((conversation, ids))
}

/// Run-id 排序键：`RUN-{s8}-{n}` / `RST-{s8}-{n}` 按末尾序号**数值**排；
/// `RUN-CLI-{s8}` 等无序号形态稳定置后（同前缀内按字符串序）。
fn run_sort_key(run_id: &str) -> (u8, u64, String) {
    match run_id.rsplit_once('-') {
        Some((_, suffix)) if suffix.bytes().all(|b| b.is_ascii_digit()) && !suffix.is_empty() => (
            0,
            suffix.parse::<u64>().unwrap_or(u64::MAX),
            run_id.to_string(),
        ),
        _ => (1, 0, run_id.to_string()),
    }
}

/// `RUN-{s8}-{n}` 序号是否从 0 开始**连续无缺口**（含无头 CLI 单 run）。
/// 装载侧只在覆盖完整会话时用 journal 重放覆盖侧车——retention 清掉早期
/// run 后重放只剩后半段，拿它覆盖会丢历史。缺口即拒绝重放、退化为就地
/// 配对修复。
fn journal_covers_session(base_dir: &Path, session8: &str) -> bool {
    let runs = base_dir.join(".gsa").join("runs");
    let Ok(entries) = std::fs::read_dir(runs) else {
        return false;
    };
    let prefix = format!("RUN-{session8}-");
    let mut ordinals: Vec<u64> = Vec::new();
    let mut cli_run = false;
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name == format!("RUN-CLI-{session8}") {
            cli_run = true;
            continue;
        }
        let Some(suffix) = name.strip_prefix(&prefix) else {
            continue;
        };
        if let Ok(ordinal) = suffix.parse::<u64>() {
            ordinals.push(ordinal);
        }
    }
    if ordinals.is_empty() {
        return cli_run;
    }
    ordinals.sort_unstable();
    ordinals.dedup();
    ordinals.first() == Some(&0)
        && ordinals
            .windows(2)
            .all(|pair| pair[1] == pair[0].saturating_add(1))
}

/// 同步打包阶段：校验原始 sidecar 字节 → gzip → digest（tmp + rename）。
/// 0br S3 拆分：读文件由调用方负责（磁盘侧车或 journal 重构字节同一入口）。
fn package_archive_raw(
    base_dir: &Path,
    session_id: &str,
    raw_sidecar: Option<&[u8]>,
    prompt_count: u64,
    explicit_runs: &[String],
    footprint: Option<&serde_json::Value>,
) -> Option<PackagedSessionArchive> {
    // 纯打包 = 对既有内容原样压缩；空内容 → 无可存档。0cy：收卷路径允许
    // 「无对话但有足迹」——conversation 置 null，footprint 承载全部内容。
    let parsed = match raw_sidecar {
        Some(bytes) => match serde_json::from_slice::<StoredConversation>(bytes) {
            Ok(parsed) => Some(parsed),
            Err(_) => {
                tracing::warn!(
                    "session archive skipped: corrupt sidecar {}",
                    conversation_sidecar_path(base_dir, session_id).display()
                );
                return None;
            }
        },
        None => None,
    };
    let suffix: String = session_id.chars().take(8).collect();
    let archive_dir = archives_root(base_dir);
    let final_path = archive_dir.join(format!("{suffix}.json.gz"));
    // 355 批（2026-10-25，353 §9.1 漏网收口）：时间戳转北京时间。消费面
    // 勘定：archive_id 只进 `session_archive` journal 事件载荷（审计标签）
    // 与本函数的 tmp 文件名（写时唯一性）——无任何排序/取最新消费点
    // （成品包恒为单个覆盖写文件 `{s8}.json.gz`，列表排序用文件 mtime）。
    // 用紧凑 `%z`（`+0800`）而非 RFC3339 `+08:00`：archive_id 会嵌进 tmp
    // 文件名，冒号在 Windows 文件名非法；紧凑形仍显式携带偏移、无歧义。
    let archive_id = format!(
        "{session_id}-{}",
        chrono::Utc::now()
            .with_timezone(&orz_assurance::clock::beijing())
            .format("%Y%m%dT%H%M%S%z")
    );
    // 动态上下文滑块 S1（2026-09-15，设计 §3.5）：包内容改为信封——
    // `conversation` 成员＝磁盘 sidecar 的原始字节（零内容变换），
    // `archive_keys`＝三键互标段（LIF 会话轮跨度／台账 `[seq]` 跨度／
    // journal run+sequence，外加窗口轮跨度临时键与 A 类压缩存档清单）。
    // 0cy：v0.3 追加 `footprint` 全量快照段（无对话时 `conversation:null`）。
    let archive_keys = build_archive_keys(base_dir, session_id, parsed.as_ref(), explicit_runs);
    let conversation_tokens = parsed
        .as_ref()
        .map(estimate_conversation_tokens)
        .unwrap_or(0);
    let Some(package_bytes) = build_archive_envelope(raw_sidecar, &archive_keys, footprint) else {
        tracing::warn!(
            "session archive skipped: sidecar is not valid UTF-8 ({})",
            conversation_sidecar_path(base_dir, session_id).display()
        );
        return None;
    };
    // 终点疲劳水位（百分比，0–100）：黑板 live 紧凑 JSON 字节 / W。
    let fatigue_pct = parsed
        .as_ref()
        .and_then(|p| p.blackboard.as_ref())
        .map(|bb| {
            let bytes = serde_json::to_vec(bb).map(|v| v.len()).unwrap_or(0);
            orz_loop::fatigue::fatigue_percent(bytes, orz_loop::fatigue::live_budget_bytes())
        })
        .unwrap_or(0);

    let mut attempts = 0u32;
    let mut status = "failed";
    let mut digest = String::new();
    const MAX_ATTEMPTS: u32 = 3;
    while attempts < MAX_ATTEMPTS {
        attempts += 1;
        if std::fs::create_dir_all(&archive_dir).is_err() {
            continue;
        }
        let tmp_path = archive_dir.join(format!(".{suffix}.{archive_id}.tmp"));
        let write_ok = (|| -> std::io::Result<()> {
            let file = std::fs::File::create(&tmp_path)?;
            let mut enc = GzEncoder::new(file, Compression::default());
            enc.write_all(&package_bytes)?;
            enc.finish()?;
            Ok(())
        })();
        if write_ok.is_err() {
            let _ = std::fs::remove_file(&tmp_path);
            continue;
        }
        let Ok(bytes) = std::fs::read(&tmp_path) else {
            let _ = std::fs::remove_file(&tmp_path);
            continue;
        };
        digest = orz_assurance::journal::sha256_hex(&bytes);
        // 替换既有归档：Windows rename 不能覆盖目标，先 remove 再 rename
        // （非严格原子——B3 复审登记；首次写入为原子 tmp+rename）。
        if final_path.exists() {
            let _ = std::fs::remove_file(&final_path);
        }
        match std::fs::rename(&tmp_path, &final_path) {
            Ok(_) => {
                status = "completed";
                break;
            }
            Err(_) => {
                let _ = std::fs::remove_file(&tmp_path);
            }
        }
    }
    if status == "failed" {
        tracing::warn!(
            "session archive failed after {attempts} attempts: {}",
            final_path.display()
        );
    }
    Some(PackagedSessionArchive {
        archive_id,
        run_id: format!("ARC-{suffix}-{prompt_count}"),
        path: final_path,
        digest,
        status: status.to_string(),
        attempts,
        fatigue_pct,
        conversation_tokens,
    })
}

/// 动态上下文滑块 S1（2026-09-15，设计 §3.5）：归档包信封装配——
/// `conversation` 成员直接嵌入 sidecar 的**原始 JSON 文本**（不 parse→
/// re-serialize ⇒ 纯打包零内容变换不变量保持；旧读者仍可由 `decode_archive_package`
/// 兼容读取）。`raw_sidecar` 非 UTF-8 ⇒ `None`（调用方 warn 后跳过，与
/// 损坏 sidecar 同语义）。`archive_keys` 序列化失败同样回落 `None`（结构由
/// 本模块机械构造，正常不可达；fail-closed 优于写半个包）。
fn build_archive_envelope(
    raw_sidecar: Option<&[u8]>,
    archive_keys: &serde_json::Value,
    footprint: Option<&serde_json::Value>,
) -> Option<Vec<u8>> {
    let conversation = match raw_sidecar {
        Some(bytes) => std::str::from_utf8(bytes).ok()?,
        None => "null",
    };
    let keys = serde_json::to_string(archive_keys).ok()?;
    // 0cy：`footprint` 全量快照段（close/headless/收卷三条收集路径；其余写
    // `null`——旧读者对新增成员透明，见设计稿 §4.1）。
    let footprint = match footprint {
        Some(value) => serde_json::to_string(value).ok()?,
        None => "null".to_string(),
    };
    Some(format!(
        "{{\"schema\":\"{ARCHIVE_PACKAGE_SCHEMA}\",\"conversation\":{conversation},\"archive_keys\":{keys},\"footprint\":{footprint}}}"
    )
    .into_bytes())
}

/// 归档包信封的 schema 标识（S1 起；`decode_archive_package` 用它区分
/// 新信封与旧裸包）。0cy（2026-10-11）：v0.2 → v0.3——新增 `footprint`
/// 全量快照段（conversation/archive_keys 语义不变；读取侧 tolerant 兼容
/// v0.2 与旧裸包）。
const ARCHIVE_PACKAGE_SCHEMA: &str = "session-archive-package-v0.3";

/// 动态上下文滑块 S1（2026-09-15，设计 §3.5）：归档包 tolerant 解码——
/// 新信封（`conversation` ＋ `archive_keys`）与**旧裸包**（gzip 内容直接是
/// `StoredConversation`）都接受，返回 (对话, 可选的 archive_keys)。
/// 回读路径与测试共用同一入口，避免两处各自解析漂移。
/// 当前生产侧无包回读点（会话续接走 conversation sidecar，journal 走逐事件
/// 链）——本入口先服务归档一致性测试与将来的离线回读/核验工具，故显式
/// `allow(dead_code)` 而非删除（删掉就得让每个读者各自实现信封判别）。
#[allow(dead_code)]
fn decode_archive_package(bytes: &[u8]) -> Option<(StoredConversation, Option<serde_json::Value>)> {
    if let Ok(stored) = serde_json::from_slice::<StoredConversation>(bytes) {
        return Some((stored, None));
    }
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let conversation = value.get("conversation")?;
    let stored: StoredConversation = serde_json::from_value(conversation.clone()).ok()?;
    Some((stored, value.get("archive_keys").cloned()))
}

/// 动态上下文滑块 S1（设计 §3.5 判据「存档一致性（三键）」）：归档包
/// `archive_keys` 段——**机械派生、零模型调用、best-effort**（数据源缺失给
/// 确定结构 `exists=false`/空数组，绝不 panic，也绝不整段缺失）。
///
/// 三键口径（v6 更正后的键名，尾批 §7 落地前给会话级退化）：
/// 1. **会话相对 LIF 轮**：S1 给会话级跨度（`entry_round`→`round`，
///    来自 sidecar 的 `lif` 快照）＋ `window_rounds` 临时键（窗口内声明轮
///    跨度，`axis="window"`，尾批换成逐段 LIF 轮区间）；
/// 2. **台账 `[seq]`**：`.gsa/ledger/current.md` 的全局行序号跨度与行数
///    （行格式见 `orz-loop/action_ledger.rs::external_row_line`：`[<seq>] …`，
///    一条逻辑记录＝一个物理行）；
/// 3. **journal run+sequence**：本会话 run 目录（`.gsa/runs/RUN-<session8>-*`，
///    run id 口径见本文件 `format!("RUN-{suffix}-{prompt_number}")`）的
///    事件数与该文件首/末 `sequence`（首末两行各解析一次，避免整刊反序列化）。
///
/// 另附 A 类（机械压缩部分）清单：`.gsa/compaction/compaction-*.md` 的
/// 路径与字节数（B 类以 journal 为准，包内只留 run id/路径指针，避免整包膨胀）。
fn build_archive_keys(
    base_dir: &Path,
    session_id: &str,
    parsed: Option<&StoredConversation>,
    explicit_runs: &[String],
) -> serde_json::Value {
    let suffix: String = session_id.chars().take(8).collect();
    let lif = parsed.and_then(|p| p.lif.as_ref());
    let tool_rounds = parsed
        .map(|p| {
            p.messages
                .iter()
                .filter(|m| m.role == Role::Assistant && !m.tool_calls.is_empty())
                .count() as u64
        })
        .unwrap_or(0);
    let ledger = ledger_key_facts(&base_dir.join(".gsa").join("ledger").join("current.md"));
    let journal = journal_key_facts(&base_dir.join(".gsa").join("runs"), &suffix, explicit_runs);
    let compaction = compaction_archive_facts(&base_dir.join(".gsa").join("compaction"));
    serde_json::json!({
        "axis_note": "LIF 逐段映射随尾批（CONTEXT_DYNAMIC_SLIDER_DESIGN §7）落地；\
                      S1 提供会话级 LIF 轮跨度（entry_round→round）与窗口轮跨度\
                      （window_rounds.axis=\"window\"，临时代用键，非全局键）。",
        "lif": {
            "round_start": lif.map(|l| l.entry_round),
            "round_end": lif.map(|l| l.round),
            "domain": lif.map(|l| l.current_domain.as_str()),
            "session_started_at": parsed.and_then(|p| p.session_started_at),
        },
        "window_rounds": {
            "axis": "window",
            "provisional": true,
            "start": 1,
            "end": tool_rounds,
        },
        "ledger": ledger,
        "journal": journal,
        "compaction": compaction,
    })
}

/// 台账文件的 `[seq]` 跨度（不存在 ⇒ `exists=false` 且其余为 null/0）。
fn ledger_key_facts(path: &Path) -> serde_json::Value {
    let mut rows = 0u64;
    let mut first_seq: Option<u64> = None;
    let mut last_seq: Option<u64> = None;
    if let Ok(text) = std::fs::read_to_string(path) {
        for line in text.lines() {
            let seq = line
                .trim_start()
                .strip_prefix('[')
                .and_then(|rest| rest.split(']').next())
                .and_then(|s| s.trim().parse::<u64>().ok());
            if let Some(seq) = seq {
                rows += 1;
                first_seq.get_or_insert(seq);
                last_seq = Some(seq);
            }
        }
        return serde_json::json!({
            "path": ".gsa/ledger/current.md",
            "exists": true,
            "first_seq": first_seq,
            "last_seq": last_seq,
            "rows": rows,
        });
    }
    serde_json::json!({
        "path": ".gsa/ledger/current.md",
        "exists": false,
        "first_seq": serde_json::Value::Null,
        "last_seq": serde_json::Value::Null,
        "rows": 0,
    })
}

/// run journal 键事实：按 `RUN-{suffix}-*` 前缀扫描 run 目录，外加
/// `explicit_runs` 显式注入（0ak——无头 run id `RUN-CLI-{ts}` 不携带会话段，
/// 前缀扫描不中，由收尾归档注入本次 run；重复注入去重，合并后排序保证
/// 键序确定）。逐 run 读取 `events.jsonl` 的首末 sequence 与事件数。
fn journal_key_facts(runs_dir: &Path, suffix: &str, explicit_runs: &[String]) -> serde_json::Value {
    let mut ids: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(runs_dir) {
        ids.extend(
            entries
                .flatten()
                .filter(|e| e.path().is_dir())
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|name| name.starts_with(&format!("RUN-{suffix}-"))),
        );
    }
    for run_id in explicit_runs {
        if !ids.contains(run_id) {
            ids.push(run_id.clone());
        }
    }
    ids.sort_by_key(|id| run_sort_key(id));
    let mut runs: Vec<serde_json::Value> = Vec::new();
    for run_id in ids {
        let events_path = runs_dir.join(&run_id).join("events.jsonl");
        let Ok(text) = std::fs::read_to_string(&events_path) else {
            continue;
        };
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        let seq_of = |line: &str| -> Option<u64> {
            serde_json::from_str::<serde_json::Value>(line)
                .ok()?
                .get("sequence")?
                .as_u64()
        };
        let first_sequence = lines.first().and_then(|l| seq_of(l)).unwrap_or(0);
        let last_sequence = lines
            .last()
            .and_then(|l| seq_of(l))
            .unwrap_or(first_sequence);
        runs.push(serde_json::json!({
            "run_id": run_id,
            "first_sequence": first_sequence,
            "last_sequence": last_sequence,
            "events": lines.len() as u64,
        }));
    }
    serde_json::json!({ "runs": runs })
}

/// A 类压缩摘要存档清单（`.gsa/compaction/compaction-*.md`）——只列路径与
/// 字节数，内容留在原文件（包内不复制，避免整包膨胀）。
fn compaction_archive_facts(dir: &Path) -> serde_json::Value {
    let mut items: Vec<serde_json::Value> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("compaction-") && n.ends_with(".md"))
            })
            .collect();
        files.sort();
        for path in files {
            let id = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            items.push(serde_json::json!({
                "id": id,
                "path": format!(".gsa/compaction/{}", path.file_name().and_then(|n| n.to_str()).unwrap_or_default()),
                "bytes": bytes,
            }));
        }
    }
    serde_json::Value::Array(items)
}

/// 全量会话 token 估算——与 orz-loop `compact::estimate_messages_tokens`
/// **同口径**（每消息 content ＋ reasoning ＋ tool_calls 名/参数 字符数 ÷2
/// 求和；该函数为 `pub(crate)`，跨 crate 无法复用，故此处镜像并在此注明
/// 单一来源）。用于增量归档里程碑（实际上下文刻度，非视图刻度）。
///
/// 审查修正批（2026-09-15，审查 P2④）：**「同尺」指口径同源，不等于读数等值**
/// ——本函数量的是**写回 sidecar 的会话**（机械注入块已被 `is_injected_block_text`
/// 过滤剔除），而 loop 侧 `estimate_messages_tokens(messages)` 量的是**含注入块的
/// 运行期会话**（`[CONTEXT_SCALE …]`／窗口提示／orientation／预算块…）⇒ 同一时刻
/// 本读数系统性偏低，差值＝会话内注入块累积量（长单对话下不可忽略）。里程碑只需
/// 单调＋幂等，故不要求与提醒读数逐 token 对齐（设计 §3.5.1「同尺」按此口径读）。
fn estimate_conversation_tokens(conversation: &StoredConversation) -> u64 {
    conversation
        .messages
        .iter()
        .map(|m| {
            let mut chars = m.content.chars().count() as u64;
            if let Some(reasoning) = &m.reasoning_content {
                chars += reasoning.chars().count() as u64;
            }
            for call in &m.tool_calls {
                chars += call.name.chars().count() as u64;
                chars += serde_json::to_string(&call.arguments)
                    .map(|s| s.chars().count() as u64)
                    .unwrap_or(0);
            }
            chars / 2
        })
        .sum()
}

/// 「上次归档读数」文件（会话级；单调水位）。
fn archive_milestone_path(base_dir: &Path, session_id: &str) -> PathBuf {
    let suffix: String = session_id.chars().take(8).collect();
    archives_root(base_dir).join(format!("{suffix}.milestones.json"))
}

/// 读「上次归档读数」（缺失/损坏 ⇒ None ⇒ 视为尚无归档）。
fn last_archived_tokens(base_dir: &Path, session_id: &str) -> Option<u64> {
    let raw = std::fs::read_to_string(archive_milestone_path(base_dir, session_id)).ok()?;
    serde_json::from_str::<serde_json::Value>(&raw)
        .ok()?
        .get("archived_tokens")?
        .as_u64()
}

/// 写「上次归档读数」（best-effort：失败只 warn，绝不影响归档结论）。
fn record_archived_tokens(base_dir: &Path, session_id: &str, tokens: u64) {
    let path = archive_milestone_path(base_dir, session_id);
    if let Some(parent) = path.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        tracing::warn!(
            "archive milestone dir create failed ({}): {e}",
            parent.display()
        );
        return;
    }
    let payload = serde_json::json!({
        "archived_tokens": tokens,
        // 355 批（2026-10-25，353 §9.1 漏网收口）：北京时间秒级 RFC3339。
        // 消费面勘定：唯一读者 orz-web `archives.rs::milestone_facts` 把
        // `archived_at` 当不透明展示串透传（列表排序用文件 mtime，
        // `last_archived_tokens` 只读 `archived_tokens`），无字符串比较，
        // 偏移改写不影响行为。
        "archived_at": orz_assurance::clock::to_beijing_opts(
            chrono::Utc::now(),
            chrono::SecondsFormat::Secs,
        ),
    });
    if let Err(e) = std::fs::write(&path, payload.to_string()) {
        tracing::warn!("archive milestone write failed ({}): {e}", path.display());
    }
}

/// 动态上下文滑块 S1（设计 §3.5 DP-11④）：增量归档**是否到期**——
/// 实际上下文估算 ≥500K 且（尚无归档 或 ≥ 上次归档读数 ＋500K）。纯机械、
/// 单调（水位只在包写成功后推进）⇒ 同一里程碑不会重复打包。
/// 0dd（2026-10-16）后消费者＝无头车道（0ak）——交互车道 run 尾半边退役。
fn incremental_archive_due(
    base_dir: &Path,
    session_id: &str,
    conversation: &StoredConversation,
) -> bool {
    let tokens = estimate_conversation_tokens(conversation);
    if tokens < ARCHIVE_INCREMENT_TOKENS {
        return false;
    }
    match last_archived_tokens(base_dir, session_id) {
        Some(previous) => tokens >= previous.saturating_add(ARCHIVE_INCREMENT_TOKENS),
        None => true,
    }
}

/// 无头一次性 run 收尾归档的结果（0ak）。`archived = false` 时其余字段
/// 均为初始值——未跨里程碑 ⇒ 零产物（不落侧车、不打包、无 ARC journal）。
#[derive(Debug, Clone)]
pub struct HeadlessRunArchive {
    pub session_id: String,
    /// 对话侧车是否落盘。无头口径：仅在归档到期时落（侧车的唯一消费者是
    /// 归档打包；未到期不留 `.gsa/conversations/` 产物——与 ACP 车道
    /// 「每个成功 prompt 都落侧车」的差异属设计边界，ADR-0010 §14.68）。
    pub sidecar_written: bool,
    /// 里程碑增量归档包是否写盘成功（含 ARC `session_archive` 事件）。
    pub archived: bool,
    pub archive_path: Option<PathBuf>,
    /// 归档发生时的全量会话 token 估算（chars/2，与增量归档判据同尺）。
    pub conversation_tokens: Option<u64>,
}

/// 0ak（2026-09-16 用户裁决采 B，`GAP-INCREMENTAL-ARCHIVE-HEADLESS`）：无头
/// `-p` 一次性 run 的会话持久化与里程碑增量归档。一次性 run 现在携带会话
/// 对话（调用方以空 `Vec` 起点随 run 线程携带、成功后取回传入），本函数按
/// `StoredConversation` 既有形态装配侧车，并在跨 500K 里程碑时打包
/// `.gsa/archives/<session8>.json.gz` 三键包——判定（`incremental_archive_due`）、
/// 打包（`package_session_archive`）与 ARC 审计 journal 全部复用 ACP 车道
/// 同一套原语，禁第二套实现。
///
/// 与 ACP 车道的口径差异（设计边界，须与 ADR-0010 §14.68 保持一致）：
/// ① 一次性 run 无 close 语义 ⇒ 只做里程碑增量归档，会话关闭归档不适用；
/// ② 侧车仅在归档到期时落盘（消费者只有打包）；③ 跨调用对话恢复不开启
/// ——每次 `-p` 生成全新会话身份（GAP-CONVERSATION-RESTORE 边界不变）。
/// best-effort：源损坏/打包失败只 warn，绝不影响 run 结局。
#[allow(clippy::too_many_arguments)]
pub async fn headless_session_archive(
    base_dir: &Path,
    session_id: &str,
    run_id: &str,
    messages: Vec<Message>,
    temporal: &TemporalSessionSnapshot,
    session_started_at: Option<f64>,
    blackboard: &Blackboard,
    context_scale_notified: Vec<String>,
    trust_policy: crate::session::TrustPolicy,
) -> HeadlessRunArchive {
    let mut result = HeadlessRunArchive {
        session_id: session_id.to_string(),
        sidecar_written: false,
        archived: false,
        archive_path: None,
        conversation_tokens: None,
    };
    let mut full = StoredConversation::full(
        session_id,
        messages,
        temporal,
        session_started_at,
        blackboard,
    );
    // v7（DP-16）水位随侧车同源落盘（一次性 run 恢复不开启，纯审计保真）。
    full.context_scale_notified = context_scale_notified;
    if !incremental_archive_due(base_dir, session_id, &full) {
        return result;
    }
    let _ = persist_conversation_sidecar(base_dir, &full);
    result.sidecar_written = !full.messages.is_empty();
    // 三键 journal 键按 `RUN-{session8}-` 前缀扫描；无头 run id
    // （`RUN-CLI-{ts}`）不携带会话段 ⇒ 显式注入本次 run（去重合并）。
    let explicit = [run_id.to_string()];
    let Some(pkg) = archive_session_package(
        base_dir,
        session_id,
        1, // 一次性 run = 单 prompt（ARC 审计 run id 的计数段）
        trust_policy,
        true,
        true, // 0cy：收尾包带足迹全量快照（不删源）
        &explicit,
    )
    .await
    else {
        return result;
    };
    if pkg.status == "completed" {
        result.archived = true;
        result.archive_path = Some(pkg.path);
        result.conversation_tokens = Some(pkg.conversation_tokens);
    }
    result
}

/// Grill-mode session state (2026-08-08 write-placement slice, design §3):
/// the accumulated conversation (persists across turns), the turn counter,
/// and the audit JSONL path. Independent of run journals — a grill session
/// is recorded to `{cwd}/.gsa/grill/<session8>.jsonl`, never into `.gsa/runs/`
/// (run = single-run integrity unit; zero run-event schema involvement).
struct GrillSession {
    session_id: String,
    messages: Vec<Message>,
    turn: u64,
    /// Monotonic episode number (2026-08-08 review D2-7): a finished grill
    /// session followed by a new `/grill` reuses the same session JSONL —
    /// the episode field disambiguates turn numbering across episodes.
    episode: u32,
    log_path: PathBuf,
}

/// Built-in default grill protocol template (design §3): Socratic
/// questioning — one question at a time, every question carries a
/// recommended answer, decision tree depth-first, explore the codebase
/// first. Overridable via `{cwd}/.gsa/grill/SKILL.md` (改模板不发版).
const DEFAULT_GRILL_TEMPLATE: &str = "\
[GRILL 模式] 你是设计拷问者（grill-me 协议，Matt Pocock/MIT）。本次对话是设计讨论：\
一次只问一个问题；每个问题必须附带你推荐的答案（\"推荐: ...\"）；按决策树深度优先\
推进；提问前先用只读工具探索代码库（read_file/grep/list_dir）。用户输入即对上一问\
的回答。[/GRILL 模式]";

/// `/grill-finish` summary instruction — the final turn asks for the
/// "shared understanding reached" summary + the locked decision list, then
/// the session is archived.
const GRILL_FINISH_PROMPT: &str = "\
[GRILL 结束] 请输出「共享理解达成」总结：本次讨论达成的结论、锁定的决策清单（逐条）、\
以及仍待定的问题（如有）。[/GRILL 结束]";

/// The ACP server — holds active sessions and dispatches requests.
pub struct AcpServer {
    sessions: Arc<Mutex<HashMap<String, StoredSession>>>,
    /// 0dk S2（332）：内存会话表上限（`ORZ_SESSION_CAP`，0＝不限）。超限
    /// 只驱逐「无在途 run」的 LRU；`active` 永不驱逐（设计 §8）。
    session_cap: usize,
    /// 0dk S2（332）：本进程最近一次 attach 的工作区根。close/state 对
    /// 「内存表里没有」的会话也要能查 closed/tombstone 标记——桥每个
    /// workspace 一个 child，这个根就是本 child 的归属根。
    default_base: Mutex<Option<PathBuf>>,
    /// Outbound ACP gateway (agent → client messages: permissions etc.).
    /// `None` in headless mode — permission prompts fail closed.
    gateway: Arc<Mutex<Option<AcpAgentGatewaySender>>>,
    /// Model gateway for agent turns (scripted FakeProvider offline).
    model_gateway: Arc<dyn ModelGateway>,
    /// ACAF (ADR-0011): optional signer-process client threaded into every
    /// session controller. `None` = unticketed; combined with
    /// `acaf_fail_closed` the controller refuses runs without a fabric
    /// (D-15 fail-fast).
    acaf: Option<Arc<tokio::sync::Mutex<AcafClient>>>,
    /// ACAF fail-closed enforcement for sessions started by this server
    /// (production flip 2026-08-16: the binary entrypoint sets this from
    /// `ORZ_ACAF_FAIL_CLOSED`; unset = enforced).
    acaf_fail_closed: bool,
    /// Per-session in-flight run state (Phase 3 slice #7 token map, extended
    /// slice #11 P2-2 to cover restores). One lock, one map: check + insert
    /// happen in a single critical section, so prompt-vs-restore and
    /// restore-vs-restore exclusions are atomic — no check-then-act window
    /// survives concurrent dispatch (the SSE entry). A `Prompt` token is
    /// inserted when a prompt starts and removed on every completion path —
    /// a cancel arriving after completion is a benign no-op.
    runs: Arc<Mutex<HashMap<String, RunInFlight>>>,
    /// Sessions that cancelled while no run was registered (Phase 3 slice
    /// #7, cancel-before-bootstrap race): a client pressing Ctrl+Z
    /// immediately after submitting can beat the prompt's bootstrap. The
    /// flag is consumed by the next prompt's token registration — but only
    /// within a short window, so a stale/idle cancel never poisons an
    /// unrelated later prompt (2026-08-05 review P2-1).
    pending_cancels: Arc<Mutex<HashMap<String, std::time::Instant>>>,
    /// B3 复审 P2-3：close 时仍有 run 在进行 → 归档推迟到该 run 收尾
    /// （run 完成路径在 persist 后消费并补触发，保证存档包含会话最后一段
    /// 内容）。key = session id；每次 close 至多挂一张票，消费后即删。
    pending_archives: Arc<Mutex<HashMap<String, PendingArchiveTicket>>>,
    /// Optional interactive permission transport (Phase 3 slice #12): when
    /// set, the permission manager routes interactive prompts through
    /// `PermissionHookTransport::request_permission` (the codex app-server
    /// approval surface) instead of the ACP gateway. `None` keeps the
    /// gateway path (stdio/TUI).
    hub_permission: Arc<Mutex<Option<Arc<dyn PermissionHookTransport>>>>,
    /// Grill-mode session (2026-08-08 write-placement slice, design §3):
    /// `Some` while a `/grill` session is active — at most one at a time,
    /// bound to the session it started under. Turns run the full model↔tool
    /// loop under a ReadOnly permission policy and record to the session's
    /// grill JSONL (never a run journal).
    grill: Mutex<Option<GrillSession>>,
    /// Monotonic grill-episode counter (review D2-7): never reused, so each
    /// `/grill` episode is distinguishable in the shared session JSONL even
    /// after a finish/clear (turn numbers restart per episode).
    grill_episode: AtomicU32,
}

/// What is in flight for a session under `AcpServer::runs`.
enum RunInFlight {
    /// A prompt is running; the token is the slice #7 cancellation handle.
    Prompt(tokio_util::sync::CancellationToken),
    /// A snapshot restore is executing (no cancellation token — P3-7
    /// record: restores are short host-side operations, not agent runs).
    /// The id lets the RAII guard remove only its own marker.
    Restore(u64),
    /// 0dx（391 批）：ext `/checkpoint` 折叠窗口占位——与 Restore 同款
    /// 短宿主操作语义（无取消令牌；id 供 RAII compare-and-remove）。审查
    /// P3 处置：查 runs 表后不占位即折叠的 check-then-act 窗口（并发
    /// prompt 可装载折叠前续接包、run 尾写回覆盖折叠后侧车）自结构上
    /// 闭合——占位期间 prompt/restore/再次 checkpoint 一律 Busy。
    Checkpoint(u64),
}

/// How long a remembered cancel stays valid. A cancel racing the prompt's
/// registration (task-spawn → token-registration gap) is honored; anything
/// older is an idle/stale cancel and must not cancel an unrelated later
/// prompt (2026-08-05 review P2-1).
const PENDING_CANCEL_WINDOW: std::time::Duration = std::time::Duration::from_secs(2);

/// RAII release of a prompt's in-flight marker. Every early return before the
/// run starts must release the token; a leaked marker made every later prompt
/// fail with "already in flight" until the host restarted.
struct PromptInflightGuard {
    runs: Arc<Mutex<HashMap<String, RunInFlight>>>,
    session: String,
    armed: bool,
}

impl PromptInflightGuard {
    fn new(
        runs: &Arc<Mutex<HashMap<String, RunInFlight>>>,
        session_id: &str,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<Self, String> {
        let mut map = runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if map.contains_key(session_id) {
            return Err(session_id.to_string());
        }
        map.insert(session_id.to_string(), RunInFlight::Prompt(cancel));
        drop(map);
        Ok(Self {
            runs: runs.clone(),
            session: session_id.to_string(),
            armed: true,
        })
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PromptInflightGuard {
    fn drop(&mut self) {
        if self.armed {
            self.runs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&self.session);
        }
    }
}

/// RAII release of a session's restore-in-flight marker. The marker id makes
/// Drop a compare-and-remove: a stale restore must not delete a newer prompt's
/// marker after a close/session-load.
struct RestoreInflightGuard {
    runs: Arc<Mutex<HashMap<String, RunInFlight>>>,
    session: String,
    marker_id: u64,
}

impl RestoreInflightGuard {
    fn new(
        runs: &Arc<Mutex<HashMap<String, RunInFlight>>>,
        session_id: &str,
    ) -> Result<Self, String> {
        static NEXT_RESTORE_MARKER: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        let marker_id = NEXT_RESTORE_MARKER.fetch_add(1, Ordering::Relaxed);
        let mut guard = runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.contains_key(session_id) {
            return Err(session_id.to_string());
        }
        guard.insert(session_id.to_string(), RunInFlight::Restore(marker_id));
        drop(guard);
        Ok(Self {
            runs: runs.clone(),
            session: session_id.to_string(),
            marker_id,
        })
    }
}

impl Drop for RestoreInflightGuard {
    fn drop(&mut self) {
        let mut runs = self
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(
            runs.get(&self.session),
            Some(RunInFlight::Restore(found)) if *found == self.marker_id
        ) {
            runs.remove(&self.session);
        }
    }
}

/// 0dx（391 批）：ext `/checkpoint` 折叠窗口的 RAII 占位——形态与
/// [`RestoreInflightGuard`] 同构（id compare-and-remove：过期守卫不得
/// 删除后继占位）。
struct CheckpointInflightGuard {
    runs: Arc<Mutex<HashMap<String, RunInFlight>>>,
    session: String,
    marker_id: u64,
}

impl CheckpointInflightGuard {
    fn new(
        runs: &Arc<Mutex<HashMap<String, RunInFlight>>>,
        session_id: &str,
    ) -> Result<Self, String> {
        static NEXT_CHECKPOINT_MARKER: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        let marker_id = NEXT_CHECKPOINT_MARKER.fetch_add(1, Ordering::Relaxed);
        let mut guard = runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.contains_key(session_id) {
            return Err(session_id.to_string());
        }
        guard.insert(session_id.to_string(), RunInFlight::Checkpoint(marker_id));
        drop(guard);
        Ok(Self {
            runs: runs.clone(),
            session: session_id.to_string(),
            marker_id,
        })
    }
}

impl Drop for CheckpointInflightGuard {
    fn drop(&mut self) {
        let mut runs = self
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(
            runs.get(&self.session),
            Some(RunInFlight::Checkpoint(found)) if *found == self.marker_id
        ) {
            runs.remove(&self.session);
        }
    }
}

/// Recall ordinals are a user-message space, not every persisted `Role::User`
/// record. Mechanical status/compaction/clear/whitelist blocks are retained
/// for restore correctness but must never appear in `/rewind` or be returned
/// to the editor as if the user had typed them.
fn recallable_user_message(message: &Message) -> bool {
    message.role == Role::User
        && !is_generated_injected_block(&message.content)
        && !message.content.trim().starts_with(STATUS_LINE_PREFIX)
}

impl AcpServer {
    pub fn new() -> Self {
        // THIN-HARNESS-REDESIGN R2a 审查处理 (2026-08-27, 实际使用裁决)：
        // plan 门已普适摘除——canned provider 不再应答 plan_write，首轮
        // 直接产出正文；反例自查门（§4.6/§14.76，0bi ⑩ 收窄后）仅在
        // 「有执行事实或未完成 plan」时于终答前加一轮——纯文本短答不再
        // 加轮（0bm 复审更正注释；下方第二条脚本为带工具轮场景备用）。
        Self::with_gateway(Arc::new(FakeProvider::new(vec![
            orz_loop::gateway::fake::ScriptedResponse::text("(fake) 已收到请求。"),
            orz_loop::gateway::fake::ScriptedResponse::text("(fake) 已收到请求。"),
        ])))
    }

    pub fn with_gateway(model_gateway: Arc<dyn ModelGateway>) -> Self {
        AcpServer {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            session_cap: session_cap_from_env(),
            default_base: Mutex::new(None),
            gateway: Arc::new(Mutex::new(None)),
            model_gateway,
            acaf: None,
            acaf_fail_closed: orz_loop::controller::default_acaf_fail_closed(),
            runs: Arc::new(Mutex::new(HashMap::new())),
            pending_cancels: Arc::new(Mutex::new(HashMap::new())),
            pending_archives: Arc::new(Mutex::new(HashMap::new())),
            hub_permission: Arc::new(Mutex::new(None)),
            grill: Mutex::new(None),
            grill_episode: AtomicU32::new(0),
        }
    }

    /// ACAF (ADR-0011): optional signer-process client threaded into every
    /// session controller (same shape as the CLI run path). `None` keeps the
    /// zero-behaviour-change unticketed default.
    pub fn with_acaf(mut self, acaf: Option<Arc<tokio::sync::Mutex<AcafClient>>>) -> Self {
        self.acaf = acaf;
        self
    }

    /// ACAF fail-closed enforcement for sessions started by this server
    /// (D-14/D-15/D-16 semantics — an unconfigured fabric under fail-closed
    /// refuses runs at the controller boundary).
    pub fn with_acaf_fail_closed(mut self, fail_closed: bool) -> Self {
        self.acaf_fail_closed = fail_closed;
        self
    }

    /// 0dk S2（332）：覆盖会话表上限（测试用；生产走 `ORZ_SESSION_CAP`）。
    /// `0` = 不限。
    pub fn with_session_cap(mut self, cap: usize) -> Self {
        self.session_cap = cap;
        self
    }

    /// Route interactive permission prompts through `hub` (the codex
    /// app-server approval surface) instead of the ACP gateway. Call once
    /// after construction, before any turn; the transport must bound its own
    /// wait and fail closed (the hub path has no manager-side timeout).
    pub fn set_hub_permission(&self, hub: Arc<dyn PermissionHookTransport>) {
        *self
            .hub_permission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hub);
    }

    /// Cancel the run currently in flight for a session (ACP `session/cancel`
    /// — Phase 3 slice #7). Returns whether a run was tracked: `false` means
    /// the session is idle or its run already finished. A cancel arriving
    /// BEFORE the next prompt's bootstrap registers its token is remembered
    /// as pending — the prompt starts already-cancelled (the
    /// cancel-before-bootstrap race; a client pressing Ctrl+Z immediately
    /// after submitting). `CancellationToken::cancel()` is idempotent, so
    /// double cancels are safe; after the map entry is removed stale cancels
    /// return `false`.
    pub fn cancel_current_run(&self, session_id: &str) -> bool {
        {
            let map = self
                .runs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(RunInFlight::Prompt(token)) = map.get(session_id) {
                token.cancel();
                drop(map);
                // The live-token path supersedes any remembered cancel.
                self.pending_cancels
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(session_id);
                return true;
            }
        }
        // No live run — remember the cancel for the bootstrap window only
        // (it expires, so a stale/idle cancel cannot cancel an unrelated
        // later prompt).
        self.pending_cancels
            .lock()
            .unwrap()
            .insert(session_id.to_string(), std::time::Instant::now());
        false
    }

    /// Set the outbound ACP gateway (wired by the stdio server; consumed by
    /// the permission bridge).
    pub fn set_gateway(&self, sender: AcpAgentGatewaySender) {
        *self
            .gateway
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sender);
    }

    /// Outbound gateway, if interactive mode is active.
    pub fn gateway(&self) -> Option<AcpAgentGatewaySender> {
        self.gateway
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Handle a `session/new` request.
    ///
    /// `base_dir` is the directory under which journals are written
    /// (`{base_dir}/runs/{run_id}/events.jsonl`). Tests must pass an isolated
    /// temp dir so no `.gsa/` residue appears in the workspace.
    ///
    /// `trust_policy` controls the workspace-trust gate: production paths pass
    /// `TrustPolicy::Enforce`; tests pass `TrustPolicy::Skip` (trust semantics
    /// are covered by `session::tests`).
    pub async fn handle_session_new(
        &self,
        session_id: &str,
        base_dir: Option<PathBuf>,
        trust_policy: crate::session::TrustPolicy,
    ) -> Result<serde_json::Value, AcpError> {
        self.handle_session_new_with_policy(session_id, base_dir, trust_policy, Default::default())
            .await
    }

    /// `handle_session_new` variant that additionally fixes the session's
    /// permission policy (slice #16): the codex app-server passes
    /// `PermissionPolicy::ReadOnly` for `sandbox: "read-only"` threads and the
    /// default `Interactive` otherwise; every other caller keeps the
    /// no-policy behavior.
    pub async fn handle_session_new_with_policy(
        &self,
        session_id: &str,
        base_dir: Option<PathBuf>,
        trust_policy: crate::session::TrustPolicy,
        policy: PermissionPolicy,
    ) -> Result<serde_json::Value, AcpError> {
        self.handle_session_new_with_options(session_id, base_dir, trust_policy, policy, false)
            .await
    }

    /// 0t (2026-09-09, ADR-0010 §14.65 / 设计 §3.1) + **2026-10-17 用户令**：
    /// `retrieval_enabled` 是会话级独立启用门（三值检索模式退役后唯一授权
    /// 状态）——用户令「正常版本的 orz 检索门默认开即可，检索部分是很重要的
    /// 信息获取，得常开」⇒ **缺省开**，显式关仍可。调用方（orz-bin env/CLI、
    /// stdio/TUI 入口）经 [`crate::retrieval_gate::retrieval_enabled_from_env`]
    /// 取单源解析值后传入；旧 `retrieval_mode` 值仅作兼容映射（无 lane 语义）。
    /// The activation sidecar (enable gate + per-role activations) resumes
    /// across process restarts — 每会话的最终门值以本次传入值为准。
    pub async fn handle_session_new_with_options(
        &self,
        session_id: &str,
        base_dir: Option<PathBuf>,
        trust_policy: crate::session::TrustPolicy,
        policy: PermissionPolicy,
        retrieval_enabled: bool,
    ) -> Result<serde_json::Value, AcpError> {
        self.attach_session_with_options(
            session_id,
            base_dir,
            trust_policy,
            policy,
            retrieval_enabled,
            // Only a real session/new starts the hygiene sweep.
            true,
            None,
        )
        .await
    }

    /// 329（2026-10-21，328 §6.5 用户主权裁决）：**交互式 ACP `session/new`
    /// 不做 0cy 收卷**——会话生命周期归用户手动；sweep 只留给启动侧遗留
    /// 扫描（`orz-bin` run 起点）与显式维护命令。0cy 的「新对话新台账」
    /// 语义由启动侧扫描承接，不靠一次点击新建就删掉别的会话足迹。
    pub async fn handle_session_new_with_options_no_sweep(
        &self,
        session_id: &str,
        base_dir: Option<PathBuf>,
        trust_policy: crate::session::TrustPolicy,
        policy: PermissionPolicy,
        retrieval_enabled: bool,
    ) -> Result<serde_json::Value, AcpError> {
        self.attach_session_with_options(
            session_id,
            base_dir,
            trust_policy,
            policy,
            retrieval_enabled,
            false,
            None,
        )
        .await
    }

    async fn attach_session_with_options(
        &self,
        session_id: &str,
        base_dir: Option<PathBuf>,
        trust_policy: crate::session::TrustPolicy,
        policy: PermissionPolicy,
        retrieval_enabled: bool,
        sweep_enabled: bool,
        preacquired_lease: Option<std::fs::File>,
    ) -> Result<serde_json::Value, AcpError> {
        validate_session_id(session_id)?;
        // Journals are created per-run at `session/prompt` time — the session
        // itself only records where, under what trust policy, and under what
        // permission policy runs live.
        let base = base_dir.unwrap_or_else(|| PathBuf::from("."));
        // 0dk S2（332）：删除墓碑优先于一切物化路径——已删会话不得经 new/load
        // 复活（设计 §7）。CLI `delete-session` 与 Web 删除写同一个标记。
        if session_tombstoned(&base, session_id) {
            return Err(AcpError::SessionNotFound(session_id.to_string()));
        }
        let lease = match preacquired_lease {
            Some(lease) => lease,
            None => acquire_session_lease(&base, session_id)?,
        };
        // The full-id lease prevents duplicate attachment of one identity;
        // this persistent claim additionally prevents two different full ids
        // with the same legacy s8 key from sharing/overwriting sidecars and
        // run journals. It must precede every shared-path read and sweep.
        claim_session_prefix(&base, session_id)?;
        // 0cy（docs/GSA_SESSION_HYGIENE_DESIGN_2026-10-11.md）：新会话起点＝
        // 空台账＋无前档足迹——非存活、非当前的会话足迹先收卷进
        // `archives/`（先写包后删源；唯一删改路径），再装载本会话侧车。
        if sweep_enabled {
            let live: Vec<String> = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .keys()
                .cloned()
                .collect();
            let sweep = sweep_session_leftovers_with(
                &base,
                Some(session_id),
                &live,
                hygiene_enabled(),
                trust_policy,
            )
            .await;
            if !sweep.disabled && (!sweep.swept.is_empty() || !sweep.errors.is_empty()) {
                tracing::info!(
                    swept = ?sweep.swept,
                    shared_moved_to = ?sweep.shared_moved_to,
                    errors = ?sweep.errors,
                    "gsa session hygiene sweep"
                );
            }
        }
        // GAP-INQUIRY-SPLIT: resume the orientation counter from the sidecar
        // when a previous process left one (ADR-0010 §4.2 — recovery resumes
        // counting; only an actual fire resets). A brand-new session starts
        // at 0.
        let orientation = load_orientation_sidecar(&base, session_id)
            .unwrap_or_else(|| OrientationSessionState::new(session_id));
        // GAP-RETRIEVAL-TOOLS + 0t: resume the activation sidecar; an
        // explicit enable selection overrides the persisted gate (no
        // transition journaling — 三值模式退役，mode transition 事件族不再
        // 产出)。
        let mut activation_snapshot = load_activation_sidecar(&base, session_id)
            .unwrap_or_else(|| StoredActivationSnapshot::for_session(session_id));
        activation_snapshot.retrieval_enabled = retrieval_enabled;
        // GAP-CONVERSATION-RESTORE + P2-13 B1: resume the full continuation
        // envelope (conversation + 黑板 live 视图 + LIF 会话轴) when a
        // previous process left one (cross-process continuation); a
        // brand-new session starts an empty envelope with the会话轴原点 =
        // 本会话创建时刻（首 prompt 前无消息，不落盘——第一个成功 prompt
        // 才写侧车）。Legacy 侧车（无 session_started_at）补当前墙钟。
        let (persisted_continuation, identity_migrated) =
            match load_conversation_sidecar_for_attach(&base, session_id) {
                Some((continuation, migrated)) => (Some(continuation), migrated),
                None => (None, false),
            };
        let prompt_count = next_prompt_count(&base, session_id).map_err(AcpError::Host)?;
        let restore_count = next_restore_count(&base, session_id).map_err(AcpError::Host)?;
        let mut continuation =
            persisted_continuation.unwrap_or_else(|| StoredConversation::empty(session_id, None));
        // 2026-10-21 恢复修复：重构侧车（`reconstructed_from_journal`）按当前
        // 规则重放一次 journal——旧产物可能按字符串序拼 run、且保留没有
        // 工具结果的 `tool_calls`。重放失败（runs 已随归档删除）时退化为
        // 就地配对修复；两者都作用于装载内存态并回写侧车，下一次 prompt
        // 不再把坏形状送进 provider。
        let suffix: String = session_id.chars().take(8).collect();
        let mut reloaded_from_journal = false;
        if continuation.reconstructed_from_journal
            && let Some((rebuilt, _)) = reconstruct_conversation_from_journal(&base, &suffix)
        {
            // 只接受覆盖全部 prompt 的重放：journal 可能已被 retention 清掉
            // 早期 run，此时重放会比侧车少——不拿残缺历史覆盖现有侧车。
            let current_users: Vec<&str> = continuation
                .messages
                .iter()
                .filter(|message| message.role == Role::User)
                .map(|message| message.content.as_str())
                .collect();
            let rebuilt_users: Vec<&str> = rebuilt
                .messages
                .iter()
                .filter(|message| message.role == Role::User)
                .map(|message| message.content.as_str())
                .collect();
            // 旧重构会把失败 run 的重复 prompt 拼进来（真机 c23e0aaa：首问
            // 出现两次），所以重建面 prompt 数可能更少。只有同时满足：
            // ① journal 序号 0..max 连续；② 侧车确有重复 prompt（污染证据）；
            // ③ 侧车每个 prompt 都能在重建面找到（不丢任何独有输入）——
            // 才允许用更少的重建面覆盖。否则保留侧车、只做配对修复。
            let has_duplicate_prompt = current_users
                .iter()
                .enumerate()
                .any(|(index, prompt)| current_users[..index].contains(prompt));
            let covers_all_prompts = current_users
                .iter()
                .all(|prompt| rebuilt_users.contains(prompt));
            if rebuilt_users.len() >= current_users.len()
                || (journal_covers_session(&base, &suffix)
                    && has_duplicate_prompt
                    && covers_all_prompts)
            {
                continuation.messages = rebuilt.messages;
                continuation.lif = rebuilt.lif;
                continuation.temporal_spikes = rebuilt.temporal_spikes;
                if continuation.session_started_at.is_none() {
                    continuation.session_started_at = rebuilt.session_started_at;
                }
                for key in rebuilt.context_scale_notified {
                    if !continuation.context_scale_notified.contains(&key) {
                        continuation.context_scale_notified.push(key);
                    }
                }
                reloaded_from_journal = true;
            } else {
                tracing::warn!(
                    session_id,
                    current_prompts = current_users.len(),
                    rebuilt_prompts = rebuilt_users.len(),
                    has_duplicate_prompt,
                    covers_all_prompts,
                    "journal rebuild does not safely cover the sidecar — repairing in place"
                );
            }
        }
        let tool_pairing = crate::conversation_repair::repair_tool_pairing(
            &mut continuation.messages,
            if reloaded_from_journal {
                // journal 重建不存工具输出：整轮缺失按重建口径剥离（0dq P0-2）。
                crate::conversation_repair::RepairMode::JournalRebuild
            } else {
                // 侧车存过输出：整轮没回应＝上一轮真中断，保留事实并补 call_id。
                crate::conversation_repair::RepairMode::Sidecar
            },
        );
        if identity_migrated || reloaded_from_journal || tool_pairing.changed() {
            tracing::warn!(
                session_id,
                identity_migrated,
                reloaded_from_journal,
                ?tool_pairing,
                "conversation repaired on attach (journal rebuild / tool pairing)"
            );
            let _ = persist_conversation_sidecar(&base, &continuation);
        }
        if continuation.session_started_at.is_none() {
            continuation.session_started_at = Some(now_epoch_secs());
        }
        // 0dk S2（332）：本 child 的归属根（close/state 对不在内存表的会话
        // 也要能查标记）；成功 attach 即清除上一次 close 的 closed 标记。
        *self
            .default_base
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(base.clone());
        clear_session_closed_marker(&base, session_id);
        prune_closed_markers(&base);
        let attached_state = if prompt_count == 0 {
            SessionState::Created
        } else {
            SessionState::Idle
        };
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                session_id.to_string(),
                StoredSession {
                    base_dir: base,
                    _lease: lease,
                    trust_policy,
                    policy,
                    prompt_count,
                    restore_count,
                    orientation: Some(orientation),
                    activation_snapshot: Some(activation_snapshot),
                    browser: None,
                    // 0dh S2-R: one terminal actor per session — background
                    // tasks live for the session domain (across prompts),
                    // not for a single run's host.
                    terminal_backend: Arc::new(
                        orz_tools::computer::local::LocalTerminalBackend::new(),
                    ),
                    continuation: Some(continuation),
                    // 0di：会话级中途补充队列（与 terminal backend 同域——
                    // 会话持有 Arc，build_host 每 prompt 注入 host）。
                    supplement_queue: Arc::new(crate::SupplementQueue::new()),
                    last_prompt_at: Instant::now(),
                    closing: false,
                },
            );
        // 0dk S2（332）：有界——插入后按 LRU 驱逐无在途 run 的旧会话。
        self.evict_over_cap();
        // 334：created/idle 转移可观测（设计 §4 不变量 8）。attach 是
        // load/new 的共同入口，因此恢复既有会话发 idle、全新会话发 created。
        self.emit_session_state(session_id, attached_state, None);

        Ok(serde_json::json!({
            "session_id": session_id,
            "status": "created",
        }))
    }

    /// P1-1（2026-09-09, S2-R P2）：run 收尾把 host 内**存活**的浏览器句柄
    /// 回写会话，供下个 prompt 复用。只在 `ready()` 时覆盖——未启动/已死
    /// 句柄不得替换先前 ready 句柄（浏览器进程由会话 Arc 持有，host drop
    /// 只释放本 run 引用，不杀进程）。独立成函数以便确定性单测 ready 判定
    /// 与覆盖语义（真实「run 中懒启动换入 → 回写」依赖检索子代理链路 +
    /// 真实浏览器，属 S4 宿主机实测载体，P9）。
    /// Attach an existing durable conversation to this host process.
    ///
    /// Loading requires an absolute canonical cwd and a durable conversation.
    /// A closed/archived session has no live sidecar (0cy moved it into the
    /// archive package): load materializes the package's missing pieces
    /// (the same `unarchive` semantics) so the user does not have to run
    /// 「存档 → 回档」first. It never runs the 0cy hygiene sweep, and ACP v1
    /// history is replayed via `session/update` before the response when a
    /// gateway exists.
    pub async fn handle_session_load_with_options(
        &self,
        session_id: &str,
        base_dir: PathBuf,
        trust_policy: crate::session::TrustPolicy,
        policy: PermissionPolicy,
        retrieval_enabled: bool,
    ) -> Result<serde_json::Value, AcpError> {
        validate_session_id(session_id)?;
        if !base_dir.is_absolute() {
            return Err(AcpError::InvalidRequest(format!(
                "session/load requires an absolute cwd, got {}",
                base_dir.display()
            )));
        }
        let base = base_dir.canonicalize().map_err(|e| {
            AcpError::InvalidRequest(format!(
                "session/load cwd cannot be canonicalized ({}): {e}",
                base_dir.display()
            ))
        })?;
        if !base.is_dir() {
            return Err(AcpError::InvalidRequest(format!(
                "session/load cwd is not a directory: {}",
                base.display()
            )));
        }
        // 334（§4.9）：墓碑优先于内存早退——另一进程删除后，本 child 仍
        // 持有旧行时 `load` 不得再报成功（下一条 prompt 才会被拒会制造
        // 「load 成功但发不出去」的假象）。
        if session_tombstoned(&base, session_id) {
            return Err(AcpError::SessionNotFound(session_id.to_string()));
        }
        let existing_base = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_id)
            .map(|session| session.base_dir.clone());
        if let Some(existing_base) = existing_base {
            let existing = existing_base.canonicalize().unwrap_or(existing_base);
            if existing != base {
                return Err(AcpError::InvalidRequest(format!(
                    "session {session_id} is already attached to a different workspace ({})",
                    existing.display()
                )));
            }
            return Ok(serde_json::json!({
                "session_id": session_id,
                "status": "loaded",
            }));
        }
        // Establish both layers of ownership before reading or materializing
        // any s8-keyed state. Merely probing a missing session must not create
        // an owner claim, so first check path existence without opening data.
        let suffix = session_key(session_id);
        let conversation_path = conversation_sidecar_path(&base, session_id);
        let package = on_demand_archives_dir(&base).join(format!("{suffix}.json.gz"));
        if !conversation_path.is_file() && !package.is_file() {
            return Err(AcpError::SessionNotFound(session_id.to_string()));
        }
        let lease = acquire_session_lease(&base, session_id)?;
        claim_session_prefix(&base, session_id)?;
        // 2026-10-21 恢复修复：0cy 收卷后侧车随包移出活区，旧 load 直接
        // 报 `session not found`——真机只能「存档再回档」才恢复。load 本身
        // 就是显式恢复动作，按回档语义把包内缺件补回活区（只补缺、绝不
        // 覆盖），随后走同一条 attach/修复路径。包不存在才报 not found。
        if load_conversation_sidecar_for_attach(&base, session_id).is_none() {
            if package.is_file() {
                unarchive_session_on_demand(&base, &suffix)
                    .await
                    .map_err(AcpError::Host)?;
                tracing::info!(
                    session_id,
                    "session/load materialized an archived conversation"
                );
            }
        }
        // 2026-10-23（真机 c23e0aaa）：损坏 ≠ 不存在。侧车在盘但解析失败
        // 属数据面故障，不得伪装成 SessionNotFound——前端会渲染成「该会话
        // 已删除或从未创建」，而真因（如 RLI 快照 NaN→null 毒化）被文案
        // 吞掉。四要素纪律：internal + 证据带路径与 serde 错误；fail-closed
        // 不自动改写文件。
        if load_conversation_sidecar_for_attach(&base, session_id).is_none() {
            if let Some(parse_error) = conversation_sidecar_parse_error(&base, session_id) {
                return Err(AcpError::Host(format!(
                    "会话侧车损坏，拒绝装载（sidecar corrupt，非「不存在」）：{parse_error}"
                )));
            }
            return Err(AcpError::SessionNotFound(session_id.to_string()));
        }
        self.attach_session_with_options(
            session_id,
            Some(base),
            trust_policy,
            policy,
            retrieval_enabled,
            false,
            Some(lease),
        )
        .await?;
        let replay = self.replay_session_history(session_id);
        Ok(serde_json::json!({
            "session_id": session_id,
            "status": "loaded",
            // 330 §5.4（334 必闭）：load 回放口径显式化——只回放用户/助手
            // 文本；工具调用/系统消息不回放，工具事实在 run journal。
            "replay": {
                "mode": "text_only",
                "messages": replay.0,
                "tool_calls_skipped": replay.1,
                "idempotent": "already_attached_load_does_not_replay",
            },
        }))
    }

    /// ACP v1 session/load: replay the persisted user/assistant transcript as
    /// `session/update` notifications before the load response.
    ///
    /// 334（330 §5.4）：回放口径固定为 **text_only**——用户/助手正文回放；
    /// `tool_calls` 与系统/工具消息不回放（侧车工具结果不是 provider 可重放
    /// 形状；工具事实的真相面是 run journal）。回放前发 `_orz/session_replay`
    /// 通知，让 UI 能显式标注「工具面未回放」，而不是让用户以为历史缺失。
    /// 幂等：会话已在内存时 `handle_session_load_with_options` 早退，不会二次
    /// 回放；跨进程 load 只回放一次。
    fn replay_session_history(&self, session_id: &str) -> (usize, usize) {
        let conversation = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_id)
            .and_then(|session| session.continuation.clone());
        let Some(conversation) = conversation else {
            return (0, 0);
        };
        let tool_calls_skipped = conversation
            .messages
            .iter()
            .map(|message| message.tool_calls.len())
            .sum::<usize>();
        let Some(gateway) = self.gateway() else {
            return (0, tool_calls_skipped);
        };
        let mut replayed = 0usize;
        // 先宣告口径再回放——前端在收到第一条 chunk 前就知道工具面不回放。
        let policy = serde_json::json!({
            "sessionId": session_id,
            "mode": "text_only",
            "tool_calls_skipped": tool_calls_skipped,
            "policy": "load 只回放用户/助手正文；工具调用与系统消息不回放，工具事实见运行历史 journal",
        });
        if let Ok(raw) = serde_json::value::to_raw_value(&policy) {
            let notification =
                acp::ExtNotification::new("orz/session_replay", std::sync::Arc::from(raw));
            let _ = gateway.forward_fire_and_forget(notification);
        }
        for message in conversation.messages {
            let user_recallable = recallable_user_message(&message);
            let content = message.content;
            if content.is_empty() {
                continue;
            }
            let update = match message.role {
                Role::User if user_recallable => acp::SessionUpdate::UserMessageChunk(
                    acp::ContentChunk::new(acp::ContentBlock::Text(acp::TextContent::new(content))),
                ),
                Role::Assistant => acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk::new(
                    acp::ContentBlock::Text(acp::TextContent::new(content)),
                )),
                _ => continue,
            };
            let notification =
                acp::SessionNotification::new(acp::SessionId::new(session_id.to_string()), update);
            if !gateway.forward_fire_and_forget(notification) {
                tracing::warn!("session/load history replay: gateway receiver dropped");
                break;
            }
            replayed += 1;
        }
        tracing::info!(
            session_id,
            replayed,
            tool_calls_skipped,
            "session/load history replayed (text only)"
        );
        (replayed, tool_calls_skipped)
    }

    fn fold_back_browser(
        sessions: &Mutex<HashMap<String, StoredSession>>,
        session_id: &str,
        live: crate::local_browser::SharedBrowser,
    ) {
        if live.ready()
            && let Some(session) = sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_mut(session_id)
        {
            session.browser = Some(live);
        }
    }

    /// Handle a `session/prompt` request.
    ///
    /// Each prompt is its own **run** with a fresh hash-chained journal. A
    /// journal is a single-run integrity unit — the verifier rejects multiple
    /// terminal events — so multi-prompt sessions get one journal per prompt
    /// instead of sharing one chain (2026-08-04 review P0).
    pub async fn handle_session_prompt(
        &self,
        session_id: &str,
        prompt: &str,
    ) -> Result<serde_json::Value, AcpError> {
        // 0dk S2（332）：删除不复活——prompt 只查表，不重建。若磁盘上已有
        // tombstone（另一个进程刚删），本进程的内存行也必须就地作废，返回
        // not_found，且绝不触发侧车重写（设计 §7/不变量 5）。
        if self.refuse_deleted_session(session_id) {
            return Err(AcpError::SessionNotFound(session_id.to_string()));
        }
        // Reserve the run id BEFORE bootstrap: the counter advances even when
        // the run fails (untrusted cwd, model error), so a retried prompt gets
        // a fresh run dir — reusing a failed run's dir would append to its
        // journal and corrupt the chain (2026-08-05 orz-tui review P2-2).
        let cancel = tokio_util::sync::CancellationToken::new();
        let mut prompt_guard = PromptInflightGuard::new(&self.runs, session_id, cancel.clone())
            .map_err(|session_id| {
                // 334（§4.4）：忙是会话错误（-32011 + 四要素），不再压成
                // 裸 InvalidRequest；前端 copy.js 才能命中 session_busy。
                AcpError::SessionLifecycle(crate::session_ops::SessionError::Busy {
                    session_id: session_id.clone(),
                    evidence: "run or restore already in flight".to_string(),
                    waited_ms: 0,
                })
            })?;
        let (base_dir, trust_policy, policy, prompt_number) = {
            let mut sessions = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions
                .get_mut(session_id)
                .ok_or_else(|| AcpError::SessionNotFound(session_id.to_string()))?;
            // 0dk S2（332）：closing 已登记 ⇒ 拒绝新 prompt（不半关闭）。
            if session.closing {
                return Err(AcpError::SessionLifecycle(
                    crate::session_ops::SessionError::InvalidState {
                        session_id: session_id.to_string(),
                        state: crate::session_ops::SessionState::Closing,
                        verb: "prompt",
                    },
                ));
            }
            // LRU 刻度：每次 prompt 起点刷新（close/evict 只看它）。
            session.last_prompt_at = Instant::now();
            // 0dx（2026-10-31，CONTEXT-CHECKPOINT-ERA）：idle 空 `/btw`（无内容
            // 的同时代补充）——不拉起 run，机械回执。391 批：判定移到
            // `prompt_count` 自增**之前**——机械回执不消耗 run 序号（原实现
            // 在自增后早返，RUN-N 出现空洞；「不消耗」表述自此名实一致）。
            if orz_loop::era::parse_input_intent(prompt) == orz_loop::era::InputIntent::EmptySameEra
            {
                return Ok(serde_json::json!({
                    "session_id": session_id,
                    "response": "",
                    "status": "completed",
                    "run_id": "",
                    "user_notice": "同时代补充：内容为空，未拉起执行。",
                }));
            }
            let n = session.prompt_count;
            session.prompt_count += 1;
            (
                session.base_dir.clone(),
                session.trust_policy,
                session.policy,
                n,
            )
        };
        // 334：active 转移在 run 注册成功后发（设计 §4 不变量 8）。prompt
        // guard 已在上方占位；此处的行仍在表内（close 尚未发生）。
        self.emit_session_state(session_id, SessionState::Active, None);
        let suffix: String = session_id.chars().take(8).collect();
        let run_id = format!("RUN-{suffix}-{prompt_number}");
        {
            let mut pending = self
                .pending_cancels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(stamped) = pending.remove(session_id)
                && stamped.elapsed() < PENDING_CANCEL_WINDOW
            {
                cancel.cancel();
            }
        }

        // Slice #10 review D2-4: a bootstrap failure must release the token
        // too — a leaked token would make restore_snapshot's in-flight check
        // reject every restore with a false "a run is in flight" until the
        // next successful prompt.
        let bootstrap = bootstrap_session(&run_id, Some(base_dir.clone()), trust_policy).await;
        let handle = match bootstrap {
            Ok(handle) => handle,
            Err(e) => {
                // B3 复审 P2-3：close 若已在 run 注册后发生（归档票已挂），
                // bootstrap 失败中止 run 时补触发存档。
                self.take_deferred_archive(session_id);
                // 334：active 已通知，失败路径必须补 idle（会话仍在时）。
                self.emit_idle_if_present(session_id);
                return Err(AcpError::Session(e));
            }
        };

        // Phase 3 wiring: the real host — finalized GrokBuild toolset +
        // workspace trust + IP6 permission bridge. The bridge consumes the
        // outbound ACP gateway when interactive (`--stdio`); headless
        // (`None` gateway) fails closed: Read auto-allows, Bash → Deny.
        // (PermissionBridge spawns the manager actor via spawn_local, so
        // this path must run inside a LocalSet — the stdio server does.)
        let mut host = match self.build_host(&handle, session_id, &base_dir, policy) {
            Ok(host) => host,
            Err(e) => {
                // B3 复审 P2-3：build_host 失败中止 run 时同样补触发
                // deferred 存档（若 close 已发生）。
                self.take_deferred_archive(session_id);
                self.emit_idle_if_present(session_id);
                return Err(e);
            }
        };
        // GAP-INQUIRY-SPLIT (review P1-1, 2026-08-10): take the orientation
        // counter out of the session ONLY after every fallible step above
        // (restore-in-flight check, bootstrap, build_host) has succeeded —
        // an early `?` return must never leave the session with a taken-out
        // counter (the next prompt would silently restart at 0 and the
        // sidecar would be overwritten — violating "only an actual fire
        // resets", ADR-0010 §4.2). The sidecar is the fallback for a session
        // created before this slice (`None`): resume from it, else start 0.
        let mut orientation = {
            let mut sessions = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(session) = sessions.get_mut(session_id) else {
                // B3 复审 P2-3：close 发生在 run 注册后、取态前——run 中止，
                // 补触发 deferred 存档（读最近一次成功持久化的 sidecar）。
                self.take_deferred_archive(session_id);
                return Err(AcpError::SessionNotFound(session_id.to_string()));
            };
            session.orientation.take().unwrap_or_else(|| {
                load_orientation_sidecar(&base_dir, session_id)
                    .unwrap_or_else(|| OrientationSessionState::new(session_id))
            })
        };
        // GAP-RETRIEVAL-TOOLS: take out the activation snapshot (mode +
        // pending + activations) with the orientation counter — same
        // discipline: only after every fallible step, so an early `?` never
        // leaves the session with a taken-out snapshot.
        let mut activation_snapshot = {
            let mut sessions = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(session) = sessions.get_mut(session_id) else {
                self.take_deferred_archive(session_id);
                return Err(AcpError::SessionNotFound(session_id.to_string()));
            };
            session.activation_snapshot.take().unwrap_or_else(|| {
                load_activation_sidecar(&base_dir, session_id)
                    .unwrap_or_else(|| StoredActivationSnapshot::for_session(session_id))
            })
        };
        // GAP-CONVERSATION-RESTORE + P2-13 B1: take out the full session
        // continuation (conversation + 黑板 live 视图 + LIF 会话轴) with
        // the orientation/activation state — same discipline: only after
        // every fallible step above, so an early `?` never leaves the
        // session with a taken-out continuation (the next prompt would
        // silently restart from zero and the sidecar would be overwritten).
        let mut continuation = {
            let mut sessions = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(session) = sessions.get_mut(session_id) else {
                self.take_deferred_archive(session_id);
                return Err(AcpError::SessionNotFound(session_id.to_string()));
            };
            match session.continuation.take() {
                Some(cont) => cont,
                None => load_conversation_sidecar(&base_dir, session_id)
                    .unwrap_or_else(|| StoredConversation::empty(session_id, None)),
            }
        };
        if continuation.session_started_at.is_none() {
            continuation.session_started_at = Some(now_epoch_secs());
        }
        let session_started_at = continuation.session_started_at;
        let restored_lif = continuation.lif.clone();
        let restored_blackboard = continuation.blackboard.take();
        let mut conversation = std::mem::take(&mut continuation.messages);
        // 2026-10-21 恢复修复：在装载路径之外再做一次防御性配对修复——
        // 侧车可能由旧进程/旧归档写入，或 `session/new` 直接复用了坏侧车。
        // 修正在成功 run 后随 continuation 一并回写；失败 run 保持原侧车，
        // 下一轮再修（不丢事实）。
        // 355 批（2026-10-25，353 P2 残余项④）：修复口径按
        // `reconstructed_from_journal` 旗标分流，与 attach 路径（journal
        // 重放后的配对修复）同判据——旗标随 StoredConversation 持久化
        // （serde `#[serde(default)]`）并在 take-out 现场仍在作用域，journal
        // 重建产物（不存工具输出）绕过 attach 直达 prompt 时不再被 Sidecar
        // 口径误注入「[上次 run 中断]」的假中断噪音。
        let tool_pairing = crate::conversation_repair::repair_tool_pairing(
            &mut conversation,
            if continuation.reconstructed_from_journal {
                crate::conversation_repair::RepairMode::JournalRebuild
            } else {
                crate::conversation_repair::RepairMode::Sidecar
            },
        );
        if tool_pairing.changed() {
            tracing::warn!(
                session_id,
                ?tool_pairing,
                "conversation repaired before prompt (tool pairing)"
            );
        }
        let restored_legacy_spikes = continuation.temporal_spikes.clone().unwrap_or_default();
        // 0bf ③（2026-09-22）：会话级负担档位元数据随续接包跨 prompt 延续
        // （SUCCESS-ONLY 纪律：失败 run 不更新；总值＝水位＋繁杂度增益，
        // 档位 50/70/90）。单键取代 0be 的两套档位簿记。
        let mut burden_tiers_notified = continuation.burden_tiers_notified.clone();
        // v7（S1 修订批，设计 §3.5.1，DP-16）：会话级刻度水位随续接包跨
        // prompt 延续（新会话为空；恢复侧车不重发）。
        let restored_context_scale_notified = continuation.context_scale_notified.clone();
        // 0di（ADR-0010 §14.88）：撤回审计日志跨 prompt 延续（recall 只在
        // idle 臂写入；run 写回臂必须原样带回归还，否则下次成功 run 会把
        // 撤回历史清零）。
        let restored_recall_log = std::mem::take(&mut continuation.recall_log);
        // 0dx：时代账面与待命载荷随续接包 take-out（SUCCESS 写回带回；
        // 折叠成功时清零换元/替换载荷）。
        let mut era_usage_current = continuation.era_usage.take().unwrap_or_default();
        let mut pending_era_payload = continuation.pending_era_event.take();
        drop(continuation);
        // 0dx S2①：触发解析（输入的句法属性，外生、零模型参与——设计 §1.1）。
        // `/btw <rest>`＝同时代补充（剥前缀照常跑）；`/checkpoint [rest]`＝
        // 手动时代切换；无前缀＋会话非空＝自动换代（否则＝首输入，同代）。
        // 0dv S2（403 批）：裁决抽单源 `era::resolve_era_trigger`——idle
        // 唤醒机械 prompt（`[idle_wake]` 前缀）跳过换代判定，唤醒 run 落
        // 当前时代内（era 不切换、黑板不清；设计稿 §2.5）。
        let (effective_prompt, era_trigger) =
            orz_loop::era::resolve_era_trigger(prompt, conversation.is_empty());
        // 0ea S2（411 批，B2）：slash 命令收执——`/btw …`／`/checkpoint …`
        // 的原样输入（剥前缀之前）登记为待落账 `slash_command_received`
        // （controller 在 `prompt_submitted` 之前落账；`EmptySameEra` 已在
        // 上方早返——无 run 无 journal，可见反馈走 user_notice）。B2 现场
        // 「全 .gsa 零 /btw 痕迹」的可观测补口。
        let slash_command_payload = match orz_loop::era::parse_input_intent(prompt) {
            orz_loop::era::InputIntent::SameEra(_) => {
                Some(orz_loop::era::slash_command_receipt("btw", prompt))
            }
            orz_loop::era::InputIntent::Checkpoint(_) => {
                Some(orz_loop::era::slash_command_receipt("checkpoint", prompt))
            }
            _ => None,
        };
        // 0ea S2：idle `/btw <text>` 的可见收执（user_notice；前端经
        // PromptResponse._meta 展示）——同代补充已投递、不换时代。
        let btw_supplement_notice: Option<String> = matches!(
            orz_loop::era::parse_input_intent(prompt),
            orz_loop::era::InputIntent::SameEra(_)
        )
        .then(|| "同时代补充：已投递（不换时代，本时代继续）。".to_string());
        // P0-1（0dq，2026-10-25）：回合级写前落盘 sink——loop 在「声明入列
        // /工具结果入列」边界回调，这里沿 take-out 现场重建续接包落侧车。
        // 会话级字段（recall_log／负担档位／刻度水位）取 take-out 值：检查
        // 点写沿与 run 尾写同构，撤回审计不因检查点覆盖而清零。重建的
        // StoredConversation 与 run 尾路径共用 `StoredConversation::full`
        // ＋ `persist_conversation_sidecar`（原子替换、墓碑跳过、空跳过）。
        // 语义修订（SUCCESS-ONLY → 检查点持久）：失败 run 的已完成消息面
        // 就此入侧车——这正是事故修复面（磁盘前进、对话必须同样前进）；
        // in-session `session.continuation` 的 Err 臂纪律不变（保 None，
        // 下一 prompt 回落侧车＝检查点状态）。
        // 0dx：时代账面/待命载荷统一共享态（391 批）——**单一**
        // `Arc<Mutex<EraRunState>>` 同装用量与待命载荷：检查点 sink 闭包与
        // controller（run_started 落账取走、在途折叠清零换元）读写同一份。
        // 390 批的宿主 cell 初值快照与 controller 内部态双源漂移（折叠后
        // run 失败窗口的账面/载荷失真根源）自结构上消灭。
        let era_state: orz_loop::era::SharedEraState =
            std::sync::Arc::new(std::sync::Mutex::new(orz_loop::era::EraRunState {
                usage: era_usage_current,
                pending_era_event: pending_era_payload.clone(),
            }));
        {
            let checkpoint_base = base_dir.clone();
            let checkpoint_sid = session_id.to_string();
            let checkpoint_started_at = session_started_at;
            let checkpoint_burden = burden_tiers_notified.clone();
            let checkpoint_scale = restored_context_scale_notified.clone();
            let checkpoint_recall = restored_recall_log.clone();
            let checkpoint_era_state = era_state.clone();
            host.set_conversation_checkpoint_sink(Arc::new(
                move |messages: &[Message],
                      lif: &TemporalSessionSnapshot,
                      blackboard: &Blackboard| {
                    let mut full = StoredConversation::full(
                        &checkpoint_sid,
                        messages.to_vec(),
                        lif,
                        checkpoint_started_at,
                        blackboard,
                    );
                    full.burden_tiers_notified = checkpoint_burden.clone();
                    full.context_scale_notified = checkpoint_scale.clone();
                    full.recall_log = checkpoint_recall.clone();
                    let state = checkpoint_era_state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();
                    full.era_usage = Some(state.usage);
                    full.pending_era_event = state.pending_era_event;
                    if let Err(e) = persist_conversation_sidecar(&checkpoint_base, &full) {
                        tracing::warn!(
                            session_id = %checkpoint_sid,
                            "conversation checkpoint sidecar write failed: {e}"
                        );
                    }
                },
            ));
        }
        // IP5: attach the session's pre-mutation snapshot store — mutation
        // tools with knowable targets get tracked before execution.
        // local_browser (2026-08-10): re-inject the session's browser lane
        // (launched on a previous prompt — the process stays up across runs
        // on its isolated profile) BEFORE the probe runs.
        if let Some(browser) = self
            .sessions
            .lock()
            .unwrap()
            .get(session_id)
            .and_then(|s| s.browser.clone())
        {
            host.set_browser_session(browser);
        }
        // 0t (2026-09-09, ADR-0010 §14.65 / 设计 §3.1): 检索启用会话把
        // browser_read 声明为常驻（静态双族工具面）——无持久句柄时也
        // 声明；调用期按需懒启动（§3.3/§3.5）。
        if activation_snapshot.retrieval_enabled {
            host.declare_browser_declared();
        }
        // 0t (2026-09-09, ADR-0010 §14.65 / 设计 §3.3): 模式 A 机械 probe/
        // 降级整体退役——不再在 run 启动期拉起浏览器或做 capability 定档；
        // 浏览器可用性是纯事件事实（browser_launch_result），browser_read
        // 调用期按普通失败回传（§3.4），换道由模型自主。
        // GAP-RETRIEVAL-TOOLS (S4): seed the activation registry from the
        // sidecar — a cross-run AwaitingDisposition activation is restored
        // and journaled (the parent may dispose it in this run).
        let activation_snapshot_json =
            serde_json::to_value(&activation_snapshot).unwrap_or(serde_json::Value::Null);
        let controller = AgentLoopController::with_gateway(self.model_gateway.clone())
            // 365：plan 工具可用（复杂任务建议写，简单任务可直接行动）；
            // “首轮必须 plan”的门不启用（plan_gate 默认 false）。
            .with_plan_enabled(true)
            // THIN-HARNESS-REDESIGN R2a 审查处理 (2026-08-27, 实际使用
            // 裁决)：plan 门为普适删减——ACP 交互会话面与 CLI 一致不再
            // 启用首轮计划仪式（安全职责在机械审计层与提交门，不靠计划
            // 结构）。console 默认面随生产路径保留（与 CLI 一致）。
            .with_console_default_enabled(true)
            // 355 批（2026-10-25，353 审查处置）：交互/CLI 主车道终态声明随
            // ORZ_TERMINAL_DECLARATION 单源——缺省 off＝文本轮无条件交付
            // （353 §5.1）；机器可读终态（benchmark/headless/外部 ACP）由
            // env 显式开启。0dm 时代此处硬编码 true 使"缺省关闭"名不符实
            // （强制面存活、告知面被拔＝强制而不教）。
            .with_terminal_declaration_required(
                orz_loop::model_stop::terminal_declaration_required(),
            )
            // 0p S1 / W2 D-2 (2026-09-07)：真实会话轮计数——本 run 是会话
            // 内第 N 个用户 prompt（prompt_number 0 起算，事件面 1 起算）。
            .with_session_turn(prompt_number + 1)
            .with_snapshot_store(Some(handle.snapshot_store.clone()))
            // ACAF production flip (2026-08-16): the ACP session path shares
            // the signer-process client + fail-closed posture of the CLI run
            // path (previously the ACP path ran unticketed).
            .with_acaf(self.acaf.clone())
            .with_acaf_fail_closed(self.acaf_fail_closed)
            .with_retrieval_enabled(activation_snapshot.retrieval_enabled)
            .with_session_id(Some(session_id.to_string()))
            // v7（S1 修订批，设计 §3.5.1，DP-16）：会话级刻度水位注入 loop
            // ——每级每会话一次（跨 prompt 不重发；fire 时 controller 回写）。
            .with_context_scale_notified(restored_context_scale_notified.clone())
            .with_activation_snapshot(Some(&activation_snapshot_json))
            // P2-13 B1 (2026-09-03)：会话级 live 黑板续载——上个成功
            // prompt 的整板快照灌回（含 exec/edits/tool_actions/actions
            // receipts/failure_agg/检索分区/entities；动作栏注册与订单槽、
            // 依赖图在快照生成时已剥离）。先恢复整板（快照携带的检索
            // 分区副本在 activation 无分区时作为回退）。
            .with_live_blackboard(restored_blackboard)
            // THIN-HARNESS-REDESIGN R2a 审查处理 (P3-1, 2026-08-27) + B1
            // 复审（2026-09-03）：检索分区归属 activation 侧车生命周期
            // （派发全量覆盖、run 结束无条件下沉、跨失败 run 延续既有
            // 语义），因此在会话黑板恢复后以其为准覆盖——compare-and-set
            // 保证与快照同内容时保持 restore 的 +1 徽章、不额外计变化；
            // `None` 保持快照内容（回退）。
            .with_retrieval_partitions(
                activation_snapshot.internal_ret.clone(),
                activation_snapshot.external_ret.clone(),
            );
        // P2-10 F2 §3.5 (I4) + P2-13 B1 (R5 conversation-relative 轴)：
        // 续接 LIF 会话轴——优先用精确快照（轮号 + 域机器 + spike 时间
        // 线）；legacy 侧车只有 temporal_spikes 时退回既有近似恢复。
        // 会话轴原点（session_started_at）对首个 prompt 亦预置，使
        // temporal `t` 与失败聚合首末时间跨 prompt 以会话为原点单调。
        match restored_lif {
            Some(snapshot) => controller.restore_lif_session(&snapshot, session_started_at),
            None => {
                if !restored_legacy_spikes.is_empty() {
                    controller.restore_temporal_spikes(restored_legacy_spikes);
                }
                if let Some(started_at) = session_started_at {
                    controller.preset_lif_session_axis(started_at);
                }
            }
        }

        // 0dx（2026-10-31，CONTEXT-CHECKPOINT-ERA）：时代切换执行（idle
        // 路径——宿主侧机械核；设计 §1.2 五步：无损折叠／工作窗重置／时代
        // 标记／黑板模型分区清空／事件落账）。带随行输入 → 折叠后拉起 run
        // 灌入；裸 `/checkpoint` → 折叠＋写回续接包、不拉起 run（事件载荷
        // 随侧车待命，下一 run 落账）。折叠中性拒绝（无可折叠内容）＝同代
        // 继续，如实回执。
        let mut era_fold_notice: Option<String> = None;
        if let Some(trigger) = era_trigger {
            let fold = orz_loop::era::apply_era_fold(orz_loop::era::EraFoldInput {
                messages: &mut conversation,
                blackboard: controller.blackboard(),
                session_id: Some(session_id),
                cwd: &base_dir,
                run_id: Some(&handle.run_id),
                trigger,
                features: controller.era_feature_snapshot(),
                era_usage: era_usage_current,
                ledger_path: &orz_loop::action_ledger::ledger_file_path(&base_dir),
                slider_tokens: controller.context_compact_slider_tokens(),
                block_tokens: controller.context_compact_block_tokens(),
            });
            match fold {
                Ok(outcome) => {
                    pending_era_payload = Some(outcome.payload);
                    era_usage_current = orz_loop::era::EraUsage::default();
                    *era_state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                        orz_loop::era::EraRunState {
                            usage: era_usage_current,
                            pending_era_event: pending_era_payload.clone(),
                        };
                    era_fold_notice = Some(format!(
                        "[时代已切换｜第 {} 时代已无损折叠，原文回放 {}；补充请用 /btw]",
                        outcome.era_closed, outcome.archive_relative
                    ));
                }
                Err(reason) => {
                    let bare_checkpoint =
                        matches!(trigger, orz_loop::era::EraTrigger::CheckpointCommand)
                            && effective_prompt.is_empty();
                    if bare_checkpoint {
                        self.emit_idle_if_present(session_id);
                        return Ok(serde_json::json!({
                            "session_id": session_id,
                            "response": "",
                            "status": "completed",
                            "run_id": handle.run_id,
                            "user_notice": format!(
                                "时代切换未执行：{reason}"
                            ),
                        }));
                    }
                    tracing::info!(%reason, "era fold refused (proceeding same-era)");
                }
            }
        }
        // 0dx：带随行输入的折叠——**折叠后先即时持久化续接包再拉起 run**
        // （391 批）：marker、清零后时代账面与待命载荷就此落盘，本 run 此
        // 后任何时点失败（含首个检查点写沿之前）侧车都已是折叠后状态——
        // 「侧车回退折叠前、marker 丢失而 journal 已有时代事件」的失败窗
        // 口闭合（裸 `/checkpoint` 不拉起 run，无此窗口，其写回在下方早返）。
        if era_fold_notice.is_some() && !effective_prompt.is_empty() {
            let lif = controller.lif_session_snapshot();
            let blackboard = controller.blackboard_conversation_snapshot();
            let mut persisted = StoredConversation::full(
                session_id,
                conversation.clone(),
                &lif,
                session_started_at,
                &blackboard,
            );
            persisted.burden_tiers_notified = burden_tiers_notified.clone();
            persisted.context_scale_notified = controller.context_scale_notified_keys();
            persisted.recall_log = restored_recall_log.clone();
            let state = era_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            persisted.era_usage = Some(state.usage);
            persisted.pending_era_event = state.pending_era_event;
            let _ = persist_conversation_sidecar(&base_dir, &persisted);
        }
        // 0dx：裸 `/checkpoint` 成功折叠——写回续接包（含时代账面清零与待命
        // 载荷），不拉起 run（设计 §1.1：无伴随输入则切换后不自动拉起）。
        if matches!(
            era_trigger,
            Some(orz_loop::era::EraTrigger::CheckpointCommand)
        ) && effective_prompt.is_empty()
        {
            let lif = controller.lif_session_snapshot();
            let blackboard = controller.blackboard_conversation_snapshot();
            let mut full = StoredConversation::full(
                session_id,
                conversation,
                &lif,
                session_started_at,
                &blackboard,
            );
            full.burden_tiers_notified = burden_tiers_notified;
            full.context_scale_notified = controller.context_scale_notified_keys();
            full.recall_log = restored_recall_log;
            full.era_usage = Some(era_usage_current);
            full.pending_era_event = pending_era_payload;
            let _ = persist_conversation_sidecar(&base_dir, &full);
            if let Some(session) = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_mut(session_id)
            {
                session.continuation = Some(full);
            }
            let notice = era_fold_notice.unwrap_or_default();
            self.emit_idle_if_present(session_id);
            return Ok(serde_json::json!({
                "session_id": session_id,
                "response": notice,
                "status": "completed",
                "run_id": handle.run_id,
                "user_notice": notice,
            }));
        }
        // 0dx：待命载荷交 controller（run_turn_inner 在 run_started 后落账；
        // 391 批：取走清的是共享态——落账后检查点 sink 与 run 尾写回不再
        // 携带，失败 run 的重复落账窗口闭合）。
        let carries_pending = pending_era_payload.is_some();
        if let Some(payload) = pending_era_payload.take() {
            controller.set_pending_era_boundary(payload);
        }
        // 0dx（391 批）：携带待命载荷的 run——运行前快照会话面（仅载荷在
        // 途时付出拷贝代价）：失败臂按共享态现值持久化（见下方失败臂注）。
        let pre_run_conversation = carries_pending.then(|| conversation.clone());
        // 0dx：统一时代态注入（run 尾把 meter 增量计入共享态的新时代账面）。
        let controller = controller.with_era_usage(Some(era_state.clone()));
        // 0ea S2（411 批，B2）：slash 命令收执随 run 落账（`prompt_submitted`
        // 之前，见 `journal_pending_slash_command`）。
        if let Some(payload) = slash_command_payload {
            controller.set_pending_slash_command(payload);
        }

        let run_result = controller
            .run_turn_with_cancel(
                &host,
                &effective_prompt,
                &handle.run_id,
                &handle.run_manifest_sha256,
                handle.next_sequence,
                handle.last_event_sha256.clone(),
                Some(&cancel),
                Some(&mut orientation),
                Some(&mut conversation),
            )
            .await;

        // Every path: shut the journal writer task down (previously only the
        // success path released it). The run token is released AFTER the
        // sidecar persists below — close 落在收尾窗口内仍视为 run 进行中，
        // 归档按 B3 复审 P2-3 推迟，避免包缺最后一段内容。
        let _ = handle.journal.shutdown_async().await;

        // GAP-INQUIRY-SPLIT: persist the orientation counter — back into the
        // session and (best-effort, a read-only workspace must never fail a
        // run) to the sidecar, so the next prompt / process restart resumes
        // counting (§4.2).
        persist_orientation_sidecar(&base_dir, session_id, &orientation);
        if let Some(session) = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(session_id)
        {
            session.orientation = Some(orientation);
        }
        // GAP-RETRIEVAL-TOOLS + 0t: persist the activation snapshot
        // (enable gate + activations + retrieval partitions)。三值模式退役
        // 后无 bootstrap/mode-transition 状态待清。
        // S4: fold the controller's live registry back into the snapshot
        // (next_seq + non-Closed activations; Closed excluded).
        let live = controller.activation_snapshot_json(&handle.run_id);
        if let (Some(next_seq), Some(activations)) = (
            live.get("next_seq").cloned(),
            live.get("activations").cloned(),
        ) {
            activation_snapshot.next_seq = serde_json::from_value(next_seq).unwrap_or_default();
            activation_snapshot.activations =
                serde_json::from_value(activations).unwrap_or_default();
        }
        // THIN-HARNESS-REDESIGN R2a 审查处理 (P3-1, 2026-08-27): fold the
        // controller's retrieval partitions back into the snapshot. 全量
        // 覆盖语义下，取回值 = 本次 run 最后完成的一次派发结果；派发级
        // 失败（子代理 loop Err）不写分区，故保留灌回的历史值——不存在
        // 半成品覆盖。下个 prompt / 进程重启经 with_retrieval_partitions
        // 重建。
        {
            let bb = controller.blackboard().read();
            activation_snapshot.internal_ret = Some(bb.internal_ret.clone());
            activation_snapshot.external_ret = Some(bb.external_ret.clone());
        }
        persist_activation_sidecar(&base_dir, session_id, &activation_snapshot);
        if let Some(session) = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(session_id)
        {
            session.activation_snapshot = Some(activation_snapshot);
        }
        // GAP-CONVERSATION-RESTORE + P2-13 B1: persist the full continuation
        // (conversation + LIF 会话轴快照 + 黑板 live 视图) — back into the
        // session and (best-effort, a read-only workspace must never fail a
        // run) to the sidecar, so the next prompt / process restart resumes
        // the history, the round/domain machine and the blackboard.
        // SUCCESS-ONLY: a failed run keeps the pre-run state (the run's
        // partial messages / board mutations never enter the continuation —
        // the journal is the failure evidence).
        //
        // Review P3-1 (three-agent 2026-08-10): the in-session write sits in
        // the SAME `is_ok` branch as the sidecar — a failure (incl. the
        // `journal.flush_async` error surfaced from `run_turn_with_guards`)
        // leaves `session.continuation` at `None`, so the next prompt's
        // take-out falls back to the sidecar (the pre-run state) instead
        // of diverging from it.
        // 0bf ③（2026-09-22，用户令「和疲劳度绑在一起做加权，一起算一个
        // 总值」）：用户侧**会话负担**提醒——机械附言、不进模型上下文；
        // 无新档 = None。总值＝水位（原疲劳分量，语义不变）＋繁杂度增益
        // （至多 +30）；会话关闭后的提醒去重随侧车持久化（SUCCESS-ONLY）。
        let mut burden_notice_text: Option<String> = None;
        if run_result.is_ok() {
            let lif = controller.lif_session_snapshot();
            let blackboard = controller.blackboard_conversation_snapshot();
            let mut full = StoredConversation::full(
                session_id,
                conversation,
                &lif,
                session_started_at,
                &blackboard,
            );
            // 水位分量：黑板 live 字节水位（原疲劳判定的输入，无压缩轮数
            // 门槛——B3 复审裁决）。
            let threshold = orz_loop::fatigue::live_budget_bytes();
            let board_bytes = serde_json::to_vec(&blackboard)
                .map(|v| v.len())
                .unwrap_or(0);
            let fatigue_percent = orz_loop::fatigue::fatigue_percent(board_bytes, threshold);
            // 繁杂度分量：RLI 影子读数（未启用/未就绪 = `None`——增益记 0，
            // 机械如实；FR-7 不落假值）。
            let cplx_reading = controller.rli_complexity_reading();
            // 复合判定：单次只投最高未投递档，跳过的低档一并落档（不刷屏、
            // 不补发）。
            if let Some(decision) = orz_loop::complexity::pending_burden_notice(
                fatigue_percent,
                cplx_reading.as_ref(),
                &burden_tiers_notified,
            ) {
                for tier in decision.tiers_to_mark {
                    if !burden_tiers_notified.iter().any(|t| t == tier) {
                        burden_tiers_notified.push(tier.to_string());
                    }
                }
                burden_notice_text = Some(decision.notice.text);
            }
            full.burden_tiers_notified = burden_tiers_notified.clone();
            // v7（S1 修订批）：刻度水位随侧车落盘（跨 prompt 延续；
            // 失败 run 不更新——SUCCESS-ONLY 同疲劳档位语义）。
            full.context_scale_notified = controller.context_scale_notified_keys();
            // 0di：撤回审计日志原样带回（跨 prompt 延续；见 take-out 处注）。
            full.recall_log = restored_recall_log;
            // 0dx：run 尾 meter 增量计入**共享态**新时代账面（折叠基线后
            // 增量；无折叠 ⇒ baseline (0,0) 恒等）。待命载荷已随本 run 落账
            // ⇒ 消费即清（共享态已由 controller 取走置空；此处对齐落盘）。
            {
                let (delta_calls, delta_prompt) = controller.era_usage_delta();
                let mut state = era_state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.usage.saturating_add(delta_calls, delta_prompt);
                state.pending_era_event = None;
                full.era_usage = Some(state.usage);
            }
            full.pending_era_event = None;
            let _ = persist_conversation_sidecar(&base_dir, &full);
            if let Some(session) = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_mut(session_id)
            {
                session.continuation = Some(full);
            }
        } else if let Some(pre_run) = pre_run_conversation {
            // 0dx（391 批）：携带待命载荷的 run 失败——按**共享态现值**持久
            // 化运行前会话面。事件已落账（run_started 后、首个检查点写沿
            // 前失败——模型首调失败正是此形态）⇒ 待命位已随落账清零，此处
            // 落盘防下个 prompt 重复落账（era 号会话内非递增、journal 重复
            // 事件）；事件未落账（journal 写失败即败）⇒ 待命位保留，下个
            // prompt 重试——恰一次语义两头保持。会话面取运行前快照
            // （SUCCESS-ONLY：失败 run 的部分消息不入续接包，与 5159 臂同
            // 纪律；此刻磁盘上不存在更新的检查点写沿——有则其本就带清位后
            // 的共享态）。
            let lif = controller.lif_session_snapshot();
            let blackboard = controller.blackboard_conversation_snapshot();
            let mut full = StoredConversation::full(
                session_id,
                pre_run,
                &lif,
                session_started_at,
                &blackboard,
            );
            full.burden_tiers_notified = burden_tiers_notified;
            full.context_scale_notified = restored_context_scale_notified;
            full.recall_log = restored_recall_log;
            let state = era_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            full.era_usage = Some(state.usage);
            full.pending_era_event = state.pending_era_event;
            let _ = persist_conversation_sidecar(&base_dir, &full);
        }

        // Every path: release the run token here (stale cancels become
        // no-ops) — after persist, so the close-with-active-run detection in
        // `close_session` stays accurate through the whole tail window.
        self.runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_id);
        prompt_guard.disarm();
        // 334：run 收尾（成功/失败/取消）→ idle；close 已移除该行时不发。
        self.emit_idle_if_present(session_id);
        // B3 复审 P2-3：close 在 run 进行中发生时，归档票在此消费（run 已
        // 收尾、成功路径的 sidecar 已同步落盘；失败/取消路径不更新
        // sidecar，存档最近一次成功内容）。会话未被 close（无票）= 无操作。
        self.take_deferred_archive(session_id);
        // 0dd（2026-10-16 用户裁决，设计 docs/SESSION_LIFECYCLE_USER_SOVEREIGNTY_DESIGN_2026-10-16.md
        // §2/D2）：交互车道 run 尾自动归档退役（旧 DP-11④ 里程碑增量半边）——
        // run 结束零归档动作，对话生命周期控制（存档/回档/删除/新开）主权归
        // 用户手动面；归档仅由 close 道（含推迟票）、无头里程碑（0ak）、
        // 0cy 启动侧收卷与 on-demand 显式动作发起。此处**不得** reintroduce
        // run 尾归档；`incremental_archive_due` 保留给无头车道。
        // P1-1（2026-09-09, S2-R P2）：浏览器生命周期跨 prompt 复用——run
        // 内懒启动换入的真实句柄在 host drop 前回写会话（host 每次 prompt
        // 新建；run 前不再预存默认 unavailable 句柄，见审查处理 §2 P1-1）。
        // 只在 ready 时回写：未启动/已死句柄不得覆盖先前 ready 句柄。浏览器
        // 进程由会话持有（Arc），host drop 只释放本 run 的引用、不杀进程；
        // 下个 prompt 经上方 re-inject 复用同一进程（§3.5 宿主机日常可用）。
        Self::fold_back_browser(&self.sessions, session_id, host.browser_session());

        match run_result {
            Ok((response, _, _)) => {
                let mut payload = serde_json::json!({
                "session_id": session_id,
                "response": response,
                "status": "completed",
                "run_id": run_id,
                });
                // 用户侧机械附言（不进模型上下文）：0bf ③ 起为**单条**负担
                // 提醒（复合总值口径——水位＋繁杂度增益；至多一条）。0dx：
                // 时代切换反馈行与负担提醒并存时换行拼接（均为机械附言）。
                // 0ea S2（411 批，B2）：idle `/btw <text>` 的同代补充收执行
                // 同列（「已投递、不换时代」可见反馈）。
                let mut notices: Vec<String> = Vec::new();
                if let Some(burden) = burden_notice_text {
                    notices.push(burden);
                }
                if let Some(era) = era_fold_notice {
                    notices.push(era);
                }
                if let Some(btw) = btw_supplement_notice {
                    notices.push(btw);
                }
                if !notices.is_empty() {
                    payload["user_notice"] = serde_json::Value::String(notices.join("\n"));
                }
                Ok(payload)
            }
            // A user cancel propagates distinctly — the stdio layer maps it
            // to `StopReason::Cancelled` (the ACP-correct reply to a
            // cancelled session/prompt), not an internal error.
            Err(e) => Err(AcpError::AgentLoop(e)),
        }
    }

    /// Grill-mode turn (2026-08-08 write-placement slice, design §3): run
    /// the user's answer through the full model↔tool loop under a ReadOnly
    /// permission policy ("先探索代码库" is the protocol's core), persisting
    /// the session's conversation to `{cwd}/.gsa/grill/<session8>.jsonl`.
    ///
    /// Independent of run integrity units: no run journal is touched and no
    /// run is registered in the in-flight map — a grill turn is not
    /// cancellable via `session/cancel`, and the TUI sequences it between
    /// runs (a run in flight → `InvalidRequest`).
    ///
    /// The first turn injects the protocol template: `{cwd}/.gsa/grill/
    /// SKILL.md` when present, else the built-in default (design §3 —
    /// 改模板不发版).
    pub async fn run_grill_turn(
        &self,
        session_id: &str,
        user_input: &str,
    ) -> Result<String, AcpError> {
        let (base_dir, trust_policy) = {
            let sessions = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions
                .get(session_id)
                .ok_or_else(|| AcpError::SessionNotFound(session_id.to_string()))?;
            (session.base_dir.clone(), session.trust_policy)
        };
        if self
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(session_id)
        {
            return Err(AcpError::InvalidRequest(
                "grill turn rejected: a run is in flight for this session".into(),
            ));
        }
        // Session init + template: `Some` on the first turn (template
        // injected once — design §3, "会话开始"). A session switch rebinds
        // the grill session to the new session_id (at most one active).
        let (run_id, template) = {
            let mut grill = self
                .grill
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let suffix: String = session_id.chars().take(8).collect();
            let entry = grill.get_or_insert_with(|| GrillSession {
                session_id: session_id.to_string(),
                messages: Vec::new(),
                turn: 0,
                episode: self.grill_episode.fetch_add(1, Ordering::SeqCst) + 1,
                log_path: base_dir
                    .join(".gsa")
                    .join("grill")
                    .join(format!("{suffix}.jsonl")),
            });
            if entry.session_id != session_id {
                *entry = GrillSession {
                    session_id: session_id.to_string(),
                    messages: Vec::new(),
                    turn: 0,
                    episode: self.grill_episode.fetch_add(1, Ordering::SeqCst) + 1,
                    log_path: base_dir
                        .join(".gsa")
                        .join("grill")
                        .join(format!("{suffix}.jsonl")),
                };
            }
            let tpl = (entry.turn == 0).then(|| load_grill_template(&base_dir));
            (format!("GRILL-{suffix}-{}", entry.turn), tpl)
        };

        // Same host shape as a prompt run, but policy is ALWAYS ReadOnly
        // (write tools Deny before any permission wire — no dialogs).
        let bootstrap = bootstrap_session(&run_id, Some(base_dir.clone()), trust_policy).await?;
        let host = self.build_host(
            &bootstrap,
            session_id,
            &base_dir,
            PermissionPolicy::ReadOnly,
        )?;
        let controller = AgentLoopController::with_gateway(self.model_gateway.clone())
            .with_snapshot_store(Some(bootstrap.snapshot_store.clone()))
            // ACAF production flip (2026-08-16): grill turns run read-only
            // (no action tickets), but the controller shares the server's
            // fail-closed posture so an unconfigured fabric refuses loudly
            // instead of silently degrading.
            .with_acaf(self.acaf.clone())
            .with_acaf_fail_closed(self.acaf_fail_closed);

        // 2026-08-08 review P2-2: the turn runs OUTSIDE the `grill` lock —
        // no std MutexGuard lives across an await (a concurrent caller
        // would deadlock the single-threaded LocalSet). The messages are
        // taken out and written back after the turn.
        let mut messages = {
            let mut grill = self
                .grill
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = grill
                .as_mut()
                .expect("grill session initialized above (single-threaded TUI)");
            std::mem::take(&mut entry.messages)
        };
        let result = controller
            .run_grill_turn(&host, &mut messages, user_input, template.as_deref(), None)
            .await;
        let _ = bootstrap.journal.shutdown_async().await;

        match result {
            Ok(response) => {
                // Audit record (best-effort; the JSONL is append-only
                // Q/A/recommendation log — zero run-event schema involvement,
                // design §3).
                let mut grill = self
                    .grill
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let entry = grill.as_mut().expect("grill session still active");
                entry.messages = messages;
                append_grill_record(
                    &entry.log_path,
                    entry.episode,
                    entry.turn,
                    user_input,
                    &response,
                    None,
                );
                entry.turn += 1;
                Ok(response)
            }
            Err(e) => {
                // 2026-08-08 review D2-5: a failed turn must not silently
                // eat the user's answer — the conversation stays continuous
                // (the answer is appended to the history) and the failure is
                // audited in the JSONL. The turn counter advances so a retry
                // gets a fresh GRILL-* dir (no duplicated seq-0 preflight).
                let mut grill = self
                    .grill
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let entry = grill.as_mut().expect("grill session still active");
                messages.push(Message {
                    role: Role::User,
                    content: user_input.to_string(),
                    tool_call_id: None,
                    tool_calls: Vec::new(),
                    reasoning_content: None,
                    round: None,
                });
                entry.messages = messages;
                append_grill_record(
                    &entry.log_path,
                    entry.episode,
                    entry.turn,
                    user_input,
                    "",
                    Some(&e.to_string()),
                );
                entry.turn += 1;
                Err(AcpError::AgentLoop(e))
            }
        }
    }

    /// Grill-mode finish (design §3): one final turn asking for the
    /// "shared understanding reached" summary + locked decision list, then
    /// the session is archived (terminal record in the grill JSONL) and
    /// cleared. No active grill session → `InvalidRequest`.
    pub async fn finish_grill(&self, session_id: &str) -> Result<String, AcpError> {
        let active = self
            .grill
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|g| g.session_id == session_id);
        if !active {
            return Err(AcpError::InvalidRequest(
                "no active grill session for this session id".into(),
            ));
        }
        let response = self.run_grill_turn(session_id, GRILL_FINISH_PROMPT).await?;
        if let Some(g) = self
            .grill
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            append_grill_terminal(&g.log_path, g.episode, &response);
        }
        Ok(response)
    }

    /// IP5 restore entry (Phase 3, slice #8 — P2-3 closure): restore the
    /// session worktree from a snapshot recorded earlier in this session's
    /// runs.
    ///
    /// A restore is **its own run** (`RST-{suffix}-{n}`) with a full
    /// hash-chained journal (`run_preflight → snapshot_restored → terminal`):
    /// journals are single-run integrity units (2026-08-04 review P0), so a
    /// user-initiated restore between prompts cannot append to a finished
    /// run's journal. The `RST-` prefix (vs `RUN-`) keeps the TUI journal
    /// tail — which scans for the newest `RUN-{session8}-{n}` dir — from
    /// tailing a restore journal.
    ///
    /// - `scope = None` → full `restore`; `Some(paths)` → selective `revert`
    ///   (paths must be worktree-relative — the store rejects `..` escapes
    ///   and absolute paths, fail-closed).
    /// - No permission flow: the restore does not touch the permission
    ///   system (design v0.1 §3.5 — "恢复成功不改变原 permission 决策");
    ///   the approval/TUI layer decides when to call this.
    /// - Fail-closed: unknown session → `SessionNotFound`; a prompt in
    ///   flight → `InvalidRequest` (a restore mid-run would mutate the
    ///   worktree under the running agent — the approval/TUI layer must
    ///   sequence it between runs); a failed restore records
    ///   `snapshot_restored{snapshot_error}` + `run_failed` and returns the
    ///   error — the journal is the evidence record either way.
    ///
    /// Known records (2026-08-05 review):
    /// - P2-2 (CLOSED, slice #11): prompt and restore in-flight state share
    ///   one map (`runs`) with check + register in a single critical
    ///   section — prompt-vs-restore and restore-vs-restore exclusions are
    ///   atomic under concurrent dispatch (SSE entry); an RAII guard
    ///   releases the restore marker on every completion path.
    /// - P3-1: a rejected restore still consumes a restore sequence number
    ///   (holes in `RST-…-n` numbering) — harmless while nothing derives
    ///   restore dirs from the counter.
    /// - P3-7: a restore registers no cancellation token; a cancel during a
    ///   future protocol-level restore would fall into `pending_cancels`
    ///   and pre-cancel the next prompt within the 2s window — handle when
    ///   wiring the protocol entry.
    pub async fn restore_snapshot(
        &self,
        session_id: &str,
        snapshot_hash: &str,
        scope: Option<Vec<PathBuf>>,
    ) -> Result<serde_json::Value, AcpError> {
        if self.refuse_deleted_session(session_id) {
            return Err(AcpError::SessionNotFound(session_id.to_string()));
        }
        let (base_dir, trust_policy, restore_number) = {
            let mut sessions = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions
                .get_mut(session_id)
                .ok_or_else(|| AcpError::SessionNotFound(session_id.to_string()))?;
            let n = session.restore_count;
            session.restore_count += 1;
            (session.base_dir.clone(), session.trust_policy, n)
        };
        // Fail-closed (P2-2, slice #11): register the session's restore
        // marker under the same lock as the check — the shared `runs` map —
        // so neither a running prompt (a live token marks it) nor a
        // concurrent restore can slip between check and insert. The RAII
        // guard releases the marker on every path below.
        let _inflight = RestoreInflightGuard::new(&self.runs, session_id).map_err(|session_id| {
            AcpError::InvalidRequest(format!(
                "restore rejected: a run or restore is already in flight for session {session_id}"
            ))
        })?;

        let suffix: String = session_id.chars().take(8).collect();
        let run_id = format!("RST-{suffix}-{restore_number}");

        // The restore run bootstraps like any other run (trust + journal +
        // preflight + session snapshot store) — no agent loop involved.
        let handle = bootstrap_session(&run_id, Some(base_dir), trust_policy).await?;
        let mut recorder = RunRecorder::new(
            &handle.journal,
            &handle.run_id,
            &handle.run_manifest_sha256,
            handle.next_sequence,
            handle.last_event_sha256.clone(),
        );

        let outcome = match &scope {
            None => handle.snapshot_store.restore(snapshot_hash).await,
            Some(paths) => handle.snapshot_store.revert(snapshot_hash, paths).await,
        };

        let result = match outcome {
            Ok(outcome) => {
                let mut payload = serde_json::json!({
                    "snapshot_hash": snapshot_hash,
                    "restored": outcome.restored,
                });
                if let Some(paths) = &scope {
                    payload["scope"] = serde_json::json!(scope_strings(paths));
                }
                // Journal both events; the second only if the first landed —
                // the chain must never skip a link. NOTE: a journal write
                // failure here DOES surface as an error (the worktree is
                // already restored, but the evidence record is mandatory —
                // evidence-layer, not gate, semantics apply to the *track*
                // side; a failed restore journal is an integrity failure).
                // The journal task still shuts down on every path (slice #7
                // "shutdown 全路径").
                let mut recorded = recorder.record(EventType::SnapshotRestored, payload).await;
                if recorded.is_ok() {
                    recorded = recorder
                        .record(
                            EventType::RunFinished,
                            serde_json::json!({"status": "completed"}),
                        )
                        .await;
                }
                recorded
                    .map(|_| {
                        serde_json::json!({
                            "session_id": session_id,
                            "run_id": run_id,
                            "snapshot_hash": snapshot_hash,
                            "restored": outcome.restored,
                            "status": "restored",
                        })
                    })
                    .map_err(acp_journal_error)
            }
            Err(e) => {
                // Best effort journaling; the ORIGINAL error is returned
                // regardless (loop precedent — "the original error is
                // returned even if the journal is dead").
                let mut recorded = recorder
                    .record(
                        EventType::SnapshotRestored,
                        serde_json::json!({"snapshot_error": e.to_string()}),
                    )
                    .await;
                if recorded.is_ok() {
                    recorded = recorder
                        .record(
                            EventType::RunFailed,
                            serde_json::json!({"error": e.to_string()}),
                        )
                        .await;
                }
                let _ = recorded; // journal failure does not shadow the restore failure
                Err(AcpError::Session(SessionError::Snapshot(e)))
            }
        };
        // Every path: release the journal writer task (slice #7 discipline).
        let _ = handle.journal.shutdown_async().await;
        result
    }

    /// List active session IDs.
    pub fn list_sessions(&self) -> Vec<String> {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .cloned()
            .collect()
    }

    // ── 0dk S2（332）：会话生命周期（close/state/delete/evict） ──────────

    /// 本进程看到的会话根：内存行优先，否则取本 child 最近一次 attach 的
    /// 工作区根（close/state 需要查磁盘标记）。
    fn lifecycle_base(&self, session_id: &str) -> Option<PathBuf> {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_id)
            .map(|session| session.base_dir.clone())
            .or_else(|| {
                self.default_base
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone()
            })
    }

    fn lifecycle_state(&self, session_id: &str) -> Option<SessionState> {
        let sessions = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let session = sessions.get(session_id)?;
        if session.closing {
            return Some(SessionState::Closing);
        }
        let run_active = self
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_id)
            .is_some();
        Some(if run_active {
            SessionState::Active
        } else if session.prompt_count == 0 {
            SessionState::Created
        } else {
            SessionState::Idle
        })
    }

    /// 在途 run 的审计证据：prompt_count 在 run 起点就已自增，故当前
    /// run 序号＝`prompt_count - 1`。
    fn run_evidence(&self, session_id: &str) -> Option<String> {
        let prompt_count = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_id)
            .map(|session| session.prompt_count)?;
        Some(format!(
            "RUN-{}-{}",
            session_key(session_id),
            prompt_count.saturating_sub(1)
        ))
    }

    /// 会话域收尾（close/delete 共用）：浏览器进程树、终端 actor、run 表、
    /// 待消费取消/归档票。**不**动侧车——close 的语义是「侧车保留」。
    fn teardown_runtime(&self, session: StoredSession, session_id: &str) {
        if let Some(browser) = session.browser.clone() {
            tokio::spawn(async move {
                browser.shutdown().await;
            });
        }
        session.terminal_backend.cancel();
        self.runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_id);
        self.pending_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_id);
        // 驱逐/关闭的会话不再补归档（close 不是 archive；设计 §6 状态表）。
        self.pending_archives
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_id);
    }

    fn finish_closed(
        &self,
        session: StoredSession,
        session_id: &str,
        reason: crate::session_ops::CloseReason,
    ) {
        let base = session.base_dir.clone();
        self.teardown_runtime(session, session_id);
        if let Err(e) = write_session_closed_marker(&base, session_id, reason) {
            tracing::warn!(
                session_id,
                reason = reason.as_str(),
                "session closed marker write failed: {e}"
            );
        }
        tracing::info!(
            session_id,
            reason = reason.as_str(),
            "session closed (sidecar retained)"
        );
        self.emit_session_state(session_id, SessionState::Closed, Some(reason));
    }

    /// 334：仅在会话仍在表内且未被 close 标记时发 idle（close 自己发
    /// closing/closed，不能倒序）。prompt 的早期失败路径也用它补齐转移。
    fn emit_idle_if_present(&self, session_id: &str) {
        let present = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_id)
            .map(|session| !session.closing)
            .unwrap_or(false);
        if present {
            self.emit_session_state(session_id, SessionState::Idle, None);
        }
    }

    /// `_orz/session_state`（设计 §4 不变量 8）：每次转移发一条扩展通知。
    /// 无 gateway（无头）时静默——没有客户端可通知。
    fn emit_session_state(
        &self,
        session_id: &str,
        state: SessionState,
        reason: Option<crate::session_ops::CloseReason>,
    ) {
        let Some(gateway) = self.gateway() else {
            return;
        };
        let params = serde_json::json!({
            "sessionId": session_id,
            "state": state.as_str(),
            "reason": reason.map(crate::session_ops::CloseReason::as_str),
            "at": now_epoch_secs(),
        });
        let Ok(raw) = serde_json::value::to_raw_value(&params) else {
            return;
        };
        let notification =
            acp::ExtNotification::new("orz/session_state", std::sync::Arc::from(raw));
        if !gateway.forward_fire_and_forget(notification) {
            tracing::warn!(
                session_id,
                "session_state notification dropped (gateway gone)"
            );
        }
    }

    /// 原子「标记 closing + 移除」；有在途 run 时拒绝（不半关闭）。
    ///
    /// 334：`closing` 必须是**可观测**转移（设计 §3.1/§4 不变量 8），不能
    /// 置位后同一临界区立刻移除。现在先把行留在表内、置 `closing=true` 并
    /// 发 `closing` 通知，再完成 closed 收尾；这给 prompt/第二次 close 一个
    /// 明确的拒绝窗口，也让 `session_state` 在收尾窗口内能读到 `closing`。
    fn release_session(
        &self,
        session_id: &str,
        reason: crate::session_ops::CloseReason,
    ) -> ReleaseOutcome {
        {
            let mut sessions = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(session) = sessions.get_mut(session_id) else {
                return ReleaseOutcome::NotFound;
            };
            if session.closing {
                return ReleaseOutcome::Busy;
            }
            // sessions → runs 的锁序：prompt 的 guard 只在 runs 锁内完成
            // 注册后立即释放，不会持有 runs 等 sessions；其余路径同序。
            let run_active = self
                .runs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(session_id);
            if run_active {
                return ReleaseOutcome::Busy;
            }
            // 334：先在表内留下 closing=true（第二个临界区才移除），并立即
            // 发 closing 通知。`session_state`/prompt 在多线程 runtime 下
            // 因此能读到「正在关闭」，而不是永远跳过这个状态。
            session.closing = true;
            self.emit_session_state(session_id, SessionState::Closing, Some(reason));
        }
        let removed = {
            let mut sessions = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions.remove(session_id)
        };
        let Some(removed) = removed else {
            return ReleaseOutcome::NotFound;
        };
        self.finish_closed(removed, session_id, reason);
        ReleaseOutcome::Released
    }

    /// 有界会话表（设计 §8）：只驱逐无在途 run 的 LRU；全 active 时保留
    /// 超限并告警，绝不驱逐运行中的会话。
    fn evict_over_cap(&self) {
        let cap = self.session_cap;
        if cap == 0 {
            return;
        }
        loop {
            let victim = {
                let mut sessions = self
                    .sessions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if sessions.len() <= cap {
                    return;
                }
                let runs = self
                    .runs
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let mut candidates: Vec<(String, Instant)> = sessions
                    .iter()
                    .filter(|(id, session)| !session.closing && !runs.contains_key(*id))
                    .map(|(id, session)| (id.clone(), session.last_prompt_at))
                    .collect();
                drop(runs);
                candidates.sort_by_key(|(_, at)| *at);
                let Some((id, _)) = candidates.into_iter().next() else {
                    tracing::warn!(
                        sessions = sessions.len(),
                        cap,
                        "session cap exceeded but every session has an in-flight run"
                    );
                    return;
                };
                let Some(session) = sessions.remove(&id) else {
                    continue;
                };
                (id, session)
            };
            tracing::info!(
                session_id = victim.0,
                cap,
                "session cap reached; evicting LRU idle session"
            );
            self.finish_closed(victim.1, &victim.0, crate::session_ops::CloseReason::Evict);
        }
    }

    /// 0dk S2（332）：close 的公开入口（`_orz/session_close`）。
    pub async fn handle_session_close(
        &self,
        session_id: &str,
        reason: crate::session_ops::CloseReason,
    ) -> Result<SessionOutcome, crate::session_ops::SessionError> {
        self.handle_session_close_with_timeout(
            session_id,
            reason,
            crate::session_ops::DEFAULT_CLOSE_TIMEOUT,
        )
        .await
    }

    /// 超时可注入版本（单测用短超时；生产固定 10s）。
    pub async fn handle_session_close_with_timeout(
        &self,
        session_id: &str,
        reason: crate::session_ops::CloseReason,
        timeout: std::time::Duration,
    ) -> Result<SessionOutcome, crate::session_ops::SessionError> {
        if validate_session_id(session_id).is_err() {
            return Err(crate::session_ops::SessionError::NotFound {
                session_id: session_id.to_string(),
            });
        }
        let host = LifecycleHost(self);
        crate::session_ops::close(&host, session_id, reason, timeout).await
    }

    /// `_orz/session_state`：查态（不转移）。
    pub fn handle_session_state(
        &self,
        session_id: &str,
    ) -> Result<SessionOutcome, crate::session_ops::SessionError> {
        if validate_session_id(session_id).is_err() {
            return Err(crate::session_ops::SessionError::NotFound {
                session_id: session_id.to_string(),
            });
        }
        let host = LifecycleHost(self);
        crate::session_ops::state_of(&host, session_id)
    }

    /// 删除原语（`_orz/session_delete`）：先 close 再删数据，最后写墓碑。
    ///
    /// 334（§4.9）：`closed/archived` 按设计可直接删；`created/idle` 仍走
    /// 「先 close 再删」（设计已同步登记这个便捷分支）；`active/closing`
    /// 一律 `session_busy`。墓碑已存在时**不早退**——继续清理上次部分失败
    /// 留下的残件，只有确实无残留才返回 `already=true`。
    pub async fn handle_session_delete(
        &self,
        session_id: &str,
    ) -> Result<serde_json::Value, crate::session_ops::SessionError> {
        use crate::session_ops::SessionError;
        if validate_session_id(session_id).is_err() {
            return Err(SessionError::NotFound {
                session_id: session_id.to_string(),
            });
        }
        let host = LifecycleHost(self);
        let was_deleted = host.is_deleted(session_id);
        let observed = crate::session_ops::state_of(&host, session_id);
        if let Ok(out) = &observed {
            if matches!(out.state, SessionState::Active | SessionState::Closing) {
                return Err(SessionError::Busy {
                    session_id: session_id.to_string(),
                    evidence: host
                        .run_evidence(session_id)
                        .unwrap_or_else(|| "run=unknown".to_string()),
                    waited_ms: 0,
                });
            }
        } else if !was_deleted {
            if host.lease_held_elsewhere(session_id) {
                return Err(SessionError::LeaseConflict {
                    session_id: session_id.to_string(),
                    detail: "lease locked by another orz process".to_string(),
                });
            }
            return Err(SessionError::NotFound {
                session_id: session_id.to_string(),
            });
        }
        let Some(base) = host.base_for(session_id) else {
            return Err(SessionError::NotFound {
                session_id: session_id.to_string(),
            });
        };
        // archived：无内存行/无 lease，直接清包；其余（含 closed）先 close
        // 幂等收尾（释放 lease、移出内存、写 closed 标记）。
        let archived = matches!(observed, Ok(ref out) if out.state == SessionState::Archived);
        if !was_deleted && !archived {
            crate::session_ops::close(
                &host,
                session_id,
                crate::session_ops::CloseReason::UserClose,
                crate::session_ops::DEFAULT_CLOSE_TIMEOUT,
            )
            .await?;
        }
        let s8 = session_key(session_id);
        let message = match delete_session_on_demand(&base, &s8).await {
            Ok(message) => {
                // 有残件被清理：这是一个真实的删除动作，不是 already。
                self.emit_session_state(session_id, SessionState::Deleted, None);
                tracing::info!(session_id, %s8, "session deleted (tombstone written)");
                Ok((message, false))
            }
            Err(detail) if was_deleted && detail.contains("无数据可删除") => {
                tracing::info!(session_id, %s8, "session delete retried: no residue");
                Ok((detail, true))
            }
            Err(detail) => Err(SessionError::Internal {
                session_id: session_id.to_string(),
                detail,
            }),
        }?;
        Ok(serde_json::json!({
            "sessionId": session_id,
            "state": "deleted",
            "deleted": true,
            "already": message.1,
            "message": message.0,
        }))
    }

    /// 334（§4.3）：传输无关命令 dispatch——ACP 适配器只做「方法名→
    /// [`crate::session_ops::SessionCommand`]」映射，close/state/delete 的
    /// 语义统一走这里。这样 `SessionCommand` 不再是死枚举，`stdio.rs` 也
    /// 不再直接调三个 handler（设计 §5.1/§11 的适配器边界）。
    pub async fn handle_session_command(
        &self,
        command: crate::session_ops::SessionCommand,
    ) -> Result<serde_json::Value, crate::session_ops::SessionError> {
        use crate::session_ops::SessionCommand;
        match command {
            SessionCommand::Close { session_id, reason } => {
                let out = self.handle_session_close(&session_id, reason).await?;
                Ok(serde_json::to_value(out).unwrap_or(serde_json::Value::Null))
            }
            SessionCommand::State { session_id } => {
                let out = self.handle_session_state(&session_id)?;
                Ok(serde_json::to_value(out).unwrap_or(serde_json::Value::Null))
            }
            SessionCommand::Delete { session_id } => self.handle_session_delete(&session_id).await,
        }
    }

    /// 删除墓碑的进程内执法：prompt 前调用；命中即作废内存行并拒绝。
    fn refuse_deleted_session(&self, session_id: &str) -> bool {
        let Some(base) = self.lifecycle_base(session_id) else {
            return false;
        };
        if !session_tombstoned(&base, session_id) {
            return false;
        }
        // 在途 run 不拆：拆掉 token/terminal 只会让取消失联，run 仍会跑完；
        // 侧车写入已被 tombstone 拦住，内存行留给容量驱逐或进程退出。
        let run_active = self
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(session_id);
        if run_active {
            tracing::warn!(
                session_id,
                "operation refused: session was deleted out-of-process while a run is in flight"
            );
            return true;
        }
        let removed = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_id);
        if let Some(session) = removed {
            tracing::warn!(
                session_id,
                "operation refused: session was deleted out-of-process; in-memory row discarded"
            );
            self.teardown_runtime(session, session_id);
        }
        true
    }

    /// Spawn the archive task for a ticket（后台 best-effort，失败只 warn、
    /// 不阻塞调用方）。0dd（2026-10-16）后票面恒为 close 道——归档非增量
    /// （`incremental=false`）；里程碑旗标只存于无头车道直调参数。
    fn spawn_archive_task(ticket: PendingArchiveTicket) {
        tokio::spawn(async move {
            archive_session_package(
                &ticket.base_dir,
                &ticket.session_id,
                ticket.prompt_count,
                ticket.trust_policy,
                false,
                ticket.include_footprint,
                // ACP 车道 run id 自带 `RUN-{session8}-` 会话段，前缀扫描
                // 足够；显式注入是无头车道（0ak）专用。
                &[],
            )
            .await;
        });
    }

    /// 消费 deferred 归档票并触发存档——run 收尾路径（以及注册后的早期
    /// 失败路径）调用；无票 = 无操作。
    fn take_deferred_archive(&self, session_id: &str) {
        if let Some(ticket) = self
            .pending_archives
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_id)
        {
            Self::spawn_archive_task(ticket);
        }
    }

    /// 0di（2026-10-18，ADR-0010 §14.88）：中途补充入队——运行中经 ext 方法
    /// `_orz/queue_append` 投递的用户输入，进会话级队列（跨 run 存活；
    /// cancel 不清队；主车道 loop-top drain）。容量超限 fail-closed。
    /// 0dx（2026-10-31，CONTEXT-CHECKPOINT-ERA）：手动时代切换（ext 方法
    /// `orz/checkpoint`；idle-only——设计 §1.1：无随行输入则切换后不拉起
    /// run）。宿主侧机械核执行五步折叠（无损块／投影边界／黑板模型分区
    /// 清空／时代标记／事件载荷待命——载荷随侧车待命，下一 run 的
    /// `run_started` 后落账）。391 批：runs 表 RAII 占位（
    /// `CheckpointInflightGuard`）——check-then-act 窗口闭合，占位语义
    /// 与 prompt/restore 互斥同权；滑块/分块参数走
    /// [`orz_loop::compact::production_slider_tokens`] 生产单源（原
    /// 硬编码 160K/32K，env 偏离时块号口径漂移）。
    pub async fn handle_session_checkpoint(
        &self,
        session_id: &str,
    ) -> Result<serde_json::Value, AcpError> {
        if self.refuse_deleted_session(session_id) {
            return Err(AcpError::SessionNotFound(session_id.to_string()));
        }
        // 334 锁序：sessions → runs（与 queue_append/close/evict 同序）。
        let (base_dir, continuation, queue_depth) = {
            let sessions = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions
                .get(session_id)
                .ok_or_else(|| AcpError::SessionNotFound(session_id.to_string()))?;
            if session.closing {
                return Err(AcpError::SessionLifecycle(
                    crate::session_ops::SessionError::InvalidState {
                        session_id: session_id.to_string(),
                        state: crate::session_ops::SessionState::Closing,
                        verb: "checkpoint",
                    },
                ));
            }
            let continuation = match session.continuation.clone() {
                Some(cont) => cont,
                None => load_conversation_sidecar(&session.base_dir, session_id)
                    .unwrap_or_else(|| StoredConversation::empty(session_id, None)),
            };
            (
                session.base_dir.clone(),
                continuation,
                session.supplement_queue.depth(),
            )
        };
        let _ = queue_depth;
        // 391 批：runs 表占位（查＋插原子；任何在途 prompt/restore/
        // checkpoint 期间 Busy）。early-return 由 RAII 守卫释放占位。
        let _checkpoint_guard =
            CheckpointInflightGuard::new(&self.runs, session_id).map_err(|_sid| {
                AcpError::SessionLifecycle(crate::session_ops::SessionError::Busy {
                    session_id: session_id.to_string(),
                    evidence: "a run, restore or checkpoint is in flight; /checkpoint is \
                               idle-only"
                        .to_string(),
                    waited_ms: 0,
                })
            })?;
        if continuation.messages.is_empty() {
            return Ok(serde_json::json!({
                "session_id": session_id,
                "status": "completed",
                "switched": false,
                "user_notice": "时代切换未执行：会话为空，无可折叠内容。",
            }));
        }
        // 黑板 live 视图（无 run——直接从续接包快照装载临时板）。
        let board = std::sync::Arc::new(orz_loop::blackboard::SharedBlackboard::new());
        if let Some(snapshot) = &continuation.blackboard {
            board
                .write()
                .restore_conversation_snapshot(snapshot.clone());
        }
        let lif_snapshot = continuation.lif.clone().unwrap_or_else(|| {
            orz_assurance::lif::TemporalSessionSnapshot {
                round: 0,
                has_success: false,
                current_domain: orz_assurance::lif::Domain::Start,
                entry_round: 0,
                spikes: Vec::new(),
                rli_shadow: None,
            }
        });
        let mut conversation = continuation.messages.clone();
        let fold = orz_loop::era::apply_era_fold(orz_loop::era::EraFoldInput {
            messages: &mut conversation,
            blackboard: &board,
            session_id: Some(session_id),
            cwd: &base_dir,
            run_id: None,
            trigger: orz_loop::era::EraTrigger::CheckpointCommand,
            features: orz_loop::era::EraFeatureSnapshot::from_temporal_snapshot(&lif_snapshot),
            era_usage: continuation.era_usage.unwrap_or_default(),
            ledger_path: &orz_loop::action_ledger::ledger_file_path(&base_dir),
            slider_tokens: orz_loop::production_slider_tokens(),
            block_tokens: orz_loop::production_block_tokens(),
        });
        let outcome = match fold {
            Ok(outcome) => outcome,
            Err(reason) => {
                return Ok(serde_json::json!({
                    "session_id": session_id,
                    "status": "completed",
                    "switched": false,
                    "user_notice": format!("时代切换未执行：{reason}"),
                }));
            }
        };
        // 写回续接包（折叠后消息面＋折叠后黑板快照＋清零的时代账面＋待命
        // 载荷；recall/burden/scale 原样带回）。
        let board_snapshot = board.write().conversation_snapshot();
        let mut full = StoredConversation::full(
            session_id,
            conversation,
            &lif_snapshot,
            continuation.session_started_at,
            &board_snapshot,
        );
        full.burden_tiers_notified = continuation.burden_tiers_notified.clone();
        full.context_scale_notified = continuation.context_scale_notified.clone();
        full.recall_log = continuation.recall_log.clone();
        full.era_usage = Some(orz_loop::era::EraUsage::default());
        full.pending_era_event = Some(outcome.payload.clone());
        let _ = persist_conversation_sidecar(&base_dir, &full);
        if let Some(session) = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(session_id)
        {
            session.continuation = Some(full);
        }
        tracing::info!(
            session_id,
            era = outcome.era_closed,
            boundary_round = outcome.boundary_round1,
            "manual checkpoint: era folded (idle, no run pulled up)"
        );
        Ok(serde_json::json!({
            "session_id": session_id,
            "status": "completed",
            "switched": true,
            "era_closed": outcome.era_closed,
            "boundary_round": outcome.boundary_round1,
            "archive": outcome.archive_relative,
            "board_entries_removed": outcome.board_entries_removed,
            "user_notice": format!(
                "[时代已切换｜第 {} 时代已无损折叠，原文回放 {}；补充请用 /btw]",
                outcome.era_closed, outcome.archive_relative
            ),
        }))
    }

    pub fn handle_queue_append(
        &self,
        session_id: &str,
        text: &str,
        mechanical: bool,
    ) -> Result<serde_json::Value, AcpError> {
        // 0dk S2（332）：已删会话不得接收补充/撤回/恢复——与 prompt 同一
        // tombstone 执法口径（删除不复活）。
        if self.refuse_deleted_session(session_id) {
            return Err(AcpError::SessionNotFound(session_id.to_string()));
        }
        // 334：锁序统一为 sessions → runs（与 release/evict/lifecycle 同序）。
        // 旧实现先持 runs 再取 sessions，是和 close/evict 的标准 ABBA 反转；
        // 当前 LocalSet 单线程掩盖了它，多线程 runtime 下会互等。这里同时
        // 持两把锁完成「Restore 检查＋push」的原子段（都很短，无 await）。
        let sessions = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let queue = sessions
            .get(session_id)
            .map(|s| s.supplement_queue.clone())
            .ok_or_else(|| AcpError::SessionNotFound(session_id.to_string()))?;
        let runs = self
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(runs.get(session_id), Some(RunInFlight::Restore(_))) {
            return Err(AcpError::InvalidRequest(format!(
                "supplement rejected: a restore or recall is in flight for session {session_id}"
            )));
        }
        if matches!(runs.get(session_id), Some(RunInFlight::Checkpoint(_))) {
            return Err(AcpError::InvalidRequest(format!(
                "supplement rejected: an idle checkpoint switch is in flight for session \
                 {session_id}"
            )));
        }
        // 0dx（2026-10-31，CONTEXT-CHECKPOINT-ERA）：`/checkpoint` 在途
        // 不受理（设计 §1.1——在途切换走无前缀路径；机械最简）。enqueue
        // 点响亮拒绝（带区分性文案），不在途排队后静默丢弃。391 批：拒绝
        // 扩至**带随行输入**形态——此前只有裸命令被拦，带参项入队后到
        // loop-top 才被 GateDecision 连文本一起丢弃（设计「返回提示」违约；
        // 随行输入一并蒸发的审查 P2-1 处置）。loop 内 GateDecision 拒绝
        // 保留为兜底（enqueue 门绕行路径仍不静默）。
        if !mechanical
            && matches!(
                orz_loop::era::parse_input_intent(text),
                orz_loop::era::InputIntent::Checkpoint(_)
            )
        {
            return Err(AcpError::InvalidRequest(format!(
                "checkpoint rejected while a run is in flight for session {session_id}: \
                 /checkpoint is idle-only; an in-run input without the /btw prefix \
                 switches the era at the next safe boundary"
            )));
        }
        let pushed = if mechanical {
            queue.push_mechanical(text)
        } else {
            queue.push(text)
        };
        pushed.map_err(|reason| {
            AcpError::InvalidRequest(format!(
                "supplement rejected: {reason} (per-message cap {} bytes, depth cap {})",
                crate::SUPPLEMENT_MAX_BYTES,
                crate::SUPPLEMENT_QUEUE_MAX_DEPTH
            ))
        })?;
        drop(runs);
        drop(sessions);
        let depth = queue.depth();
        // 333：额度与作用域随响应返回（前端不再硬编码 16）——remaining 是
        // 「还能再排几条」，scope 明示队列只活在**本会话进程**，刷新/换页/
        // 子进程回收都不保留。
        Ok(serde_json::json!({
            "queued": true,
            "depth": depth,
            "capacity": crate::SUPPLEMENT_QUEUE_MAX_DEPTH,
            "remaining": crate::SUPPLEMENT_QUEUE_MAX_DEPTH.saturating_sub(depth),
            "per_message_cap": crate::SUPPLEMENT_MAX_BYTES,
            "scope": "session_process",
            "persists_across_pages": false,
        }))
    }

    /// 0di：撤回预览——会话续接包的用户消息清单（ordinal 1-based 递增，
    /// 侧车唯一真相面）。run/restore 在途时拒绝（撤回与提示同锁互斥）。
    pub fn handle_recall_preview(&self, session_id: &str) -> Result<serde_json::Value, AcpError> {
        if self.refuse_deleted_session(session_id) {
            return Err(AcpError::SessionNotFound(session_id.to_string()));
        }
        // 334：锁序 sessions → runs（与 queue_append/close/evict 同序）。
        let (conversation, queue_depth) = {
            let sessions = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions
                .get(session_id)
                .ok_or_else(|| AcpError::SessionNotFound(session_id.to_string()))?;
            let conversation = session
                .continuation
                .clone()
                .or_else(|| load_conversation_sidecar(&session.base_dir, session_id));
            (conversation, session.supplement_queue.depth())
        };
        {
            let runs = self
                .runs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if runs.contains_key(session_id) {
                return Err(AcpError::InvalidRequest(format!(
                    "recall preview rejected: a run or restore is already in flight for session {session_id}"
                )));
            }
        }
        let (messages, recall_log) = conversation
            .map(|c| (c.messages, c.recall_log))
            .unwrap_or_default();
        let preview: Vec<serde_json::Value> = messages
            .iter()
            .enumerate()
            .filter(|(_, m)| recallable_user_message(m))
            .enumerate()
            .map(|(i, (_, m))| {
                let preview: String = m.content.chars().take(RECALL_PREVIEW_CHARS).collect();
                serde_json::json!({
                    "ordinal": i + 1,
                    "character_count": m.content.chars().count(),
                    "preview": preview,
                })
            })
            .collect();
        Ok(serde_json::json!({
            "messages": preview,
            "total_messages": messages.len(),
            "queue_depth": queue_depth,
            // 334（§4.11）：撤回水位随预览回传——前端对话框可显示上次撤回
            // 的锚（remaining_messages/recalled_at），并在重放窗口缺口时
            // 拒绝按 ordinal 盲裁。
            "recall_log": recall_log,
        }))
    }

    /// 0di：撤回——CC `/rewind` 编辑式重发。idle-only（`RestoreInflightGuard`
    /// 同锁互斥：run/restore/recall 三方）；截断＝ordinal 用户消息含自身及
    /// 之后全部移除；原文回输入框；未投递补充一并丢弃；侧车立即落盘＋
    /// recall_log 审计行。机械面（LIF/黑板/水位档位）不回滚（设计稿 D4
    /// 诚实边界）；run journal 历史不动。
    pub fn handle_recall(
        &self,
        session_id: &str,
        ordinal: u32,
    ) -> Result<serde_json::Value, AcpError> {
        if self.refuse_deleted_session(session_id) {
            return Err(AcpError::SessionNotFound(session_id.to_string()));
        }
        // Fail-closed（与 restore 同形）：run/restore 在途即拒绝；recall
        // 登记互斥_marker，RAII 释放。
        let _inflight = RestoreInflightGuard::new(&self.runs, session_id).map_err(|session_id| {
            AcpError::InvalidRequest(format!(
                "recall rejected: a run or restore is already in flight for session {session_id}"
            ))
        })?;
        let (base_dir, continuation, queue) = {
            let mut sessions = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions
                .get_mut(session_id)
                .ok_or_else(|| AcpError::SessionNotFound(session_id.to_string()))?;
            let continuation = session
                .continuation
                .take()
                .or_else(|| load_conversation_sidecar(&session.base_dir, session_id))
                .unwrap_or_else(|| StoredConversation::empty(session_id, None));
            (
                session.base_dir.clone(),
                continuation,
                session.supplement_queue.clone(),
            )
        };
        // 定位 ordinal 用户消息（1-based；越界 fail-closed，不静默钳位）。
        let mut user_seen: u32 = 0;
        let mut cut_index: Option<usize> = None;
        for (idx, m) in continuation.messages.iter().enumerate() {
            if recallable_user_message(m) {
                user_seen += 1;
                if user_seen == ordinal {
                    cut_index = Some(idx);
                    break;
                }
            }
        }
        let Some(cut_index) = cut_index else {
            // 归还 take-out 的续接包（失败不得清空会话——orientation 模式
            // 同纪律：只有成功路径才允许 continuation 停在 None 之外的状态
            // 漂移；此处直接放回原状）。
            if let Some(session) = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_mut(session_id)
            {
                session.continuation = Some(continuation);
            }
            return Err(AcpError::InvalidRequest(format!(
                "recall rejected: ordinal {ordinal} is not a user message ordinal (conversation has {user_seen})"
            )));
        };
        let recall_text = continuation.messages[cut_index].content.clone();
        let removed_messages = continuation.messages.len() - cut_index;
        let dropped_supplements = queue.depth();
        let mut recalled = continuation.clone();
        recalled.messages.truncate(cut_index);
        let remaining_messages = recalled.messages.len();
        recalled.recall_log.push(RecallRecord {
            recalled_at: now_epoch_secs(),
            ordinal,
            removed_messages,
            remaining_messages,
            dropped_supplements,
        });
        // Recall's success contract depends on durable truncation. Unlike
        // ordinary run write-back, a warning-only sidecar failure would let
        // the removed tail revive after restart. Keep both the continuation
        // and supplement queue untouched unless the durable write succeeds.
        if let Err(reason) = persist_conversation_sidecar(&base_dir, &recalled) {
            if let Some(session) = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_mut(session_id)
            {
                session.continuation = Some(continuation);
            }
            return Err(AcpError::Host(format!(
                "recall rejected: durable conversation write failed: {reason}"
            )));
        }
        // 未投递补充只在定位和持久化均成功后丢弃；Restore marker makes
        // the depth stable because queue_append now rejects this interval.
        let cleared = queue.clear();
        debug_assert_eq!(cleared, dropped_supplements);
        if let Some(session) = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(session_id)
        {
            session.continuation = Some(recalled);
        }
        Ok(serde_json::json!({
            "recalled": true,
            "ordinal": ordinal,
            "removed_messages": removed_messages,
            "remaining_messages": remaining_messages,
            "recall_text": recall_text,
            "dropped_supplements": dropped_supplements,
        }))
    }

    /// Close a session and release its stored metadata.
    ///
    /// ACP 0.10.4 has no `session/close` method — the stdio server terminates
    /// on stdin EOF — but explicit closure keeps the session table bounded
    /// for long-lived/embedded hosts (2026-08-04 review P2-4).
    /// Returns `true` if the session existed and was removed.
    pub fn close_session(&self, session_id: &str) -> bool {
        let removed = {
            let mut sessions = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions.remove(session_id)
        };
        // 判定 close 瞬间是否仍有 run 在进行（Prompt）——必须在下面移除
        // runs token 之前检查。
        let run_in_flight = {
            let runs = self
                .runs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            matches!(runs.get(session_id), Some(RunInFlight::Prompt(_)))
        };
        // P2-13 B3（2026-09-03，ADR-0010 §14.52 / 设计 §11.3/§12 R3）：
        // 会话关闭/归档 = 对话 + 黑板 live 视图合成单一 gzip 包 + 专用
        // ARC run journal 记 `session_archive` 事件。后台 best-effort——
        // close_session 保持同步、不等待压缩/审计完成（失败只 warn）。
        // B3 复审 P2-3：若仍有 run 在进行，归档推迟到该 run 收尾（persist
        // 之后 session 已不在表时补触发），保证包包含会话最后一段内容。
        if let Some(session) = removed.as_ref() {
            let ticket = PendingArchiveTicket {
                session_id: session_id.to_string(),
                base_dir: session.base_dir.clone(),
                prompt_count: session.prompt_count,
                trust_policy: session.trust_policy,
                include_footprint: true,
            };
            if run_in_flight {
                self.pending_archives
                    .lock()
                    .unwrap()
                    .insert(session_id.to_string(), ticket);
            } else {
                Self::spawn_archive_task(ticket);
            }
        }
        // local_browser (2026-08-10): tear the browser down (process-tree
        // kill + best-effort profile-dir delete). `close_session` is sync —
        // the shutdown runs detached (best-effort; an orphaned profile dir
        // is covered by the A5 retention sweep on `chrome-profile-*`).
        if let Some(browser) = removed.as_ref().and_then(|s| s.browser.clone()) {
            tokio::spawn(async move {
                browser.shutdown().await;
            });
        }
        // 0dh S2-R (ADR-0010 §14.87): the session domain ends here — cancel
        // the session's terminal actor so session-owned background tasks are
        // reaped (`shutdown_all`) instead of leaking until the host process
        // exits. Sync and cheap (token cancellation); the actor tears down
        // asynchronously. If a run is still in flight the run's host holds
        // its own Arc, so the backend object stays alive until that host
        // drops — the cancel just makes the actor exit as soon as it can.
        if let Some(session) = removed.as_ref() {
            session.terminal_backend.cancel();
        }
        // Release cancellation state too — a remembered cancel must not
        // outlive its session (2026-08-05 review P2-1). A stray run/restore
        // marker is dropped the same way (slice #11, P2-2).
        self.runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_id);
        self.pending_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_id);
        removed.is_some()
    }

    /// Build the real host for a run: finalized GrokBuild toolset +
    /// workspace-trust observation + IP6 permission bridge.
    ///
    /// The bridge consumes the outbound ACP gateway when one is wired
    /// (`--stdio`); otherwise a dead gateway。初始审批姿态按 ADR-0010
    /// §14.91 条 1（0dp/348 批 S1 定稿 2026-10-25）：全车道缺省 yolo 自动
    /// 审批（`ORZ_YOLO` env／`--yolo`/`--no-yolo` 旗为显式用户开关，
    /// 见 `default_initial_yolo`；§14.90 条 3 的平台×活审批面缺省矩阵
    /// 退役）。非 yolo 的 `Ask` 仍
    /// fail closed。`policy` fixes the
    /// bridge's per-session behavior (slice #16): a read-only session denies
    /// mutation/network without prompting.
    fn build_host(
        &self,
        handle: &crate::session::SessionHandle,
        session_id: &str,
        base_dir: &std::path::Path,
        policy: PermissionPolicy,
    ) -> Result<crate::OrzHost, AcpError> {
        // THIN-HARNESS-REDESIGN R2a 审查处理 (2026-08-27, 实际使用裁决)：
        // ACP 交互路径工具超时逃生舱——此前仅 CLI/-p 读
        // ORZ_TOOL_TIMEOUT_SECS，TUI/stdio 走 host 默认 300s，实际使用中
        // 长命令（10 分钟级构建/测试）被机械超时误杀。按实际使用对齐：
        // 缺失保持默认 300s；0 = 不限制；非法值显式报错（同 main.rs
        // 纪律）。桌面进程未设置时行为与之前完全一致。
        let tool_timeout = std::env::var("ORZ_TOOL_TIMEOUT_SECS")
            .ok()
            .map(|s| s.trim().parse::<u64>())
            .transpose()
            .map_err(|_| {
                AcpError::Host("ORZ_TOOL_TIMEOUT_SECS must be a number of seconds".to_string())
            })?
            .filter(|&s| s > 0)
            .map(std::time::Duration::from_secs);
        // The permission manager requires an absolute cwd (AbsPathBuf) —
        // canonicalize, falling back to the raw path on failure. dunce strips
        // the `\\?\` verbatim prefix on Windows (clippy.toml ban on std).
        let cwd = dunce::canonicalize(base_dir).unwrap_or_else(|_| base_dir.to_path_buf());
        // 0dh S2-R (ADR-0010 §14.87): inject the session-scoped terminal
        // backend so the terminal actor (task table, output cursors, Job
        // handles) outlives this run's host — background tasks survive the
        // per-prompt host rebuild. Missing session row (should not happen —
        // `handle_session_prompt`/grill both resolve the session first)
        // degrades to the historical per-host backend.
        let session_terminal: Option<Arc<dyn orz_tools::computer::types::TerminalBackend>> = {
            let sessions = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions.get(session_id).map(|s| {
                let backend: Arc<dyn orz_tools::computer::types::TerminalBackend> =
                    s.terminal_backend.clone();
                backend
            })
        };
        // 0di (ADR-0010 §14.88): inject the session-scoped supplement queue —
        // queued user supplements survive the per-prompt host rebuild and are
        // drained at the loop's main-lane loop-top (next-LLM-call boundary).
        // Missing session row degrades to the loop's empty default.
        let session_supplements = {
            let sessions = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions.get(session_id).map(|s| s.supplement_queue.clone())
        };
        // P1 permit keystore: the session's DPAPI-backed signer (or the
        // test-only memory store under TrustPolicy::Skip).
        let mut host = crate::OrzHost::with_bridge_and_hub_policy_with_terminal(
            session_id,
            handle.journal.clone(),
            &cwd,
            handle.workspace_trust,
            self.gateway(),
            self.hub_permission
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            policy,
            session_terminal,
        )
        .map_err(AcpError::Host)?
        // FUS-HOST-RESOURCE-SAFETY (2026-09-12, 0z S1): 真机 ACP/stdio 路径的
        // 生产装配点——run 级 Job 硬上限 + 派发前资源预检门。
        .with_host_resource_safety()
        .with_permit_signer(handle.permit_signer.clone());
        if let Some(queue) = session_supplements {
            host = host.with_supplement_queue(queue);
        }
        if let Some(timeout) = tool_timeout {
            host = host.with_tool_timeout(timeout);
        }
        // 354c（0dr §4.6）：审批模式一行事实——装配期由 policy＋ORZ_YOLO
        // 姿态算好（permission.rs 单一实现），主车道每 run 拼进系统提示。
        host = host.with_permission_mode_line(crate::permission::permission_mode_line(&policy));
        Ok(host)
    }
}

/// 0dk S2（332）：`AcpServer` 的传输无关视图——只暴露 session_ops 需要的
/// 查/取消/释放/标记检查。ACP 类型不进入状态机（设计 §11）。
struct LifecycleHost<'a>(&'a AcpServer);

impl LifecycleHost<'_> {
    fn base_for(&self, session_id: &str) -> Option<PathBuf> {
        self.0.lifecycle_base(session_id)
    }
}

impl SessionHost for LifecycleHost<'_> {
    fn state_of(&self, session_id: &str) -> Option<SessionState> {
        self.0.lifecycle_state(session_id)
    }

    fn cancel(&self, session_id: &str) -> bool {
        // 只取消 Prompt 的 token；Restore 没有取消句柄，误走
        // `cancel_current_run` 会登记 pending_cancel，可能毒化下一次 prompt。
        let is_prompt = matches!(
            self.0
                .runs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(session_id),
            Some(RunInFlight::Prompt(_))
        );
        is_prompt && self.0.cancel_current_run(session_id)
    }

    fn release(&self, session_id: &str, reason: CloseReason) -> ReleaseOutcome {
        self.0.release_session(session_id, reason)
    }

    fn run_evidence(&self, session_id: &str) -> Option<String> {
        self.0.run_evidence(session_id)
    }

    fn is_deleted(&self, session_id: &str) -> bool {
        self.0
            .lifecycle_base(session_id)
            .map(|base| session_tombstoned(&base, session_id))
            .unwrap_or(false)
    }

    fn is_closed(&self, session_id: &str) -> bool {
        let Some(base) = self.0.lifecycle_base(session_id) else {
            return false;
        };
        session_closed_marker_exists(&base, session_id)
            || conversation_sidecar_path(&base, session_id).is_file()
    }

    /// 0cy 收卷后的归档态：包在、活区侧车不在。两者都在时按 closed 处理
    /// （回档/load 已把包物化回活区，侧车是更近的事实）。
    fn is_archived(&self, session_id: &str) -> bool {
        let Some(base) = self.0.lifecycle_base(session_id) else {
            return false;
        };
        let s8 = session_key(session_id);
        on_demand_archives_dir(&base)
            .join(format!("{s8}.json.gz"))
            .is_file()
            && !conversation_sidecar_path(&base, session_id).is_file()
    }

    fn lease_held_elsewhere(&self, session_id: &str) -> bool {
        self.0
            .lifecycle_base(session_id)
            .map(|base| session_lease_held_elsewhere(&base, session_id))
            .unwrap_or(false)
    }
}

impl Default for AcpServer {
    fn default() -> Self {
        Self::new()
    }
}

// ════════════ 0dv S2（403 批，BG-DONE-IDLE-WAKE）会话域 idle 唤醒观察者 ════════════
//
// 设计权威：docs/IDLE_WAKE_BACKGROUND_COMPLETION_DESIGN_2026-11-19.md §2.1/§2.2。
// run 外唤醒路径的主体——单 ticker 轮询全部在表会话，peek **不消费**
// （terminal backend 任务表过滤＋持久化已投账过滤＋观察者已见/在途账），
// idle 且去抖窗满 ⇒ 经 `handle_session_prompt` 创建机械唤醒 run
// （`[idle_wake]` 前缀；消费点＝唤醒 run 开局的 drain，peek-then-drain
// 竞态守卫——零丢失零重复）。开关关 ⇒ 零唤醒零行为（设计稿 §2.4）。
//
// 404 处置（审查 P3-1/P2，2026-11-20）：创建回执确认制——窗满开火只登记
// **pending**（在途账），`seen`（已唤醒账）由创建回执落账：
// - `Created`/`BusyRejected`（窗内用户 prompt 竞态臂）⇒ facts 必被收走
//   （前者由唤醒 run 开局 drain、后者由胜出 run 的 B1）⇒ seen 标记，
//   不再重复唤醒；
// - `Failed`（bootstrap/模型等创建臂自身失败）⇒ 仅回滚 pending，seen
//   不动 ⇒ 观察者可再次为这些任务开窗（零丢失不降级），冷却
//   `IDLE_WAKE_FAILURE_RETRY_MS` 防持续失败时的重试空转。
// 状态机拆纯函数（`idle_wake_window_step`／`wake_creation_outcome`／
// `resolve_wake_creation`）供钉测；watcher 全链 e2e 仍留 S4 真机窗。

/// 观察者 tick 间隔（实现常量；设计 §2.7 不入契约面）。
const IDLE_WAKE_TICK_MS: u64 = 2_000;
/// 创建失败重试冷却（ms）：`Failed` 臂后该会话冷却期内不再开窗——防
/// bootstrap/模型持续失败时按去抖窗节奏 5s 级空转重试；busy 臂不冷却
/// （胜出 run 会收走 facts，无需重试）。
const IDLE_WAKE_FAILURE_RETRY_MS: u64 = 60_000;

/// 观察者任务本地账本（windows/seen/pending/cooldown——随进程灭；会话
/// 离表即清）。`Mutex` 供 watcher 循环与 detached 创建任务两侧短临界区
/// 共享（均不持锁跨 await）。
#[derive(Default)]
struct IdleWakeBooks {
    /// 会话 → 去抖窗开时刻（进程内单调 ms，见 [`idle_wake_now_ms`]）。
    windows: HashMap<String, u64>,
    /// 会话 → 已唤醒（创建回执 Created/Busy 已落）任务集。
    seen: HashMap<String, std::collections::HashSet<String>>,
    /// 会话 → 唤醒创建在途任务集（peek 过滤防在途期重复开窗）。
    pending: HashMap<String, std::collections::HashSet<String>>,
    /// 会话 → 创建失败冷却截止时刻（ms）。
    cooldown_until: HashMap<String, u64>,
}

impl IdleWakeBooks {
    fn retain_live(&mut self, live: &std::collections::HashSet<&str>) {
        self.windows.retain(|k, _| live.contains(k.as_str()));
        self.seen.retain(|k, _| live.contains(k.as_str()));
        self.pending.retain(|k, _| live.contains(k.as_str()));
        self.cooldown_until.retain(|k, _| live.contains(k.as_str()));
    }

    fn remove_session(&mut self, sid: &str) {
        self.windows.remove(sid);
        self.seen.remove(sid);
        self.pending.remove(sid);
        self.cooldown_until.remove(sid);
    }

    fn clear_all(&mut self) {
        self.windows.clear();
        self.seen.clear();
        self.pending.clear();
        self.cooldown_until.clear();
    }
}

/// 进程内单调毫秒钟（去抖窗/冷却计时源——锚点取进程首次调用时刻，
/// 对 SystemTime 跳变不敏感；纯函数钉测直接传合成 now_ms，不经此）。
fn idle_wake_now_ms() -> u64 {
    use std::sync::OnceLock;
    static ANCHOR: OnceLock<std::time::Instant> = OnceLock::new();
    ANCHOR
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}

/// 唤醒 run 创建回执分类（纯函数供钉测）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WakeCreationOutcome {
    /// 创建成功——唤醒 run 开局 drain 会消费 facts。
    Created,
    /// busy 拒绝＝窗内用户 prompt 竞态臂——胜出 run 的 B1 收走 facts。
    BusyRejected,
    /// 其余失败（bootstrap/模型/会话态等）——facts 留账待重试。
    Failed,
}

fn wake_creation_outcome(err: Option<&AcpError>) -> WakeCreationOutcome {
    match err {
        None => WakeCreationOutcome::Created,
        Some(AcpError::SessionLifecycle(crate::session_ops::SessionError::Busy { .. })) => {
            WakeCreationOutcome::BusyRejected
        }
        Some(_) => WakeCreationOutcome::Failed,
    }
}

/// 去抖窗状态机单步（纯函数供钉测）：空 peek 清窗；冷却期内不开窗；
/// 非空 peek 开窗/续窗/窗满开火。`Some(ids)`＝窗满开火（ids 已登记
/// pending，调用方随即创建唤醒 run 并以回执落账）。
fn idle_wake_window_step(
    books: &mut IdleWakeBooks,
    sid: &str,
    peeked_ids: &[String],
    debounce_ms: u64,
    now_ms: u64,
) -> Option<Vec<String>> {
    if peeked_ids.is_empty() {
        books.windows.remove(sid);
        return None;
    }
    if books
        .cooldown_until
        .get(sid)
        .is_some_and(|until| *until > now_ms)
    {
        return None;
    }
    match books.windows.get(sid).copied() {
        Some(start) if now_ms.saturating_sub(start) >= debounce_ms => {
            books.windows.remove(sid);
            let entry = books.pending.entry(sid.to_string()).or_default();
            for t in peeked_ids {
                entry.insert(t.clone());
            }
            Some(peeked_ids.to_vec())
        }
        Some(_) => None,
        None => {
            books.windows.insert(sid.to_string(), now_ms);
            None
        }
    }
}

/// 创建回执落账（纯函数供钉测）：Created/BusyRejected ⇒ pending 回滚＋
/// seen 标记；Failed ⇒ pending 回滚＋冷却置位，seen 不动（观察者可再次
/// 为这些任务开窗）。
fn resolve_wake_creation(
    books: &mut IdleWakeBooks,
    sid: &str,
    ids: &[String],
    outcome: WakeCreationOutcome,
    now_ms: u64,
) {
    if let Some(set) = books.pending.get_mut(sid) {
        for t in ids {
            set.remove(t);
        }
        if set.is_empty() {
            books.pending.remove(sid);
        }
    }
    match outcome {
        WakeCreationOutcome::Created | WakeCreationOutcome::BusyRejected => {
            let entry = books.seen.entry(sid.to_string()).or_default();
            for t in ids {
                entry.insert(t.clone());
            }
        }
        WakeCreationOutcome::Failed => {
            books.cooldown_until.insert(
                sid.to_string(),
                now_ms.saturating_add(IDLE_WAKE_FAILURE_RETRY_MS),
            );
        }
    }
}

impl AcpServer {
    /// 观察者主体（返回 future，**必须在 LocalSet 内**经 `spawn_local`
    /// 起挂——stdio.rs:389 与 codex_app.rs:858 两入口同形）。唤醒 run 的
    /// 创建走 `spawn_local`（见函数内 0ea S1 注记）：`handle_session_prompt`
    /// → `build_host` → `PermissionBridge` → manager actor 的 `spawn_local`
    /// 需要 LocalSet 上下文，`tokio::spawn` 的任务没有。
    pub fn idle_wake_watcher(
        self: &Arc<Self>,
    ) -> impl std::future::Future<Output = ()> + Send + 'static {
        let server = Arc::clone(self);
        async move {
            let books = Arc::new(std::sync::Mutex::new(IdleWakeBooks::default()));
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(IDLE_WAKE_TICK_MS)).await;
                // 开关面（主开关 ∧ `ORZ_IDLE_WAKE` 子开关，均缺省开）。
                if !orz_loop::immediate_delivery::idle_wake_enabled() {
                    books
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clear_all();
                    continue;
                }
                let debounce_ms = orz_loop::immediate_delivery::idle_wake_debounce_ms();
                // 会话快照（不持锁跨 await）。
                let snapshot: Vec<(
                    String,
                    Arc<orz_tools::computer::local::LocalTerminalBackend>,
                    PathBuf,
                    bool,
                )> = {
                    let sessions = server
                        .sessions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    sessions
                        .iter()
                        .map(|(id, s)| {
                            (
                                id.clone(),
                                s.terminal_backend.clone(),
                                s.base_dir.clone(),
                                s.closing,
                            )
                        })
                        .collect()
                };
                if snapshot.is_empty() {
                    books
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clear_all();
                    continue;
                }
                let live: std::collections::HashSet<&str> =
                    snapshot.iter().map(|(id, ..)| id.as_str()).collect();
                {
                    books
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .retain_live(&live);
                }
                for (sid, backend, base_dir, closing) in snapshot {
                    if closing {
                        books
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .remove_session(&sid);
                        continue;
                    }
                    // run 在途 ⇒ 清窗跳过（完成事实归该 run 的 B1/B2）；
                    // pending 不动——在途创建任务的回执会自行落账。
                    let run_active = server
                        .runs
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .contains_key(&sid);
                    if run_active {
                        books
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .windows
                            .remove(&sid);
                        continue;
                    }
                    let (session_seen, session_pending) = {
                        let b = books
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        (
                            b.seen.get(&sid).cloned().unwrap_or_default(),
                            b.pending.get(&sid).cloned().unwrap_or_default(),
                        )
                    };
                    let peeked = idle_wake_peek(
                        backend.as_ref(),
                        &sid,
                        &base_dir,
                        &session_seen,
                        &session_pending,
                    )
                    .await;
                    let peeked_ids: Vec<String> =
                        peeked.iter().map(|t| t.task_id.clone()).collect();
                    let fire = {
                        let mut b = books
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        idle_wake_window_step(
                            &mut b,
                            &sid,
                            &peeked_ids,
                            debounce_ms,
                            idle_wake_now_ms(),
                        )
                    };
                    let Some(fire_ids) = fire else {
                        continue;
                    };
                    // 唤醒 run 创建（detached）：窗满开火只登记 pending，
                    // seen 由创建回执落账（busy＝窗内用户 prompt 竞态臂，
                    // facts 由胜出 run 的 B1 收走；失败臂回滚 pending 并
                    // 冷却，观察者可再次为这些任务开窗）。
                    let srv = Arc::clone(&server);
                    let books2 = Arc::clone(&books);
                    let prompt = orz_loop::immediate_delivery::IDLE_WAKE_PROMPT.to_string();
                    let sid2 = sid.clone();
                    // 0ea S1（B3，2026-12-29）：`spawn_local`——唤醒 run 的
                    // `handle_session_prompt` → `build_host` → PermissionBridge
                    // → manager `spawn_local` 需要 LocalSet 上下文；旧
                    // `tokio::spawn` 建出的任务不在 LocalSet 里，`spawn_local`
                    // 直接 panic（release panic=abort ⇒ 整个 child 崩，
                    // RUN-892080ab-3 只留 preflight）。
                    tokio::task::spawn_local(async move {
                        let outcome = match srv.handle_session_prompt(&sid2, &prompt).await {
                            Ok(_) => WakeCreationOutcome::Created,
                            Err(e) => {
                                let classified = wake_creation_outcome(Some(&e));
                                tracing::debug!(
                                    session_id = %sid2,
                                    error = %e,
                                    ?classified,
                                    "idle wake run creation did not proceed (facts stay in ledger)"
                                );
                                classified
                            }
                        };
                        {
                            let mut b = books2
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            resolve_wake_creation(
                                &mut b,
                                &sid2,
                                &fire_ids,
                                outcome,
                                idle_wake_now_ms(),
                            );
                        }
                    });
                }
            }
        }
    }
}

/// 观察者 peek（非消费）：terminal backend 任务表过滤（completed、非
/// Monitor、owner 同会话或无主兼容——与 drain 的 `task_owned_by_session`
/// 同语义）＋持久化已投账过滤（`cwd/.gsa/resources_state.json` 的
/// `ReportedTaskCompletions`；消费侧 drain 后写盘确认保持新鲜）＋
/// 观察者已见/在途账过滤（seen＝创建回执已落；pending＝创建在途，
/// 两账都挡重复开窗）。
async fn idle_wake_peek(
    backend: &dyn orz_tools::computer::types::TerminalBackend,
    session_id: &str,
    base_dir: &Path,
    seen: &std::collections::HashSet<String>,
    pending: &std::collections::HashSet<String>,
) -> Vec<orz_tools::computer::types::TaskSnapshot> {
    use orz_tools::computer::types::TaskKind;
    let tasks = backend.list_tasks().await;
    if tasks.is_empty() {
        return Vec::new();
    }
    let reported = load_reported_task_ids(base_dir);
    tasks
        .into_iter()
        .filter(|t| t.completed && t.kind != TaskKind::Monitor)
        .filter(|t| match t.owner_session_id.as_deref() {
            Some(owner) => owner == session_id,
            None => true,
        })
        .filter(|t| !reported.contains(t.task_id.as_str()))
        .filter(|t| !seen.contains(&t.task_id))
        .filter(|t| !pending.contains(&t.task_id))
        .collect()
}

/// 已投任务 id 集（只读加载，不开后台写任务——见
/// `ResourcesPersistence::load_read_only`）。
fn load_reported_task_ids(base_dir: &Path) -> std::collections::HashSet<String> {
    use orz_tools::reminders::task_completion::ReportedTaskCompletions;
    use orz_tools::types::resources::{Resources, State};
    let path = base_dir.join(".gsa").join("resources_state.json");
    let mut resources = Resources::new();
    resources.register_state::<ReportedTaskCompletions>();
    if !orz_tools::persistence::ResourcesPersistence::load_read_only(path, &mut resources) {
        return std::collections::HashSet::new();
    }
    resources
        .get::<State<ReportedTaskCompletions>>()
        .map(|s| {
            s.reported_snapshot()
                .into_iter()
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

// ── Phase 1: Minimal LoopHost implementation ─────────────────────────

use async_trait::async_trait;
use orz_assurance::JournalRecorder;
use orz_loop::gateway::fake::FakeProvider;
use orz_loop::gateway::model::ModelGateway;
use orz_loop::host::{LoopHost, ToolDef, ToolRegistry};
use xai_acp_lib::AcpAgentGatewaySender;

/// Phase 1 minimal host — only provides journal access.
/// Tool registry, permissions, etc. are stubbed.
pub struct JournalOnlyHost {
    journal: JournalRecorder,
}

impl JournalOnlyHost {
    pub fn new(journal: JournalRecorder) -> Self {
        JournalOnlyHost { journal }
    }
}

struct EmptyRegistry;
impl ToolRegistry for EmptyRegistry {
    fn get(&self, _name: &str) -> Option<ToolDef> {
        None
    }
    fn list(&self) -> Vec<ToolDef> {
        Vec::new()
    }
}

#[async_trait]
impl LoopHost for JournalOnlyHost {
    fn journal(&self) -> &JournalRecorder {
        &self.journal
    }
    fn tools_registry(&self) -> &dyn ToolRegistry {
        &EmptyRegistry
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permission::dead_gateway;
    use crate::stdio::StdioAgentHandler;
    use agent_client_protocol as acp;
    use agent_client_protocol::MessageHandler;
    use orz_assurance::EventType;
    use orz_loop::controller::AgentLoopError;
    use orz_loop::gateway::fake::ScriptedResponse;
    use orz_loop::gateway::model::ToolCall;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Paths of every run journal under `base`, in creation order.
    fn all_run_events_paths(base: &Path) -> Vec<PathBuf> {
        let runs_dir = base.join(".gsa").join("runs");
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&runs_dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        dirs.sort();
        dirs.iter().map(|d| d.join("events.jsonl")).collect()
    }

    /// 0p S2 B5（2026-09-07，ADR-0010 §14.61 设计 B5）：`.gsa` 会话侧车
    /// 持久化写入路径接 orz-secrets 脱敏——conversations sidecar（对话 +
    /// 黑板 live 快照）落盘前对全部字符串值机械脱敏；archive 包直接压缩
    /// sidecar 字节，随本漏斗同链覆盖。
    #[test]
    fn conversation_sidecar_scrubs_secret_shaped_strings() {
        let base = std::env::temp_dir().join(format!(
            "orz-sidecar-scrub-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let mut continuation = StoredConversation::empty("sess-scrub-01", None);
        let secret = "sk-abcdefghijklmnopqrstuvwxyz012345";
        continuation
            .messages
            .push(orz_loop::gateway::model::Message {
                role: orz_loop::gateway::model::Role::Tool,
                content: format!("pip install --api-key {secret} done"),
                tool_call_id: Some("call-scrub-1".to_string()),
                tool_calls: Vec::new(),
                reasoning_content: None,
                round: None,
            });
        persist_conversation_sidecar(&base, &continuation).unwrap();
        let sidecar = base
            .join(".gsa")
            .join("conversations")
            .join("sess-scr.json");
        let content = std::fs::read_to_string(sidecar).unwrap();
        assert!(
            !content.contains(secret),
            "secret-shaped strings must not reach the sidecar: {content}"
        );
        assert!(content.contains("[REDACTED_SECRET]"), "{content}");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// ACAF shadow 默认（ACAF signer 存量失败族修复，2026-09-07）：本文件
    /// 测试面沿用 orz-loop 单元测试约定——逻辑测试默认 shadow，ACAF 语义
    /// 由专门测试经 `with_acaf_fail_closed(true)` 显式开启（见
    /// `acaf_fail_closed_without_fabric_refuses_prompt`）。生产默认
    /// fail-closed 在下游 crate 测试编译时生效（orz-loop 的 `#[cfg(test)]`
    /// 特例不跨 crate），Task C（2026-09-04）翻转默认后未跟进的测试面
    /// 由此修复。
    fn shadow_server() -> AcpServer {
        AcpServer::new().with_acaf_fail_closed(false)
    }

    fn shadow_server_with_gateway(
        gateway: Arc<dyn orz_loop::gateway::model::ModelGateway>,
    ) -> AcpServer {
        AcpServer::with_gateway(gateway).with_acaf_fail_closed(false)
    }

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    /// Typed events of the single run journal under `base`.
    fn run_events(base: &Path) -> Vec<orz_assurance::RunEvent> {
        let runs_dir = base.join(".gsa").join("runs");
        let run_dirs: Vec<PathBuf> = std::fs::read_dir(&runs_dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(run_dirs.len(), 1, "expected one run journal");
        let content = std::fs::read_to_string(run_dirs[0].join("events.jsonl")).unwrap();
        content
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn test_dir() -> PathBuf {
        let n = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("orz-acp-test-{}-{}", std::process::id(), n));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    // ── 0dv S2（403 批，BG-DONE-IDLE-WAKE）：观察者 peek／已投账读取钉 ──

    use orz_tools::computer::types::{
        BackgroundHandle, KillOutcome, TaskKind, TaskSnapshot,
        TerminalBackend as PeekTerminalBackend, TerminalRunRequest, TerminalRunResult,
    };

    #[derive(Debug)]
    struct PeekMockTerminal {
        tasks: Vec<TaskSnapshot>,
    }

    #[async_trait]
    impl PeekTerminalBackend for PeekMockTerminal {
        async fn run(
            &self,
            _: TerminalRunRequest,
        ) -> Result<TerminalRunResult, orz_tools::computer::types::ComputerError> {
            unimplemented!()
        }
        async fn run_background(
            &self,
            _: TerminalRunRequest,
        ) -> Result<BackgroundHandle, orz_tools::computer::types::ComputerError> {
            unimplemented!()
        }
        async fn kill_task(&self, _: &str) -> KillOutcome {
            KillOutcome::NotFound
        }
        async fn get_task(&self, _: &str) -> Option<TaskSnapshot> {
            None
        }
        async fn wait_for_completion(
            &self,
            _: &str,
            _: Option<std::time::Duration>,
        ) -> Option<TaskSnapshot> {
            None
        }
        async fn list_tasks(&self) -> Vec<TaskSnapshot> {
            self.tasks.clone()
        }
    }

    fn peek_task(id: &str, owner: Option<&str>, completed: bool, kind: TaskKind) -> TaskSnapshot {
        TaskSnapshot {
            task_id: id.into(),
            command: "echo test".into(),
            display_command: None,
            cwd: String::new(),
            start_time: std::time::SystemTime::now(),
            end_time: completed.then(std::time::SystemTime::now),
            output: String::new(),
            output_file: std::path::PathBuf::new(),
            truncated: false,
            exit_code: Some(0),
            signal: None,
            completed,
            kind,
            block_waited: false,
            explicitly_killed: false,
            owner_session_id: owner.map(|s| s.to_string()),
            description: None,
            is_backgrounded: true,
            new_output_bytes: None,
            total_output_bytes: None,
        }
    }

    /// peek 过滤链钉：completed ∧ 非 Monitor ∧ owner 同会话/无主兼容 ∧
    /// 未投（持久化账）∧ 观察者未见。消费面（drain）不受 peek 影响。
    #[tokio::test]
    async fn idle_wake_peek_filters_to_pending_owned_completions() {
        let dir = test_dir();
        // 持久化已投账："done-task" 已投。
        {
            let gsa = dir.join(".gsa");
            std::fs::create_dir_all(&gsa).unwrap();
            let mut res = orz_tools::types::resources::Resources::new();
            res.register_state::<orz_tools::reminders::task_completion::ReportedTaskCompletions>();
            use orz_tools::types::resources::State;
            res.get_or_default::<State<orz_tools::reminders::task_completion::ReportedTaskCompletions>>()
                .mark_reported("done-task");
            let persistence =
                orz_tools::persistence::ResourcesPersistence::new(gsa.join("resources_state.json"));
            persistence.save(&res);
            persistence.flush().await;
        }
        let backend = PeekMockTerminal {
            tasks: vec![
                peek_task("fresh", Some("sess-1"), true, TaskKind::Bash),
                peek_task("other-owner", Some("sess-9"), true, TaskKind::Bash),
                peek_task("done-task", Some("sess-1"), true, TaskKind::Bash),
                peek_task("running", Some("sess-1"), false, TaskKind::Bash),
                peek_task("monitor", Some("sess-1"), true, TaskKind::Monitor),
                peek_task("unowned", None, true, TaskKind::Bash),
            ],
        };
        let seen: std::collections::HashSet<String> =
            ["watcher-seen"].iter().map(|s| s.to_string()).collect();
        // 观察者已见账同样过滤：补一个已见任务。
        let mut tasks_with_seen = backend.tasks.clone();
        tasks_with_seen.push(peek_task(
            "watcher-seen",
            Some("sess-1"),
            true,
            TaskKind::Bash,
        ));
        let backend_with_seen = PeekMockTerminal {
            tasks: tasks_with_seen,
        };
        let peeked = idle_wake_peek(
            &backend_with_seen,
            "sess-1",
            &dir,
            &seen,
            &std::collections::HashSet::new(),
        )
        .await;
        let mut ids: Vec<String> = peeked.iter().map(|t| t.task_id.clone()).collect();
        ids.sort();
        assert_eq!(
            ids,
            vec!["fresh".to_string(), "unowned".to_string()],
            "peek 必须只留待投的本人任务（无主兼容臂放行）"
        );
        // 404 处置（审查 P3-1）：pending（创建在途）账同样挡 peek——
        // 窗满开火后、创建回执未落的窗口期不得重复开窗。
        let pending: std::collections::HashSet<String> =
            ["fresh"].iter().map(|s| s.to_string()).collect();
        let peeked_pending =
            idle_wake_peek(&backend_with_seen, "sess-1", &dir, &seen, &pending).await;
        let mut pending_ids: Vec<String> =
            peeked_pending.iter().map(|t| t.task_id.clone()).collect();
        pending_ids.sort();
        assert_eq!(
            pending_ids,
            vec!["unowned".to_string()],
            "pending 在途任务必须被 peek 过滤"
        );
    }

    // ── 0dv S2 审查处置（404 批）：观察者状态机纯函数钉 ──

    /// 去抖窗状态机：空 peek 清窗；非空开窗→续窗→窗满开火（pending 登记
    /// ＋窗移除）；冷却期内不开窗。
    #[test]
    fn idle_wake_window_step_state_machine() {
        let mut books = IdleWakeBooks::default();
        let ids = || vec!["t-1".to_string(), "t-2".to_string()];
        // 空 peek：无窗不动账，返回 None。
        assert!(idle_wake_window_step(&mut books, "s1", &[], 5_000, 1_000).is_none());
        assert!(books.windows.is_empty());
        // 非空 peek：开窗（窗开时刻＝now），不火。
        assert!(idle_wake_window_step(&mut books, "s1", &ids(), 5_000, 1_000).is_none());
        assert_eq!(books.windows.get("s1"), Some(&1_000));
        // 窗内（< debounce）：续窗不火。
        assert!(idle_wake_window_step(&mut books, "s1", &ids(), 5_000, 5_999).is_none());
        assert_eq!(books.windows.get("s1"), Some(&1_000));
        // 窗满（≥ debounce）：开火——返回 ids、清窗、登记 pending。
        let fired =
            idle_wake_window_step(&mut books, "s1", &ids(), 5_000, 6_000).expect("窗满必须开火");
        assert_eq!(fired, ids());
        assert!(!books.windows.contains_key("s1"));
        assert_eq!(
            books.pending.get("s1").map(|s| s.len()),
            Some(2),
            "开火必须登记 pending（在途账）"
        );
        // 冷却臂：Failed 回执置冷却后，窗满条件满足也不开窗。
        books.cooldown_until.insert("s2".to_string(), 10_000);
        assert!(idle_wake_window_step(&mut books, "s2", &ids(), 5_000, 9_999).is_none());
        assert!(
            idle_wake_window_step(&mut books, "s2", &ids(), 5_000, 10_000).is_none(),
            "冷却截止时刻须严格大于 now 才挡（==10_000 已过期）"
        );
        assert_eq!(books.windows.get("s2"), Some(&10_000), "冷却过期后重新开窗");
    }

    /// 创建回执落账：Created/Busy ⇒ seen 标记＋pending 清空；Failed ⇒
    /// pending 清空＋冷却置位、seen 不动（观察者可再次为这些任务开窗）。
    #[test]
    fn resolve_wake_creation_resolves_by_outcome() {
        let mut books = IdleWakeBooks::default();
        let ids = vec!["t-1".to_string(), "t-2".to_string()];
        books
            .pending
            .entry("s1".to_string())
            .or_default()
            .extend(ids.iter().cloned());
        // Created：seen 标记＋pending 清空。
        resolve_wake_creation(&mut books, "s1", &ids, WakeCreationOutcome::Created, 1_000);
        assert!(!books.pending.contains_key("s1"));
        assert_eq!(books.seen.get("s1").map(|s| s.len()), Some(2));
        assert!(!books.cooldown_until.contains_key("s1"));
        // BusyRejected：同 Created（facts 由胜出 run 的 B1 收走）。
        books.pending.remove("s1");
        resolve_wake_creation(
            &mut books,
            "s1",
            &ids,
            WakeCreationOutcome::BusyRejected,
            2_000,
        );
        assert_eq!(books.seen.get("s1").map(|s| s.len()), Some(2));
        assert!(!books.cooldown_until.contains_key("s1"));
        // Failed：pending 清空、seen 不动、冷却置位——随后续窗步可重开窗。
        books.seen.remove("s1");
        books
            .pending
            .entry("s1".to_string())
            .or_default()
            .extend(ids.iter().cloned());
        resolve_wake_creation(&mut books, "s1", &ids, WakeCreationOutcome::Failed, 3_000);
        assert!(!books.pending.contains_key("s1"));
        assert!(!books.seen.contains_key("s1"), "Failed 不得标 seen");
        assert!(
            books.cooldown_until.get("s1").copied() == Some(3_000 + IDLE_WAKE_FAILURE_RETRY_MS)
        );
        // 组合：冷却过期后窗步重新开窗（同一批任务可被再次唤醒）。
        assert!(
            idle_wake_window_step(
                &mut books,
                "s1",
                &ids,
                5_000,
                3_000 + IDLE_WAKE_FAILURE_RETRY_MS
            )
            .is_none()
        );
        let refired = idle_wake_window_step(
            &mut books,
            "s1",
            &ids,
            5_000,
            3_000 + IDLE_WAKE_FAILURE_RETRY_MS + 5_000,
        )
        .expect("冷却过期＋窗满必须重新开火");
        assert_eq!(refired, ids);
    }

    /// 创建回执分类：busy 拒绝＝SessionLifecycle Busy 臂；其余 Err（含
    /// InvalidState/NotFound/bootstrap 类 Session 臂）＝Failed；Ok＝Created。
    #[test]
    fn wake_creation_outcome_classifies_busy_vs_other() {
        use crate::session_ops::SessionError;
        assert_eq!(
            wake_creation_outcome(None),
            WakeCreationOutcome::Created,
            "创建成功＝Created"
        );
        let busy = AcpError::SessionLifecycle(SessionError::Busy {
            session_id: "s1".to_string(),
            evidence: "run or restore already in flight".to_string(),
            waited_ms: 0,
        });
        assert_eq!(
            wake_creation_outcome(Some(&busy)),
            WakeCreationOutcome::BusyRejected,
            "窗内用户 prompt 竞态臂＝BusyRejected（facts 由胜出 run 收走）"
        );
        let invalid_state = AcpError::SessionLifecycle(SessionError::InvalidState {
            session_id: "s1".to_string(),
            state: crate::session_ops::SessionState::Closing,
            verb: "prompt",
        });
        assert_eq!(
            wake_creation_outcome(Some(&invalid_state)),
            WakeCreationOutcome::Failed,
            "closing 等非 busy 失败＝Failed（可重试臂）"
        );
        let not_found = AcpError::SessionNotFound("s1".to_string());
        assert_eq!(
            wake_creation_outcome(Some(&not_found)),
            WakeCreationOutcome::Failed
        );
    }

    /// 已投账读取钉：round-trip（save→load_read_only）一致；无文件 ⇒ 空集。
    #[tokio::test]
    async fn load_reported_task_ids_round_trips_persisted_ledger() {
        let dir = test_dir();
        let ids = load_reported_task_ids(&dir);
        assert!(ids.is_empty(), "无账文件 ⇒ 空集");
        let gsa = dir.join(".gsa");
        std::fs::create_dir_all(&gsa).unwrap();
        let mut res = orz_tools::types::resources::Resources::new();
        res.register_state::<orz_tools::reminders::task_completion::ReportedTaskCompletions>();
        use orz_tools::types::resources::State;
        {
            let state = res.get_or_default::<State<orz_tools::reminders::task_completion::ReportedTaskCompletions>>();
            state.mark_reported("t-alpha");
            state.mark_reported("t-beta");
            assert!(!state.mark_reported("t-alpha"), "同 id 二次 mark 必须拒绝");
        }
        let persistence =
            orz_tools::persistence::ResourcesPersistence::new(gsa.join("resources_state.json"));
        persistence.save(&res);
        persistence.flush().await;
        let ids = load_reported_task_ids(&dir);
        assert!(ids.contains("t-alpha") && ids.contains("t-beta"));
        assert_eq!(ids.len(), 2);
    }

    /// 0ea S1（B3，2026-12-29）：观察者全链 e2e——LocalSet 内 `spawn_local`
    /// 起观察者，完成的后台任务经去抖窗满后在 LocalSet 上下文里创建唤醒
    /// run（旧 `tokio::spawn` 的任务不在 LocalSet 内 → `handle_session_prompt`
    /// 的 `build_host` → PermissionBridge → manager `spawn_local` panic →
    /// release panic=abort 整个 child 崩，RUN-892080ab-3 只留 preflight）。
    /// 断言 `result_delivered{boundary:"idle_wake"}`＋run 终态。
    #[tokio::test]
    async fn idle_wake_watcher_creates_wake_run_inside_local_set() {
        use orz_tools::computer::types::TerminalBackend as _;
        use std::time::Duration;

        tokio::task::LocalSet::new()
            .run_until(async {
                // 去抖窗取允许的下限 1s（tick 2s ⇒ 第 2 个 tick 窗满开火）。
                let _env_lock = crate::tests::tests_env_lock().lock().await;
                let _delivery = crate::tests::EnvVarGuard::new("ORZ_IMMEDIATE_RESULT_DELIVERY");
                let _wake = crate::tests::EnvVarGuard::new("ORZ_IDLE_WAKE");
                let _debounce = crate::tests::EnvVarGuard::new("ORZ_IDLE_WAKE_DEBOUNCE_MS");
                // SAFETY: test-only env mutation; serialized under the shared lock.
                unsafe {
                    std::env::set_var("ORZ_IMMEDIATE_RESULT_DELIVERY", "1");
                    std::env::set_var("ORZ_IDLE_WAKE", "1");
                    std::env::set_var("ORZ_IDLE_WAKE_DEBOUNCE_MS", "1000");
                }
                let base = test_dir();
                let server = Arc::new(shadow_server());
                server
                    .handle_session_new(
                        "sess-wake-e2e",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                let backend = {
                    let sessions = server
                        .sessions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    sessions
                        .get("sess-wake-e2e")
                        .expect("session registered")
                        .terminal_backend
                        .clone()
                };
                // 预置一个已完成的后台任务（不属于任何 run，owner 记本会话）。
                let request = orz_tools::computer::types::TerminalRunRequest {
                    command: "echo wake-e2e".to_string(),
                    working_directory: base.clone(),
                    env: std::collections::HashMap::new(),
                    timeout: Duration::from_secs(30),
                    output_byte_limit: 10_000,
                    output_file: base.join("wake-e2e-bg.out"),
                    notification_handle: orz_tools::notification::ToolNotificationHandle::noop(),
                    tool_call_id: "call-wake-e2e".to_string(),
                    display_command: None,
                    auto_background_on_timeout: false,
                    foreground_block_budget: None,
                    kind: orz_tools::computer::types::TaskKind::Bash,
                    owner_session_id: Some("sess-wake-e2e".to_string()),
                    description: None,
                };
                let handle = backend.run_background(request).await.unwrap();
                let mut completed = false;
                for _ in 0..100 {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    if backend
                        .get_task(&handle.task_id)
                        .await
                        .is_some_and(|t| t.completed)
                    {
                        completed = true;
                        break;
                    }
                }
                assert!(completed, "后台任务应已跑完（peek 才有事实可看）");
                // 与 stdio.rs:389 / codex_app.rs:858 同形：LocalSet 内 spawn_local。
                let watcher = tokio::task::spawn_local(server.idle_wake_watcher());
                // 等唤醒 run 落定（tick 2s 开窗 → tick 4s 窗满 → 创建 run）。
                let mut saw_finish = false;
                for _ in 0..200 {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    if let Ok(entries) = std::fs::read_dir(base.join(".gsa").join("runs")) {
                        for entry in entries.flatten() {
                            let path = entry.path().join("events.jsonl");
                            if let Ok(content) = std::fs::read_to_string(&path)
                                && content.contains("\"run_finished\"")
                            {
                                saw_finish = true;
                                break;
                            }
                        }
                    }
                    if saw_finish {
                        break;
                    }
                }
                watcher.abort();
                assert!(
                    saw_finish,
                    "观察者必须在 LocalSet 内创建并跑完唤醒 run（旧 tokio::spawn 在此 panic）"
                );

                let events = run_events(&base);
                assert!(
                    events.iter().any(|e| e.event_type == EventType::RunStarted),
                    "唤醒 run 必须有 run_started"
                );
                let delivered: Vec<_> = events
                    .iter()
                    .filter(|e| e.event_type == EventType::ResultDelivered)
                    .collect();
                assert_eq!(
                    delivered.len(),
                    1,
                    "唤醒 run 开局应恰一条 result_delivered: {delivered:?}"
                );
                let payload = &delivered[0].payload;
                assert_eq!(payload["boundary"], serde_json::json!("idle_wake"));
                assert_eq!(payload["suppressed"], serde_json::json!(false));
                assert_eq!(payload["source_id"], serde_json::json!(handle.task_id));
                let prompt = events
                    .iter()
                    .find(|e| e.event_type == EventType::PromptSubmitted)
                    .expect("prompt_submitted");
                assert_eq!(
                    prompt.payload["prompt"],
                    serde_json::json!(orz_loop::immediate_delivery::IDLE_WAKE_PROMPT)
                );
            })
            .await;
    }

    /// `ORZ_TERMINAL_DECLARATION` 测试卫生（permission `YoloEnvGuard` 同式，
    /// 355 批引入）：捕获旧值、drop 时恢复。本文件测试按家规串行跑
    /// （`--test-threads=1`），env 是进程全局——并联调试时需自担 env 竞态。
    struct TerminalDeclarationEnvGuard {
        old: Option<std::ffi::OsString>,
    }

    impl TerminalDeclarationEnvGuard {
        fn capture() -> Self {
            Self {
                old: std::env::var_os("ORZ_TERMINAL_DECLARATION"),
            }
        }

        fn set(value: &str) -> Self {
            let guard = Self::capture();
            // SAFETY: test-only, single-threaded under the lock.
            unsafe {
                std::env::set_var("ORZ_TERMINAL_DECLARATION", value);
            }
            guard
        }

        fn cleared() -> Self {
            let guard = Self::capture();
            // SAFETY: test-only, single-threaded under the lock.
            unsafe {
                std::env::remove_var("ORZ_TERMINAL_DECLARATION");
            }
            guard
        }
    }

    impl Drop for TerminalDeclarationEnvGuard {
        fn drop(&mut self) {
            // SAFETY: test-only, single-threaded under the lock.
            unsafe {
                match &self.old {
                    Some(v) => std::env::set_var("ORZ_TERMINAL_DECLARATION", v),
                    None => std::env::remove_var("ORZ_TERMINAL_DECLARATION"),
                }
            }
        }
    }

    /// THIN-HARNESS-REDESIGN R2a 审查处理 (P3-1)：检索分区随快照 serde
    /// 往返（sidecar 持久化/恢复不丢全文与条目）；旧版快照（无该字段）
    /// 反序列化为 None——恢复时保持空分区而非报错。
    #[test]
    fn activation_snapshot_roundtrips_retrieval_partitions() {
        let internal = InternalRetSection {
            project_docs: vec!["design.md".to_string()],
            source_ledger: vec!["SRC-001 design.md".to_string()],
            response: Some("跨 run 的检索完成".to_string()),
            stamp: None,
        };
        let external = ExternalRetSection {
            web_sources: vec!["https://example.com/paper".to_string()],
            source_ledger: vec!["SRC-002 https://example.com/paper".to_string()],
            response: Some("跨 run 的网页检索完成".to_string()),
            stamp: None,
        };
        let mut snap = StoredActivationSnapshot::for_session("sess-p31");
        snap.internal_ret = Some(internal.clone());
        snap.external_ret = Some(external.clone());

        let json = serde_json::to_value(&snap).unwrap();
        let restored: StoredActivationSnapshot = serde_json::from_value(json).unwrap();
        assert_eq!(restored.internal_ret, Some(internal));
        assert_eq!(restored.external_ret, Some(external));

        // 旧版 sidecar（无分区字段）→ None，向后兼容。
        let legacy = serde_json::json!({
            "schema_version": "0.1.0-draft",
            "session_id": "sess-legacy",
            "retrieval_mode": "off",
            "bootstrap_transition_pending": false,
            "next_seq": {},
            "activations": [],
        });
        let legacy_snap: StoredActivationSnapshot = serde_json::from_value(legacy).unwrap();
        assert_eq!(legacy_snap.internal_ret, None);
        assert_eq!(legacy_snap.external_ret, None);
    }

    #[tokio::test]
    async fn session_new_registers_session() {
        let base = test_dir();

        let server = shadow_server();
        let result = server
            .handle_session_new(
                "test-session-1234",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();

        assert_eq!(result["session_id"], "test-session-1234");
        assert_eq!(result["status"], "created");

        let sessions = server.list_sessions();
        assert!(sessions.contains(&"test-session-1234".to_string()));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn session_prompt_produces_valid_journal_chain() {
        // `handle_session_prompt` builds the OrzHost + IP6 permission bridge
        // (manager actor runs via `spawn_local`) — everything inside a
        // LocalSet, matching the stdio server shape.
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();

                let server = shadow_server();
                server
                    .handle_session_new(
                        "test-session-prompt",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();

                let result = server
                    .handle_session_prompt("test-session-prompt", "hello world")
                    .await
                    .unwrap();

                assert_eq!(result["session_id"], "test-session-prompt");
                assert_eq!(result["status"], "completed");
                assert!(result["response"].as_str().unwrap().contains("已收到请求"));

                // The full ACP path (session/new → session/prompt) must produce a
                // continuous hash chain: preflight → started → prompt → output → finished.
                let runs_dir = base.join(".gsa").join("runs");
                let run_dirs: Vec<PathBuf> = std::fs::read_dir(&runs_dir)
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .collect();
                assert_eq!(run_dirs.len(), 1, "expected exactly one run journal");
                let events_path = run_dirs[0].join("events.jsonl");

                let replay = orz_assurance::replay_journal(&events_path, None, None, true);
                assert!(
                    replay.valid,
                    "ACP path journal invalid: {:?}",
                    replay.errors
                );
                // Full phase chain + §4.6: preflight + started +
                // prompt_submitted + tool_availability + model_output +
                // finished.
                // GAP-INQUIRY-SPLIT: no per-turn orientation event (fires
                // only on the session-level 7-round trigger).
                // THIN-HARNESS-REDESIGN R2a 审查处理 (2026-08-27): plan 门
                // 普适摘除——不再有 plan 轮（原 18 → 9，与无门轮次一致）。
                // 0ac S3①-b 收尾批（2026-09-15）：9 → 11——已提交批带入的
                // 三件合法事件（检索族探针 / `request_header_change` 请求头
                // 指纹 / `host_resource_snapshot` 资源档位快照）。
                // 0bi ⑩（ADR-0010 §14.76，2026-09-23）：answer 反例门收窄
                // ——纯文本短答（无工具轮、无未完成 plan）跳过门省一轮模型
                // 调用，`counterexample_gate` + 第二个 `model_output` 消失：
                // 11 → 9。实测序列：preflight / availability×2 / started /
                // prompt_submitted / header_change / model_output /
                // snapshot / finished。
                // 0.8.9 代窗口差分（146 批，0ce/0cf/0cg）：0bz S1 的逐轮
                // `face_fingerprint` 事件（2026-09-28 落码，晚于 0bi 对齐）
                // 入列 ⇒ 9 → 10；在 0.8.8 源冻结（2da7dba0，本批改动 stash
                // 对照）上同形失败＝漂移先于本批，本批仅对齐实现事实。
                // 0dh S2 随批对齐（298 批）：0df S2（287 批，`6e107c77`）的
                // `run_usage_metered` 终态前恰一条入列 ⇒ 10 → 11；在干净基线
                // （c678c21b，本批改动 stash 对照）上同形失败＝漂移先于本批
                // （287 批读数未含 orz-host lib），本批仅对齐实现事实。
                // 0dw S1 随批对齐（398 批）：逐调用 `model_call_usage` 每次
                // ModelResponse 到达恰一条入列 ⇒ 11 → 12（单模型轮）。
                assert_eq!(replay.event_count, 12);
                assert_eq!(replay.terminal_event.as_deref(), Some("run_finished"));

                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    /// 355 批（2026-10-25，353 审查处置）验收钉：交互会话（ACP＝Web/TUI
    /// 主车道）的终态声明随 `ORZ_TERMINAL_DECLARATION` 单源——**env unset
    /// （缺省 off）时，有执行事实的完整文本答复无条件交付**：零
    /// `[TERMINAL_NOTICE]`、零 nudge，`run_finished.terminal_nudged=false`、
    /// `terminal_source=text_without_terminal`。0dm 时代生产入口硬编码
    /// controller 位 true，同一形态会被扣留一轮（草稿入列＋催收＋逼轮）
    /// ——本钉即 353 §5.1"回合原子性"的回归闸门。
    #[tokio::test]
    async fn session_text_reply_delivers_without_terminal_notice_by_default() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let _env = TerminalDeclarationEnvGuard::cleared();
                let base = test_dir();
                let target = base.join("sample.txt");
                std::fs::write(&target, "wired file content").unwrap();

                let server = shadow_server_with_gateway(Arc::new(FakeProvider::new(vec![
                    // 工具轮提供执行事实（run_has_substance=true——缺省关
                    // 语义下唯一会被旧硬编码扣留的形态）。
                    ScriptedResponse::tool_calls(vec![ToolCall {
                        name: "read_file".to_string(),
                        arguments: serde_json::json!({ "target_file": target }),
                        call_id: "call-read-1".to_string(),
                    }]),
                    // 开局问询回答轮（0x S1 软门消费）。
                    ScriptedResponse::text("已收到问询。"),
                    // 终答候选：完整正文、不带 [RUN_END]——必须无条件交付。
                    ScriptedResponse::text("完整正文答复：文件已读取。"),
                ])));
                server
                    .handle_session_new(
                        "sess-term-default",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();

                let result = server
                    .handle_session_prompt("sess-term-default", "读取 sample.txt")
                    .await
                    .unwrap();
                assert_eq!(result["status"], "completed");
                assert!(
                    result["response"]
                        .as_str()
                        .unwrap()
                        .contains("完整正文答复"),
                    "完整文本答复必须无条件交付: {result}"
                );

                let events = run_events(&base);
                let finished = events
                    .iter()
                    .find(|e| e.event_type == orz_assurance::EventType::RunFinished)
                    .expect("run_finished");
                assert_eq!(
                    finished.payload["terminal_nudged"],
                    serde_json::json!(false),
                    "缺省 off 不得催收: {:?}",
                    finished.payload
                );
                assert_eq!(
                    finished.payload["terminal_nudge_count"],
                    serde_json::json!(0)
                );
                assert_eq!(
                    finished.payload["terminal_source"],
                    serde_json::json!("text_without_terminal")
                );
                assert!(
                    events
                        .iter()
                        .all(|e| e.event_type != orz_assurance::EventType::GateDecision
                            || e.payload.get("gate").and_then(|v| v.as_str())
                                != Some("terminal_declaration")),
                    "不得出现 terminal_declaration GateDecision（nudge 已退役于此车道）: {events:?}"
                );

                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    /// 355 批验收钉（env 面）：`ORZ_TERMINAL_DECLARATION=required` 显式
    /// 开启后，同一形态（有执行事实、文本候选不带 [RUN_END]）回到 nudge
    /// 路径——草稿入列＋`[TERMINAL_NOTICE]` 一次，第二次候选 fail-open
    /// 接受并如实落账 `terminal_nudged=true`。机器可读终态车道由 env
    /// 显式开启（353 §5.2），强制面只在这类车道存活。
    #[tokio::test]
    async fn session_text_reply_nudges_when_terminal_declaration_required_by_env() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let _env = TerminalDeclarationEnvGuard::set("required");
                let base = test_dir();
                let target = base.join("sample.txt");
                std::fs::write(&target, "wired file content").unwrap();

                let server = shadow_server_with_gateway(Arc::new(FakeProvider::new(vec![
                    ScriptedResponse::tool_calls(vec![ToolCall {
                        name: "read_file".to_string(),
                        arguments: serde_json::json!({ "target_file": target }),
                        call_id: "call-read-1".to_string(),
                    }]),
                    // 开局问询回答轮（0x S1 软门消费）。
                    ScriptedResponse::text("已收到问询。"),
                    // 终答候选（无声明）⇒ nudge（草稿入列＋TERMINAL_NOTICE）。
                    ScriptedResponse::text("完整正文答复：文件已读取。"),
                    // 无新动作的第二次候选 ⇒ fail-open 接受。
                    ScriptedResponse::text("完整正文答复：文件已读取。"),
                ])));
                server
                    .handle_session_new(
                        "sess-term-required",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();

                let result = server
                    .handle_session_prompt("sess-term-required", "读取 sample.txt")
                    .await
                    .unwrap();
                assert_eq!(result["status"], "completed");

                let events = run_events(&base);
                let finished = events
                    .iter()
                    .find(|e| e.event_type == orz_assurance::EventType::RunFinished)
                    .expect("run_finished");
                assert_eq!(finished.payload["terminal_nudged"], serde_json::json!(true));
                assert_eq!(
                    finished.payload["terminal_nudge_count"],
                    serde_json::json!(1)
                );
                assert_eq!(
                    finished.payload["terminal_source"],
                    serde_json::json!("text_without_terminal")
                );
                assert!(
                    events
                        .iter()
                        .any(|e| e.event_type == orz_assurance::EventType::GateDecision
                            && e.payload.get("gate").and_then(|v| v.as_str())
                                == Some("terminal_declaration")
                            && e.payload.get("decision").and_then(|v| v.as_str()) == Some("nudge")),
                    "required 车道必须 nudge: {events:?}"
                );

                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    #[tokio::test]
    async fn unknown_session_returns_error() {
        let server = shadow_server();
        let result = server.handle_session_prompt("nonexistent", "test").await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn second_prompt_continues_hash_chain() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();

                // Two scripted responses — one per prompt turn. 0bi ⑩
                // (2026-09-23): the counterexample gate is skipped for
                // text-only short answers (no tool rounds, no open plan),
                // so each prompt costs a single model round.
                let server = shadow_server_with_gateway(Arc::new(FakeProvider::new(vec![
                    ScriptedResponse::text("(fake) 第一轮终答。"),
                    ScriptedResponse::text("(fake) 第二轮终答。"),
                ])));
                server
                    .handle_session_new(
                        "test-session-two-prompts",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();

                let first = server
                    .handle_session_prompt("test-session-two-prompts", "hello")
                    .await
                    .unwrap();
                assert_eq!(first["status"], "completed");

                let second = server
                    .handle_session_prompt("test-session-two-prompts", "/btw world")
                    .await
                    .unwrap();
                assert_eq!(second["status"], "completed");
                // 0ea S2（411 批，B2）：idle `/btw <text>` 同代补充的可见收执
                // （user_notice；stdio 经 PromptResponse._meta 透传前端）。
                assert!(
                    second["user_notice"]
                        .as_str()
                        .is_some_and(|n| n.contains("同时代补充：已投递")),
                    "idle /btw must carry a visible receipt: {second}"
                );
                assert!(
                    first["user_notice"]
                        .as_str()
                        .is_none_or(|n| !n.contains("同时代补充")),
                    "plain prompt must not carry a supplement receipt: {first}"
                );

                // Each prompt is its own run journal — a journal is a single-run
                // hash chain with exactly one terminal event (2026-08-04 review P0).
                let runs_dir = base.join(".gsa").join("runs");
                let mut run_dirs: Vec<PathBuf> = std::fs::read_dir(&runs_dir)
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .collect();
                run_dirs.sort();
                assert_eq!(run_dirs.len(), 2, "one run journal per prompt");

                for dir in run_dirs.iter() {
                    let replay =
                        orz_assurance::replay_journal(&dir.join("events.jsonl"), None, None, true);
                    assert!(replay.valid, "run journal invalid: {:?}", replay.errors);
                    assert_eq!(replay.terminal_event.as_deref(), Some("run_finished"));
                }

                // 0ea S2（411 批，B2）：`/btw world` 同时代补充——次 run 的
                // 事件计数 12 → 13（`slash_command_received` 收执：原样
                // slash 命令），`prompt_submitted.prompt` 为剥前缀正文
                // "world"，`era_boundary` 不出现（不换时代）；收执先于提交。
                // 计数沿革（前批，逐位保持）：THIN-HARNESS-REDESIGN R2a 9 →
                // 0ac 11 → 0bi ⑩ 9 → 0bz 10 → 0dh 11 → 0dw 12 → 0ea S2：首 run
                // 12／次 run 13。
                let first_events = read_journal(&run_dirs[0].join("events.jsonl"));
                let second_events = read_journal(&run_dirs[1].join("events.jsonl"));
                assert_eq!(first_events.len(), 12, "plain prompt run event count");
                assert_eq!(second_events.len(), 13, "btw supplement run event count");
                assert!(
                    first_events
                        .iter()
                        .all(|e| e.event_type != EventType::SlashCommandReceived),
                    "plain prompt must not record slash_command_received"
                );
                let receipt = second_events
                    .iter()
                    .find(|e| e.event_type == EventType::SlashCommandReceived)
                    .expect("slash_command_received missing");
                assert_eq!(receipt.payload["command"], "btw");
                assert_eq!(receipt.payload["raw"], "/btw world");
                assert_eq!(receipt.payload["character_count"], 10);
                let prompt = second_events
                    .iter()
                    .find(|e| e.event_type == EventType::PromptSubmitted)
                    .expect("prompt_submitted missing");
                assert_eq!(prompt.payload["prompt"], "world");
                assert!(
                    second_events
                        .iter()
                        .all(|e| e.event_type != EventType::EraBoundary),
                    "/btw must not emit era_boundary"
                );
                let receipt_pos = second_events
                    .iter()
                    .position(|e| e.event_type == EventType::SlashCommandReceived)
                    .unwrap();
                let prompt_pos = second_events
                    .iter()
                    .position(|e| e.event_type == EventType::PromptSubmitted)
                    .unwrap();
                assert!(receipt_pos < prompt_pos, "receipt must precede submission");

                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    #[tokio::test]
    async fn close_session_releases_metadata() {
        let base = test_dir();

        let server = shadow_server();
        server
            .handle_session_new(
                "test-session-close",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        assert!(
            server
                .list_sessions()
                .contains(&"test-session-close".to_string())
        );

        assert!(server.close_session("test-session-close"));
        assert!(
            !server
                .list_sessions()
                .contains(&"test-session-close".to_string())
        );
        // Closing a nonexistent session reports false.
        assert!(!server.close_session("test-session-close"));

        // A closed session rejects new prompts.
        let result = server
            .handle_session_prompt("test-session-close", "hi")
            .await;
        assert!(result.is_err());

        let _ = std::fs::remove_dir_all(&base);
    }

    // ── 0dk S2（332）：会话生命周期验收（设计 §12 十条） ─────────────────

    #[tokio::test]
    async fn close_idle_releases_lease_and_removes_entry() {
        let base = test_dir();
        let server = shadow_server();
        let id = "sess-close-idle";
        server
            .handle_session_new(id, Some(base.clone()), crate::session::TrustPolicy::Skip)
            .await
            .unwrap();
        assert!(
            session_lease_held_elsewhere(&base, id),
            "the owning process must look like a lease holder to a second probe"
        );

        let out = server
            .handle_session_close(id, CloseReason::UserClose)
            .await
            .expect("close idle");
        assert!(out.closed && !out.already);
        assert_eq!(out.state, SessionState::Closed);
        assert!(!server.list_sessions().contains(&id.to_string()));
        assert!(
            !session_lease_held_elsewhere(&base, id),
            "lease must be released on close"
        );
        assert!(
            session_closed_marker_path(&base, id).is_file(),
            "closed state must be durable for the next process"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn close_is_idempotent() {
        let base = test_dir();
        let server = shadow_server();
        let id = "sess-close-twice";
        server
            .handle_session_new(id, Some(base.clone()), crate::session::TrustPolicy::Skip)
            .await
            .unwrap();
        server
            .handle_session_close(id, CloseReason::UserClose)
            .await
            .expect("first close");
        // 内存表已无该行，但 closed 标记仍在——第二次 close 必须报 already。
        let again = server
            .handle_session_close(id, CloseReason::UserClose)
            .await
            .expect("second close");
        assert!(again.closed && again.already);
        assert_eq!(again.state, SessionState::Closed);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn close_active_cancels_then_closes() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                let server = Arc::new(shadow_server_with_gateway(Arc::new(
                    FakeProvider::new(vec![ScriptedResponse::text("慢速回答。")])
                        .with_chunk_delay(std::time::Duration::from_millis(120)),
                )));
                server.set_gateway(dead_gateway());
                let id = "sess-close-active";
                server
                    .handle_session_new(id, Some(base.clone()), crate::session::TrustPolicy::Skip)
                    .await
                    .unwrap();

                let srv = server.clone();
                let prompt = tokio::task::spawn_local(async move {
                    srv.handle_session_prompt(id, "hello").await
                });
                tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                let out = server
                    .handle_session_close(id, CloseReason::UserClose)
                    .await
                    .expect("close active");
                assert!(out.closed && !out.already);
                assert!(
                    !server.list_sessions().contains(&id.to_string()),
                    "close must remove the session entry"
                );
                let result = prompt.await.unwrap();
                assert!(
                    matches!(result, Err(AcpError::AgentLoop(AgentLoopError::Cancelled))),
                    "the in-flight run must terminate as cancelled"
                );
                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    #[tokio::test]
    async fn close_times_out_returns_busy_and_keeps_active() {
        let base = test_dir();
        let server = shadow_server();
        let id = "sess-close-timeout";
        server
            .handle_session_new(id, Some(base.clone()), crate::session::TrustPolicy::Skip)
            .await
            .unwrap();
        // 模拟一个「cancel 不收敛」的在途 run：真实链路的 10s 上限无法在
        // 单测里等，这里直接放一个不会被消费的 Prompt token——close 必须
        // 在 60ms 后报 busy，且不得移除会话/标记。
        server
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                id.to_string(),
                RunInFlight::Prompt(tokio_util::sync::CancellationToken::new()),
            );

        let err = server
            .handle_session_close_with_timeout(
                id,
                CloseReason::UserClose,
                std::time::Duration::from_millis(60),
            )
            .await
            .expect_err("cancel does not converge within 60ms");
        assert!(matches!(err, crate::session_ops::SessionError::Busy { .. }));
        assert_eq!(err.code(), -32011);
        assert!(
            server.list_sessions().contains(&id.to_string()),
            "a timed-out close must not half-close the session"
        );
        assert!(
            server
                .runs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(id),
            "the run marker must survive the timeout"
        );
        assert!(
            !session_closed_marker_path(&base, id).is_file(),
            "busy must not write a closed marker"
        );

        // 收尾：run 终结后再 close 成功（证明 busy 可重试）。
        server
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id);
        let out = server
            .handle_session_close(id, CloseReason::UserClose)
            .await
            .expect("retry close");
        assert!(out.closed);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn prompt_after_delete_returns_not_found_without_materializing() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                let server = shadow_server();
                let id = "aaaa1111-2222-3333-4444-555566667777";
                let s8 = "aaaa1111";
                server
                    .handle_session_new(id, Some(base.clone()), crate::session::TrustPolicy::Skip)
                    .await
                    .unwrap();
                server
                    .handle_session_prompt(id, "删除前的问题")
                    .await
                    .unwrap();
                let sidecar = conversation_sidecar_path(&base, id);
                assert!(sidecar.is_file(), "a completed prompt writes the sidecar");

                delete_session_on_demand(&base, s8).await.expect("delete");
                assert!(!sidecar.is_file(), "delete removes the sidecar");
                assert!(session_tombstoned(&base, id), "delete writes a tombstone");

                let err = server
                    .handle_session_prompt(id, "删除后的问题")
                    .await
                    .expect_err("deleted session must not be prompted");
                assert!(matches!(err, AcpError::SessionNotFound(_)), "{err:?}");
                assert!(
                    !sidecar.is_file(),
                    "prompt must not rematerialize a deleted sidecar"
                );
                assert!(
                    !server.list_sessions().contains(&id.to_string()),
                    "the stale in-memory row must be discarded"
                );
                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    #[tokio::test]
    async fn delete_active_is_rejected() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                let server = Arc::new(shadow_server_with_gateway(Arc::new(
                    FakeProvider::new(vec![ScriptedResponse::text("运行中。")])
                        .with_chunk_delay(std::time::Duration::from_millis(300)),
                )));
                server.set_gateway(dead_gateway());
                let id = "bbbb2222-3333-4444-5555-666677778888";
                server
                    .handle_session_new(id, Some(base.clone()), crate::session::TrustPolicy::Skip)
                    .await
                    .unwrap();
                let srv = server.clone();
                let prompt = tokio::task::spawn_local(async move {
                    srv.handle_session_prompt(id, "hello").await
                });
                tokio::time::sleep(std::time::Duration::from_millis(30)).await;

                let err = server
                    .handle_session_delete(id)
                    .await
                    .expect_err("active delete");
                assert!(matches!(err, crate::session_ops::SessionError::Busy { .. }));
                assert_eq!(err.code(), -32011);
                assert!(
                    server.list_sessions().contains(&id.to_string()),
                    "a rejected delete must leave the session intact"
                );

                assert!(server.cancel_current_run(id));
                let _ = prompt.await.unwrap();
                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    #[tokio::test]
    async fn sessions_cap_evicts_lru_idle_only() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                let server = Arc::new(
                    shadow_server_with_gateway(Arc::new(
                        FakeProvider::new(vec![ScriptedResponse::text("占住运行。")])
                            .with_chunk_delay(std::time::Duration::from_millis(300)),
                    ))
                    .with_session_cap(2),
                );
                server.set_gateway(dead_gateway());
                let active = "sess-act-active";
                server
                    .handle_session_new(
                        active,
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                let srv = server.clone();
                let prompt = tokio::task::spawn_local(async move {
                    srv.handle_session_prompt(active, "hello").await
                });
                tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                // Active 会话是最旧的；若按纯 LRU 会先驱逐它——必须跳过。
                for id in ["sess-idb-b", "sess-idc-c"] {
                    server
                        .handle_session_new(
                            id,
                            Some(base.clone()),
                            crate::session::TrustPolicy::Skip,
                        )
                        .await
                        .unwrap();
                }
                let live = server.list_sessions();
                assert!(live.contains(&active.to_string()), "active must survive");
                assert!(live.contains(&"sess-idc-c".to_string()));
                assert!(
                    !live.contains(&"sess-idb-b".to_string()),
                    "the oldest idle session must be evicted, not the active one"
                );
                assert_eq!(live.len(), 2, "cap is enforced after insertion");
                assert!(
                    session_closed_marker_path(&base, "sess-idb-b").is_file(),
                    "evicted sessions keep a durable closed marker"
                );

                assert!(server.cancel_current_run(active));
                let _ = prompt.await.unwrap();
                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    #[tokio::test]
    async fn second_process_gets_lease_conflict() {
        let base = test_dir();
        let server = shadow_server();
        // 先把本 child 的归属根立起来（close 未知 id 时查 lease 需要根）。
        server
            .handle_session_new(
                "sess-lease-other",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        let id = "sess-lease-332";
        let _held = acquire_session_lease(&base, id).expect("second process lease");
        let err = server
            .handle_session_close(id, CloseReason::UserClose)
            .await
            .expect_err("another process holds the lease");
        assert!(matches!(
            err,
            crate::session_ops::SessionError::LeaseConflict { .. }
        ));
        assert_eq!(err.code(), -32013);
        assert_eq!(err.class(), "session");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn session_state_notification_emitted_on_transition() {
        let base = test_dir();
        let server = shadow_server();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<xai_acp_lib::AcpClientMessage>();
        server.set_gateway(xai_acp_lib::AcpAgentGatewaySender::new(tx));
        let id = "sess-state-note";
        server
            .handle_session_new(id, Some(base.clone()), crate::session::TrustPolicy::Skip)
            .await
            .unwrap();
        server
            .handle_session_close(id, CloseReason::Switch)
            .await
            .expect("close");

        // 334：转移通知覆盖 created → closing → closed（设计 §4 不变量 8）。
        let mut states = Vec::new();
        while states.last().map(String::as_str) != Some("closed") {
            let msg = rx.recv().await.expect("state notification");
            match msg {
                xai_acp_lib::AcpClientMessage::ExtNotification(args) => {
                    assert_eq!(args.request.method.as_ref(), "orz/session_state");
                    let params: serde_json::Value =
                        serde_json::from_str(args.request.params.get()).unwrap();
                    assert_eq!(params["sessionId"], id);
                    if params["state"] == "closed" {
                        assert_eq!(params["reason"], "switch");
                    }
                    states.push(params["state"].as_str().unwrap_or_default().to_string());
                }
                other => panic!("unexpected gateway message: {other:?}"),
            }
        }
        assert_eq!(
            states,
            vec![
                "created".to_string(),
                "closing".to_string(),
                "closed".to_string()
            ]
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 334（§3.3）：CLI 删除门——另一进程持 lease 时必须在任何文件操作前
    /// 拒绝（旧 `delete-session` 直接删，能删掉别的进程正在跑的会话）。
    #[tokio::test]
    async fn cli_delete_requires_lease() {
        let base = test_dir();
        let id = "dddd3333-4444-5555-6666-777788889999";
        let _held = acquire_session_lease(&base, id).expect("second process lease");
        let err = delete_session_checked(&base, "dddd3333")
            .await
            .expect_err("lease holder must block delete");
        assert!(err.contains("lease_conflict"), "{err}");
        assert!(
            !session_tombstoned(&base, id),
            "a refused delete must not write a tombstone"
        );
        drop(_held);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 334（§4.9）：另一进程删除后，本 child 内存里仍有旧行时 `load` 不得
    /// 早退报成功——墓碑优先。
    #[tokio::test]
    async fn load_after_out_of_process_tombstone_is_rejected() {
        let base = test_dir();
        let server = shadow_server();
        let id = "eeee4444-5555-6666-7777-888899990000";
        server
            .handle_session_new(id, Some(base.clone()), crate::session::TrustPolicy::Skip)
            .await
            .unwrap();
        write_session_tombstone(&base, id, "other_process").unwrap();
        let err = server
            .handle_session_load_with_options(
                id,
                base.clone(),
                crate::session::TrustPolicy::Skip,
                Default::default(),
                true,
            )
            .await
            .expect_err("tombstoned session must not load");
        assert!(matches!(err, AcpError::SessionNotFound(_)), "{err:?}");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 334（§4.9）：sweep 归卷的 archived 会话（包在、活区侧车无）必须能被
    /// `_orz/session_delete` 删掉——旧 `state_of` 只认 None→not_found。
    #[tokio::test]
    async fn delete_archived_session() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                let id = "ffff5555-6666-7777-8888-999900001111";
                let s8 = "ffff5555";
                {
                    let server = shadow_server();
                    server
                        .handle_session_new(
                            id,
                            Some(base.clone()),
                            crate::session::TrustPolicy::Skip,
                        )
                        .await
                        .unwrap();
                    server
                        .handle_session_prompt(id, "归档前的问题")
                        .await
                        .unwrap();
                    archive_session_on_demand(&base, s8)
                        .await
                        .expect("archive package");
                }
                // 模拟 0cy sweep：包保留、活区侧车移除（lease 随 server drop 释放）。
                std::fs::remove_file(conversation_sidecar_path(&base, id)).unwrap();
                let server = shadow_server();
                server
                    .handle_session_new(
                        "anchor002",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                let out = server
                    .handle_session_delete(id)
                    .await
                    .expect("delete archived");
                assert_eq!(out["deleted"], true, "{out}");
                assert!(
                    !on_demand_archives_dir(&base)
                        .join(format!("{s8}.json.gz"))
                        .exists(),
                    "archive package must be removed"
                );
                assert!(session_tombstoned(&base, id));
                assert!(
                    !session_prefix_owner_path(&base, id).exists(),
                    "s8 delete must remove the full-id owner claim"
                );
                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    /// 334（§4.3）：`closing` 必须是可查询状态，且 prompt 在 closing 窗口
    /// 被明确拒绝（不再等到 release 才报 busy）。
    #[tokio::test]
    async fn closing_state_is_observable_and_rejects_prompt() {
        let base = test_dir();
        let server = shadow_server();
        let id = "sess-closing-visible";
        server
            .handle_session_new(id, Some(base.clone()), crate::session::TrustPolicy::Skip)
            .await
            .unwrap();
        {
            let mut sessions = server
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions.get_mut(id).expect("session row").closing = true;
        }
        let state = server.handle_session_state(id).expect("state");
        assert_eq!(state.state, SessionState::Closing);
        assert!(!state.closed, "closing is not closed yet");

        let err = server
            .handle_session_prompt(id, "closing 期间的输入")
            .await
            .expect_err("prompt must be rejected while closing");
        assert!(
            matches!(
                err,
                AcpError::SessionLifecycle(crate::session_ops::SessionError::InvalidState { .. })
            ),
            "{err:?}"
        );
        // 清掉假 closing，避免影响 teardown。
        if let Some(session) = server
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(id)
        {
            session.closing = false;
        }
        let _ = server
            .handle_session_close(id, CloseReason::UserClose)
            .await;
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 334（§4.4）：prompt 的宿主错误经 stdio 适配器必须带四要素
    /// `data{code,class,hint,evidence}`，而不是裸 Internal error。
    #[tokio::test]
    async fn prompt_error_carries_four_elements_over_acp() {
        let base = test_dir();
        let server = Arc::new(shadow_server());
        let id = "abcd8888-9999-aaaa-bbbb-ccccddddeeee";
        let handler =
            StdioAgentHandler::with_trust_policy(server.clone(), crate::session::TrustPolicy::Skip);
        server
            .handle_session_new(id, Some(base.clone()), crate::session::TrustPolicy::Skip)
            .await
            .unwrap();
        server
            .handle_session_delete(id)
            .await
            .expect("delete through lifecycle owner");
        let err = handler
            .handle_request(acp::ClientRequest::PromptRequest(acp::PromptRequest::new(
                id,
                vec![acp::ContentBlock::Text(acp::TextContent::new("删除后"))],
            )))
            .await
            .expect_err("deleted prompt");
        assert_eq!(
            err.code,
            acp::ErrorCode::Other(-32010),
            "four-element lifecycle code"
        );
        let data = err.data.as_ref().expect("four-element data");
        assert_eq!(data["code"], "session_not_found");
        assert_eq!(data["class"], "session");
        assert!(!data["hint"].as_str().unwrap().is_empty());
        assert!(data["evidence"].as_str().unwrap().contains(id));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn unknown_private_method_returns_method_not_found() {
        let server = Arc::new(shadow_server());
        let handler = StdioAgentHandler::new(server);
        let params: std::sync::Arc<serde_json::value::RawValue> =
            std::sync::Arc::from(serde_json::value::to_raw_value(&serde_json::json!({})).unwrap());
        let request =
            acp::ClientRequest::ExtMethodRequest(acp::ExtRequest::new("orz/not_a_method", params));
        let err = handler
            .handle_request(request)
            .await
            .expect_err("unknown ext method");
        assert_eq!(err.code, acp::ErrorCode::MethodNotFound);
    }

    /// 线格式钉子：`_orz/session_close` 走 ExtRequest，参数 camelCase，
    /// 结果 `{sessionId,state,closed,already}`；重复调用 already=true。
    #[tokio::test]
    async fn session_close_ext_method_roundtrip() {
        let base = test_dir();
        let server = Arc::new(shadow_server());
        let handler = StdioAgentHandler::new(server.clone());
        let id = "sess-close-ext";
        server
            .handle_session_new(id, Some(base.clone()), crate::session::TrustPolicy::Skip)
            .await
            .unwrap();

        let call = |id: &'static str| {
            let params: std::sync::Arc<serde_json::value::RawValue> = std::sync::Arc::from(
                serde_json::value::to_raw_value(&serde_json::json!({
                    "sessionId": id,
                    "reason": "switch"
                }))
                .unwrap(),
            );
            acp::ClientRequest::ExtMethodRequest(acp::ExtRequest::new("orz/session_close", params))
        };
        let first = handler.handle_request(call(id)).await.expect("ext close");
        let acp::AgentResponse::ExtMethodResponse(raw) = first else {
            panic!("expected ext method response");
        };
        let value: serde_json::Value = serde_json::from_str(raw.0.get()).unwrap();
        assert_eq!(value["sessionId"], id);
        assert_eq!(value["state"], "closed");
        assert_eq!(value["closed"], true);
        assert_eq!(value["already"], false);

        let again = handler
            .handle_request(call(id))
            .await
            .expect("idempotent ext close");
        let acp::AgentResponse::ExtMethodResponse(raw) = again else {
            panic!("expected ext method response");
        };
        let value: serde_json::Value = serde_json::from_str(raw.0.get()).unwrap();
        assert_eq!(value["already"], true);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// P1-1（2026-09-09, S2-R P2）：run 前不再把默认 unavailable 句柄预存
    /// 进会话（审查发现：run 前存入 unavailable、run 收尾不回写真实句柄 →
    /// host drop 杀浏览器，下个 prompt 只能整体冷启动）。未启动浏览器的
    /// 两轮 prompt 后，会话 browser 保持 None（修复前 = Some(unavailable)）。
    #[tokio::test]
    async fn prompt_does_not_seed_unavailable_browser_handle() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                let server = shadow_server_with_gateway(Arc::new(FakeProvider::new(vec![
                    ScriptedResponse::text("(fake) 第一轮。"),
                    ScriptedResponse::text("(fake) 第一轮终答。"),
                    ScriptedResponse::text("(fake) 第二轮。"),
                    ScriptedResponse::text("(fake) 第二轮终答。"),
                ])));
                server
                    .handle_session_new(
                        "sess-browser-none",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                server
                    .handle_session_prompt("sess-browser-none", "第一问")
                    .await
                    .unwrap();
                {
                    let sessions = server
                        .sessions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let session = sessions.get("sess-browser-none").expect("session");
                    assert!(
                        session.browser.is_none(),
                        "no launch happened → no seeded default handle expected"
                    );
                }
                server
                    .handle_session_prompt("sess-browser-none", "第二问")
                    .await
                    .unwrap();
                {
                    let sessions = server
                        .sessions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let session = sessions.get("sess-browser-none").expect("session");
                    assert!(
                        session.browser.is_none(),
                        "still none after the second prompt"
                    );
                }
                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    /// P1-1（2026-09-09, S2-R P2）：`fold_back_browser` 的 ready 判定与覆盖
    /// 语义——ready 句柄覆盖；未启动/已死句柄不得覆盖先前 ready 句柄；无
    /// 句柄时保持 None。
    #[tokio::test]
    async fn fold_back_browser_only_overwrites_with_ready_handle() {
        let base = test_dir();
        let server = shadow_server();
        server
            .handle_session_new(
                "sess-fold-back",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();

        // not-ready live（未启动）+ 会话无句柄 → 保持 None（不预存 unavailable）。
        let unavailable: crate::local_browser::SharedBrowser = Arc::new(
            crate::local_browser::UnavailableBrowserSession::new("no browser".to_string()),
        );
        assert!(!unavailable.ready());
        AcpServer::fold_back_browser(&server.sessions, "sess-fold-back", unavailable);
        {
            let sessions = server
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions.get("sess-fold-back").expect("session");
            assert!(session.browser.is_none(), "unready handle must not seed");
        }

        // 先注入 ready 句柄 S。
        let ready: crate::local_browser::SharedBrowser =
            crate::local_browser::tests::ready_stub_browser();
        {
            let mut sessions = server
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions.get_mut("sess-fold-back").expect("session").browser = Some(ready.clone());
        }
        // not-ready live 不得覆盖先前 ready 句柄。
        let unavailable2: crate::local_browser::SharedBrowser = Arc::new(
            crate::local_browser::UnavailableBrowserSession::new("dead".to_string()),
        );
        AcpServer::fold_back_browser(&server.sessions, "sess-fold-back", unavailable2);
        {
            let sessions = server
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions.get("sess-fold-back").expect("session");
            assert!(
                Arc::ptr_eq(&ready, session.browser.as_ref().expect("ready handle")),
                "unready handle must not replace a ready one"
            );
        }
        // ready live 覆盖（换入新句柄后回写）。
        let live: crate::local_browser::SharedBrowser =
            crate::local_browser::tests::ready_stub_browser();
        AcpServer::fold_back_browser(&server.sessions, "sess-fold-back", live.clone());
        {
            let sessions = server
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions.get("sess-fold-back").expect("session");
            assert!(
                Arc::ptr_eq(&live, session.browser.as_ref().expect("live handle")),
                "ready live handle must be folded back"
            );
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// P1-1（2026-09-09, S2-R P2）：会话级浏览器句柄的机械生命周期——
    /// ready 句柄注入后跨两个 prompt 保持同一 Arc（run 收尾只在 ready 时
    /// 回写，host drop 只释放本 run 引用、不触发底层 drop）；close_session
    /// 恰好 shutdown 一次并释放最后一个 Arc。
    #[tokio::test]
    async fn browser_handle_survives_prompt_boundary_and_close_shuts_down_once() {
        use std::sync::atomic::AtomicUsize;

        struct CountingBrowser {
            shutdowns: Arc<AtomicUsize>,
            drops: Arc<AtomicUsize>,
        }

        impl Drop for CountingBrowser {
            fn drop(&mut self) {
                self.drops.fetch_add(1, Ordering::SeqCst);
            }
        }

        #[async_trait::async_trait]
        impl crate::local_browser::BrowserSession for CountingBrowser {
            async fn read_page(
                &self,
                _url: &str,
                _mode: crate::local_browser::ReadMode,
            ) -> Result<crate::local_browser::PageReadOutcome, crate::local_browser::CdpError>
            {
                Err(crate::local_browser::CdpError::Io(
                    "test stub: no read".to_string(),
                ))
            }

            async fn control(
                &self,
                _action: crate::local_browser::BrowserControlAction,
                _timeout: std::time::Duration,
            ) -> Result<crate::local_browser::BrowserControlOutcome, crate::local_browser::CdpError>
            {
                Err(crate::local_browser::CdpError::Io(
                    "test stub: no control".to_string(),
                ))
            }

            async fn download_or_read(
                &self,
                _url: &str,
                _download_dir: &std::path::Path,
            ) -> Result<crate::local_browser::BrowserDownloadOutcome, crate::local_browser::CdpError>
            {
                Err(crate::local_browser::CdpError::Io(
                    "test stub: no download".to_string(),
                ))
            }

            fn ready(&self) -> bool {
                true
            }

            async fn shutdown(&self) {
                self.shutdowns.fetch_add(1, Ordering::SeqCst);
            }
        }

        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                let shutdowns = Arc::new(AtomicUsize::new(0));
                let drops = Arc::new(AtomicUsize::new(0));
                let server = shadow_server_with_gateway(Arc::new(FakeProvider::new(vec![
                    ScriptedResponse::text("(fake) 第一轮。"),
                    ScriptedResponse::text("(fake) 第一轮终答。"),
                    ScriptedResponse::text("(fake) 第二轮。"),
                    ScriptedResponse::text("(fake) 第二轮终答。"),
                ])));
                server
                    .handle_session_new(
                        "sess-browser-lifecycle",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                let browser: crate::local_browser::SharedBrowser = Arc::new(CountingBrowser {
                    shutdowns: shutdowns.clone(),
                    drops: drops.clone(),
                });
                {
                    let mut sessions = server
                        .sessions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    sessions
                        .get_mut("sess-browser-lifecycle")
                        .expect("session")
                        .browser = Some(browser.clone());
                }

                server
                    .handle_session_prompt("sess-browser-lifecycle", "第一问")
                    .await
                    .unwrap();
                server
                    .handle_session_prompt("sess-browser-lifecycle", "第二问")
                    .await
                    .unwrap();

                // host 两轮 drop 后底层对象不得被释放（会话仍持同一 Arc）。
                assert_eq!(drops.load(Ordering::SeqCst), 0, "host drop must not kill");
                let same_handle = {
                    let sessions = server
                        .sessions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let session = sessions.get("sess-browser-lifecycle").expect("session");
                    session.browser.clone().expect("browser handle")
                };
                assert!(
                    Arc::ptr_eq(&browser, &same_handle),
                    "同一 ready 句柄跨 prompt 保持"
                );
                assert_eq!(shutdowns.load(Ordering::SeqCst), 0);

                // 释放测试自身持有的 Arc——close 后会话表移除应是最后一个引用。
                drop(same_handle);
                drop(browser);
                assert!(server.close_session("sess-browser-lifecycle"));
                // close_session 触发 detached shutdown——短暂等待任务落地。
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                assert_eq!(
                    shutdowns.load(Ordering::SeqCst),
                    1,
                    "close_session must shut down the lane exactly once"
                );
                assert_eq!(
                    drops.load(Ordering::SeqCst),
                    1,
                    "session removal drops the last Arc"
                );
                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    /// 0dh S2-R（2026-10-18，ADR-0010 §14.87）：会话级 terminal backend 的
    /// 生命周期钉——后台任务必须跨 per-prompt host 重建存活，且在
    /// `close_session` 时被确定性收殓。S2-R 前 terminal backend 住在
    /// host 里，actor 在 prompt 尾被 drop、其 `shutdown_all` 无差别杀光
    /// 后台任务——这是 finalize sweep 豁除覆盖不到的第二个 run 边界杀手
    /// （0dh S2 全面审查 P0 发现）；本钉是该缺口能拦住的那颗 e2e。
    #[tokio::test]
    async fn session_terminal_backend_survives_host_rebuild_and_close_teardown() {
        use orz_loop::gateway::fake::ScriptedResponse;
        use orz_tools::computer::types::TerminalBackend as _;
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                let server = shadow_server_with_gateway(Arc::new(FakeProvider::new(vec![
                    // Prompt 1, round 1: declare a long-running background task.
                    ScriptedResponse::tool_calls(vec![ToolCall {
                        name: "run_terminal_cmd".to_string(),
                        arguments: serde_json::json!({
                            "command": "sleep 6",
                            "description": "长跑测试任务",
                            "is_background": true,
                        }),
                        call_id: "call-bg-1".to_string(),
                    }]),
                    ScriptedResponse::text("后台任务已启动。"),
                    // 反例自查门（§4.6）：有执行事实时终答前加一轮。
                    ScriptedResponse::text("自查：任务已在后台运行。"),
                    // Prompt 2: a fresh host is built for this run; the task
                    // must still be alive after its teardown.
                    ScriptedResponse::text("第二轮结束。"),
                    ScriptedResponse::text("自查：第二轮无动作。"),
                ])));
                server
                    .handle_session_new(
                        "sess-bg-live",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                let backend = {
                    let sessions = server
                        .sessions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    sessions
                        .get("sess-bg-live")
                        .expect("session registered")
                        .terminal_backend
                        .clone()
                };
                server
                    .handle_session_prompt("sess-bg-live", "起一个后台任务")
                    .await
                    .unwrap();
                // P0 crux: prompt 1's host is already dropped here. Before
                // S2-R the actor's shutdown_all had killed the task by now.
                let tasks = backend.list_tasks().await;
                assert_eq!(
                    tasks.len(),
                    1,
                    "run 尾 host drop 后后台任务必须存活（S2-R 前此处恰死）"
                );
                assert!(tasks[0].exit_code.is_none(), "任务应仍在运行");
                // Second prompt — a fresh host on the same session backend.
                server
                    .handle_session_prompt("sess-bg-live", "随便聊聊")
                    .await
                    .unwrap();
                let tasks = backend.list_tasks().await;
                assert_eq!(tasks.len(), 1, "第二个 run 尾后任务仍须存活");
                // Session close = session domain end → actor cancel → reaped.
                assert!(server.close_session("sess-bg-live"));
                let mut reaped = false;
                for _ in 0..40 {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    if backend.list_tasks().await.is_empty() {
                        reaped = true;
                        break;
                    }
                }
                assert!(reaped, "close_session 必须收殓会话域后台任务");
                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    /// P2-13 B3（2026-09-03，ADR-0010 §14.52 / 设计 §11.3/§12 R3）：会话
    /// 存档 = 单一 gzip 包（对话 + 黑板 live 视图 + 元数据，纯打包零内容
    /// 变换）+ 专用 ARC run journal 的 `session_archive` v0.2 事件。
    #[tokio::test]
    async fn session_archive_single_gzip_package_and_event() {
        use std::io::Read;

        let base = test_dir();
        let session_id = "sess-arch-test-0001";
        let full = StoredConversation::full(
            session_id,
            vec![Message {
                role: Role::User,
                content: "任务".to_string(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                reasoning_content: None,
                round: None,
            }],
            &TemporalSessionSnapshot {
                round: 1,
                has_success: true,
                current_domain: orz_assurance::lif::Domain::Normal,
                entry_round: 1,
                spikes: Vec::new(),
                rli_shadow: None,
            },
            Some(1_700_000_000.0),
            &Blackboard::default(),
        );
        persist_conversation_sidecar(&base, &full).unwrap();

        archive_session_package(
            &base,
            session_id,
            3,
            crate::session::TrustPolicy::Skip,
            false,
            false,
            &[],
        )
        .await;

        let suffix: String = session_id.chars().take(8).collect();
        let gz_path = base
            .join(".gsa")
            .join("archives")
            .join(format!("{suffix}.json.gz"));
        assert!(
            gz_path.is_file(),
            "archive package missing: {}",
            gz_path.display()
        );
        let mut decoder = flate2::read::GzDecoder::new(
            std::fs::File::open(&gz_path).expect("archive package opens"),
        );
        let mut decoded = Vec::new();
        decoder
            .read_to_end(&mut decoded)
            .expect("archive package decodes");
        // 动态上下文滑块 S1（2026-09-15，设计 §3.5）：包内为信封结构，读取
        // 一律走 tolerant 解码（新信封 + 旧裸包都接受）。
        let (stored, keys) =
            decode_archive_package(&decoded).expect("archive package decodes (envelope)");
        assert_eq!(stored.session_id, session_id);
        assert_eq!(stored.messages.len(), 1);
        assert_eq!(stored.messages[0].content, "任务");
        // 三键互标段齐备（判据「存档一致性」：缺一即判存档不完整）。
        let keys = keys.expect("archive_keys present");
        assert_eq!(keys["window_rounds"]["axis"], "window");
        assert_eq!(
            keys["window_rounds"]["end"], 0,
            "本测试对话无工具声明轮 ⇒ 窗口轮跨度 end=0（不给伪值）"
        );
        assert_eq!(keys["lif"]["round_end"], 1, "LIF 轮跨度取 sidecar 快照");
        assert_eq!(keys["lif"]["domain"], "normal");
        assert_eq!(keys["lif"]["session_started_at"], 1_700_000_000.0);
        assert_eq!(
            keys["ledger"]["exists"], false,
            "本测试无外挂台账 ⇒ 确定性结构（不整段缺失）"
        );
        assert!(keys["ledger"]["first_seq"].is_null());
        assert!(keys["journal"]["runs"].is_array());
        assert!(keys["compaction"].is_array());
        assert!(
            keys["axis_note"].as_str().unwrap().contains("尾批"),
            "临时键必须显式标注尾批前的退化口径: {keys}"
        );

        // 「上次归档读数」水位（增量归档幂等锚点）在包写成功后落地。
        assert_eq!(
            last_archived_tokens(&base, session_id),
            Some(estimate_conversation_tokens(&stored)),
            "里程碑水位 = 本次归档的会话估算读数"
        );
        assert!(
            !incremental_archive_due(&base, session_id, &stored),
            "刚归档过 ⇒ 同一里程碑不得重复打包"
        );
        assert!(
            !incremental_archive_due(&base, "sess-arch-fresh-x", &stored),
            "小会话（<500K）永不触发增量归档"
        );

        // 专用 ARC run journal：run_preflight（bootstrap）→ session_archive
        // → run_finished。
        let journal_dir = base
            .join(".gsa")
            .join("runs")
            .join(format!("ARC-{suffix}-3"));
        let events = std::fs::read_to_string(journal_dir.join("events.jsonl"))
            .expect("ARC archive journal written");
        assert!(
            events.contains("\"event_type\":\"session_archive\""),
            "{events}"
        );
        assert!(
            events.contains("\"event_type\":\"run_finished\""),
            "{events}"
        );
        assert!(events.contains("\"status\":\"completed\""), "{events}");

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 动态上下文滑块 S1（2026-09-15，设计 §3.5 / DP-11）：① 旧裸包仍可
    /// tolerant 解码；② `archive_keys` 的三键由**真实文件**机械派生（台账
    /// `[seq]` 跨度、journal run+sequence、A 类压缩清单）；③ 增量归档里程碑
    /// 挂**实际上下文**刻度（≥500K 且比上次归档读数多 500K），单调幂等。
    #[tokio::test]
    async fn archive_keys_and_incremental_milestones_follow_the_design() {
        let base = test_dir();
        let session_id = "sess-keys-test-0002";
        let suffix: String = session_id.chars().take(8).collect();
        let snapshot = TemporalSessionSnapshot {
            round: 7,
            has_success: true,
            current_domain: orz_assurance::lif::Domain::Pressure,
            entry_round: 3,
            spikes: Vec::new(),
            rli_shadow: None,
        };
        let conversation = |chars: usize| {
            StoredConversation::full(
                session_id,
                vec![Message {
                    role: Role::User,
                    content: "z".repeat(chars),
                    tool_call_id: None,
                    tool_calls: Vec::new(),
                    reasoning_content: None,
                    round: None,
                }],
                &snapshot,
                Some(1_700_000_000.0),
                &Blackboard::default(),
            )
        };
        let small = conversation(10);

        // ① 旧包（裸 StoredConversation）兼容：tautan 解码返回无 keys。
        let legacy_bytes = serde_json::to_vec(&small).unwrap();
        let (decoded, keys) =
            decode_archive_package(&legacy_bytes).expect("legacy package decodes");
        assert_eq!(decoded.session_id, session_id);
        assert!(keys.is_none(), "旧包没有 archive_keys 段");

        // ② 真实文件派生（台账行 / run journal / 压缩存档清单）。
        let ledger_dir = base.join(".gsa").join("ledger");
        std::fs::create_dir_all(&ledger_dir).unwrap();
        std::fs::write(
            ledger_dir.join("current.md"),
            "[1] 轮次 1: read_file 目标=a.py 结果=sha256:x 最终回复=（无）\n\
             [2] 轮次 2: grep 目标=b.rs 结果=sha256:y 最终回复=ok\n",
        )
        .unwrap();
        let session_run = base
            .join(".gsa")
            .join("runs")
            .join(format!("RUN-{suffix}-0"));
        std::fs::create_dir_all(&session_run).unwrap();
        std::fs::write(
            session_run.join("events.jsonl"),
            "{\"sequence\":0,\"event_type\":\"run_started\"}\n\
             {\"sequence\":1,\"event_type\":\"run_finished\"}\n",
        )
        .unwrap();
        // 非本会话的 run 不得混入（run id 前缀是唯一会话键）。
        let other_run = base.join(".gsa").join("runs").join("RUN-othe0000-0");
        std::fs::create_dir_all(&other_run).unwrap();
        std::fs::write(other_run.join("events.jsonl"), "{\"sequence\":0}\n").unwrap();
        let compaction_dir = base.join(".gsa").join("compaction");
        std::fs::create_dir_all(&compaction_dir).unwrap();
        std::fs::write(compaction_dir.join("compaction-RUN-x-0001.md"), "# 摘要").unwrap();

        let keys = build_archive_keys(&base, session_id, Some(&small), &[]);
        assert_eq!(keys["ledger"]["exists"], true);
        assert_eq!(keys["ledger"]["first_seq"], 1);
        assert_eq!(keys["ledger"]["last_seq"], 2);
        assert_eq!(keys["ledger"]["rows"], 2);
        assert_eq!(
            keys["journal"]["runs"].as_array().unwrap().len(),
            1,
            "只纳入本会话 RUN-<session8>-* 的 run: {keys}"
        );
        assert_eq!(
            keys["journal"]["runs"][0]["run_id"],
            format!("RUN-{suffix}-0")
        );
        assert_eq!(keys["journal"]["runs"][0]["events"], 2);
        assert_eq!(keys["journal"]["runs"][0]["last_sequence"], 1);
        assert_eq!(keys["compaction"][0]["id"], "compaction-RUN-x-0001");
        assert_eq!(keys["lif"]["round_start"], 3);
        assert_eq!(keys["lif"]["round_end"], 7);
        assert_eq!(keys["lif"]["domain"], "pressure");

        // ③ 增量归档里程碑（实际上下文刻度，单调幂等）。
        let unarchived = "sess-milestone-x";
        assert!(
            !incremental_archive_due(&base, unarchived, &conversation(900_000)),
            "≈450K < 500K ⇒ 不触发"
        );
        let first = conversation(1_100_000); // ≈550K
        assert!(incremental_archive_due(&base, unarchived, &first));
        record_archived_tokens(&base, unarchived, estimate_conversation_tokens(&first));
        assert!(
            !incremental_archive_due(&base, unarchived, &first),
            "同一里程碑（水位未再跨 500K）不得重复打包"
        );
        assert!(
            incremental_archive_due(&base, unarchived, &conversation(2_200_000)),
            "跨下一个 500K 里程碑再归档一次"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 0ak（GAP-INCREMENTAL-ARCHIVE-HEADLESS，2026-09-16 用户裁决采 B）钉子：
    /// 无头一次性 run 收尾归档端到端——跨 500K 里程碑产出「对话侧车 ＋
    /// 三键包 ＋ ARC 审计 journal（incremental 标记）＋ 里程碑水位」，且
    /// 三键 journal 键**显式纳入无头 run**（`RUN-CLI-{ts}` 不匹配
    /// `RUN-{session8}-` 前缀，靠 `explicit_runs` 注入；缺失即三键不齐）。
    #[tokio::test]
    async fn headless_run_archive_produces_three_key_package_with_explicit_run() {
        use std::io::Read;

        let base = test_dir();
        let ts = "6aa999d6";
        // 会话身份口径：`{ts}-cli` ⇒ session8 = ts，与 `RUN-CLI-{ts}` 一眼互认。
        let session_id = format!("{ts}-cli");
        let run_id = format!("RUN-CLI-{ts}");
        let full = StoredConversation::full(
            &session_id,
            // 1.1M chars ⇒ 估算 ≈550K ≥ 500K（判据同尺）。
            vec![Message {
                role: Role::User,
                content: "z".repeat(1_100_000),
                tool_call_id: None,
                tool_calls: Vec::new(),
                reasoning_content: None,
                round: None,
            }],
            &TemporalSessionSnapshot {
                round: 9,
                has_success: true,
                current_domain: orz_assurance::lif::Domain::Normal,
                entry_round: 1,
                spikes: Vec::new(),
                rli_shadow: None,
            },
            Some(1_700_000_000.0),
            &Blackboard::default(),
        );

        // 无头 run 的 journal（生产中归档时点必已 shutdown 落盘；缺失的
        // run 与前缀扫描同纪律——静默跳过，不编造键值）。
        let run_dir = base.join(".gsa").join("runs").join(&run_id);
        std::fs::create_dir_all(&run_dir).unwrap();
        std::fs::write(
            run_dir.join("events.jsonl"),
            "{\"sequence\":0,\"event_type\":\"run_started\"}\n\
             {\"sequence\":1,\"event_type\":\"run_finished\"}\n",
        )
        .unwrap();

        let result = headless_session_archive(
            &base,
            &session_id,
            &run_id,
            full.messages.clone(),
            full.lif.as_ref().expect("lif snapshot"),
            full.session_started_at,
            full.blackboard.as_ref().expect("blackboard"),
            vec!["500k".to_string()],
            crate::session::TrustPolicy::Skip,
        )
        .await;

        assert!(result.archived, "跨里程碑 ⇒ 归档落盘: {result:?}");
        assert!(result.sidecar_written);
        let tokens = result.conversation_tokens.expect("token estimate");
        assert!(tokens >= 500_000, "估算读数须与判据同尺: {tokens}");

        // 侧车（归档源）与包（三键信封）都在。
        let sidecar = base
            .join(".gsa")
            .join("conversations")
            .join(format!("{ts}.json"));
        assert!(sidecar.is_file(), "sidecar missing: {}", sidecar.display());
        let gz_path = result.archive_path.expect("archive path");
        assert!(gz_path.is_file(), "archive missing: {}", gz_path.display());
        let mut decoder = flate2::read::GzDecoder::new(std::fs::File::open(&gz_path).unwrap());
        let mut decoded = Vec::new();
        decoder.read_to_end(&mut decoded).unwrap();
        let (stored, keys) = decode_archive_package(&decoded).expect("envelope decodes");
        assert_eq!(stored.session_id, session_id);
        assert_eq!(
            stored.context_scale_notified,
            vec!["500k".to_string()],
            "v7 水位随侧车同源落盘"
        );
        let keys = keys.expect("archive_keys present");
        let runs = keys["journal"]["runs"].as_array().expect("runs array");
        assert!(
            runs.iter().any(|r| r["run_id"] == run_id),
            "三键 journal 键必须显式纳入无头 run（前缀扫描不中）: {keys}"
        );
        assert_eq!(keys["lif"]["round_end"], 9);

        // ARC 审计 journal：incremental 里程碑归档（一次性 run = 单 prompt）。
        let arc_journal = base
            .join(".gsa")
            .join("runs")
            .join(format!("ARC-{ts}-1"))
            .join("events.jsonl");
        let events = std::fs::read_to_string(&arc_journal).expect("ARC journal written");
        assert!(
            events.contains("\"event_type\":\"session_archive\""),
            "{events}"
        );
        assert!(events.contains("\"incremental\":true"), "{events}");

        // 里程碑水位落地（幂等锚点）。
        assert!(last_archived_tokens(&base, &session_id).is_some());

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 0ak 钉子：阈值下（<500K）无头收尾**零产物**——不落侧车、不打包、
    /// 无 ARC journal、无水位文件。
    #[tokio::test]
    async fn headless_run_archive_below_threshold_writes_nothing() {
        let base = test_dir();
        let session_id = "0000abcd-cli";
        let result = headless_session_archive(
            &base,
            session_id,
            "RUN-CLI-0000abcd",
            vec![Message {
                role: Role::User,
                content: "短任务".to_string(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                reasoning_content: None,
                round: None,
            }],
            &TemporalSessionSnapshot {
                round: 1,
                has_success: true,
                current_domain: orz_assurance::lif::Domain::Normal,
                entry_round: 1,
                spikes: Vec::new(),
                rli_shadow: None,
            },
            Some(1_700_000_000.0),
            &Blackboard::default(),
            Vec::new(),
            crate::session::TrustPolicy::Skip,
        )
        .await;

        assert!(!result.archived);
        assert!(!result.sidecar_written);
        assert!(result.archive_path.is_none());
        assert!(result.conversation_tokens.is_none());
        assert!(
            !base.join(".gsa").join("archives").exists(),
            "阈值下不得产生 archives 产物"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 0br S3 钉子（Web「归档活跃会话」动作）：按需归档复用同一打包原语
    /// ——包落盘＋ARC journal 事件＋里程碑水位一次到位；无侧车/空会话
    /// 如实报错不静默。
    #[tokio::test]
    async fn archive_on_demand_reuses_the_close_archive_primitive() {
        let base = test_dir();
        let session_id = "6ab7dem0-cli";
        let snapshot = TemporalSessionSnapshot {
            round: 4,
            has_success: true,
            current_domain: orz_assurance::lif::Domain::Normal,
            entry_round: 1,
            spikes: Vec::new(),
            rli_shadow: None,
        };
        let conversation = StoredConversation::full(
            session_id,
            vec![Message {
                role: Role::User,
                content: "问题正文".to_string(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                reasoning_content: None,
                round: None,
            }],
            &snapshot,
            Some(1_700_000_000.0),
            &Blackboard::default(),
        );
        let sidecar_dir = base.join(".gsa").join("conversations");
        std::fs::create_dir_all(&sidecar_dir).unwrap();
        std::fs::write(
            sidecar_dir.join("6ab7dem0.json"),
            serde_json::to_vec(&conversation).unwrap(),
        )
        .unwrap();

        let report = archive_session_on_demand(&base, "6ab7dem0")
            .await
            .expect("archives");
        assert!(report.contains("6ab7dem0.json.gz"), "{report}");
        assert!(report.contains("tokens="), "{report}");
        let gz = base.join(".gsa").join("archives").join("6ab7dem0.json.gz");
        assert!(gz.is_file());
        // ARC 审计 journal（增量标记不得出现——按需归档是关闭同口径）。
        let events = std::fs::read_to_string(base.join(".gsa/runs/ARC-6ab7dem0-1/events.jsonl"))
            .expect("ARC journal");
        assert!(
            events.contains("\"event_type\":\"session_archive\""),
            "{events}"
        );
        assert!(!events.contains("incremental"), "{events}");
        // 水位随包落盘（后续里程碑判定的锚点）。
        assert!(last_archived_tokens(&base, session_id).is_some());

        // 幂等：第二次按需归档再次打包成功（覆盖写，水位只进不退）。
        archive_session_on_demand(&base, "6ab7dem0")
            .await
            .expect("re-archives");

        // 无侧车会话 ⇒ 显式错误。
        let err = archive_session_on_demand(&base, "0000dead")
            .await
            .unwrap_err();
        assert!(err.contains("无侧车"), "{err}");

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 0br S3 批六钉子（第七用户令「回档/删除」）：回档只移除归档包＋
    /// 水位、数据全保留；删除清空会话名下全部数据且不越界伤及邻近会话；
    /// 非严格 8 位小写十六进制一律拒绝。
    #[tokio::test]
    async fn unarchive_and_delete_session_on_demand_scope_and_gates() {
        let base = test_dir();
        let s8 = "6ab7de01";
        // 布景：包＋水位＋侧车＋三种会话名 run＋一个近似前缀的邻居会话。
        let archives = base.join(".gsa").join("archives");
        std::fs::create_dir_all(&archives).unwrap();
        // 0cy：回档前会读包做按需恢复——fixture 用真实 gzip 信封（v0.2 旧
        // 格式，读取侧兼容）；「不可读包拒绝移除」的钉子见 hygiene 面。
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(
            &mut enc,
            br#"{"schema":"session-archive-package-v0.2","conversation":null,"archive_keys":{}}"#,
        )
        .unwrap();
        std::fs::write(
            archives.join(format!("{s8}.json.gz")),
            enc.finish().unwrap(),
        )
        .unwrap();
        std::fs::write(archives.join(format!("{s8}.milestones.json")), b"{}").unwrap();
        let sidecars = base.join(".gsa").join("conversations");
        std::fs::create_dir_all(&sidecars).unwrap();
        std::fs::write(sidecars.join(format!("{s8}.json")), b"{}").unwrap();
        let runs = base.join(".gsa").join("runs");
        for id in [
            format!("RUN-{s8}-1"),
            format!("ARC-{s8}-1"),
            format!("RUN-CLI-{s8}"),
            // 近似前缀邻居：删除 {s8} 不得波及（前缀差一位即不匹配）。
            "RUN-6ab7de011-9".to_string(),
            "ARC-6ab7de011-1".to_string(),
            "RUN-CLI-6ab7de011".to_string(),
        ] {
            std::fs::create_dir_all(runs.join(&id)).unwrap();
            std::fs::write(runs.join(&id).join("events.jsonl"), "{}\n").unwrap();
        }

        // 回档：包＋水位移除，侧车/运行全保留。
        let msg = unarchive_session_on_demand(&base, s8)
            .await
            .expect("unarchive");
        assert!(msg.contains("回活跃组"), "{msg}");
        assert!(!archives.join(format!("{s8}.json.gz")).exists());
        assert!(!archives.join(format!("{s8}.milestones.json")).exists());
        assert!(sidecars.join(format!("{s8}.json")).is_file());
        assert!(runs.join(format!("RUN-{s8}-1")).is_dir());

        // 再回档 ⇒ 包缺失显式报错（与桥 404 同口径）。
        let err = unarchive_session_on_demand(&base, s8).await.unwrap_err();
        assert!(err.contains("不存在"), "{err}");

        // 删除：会话名下全部数据清空，邻居会话原样。
        let msg = delete_session_on_demand(&base, s8).await.expect("delete");
        assert!(msg.contains("彻底删除"), "{msg}");
        assert!(!sidecars.join(format!("{s8}.json")).exists());
        assert!(!runs.join(format!("RUN-{s8}-1")).exists());
        assert!(!runs.join(format!("ARC-{s8}-1")).exists());
        assert!(!runs.join(format!("RUN-CLI-{s8}")).exists());
        assert!(
            runs.join("RUN-6ab7de011-9").is_dir(),
            "近似前缀邻居不得被误删"
        );
        assert!(runs.join("ARC-6ab7de011-1").is_dir());
        assert!(runs.join("RUN-CLI-6ab7de011").is_dir());

        // 已删空再删除 ⇒ 无数据可删。
        let err = delete_session_on_demand(&base, s8).await.unwrap_err();
        assert!(err.contains("无数据可删除"), "{err}");

        // 会话段门：严格 8 位小写十六进制，其余形态拒绝且不触文件系统。
        for bad in [
            "6ab7de0",
            "6ab7de011",
            "6AB7DE01",
            "6ab7dem0",
            "../evil",
            "",
        ] {
            assert!(
                unarchive_session_on_demand(&base, bad).await.is_err(),
                "{bad}"
            );
            assert!(delete_session_on_demand(&base, bad).await.is_err(), "{bad}");
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 0br S3 批三钉子：无侧车会话（§14.68 未跨里程碑的无头 `-p` run）
    /// 经 journal 重构归档——prompt/输出事实成包、`reconstructed_from_journal`
    /// 标记在位、三键段显式纳入无头 run。
    #[tokio::test]
    async fn archive_on_demand_reconstructs_sidecarless_sessions_from_journal() {
        use std::io::Write as _;
        let base = test_dir();
        let session8 = "6aabf5eb";
        let run_dir = base
            .join(".gsa")
            .join("runs")
            .join(format!("RUN-CLI-{session8}"));
        std::fs::create_dir_all(&run_dir).unwrap();
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(true)
            .open(run_dir.join("events.jsonl"))
            .unwrap();
        let event = |seq: u64, ty: &str, payload: serde_json::Value| {
            serde_json::json!({
                "schema_version": "0.2.0-draft",
                "run_id": format!("RUN-CLI-{session8}"),
                "sequence": seq,
                "timestamp": "2026-09-17T14:15:08.303424100+00:00",
                "event_type": ty,
                "payload": payload,
            })
        };
        for ev in [
            event(0, "run_preflight", serde_json::json!({})),
            event(
                1,
                "prompt_submitted",
                serde_json::json!({"prompt": "处理摩擦项", "character_count": 6}),
            ),
            event(
                2,
                "model_output",
                serde_json::json!({"text": null, "tool_calls": [
                    {"name": "read_file", "arguments": {"target_file": "a.md"}, "call_id": "c1"}
                ]}),
            ),
            event(
                3,
                "model_output",
                serde_json::json!({"text": "完成报告", "tool_calls": []}),
            ),
            event(
                4,
                "mechanical_audit_update",
                serde_json::json!({
                    "kind": "context_scale",
                    "payload": {
                        "key": "context_scale:192k",
                        "round": 1,
                        "summary": "milestone_tokens=192000",
                        "anomaly": null
                    }
                }),
            ),
            event(
                5,
                "run_finished",
                serde_json::json!({"status": "completed"}),
            ),
        ] {
            writeln!(f, "{ev}").unwrap();
        }
        drop(f);

        let report = archive_session_on_demand(&base, session8)
            .await
            .expect("reconstructed archive");
        assert!(report.contains("journal 重构"), "{report}");
        let gz = base
            .join(".gsa")
            .join("archives")
            .join(format!("{session8}.json.gz"));
        assert!(gz.is_file());
        let mut decoder = flate2::read::GzDecoder::new(std::fs::File::open(&gz).unwrap());
        let mut decoded = Vec::new();
        std::io::Read::read_to_end(&mut decoder, &mut decoded).unwrap();
        let envelope: serde_json::Value = serde_json::from_slice(&decoded).unwrap();
        assert_eq!(envelope["schema"], "session-archive-package-v0.3");
        let conversation = envelope["conversation"].as_object().unwrap();
        assert_eq!(
            conversation
                .get("reconstructed_from_journal")
                .and_then(|v| v.as_bool()),
            Some(true),
            "重构标记必须在包内"
        );
        let messages = conversation["messages"].as_array().unwrap();
        assert_eq!(
            messages.len(),
            2,
            "用户＋正文助手；无工具结果正文的 tool_calls 声明不得重放"
        );
        assert_eq!(messages[0]["role"], "user");
        assert_eq!(messages[0]["content"], "处理摩擦项");
        assert_eq!(messages[1]["role"], "assistant");
        assert_eq!(messages[1]["content"], "完成报告");
        assert!(
            conversation["messages"]
                .as_array()
                .unwrap()
                .iter()
                .all(|m| m["tool_calls"]
                    .as_array()
                    .is_none_or(|calls| calls.is_empty())),
            "重构对话不得含孤立 tool_calls"
        );
        assert_eq!(
            conversation["context_scale_notified"],
            serde_json::json!(["192k"]),
            "成功 run 的机械审查水位随重构恢复，避免恢复后同档重发"
        );
        // 三键段 journal 键显式纳入无头 run（前缀扫描不中）。
        let runs = envelope["archive_keys"]["journal"]["runs"]
            .as_array()
            .unwrap();
        assert!(
            runs.iter()
                .any(|r| r["run_id"] == format!("RUN-CLI-{session8}")),
            "{runs:?}"
        );

        // 零对话事实 ⇒ 如实报错。
        let err = archive_session_on_demand(&base, "ffffffff")
            .await
            .unwrap_err();
        assert!(err.contains("无可重构"), "{err}");

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 恢复修复钉子：重构按 run 末尾序号**数值**排序，不能按字符串序
    /// （`-10` 会排到 `-2` 前，十轮以上会话时间乱序）。
    #[tokio::test]
    async fn archive_reconstruction_orders_run_ordinals_numerically() {
        use std::io::Write as _;
        let base = test_dir();
        let session8 = "6aabf5ec";
        let runs = base.join(".gsa").join("runs");
        for (ordinal, prompt, answer) in [(2u64, "第二问", "第二答"), (10, "第十问", "第十答")]
        {
            let run_dir = runs.join(format!("RUN-{session8}-{ordinal}"));
            std::fs::create_dir_all(&run_dir).unwrap();
            let event = |seq: u64, ty: &str, payload: serde_json::Value| {
                serde_json::json!({
                    "schema_version": "0.2.0-draft",
                    "run_id": format!("RUN-{session8}-{ordinal}"),
                    "sequence": seq,
                    "timestamp": "2026-10-21T09:00:00.000000000+00:00",
                    "event_type": ty,
                    "payload": payload,
                })
            };
            let mut file = std::fs::File::create(run_dir.join("events.jsonl")).unwrap();
            for ev in [
                event(
                    0,
                    "prompt_submitted",
                    serde_json::json!({"prompt": prompt, "character_count": prompt.len()}),
                ),
                event(
                    1,
                    "model_output",
                    serde_json::json!({"text": answer, "tool_calls": []}),
                ),
                event(
                    2,
                    "run_finished",
                    serde_json::json!({"status": "completed"}),
                ),
            ] {
                writeln!(file, "{ev}").unwrap();
            }
        }

        archive_session_on_demand(&base, session8)
            .await
            .expect("reconstructed archive");
        let gz = base
            .join(".gsa")
            .join("archives")
            .join(format!("{session8}.json.gz"));
        let mut decoder = flate2::read::GzDecoder::new(std::fs::File::open(&gz).unwrap());
        let mut decoded = Vec::new();
        std::io::Read::read_to_end(&mut decoder, &mut decoded).unwrap();
        let envelope: serde_json::Value = serde_json::from_slice(&decoded).unwrap();
        let contents: Vec<&str> = envelope["conversation"]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["content"].as_str().unwrap())
            .collect();
        assert_eq!(
            contents,
            vec!["第二问", "第二答", "第十问", "第十答"],
            "run 必须按序号数值序拼接"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 恢复修复钉子：重构只收成功 run；最后一个失败 run 只保留用户输入
    /// （不把失败 run 的中间输出混进成功历史，也不丢用户最后一次请求）。
    #[test]
    fn reconstruction_keeps_success_runs_and_trailing_failed_prompt() {
        use std::io::Write as _;
        let base = test_dir();
        let session8 = "6aabf5ed";
        let runs = base.join(".gsa").join("runs");
        let write_run = |ordinal: u64, prompt: &str, answer: Option<&str>| {
            let run_dir = runs.join(format!("RUN-{session8}-{ordinal}"));
            std::fs::create_dir_all(&run_dir).unwrap();
            let event = |seq: u64, ty: &str, payload: serde_json::Value| {
                serde_json::json!({
                    "schema_version": "0.2.0-draft",
                    "run_id": format!("RUN-{session8}-{ordinal}"),
                    "sequence": seq,
                    "timestamp": "2026-10-21T09:00:00.000000000+00:00",
                    "event_type": ty,
                    "payload": payload,
                })
            };
            let mut file = std::fs::File::create(run_dir.join("events.jsonl")).unwrap();
            let mut seq = 0u64;
            let mut push = |ty: &str, payload: serde_json::Value| {
                writeln!(file, "{}", event(seq, ty, payload)).unwrap();
                seq += 1;
            };
            push(
                "prompt_submitted",
                serde_json::json!({"prompt": prompt, "character_count": prompt.len()}),
            );
            if let Some(answer) = answer {
                push(
                    "model_output",
                    serde_json::json!({"text": answer, "tool_calls": []}),
                );
            }
            if ordinal == 0 {
                push("run_finished", serde_json::json!({"status": "completed"}));
            }
        };
        write_run(0, "第一问", Some("第一答"));
        write_run(1, "第一问", Some("失败中间输出"));
        write_run(2, "最后一问", Some("未完成输出"));

        let (conversation, _) = reconstruct_conversation_from_journal(&base, session8)
            .expect("successful run reconstructs");
        let contents: Vec<&str> = conversation
            .messages
            .iter()
            .map(|message| message.content.as_str())
            .collect();
        assert_eq!(
            contents,
            vec!["第一问", "第一答", "最后一问"],
            "成功 run 全收；失败 run 的重复问与中间输出丢弃；最后失败 run 保留用户输入"
        );
        assert_eq!(
            conversation.lif.expect("lif").round,
            1,
            "LIF 轮数只计成功 run 的模型轮"
        );
        assert!(journal_covers_session(&base, session8), "0,1,2 连续覆盖");
        std::fs::remove_dir_all(runs.join(format!("RUN-{session8}-1"))).unwrap();
        assert!(
            !journal_covers_session(&base, session8),
            "中间缺 run 1 时不得用残缺 journal 覆盖侧车"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 0dd N1 钉（2026-10-16，设计 docs/SESSION_LIFECYCLE_USER_SOVEREIGNTY_DESIGN_2026-10-16.md
    /// §7）：交互车道 run 尾零归档——续作跨 500K 里程碑（旧 DP-11④ 判据
    /// 必真：无水位 ⇒ due）的成功 run 后，零 `session_archive` 产物、
    /// 零 ARC 审计 journal、里程碑水位不动；侧车照常落盘（零数据丢失面）。
    /// 回归即失败＝run 尾归档被重新引入。
    #[tokio::test]
    async fn run_tail_performs_no_archive_even_across_milestone() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                // ≈1.09M 字符互异词元长答 ⇒ 侧车估算 chars/2 ≈ 544K ≥ 500K
                //（余量 ~9%，字符数定长故前提确定性成立；互异词元避开输出
                // 重复守卫，大分块避免流式碎 chunk 拖慢）。
                let long_answer = (0..150_000).map(|i| format!("w{i} ")).collect::<String>();
                let fake = Arc::new(
                    FakeProvider::new(vec![ScriptedResponse::text(long_answer)])
                        .with_chunk_size(200_000),
                );
                let server = shadow_server_with_gateway(fake);
                server
                    .handle_session_new(
                        "sess-n1run",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                let r = server
                    .handle_session_prompt("sess-n1run", "写一份长文")
                    .await
                    .unwrap();
                assert_eq!(r["status"], "completed");
                // 后台归档任务（若被重新引入）的落地窗。
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;

                let archives = base.join(".gsa").join("archives");
                let pkg = archives.join("sess-n1r.json.gz");
                assert!(!pkg.exists(), "run 尾不得自动归档（0dd）：发现 {pkg:?}");
                assert!(
                    !archives.join("sess-n1r.milestones.json").exists(),
                    "里程碑水位不得被交互车道推进"
                );
                let arc_runs = std::fs::read_dir(base.join(".gsa").join("runs"))
                    .map(|entries| {
                        entries
                            .flatten()
                            .filter(|e| e.file_name().to_string_lossy().starts_with("ARC-"))
                            .count()
                    })
                    .unwrap_or(0);
                assert_eq!(arc_runs, 0, "run 尾不得写 ARC 审计 journal");
                assert!(
                    conv_sidecar_path(&base, "sess-n1run").exists(),
                    "侧车照常落盘（零数据丢失面的载体面）"
                );
                // 钉子前提自证：侧车估算 ≥ 里程碑步长——旧 run 尾判据在彼刻
                // 必真（无水位 ⇒ due），本钉的「零产物」才具回归强度。
                let stored = load_conversation_sidecar(&base, "sess-n1run").expect("侧车可读");
                assert!(
                    estimate_conversation_tokens(&stored) >= ARCHIVE_INCREMENT_TOKENS,
                    "长答必须真实跨里程碑（估算 {} < {}）",
                    estimate_conversation_tokens(&stored),
                    ARCHIVE_INCREMENT_TOKENS
                );
                let _ = std::fs::remove_dir_all(&base);
            })
            .await;
    }

    /// 0dd N2 钉（2026-10-16，设计 §7）：close 推迟票回归——run 中关闭的
    /// 票在 run 尾消费（B3 P2-3 语义不翻；close_session 入队半边不改），
    /// 成功 run 后归档落盘（close 道＝含足迹、非增量）。
    #[tokio::test]
    async fn deferred_close_ticket_still_archives_at_run_tail() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                let fake = Arc::new(FakeProvider::new(vec![ScriptedResponse::text("答案")]));
                let server = shadow_server_with_gateway(fake);
                server
                    .handle_session_new(
                        "sess-n2def",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                {
                    let ticket = PendingArchiveTicket {
                        session_id: "sess-n2def".to_string(),
                        base_dir: base.clone(),
                        prompt_count: 1,
                        trust_policy: crate::session::TrustPolicy::Skip,
                        include_footprint: true,
                    };
                    server
                        .pending_archives
                        .lock()
                        .unwrap()
                        .insert("sess-n2def".to_string(), ticket);
                }
                server
                    .handle_session_prompt("sess-n2def", "唯一一问")
                    .await
                    .unwrap();
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                let pkg = base.join(".gsa").join("archives").join("sess-n2d.json.gz");
                assert!(pkg.exists(), "推迟票必须在 run 尾消费并落包（{pkg:?}）");
                // 279 处置批 N2 补强：批档声称 close 道恒落「含足迹包」，
                // 原钉只验包存在——解包（照既有钉的 gzip→envelope 模式）
                // 验 footprint 段在且非空（本测 run 目录 RUN-sess-n2d-* 在
                // 先，足迹 runs 段确定性非空 ⇒ counts.bytes > 0）。
                let mut decoder = flate2::read::GzDecoder::new(std::fs::File::open(&pkg).unwrap());
                let mut decoded = Vec::new();
                std::io::Read::read_to_end(&mut decoder, &mut decoded).unwrap();
                let envelope: serde_json::Value = serde_json::from_slice(&decoded).unwrap();
                assert_eq!(envelope["schema"], "session-archive-package-v0.3");
                let footprint = envelope
                    .get("footprint")
                    .and_then(|v| v.as_object())
                    .expect("close 道包必须含 footprint 段");
                assert!(
                    footprint["counts"]["bytes"].as_u64().unwrap_or(0) > 0,
                    "footprint 必须非空（counts.bytes > 0）：{footprint:?}"
                );
                // close 道恒非增量：本次 run 的 session_archive journal 事件
                // payload 不得含 `incremental` 键（该键仅 incremental=true
                // 时写入，见 archive_raw_session_package）。
                let arc_journal = base
                    .join(".gsa")
                    .join("runs")
                    .join("ARC-sess-n2d-1")
                    .join("events.jsonl");
                let arc_events = std::fs::read_to_string(&arc_journal)
                    .expect("ARC journal 必须随包落盘（票 prompt_count=1 ⇒ ARC-sess-n2d-1）");
                let archive_event = arc_events
                    .lines()
                    .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                    .find(|ev| ev["event_type"] == "session_archive")
                    .expect("session_archive 事件必须在 ARC journal");
                assert!(
                    archive_event["payload"].get("incremental").is_none(),
                    "close 道恒非增量——payload 不得含 incremental 键：{archive_event}"
                );
                let _ = std::fs::remove_dir_all(&base);
            })
            .await;
    }

    /// 0ak 钉子：幂等——同一会话同一里程碑内第二次收尾不重复打包
    /// （水位单调锚点；未到期连侧车都不重落）。
    #[tokio::test]
    async fn headless_run_archive_is_idempotent_per_milestone() {
        let base = test_dir();
        let session_id = "1111beef-cli";
        let args = |content: String| {
            (
                vec![Message {
                    role: Role::User,
                    content,
                    tool_call_id: None,
                    tool_calls: Vec::new(),
                    reasoning_content: None,
                    round: None,
                }],
                TemporalSessionSnapshot {
                    round: 2,
                    has_success: true,
                    current_domain: orz_assurance::lif::Domain::Normal,
                    entry_round: 1,
                    spikes: Vec::new(),
                    rli_shadow: None,
                },
            )
        };
        let (messages, temporal) = args("z".repeat(1_100_000));
        let first = headless_session_archive(
            &base,
            session_id,
            "RUN-CLI-1111beef",
            messages,
            &temporal,
            Some(1_700_000_000.0),
            &Blackboard::default(),
            Vec::new(),
            crate::session::TrustPolicy::Skip,
        )
        .await;
        assert!(first.archived, "首归档成立");

        // 同一里程碑内（水位 +500K 未跨）第二次收尾：零重复产物。
        let (messages, temporal) = args("z".repeat(1_200_000));
        let second = headless_session_archive(
            &base,
            session_id,
            "RUN-CLI-1111beef",
            messages,
            &temporal,
            Some(1_700_000_000.0),
            &Blackboard::default(),
            Vec::new(),
            crate::session::TrustPolicy::Skip,
        )
        .await;
        assert!(!second.archived, "同一里程碑不得重复打包: {second:?}");
        assert!(!second.sidecar_written);
        assert!(second.archive_path.is_none());

        let _ = std::fs::remove_dir_all(&base);
    }

    /// B3 复审 P2-3：close 时仍有 run 在进行 → 归档推迟到该 run 收尾
    /// （run 完成路径消费票后补触发），包包含最新 sidecar；不立即落包。
    #[tokio::test]
    async fn close_with_active_run_defers_archive_until_run_completion() {
        let base = test_dir();
        let session_id = "sess-defer-test-0001";
        let full = StoredConversation::full(
            session_id,
            vec![Message {
                role: Role::User,
                content: "任务".to_string(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                reasoning_content: None,
                round: None,
            }],
            &TemporalSessionSnapshot {
                round: 1,
                has_success: true,
                current_domain: orz_assurance::lif::Domain::Normal,
                entry_round: 1,
                spikes: Vec::new(),
                rli_shadow: None,
            },
            Some(1_700_000_000.0),
            &Blackboard::default(),
        );
        persist_conversation_sidecar(&base, &full).unwrap();

        let server = shadow_server();
        server
            .handle_session_new(
                session_id,
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        // 模拟 run 进行中（真实路径在 bootstrap 前注册 token）。
        server
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                session_id.to_string(),
                RunInFlight::Prompt(tokio_util::sync::CancellationToken::new()),
            );

        assert!(server.close_session(session_id));
        let suffix: String = session_id.chars().take(8).collect();
        let gz_path = base
            .join(".gsa")
            .join("archives")
            .join(format!("{suffix}.json.gz"));
        assert!(
            !gz_path.exists(),
            "archive must be deferred while a run is in flight"
        );

        // run 收尾路径（handle_session_prompt 尾部同款调用）消费票并补触发。
        server.take_deferred_archive(session_id);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !gz_path.exists() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            gz_path.is_file(),
            "deferred archive written after run completion"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// ACAF production flip (2026-08-16): the ACP session path now carries
    /// the fail-closed posture — a server with no signer fabric refuses
    /// prompts with the D-15 startup error instead of running unticketed.
    #[tokio::test]
    async fn acaf_fail_closed_without_fabric_refuses_prompt() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                let server = shadow_server_with_gateway(Arc::new(FakeProvider::new(vec![
                    ScriptedResponse::text("完成"),
                ])))
                .with_acaf_fail_closed(true);
                server
                    .handle_session_new(
                        "sess-fc",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();

                let err = server
                    .handle_session_prompt("sess-fc", "任何任务")
                    .await
                    .expect_err("fail-closed + no fabric must refuse the prompt");
                assert!(
                    err.to_string().contains("fail-closed"),
                    "error must name fail-closed: {err}"
                );

                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    /// Phase 3 wiring: the ACP path must drive the REAL OrzHost toolset
    /// through the IP6 permission bridge — a low-risk `read_file` call
    /// auto-allows and actually executes (ToolStarted/ToolCompleted).
    #[tokio::test]
    async fn session_prompt_read_tool_executes_through_bridge() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                let target = base.join("sample.txt");
                std::fs::write(&target, "wired file content").unwrap();

                let server = shadow_server_with_gateway(Arc::new(FakeProvider::new(vec![
                    // THIN-HARNESS-REDESIGN R2a 审查处理 (2026-08-27): 无
                    // plan 门——首轮直接调 read_file（direct 面，不再经
                    // 订单层，2026-08-24 起）。
                    ScriptedResponse::tool_calls(vec![ToolCall {
                        name: "read_file".to_string(),
                        arguments: serde_json::json!({ "target_file": target }),
                        call_id: "call-read-1".to_string(),
                    }]),
                    ScriptedResponse::text("完成（读取成功）。"),
                    ScriptedResponse::text("完成（读取成功）。"),
                    // 0x S1：首个动作批次结束后多一轮开局问询回答（软门消费）。
                    ScriptedResponse::text("完成（读取成功）。"),
                ])));
                // Interactive-gateway shape (--stdio wires the same way); a
                // dead receiver still lets low-risk reads auto-allow.
                server.set_gateway(dead_gateway());
                server
                    .handle_session_new(
                        "sess-read",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();

                let result = server
                    .handle_session_prompt("sess-read", "读取 sample.txt")
                    .await
                    .unwrap();
                assert_eq!(result["status"], "completed");
                assert!(
                    result["response"].as_str().unwrap().contains("完成"),
                    "{result}"
                );

                let events = run_events(&base);
                let types: Vec<EventType> = events.iter().map(|e| e.event_type.clone()).collect();
                assert!(types.contains(&EventType::ToolStarted), "{types:?}");
                assert!(types.contains(&EventType::ToolCompleted), "{types:?}");
                let pd = events
                    .iter()
                    .find(|e| e.event_type == EventType::PermissionDecision)
                    .expect("permission decision");
                assert_eq!(
                    pd.payload.get("decision").and_then(|d| d.as_str()),
                    Some("allow_once")
                );

                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    /// 缺省审批姿态钉（0dp/348 批 S1 定稿，ADR-0010 §14.91 条 1/2；第三轮
    /// 改写——344 批 §14.90 条 3 的 confirm-first 缺省被取代）：装配了审批
    /// 面（含 dead gateway——结构上是交互车道）的会话，双平台缺省回归 yolo
    /// 自动放行——mutation（search_replace）allow_once 且照常执行
    /// （ToolStarted 在场）；显式 `--no-yolo`／`ORZ_YOLO=0` 是唯一的
    /// confirm-first 通路（无缺省态）。
    #[tokio::test]
    async fn session_prompt_mutation_posture_with_dead_gateway_follows_1491() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();

                let server = shadow_server_with_gateway(Arc::new(FakeProvider::new(vec![
                    // MECHANICAL-AUDIT-LAYER 审查处理 (2026-08-24): direct
                    // 面——模型直接调 search_replace（§14.91：全车道缺省
                    // yolo 自动放行，dead gateway 交互车道同姿态）。
                    ScriptedResponse::tool_calls(vec![ToolCall {
                        name: "search_replace".to_string(),
                        arguments: serde_json::json!({
                            "file_path": "a.txt",
                            "old_string": "v1",
                            "new_string": "v2",
                        }),
                        call_id: "call-edit-1".to_string(),
                    }]),
                    ScriptedResponse::text("完成（已自动放行）。"),
                    ScriptedResponse::text("完成（已自动放行）。"),
                    // 0x S1：开局问询回答轮（软门消费）。
                    ScriptedResponse::text("完成（已自动放行）。"),
                ])));
                server.set_gateway(dead_gateway());
                server
                    .handle_session_new(
                        "sess-bash",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();

                let result = server
                    .handle_session_prompt("sess-bash", "执行命令")
                    .await
                    .unwrap();
                assert_eq!(result["status"], "completed");

                let events = run_events(&base);
                let types: Vec<EventType> = events.iter().map(|e| e.event_type.clone()).collect();
                let pd = events
                    .iter()
                    .filter(|e| e.event_type == EventType::PermissionDecision)
                    .find(|e| {
                        e.payload.get("tool").and_then(|t| t.as_str()) == Some("search_replace")
                    })
                    .expect("permission decision");
                assert!(
                    events.iter().any(|e| {
                        e.event_type == EventType::ToolStarted
                            && e.payload.get("tool").and_then(|t| t.as_str())
                                == Some("search_replace")
                    }),
                    "every lane defaults to the initial-yolo contract (§14.91): {types:?}"
                );
                assert_eq!(
                    pd.payload.get("decision").and_then(|d| d.as_str()),
                    Some("allow_once"),
                    "default posture auto-approves on both platforms (§14.91): {:?}",
                    pd.payload
                );

                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    /// Slice #16: the policy stored on `handle_session_new_with_policy`
    /// flows into the prompt path. An always-approving hub makes this
    /// decisive: under the default Interactive policy the bash executes;
    /// under ReadOnly it is denied BEFORE the hub sees it (no ToolStarted).
    #[tokio::test]
    async fn session_prompt_respects_session_policy() {
        /// Test-only transport that approves everything (the Interactive
        /// control's manager decision must be `Allow`).
        struct AlwaysAllowTransport;
        #[async_trait::async_trait]
        impl PermissionHookTransport for AlwaysAllowTransport {
            async fn request_permission(
                &self,
                _payload: serde_json::Value,
            ) -> Result<serde_json::Value, String> {
                Ok(serde_json::json!({ "outcome": "approve" }))
            }
        }

        async fn run_bash_prompt(server: &AcpServer, session: &str, base: &Path) -> Vec<EventType> {
            let result = server
                .handle_session_prompt(session, "执行命令")
                .await
                .unwrap();
            assert_eq!(result["status"], "completed");
            run_events(base)
                .iter()
                .map(|e| e.event_type.clone())
                .collect()
        }

        tokio::task::LocalSet::new()
            .run_until(async {
                let base_ro = test_dir();
                let base_ww = test_dir();
                // Two sequential prompts share the one FakeProvider — each
                // run pulls [直调工具, 开局问询回答, 终答]（0x S1：首个动作
                // 批次结束后多一轮开局问询回答，软门消费）。355 批：原
                // "草稿（门候选）＋终答"两轮收敛为一轮——门已退役。
                let script = vec![
                    // MECHANICAL-AUDIT-LAYER 审查处理 (2026-08-24): direct
                    // 面——模型直接调 search_replace。
                    ScriptedResponse::tool_calls(vec![ToolCall {
                        name: "search_replace".to_string(),
                        arguments: serde_json::json!({
                            "file_path": "a.txt",
                            "old_string": "v1",
                            "new_string": "v2",
                        }),
                        call_id: "call-edit-ro".to_string(),
                    }]),
                    ScriptedResponse::text("完成。"),
                    ScriptedResponse::text("完成。"),
                    ScriptedResponse::tool_calls(vec![ToolCall {
                        name: "search_replace".to_string(),
                        arguments: serde_json::json!({
                            "file_path": "a.txt",
                            "old_string": "v1",
                            "new_string": "v2",
                        }),
                        call_id: "call-edit-ww".to_string(),
                    }]),
                    ScriptedResponse::text("完成。"),
                    ScriptedResponse::text("完成。"),
                ];
                let server = shadow_server_with_gateway(Arc::new(FakeProvider::new(script)));
                server.set_gateway(dead_gateway());
                server.set_hub_permission(Arc::new(AlwaysAllowTransport));

                // ReadOnly session: the policy short-circuits the bash
                // BEFORE the hub — denied, never started.
                server
                    .handle_session_new_with_policy(
                        "sess-ro",
                        Some(base_ro.clone()),
                        crate::session::TrustPolicy::Skip,
                        PermissionPolicy::ReadOnly,
                    )
                    .await
                    .unwrap();
                let ro_types = run_bash_prompt(&server, "sess-ro", &base_ro).await;
                let ro_events = run_events(&base_ro);
                assert!(
                    !ro_events.iter().any(|e| {
                        e.event_type == EventType::ToolStarted
                            && e.payload.get("tool").and_then(|t| t.as_str())
                                == Some("search_replace")
                    }),
                    "read-only session must deny the mutation: {ro_types:?}"
                );

                // Interactive session (default): the always-allow hub means
                // the tool executes — proving the policy, not the hub,
                // decided the read-only case.
                server
                    .handle_session_new(
                        "sess-ww",
                        Some(base_ww.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                let ww_types = run_bash_prompt(&server, "sess-ww", &base_ww).await;
                let ww_events = run_events(&base_ww);
                assert!(
                    ww_events.iter().any(|e| {
                        e.event_type == EventType::ToolStarted
                            && e.payload.get("tool").and_then(|t| t.as_str())
                                == Some("search_replace")
                    }),
                    "interactive session with allow-all hub must execute: {ww_types:?}"
                );

                let _ = std::fs::remove_dir_all(&base_ro);
                let _ = std::fs::remove_dir_all(&base_ww);
            })
            .await
    }

    /// 快照时序钉（0dp/348 批第三轮改写，ADR-0010 §14.91 条 1；原 344 批
    /// 适配形态退役）：mutation（`search_replace`）经权限门**放行**后执行
    /// ——预变更快照**必须**记录（快照只在权限门放行之后触发；deny 臂的
    /// 「拒单不快照」时序由 ReadOnly 策略测试
    /// `session_prompt_respects_session_policy` 继续钉住）。放行来源回归
    /// **初始 yolo**（§14.91 全车道缺省自动审批，双平台一致）——344 批
    /// 的 Benchmark 策略临时臂随 confirm-first 缺省退役。
    #[tokio::test]
    async fn session_prompt_allowed_mutation_records_snapshot() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                std::fs::write(base.join("lib.rs"), "fn main() {}").unwrap();

                let server = shadow_server_with_gateway(Arc::new(FakeProvider::new(vec![
                    // MECHANICAL-AUDIT-LAYER 审查处理 (2026-08-24): direct
                    // 面——模型直接调 search_replace（缺省 yolo 放行 →
                    // 快照记录）。
                    ScriptedResponse::tool_calls(vec![ToolCall {
                        name: "search_replace".to_string(),
                        arguments: serde_json::json!({
                            "file_path": "lib.rs",
                            "old_string": "fn main",
                            "new_string": "fn renamed",
                        }),
                        call_id: "call-edit-snap".to_string(),
                    }]),
                    ScriptedResponse::text("完成（已放行）。"),
                    ScriptedResponse::text("完成（已放行）。"),
                    // 0x S1：开局问询回答轮（软门消费）。
                    ScriptedResponse::text("完成（已放行）。"),
                ])));
                server.set_gateway(dead_gateway());
                server
                    .handle_session_new(
                        "sess-allow-snap",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();

                let result = server
                    .handle_session_prompt("sess-allow-snap", "修改 lib.rs")
                    .await
                    .unwrap();
                assert_eq!(result["status"], "completed");

                let events = run_events(&base);
                let types: Vec<EventType> = events.iter().map(|e| e.event_type.clone()).collect();
                assert!(types.contains(&EventType::PermissionDecision), "{types:?}");
                assert!(
                    types.contains(&EventType::SnapshotCreated),
                    "allowed mutation must snapshot: {types:?}"
                );
                assert!(
                    events.iter().any(|e| {
                        e.event_type == EventType::ToolStarted
                            && e.payload.get("tool").and_then(|t| t.as_str())
                                == Some("search_replace")
                    }),
                    "allowed order target must start: {types:?}"
                );

                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    /// Phase 3 slice #7: `cancel_current_run` aborts the in-flight prompt
    /// cooperatively — the loop's next checkpoint terminates with a
    /// `run_cancelled` journal terminal, and the token is removed so a
    /// follow-up cancel is a no-op.
    #[tokio::test]
    async fn cancel_current_run_aborts_pending_prompt() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                let server = Arc::new(shadow_server_with_gateway(Arc::new(
                    FakeProvider::new(vec![
                        ScriptedResponse::text("第一轮回答。"),
                        ScriptedResponse::text("第一轮回答。"),
                    ])
                    .with_chunk_delay(std::time::Duration::from_millis(100)),
                )));
                server.set_gateway(dead_gateway());
                server
                    .handle_session_new(
                        "sess-cancel",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();

                let srv = server.clone();
                let prompt = tokio::task::spawn_local(async move {
                    srv.handle_session_prompt("sess-cancel", "hello").await
                });
                // Let the first model round get underway, then cancel — the
                // run terminates at the after-round checkpoint.
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                assert!(server.cancel_current_run("sess-cancel"));

                let result = prompt.await.unwrap();
                assert!(matches!(
                    result,
                    Err(AcpError::AgentLoop(AgentLoopError::Cancelled))
                ));

                // Token removed on completion — a stale cancel is a no-op.
                assert!(!server.cancel_current_run("sess-cancel"));

                let events = run_events(&base);
                let types: Vec<EventType> = events.iter().map(|e| e.event_type.clone()).collect();
                assert!(types.contains(&EventType::RunCancelled), "{types:?}");
                let runs_dir = base.join(".gsa").join("runs");
                let run_dirs: Vec<PathBuf> = std::fs::read_dir(&runs_dir)
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .collect();
                let replay = orz_assurance::replay_journal(
                    &run_dirs[0].join("events.jsonl"),
                    None,
                    None,
                    true,
                );
                assert!(replay.valid, "journal invalid: {:?}", replay.errors);
                assert_eq!(replay.terminal_event.as_deref(), Some("run_cancelled"));

                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    /// Phase 3 slice #7: cancelling when idle (fresh session) or after a run
    /// already finished is a benign no-op returning `false` — no panic, no
    /// effect on the (already finished) run.
    #[tokio::test]
    async fn cancel_when_idle_is_noop() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                let server = Arc::new(shadow_server());
                server
                    .handle_session_new(
                        "sess-idle",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();

                // A completed run removed its token synchronously.
                server
                    .handle_session_prompt("sess-idle", "hello")
                    .await
                    .unwrap();
                assert!(!server.cancel_current_run("sess-idle"));

                // Fresh session, never ran: also false (no in-flight run).
                server
                    .handle_session_new(
                        "sess-new2",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                assert!(!server.cancel_current_run("sess-new2"));

                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    /// Phase 3 slice #7 — cancel-before-bootstrap race: a cancel arriving
    /// before the prompt's token registration is remembered and the run
    /// starts already-cancelled (a client pressing Ctrl+Z immediately after
    /// submitting must not run to completion).
    #[tokio::test]
    async fn cancel_before_bootstrap_cancels_next_prompt() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                let server = Arc::new(shadow_server_with_gateway(Arc::new(
                    FakeProvider::from_texts(vec!["结果：完成", "结果：完成"]),
                )));
                server.set_gateway(dead_gateway());
                server
                    .handle_session_new(
                        "sess-race",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();

                // Cancel BEFORE the prompt is even issued.
                assert!(!server.cancel_current_run("sess-race"));

                let result = server.handle_session_prompt("sess-race", "hello").await;
                assert!(matches!(
                    result,
                    Err(AcpError::AgentLoop(AgentLoopError::Cancelled))
                ));

                let replay = orz_assurance::replay_journal(
                    &all_run_events_paths(&base)[0],
                    None,
                    None,
                    true,
                );
                assert!(replay.valid, "journal invalid: {:?}", replay.errors);
                assert_eq!(replay.terminal_event.as_deref(), Some("run_cancelled"));

                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    /// Phase 3 slice #7: a cancelled run's journal is `run_cancelled`-terminal
    /// and valid; the next prompt still gets a FRESH run dir with a valid
    /// journal (the run-id counter advances on the cancelled path too — the
    /// reserved-counter invariant from the 2026-08-05 orz-tui review P2-2).
    #[tokio::test]
    async fn cancel_then_next_prompt_gets_fresh_valid_journal() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                // THIN-HARNESS-REDESIGN R2a 审查处理 (2026-08-27): 无 plan
                // 门——run #1 中断于第一段草稿的流式期间（消费 0–1 项）；
                // run #2 需要 [草稿, 终答]。四项文本覆盖消费 0–2 项。
                let server = Arc::new(shadow_server_with_gateway(Arc::new(
                    FakeProvider::new(vec![
                        ScriptedResponse::text("第一轮回答。"),
                        ScriptedResponse::text("第一轮回答。"),
                        ScriptedResponse::text("第二轮回答。"),
                        ScriptedResponse::text("第二轮回答。"),
                    ])
                    .with_chunk_delay(std::time::Duration::from_millis(100)),
                )));
                server.set_gateway(dead_gateway());
                server
                    .handle_session_new(
                        "sess-seq",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();

                let srv = server.clone();
                let run1 = tokio::task::spawn_local(async move {
                    srv.handle_session_prompt("sess-seq", "first").await
                });
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                assert!(server.cancel_current_run("sess-seq"));
                let result = run1.await.unwrap();
                assert!(matches!(
                    result,
                    Err(AcpError::AgentLoop(AgentLoopError::Cancelled))
                ));

                let result2 = server
                    .handle_session_prompt("sess-seq", "second")
                    .await
                    .unwrap();
                assert_eq!(result2["status"], "completed");

                let journals = all_run_events_paths(&base);
                assert_eq!(journals.len(), 2, "two runs, two journals");
                for (path, terminal) in [
                    (&journals[0], "run_cancelled"),
                    (&journals[1], "run_finished"),
                ] {
                    let replay = orz_assurance::replay_journal(path, None, None, true);
                    assert!(replay.valid, "{path:?} invalid: {:?}", replay.errors);
                    assert_eq!(replay.terminal_event.as_deref(), Some(terminal), "{path:?}");
                }

                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    /// Phase 3 slice #7: an ACP `session/cancel` notification over the stdio
    /// handler aborts the in-flight prompt and the prompt request resolves
    /// with `StopReason::Cancelled` (the protocol contract for cancellation —
    /// a success response, not an error).
    #[tokio::test]
    async fn stdio_cancel_notification_yields_cancelled_stop_reason() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                let server = Arc::new(shadow_server_with_gateway(Arc::new(
                    FakeProvider::new(vec![
                        ScriptedResponse::text("第一轮回答。"),
                        ScriptedResponse::text("第一轮回答。"),
                    ])
                    .with_chunk_delay(std::time::Duration::from_millis(100)),
                )));
                server.set_gateway(dead_gateway());
                server
                    .handle_session_new(
                        "sess-stdio-cancel",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();

                let handler = Arc::new(StdioAgentHandler::with_trust_policy(
                    server.clone(),
                    crate::session::TrustPolicy::Skip,
                ));

                let h = handler.clone();
                let prompt_task = tokio::task::spawn_local(async move {
                    h.handle_request(acp::ClientRequest::PromptRequest(acp::PromptRequest::new(
                        "sess-stdio-cancel",
                        vec![acp::ContentBlock::Text(acp::TextContent::new("hello"))],
                    )))
                    .await
                });
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                handler
                    .handle_notification(acp::ClientNotification::CancelNotification(
                        acp::CancelNotification::new(acp::SessionId::new(
                            "sess-stdio-cancel".to_string(),
                        )),
                    ))
                    .await
                    .unwrap();

                match prompt_task.await.unwrap().unwrap() {
                    acp::AgentResponse::PromptResponse(p) => assert_eq!(
                        p.stop_reason,
                        acp::StopReason::Cancelled,
                        "cancel must resolve the prompt with StopReason::Cancelled"
                    ),
                    other => panic!("unexpected response: {other:?}"),
                }

                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    // ── Slice #8: IP5 restore entry (P2-3 closure) ───────────────────────

    /// The restore journal path for `session_id` restore number `n`.
    fn restore_journal(base: &Path, session_id: &str, n: u64) -> PathBuf {
        let session8: String = session_id.chars().take(8).collect();
        base.join(".gsa")
            .join("runs")
            .join(format!("RST-{session8}-{n}"))
            .join("events.jsonl")
    }

    fn read_journal(path: &PathBuf) -> Vec<orz_assurance::RunEvent> {
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    /// Full restore: the worktree is restored from the snapshot, and the
    /// restore is its own run journal (`RST-{suffix}-{n}`) with a complete
    /// valid chain — run_preflight → snapshot_restored → run_finished.
    #[tokio::test]
    async fn restore_snapshot_full_restore_records_valid_chain() {
        let base = test_dir();
        let target = base.join("a.txt");
        std::fs::write(&target, "v1").unwrap();

        let store = orz_assurance::session::snapshot::SnapshotStore::new(
            base.join(".gsa").join("snapshots"),
            base.clone(),
        )
        .unwrap();
        let record = store.track(&[PathBuf::from("a.txt")]).await.unwrap();
        std::fs::write(&target, "v2").unwrap();

        let server = shadow_server();
        server
            .handle_session_new(
                "sess-restore-1",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        let report = server
            .restore_snapshot("sess-restore-1", &record.snapshot_hash, None)
            .await
            .expect("full restore");
        assert_eq!(report["status"], "restored");
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "v1",
            "worktree must be restored"
        );

        let journal_path = restore_journal(&base, "sess-restore-1", 0);
        let replay = orz_assurance::replay_journal(&journal_path, None, None, true);
        assert!(replay.valid, "journal errors: {:?}", replay.errors);
        assert_eq!(replay.terminal_event.as_deref(), Some("run_finished"));
        let events = read_journal(&journal_path);
        let types: Vec<String> = events.iter().map(|e| e.event_type.to_string()).collect();
        assert_eq!(
            types,
            ["run_preflight", "snapshot_restored", "run_finished"]
        );
        let payload = &events[1].payload;
        assert_eq!(payload["snapshot_hash"], record.snapshot_hash);
        assert_eq!(payload["restored"], serde_json::json!(["a.txt"]));
        assert!(
            payload.get("scope").is_none(),
            "full restore has no scope key"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Selective revert: only the scoped paths come back; the scope and the
    /// actually-restored paths are both recorded in the payload.
    #[tokio::test]
    async fn restore_snapshot_selective_revert_only_restores_scoped_paths() {
        let base = test_dir();
        let a = base.join("a.txt");
        let b = base.join("b.txt");
        std::fs::write(&a, "a-v1").unwrap();
        std::fs::write(&b, "b-v1").unwrap();

        let store = orz_assurance::session::snapshot::SnapshotStore::new(
            base.join(".gsa").join("snapshots"),
            base.clone(),
        )
        .unwrap();
        let record = store
            .track(&[PathBuf::from("a.txt"), PathBuf::from("b.txt")])
            .await
            .unwrap();
        std::fs::write(&a, "a-v2").unwrap();
        std::fs::write(&b, "b-v2").unwrap();

        let server = shadow_server();
        server
            .handle_session_new(
                "sess-revert",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        let report = server
            .restore_snapshot(
                "sess-revert",
                &record.snapshot_hash,
                Some(vec![PathBuf::from("a.txt")]),
            )
            .await
            .expect("selective revert");
        assert_eq!(report["restored"], serde_json::json!(["a.txt"]));
        assert_eq!(
            std::fs::read_to_string(&a).unwrap(),
            "a-v1",
            "scoped file restored"
        );
        assert_eq!(
            std::fs::read_to_string(&b).unwrap(),
            "b-v2",
            "unscoped file untouched"
        );

        let events = read_journal(&restore_journal(&base, "sess-revert", 0));
        let payload = &events[1].payload;
        assert_eq!(payload["snapshot_hash"], record.snapshot_hash);
        assert_eq!(payload["scope"], serde_json::json!(["a.txt"]));
        assert_eq!(payload["restored"], serde_json::json!(["a.txt"]));

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Fail-closed: an unknown snapshot hash records
    /// `snapshot_restored{snapshot_error}` + `run_failed` (valid chain) and
    /// returns the error — the journal is the evidence record either way.
    #[tokio::test]
    async fn restore_snapshot_unknown_hash_records_error_and_run_failed() {
        let base = test_dir();
        let server = shadow_server();
        server
            .handle_session_new(
                "sess-bad-hash",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();

        let unknown = "b".repeat(64);
        let err = server
            .restore_snapshot("sess-bad-hash", &unknown, None)
            .await
            .expect_err("unknown snapshot must fail");
        assert!(
            matches!(err, AcpError::Session(SessionError::Snapshot(_))),
            "unexpected error: {err:?}"
        );

        let journal_path = restore_journal(&base, "sess-bad-hash", 0);
        let replay = orz_assurance::replay_journal(&journal_path, None, None, true);
        assert!(replay.valid, "journal errors: {:?}", replay.errors);
        assert_eq!(replay.terminal_event.as_deref(), Some("run_failed"));
        let events = read_journal(&journal_path);
        assert_eq!(events.len(), 3);
        assert_eq!(events[1].event_type, EventType::SnapshotRestored);
        assert!(
            events[1].payload["snapshot_error"]
                .as_str()
                .unwrap()
                .contains("b".repeat(64).as_str()),
            "error payload: {:?}",
            events[1].payload
        );
        assert_eq!(events[2].event_type, EventType::RunFailed);

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Fail-closed: an unknown session is rejected without touching disk.
    #[tokio::test]
    async fn restore_snapshot_unknown_session_rejected() {
        let base = test_dir();
        let server = shadow_server();
        let err = server
            .restore_snapshot("sess-nope", &"c".repeat(64), None)
            .await
            .expect_err("unknown session must fail");
        assert!(
            matches!(err, AcpError::SessionNotFound(_)),
            "unexpected error: {err:?}"
        );
        assert!(
            !base.join(".gsa").exists(),
            "no session → no journal side effects"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Fail-closed: a `..`-escaping revert scope is rejected by the store
    /// before any write, and the journal still ends on `run_failed`.
    #[tokio::test]
    async fn restore_snapshot_escape_scope_rejected_fail_closed() {
        let base = test_dir();
        let target = base.join("a.txt");
        std::fs::write(&target, "v1").unwrap();

        let store = orz_assurance::session::snapshot::SnapshotStore::new(
            base.join(".gsa").join("snapshots"),
            base.clone(),
        )
        .unwrap();
        let record = store.track(&[PathBuf::from("a.txt")]).await.unwrap();

        let server = shadow_server();
        server
            .handle_session_new(
                "sess-escape",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        let err = server
            .restore_snapshot(
                "sess-escape",
                &record.snapshot_hash,
                Some(vec![PathBuf::from("../evil.txt")]),
            )
            .await
            .expect_err("escape scope must fail");
        assert!(
            matches!(err, AcpError::Session(SessionError::Snapshot(_))),
            "unexpected error: {err:?}"
        );
        assert!(!base.parent().unwrap().join("evil.txt").exists());

        let replay = orz_assurance::replay_journal(
            &restore_journal(&base, "sess-escape", 0),
            None,
            None,
            true,
        );
        assert!(replay.valid, "journal errors: {:?}", replay.errors);
        assert_eq!(replay.terminal_event.as_deref(), Some("run_failed"));

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Fail-closed: a restore is rejected while the session's prompt is
    /// still running (a live cancellation token marks it) — restoring would
    /// mutate the worktree under the running agent's tools.
    #[tokio::test]
    async fn restore_snapshot_rejected_while_run_in_flight() {
        let base = test_dir();
        let server = shadow_server();
        server
            .handle_session_new(
                "sess-busy",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        // Simulate an in-flight prompt: a live cancellation token for the
        // session (registered at prompt start, slice #7).
        server
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                "sess-busy".into(),
                RunInFlight::Prompt(tokio_util::sync::CancellationToken::new()),
            );

        let err = server
            .restore_snapshot("sess-busy", &"d".repeat(64), None)
            .await
            .expect_err("in-flight restore must be rejected");
        assert!(
            matches!(err, AcpError::InvalidRequest(_)),
            "unexpected error: {err:?}"
        );
        assert!(
            !base.join(".gsa").join("runs").exists(),
            "rejected before bootstrap — no journal side effects"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Slice #11 P2-2: restore-vs-restore exclusion — the per-session
    /// in-flight marker is registered atomically with the check, so a second
    /// restore for the same session is rejected instead of running
    /// concurrently over the worktree.
    #[tokio::test]
    async fn restore_snapshot_rejected_while_restore_in_flight() {
        let base = test_dir();
        let server = shadow_server();
        server
            .handle_session_new(
                "sess-restore-busy",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        // Simulate an in-flight restore: the marker a restore registers
        // before executing.
        server
            .runs
            .lock()
            .unwrap()
            .insert("sess-restore-busy".into(), RunInFlight::Restore(0));

        let err = server
            .restore_snapshot("sess-restore-busy", &"d".repeat(64), None)
            .await
            .expect_err("concurrent restore must be rejected");
        assert!(
            matches!(err, AcpError::InvalidRequest(_)),
            "unexpected error: {err:?}"
        );
        assert!(
            !base.join(".gsa").join("runs").exists(),
            "rejected before bootstrap — no journal side effects"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Slice #11 P2-2: prompt-vs-restore exclusion, the prompt side — a
    /// prompt landing while a restore is in flight is rejected rather than
    /// interleaving with the worktree mutation.
    #[tokio::test]
    async fn prompt_rejected_while_restore_in_flight() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                let server = shadow_server();
                server
                    .handle_session_new(
                        "sess-restore-prompt",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                server
                    .runs
                    .lock()
                    .unwrap()
                    .insert("sess-restore-prompt".into(), RunInFlight::Restore(0));

                let result = server
                    .handle_session_prompt("sess-restore-prompt", "hello")
                    .await;
                let err = result.expect_err("prompt during restore must be rejected");
                // 334：忙改为会话生命周期错误（-32011 + 四要素），不再压成
                // InvalidRequest；语义仍是「有在途 run/restore，拒绝」。
                assert!(
                    matches!(
                        err,
                        AcpError::SessionLifecycle(crate::session_ops::SessionError::Busy { .. })
                    ),
                    "unexpected error: {err:?}"
                );
                assert!(
                    !matches!(
                        server
                            .runs
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .get("sess-restore-prompt"),
                        Some(RunInFlight::Prompt(_))
                    ),
                    "no run token registered on the rejected path"
                );

                let _ = std::fs::remove_dir_all(&base);
            })
            .await;
    }

    /// Slice #11 P2-2: the in-flight marker is released on every completion
    /// path — success and failure — so a later restore/prompt is never
    /// falsely rejected by a stale marker.
    #[tokio::test]
    async fn restore_releases_inflight_marker_on_success_and_failure() {
        let base = test_dir();
        let target = base.join("a.txt");
        std::fs::write(&target, "v1").unwrap();
        let store = orz_assurance::session::snapshot::SnapshotStore::new(
            base.join(".gsa").join("snapshots"),
            base.clone(),
        )
        .unwrap();
        let record = store.track(&[PathBuf::from("a.txt")]).await.unwrap();

        let server = shadow_server();
        server
            .handle_session_new(
                "sess-release",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();

        // Success path: a restore completes and releases the marker.
        server
            .restore_snapshot("sess-release", &record.snapshot_hash, None)
            .await
            .unwrap();
        assert!(
            !server
                .runs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key("sess-release"),
            "marker released after a successful restore"
        );

        // Failure path: an unknown hash also releases the marker — the next
        // restore passes the in-flight check and fails on the hash instead
        // of being falsely rejected as concurrent.
        let err = server
            .restore_snapshot("sess-release", &"0".repeat(64), None)
            .await
            .expect_err("unknown hash still fails on the snapshot");
        assert!(
            !matches!(err, AcpError::InvalidRequest(_)),
            "no false in-flight rejection after failure: {err:?}"
        );
        assert!(
            !server
                .runs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key("sess-release"),
            "marker released after a failed restore"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Slice #10 review D2-4: a bootstrap failure releases the cancel token
    /// — a leaked token would make restore_snapshot's in-flight check reject
    /// every restore with a false "a run is in flight" until the next
    /// successful prompt.
    #[tokio::test]
    async fn prompt_bootstrap_failure_releases_cancel_token() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                let server = shadow_server();
                server
                    .handle_session_new(
                        "sess-token",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                // Block the prompt's run dir with a FILE → bootstrap_session
                // fails after the token was registered (slice #7 inserts it
                // before bootstrap).
                let session8: String = "sess-token".chars().take(8).collect();
                std::fs::create_dir_all(base.join(".gsa").join("runs")).unwrap();
                std::fs::write(
                    base.join(".gsa")
                        .join("runs")
                        .join(format!("RUN-{session8}-0")),
                    "blocker",
                )
                .unwrap();

                let result = server.handle_session_prompt("sess-token", "x").await;
                assert!(result.is_err(), "bootstrap must fail: {result:?}");
                assert!(
                    !server
                        .runs
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .contains_key("sess-token"),
                    "token released on the bootstrap-failure path"
                );
                // A restore afterwards is NOT falsely rejected as in-flight
                // (it fails on the unknown hash instead).
                let err = server
                    .restore_snapshot("sess-token", &"0".repeat(64), None)
                    .await
                    .expect_err("restore proceeds past the in-flight check");
                assert!(
                    !matches!(err, AcpError::InvalidRequest(_)),
                    "no false in-flight rejection: {err:?}"
                );

                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    /// RST- and RUN- run ids are independent: a second restore gets
    /// `RST-…-1`, and a prompt after restores still gets `RUN-…-0` (the
    /// prompt counter is untouched — the TUI derives the next run dir from
    /// it, review P2-2 drift precedent).
    #[tokio::test]
    async fn restore_and_prompt_run_ids_are_independent() {
        // The prompt path spawns the permission-manager actor via
        // `spawn_local` — the whole body runs inside a LocalSet.
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                std::fs::write(base.join("a.txt"), "v1").unwrap();
                let store = orz_assurance::session::snapshot::SnapshotStore::new(
                    base.join(".gsa").join("snapshots"),
                    base.clone(),
                )
                .unwrap();
                let record = store.track(&[PathBuf::from("a.txt")]).await.unwrap();

                let server = shadow_server();
                server
                    .handle_session_new(
                        "sess-indep",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                server
                    .restore_snapshot("sess-indep", &record.snapshot_hash, None)
                    .await
                    .unwrap();
                server
                    .restore_snapshot("sess-indep", &record.snapshot_hash, None)
                    .await
                    .unwrap();
                assert!(restore_journal(&base, "sess-indep", 0).is_file());
                assert!(restore_journal(&base, "sess-indep", 1).is_file());

                // A prompt after two restores still uses the prompt counter (0) —
                // the client's `run_dir_for_next_prompt` guess stays correct.
                server
                    .handle_session_prompt("sess-indep", "hi")
                    .await
                    .expect("prompt after restores");
                let session8: String = "sess-indep".chars().take(8).collect();
                let prompt_journal = base
                    .join(".gsa")
                    .join("runs")
                    .join(format!("RUN-{session8}-0"))
                    .join("events.jsonl");
                assert!(
                    prompt_journal.is_file(),
                    "prompt run id must not be displaced by restores"
                );

                let _ = std::fs::remove_dir_all(&base);
            })
            .await
    }

    #[tokio::test]
    async fn grill_turn_records_jsonl_archives_and_rejects_while_in_flight() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                // Scripts: turn1 → question (gate skipped → exactly one
                // provider round), turn2 → question, finish → summary.
                let server = shadow_server_with_gateway(Arc::new(FakeProvider::new(vec![
                    ScriptedResponse::text("问题一: 是否考虑……?"),
                    ScriptedResponse::text("问题二: 方案取舍……?"),
                    ScriptedResponse::text("总结: 决策清单……"),
                ])));
                server.set_gateway(dead_gateway());
                server
                    .handle_session_new(
                        "sess-grill",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();

                let r1 = server.run_grill_turn("sess-grill", "回答一").await.unwrap();
                assert_eq!(r1, "问题一: 是否考虑……?");
                let r2 = server.run_grill_turn("sess-grill", "回答二").await.unwrap();
                assert_eq!(r2, "问题二: 方案取舍……?");

                // Audit JSONL: one record per turn (Q/A), nothing else.
                let log = base.join(".gsa").join("grill").join("sess-gri.jsonl");
                let content = std::fs::read_to_string(&log).unwrap();
                let lines: Vec<&str> = content.lines().collect();
                assert_eq!(lines.len(), 2, "{content}");
                assert!(content.contains("\"turn\":0") || content.contains("\"turn\": 0"));
                assert!(content.contains("回答一"));
                assert!(content.contains("回答二"));

                // No run-journal events: grill bootstraps a GRILL-* run dir
                // (host shape) but the controller's discard writer never
                // writes events.jsonl.
                let runs_dir = base.join(".gsa").join("runs");
                let grill_dirs: Vec<String> = std::fs::read_dir(&runs_dir)
                    .unwrap()
                    .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .filter(|n| n.starts_with("GRILL-"))
                    .collect();
                // Two turns → two GRILL-* bootstrap dirs. The host bootstrap
                // mechanically records run_preflight as event 0 (session
                // lifecycle); the controller's discard writer adds NOTHING —
                // no model/tool/gate/terminal events ever land here (the
                // audit trail is the grill JSONL). An open chain without a
                // terminal is expected: a grill turn is not a run.
                assert_eq!(grill_dirs.len(), 2, "{grill_dirs:?}");
                for dir in &grill_dirs {
                    let content =
                        std::fs::read_to_string(runs_dir.join(dir).join("events.jsonl")).unwrap();
                    let evts: Vec<orz_assurance::RunEvent> = content
                        .lines()
                        .map(|l| serde_json::from_str(l).unwrap())
                        .collect();
                    assert_eq!(
                        evts.len(),
                        1,
                        "GRILL journal must hold only run_preflight: {content}"
                    );
                    assert_eq!(evts[0].event_type, EventType::RunPreflight);
                }

                // A run in flight rejects a grill turn (sequencing guard).
                {
                    let mut runs = server
                        .runs
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    runs.insert(
                        "sess-grill".to_string(),
                        RunInFlight::Prompt(tokio_util::sync::CancellationToken::new()),
                    );
                }
                let err = server
                    .run_grill_turn("sess-grill", "回答三")
                    .await
                    .unwrap_err();
                assert!(matches!(err, AcpError::InvalidRequest(_)), "{err}");
                server
                    .runs
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove("sess-grill");

                // finish: summary turn + terminal record + session cleared.
                let summary = server.finish_grill("sess-grill").await.unwrap();
                assert_eq!(summary, "总结: 决策清单……");
                let content2 = std::fs::read_to_string(&log).unwrap();
                assert!(
                    content2.contains("\"terminal\":\"finished\"")
                        || content2.contains("\"terminal\": \"finished\""),
                    "{content2}"
                );
                // Cleared → a second finish is an InvalidRequest.
                assert!(server.finish_grill("sess-grill").await.is_err());

                let _ = std::fs::remove_dir_all(&base);
            })
            .await;
    }

    #[tokio::test]
    async fn grill_turn_denies_write_tools_under_read_only() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                let server = shadow_server_with_gateway(Arc::new(FakeProvider::new(vec![
                    ScriptedResponse::tool_calls(vec![ToolCall {
                        name: "search_replace".to_string(),
                        arguments: serde_json::json!({"path": "x.py"}),
                        call_id: "call-write-1".to_string(),
                    }]),
                    ScriptedResponse::text("已检查只读边界，不写入。"),
                ])));
                server.set_gateway(dead_gateway());
                server
                    .handle_session_new(
                        "sess-ro",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                let response = server.run_grill_turn("sess-ro", "背景").await.unwrap();
                assert_eq!(response, "已检查只读边界，不写入。");

                // The write tool was denied — no journal (discard) and no
                // file mutation; the response shows the model acknowledged.
                assert!(
                    !base.join("x.py").exists(),
                    "grill (ReadOnly) must never execute write tools"
                );

                let _ = std::fs::remove_dir_all(&base);
            })
            .await;
    }

    // ── GAP-CONVERSATION-RESTORE (2026-08-10): conversation sidecar ──

    fn conv_sidecar_path(base: &Path, session_id: &str) -> PathBuf {
        let suffix: String = session_id.chars().take(8).collect();
        base.join(".gsa")
            .join("conversations")
            .join(format!("{suffix}.json"))
    }

    #[test]
    fn conversation_sidecar_roundtrip() {
        let base = test_dir();
        let messages = vec![
            Message {
                role: Role::User,
                content: "中文问题".to_string(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                reasoning_content: None,
                round: None,
            },
            Message {
                role: Role::Assistant,
                content: "回答".to_string(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                reasoning_content: Some("推理过程".to_string()),
                round: None,
            },
            Message {
                role: Role::Tool,
                content: "工具结果".to_string(),
                tool_call_id: Some("call-1".to_string()),
                tool_calls: Vec::new(),
                reasoning_content: None,
                round: None,
            },
        ];
        // P2-10 F2 §3.5 (I4) + P2-13 B1: temporal spikes / LIF 会话轴快照
        // 与黑板 live 视图同信封往返——round 与域机器精确续接（不再只有
        // spike 时间线近似）。
        let spikes = vec![
            orz_assurance::lif::DomainSpike {
                t: 12.5,
                domain: orz_assurance::lif::Domain::Normal,
            },
            orz_assurance::lif::DomainSpike {
                t: 340.0,
                domain: orz_assurance::lif::Domain::Stuck,
            },
        ];
        let lif = orz_assurance::lif::TemporalSessionSnapshot {
            round: 41,
            has_success: true,
            current_domain: orz_assurance::lif::Domain::Stuck,
            entry_round: 33,
            spikes: spikes.clone(),
            rli_shadow: None,
        };
        let blackboard = Blackboard::default();
        let full = StoredConversation::full(
            "sess-roundtrip",
            messages,
            &lif,
            Some(1_700_000_000.0),
            &blackboard,
        );
        // 0bf ③：负担档位元数据随侧车往返（已投递档位去重）。
        let mut full = full;
        full.burden_tiers_notified = vec![orz_loop::complexity::BURDEN_TIER_ORDER[0].to_string()];
        // v7（S1 修订批，设计 §3.5.1，DP-16）：会话级刻度水位同信封往返
        // （每级每会话一次；跨 prompt 不重发、新会话从零开始）。
        full.context_scale_notified = vec!["500k".to_string(), "900k".to_string()];
        persist_conversation_sidecar(&base, &full).unwrap();
        let stored = load_conversation_sidecar(&base, "sess-roundtrip").expect("sidecar loads");
        assert_eq!(stored.session_id, "sess-roundtrip");
        assert_eq!(stored.messages.len(), 3);
        let restored = stored.temporal_spikes.expect("spikes roundtrip");
        assert_eq!(restored.len(), 2);
        assert_eq!(restored[1].t, 340.0);
        assert_eq!(restored[1].domain, orz_assurance::lif::Domain::Stuck);
        assert_eq!(stored.session_started_at, Some(1_700_000_000.0));
        let restored_lif = stored.lif.expect("lif snapshot roundtrip");
        assert_eq!(restored_lif.round, 41);
        assert_eq!(
            restored_lif.current_domain,
            orz_assurance::lif::Domain::Stuck
        );
        assert_eq!(restored_lif.entry_round, 33);
        assert!(stored.blackboard.is_some(), "blackboard rides the envelope");
        assert_eq!(stored.messages[0].content, "中文问题");
        assert_eq!(
            stored.messages[1].reasoning_content.as_deref(),
            Some("推理过程")
        );
        assert_eq!(stored.messages[2].tool_call_id.as_deref(), Some("call-1"));
        assert_eq!(
            stored.burden_tiers_notified,
            vec![orz_loop::complexity::BURDEN_TIER_ORDER[0].to_string()]
        );
        assert_eq!(
            stored.context_scale_notified,
            vec!["500k".to_string(), "900k".to_string()],
            "会话级刻度水位随侧车往返"
        );
        // Exact path shape.
        assert!(conv_sidecar_path(&base, "sess-roundtrip").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn conversation_sidecar_corrupt_warns_and_none() {
        let base = test_dir();
        let path = conv_sidecar_path(&base, "sess-corrupt");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{not json").unwrap();
        assert!(load_conversation_sidecar(&base, "sess-corrupt").is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn conversation_sidecar_missing_returns_none() {
        let base = test_dir();
        assert!(load_conversation_sidecar(&base, "sess-missing").is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// P2-10 F2 §3.5 (I4): a legacy sidecar without `temporal_spikes` still
    /// parses (`serde(default)`) — zero migration, old sessions restore
    /// their conversation and simply start with an empty spike timeline.
    #[test]
    fn conversation_sidecar_legacy_without_spikes_parses() {
        let base = test_dir();
        let path = conv_sidecar_path(&base, "sess-legacy");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{
                "schema_version": "0.1.0-draft",
                "session_id": "sess-legacy",
                "messages": [{
                    "role": "user",
                    "content": "hi",
                    "tool_call_id": null,
                    "tool_calls": [],
                    "reasoning_content": null
                }]
            }"#,
        )
        .unwrap();
        let stored = load_conversation_sidecar(&base, "sess-legacy").expect("legacy parses");
        assert_eq!(stored.messages.len(), 1);
        assert!(stored.temporal_spikes.is_none());
        // v7（S1 修订批）：缺字段的 legacy 侧车按空水位解析（serde default）
        // ——新字段不破坏既有侧车。
        assert!(stored.context_scale_notified.is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn empty_conversation_not_persisted() {
        let base = test_dir();
        let empty = StoredConversation::empty("sess-empty", Some(1_700_000_000.0));
        persist_conversation_sidecar(&base, &empty).unwrap();
        assert!(!conv_sidecar_path(&base, "sess-empty").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Core regression: two sequential prompts on one session — the second
    /// model request carries the first turn's history (conversation seeds
    /// across prompts); the sidecar lands; orientation/activation sidecars
    /// are unaffected.
    #[tokio::test]
    async fn cross_prompt_conversation_continues() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                let fake = Arc::new(FakeProvider::new(vec![
                    // THIN-HARNESS-REDESIGN R2a 审查处理 (2026-08-27): 无
                    // plan 门。0bi ⑩（2026-09-23）：纯文本短答跳过反例门
                    // ——每个 prompt 一轮模型调用，本轮文本即终答。
                    ScriptedResponse::text("第一答"),
                    ScriptedResponse::text("第二答"),
                ]));
                let server = shadow_server_with_gateway(fake.clone());
                server
                    .handle_session_new(
                        "sess-conv",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();

                let r1 = server
                    .handle_session_prompt("sess-conv", "第一问")
                    .await
                    .unwrap();
                assert_eq!(r1["response"], "第一答");
                // v7（S1 修订批，设计 §3.5.1，DP-16）：把会话级刻度水位预置进
                // **内存续接包**（prompt 2 从这里取态，等同侧车恢复路径）——
                // prompt 2 起始注入 loop、成功后由 controller 回写；下方断言
                // 证明「注入 → 回写」整条接线（任一环断掉都会把水位丢成空）。
                {
                    let mut sessions = server
                        .sessions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let session = sessions.get_mut("sess-conv").expect("session");
                    let continuation = session.continuation.as_mut().expect("continuation");
                    continuation.context_scale_notified = vec!["500k".to_string()];
                }
                let r2 = server
                    .handle_session_prompt("sess-conv", "/btw 第二问")
                    .await
                    .unwrap();
                assert_eq!(r2["response"], "第二答");

                // The second prompt's first model request opened with the
                // first turn (one model call per prompt — 0bi ⑩ skips the
                // counterexample gate for text-only short answers; the plan
                // gate is removed universally).
                let reqs = fake.received_requests();
                assert_eq!(reqs.len(), 2, "one model call per prompt");
                let msgs = &reqs[1].messages;
                assert!(
                    msgs.iter().any(|m| m.content == "第一问"),
                    "first prompt in history: {msgs:?}"
                );
                assert!(
                    msgs.iter().any(|m| m.content == "第一答"),
                    "first reply in history: {msgs:?}"
                );
                assert!(msgs.iter().any(|m| m.content == "第二问"));

                // The sidecar landed (only after a successful run).
                let stored = load_conversation_sidecar(&base, "sess-conv").expect("sidecar");
                assert!(stored.messages.iter().any(|m| m.content == "第一问"));
                assert!(stored.messages.iter().any(|m| m.content == "第二答"));
                // v7（S1 修订批，设计 §3.5.1，DP-16）：会话级刻度水位在 ACP
                // 路径上「prompt 起始注入 loop → run 成功后回写侧车」——
                // 预置值原样往返即证明注入/回写接线成立（本会话未越刻度，
                // 故不新增水位键）。
                assert_eq!(
                    stored.context_scale_notified,
                    vec!["500k".to_string()],
                    "v7 DP-16：预置会话级水位必须原样往返（注入 loop → 成功回写）"
                );

                // Two run journals exist (one per prompt) — the conversation
                // path adds no extra runs.
                let runs_dir = base.join(".gsa").join("runs");
                let run_dirs: Vec<String> = std::fs::read_dir(&runs_dir)
                    .unwrap()
                    .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .filter(|n| n.starts_with("RUN-"))
                    .collect();
                assert_eq!(run_dirs.len(), 2, "{run_dirs:?}");

                let _ = std::fs::remove_dir_all(&base);
            })
            .await;
    }

    /// P2-13 B1 会话化基础 (2026-09-03)：会话级黑板与 LIF 会话轴跨
    /// prompt 续接——两个 prompt 各执行一次 `read_file`（各 = 一个决策
    /// 轮）。断言：第二 prompt 的黑板 exec 行 round 从 1 续到 2（不回归
    /// 1）、行带 LIF 域章、LIF 快照 round=2；成功 run 把黑板 + 快照随
    /// 对话一起写回侧车（依赖图 live-only 不落侧车）。
    #[tokio::test]
    async fn cross_prompt_blackboard_and_lif_axis_continue() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                let target = base.join("sample.txt");
                std::fs::write(&target, "wired file content").unwrap();

                let mut script = Vec::new();
                for marker in ["p1", "p2"] {
                    script.push(ScriptedResponse::tool_calls(vec![ToolCall {
                        name: "read_file".to_string(),
                        arguments: serde_json::json!({ "target_file": target }),
                        call_id: format!("call-{marker}"),
                    }]));
                    // 0x S1：开局问询回答轮（软门消费）＋终答轮。355 批：
                    // 原"门候选轮＋fail-open 接受轮"两轮收敛为一轮——每
                    // prompt 恰两文本，跨 prompt 脚本游标不再错位。
                    script.push(ScriptedResponse::text(format!("{marker} 完成")));
                    script.push(ScriptedResponse::text(format!("{marker} 完成")));
                }
                let fake = Arc::new(FakeProvider::new(script));
                let server = shadow_server_with_gateway(fake.clone());
                // Interactive shape — a dead receiver still lets the
                // low-risk read auto-allow (same as the bridge test).
                server.set_gateway(dead_gateway());
                server
                    .handle_session_new(
                        "sess-bb",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                server
                    .handle_session_prompt("sess-bb", "第一问")
                    .await
                    .unwrap();
                server
                    .handle_session_prompt("sess-bb", "/btw 第二问")
                    .await
                    .unwrap();

                let stored = load_conversation_sidecar(&base, "sess-bb").expect("sidecar");
                let bb = stored.blackboard.expect("blackboard rides the envelope");
                assert_eq!(
                    bb.exec.results.len(),
                    2,
                    "two stamped exec rows across prompts"
                );
                assert_eq!(bb.exec.results[0].round, 1, "prompt-1 decision round");
                assert_eq!(bb.exec.results[1].round, 2, "round continues, not resets");
                assert!(
                    bb.exec.results[0].domain.is_some() && bb.exec.results[1].domain.is_some(),
                    "exec rows carry the LIF domain stamp"
                );
                assert_eq!(
                    bb.tool_actions.len(),
                    2,
                    "tool-action partition also persists across prompts"
                );
                assert!(
                    bb.tool_actions
                        .iter()
                        .all(|ta| ta.round > 0 && ta.domain.is_some()),
                    "tool-action rows stamped"
                );

                // LIF 会话轴快照：决策轮计数精确续接（不再只有 spike 近似）。
                let lif = stored.lif.expect("lif session snapshot rides the envelope");
                assert_eq!(lif.round, 2);
                assert!(lif.has_success, "read_file success observed");

                // 依赖图 live-only：侧车 JSON 不携带 dep_graph。
                let raw = std::fs::read_to_string(conv_sidecar_path(&base, "sess-bb")).unwrap();
                assert!(!raw.contains("\"dep_graph\""), "dep graph not persisted");

                let _ = std::fs::remove_dir_all(&base);
            })
            .await;
    }

    /// Process-restart recovery (Review P3-8): a new server re-creating the
    /// same `session_id` loads the conversation sidecar — the first prompt
    /// seeds from the previous process's history.
    #[tokio::test]
    async fn new_server_resumes_conversation_from_sidecar() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                // Process 1: one successful prompt lands the sidecar
                // (one model round per prompt — 0bi ⑩ skips the
                // counterexample gate for text-only short answers).
                let fake1 = Arc::new(FakeProvider::new(vec![ScriptedResponse::text("第一答")]));
                let server1 = shadow_server_with_gateway(fake1.clone());
                server1
                    .handle_session_new(
                        "sess-restart",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                server1
                    .handle_session_prompt("sess-restart", "重启前的问题")
                    .await
                    .unwrap();
                // (server1 dropped — process restart releases its lease.)
                drop(server1);

                // Process 2: a NEW server re-creates the session.
                let fake2 = Arc::new(FakeProvider::new(vec![ScriptedResponse::text("第二答")]));
                let server2 = shadow_server_with_gateway(fake2.clone());
                server2
                    .handle_session_new(
                        "sess-restart",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                server2
                    .handle_session_prompt("sess-restart", "/btw 重启后的问题")
                    .await
                    .unwrap();

                // The new process's first request carried the old history.
                let reqs = fake2.received_requests();
                assert_eq!(reqs.len(), 1, "one model call per prompt");
                let msgs = &reqs[0].messages;
                assert!(
                    msgs.iter().any(|m| m.content == "重启前的问题"),
                    "pre-restart prompt in history: {msgs:?}"
                );
                assert!(
                    msgs.iter().any(|m| m.content == "第一答"),
                    "pre-restart reply in history: {msgs:?}"
                );
                assert!(msgs.iter().any(|m| m.content == "重启后的问题"));

                let _ = std::fs::remove_dir_all(&base);
            })
            .await;
    }

    /// 恢复修复钉子（0dq P0-2 改判，2026-10-25）：坏侧车里的 assistant
    /// tool_calls 没有 `tool` 回应时，装载**不再静默剥离**——按"上一轮真中断"
    /// 补一条事实化结果（`call_id` 在案、结果未知），下一次 prompt 送进
    /// provider 的是**成对**的历史：声明与其结果都在，provider-valid。
    #[tokio::test]
    async fn dangling_tool_calls_from_sidecar_reach_provider_as_failed_fact() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                let mut conversation = StoredConversation::empty("sess-dangle", None);
                conversation.messages = vec![
                    Message {
                        role: Role::User,
                        content: "旧问题".to_string(),
                        tool_call_id: None,
                        tool_calls: Vec::new(),
                        reasoning_content: None,
                        round: None,
                    },
                    Message {
                        role: Role::Assistant,
                        content: String::new(),
                        tool_call_id: None,
                        tool_calls: vec![ToolCall {
                            name: "read_file".to_string(),
                            arguments: serde_json::json!({"target_file": "a.md"}),
                            call_id: "c1".to_string(),
                        }],
                        reasoning_content: None,
                        round: None,
                    },
                    Message {
                        role: Role::Assistant,
                        content: "旧答".to_string(),
                        tool_call_id: None,
                        tool_calls: Vec::new(),
                        reasoning_content: None,
                        round: None,
                    },
                ];
                persist_conversation_sidecar(&base, &conversation).unwrap();

                let fake = Arc::new(FakeProvider::new(vec![ScriptedResponse::text("新答")]));
                let server = shadow_server_with_gateway(fake.clone());
                server
                    .handle_session_new(
                        "sess-dangle",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                server
                    .handle_session_prompt("sess-dangle", "/btw 新问题")
                    .await
                    .expect("prompt after repair");

                let requests = fake.received_requests();
                assert_eq!(requests.len(), 1);
                let sent = &requests[0].messages;
                let decl = sent
                    .iter()
                    .position(|m| !m.tool_calls.is_empty())
                    .expect("悬挂声明应保留而非剥离");
                let answer = &sent[decl + 1];
                assert_eq!(answer.role, Role::Tool, "声明后必须紧跟其结果");
                assert_eq!(answer.tool_call_id.as_deref(), Some("c1"));
                assert!(
                    answer.content.contains("[上次 run 中断]"),
                    "结果须写明这是一次未回收的调用: {}",
                    answer.content
                );
                let stored = load_conversation_sidecar(&base, "sess-dangle").expect("sidecar");
                assert_eq!(
                    stored.messages.len(),
                    6,
                    "旧问答（声明＋事实结果）＋新问答共六条"
                );
                assert!(
                    stored
                        .messages
                        .iter()
                        .filter(|m| !m.tool_calls.is_empty())
                        .all(|m| stored.messages.iter().any(|r| {
                            r.role == Role::Tool
                                && m.tool_calls
                                    .iter()
                                    .any(|c| r.tool_call_id.as_deref() == Some(c.call_id.as_str()))
                        })),
                    "回写后的历史必须保持调用/结果成对"
                );

                let _ = std::fs::remove_dir_all(&base);
            })
            .await;
    }

    /// A failed prompt keeps the pre-run conversation — the sidecar is not
    /// overwritten by a failed run's partial messages.
    /// （0dq P0-1 语义修订边界：本钉限**纯文本**失败 run——文本轮零检查点、
    /// 终态写缺席即回退 pre-run。工具轮失败 run 的检查点已入盘，见
    /// [`Self::checkpoint_survives_tool_round_when_run_fails_before_terminal_persist`]。）
    #[tokio::test]
    async fn failed_prompt_keeps_pre_run_conversation() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                // One successful prompt consumes the single scripted reply
                // (one model round per prompt — 0bi ⑩ skips the
                // counterexample gate for text-only short answers); the
                // second prompt hits an empty script → model failure.
                let server = shadow_server_with_gateway(Arc::new(FakeProvider::new(vec![
                    ScriptedResponse::text("第一答"),
                ])));
                server
                    .handle_session_new(
                        "sess-fail",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();

                server
                    .handle_session_prompt("sess-fail", "第一问")
                    .await
                    .unwrap();
                let err = server
                    .handle_session_prompt("sess-fail", "/btw 第二问")
                    .await
                    .unwrap_err();
                assert!(matches!(err, AcpError::AgentLoop(_)), "{err}");

                // The sidecar still holds only the FIRST run's history.
                let stored = load_conversation_sidecar(&base, "sess-fail").expect("sidecar");
                assert!(stored.messages.iter().any(|m| m.content == "第一问"));
                assert!(stored.messages.iter().any(|m| m.content == "第一答"));
                assert!(stored.messages.iter().all(|m| m.content != "第二问"));

                let _ = std::fs::remove_dir_all(&base);
            })
            .await;
    }

    /// P0-1（0dq，2026-10-25）回合级写前落盘：run 在工具轮之后、终态之前
    /// 死掉（脚本耗尽＝模型失败的确定性「硬杀」替身）时，侧车仍保有本
    /// run 的声明与已回传结果；重启装载后历史成对进入 provider，且结果
    /// 在案 ⇒ P0-2 事实注入**不**触发。纯文本失败 run 的「保 pre-run」
    /// 语义不变（见 [`Self::failed_prompt_keeps_pre_run_conversation`]）。
    #[tokio::test]
    async fn checkpoint_survives_tool_round_when_run_fails_before_terminal_persist() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                // 一条工具轮响应：第二次模型调用即脚本耗尽 → run 失败 →
                // SUCCESS-ONLY 的 run 尾侧车写被跳过；侧车内容只能来自
                // P0-1 检查点（写前＋回写）。
                let server = shadow_server_with_gateway(Arc::new(FakeProvider::new(vec![
                    ScriptedResponse::tool_calls(vec![ToolCall {
                        name: "read_file".to_string(),
                        arguments: serde_json::json!({"target_file": "missing.md"}),
                        call_id: "call-ck-p01".to_string(),
                    }]),
                ])));
                server
                    .handle_session_new(
                        "sess-ckpt",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                let err = server
                    .handle_session_prompt("sess-ckpt", "读一下")
                    .await
                    .unwrap_err();
                assert!(matches!(err, AcpError::AgentLoop(_)), "{err}");
                // (server dropped — process restart releases its lease.)
                drop(server);

                // 检查点侧车：声明＋结果成对在盘，用户消息（run 起点）在列。
                let stored =
                    load_conversation_sidecar(&base, "sess-ckpt").expect("checkpoint sidecar");
                let decl = stored
                    .messages
                    .iter()
                    .position(|m| !m.tool_calls.is_empty())
                    .expect("写前声明在侧车");
                assert_eq!(stored.messages[decl].tool_calls[0].call_id, "call-ck-p01");
                let reply = &stored.messages[decl + 1];
                assert_eq!(reply.role, Role::Tool, "结果随回写检查点入盘");
                assert_eq!(reply.tool_call_id.as_deref(), Some("call-ck-p01"));
                assert!(stored.messages.iter().any(|m| m.content == "读一下"));

                // 重启装载：历史成对进 provider；无悬挂调用 ⇒ 修复面静默。
                let fake2 = Arc::new(FakeProvider::new(vec![ScriptedResponse::text("续答")]));
                let server2 = shadow_server_with_gateway(fake2.clone());
                server2
                    .handle_session_new(
                        "sess-ckpt",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                server2
                    .handle_session_prompt("sess-ckpt", "/btw 继续")
                    .await
                    .unwrap();
                let reqs = fake2.received_requests();
                assert!(
                    reqs[0].messages.iter().any(|m| m.content == "读一下"),
                    "失败 run 的用户消息经检查点存活"
                );
                let d = reqs[0]
                    .messages
                    .iter()
                    .position(|m| !m.tool_calls.is_empty())
                    .expect("声明进 provider");
                assert_eq!(
                    reqs[0].messages[d + 1].tool_call_id.as_deref(),
                    Some("call-ck-p01"),
                    "声明与其结果成对进入 provider"
                );
                assert!(
                    reqs[0]
                        .messages
                        .iter()
                        .all(|m| !m.content.contains("[上次 run 中断]")),
                    "结果已回写，事实注入不触发"
                );

                let _ = std::fs::remove_dir_all(&base);
            })
            .await;
    }

    /// 355 批（2026-10-25，353 P2 残余项④）：prompt 路径防御性配对修复按
    /// `reconstructed_from_journal` 旗标分流（与 attach 路径同判据）。journal
    /// 重建产物（不存工具输出）的整轮悬挂声明按重建口径**剥离**——不注入
    /// 「[上次 run 中断]」假中断噪音；旗标未置的普通侧车仍按 Sidecar 口径
    /// 补事实化结果（既有语义，对照面）。
    #[tokio::test]
    async fn prompt_repair_branches_on_reconstructed_from_journal_flag() {
        tokio::task::LocalSet::new()
            .run_until(async {
                // ① 旗标在位（journal 重建产物）：悬挂声明按重建口径剥离。
                let base = test_dir();
                let fake = Arc::new(FakeProvider::new(vec![
                    ScriptedResponse::text("重建口径答"),
                    ScriptedResponse::text("侧车口径答"),
                ]));
                let server = shadow_server_with_gateway(fake.clone());
                server
                    .handle_session_new(
                        "sess-flg-rj",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                {
                    let mut sessions = server
                        .sessions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let continuation = sessions
                        .get_mut("sess-flg-rj")
                        .expect("session")
                        .continuation
                        .as_mut()
                        .expect("continuation");
                    continuation.reconstructed_from_journal = true;
                    continuation.messages = vec![orz_loop::gateway::model::Message {
                        role: orz_loop::gateway::model::Role::Assistant,
                        content: "我调过工具了".to_string(),
                        tool_call_id: None,
                        tool_calls: vec![ToolCall {
                            name: "read_file".to_string(),
                            arguments: serde_json::json!({"target_file": "a.md"}),
                            call_id: "call-rj-1".to_string(),
                        }],
                        reasoning_content: None,
                        round: None,
                    }];
                }
                server
                    .handle_session_prompt("sess-flg-rj", "/btw 问一")
                    .await
                    .unwrap();
                let reqs = fake.received_requests();
                assert!(
                    reqs[0]
                        .messages
                        .iter()
                        .all(|m| !m.content.contains("[上次 run 中断]")),
                    "重建产物不得注入假中断噪音：{:?}",
                    reqs[0].messages
                );
                assert!(
                    reqs[0].messages.iter().all(|m| m.tool_calls.is_empty()),
                    "重建口径剥离悬挂声明（tool_calls 清空）"
                );
                assert!(
                    reqs[0].messages.iter().any(|m| m.content == "我调过工具了"),
                    "剥离保留有正文的声明文本"
                );

                // ② 旗标未置（普通侧车）：同形悬挂声明按 Sidecar 口径补
                // 事实化结果——「[上次 run 中断]」是**真中断**事实，保留。
                let fake2 = Arc::new(FakeProvider::new(vec![ScriptedResponse::text(
                    "侧车口径答",
                )]));
                let server2 = shadow_server_with_gateway(fake2.clone());
                server2
                    .handle_session_new(
                        "sess-pln-rj",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                {
                    let mut sessions = server2
                        .sessions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let continuation = sessions
                        .get_mut("sess-pln-rj")
                        .expect("session")
                        .continuation
                        .as_mut()
                        .expect("continuation");
                    continuation.messages = vec![orz_loop::gateway::model::Message {
                        role: orz_loop::gateway::model::Role::Assistant,
                        content: "我调过工具了".to_string(),
                        tool_call_id: None,
                        tool_calls: vec![ToolCall {
                            name: "read_file".to_string(),
                            arguments: serde_json::json!({"target_file": "a.md"}),
                            call_id: "call-rj-2".to_string(),
                        }],
                        reasoning_content: None,
                        round: None,
                    }];
                }
                server2
                    .handle_session_prompt("sess-pln-rj", "/btw 问二")
                    .await
                    .unwrap();
                let reqs2 = fake2.received_requests();
                assert_eq!(reqs2.len(), 1, "one model call for prompt 2");
                let msgs2 = reqs2[0].messages.clone();
                assert!(
                    msgs2.iter().any(|m| m.content.contains("[上次 run 中断]")),
                    "未置旗标的侧车悬挂调用仍按真中断补事实化结果"
                );
                assert!(
                    msgs2
                        .iter()
                        .any(|m| m.tool_calls.iter().any(|c| c.call_id == "call-rj-2")),
                    "Sidecar 口径保留声明"
                );

                let _ = std::fs::remove_dir_all(&base);
            })
            .await;
    }

    /// The activation sidecar's conversation survives a cross-run round trip
    /// through the host: sidecar → session → controller seed → fold → persist.
    #[tokio::test]
    async fn restored_activation_conversation_across_runs() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = test_dir();
                // Pre-seed the activation sidecar with a restored
                // AwaitingDisposition activation carrying its conversation.
                let activation = serde_json::json!({
                    "schema_version": "0.1.0-draft",
                    "session_id": "sess-act",
                    "retrieval_mode": "framework_fallback",
                    "bootstrap_transition_pending": false,
                    "next_seq": {"internal_retrieval": 1},
                    "activations": [{
                        "activation_id": "retrieval-internal_retrieval-sess-act-00",
                        "parent_session_id": "sess-act",
                        "subagent_session_id": "SUB-internal_retrieval-sess-act",
                        "contract_id": "retrieval-contract-internal_retrieval",
                        "contract_revision": 0,
                        "status": "awaiting_disposition",
                        "tool_rounds_used": 2,
                        "result_digest": "b".repeat(64),
                        "pending_assessment_id": "ASSESS-PREV-1",
                        "pending_expected_contract_revision": 0,
                        "origin_run_id": "RUN-PREV-0001",
                        "conversation": [
                            {"role": "user", "content": "跨 run 的历史上下文",
                             "tool_call_id": null, "tool_calls": [],
                             "reasoning_content": null},
                            {"role": "assistant", "content": "跨 run 的结论",
                             "tool_call_id": null, "tool_calls": [],
                             "reasoning_content": "跨 run 推理"},
                        ]
                    }]
                });
                let act_dir = base.join(".gsa").join("activations");
                std::fs::create_dir_all(&act_dir).unwrap();
                std::fs::write(
                    act_dir.join("sess-act.json"),
                    serde_json::to_string_pretty(&activation).unwrap(),
                )
                .unwrap();

                let fake = Arc::new(FakeProvider::new(vec![
                    ScriptedResponse::text("收到"),
                    ScriptedResponse::text("收到"),
                ]));
                let server = shadow_server_with_gateway(fake.clone());
                server
                    .handle_session_new(
                        "sess-act",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                server
                    .handle_session_prompt("sess-act", "/btw 继续检索")
                    .await
                    .unwrap();

                // The restored activation was journaled (restore event) and
                // the persisted sidecar still carries the conversation.
                let events = run_events(&base);
                assert!(
                    events
                        .iter()
                        .any(|e| e.event_type == EventType::RetrievalActivationRestored),
                    "restore event journaled"
                );
                let persisted = std::fs::read_to_string(act_dir.join("sess-act.json")).unwrap();
                let json: serde_json::Value = serde_json::from_str(&persisted).unwrap();
                let conv = &json["activations"][0]["conversation"];
                assert_eq!(conv[0]["content"], "跨 run 的历史上下文");
                assert_eq!(conv[1]["reasoning_content"], "跨 run 推理");
                // The restore event does not carry the conversation (journal
                // stays reasoning-free — zero-event-change discipline).
                let restore = events
                    .iter()
                    .find(|e| e.event_type == EventType::RetrievalActivationRestored)
                    .unwrap();
                assert!(restore.payload.get("conversation").is_none());

                let _ = std::fs::remove_dir_all(&base);
            })
            .await;
    }

    // ------------------------------------------------------------------
    // 0cy（2026-10-11）会话卫生钉子：收卷/扫描/归并/回档/删除扩面。
    // ------------------------------------------------------------------

    /// 0cy 钉子公装：写一条会话侧车（单条用户消息）。
    fn hygiene_seed_sidecar(base: &Path, session_id: &str, text: &str) {
        let full = StoredConversation::full(
            session_id,
            vec![Message {
                role: Role::User,
                content: text.to_string(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                reasoning_content: None,
                round: None,
            }],
            &TemporalSessionSnapshot {
                round: 1,
                has_success: true,
                current_domain: orz_assurance::lif::Domain::Normal,
                entry_round: 1,
                spikes: Vec::new(),
                rli_shadow: None,
            },
            Some(1_700_000_000.0),
            &Blackboard::default(),
        );
        persist_conversation_sidecar(base, &full).unwrap();
    }

    /// 0cy N1：收卷＝「先写包后删源」——无会话表（进程外遗留）时，扫描把
    /// 足迹逐件对账进 v0.3 包，活区清空；共享台账随唯一候选人走。
    #[tokio::test]
    async fn hygiene_sweep_rolls_up_and_clears_active_area() {
        let base = test_dir();
        let a = "a1b2c3d4";
        let ledger_text = "[1] 轮次 1: read_file\n[2] 轮次 2: grep\n";
        std::fs::create_dir_all(base.join(".gsa").join("ledger")).unwrap();
        std::fs::write(
            base.join(".gsa").join("ledger").join("current.md"),
            ledger_text,
        )
        .unwrap();
        hygiene_seed_sidecar(&base, a, "上一会话的任务");
        let run_dir = base.join(".gsa").join("runs").join(format!("RUN-{a}-0"));
        std::fs::create_dir_all(&run_dir).unwrap();
        std::fs::write(
            run_dir.join("events.jsonl"),
            "{\"event_type\":\"run_preflight\"}\n",
        )
        .unwrap();
        std::fs::create_dir_all(base.join(".gsa").join("orientation")).unwrap();
        std::fs::write(
            base.join(".gsa")
                .join("orientation")
                .join(format!("{a}.json")),
            "{\"orientation\":1}",
        )
        .unwrap();
        std::fs::create_dir_all(base.join(".gsa").join("compaction").join("blocks")).unwrap();
        let block = base
            .join(".gsa")
            .join("compaction")
            .join("blocks")
            .join(format!("{a}-block-0001.md"));
        std::fs::write(&block, "块#1 原文").unwrap();

        let report = sweep_session_leftovers_with(
            &base,
            Some("beef0000"),
            &[],
            true,
            crate::session::TrustPolicy::Skip,
        )
        .await;
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.swept, vec![a.to_string()]);
        assert_eq!(report.shared_moved_to.as_deref(), Some(a));

        // 活区清空（新会话起点：空台账、无前档足迹）。
        assert!(!base.join(".gsa").join("ledger").join("current.md").exists());
        assert!(
            !base
                .join(".gsa")
                .join("conversations")
                .join(format!("{a}.json"))
                .exists()
        );
        assert!(
            !base
                .join(".gsa")
                .join("orientation")
                .join(format!("{a}.json"))
                .exists()
        );
        assert!(!run_dir.exists());
        assert!(!block.exists());

        // 档案在案：v0.3 包 + footprint 逐字对账。
        let doc = read_archive_document(&base, a).expect("回卷包存在");
        assert_eq!(doc["schema"], "session-archive-package-v0.3");
        assert_eq!(doc["footprint"]["ledger"]["text"], ledger_text);
        assert_eq!(
            doc["footprint"]["orientation"]["text"],
            "{\"orientation\":1}"
        );
        assert_eq!(doc["footprint"]["blocks"][0]["text"], "块#1 原文");
        assert_eq!(doc["footprint"]["runs"][0]["id"], format!("RUN-{a}-0"));
        assert_eq!(
            doc["footprint"]["runs"][0]["files"][0]["text"],
            "{\"event_type\":\"run_preflight\"}\n"
        );
        assert_eq!(
            doc["conversation"]["messages"][0]["content"],
            "上一会话的任务"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 0cy N2：存活与当前会话不被扫；close 后再次开新会话 ⇒ 前会话被收卷。
    #[tokio::test]
    async fn hygiene_sweep_keeps_live_and_then_sweeps_closed() {
        let base = test_dir();
        let server = shadow_server();
        server
            .handle_session_new(
                "aaaa1111",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        hygiene_seed_sidecar(&base, "aaaa1111", "A 的对话");
        // 新会话 B 注册：A 存活 ⇒ 不扫（文件原样）。
        server
            .handle_session_new(
                "bbbb2222",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        assert!(
            base.join(".gsa")
                .join("conversations")
                .join("aaaa1111.json")
                .is_file()
        );
        assert!(
            !base
                .join(".gsa")
                .join("archives")
                .join("aaaa1111.json.gz")
                .is_file()
        );
        // 关闭 A ⇒ 后台归档票；等其落包，避免与随后扫描写包互撞。
        assert!(server.close_session("aaaa1111"));
        let gz = base.join(".gsa").join("archives").join("aaaa1111.json.gz");
        for _ in 0..200 {
            if gz.is_file() {
                break;
            }
            tokio::task::yield_now().await;
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // 再开 C：A 已非存活 ⇒ 被收卷（活区清空，档案仍为 v0.3 包）。
        server
            .handle_session_new(
                "cccc3333",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        assert!(
            !base
                .join(".gsa")
                .join("conversations")
                .join("aaaa1111.json")
                .is_file()
        );
        let doc = read_archive_document(&base, "aaaa1111").expect("A 回卷包");
        assert_eq!(doc["schema"], "session-archive-package-v0.3");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 0cy N3：两个候选同扫——共享件（台账＋终端日志）归 mtime 最新者；
    /// 二次扫描幂等（候选清空、零错误、不再重包）。
    #[tokio::test]
    async fn hygiene_sweep_shared_winner_and_idempotence() {
        let base = test_dir();
        hygiene_seed_sidecar(&base, "aaaabbbb", "A 对话");
        hygiene_seed_sidecar(&base, "bbbbcccc", "B 对话");
        let terminal = base.join(".gsa").join("session").join("terminal");
        std::fs::create_dir_all(&terminal).unwrap();
        std::fs::write(terminal.join("call_00_x.log"), "终端日志").unwrap();
        std::fs::create_dir_all(base.join(".gsa").join("ledger")).unwrap();
        std::fs::write(
            base.join(".gsa").join("ledger").join("current.md"),
            "[1] row\n",
        )
        .unwrap();
        let report =
            sweep_session_leftovers_with(&base, None, &[], true, crate::session::TrustPolicy::Skip)
                .await;
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(
            report.swept,
            vec!["aaaabbbb".to_string(), "bbbbcccc".to_string()]
        );
        assert_eq!(report.shared_moved_to.as_deref(), Some("bbbbcccc"));
        let doc_b = read_archive_document(&base, "bbbbcccc").unwrap();
        assert_eq!(doc_b["footprint"]["ledger"]["text"], "[1] row\n");
        assert_eq!(doc_b["footprint"]["terminal"][0]["text"], "终端日志");
        let doc_a = read_archive_document(&base, "aaaabbbb").unwrap();
        assert!(doc_a["footprint"]["ledger"].is_null());
        // 幂等：候选已清，二次扫描零动作。
        let again =
            sweep_session_leftovers_with(&base, None, &[], true, crate::session::TrustPolicy::Skip)
                .await;
        assert!(again.swept.is_empty(), "{again:?}");
        assert!(again.errors.is_empty(), "{again:?}");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 0cy N4：开关解析与归档根解析（纯函数——不触 env，免竞态）。
    #[test]
    fn hygiene_env_resolution_is_pure_and_total() {
        assert!(hygiene_enabled_from(None));
        assert!(hygiene_enabled_from(Some("1")));
        assert!(!hygiene_enabled_from(Some("0")));
        assert!(!hygiene_enabled_from(Some(" OFF ")));
        assert!(!hygiene_enabled_from(Some("false")));
        let base = Path::new("C:/ws");
        assert_eq!(
            resolve_archives_root(base, None),
            base.join(".gsa").join("archives")
        );
        assert_eq!(
            resolve_archives_root(base, Some("  ")),
            base.join(".gsa").join("archives")
        );
        assert_eq!(
            resolve_archives_root(base, Some("rel/arch")),
            base.join("rel/arch")
        );
        assert_eq!(
            resolve_archives_root(base, Some("C:/elsewhere/arch")),
            PathBuf::from("C:/elsewhere/arch")
        );
    }

    /// 0cy N5：开关关断 ⇒ 扫描为空操作、活区原样。
    #[tokio::test]
    async fn hygiene_sweep_disabled_leaves_everything() {
        let base = test_dir();
        std::fs::create_dir_all(base.join(".gsa").join("ledger")).unwrap();
        std::fs::write(base.join(".gsa").join("ledger").join("current.md"), "x").unwrap();
        let report = sweep_session_leftovers_with(
            &base,
            None,
            &[],
            false,
            crate::session::TrustPolicy::Skip,
        )
        .await;
        assert!(report.disabled);
        assert!(report.swept.is_empty());
        assert!(
            base.join(".gsa")
                .join("ledger")
                .join("current.md")
                .is_file()
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 0cy N6：footprint 归并——旧成员不丢、同 key 盘面覆盖、计数重算。
    #[test]
    fn footprint_merge_keeps_old_members_and_prefers_disk() {
        let old = serde_json::json!({
            "grill": [
                {"path": ".gsa/grill/old.jsonl", "text": "旧"},
                {"path": ".gsa/grill/dup.jsonl", "text": "旧版"}
            ],
            "runs": [
                {"id": "RUN-x-0", "path": ".gsa/runs/RUN-x-0",
                 "files": [{"name": "events.jsonl", "text": "旧事件"}]}
            ],
            "ledger": {"path": ".gsa/ledger/current.md", "text": "旧台账"},
        });
        let new = serde_json::json!({
            "grill": [{"path": ".gsa/grill/dup.jsonl", "text": "新版"}],
            "runs": [{"id": "RUN-x-1", "path": ".gsa/runs/RUN-x-1", "files": []}],
            "ledger": serde_json::Value::Null,
        });
        let merged = merge_footprint(&old, new);
        let grill = merged["grill"].as_array().unwrap();
        assert_eq!(grill.len(), 2);
        assert_eq!(grill[0]["text"], "旧");
        assert_eq!(grill[1]["text"], "新版");
        let runs = merged["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0]["files"][0]["text"], "旧事件");
        assert_eq!(merged["ledger"]["text"], "旧台账");
        assert_eq!(merged["counts"]["runs"], 2);
        assert_eq!(merged["counts"]["grill"], 2);
    }

    /// 0cy N7：回档＝删包＋按需恢复缺件（绝不覆盖）；包不可读 ⇒ 拒绝移除。
    #[tokio::test]
    async fn unarchive_restores_missing_pieces_and_refuses_unreadable() {
        let base = test_dir();
        let a = "abc12345";
        hygiene_seed_sidecar(&base, a, "会话原文");
        std::fs::create_dir_all(base.join(".gsa").join("orientation")).unwrap();
        std::fs::write(
            base.join(".gsa")
                .join("orientation")
                .join(format!("{a}.json")),
            "{\"orientation\":7}",
        )
        .unwrap();
        let report =
            sweep_session_leftovers_with(&base, None, &[], true, crate::session::TrustPolicy::Skip)
                .await;
        assert_eq!(report.swept, vec![a.to_string()]);
        assert!(
            !base
                .join(".gsa")
                .join("conversations")
                .join(format!("{a}.json"))
                .exists()
        );
        // 回档：按需恢复缺件 + 删包。
        let msg = unarchive_session_on_demand(&base, a)
            .await
            .expect("回档成功");
        assert!(msg.contains("按需恢复"), "{msg}");
        let restored = std::fs::read_to_string(
            base.join(".gsa")
                .join("conversations")
                .join(format!("{a}.json")),
        )
        .unwrap();
        assert!(restored.contains("会话原文"), "{restored}");
        let orientation = std::fs::read_to_string(
            base.join(".gsa")
                .join("orientation")
                .join(format!("{a}.json")),
        )
        .unwrap();
        assert_eq!(orientation, "{\"orientation\":7}");
        assert!(
            !base
                .join(".gsa")
                .join("archives")
                .join(format!("{a}.json.gz"))
                .exists()
        );
        // 包损坏 ⇒ 拒绝移除（宁拒不删）。
        std::fs::create_dir_all(base.join(".gsa").join("archives")).unwrap();
        std::fs::write(
            base.join(".gsa")
                .join("archives")
                .join(format!("{a}.json.gz")),
            b"not gzip",
        )
        .unwrap();
        let err = unarchive_session_on_demand(&base, a).await.unwrap_err();
        assert!(err.contains("无法解析"), "{err}");
        assert!(
            base.join(".gsa")
                .join("archives")
                .join(format!("{a}.json.gz"))
                .exists(),
            "拒绝移除"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 0cy N8：「彻底删除」扩面——定向/回放块档随删（共享件不动）。
    #[tokio::test]
    async fn delete_on_demand_removes_hygiene_faces() {
        let base = test_dir();
        let a = "d00d0001";
        hygiene_seed_sidecar(&base, a, "删除目标");
        std::fs::create_dir_all(base.join(".gsa").join("orientation")).unwrap();
        std::fs::write(
            base.join(".gsa")
                .join("orientation")
                .join(format!("{a}.json")),
            "{}",
        )
        .unwrap();
        std::fs::create_dir_all(base.join(".gsa").join("compaction").join("blocks")).unwrap();
        let clear = base
            .join(".gsa")
            .join("compaction")
            .join("blocks")
            .join(format!("{a}-clear.md"));
        std::fs::write(&clear, "clear").unwrap();
        let msg = delete_session_on_demand(&base, a).await.expect("删除成功");
        assert!(msg.contains("彻底删除"), "{msg}");
        assert!(
            !base
                .join(".gsa")
                .join("conversations")
                .join(format!("{a}.json"))
                .exists()
        );
        assert!(
            !base
                .join(".gsa")
                .join("orientation")
                .join(format!("{a}.json"))
                .exists()
        );
        assert!(!clear.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    // ── 0di（2026-10-18，ADR-0010 §14.88）：中途补充队列与撤回 ──

    fn supplement_test_dir(tag: &str) -> std::path::PathBuf {
        let base = std::env::temp_dir().join(format!(
            "orz-acp-0di-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).unwrap();
        base
    }

    fn user_msg(text: &str) -> orz_loop::gateway::model::Message {
        orz_loop::gateway::model::Message {
            role: orz_loop::gateway::model::Role::User,
            content: text.to_string(),
            tool_call_id: None,
            tool_calls: Vec::new(),
            reasoning_content: None,
            round: None,
        }
    }

    fn assistant_msg(text: &str) -> orz_loop::gateway::model::Message {
        orz_loop::gateway::model::Message {
            role: orz_loop::gateway::model::Role::Assistant,
            content: text.to_string(),
            tool_call_id: None,
            tool_calls: Vec::new(),
            reasoning_content: None,
            round: None,
        }
    }

    #[tokio::test]
    async fn queue_append_enqueues_fifo_with_depth_and_drains() {
        let base = supplement_test_dir("q-fifo");
        let server = shadow_server();
        server
            .handle_session_new(
                "sess-qfifo",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        let r = server
            .handle_queue_append("sess-qfifo", "第一条", false)
            .unwrap();
        assert_eq!(r["queued"], serde_json::json!(true));
        assert_eq!(r["depth"], serde_json::json!(1));
        server
            .handle_queue_append("sess-qfifo", "第二条", false)
            .unwrap();
        let queue = server
            .sessions
            .lock()
            .unwrap()
            .get("sess-qfifo")
            .unwrap()
            .supplement_queue
            .clone();
        assert_eq!(queue.depth(), 2);
        assert_eq!(
            queue.drain(),
            vec![
                orz_loop::era::SupplementItem::user("第一条"),
                orz_loop::era::SupplementItem::user("第二条"),
            ]
        );
        assert_eq!(queue.depth(), 0, "drain must empty the queue");
        // 未知会话 fail-closed。
        assert!(
            server
                .handle_queue_append("sess-qfifo-none", "x", false)
                .is_err()
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    // ── 0dx（2026-10-31 立项／391 批审查处置）：宿主触发面 ──

    /// 391 批（审查 P2-1）：`/checkpoint` 在途入队门拒绝**含带随行输入**
    /// 形态——此前只有裸命令被拦，带参项入队后到 loop-top 才被丢弃（设
    /// 计 §1.1「返回提示」违约）。机械位放行保持。
    #[tokio::test]
    async fn queue_append_rejects_checkpoint_command_forms() {
        let base = supplement_test_dir("q-ckpt");
        let server = shadow_server();
        server
            .handle_session_new(
                "sess-qckpt",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        assert!(
            server
                .handle_queue_append("sess-qckpt", "/checkpoint 修一下编译", false)
                .is_err(),
            "带参 /checkpoint 在途必须响亮拒绝"
        );
        assert!(
            server
                .handle_queue_append("sess-qckpt", "/checkpoint", false)
                .is_err(),
            "裸 /checkpoint 在途拒绝（390 口径保持）"
        );
        // 全角冒号拖尾（词界判空的裸命令形态）同拒。
        assert!(
            server
                .handle_queue_append("sess-qckpt", "/checkpoint：", false)
                .is_err()
        );
        // 机械位放行（来源显式声明，不参与时代分流）。
        server
            .handle_queue_append("sess-qckpt", "/checkpoint 直投", true)
            .unwrap();
        let queue = server
            .sessions
            .lock()
            .unwrap()
            .get("sess-qckpt")
            .unwrap()
            .supplement_queue
            .clone();
        assert_eq!(queue.depth(), 1, "只有机械位项入队");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 391 批（审查观察③）：idle 空 `/btw` 机械回执**不消耗 run 序号**
    /// ——判定移到 `prompt_count` 自增之前，后续真实 prompt 仍取 0 号。
    #[tokio::test]
    async fn empty_btw_receipt_preserves_run_number() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let base = supplement_test_dir("era-btw");
                let server = shadow_server();
                server
                    .handle_session_new(
                        "sess-era-btw",
                        Some(base.clone()),
                        crate::session::TrustPolicy::Skip,
                    )
                    .await
                    .unwrap();
                let r = server
                    .handle_session_prompt("sess-era-btw", "/btw")
                    .await
                    .unwrap();
                assert_eq!(r["status"], "completed");
                assert!(r["user_notice"].as_str().unwrap().contains("同时代补充"));
                let count = server
                    .sessions
                    .lock()
                    .unwrap()
                    .get("sess-era-btw")
                    .unwrap()
                    .prompt_count;
                assert_eq!(count, 0, "空 /btw 机械回执不消耗 run 序号");
                // 后续真实 prompt 仍取 0 号（无 RUN 空洞）。
                let r2 = server
                    .handle_session_prompt("sess-era-btw", "hello")
                    .await
                    .unwrap();
                assert!(
                    r2["run_id"].as_str().unwrap().ends_with("-0"),
                    "首个真实 prompt 应为 0 号 run: {r2}"
                );
                let _ = std::fs::remove_dir_all(&base);
            })
            .await;
    }

    /// 391 批（审查 P3）：ext `/checkpoint` 折叠窗口的 runs 表 RAII 占位
    /// ——占位期间 Busy（与 prompt/restore/再次 checkpoint 互斥），守卫
    /// Drop 释放后恢复可用。
    #[tokio::test]
    async fn session_checkpoint_ext_busy_marker_and_release() {
        let base = supplement_test_dir("era-ckbusy");
        let server = shadow_server();
        server
            .handle_session_new(
                "sess-ckbusy",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        server
            .runs
            .lock()
            .unwrap()
            .insert("sess-ckbusy".into(), RunInFlight::Checkpoint(0));
        let err = server
            .handle_session_checkpoint("sess-ckbusy")
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                AcpError::SessionLifecycle(crate::session_ops::SessionError::Busy { .. })
            ),
            "占位期间必须 Busy: {err:?}"
        );
        // 释放后恢复可用（空会话 → switched:false 回执而非 Busy）。
        server.runs.lock().unwrap().remove("sess-ckbusy");
        let r = server
            .handle_session_checkpoint("sess-ckbusy")
            .await
            .unwrap();
        assert_eq!(r["switched"], serde_json::json!(false));
        // 守卫不留残位。
        assert!(!server.runs.lock().unwrap().contains_key("sess-ckbusy"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn queue_append_fails_closed_on_empty_and_depth_cap() {
        let base = supplement_test_dir("q-cap");
        let server = shadow_server();
        server
            .handle_session_new(
                "sess-qcap",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        assert!(
            server.handle_queue_append("sess-qcap", "", false).is_err(),
            "empty text rejected"
        );
        let oversized = "x".repeat(crate::SUPPLEMENT_MAX_BYTES + 1);
        assert!(
            server
                .handle_queue_append("sess-qcap", &oversized, false)
                .is_err(),
            "per-message byte cap must fail closed"
        );
        let queue = server
            .sessions
            .lock()
            .unwrap()
            .get("sess-qcap")
            .unwrap()
            .supplement_queue
            .clone();
        for i in 0..crate::SUPPLEMENT_QUEUE_MAX_DEPTH {
            queue.push(&format!("m{i}")).expect("within cap");
        }
        assert!(
            server
                .handle_queue_append("sess-qcap", "overflow", false)
                .is_err(),
            "depth cap must fail closed, not silently truncate"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 0dx（2026-10-31，CONTEXT-CHECKPOINT-ERA）：队列面在途 `/checkpoint`
    /// 不受理（enqueue 点响亮拒绝）；`/btw` 项照常入队（loop-top 剥前缀）。
    #[tokio::test]
    async fn queue_append_rejects_bare_checkpoint_and_takes_btw() {
        let base = supplement_test_dir("era-qguard");
        let server = shadow_server();
        server
            .handle_session_new(
                "sess-era-q",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        let err = server
            .handle_queue_append("sess-era-q", "/checkpoint", false)
            .expect_err("bare /checkpoint rejected at enqueue");
        assert!(err.to_string().contains("checkpoint rejected"), "{err}");
        // 机械位放行同文本（机械生产者不经时代分流）。
        server
            .handle_queue_append("sess-era-q", "/checkpoint", true)
            .expect("mechanical item bypasses the era guard");
        server
            .handle_queue_append("sess-era-q", "/btw 补充", false)
            .expect("btw item queues normally");
        let sessions = server.sessions.lock().unwrap();
        let queue = sessions
            .get("sess-era-q")
            .map(|s| s.supplement_queue.clone())
            .expect("session");
        let drained = queue.drain();
        assert_eq!(drained.len(), 2);
        assert!(drained[0].mechanical, "机械位保序入队");
        assert!(!drained[1].mechanical);
        assert_eq!(drained[1].text, "/btw 补充");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 0dx：续接包时代字段（era_usage/pending_era_event）随侧车 round-trip；
    /// 旧侧车（缺字段）零迁移解析。
    #[test]
    fn conversation_sidecar_era_fields_round_trip() {
        let dir = supplement_test_dir("era-sidecar");
        let mut conv = StoredConversation::empty("sess-era-sc", Some(1_700_000_000.0));
        // persist 对空对话跳过（best-effort 语义）——带一条消息使其落盘。
        conv.messages.push(user_msg("唯一一问"));
        conv.era_usage = Some(orz_loop::era::EraUsage {
            model_calls: 7,
            prompt_tokens: 900,
        });
        conv.pending_era_event = Some(serde_json::json!({"era": 3}));
        assert!(persist_conversation_sidecar(&dir, &conv).is_ok());
        let loaded = load_conversation_sidecar(&dir, "sess-era-sc").expect("reload");
        assert_eq!(
            loaded.era_usage,
            Some(orz_loop::era::EraUsage {
                model_calls: 7,
                prompt_tokens: 900,
            })
        );
        assert_eq!(loaded.pending_era_event.as_ref().unwrap()["era"], 3);
        // 旧侧车（无字段）＝ None。
        let mut legacy = StoredConversation::empty("sess-era-sc", Some(1_700_000_000.0));
        legacy.messages.push(user_msg("唯一一问"));
        assert!(persist_conversation_sidecar(&dir, &legacy).is_ok());
        let reloaded = load_conversation_sidecar(&dir, "sess-era-sc").expect("reload legacy");
        assert_eq!(reloaded.era_usage, None);
        assert_eq!(reloaded.pending_era_event, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn seed_recall_conversation(server: &AcpServer, session_id: &str) {
        let mut sessions = server.sessions.lock().unwrap();
        let session = sessions.get_mut(session_id).unwrap();
        let continuation = session.continuation.as_mut().expect("continuation");
        continuation.messages = vec![
            user_msg("第一个问题"),
            assistant_msg("第一个回答"),
            user_msg("第二个问题"),
            assistant_msg("第二个回答"),
            user_msg("第三个问题"),
        ];
    }

    #[tokio::test]
    async fn recall_preview_lists_user_ordinals_from_sidecar_truth() {
        let base = supplement_test_dir("r-preview");
        let server = shadow_server();
        server
            .handle_session_new(
                "sess-rprev",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        seed_recall_conversation(&server, "sess-rprev");
        {
            let mut sessions = server.sessions.lock().unwrap();
            let messages = &mut sessions
                .get_mut("sess-rprev")
                .unwrap()
                .continuation
                .as_mut()
                .unwrap()
                .messages;
            messages.insert(2, user_msg("[任务状态 v0.1]\n步骤 1\n[/任务状态]"));
            messages.insert(
                4,
                user_msg("[前文上下文已压缩 v0.1]\n机械摘要\n[/前文上下文已压缩]"),
            );
        }
        let preview = server.handle_recall_preview("sess-rprev").unwrap();
        let messages = preview["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3, "three user messages");
        assert_eq!(messages[0]["ordinal"], serde_json::json!(1));
        assert_eq!(messages[0]["preview"], serde_json::json!("第一个问题"));
        assert_eq!(messages[2]["ordinal"], serde_json::json!(3));
        assert_eq!(preview["total_messages"], serde_json::json!(7));
        // Recall ordinal 2 must target the second real user message, not a
        // persisted mechanical Role::User block.
        let recalled = server.handle_recall("sess-rprev", 2).unwrap();
        assert_eq!(recalled["recall_text"], serde_json::json!("第二个问题"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn recall_truncates_persists_sidecar_and_returns_recall_text() {
        let base = supplement_test_dir("r-trunc");
        let server = shadow_server();
        server
            .handle_session_new(
                "sess-rtrunc",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        seed_recall_conversation(&server, "sess-rtrunc");
        let r = server.handle_recall("sess-rtrunc", 2).unwrap();
        assert_eq!(r["recalled"], serde_json::json!(true));
        assert_eq!(r["recall_text"], serde_json::json!("第二个问题"));
        assert_eq!(r["removed_messages"], serde_json::json!(3));
        assert_eq!(r["remaining_messages"], serde_json::json!(2));
        // 会话内续接包已截断。
        let remaining = server
            .sessions
            .lock()
            .unwrap()
            .get("sess-rtrunc")
            .unwrap()
            .continuation
            .as_ref()
            .unwrap()
            .messages
            .len();
        assert_eq!(remaining, 2);
        // 侧车立即落盘且带 recall_log 审计行。
        let sidecar = base
            .join(".gsa")
            .join("conversations")
            .join("sess-rtr.json");
        assert!(sidecar.exists(), "recall must persist the sidecar");
        let stored: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&sidecar).unwrap()).unwrap();
        let log = stored["recall_log"].as_array().unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0]["ordinal"], serde_json::json!(2));
        assert_eq!(log[0]["removed_messages"], serde_json::json!(3));
        assert_eq!(log[0]["remaining_messages"], serde_json::json!(2));
        // 越界 ordinal fail-closed（不静默钳位），且失败不清空会话。
        let err = server.handle_recall("sess-rtrunc", 9).unwrap_err();
        assert!(matches!(err, AcpError::InvalidRequest(_)));
        assert_eq!(
            server
                .sessions
                .lock()
                .unwrap()
                .get("sess-rtrunc")
                .unwrap()
                .continuation
                .as_ref()
                .unwrap()
                .messages
                .len(),
            2,
            "failed recall must not clear the continuation"
        );
        server
            .handle_queue_append("sess-rtrunc", "失败撤回后仍应保留", false)
            .unwrap();
        assert!(server.handle_recall("sess-rtrunc", 9).is_err());
        assert_eq!(
            server
                .sessions
                .lock()
                .unwrap()
                .get("sess-rtrunc")
                .unwrap()
                .supplement_queue
                .depth(),
            1,
            "failed recall must not clear queued supplements"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn recall_drops_queued_supplements_and_counts_them() {
        let base = supplement_test_dir("r-drop");
        let server = shadow_server();
        server
            .handle_session_new(
                "sess-rdrop",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        seed_recall_conversation(&server, "sess-rdrop");
        server
            .handle_queue_append("sess-rdrop", "未投递补充一", false)
            .unwrap();
        server
            .handle_queue_append("sess-rdrop", "未投递补充二", false)
            .unwrap();
        let r = server.handle_recall("sess-rdrop", 1).unwrap();
        assert_eq!(r["dropped_supplements"], serde_json::json!(2));
        let depth = server
            .sessions
            .lock()
            .unwrap()
            .get("sess-rdrop")
            .unwrap()
            .supplement_queue
            .depth();
        assert_eq!(depth, 0, "recall must clear undelivered supplements");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn recall_is_rejected_while_a_run_is_in_flight() {
        let base = supplement_test_dir("r-busy");
        let server = shadow_server();
        server
            .handle_session_new(
                "sess-rbusy",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        seed_recall_conversation(&server, "sess-rbusy");
        server.runs.lock().unwrap().insert(
            "sess-rbusy".to_string(),
            RunInFlight::Prompt(tokio_util::sync::CancellationToken::new()),
        );
        let err = server.handle_recall("sess-rbusy", 1).unwrap_err();
        assert!(
            matches!(err, AcpError::InvalidRequest(ref m) if m.contains("in flight")),
            "recall must be idle-only: {err:?}"
        );
        // run 仍在册（guard 提前返回未动 runs 表）。
        assert!(server.runs.lock().unwrap().contains_key("sess-rbusy"));
        let preview_err = server.handle_recall_preview("sess-rbusy").unwrap_err();
        assert!(
            matches!(preview_err, AcpError::InvalidRequest(ref m) if m.contains("in flight")),
            "preview must use the same idle gate: {preview_err:?}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn queue_append_is_rejected_during_restore_or_recall() {
        let base = supplement_test_dir("q-restore-busy");
        let server = shadow_server();
        server
            .handle_session_new(
                "sess-qrestore",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        server
            .runs
            .lock()
            .unwrap()
            .insert("sess-qrestore".to_string(), RunInFlight::Restore(0));
        let err = server
            .handle_queue_append("sess-qrestore", "不得落到撤回后的分支", false)
            .unwrap_err();
        assert!(matches!(err, AcpError::InvalidRequest(ref m) if m.contains("restore or recall")));
        assert_eq!(
            server
                .sessions
                .lock()
                .unwrap()
                .get("sess-qrestore")
                .unwrap()
                .supplement_queue
                .depth(),
            0
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn recall_persist_failure_keeps_conversation_and_queue() {
        let base = supplement_test_dir("r-persist-fail");
        let server = shadow_server();
        server
            .handle_session_new(
                "sess-rpersist",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        seed_recall_conversation(&server, "sess-rpersist");
        server
            .handle_queue_append("sess-rpersist", "落盘失败时不得丢", false)
            .unwrap();
        std::fs::remove_dir_all(&base).unwrap();
        std::fs::write(&base, b"not a directory").unwrap();

        let err = server.handle_recall("sess-rpersist", 2).unwrap_err();
        assert!(
            matches!(err, AcpError::Host(ref m) if m.contains("durable conversation write failed"))
        );
        let sessions = server.sessions.lock().unwrap();
        let session = sessions.get("sess-rpersist").unwrap();
        assert_eq!(session.continuation.as_ref().unwrap().messages.len(), 5);
        assert_eq!(session.supplement_queue.depth(), 1);
        drop(sessions);
        std::fs::remove_file(&base).unwrap();
    }

    #[tokio::test]
    async fn recall_to_empty_conversation_persists_sidecar_with_log() {
        let base = supplement_test_dir("r-empty");
        let server = shadow_server();
        server
            .handle_session_new(
                "sess-rempty",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        seed_recall_conversation(&server, "sess-rempty");
        // 撤回 ordinal 1＝截到首条用户消息之前＝空会话（首条即 messages[0]）。
        let r = server.handle_recall("sess-rempty", 1).unwrap();
        assert_eq!(r["remaining_messages"], serde_json::json!(0));
        // 空会话再撤＝越界 fail-closed。
        assert!(matches!(
            server.handle_recall("sess-rempty", 1).unwrap_err(),
            AcpError::InvalidRequest(_)
        ));
        // 空消息面必须落盘（撤回面在案——否则重启复活已撤回尾巴）。
        let sidecar = base
            .join(".gsa")
            .join("conversations")
            .join("sess-rem.json");
        assert!(sidecar.exists(), "recalled-empty conversation must persist");
        let stored: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&sidecar).unwrap()).unwrap();
        assert_eq!(stored["messages"].as_array().unwrap().len(), 0);
        assert_eq!(stored["recall_log"].as_array().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn ext_method_routes_orz_methods_and_rejects_unknown() {
        let base = supplement_test_dir("ext-route");
        let server = std::sync::Arc::new(shadow_server());
        server
            .handle_session_new(
                "sess-ext",
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
            )
            .await
            .unwrap();
        let handler =
            StdioAgentHandler::with_trust_policy(server.clone(), crate::session::TrustPolicy::Skip);
        // 未知 orz/* 方法 → method_not_found（现役 ext 语义）。
        let unknown = acp::ClientRequest::ExtMethodRequest(acp::ExtRequest::new(
            "orz/nope",
            serde_json::value::RawValue::from_string("{}".to_string())
                .unwrap()
                .into(),
        ));
        let err = handler
            .handle_request(unknown)
            .await
            .expect_err("unknown ext method must be method-not-found");
        assert_eq!(err.code, acp::ErrorCode::MethodNotFound);
        // queue_append 经 ext 面路由到 server handler。
        let queue = acp::ClientRequest::ExtMethodRequest(acp::ExtRequest::new(
            "orz/queue_append",
            serde_json::value::RawValue::from_string(
                r#"{"session_id":"sess-ext","text":"经 ext 投递"}"#.to_string(),
            )
            .unwrap()
            .into(),
        ));
        let resp = handler
            .handle_request(queue)
            .await
            .expect("ext queue_append");
        let acp::AgentResponse::ExtMethodResponse(ext) = resp else {
            panic!("expected ExtMethodResponse");
        };
        let value: serde_json::Value = serde_json::from_str(ext.0.get()).unwrap();
        assert_eq!(value["queued"], serde_json::json!(true));
        assert_eq!(value["depth"], serde_json::json!(1));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 318 P0-4: session/load must not run the 0cy sweep.
    #[tokio::test]
    async fn session_load_does_not_sweep_sibling_sessions() {
        let base = test_dir();
        let a = "aaaaaaaa-1111-2222-3333-444455556666";
        let b = "bbbbbbbb-1111-2222-3333-444455556666";
        for id in [a, b] {
            let mut conversation = StoredConversation::empty(id, None);
            conversation.messages.push(Message {
                role: Role::User,
                content: "keep me".to_string(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                reasoning_content: None,
                round: None,
            });
            persist_conversation_sidecar(&base, &conversation).unwrap();
        }
        let runs = base.join(".gsa").join("runs");
        std::fs::create_dir_all(runs.join("RUN-aaaaaaaa-0")).unwrap();
        std::fs::create_dir_all(runs.join("RST-aaaaaaaa-0")).unwrap();
        std::fs::create_dir_all(runs.join(format!("RUN-{}-0", &b[..8]))).unwrap();
        std::fs::create_dir_all(runs.join(format!("RST-{}-0", &b[..8]))).unwrap();

        let server = shadow_server_with_gateway(Arc::new(FakeProvider::new(vec![])));
        server
            .handle_session_load_with_options(
                b,
                base.clone(),
                crate::session::TrustPolicy::Skip,
                Default::default(),
                true,
            )
            .await
            .unwrap();

        assert!(
            base.join(".gsa")
                .join("conversations")
                .join("aaaaaaaa.json")
                .exists(),
            "sibling sidecar must survive session/load"
        );
        assert!(
            runs.join("RUN-aaaaaaaa-0").exists(),
            "sibling run directory must survive session/load"
        );
        let sessions = server
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let loaded = sessions.get(b).expect("loaded session present");
        assert_eq!(loaded.prompt_count, 1);
        assert_eq!(loaded.restore_count, 1);
        drop(sessions);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 340：真机 c23e0aaa 形态——conversation 内为短 id，而两份独立伴随
    /// 侧车都保留相同完整 UUID。显式 load 可在持有 lease 后把 conversation
    /// 原地规范化，并清除 closed 标记；不得要求用户手改 `.gsa`。
    #[tokio::test]
    async fn session_load_migrates_legacy_short_id_when_both_companions_agree() {
        let base = test_dir();
        let short = "c23e0aaa";
        let full = "c23e0aaa-e752-4215-9a4f-0e435ff09b6a";
        let mut conversation = StoredConversation::empty(short, None);
        conversation.messages.push(Message {
            role: Role::User,
            content: "legacy identity".to_string(),
            tool_call_id: None,
            tool_calls: Vec::new(),
            reasoning_content: None,
            round: None,
        });
        persist_conversation_sidecar(&base, &conversation).unwrap();
        persist_orientation_sidecar(&base, full, &OrientationSessionState::new(full));
        persist_activation_sidecar(&base, full, &StoredActivationSnapshot::for_session(full));
        write_session_closed_marker(&base, full, crate::session_ops::CloseReason::UserClose)
            .unwrap();

        let server = shadow_server_with_gateway(Arc::new(FakeProvider::new(vec![])));
        server
            .handle_session_load_with_options(
                full,
                base.clone(),
                crate::session::TrustPolicy::Skip,
                Default::default(),
                true,
            )
            .await
            .unwrap();

        let migrated = load_conversation_sidecar(&base, full).expect("canonical sidecar");
        assert_eq!(migrated.session_id, full);
        assert_eq!(migrated.messages.len(), 1);
        let owner: SessionPrefixOwner =
            serde_json::from_slice(&std::fs::read(session_prefix_owner_path(&base, full)).unwrap())
                .unwrap();
        assert_eq!(owner.session_id, full, "legacy identity becomes the owner");
        assert!(
            server
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(full)
        );
        assert!(!session_closed_marker_path(&base, full).is_file());
        drop(server);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 2026-10-23 真机 c23e0aaa 恢复阻塞钉：侧车文件在盘但**解析失败**
    /// （RLI 快照 NaN→null 毒化信封）时，`session/load` 必须报侧车损坏
    /// （Host 面、带 serde 证据），**不得**伪装成 `SessionNotFound`——前端
    /// 会把后者渲染成「该会话已删除或从未创建」，文案撒谎且误导修复方向。
    #[tokio::test]
    async fn session_load_reports_corrupt_sidecar_not_missing() {
        let base = test_dir();
        let session = "c23e0aaa";
        let path = conversation_sidecar_path(&base, session);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{\"schema_version\":\"0.2.0-draft\",\"session_id\":").unwrap();

        let server = shadow_server_with_gateway(Arc::new(FakeProvider::new(vec![])));
        let error = server
            .handle_session_load_with_options(
                session,
                base.clone(),
                crate::session::TrustPolicy::Skip,
                Default::default(),
                true,
            )
            .await
            .expect_err("corrupt sidecar must fail the load");
        drop(server);
        let message = error.to_string();
        assert!(
            message.contains("侧车损坏"),
            "error must name the corrupt sidecar, got: {message}"
        );
        // 证据必须落到具体解析错误，供用户拿去对照修复。
        let parse_error =
            conversation_sidecar_parse_error(&base, session).expect("file exists but unparseable");
        assert!(
            message.contains(&parse_error),
            "error must embed the serde evidence: {message}"
        );
        // 文件必须原样保留（fail-closed，不自动改写）。
        assert!(path.is_file(), "corrupt sidecar must not be rewritten");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 340 安全钉：只有短前缀、或两份伴随侧车互相冲突，都不足以证明完整
    /// 身份；load 必须 not_found 且不得重写 conversation。
    #[tokio::test]
    async fn session_load_refuses_legacy_short_id_when_companions_disagree() {
        let base = test_dir();
        let short = "c23e0aaa";
        let full = "c23e0aaa-e752-4215-9a4f-0e435ff09b6a";
        let mut conversation = StoredConversation::empty(short, None);
        conversation.messages.push(Message {
            role: Role::User,
            content: "do not attach by prefix".to_string(),
            tool_call_id: None,
            tool_calls: Vec::new(),
            reasoning_content: None,
            round: None,
        });
        persist_conversation_sidecar(&base, &conversation).unwrap();
        persist_orientation_sidecar(&base, full, &OrientationSessionState::new(full));
        let conflicting = "c23e0aaa-0000-0000-0000-000000000000";
        persist_activation_sidecar(
            &base,
            full,
            &StoredActivationSnapshot::for_session(conflicting),
        );

        let server = shadow_server_with_gateway(Arc::new(FakeProvider::new(vec![])));
        let error = server
            .handle_session_load_with_options(
                full,
                base.clone(),
                crate::session::TrustPolicy::Skip,
                Default::default(),
                true,
            )
            .await
            .expect_err("conflicting companion identity must be refused");
        assert!(
            matches!(error, AcpError::InvalidRequest(ref detail) if detail.contains("session prefix collision")),
            "conflicting durable identities must fail closed: {error}"
        );
        let unchanged = serde_json::from_str::<StoredConversation>(
            &std::fs::read_to_string(conversation_sidecar_path(&base, full)).unwrap(),
        )
        .unwrap();
        assert_eq!(unchanged.session_id, short);
        assert!(
            !server
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(full)
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 329 钉（328 §6.5）：交互式 `session/new` 不触发 0cy 收卷——点「新建
    /// 会话」不得收卷兄弟会话足迹；sweep 只留给启动侧扫描/显式维护命令。
    #[tokio::test]
    async fn interactive_session_new_does_not_sweep_sibling_sessions() {
        let base = test_dir();
        let sibling = "dddddddd-1111-2222-3333-444455556666";
        let fresh = "eeeeeeee-1111-2222-3333-444455556666";
        hygiene_seed_sidecar(&base, sibling, "keep me");
        let runs = base.join(".gsa").join("runs");
        std::fs::create_dir_all(runs.join(format!("RUN-{}-0", &sibling[..8]))).unwrap();

        let server = shadow_server_with_gateway(Arc::new(FakeProvider::new(vec![])));
        server
            .handle_session_new_with_options_no_sweep(
                fresh,
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
                Default::default(),
                true,
            )
            .await
            .unwrap();

        assert!(
            base.join(".gsa")
                .join("conversations")
                .join(format!("{}.json", &sibling[..8]))
                .exists(),
            "interactive session/new must not sweep a sibling sidecar"
        );
        assert!(
            runs.join(format!("RUN-{}-0", &sibling[..8])).exists(),
            "interactive session/new must not remove a sibling run directory"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 恢复修复钉子：归档会话（活区无侧车）的 `session/load` 自动按回档
    /// 语义补回侧车，且装载时把旧重构产物里的孤立 tool_calls 修掉——不再
    /// 要求用户先「存档」再「回档」，也不再让下一条 prompt 撞 provider 的
    /// “tool_calls must be followed by tool messages”。
    #[tokio::test]
    async fn session_load_materializes_archive_and_repairs_tool_pairing() {
        let base = test_dir();
        let session = "cccccccc-1111-2222-3333-444455556666";
        let session8 = &session[..8];
        let mut conversation = StoredConversation::empty(session, Some(1_700_000_000.0));
        conversation.messages = vec![
            Message {
                role: Role::User,
                content: "历史问题".to_string(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                reasoning_content: None,
                round: None,
            },
            Message {
                role: Role::Assistant,
                content: String::new(),
                tool_call_id: None,
                tool_calls: vec![ToolCall {
                    name: "read_file".to_string(),
                    arguments: serde_json::json!({"target_file": "a.md"}),
                    call_id: "c1".to_string(),
                }],
                reasoning_content: None,
                round: None,
            },
            Message {
                role: Role::Assistant,
                content: "历史回答".to_string(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                reasoning_content: None,
                round: None,
            },
        ];
        let raw = serde_json::to_vec(&conversation).unwrap();
        let envelope =
            build_archive_envelope(Some(&raw), &serde_json::json!({}), None).expect("envelope");
        let archives = base.join(".gsa").join("archives");
        std::fs::create_dir_all(&archives).unwrap();
        let package = archives.join(format!("{session8}.json.gz"));
        let mut encoder = GzEncoder::new(
            std::fs::File::create(&package).unwrap(),
            Compression::default(),
        );
        encoder.write_all(&envelope).unwrap();
        encoder.finish().unwrap();

        let server = shadow_server_with_gateway(Arc::new(FakeProvider::new(vec![])));
        let response = server
            .handle_session_load_with_options(
                session,
                base.clone(),
                crate::session::TrustPolicy::Skip,
                Default::default(),
                false,
            )
            .await
            .expect("archived session loads");
        assert_eq!(response["status"], "loaded");
        assert!(!package.exists(), "load 自动回档后归档包应移除");
        let stored = load_conversation_sidecar(&base, session).expect("materialized sidecar");
        // 0dq P0-2：归档里存过工具输出，整条没回应＝真中断——声明与事实结果
        // 都保留（user / 声明 / 未回收结果 / 历史回答），不再是"空声明被剥离"。
        assert_eq!(stored.messages.len(), 4, "声明＋未回收事实结果成对保留");
        assert_eq!(stored.messages[1].tool_calls.len(), 1);
        assert_eq!(stored.messages[2].role, Role::Tool);
        assert_eq!(stored.messages[2].tool_call_id.as_deref(), Some("c1"));
        assert!(
            stored.messages[2].content.contains("[上次 run 中断]"),
            "未回收结果须写明中断事实: {}",
            stored.messages[2].content
        );
        assert_eq!(stored.messages[3].content, "历史回答");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn run_dir_session_splits_from_the_right() {
        assert_eq!(
            run_dir_session("RUN-thr-1a2b-0").as_deref(),
            Some("thr-1a2b")
        );
        assert_eq!(
            run_dir_session("RUN-5e55ca11-0").as_deref(),
            Some("5e55ca11")
        );
        assert_eq!(
            run_dir_session("RUN-CLI-abcdef12").as_deref(),
            Some("abcdef12")
        );
        assert_eq!(run_dir_session("ARC-5e55ca11-0"), None);
        assert_eq!(run_dir_session("RUN-PLAN-1-0"), None);
        assert_eq!(run_dir_session("RUN-5e55ca11-x"), None);
    }

    #[test]
    fn prompt_inflight_guard_releases_on_drop_and_disarms() {
        let runs: Arc<Mutex<HashMap<String, RunInFlight>>> = Arc::new(Mutex::new(HashMap::new()));
        {
            let _guard = PromptInflightGuard::new(
                &runs,
                "sess-guard",
                tokio_util::sync::CancellationToken::new(),
            )
            .unwrap();
            assert!(runs.lock().unwrap().contains_key("sess-guard"));
        }
        assert!(!runs.lock().unwrap().contains_key("sess-guard"));

        {
            let mut guard = PromptInflightGuard::new(
                &runs,
                "sess-guard-2",
                tokio_util::sync::CancellationToken::new(),
            )
            .unwrap();
            runs.lock().unwrap().remove("sess-guard-2");
            guard.disarm();
        }
        assert!(!runs.lock().unwrap().contains_key("sess-guard-2"));
    }

    #[test]
    fn session_lease_is_exclusive_and_released_on_drop() {
        let base = test_dir();
        let first = acquire_session_lease(&base, "sess-lease").unwrap();
        assert!(acquire_session_lease(&base, "sess-lease").is_err());
        assert!(leased_sessions(&base).iter().any(|s| s == "sess-lea"));
        drop(first);
        assert!(acquire_session_lease(&base, "sess-lease").is_ok());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn colliding_full_session_ids_fail_closed_before_shared_sidecar_access() {
        let base = test_dir();
        let first = "aaaaaaaa-1111-2222-3333-444455556666";
        let collision = "aaaaaaaa-9999-8888-7777-666655554444";
        let server_a = shadow_server_with_gateway(Arc::new(FakeProvider::new(vec![])));
        server_a
            .handle_session_new_with_options_no_sweep(
                first,
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
                Default::default(),
                true,
            )
            .await
            .expect("first id owns its s8 namespace");

        let mut conversation = StoredConversation::empty(first, None);
        conversation.messages.push(Message {
            role: Role::User,
            content: "owned history".to_string(),
            tool_call_id: None,
            tool_calls: Vec::new(),
            reasoning_content: None,
            round: None,
        });
        persist_conversation_sidecar(&base, &conversation).unwrap();
        let before = std::fs::read(conversation_sidecar_path(&base, first)).unwrap();

        let server_b = shadow_server_with_gateway(Arc::new(FakeProvider::new(vec![])));
        let load_error = server_b
            .handle_session_load_with_options(
                collision,
                base.clone(),
                crate::session::TrustPolicy::Skip,
                Default::default(),
                true,
            )
            .await
            .expect_err("colliding load must fail before reading/materializing shared state");
        assert!(
            load_error.to_string().contains("session prefix collision"),
            "{load_error}"
        );
        assert_eq!(
            std::fs::read(conversation_sidecar_path(&base, first)).unwrap(),
            before,
            "rejected load must not alter the owner's sidecar"
        );
        let error = server_b
            .handle_session_new_with_options_no_sweep(
                collision,
                Some(base.clone()),
                crate::session::TrustPolicy::Skip,
                Default::default(),
                true,
            )
            .await
            .expect_err("same-s8 different full id must be rejected");
        assert!(
            error.to_string().contains("session prefix collision"),
            "{error}"
        );
        assert_eq!(
            std::fs::read(conversation_sidecar_path(&base, first)).unwrap(),
            before,
            "rejected attachment must not overwrite the owner's sidecar"
        );
        assert!(
            !server_b
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(collision)
        );
        drop(server_a);
        drop(server_b);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn concurrent_colliding_full_ids_choose_exactly_one_prefix_owner() {
        let base = test_dir();
        let first = "bbbbbbbb-1111-2222-3333-444455556666";
        let collision = "bbbbbbbb-9999-8888-7777-666655554444";
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let ((a, lease_a), (b, lease_b)) = std::thread::scope(|scope| {
            let barrier_a = Arc::clone(&barrier);
            let base_a = base.clone();
            let a = scope.spawn(move || {
                let lease = acquire_session_lease(&base_a, first).unwrap();
                barrier_a.wait();
                (claim_session_prefix(&base_a, first), lease)
            });
            let barrier_b = Arc::clone(&barrier);
            let base_b = base.clone();
            let b = scope.spawn(move || {
                let lease = acquire_session_lease(&base_b, collision).unwrap();
                barrier_b.wait();
                (claim_session_prefix(&base_b, collision), lease)
            });
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_ne!(a.is_ok(), b.is_ok(), "exactly one colliding claim may win");
        let (expected, loser, winning_lease) = if let Err(error) = a {
            drop(lease_a);
            (collision, error, lease_b)
        } else {
            drop(lease_b);
            (first, b.unwrap_err(), lease_a)
        };
        assert!(
            loser.to_string().contains("session prefix collision"),
            "{loser}"
        );

        let owner: SessionPrefixOwner = serde_json::from_slice(
            &std::fs::read(session_prefix_owner_path(&base, first)).unwrap(),
        )
        .unwrap();
        assert_eq!(owner.session_id, expected);
        assert_eq!(
            usize::from(session_lease_held_elsewhere(&base, first))
                + usize::from(session_lease_held_elsewhere(&base, collision)),
            1,
            "only the winning attachment may retain a live full-id lease"
        );
        drop(winning_lease);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn sweep_keeps_sessions_leased_by_another_attachment() {
        let base = test_dir();
        let a = "aaaaaaaa-1111-2222-3333-444455556666";
        let mut conversation = StoredConversation::empty(a, None);
        conversation.messages.push(Message {
            role: Role::User,
            content: "leased sibling".to_string(),
            tool_call_id: None,
            tool_calls: Vec::new(),
            reasoning_content: None,
            round: None,
        });
        persist_conversation_sidecar(&base, &conversation).unwrap();
        let _lease = acquire_session_lease(&base, a).unwrap();
        let report = sweep_session_leftovers_with(
            &base,
            Some("bbbbbbbb-1111-2222-3333-444455556666"),
            &[],
            true,
            crate::session::TrustPolicy::Skip,
        )
        .await;
        assert!(!report.swept.iter().any(|s| s == "aaaaaaaa"));
        assert!(
            base.join(".gsa")
                .join("conversations")
                .join("aaaaaaaa.json")
                .exists()
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
