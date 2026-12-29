//! Journal event types — the data model for append-only hash-chained events.
//!
//! Mirrors `runtime/run-event-v0.1.schema.json` and (for the v0.2 track)
//! `runtime/run-event-v0.2.schema.json` from the Python reference spec.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Terminal event types that close a journal (no further events permitted).
pub const TERMINAL_EVENTS: &[EventType] = &[
    EventType::RunFinished,
    EventType::RunFailed,
    EventType::RunCancelled,
    EventType::RunInvalidated,
    // FUS-HOST-RESOURCE-SAFETY §4.3 (2026-09-12, 0z S2): the explicit
    // terminal shape for the two abnormal endings this design owns —
    // `resource_exhausted` (hard tier) and `journal_degraded` (the audit
    // chain starved). Design 判据 6: under ENOSPC the run still yields an
    // enumerable terminal shape — `run_terminated` on the chain or the
    // `TERMINAL.json` sidecar, never a silent death.
    EventType::RunTerminated,
];

/// All event types in the run lifecycle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventType {
    // Lifecycle
    RunPreflight,
    RunStarted,
    RunFinished,
    RunFailed,
    RunCancelled,
    RunInvalidated,
    // FUS-HOST-RESOURCE-SAFETY §4.3/§5 (2026-09-12, 0z S2): explicit terminal
    // shape for resource-exhausted and journal-degraded endings (design §6
    // 判据 6). Terminal — appended to `TERMINAL_EVENTS` above.
    RunTerminated,

    // FUS-HOST-RESOURCE-SAFETY §5 (2026-09-12, 0z S2): the host-resource
    // fact families. Tiers/limits use the snake_case machine keys decided in
    // S1 (`normal` / `watch` / `soft` / `reclaim_direct` / `hard` / `unknown`).
    /// Low-frequency readings face — one row per tier transition (design §4.5,
    /// §5 "低频，跨档才落").
    HostResourceSnapshot,
    /// Pre-dispatch refusal of a heavy action (gate §4.1 / soft 档) — readings
    /// plus the action class; the tool result envelope stays the model face.
    HostResourceDenied,
    /// Hard tier triggered: the pre-kill audit row (§4.8 表 1: planned with
    /// the call_id set about to be killed) and the post-kill row.
    ResourceExhausted,
    /// Orphan reaping audit — planned row first, then the reaped row
    /// (design §4.2 sweep, §4.8 表 2).
    ProcessTreeReaped,
    /// Reclaim audit — written BEFORE any deletion touches disk (design
    /// §4.6 四纪律 1; `outcome ∈ pending_delete / permanent / rejected`).
    ReclaimPerformed,
    /// A tool call hit a kernel-enforced Job ceiling (design §4.7 失败语义:
    /// the failure is labeled, never silent).
    ResourceLimitHit,

    // Prompt/model
    PromptSubmitted,
    ModelRequest,
    ModelResponseReceived,
    ModelOutput,
    // ORZ-CACHE-CONTEXT-COST (2026-08-15, ADR-0010 §3.5 条6/§14.9): the
    // model-request header (system + tools + config) changed or was first
    // observed — journaled so a prefix-cache miss is attributable and probe
    // flips can be cross-checked against the actual request shape.
    RequestHeaderChange,

    // ACP lifecycle
    AcpInitialize,
    AcpSessionCreated,

    // Tool
    ToolProposal,
    PermissionRequested,
    PermissionDecision,
    ToolStarted,
    ToolCompleted,
    // THIN-HARNESS-REDESIGN-V2 §9.7 (2026-08-29 S5-2): a terminal command
    // auto-backgrounded at the 300s report point — the mid-run status
    // (运行时长/进程状态/输出活跃度/落盘指针) journaled between the call's
    // ToolStarted and ToolCompleted (v0.2 track only; at most one per
    // call_id).
    ToolRunning,

    // 354a T4b（0dr，2026-10-25，设计稿 §4.5①/§7.5 预算内）：在途工具
    // 墙钟心跳——tool_started 后每 N 秒（默认 20s，0=禁用）若无完成事实
    // 即落一条（payload: tool/call_id/elapsed_ms），使「启动即静默」的
    // 挂死工具在 journal 留下活跃度轨迹（B 暴露失败；模型面零注入）。
    // 无法官族、无 Python 镜像新族（prompt_submitted／supplement_delivered
    // 同姿态）：每 call_id 多条合法（每 N s 一条），payload 形状由 schema
    // 钉死，时间线投影（inspect run）按 started→heartbeats→completed 聚合。
    ToolHeartbeat,

    // TER T0.2/T1.9 (2026-09-03/04, TODO2 T0.2 §2 / 设计稿 §3.3): F6 push
    // 档机械注入留痕——剩余评测墙钟跨 <600/<300/<120s 阈值时记一条
    // （payload: remaining_seconds / rounds_used / threshold_seconds；
    // 默认 off，PUSH→PULL 例外）。verifier 每 run ≤4 次、remaining 严格
    // 小于 threshold。
    BudgetCueInjected,

    // Assurance
    OrientationCheckpoint,
    ToolAvailabilityCheck,
    ToolBeliefStagnation,
    InstructionProvenanceGate,
    GateDecision,

    // Inquiry gates (Phase 3, §4.6 wiring — mirrors run-event schema).
    // `NeutralInquiry` and `RetrievalCompletionCheck` are RETIRED on the v0.2
    // track (ADR-0010 §5.1/§11.2 — the mixed-counter inquiry mechanism is
    // gone, GAP-INQUIRY-SPLIT); the variants stay for v0.1 journal replay.
    // The v0.2 producer must never write them (EventWriter asserts).
    NeutralInquiry,
    CounterexampleGate,
    RetrievalCompletionCheck,

    // GAP-INQUIRY-SPLIT (2026-08-09): v0.2 mechanism events (ADR-0010 §5.1).
    // `DiagnosticCoverageCheckpoint` and `CheckpointResponse` are RETIRED on
    // the v0.2 track (P2-11 DC 清理 2026-08-31 — the diagnostic-coverage
    // forced-template mechanism is deleted, MODEL-RESIDUAL-PRESSURE-FOLLOWUP
    // 裁决 2); the variants stay for historical journal replay and the v0.2
    // producer must never write them.
    DiagnosticCoverageCheckpoint,
    CheckpointResponse,
    InformationSufficiencyAssessment,
    RetrievalParentDisposition,
    RetrievalCloseRecord,

    // GAP-RETRIEVAL-TOOLS (2026-08-10): retrieval mode authority (§3.7.1),
    // structured result commit (§3.3.3) and cross-run activation restore
    // (§3.3) — all three are non-terminal v0.2 mechanism events.
    // 0t (2026-09-09, ADR-0010 §14.65 / v1.65): `RetrievalModeTransition`
    // 生产者侧退役——事件类型保留（旧 v0.2 刊只读回放；schema 枚举不收缩），
    // 新 run 不再产出（三值检索模式 γ 整体退役）。
    RetrievalModeTransition,
    RetrievalResultCommitted,
    RetrievalActivationRestored,
    /// 0t (2026-09-09, ADR-0010 §14.65 / v1.65): 浏览器启动/探活尝试事实
    /// 事件——success/failure + 真实原因（三值模式退役后浏览器可用性纯
    /// 事件事实化）。v0.2 非终态机制事件。
    BrowserLaunchResult,
    // 0ac S3①-b (2026-09-14, IMMEDIATE_RESULT_DELIVERY_AND_STREAMING_
    // RETRIEVAL_DESIGN §5/§9/§10.3①): 即时结果回报三事件面——S2 落契约
    // （schema / registry / 法官族 / fixtures），S3①-b 落产品码写点。
    // ① `RetrievalProgress`：检索通道判活/进度/失败到达面
    //   （dispatched/channel_alive/progress/no_progress/failed/finished +
    //   五稳定码，双路径 retrieval_path）；
    // ② `RetrievalResultSegment`：每个结果项/段到达即入账的到达面
    //   （与 `RetrievalResultCommitted` 账本提交面分立）；
    // ③ `ResultDelivered`：框架→模型投递审计面（来源 / 边界 B1–B3 /
    //   投递方式 / I1–I3 分级 / 抑制原因 / 去重键）。
    // 三型均为 v0.2 非终态机制事件。
    RetrievalProgress,
    RetrievalResultSegment,
    ResultDelivered,
    // MECHANICAL-AUDIT-LAYER (2026-08-24, ADR-0010 §14.39 / BACKLOG 0g):
    // 机械审查层轻量事件留痕——每次对象键覆盖写（含 step/契约类检查）以
    // `{kind, payload:{key, round, summary, anomaly}}` 记一条，供回放与
    // 验证；报告块本身不进归档（与 counterexample 注入同语义）。
    MechanicalAuditUpdate,

    // ACAF Slice 1 (ADR-0011 §4.2/§4.6): control-ticket lifecycle — issued /
    // consumed / rejected. All three are non-terminal v0.2 mechanism events
    // journaled by the controller's control producers.
    ControlTicketIssued,
    ControlTicketConsumed,
    ControlTicketRejected,

    // A6 explicit context compaction (2026-08-08 — controller-written;
    // mirrors run-event schema)
    ContextCompressed,
    // 0dx（2026-10-31，CONTEXT-CHECKPOINT-ERA）：时代边界事件——会话内
    // 检查点时代切换的落账面。载荷＝被关闭时代号／边界轮／触发来源／边界
    // 时间戳／单块档案指针（路径+digest+轮次）＋LIF/RLI 特征快照与本时代
    // 用量（**入账不入面**——裁决 7 用户终裁：P7 本线不写模型面＋0cp S4
    // 提醒面事实死亡＋D7 域特征无行为差异面）。纯机械切换、零模型参与。
    EraBoundary,
    // 0ds M1-S4 (2026-10-28, 366 charter / architecture §13-5): a read-only
    // context pull (`context_manage(mode=map|recenter)`) was served. The
    // payload carries the mode, token estimate and output digest only — the
    // rendered text itself stays in the tool result, not in the journal.
    ContextPulled,
    // 0ds M1-S4 (2026-10-28, 366 charter / architecture §13-5): checkpoint
    // event schema is registered for M4; no producer writes it until the
    // orz-system checkpoint/recovery slice lands.
    CheckpointCreated,
    // 0ds M1 v1 (2026-10-28, 366 charter §1 item 4): thin capability
    // registry decision row. Records tool/rights/decision only — never
    // tool arguments or secret values.
    CapabilityUse,
    // D2-2 (2026-08-14, ADR-0010 v1.10 — CONTEXT_COMPACTION_DESIGN §6):
    // a restored conversation was mechanically truncated before the first
    // request (recovery pre-check over the conservative window threshold;
    // the full sidecar was copied into the run journal for audit).
    ContextRecoveryTruncated,
    // F7 (2026-08-15, BACKLOG 6e 复查遗留): a blackboard plan-epoch
    // archive write failed after bounded retries. The rotation still
    // committed in memory, but the old epoch's records have no durable
    // snapshot — this event is the audit trace (`kind` distinguishes the
    // rotated-old snapshot from the current-epoch persistence).
    EpochArchiveWriteFailed,
    // P2-13 B3 (2026-09-03, ADR-0010 §14.52 / 设计 §12 R3): a conversation
    // was archived as a single gzip package at session close —
    // archive_id/path/digest/status/attempts/fatigue_pct.
    SessionArchive,

    // IP5 pre-mutation snapshot (Phase 3, slice #4 wiring)
    SnapshotCreated,
    /// IP5 restore/revert (Phase 3, slice #8 — host restore entry; a restore
    /// is its own run: preflight → snapshot_restored → terminal).
    SnapshotRestored,

    // Artifact
    ArtifactRegistered,

    // Plan mode (Phase 2, SLICE-10)
    PlanProposed,
    PlanApproved,
    PlanRejected,
    ActionApproved,
    // PLAN-FIRST 阶段 A (2026-08-16, ADR-0010 §14.17 / PLAN_FIRST_BLACKBOARD
    // _DESIGN §3-§5): the first-round plan gate's plan_write result — plan
    // identity/goal/step count, mechanical validation verdict, one-refill
    // attempt progression and degrade reason. Main lane only.
    PlanWrite,
    // 0ds M1-S1 (2026-10-27, 366 charter / architecture §9): an accepted
    // write to the blackboard `state` partition — field set, goal preview,
    // content size, the mechanical token estimate, and (R-M1S1-01, 370
    // §8.2 step 4) a self-contained `state` full-text snapshot (≤2048
    // chars; the 200-token design cap keeps it ≈400). `state` is the
    // session's current-facts layer; every write leaves this audit row,
    // and replaying accepted rows reconstructs the state history without
    // joining the corresponding model_output `state_write` /
    // `blackboard_write` tool call (which remains the provenance record
    // for the write arguments).
    StateWrite,
    // PLAN-FIRST 阶段 C (2026-08-16, ADR-0010 §14.17⑱ / PLAN_FIRST
    // _BLACKBOARD_DESIGN §7): the console/direct dual-mode transition
    // decision record — console→direct (assistant-failure-streak switch),
    // the stay decision, and direct→console (console_return_to_console).
    // Main lane only; run-level mode state.
    ConsoleModeTransition,
    // PLAN-FIRST 阶段 C (2026-08-16, ADR-0010 §14.17⑱ / PLAN_FIRST
    // _BLACKBOARD_DESIGN §5-§6): the blackboard_action_write order record —
    // order identity, action, step binding (ActionOrder.step_id) and the
    // mechanical round/plan_epoch/run_id stamps. Carries the identity that
    // used to ride the action_write ToolCompleted (S2 payload-shape debt,
    // stage-A audit §7.4); the ToolCompleted converges to the generic shape.
    ConsoleOrderWritten,
    // P0-E 第 4 项 (2026-08-17, ADR-0010 §14.21 项 3 / PLAN_FIRST
    // _BLACKBOARD_DESIGN §5-§6): a written order refused before execution —
    // pre-issuance gates (order_stale / step_not_done /
    // budget_insufficient, phase=pre_issue) and issuance-time gates
    // (registry / contract / target / ACAF / policy / mode, phase=issue).
    // Unifies the structured rejection code into the journal; the
    // result-bar receipt stays the human-readable view. Never emitted for
    // execute/verify outcomes (those already journal tool_started /
    // tool_completed).
    ConsoleOrderRejected,
    // FUS-LEDGER-FOLD-STATE (2026-08-18, ADR-0010 §14.26): a mechanical
    // action-ledger fold advance — the loop folded the next complete old
    // rounds into the frozen ledger block at the loop-top gap (zero model
    // calls). Emitted ONLY when the fold point actually advanced (not on
    // anti-spin no-ops). The request-view prefix is rewritten once per
    // advance, so the event carries the fold indices, the folded-round
    // count and the triggering view estimate for cache-miss attribution.
    LedgerFoldAdvance,
    // FUS-LEDGER-FOLD-STATE external-file design (2026-08-18, ADR-0010
    // §14.28 审查修复): the external-ledger append failed at a fold
    // advance — the fold state was rolled back and the failure counted;
    // after FOLD_WRITE_FAILURE_LIMIT consecutive failures folding is
    // disabled for the loop (`disabled: true`) so a persistent write
    // failure degrades to the pre-fold full view instead of spinning the
    // session on retries. Payload: ledger_path / attempt / disabled /
    // rows / view_estimate_tokens / agent_role.
    LedgerFoldWriteFailed,
    // MIDSTREAM-DECODE-RETRY (2026-08-21, ADR-0010 §14.37 / 设计 §2.3):
    // transport 重试计数事件面——一次逻辑模型请求内零 chunk/中段截断
    // 重试的可观测摘要：`outcome` recovered（重试后成功）/
    // exhausted（重试耗尽显式失败）、`kind` zero_chunk/midstream、
    // `retries` 重发次数、`reason` wire 级原因。事件面计数使重试频率
    // 与耗尽可审计（S4 复验的输入面）。
    TransportRetry,

    // 0bw③ (2026-09-27, WRITE_CONTROL_MECHANICAL_DESIGN §3.2/D5 后续
    // 扩展): 写入管控 L2 命令面机械审查的专用留痕事件——block/warn/allow
    // 三分类逐命令结构化入账（allow 也落账；v1 的 block 拒绝文案／warn
    // `[写入管控·提示]` 行随 tool 结果入 journal 的既有面不变）。payload：
    // tool/call_id/review/rule/detail/command_sha256/command_len。
    WriteControlReview,

    // 0bz S1 (2026-09-28, GAP-CONTEXT-FACE-TRANSIENT-FORK / 110 档): 模型面
    // 前缀指纹——逐轮对投影视图做逐消息 sha256 指纹（wire 同字段：role/
    // content/tool_call_id/tool_calls/reasoning_content；`round` 不落 wire
    // 故不入哈希），与上一请求判定首分歧消息后落 journal。纯观测面（模型
    // 零感知、不改请求内容、不进工具面）；读数用途＝前缀缓存 miss 三源
    // （压缩后第 2 针／空跑 compress 分叉／自发塌陷）从 token 级推断定位到
    // 具体消息（0bi §10-④ 候选落地）。payload：agent_role/model_round/
    // message_count/total_chars/face_sha256/messages/stable_prefix_messages/
    // first_divergent。
    FaceFingerprint,

    // 0df (2026-10-17, PER-TASK-METERING / ADR-0010 §14.86): 任务级计费机械
    // 记录点——每个 run 终态前恰一条（controller 五终态臂统一写点），主车道
    // 与检索子代理同 journal（子代理轮折入同一行）。折算点＝内存
    // ModelResponse 到达点（journal `model_output` 缺 prompt 口径不可重放）；
    // 五项 token 逐轮饱和求和。`effort_tier` 是配置侧设计值（gateway 单读；
    // 空响应链降级是 per-call 局部量，降级事实由 request_header_change 承
    // 载），与观测 `reasoning_tokens` 分列。金额不入机械记录（哈希链不可改
    // 写，金额归因走派生台账配对）。随会话存档同走（footprint 整目录收 run
    // dirs，存档面零新增）；grill 模式随 `journal: None` 自动丢弃。执法＝
    // `usage_metering` 法官族＋`run_started` grandfather 锚
    // `usage_metering:"run-v1"`（0q `failure_pipeline` 先例同构，历史刊零回
    // 归）。payload：model/model_calls/prompt_tokens/cache_hit_tokens/
    // cache_miss_tokens/completion_tokens/reasoning_tokens/effort_tier/
    // usage_incomplete。
    RunUsageMetered,

    // 0di (2026-10-18, MESSAGE-RECALL-AND-QUEUED-SUPPLEMENT / ADR-0010
    // §14.88): 中途补充投递事实——运行中排队的用户输入在主车道 loop-top
    // （下一次 LLM 调用边界）drain 时，每条先记本事件再追加为 User 消息
    // （事件先于当轮 model_request）。检索/grill 车道不产出。队列跨 run
    // 存活：空闲期投递落在下一 run 首 loop-top。prompt_submitted 同姿态
    // （用户输入事实，非机制事件——registry v02 条目＋payload schema＋
    // fixtures，无法官族/无 Python 新族/无锚，不变量由 loop 单元钉承载）。
    // payload：supplement_seq（run 内从 1 严格递增）/character_count（=
    // text chars，>0）/text（非空）。
    SupplementDelivered,

    // 0ea S2（411 批，B2 `/btw` 端到端）：slash 命令收执——输入以
    // `/btw …`／`/checkpoint …` 触发并被宿主/loop 解析时落账（原样命令：
    // command ∈ btw|checkpoint、raw 原文、character_count=raw chars）。
    // 无法官族、无 Python 镜像新族（prompt_submitted／supplement_delivered
    // 同姿态）：registry v02 条目＋payload schema＋fixtures 硬门，不变量由
    // payload schema 与 loop/host 单元钉承载。idle 路径在 `run_started`
    // 之后、`prompt_submitted` 之前（待命时代边界之后）落账；在途
    // （loop-top drain 分流）路径在分流点落账。`/btw` 剥前缀后
    // `prompt_submitted` 只剩正文——原样 slash 命令只在本事件留痕（B2
    // 现场「零 /btw 痕迹」的可观测补口）。
    SlashCommandReceived,

    // 0dw S1（2026-11-17，CONTEXT-FACE-SCALE-RULER-ALIGNMENT 缺陷 2）：逐调用
    // usage 落账面——每次 `ModelResponse` 到达（主车道与检索子代理共用同一
    // run journal，`usage_meter` 折算点同址）恰一条。载荷＝`agent_role` /
    // `call_seq`（run 内跨车道 1 基严格递增）/ `face_estimate_tokens`（请求
    // 模型面估算，provider tokenizer 量尺——与 `prompt_tokens` 实测逐调用
    // 可配对，0dw 验收 §4.1「从 journal 复算估算 vs 实测偏差」）/ 五项
    // token（整数或 null——流中断等缺席如实 null，不虚构 0）＋
    // `usage_complete`（五项全在 ⇒ true）。run 级聚合仍是终态前恰一条的
    // `run_usage_metered`（0df 不动）；本事件是逐调用分布面，取代「只有
    // 合计、拿不到分布」的不可复算形态。执法＝`model_call_usage` 法官族
    // （载荷形状＋call_seq 严格递增＋usage_complete 与 null 集合一致）
    // Rust `verify_model_call_usage` ↔ Python `_verify_v02_model_call_usage`
    // 同形。
    ModelCallUsage,
}

impl EventType {
    /// Whether this event type terminates the journal.
    pub fn is_terminal(&self) -> bool {
        TERMINAL_EVENTS.contains(self)
    }
}

impl std::fmt::Display for EventType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = serde_json::to_string(self).unwrap_or_else(|_| "unknown".into());
        // Strip JSON quotes
        write!(f, "{}", s.trim_matches('"'))
    }
}

/// Redaction level for payload content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Redaction {
    None,
    MetadataOnly,
    ContentRedacted,
}

/// Journal track — the envelope schema family a producer writes
/// (GAP-INQUIRY-SPLIT, 2026-08-09).
///
/// A journal must be homogeneous on ONE track (§11.6.2 — mixed envelope
/// versions break the hash-chain contract): the track pins both the envelope
/// `schema_version` and the `payload_schema` identifier for every event.
/// `V02` is the production track; `V01` is the historical freeze, used only
/// by replay tests and legacy fixtures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventTrack {
    V01,
    V02,
}

impl EventTrack {
    /// The `payload_schema` value stamped on every event of this track.
    pub fn payload_schema_id(self) -> &'static str {
        match self {
            EventTrack::V01 => "run-event-v0.1.schema.json",
            EventTrack::V02 => "run-event-v0.2.schema.json",
        }
    }

    /// The envelope `schema_version` for this track.
    pub fn schema_version(self) -> &'static str {
        match self {
            EventTrack::V01 => "0.1.0-draft",
            EventTrack::V02 => "0.2.0-draft",
        }
    }
}

/// A single append-only event in the run journal.
///
/// Each event carries a hash chain link (`previous_event_sha256`) and its own
/// content hash (`event_sha256`). The chain is verified by `JournalVerifier`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunEvent {
    /// Schema version — "0.1.0-draft" (v0.1 track) or "0.2.0-draft" (v0.2
    /// track; GAP-INQUIRY-SPLIT — producers write the v0.2 track so the
    /// hash chain stays homogeneous, §11.6.2).
    pub schema_version: String,

    /// Unique run identifier, e.g. "RUN-{uuid}"
    pub run_id: String,

    /// Unique event identifier, e.g. "EVT-{run_id_suffix}-{seq:06}"
    pub event_id: String,

    /// Monotonic sequence number starting at 0.
    pub sequence: u64,

    /// ISO 8601 timestamp (UTC).
    pub timestamp: String,

    /// What happened.
    pub event_type: EventType,

    /// SHA-256 of the canonical run manifest JSON.
    pub run_manifest_sha256: String,

    /// SHA-256 of the previous event, or null for seq=0.
    /// Serialized as an explicit `null` for seq=0 — the run-event schema
    /// requires this key on every line (required array + allOf null rule).
    pub previous_event_sha256: Option<String>,

    /// Schema identifier for the payload.
    pub payload_schema: String,

    /// Arbitrary structured payload.
    pub payload: Value,

    /// SHA-256 of the canonical payload JSON.
    pub payload_sha256: String,

    /// Redaction level for this event.
    pub redaction: Redaction,

    /// SHA-256 of this event's canonical JSON (minus this field).
    /// Computed AFTER all other fields are set.
    pub event_sha256: String,
}

impl RunEvent {
    /// Create a new event with fields filled from context.
    /// The caller MUST call `seal_event()` (or `JournalRecorder::record()`,
    /// which seals automatically) before recording.
    ///
    /// `schema_version` selects the track ("0.1.0-draft" / "0.2.0-draft");
    /// the convenience constructors below pin it.
    fn new(
        schema_version: String,
        run_id: String,
        sequence: u64,
        event_type: EventType,
        run_manifest_sha256: String,
        previous_event_sha256: Option<String>,
        payload_schema: String,
        payload: Value,
        redaction: Redaction,
        timestamp: String,
    ) -> Self {
        let event_id = {
            // Strip the run-kind prefix ("RUN-" prompts, "RST-" restore
            // runs — slice #8) to get the suffix for the event ID. `{:03}`
            // matches the Python authority (canonical_cli.py uses
            // `{sequence:03d}`) so event hashes align across sides.
            let suffix = run_id
                .strip_prefix("RUN-")
                .or_else(|| run_id.strip_prefix("RST-"))
                .unwrap_or(&run_id);
            format!("EVT-{suffix}-{sequence:03}")
        };

        RunEvent {
            schema_version,
            run_id,
            event_id,
            sequence,
            timestamp,
            event_type,
            run_manifest_sha256,
            previous_event_sha256,
            payload_schema,
            payload,
            payload_sha256: String::new(), // filled by seal()
            redaction,
            event_sha256: String::new(), // filled by seal()
        }
    }

    /// v0.1 track constructor — legacy producers and replay tests only
    /// (the v0.1 schema is a historical freeze; the v0.2 producer must not
    /// write it).
    pub fn new_v01(
        run_id: String,
        sequence: u64,
        event_type: EventType,
        run_manifest_sha256: String,
        previous_event_sha256: Option<String>,
        payload_schema: String,
        payload: Value,
        redaction: Redaction,
        timestamp: String,
    ) -> Self {
        Self::new(
            "0.1.0-draft".into(),
            run_id,
            sequence,
            event_type,
            run_manifest_sha256,
            previous_event_sha256,
            payload_schema,
            payload,
            redaction,
            timestamp,
        )
    }

    /// v0.2 track constructor (GAP-INQUIRY-SPLIT, 2026-08-09): production
    /// producers write this track — `schema_version = "0.2.0-draft"` and
    /// `payload_schema = "run-event-v0.2.schema.json"` (set by the caller /
    /// `EventWriter::V02`).
    pub fn new_v02(
        run_id: String,
        sequence: u64,
        event_type: EventType,
        run_manifest_sha256: String,
        previous_event_sha256: Option<String>,
        payload_schema: String,
        payload: Value,
        redaction: Redaction,
        timestamp: String,
    ) -> Self {
        Self::new(
            "0.2.0-draft".into(),
            run_id,
            sequence,
            event_type,
            run_manifest_sha256,
            previous_event_sha256,
            payload_schema,
            payload,
            redaction,
            timestamp,
        )
    }

    /// Returns true if this event terminates the journal.
    pub fn is_terminal(&self) -> bool {
        self.event_type.is_terminal()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_events_block_further_appends() {
        assert!(EventType::RunFinished.is_terminal());
        assert!(EventType::RunFailed.is_terminal());
        assert!(EventType::RunCancelled.is_terminal());
        assert!(!EventType::RunStarted.is_terminal());
        assert!(!EventType::PromptSubmitted.is_terminal());
    }

    #[test]
    fn event_id_format() {
        let event = RunEvent::new_v01(
            "RUN-A1B2C3D4".into(),
            0,
            EventType::RunStarted,
            "abcd1234".into(),
            None,
            "test-schema".into(),
            serde_json::json!({}),
            Redaction::None,
            "2026-08-04T00:00:00Z".into(),
        );
        assert_eq!(event.event_id, "EVT-A1B2C3D4-000");
    }
}
