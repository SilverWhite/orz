# 0ea S5 设计稿：反馈优先信息回流（FEEDBACK-FIRST INFORMATION FLOW）（2026-12-30）

> **性质**：S5 设计稿批（414 批）——**零源码、零重建、零换装**；未闭合计数 **75 不变**。
> **来源**：407 批档 §B6／§5 S5／用户裁决②③；410–413 批 S1–S4 落码后的现状。
> **父链**：[0ac 即时结果投递设计](IMMEDIATE_RESULT_DELIVERY_AND_STREAMING_RETRIEVAL_DESIGN_2026-09-13.md)（到达/交付面、`result_delivered` 契约）＋[0dv 后台完成闲置唤醒设计](IDLE_WAKE_BACKGROUND_COMPLETION_DESIGN_2026-11-19.md)（run 外推送闭环）。本稿不改两稿契约，只做「反馈面统一」的盘点、缺口与差量设计。
> **落码**：本稿只定设计（D1–D8 差量＋V1–V8 验收）；落码另批（建议 S5-2 源码批；S6 换装窗随批）。

## §0 结论

1. 「轮询压力」的根不是模型爱轮询，而是**不轮询时没有可预期的反馈**（B3/B4 已在 S1 修）。设计目标三句话：**完成事实必达（exactly-once）、命令回执可读（五元组）、等待可选（不拦轮询）**。
2. 归一为四条原则 **P1–P4**（§1）＋「不轮询也能收到合理反馈」通路矩阵 **M1–M5**（§2）：run 内 inline reminder／B1 间隙／B2 终答；run 外 idle wake；外加阻塞等待臂。
3. 现状 8 面＋4 账本已盘点（§3，全带 path:line）；确认四个缺口 **G1–G4**（§4）：reminder 通道零 `result_delivered` 账（交付账黑洞）／auto-bg 中间状态丢 task id 与取件提示／回执字段词典三套并存／提示头槽与心跳边界未成文。
4. 出 8 条差量设计 **D1–D8**（§5）：D1 账本闭合（reminder 路补 `result_delivered`）／D2 取件三件套（auto-bg 补 Task id＋hint）／D3 回执五元组词典／D4 提示头槽契约／D5 心跳边界（不注入模型面）／D6 承诺句单源／D7 idle wake 守卫维持／D8 多通道互斥与优先级。
5. 验收 **V1–V8**（§6）为机械可核判据；**不做**（§7）列死：不机械禁轮询、不加轮询帽/检测、不引入新工具、不改 v0.2 枚举位（D1 复用 B1/direct）、不并轨 0eb。
6. 零源码本批：D1–D4/D6 为 S5-2 落码候选（低风险）；D5/D7/D8 为契约成文（零码）。

## §1 设计原则（P1–P4）

- **P1 完成事实单账本**：`ReportedTaskCompletions`（`orz/crates/codegen/orz-tools/src/reminders/task_completion.rs:86-116`）是唯一仲裁；同一 `dedupe_key = background_task:<task_id>`（`orz/crates/orz-loop/src/immediate_delivery.rs:485-487`）在所有通道至多一条**实际投递**。
- **P2 事实文本单源**：`format_bash_completion`（`task_completion.rs:124-175`）是完成事实的唯一文案源；任何通道只包裹/前缀、不重写（loop 注释 `agent_loop.rs:6070-6080`「loop 只注入不重写」）。
- **P3 回执五元组**：每条终端相关回执都要回答五问——**状态**（exit/signal/idle-killed/cancelled/timed_out/running）／**耗时**／**产出量**／**指针**（`output_file`）／**下一步**（取件或等待）。
- **P4 不机械禁轮询（裁决③）**：不做轮询检测、限速、拒绝、惩罚；软提示每 run 至多一条（S4 F3 既有）；「不轮询也有合理反馈」由 M1–M5 通道保证，而非靠拦轮询。

## §2 「不轮询也能收到合理反馈」通路矩阵（M1–M5）

| # | 完成时刻·模型位置 | 通道 | 模型面文本 | journal 记账 |
|---|---|---|---|---|
| M1 | 工具轮后（模型继续调工具） | `TaskCompletionReminder` 挂下一次工具结果（`task_completion.rs:636-…`＋`registry/types.rs:1917-1930`） | `<system-reminder>` 包裹 `format_bash_completion` | **（G1：现零记账）** |
| M2 | 工具批次间隙（全部 tool replies 回传后） | B1 drain（`agent_loop.rs:6032-6082`） | `[结果投递] <facts>` user 消息 | `result_delivered{B1_tool_result}` |
| M3 | 本轮是纯文本终答候选（无工具轮） | B2/M1 注入一次（`agent_loop.rs:4655-4700`） | `[结果投递] <facts>`（切成一段续跑） | `result_delivered{B2_turn_end}` |
| M4 | run 已结束（会话 idle） | idle wake 观察者（2s tick `acp_server.rs:6900`＋5s 去抖 `immediate_delivery.rs:375`）→ 唤醒 run | prompt `[idle_wake] 后台任务完成机械唤醒。`→ 开局 `[结果投递] 后台任务已完成，结果如下：\n\n…` | `result_delivered{idle_wake}` |
| M5 | 模型直接等 | `get_task_output` 正 `timeout_ms` 阻塞等待（`task_output/mod.rs:93-111`） | 命中即 completed 快照；到点仍 running → `Waited …; You will be notified automatically when the task completes.` | `tool_completed`（等待结果） |

> M1–M4 共用同一账本互斥（先到先得，exactly-once）；M5 不消费完成事实，只读取（`consumed_completion_ids` 抑制同 ID 的 reminder：`task_completion.rs:564-630`）。

## §3 现状盘点（证据面）

### 3.1 回执面（8 面）

| # | 面 | 位置 | 文本要点 |
|---|---|---|---|
| R1 | 前台终端终态回执 | `bash/mod.rs:573-601` | `exit: N`（或 `exit: killed (reason)`）＋输出＋`[output] chars=… lines=… FFFD=… took=…s`（解码可疑同行提示） |
| R2 | auto-bg 中间状态 | `bash/mod.rs:2651-2671` | `[Command still running after Ns]`＋PID＋`Partial output (x of y)`＋`Full output is being written to: <path>`＋「最终结果随后续工具结果送达」＋中断法 |
| R3 |（另一形态）后台化渲染 | `bash/mod.rs:553-566` | `[Command moved to background]` 分支（`format_default_prompt`） |
| R4 | is_background 起始回执 | `bash/mod.rs:1634-1650`＋`1611-1629`；`types/output.rs:1070-1088` | `<task-id>/<task-type>/<output-file>/<status>/<summary>`＋`Use get_task_output tool with task_ids=["…"] to retrieve the output.` |
| R5 | 完成事实（单源） | `task_completion.rs:124-175` | `Background task "<id>" completed (exit code: N).\nCommand: … | Duration: …s\n`＋输出（≤4KB inline；否则 preview＋`Use read_file on <path> for full content`） |
| R6 | 轮询快照/等待结果 | `types/output.rs:1091-1145` | `=== Task <id> ===／Command／Status／Duration／Exit Code／Output File／New output: N bytes since the last read (M bytes total; …)／=== Output ===` |
| R7 | `[轮询提示]`（S4 F3） | `orz-host/src/lib.rs:1205-1229`／`1695-1725` | 非阻塞快照 running 时头部槽一行，每 run 至多一条，不拦 |
| R8 | 心跳/中途事件 | `tool_run.rs:5146-5190`（`tool_heartbeat` 20s）／`5387-5410`（`tool_running`） | 只落 journal，**模型面零注入** |

> 路径前缀约定：`bash/mod.rs`＝`orz/crates/codegen/orz-tools/src/implementations/grok_build/bash/mod.rs`；`types/output.rs`＝`orz/crates/codegen/orz-tools/src/types/output.rs`；`task_completion.rs`＝`orz/crates/codegen/orz-tools/src/reminders/task_completion.rs`；`registry/types.rs`＝`orz/crates/codegen/orz-tools/src/registry/types.rs`；`bridge.rs`＝`orz/crates/codegen/orz-tools/src/bridge.rs`；`agent_loop.rs`／`immediate_delivery.rs`／`tool_run.rs`＝`orz/crates/orz-loop/src/…`；`orz-host/src/lib.rs`／`acp_server.rs` 如写；`task_output/mod.rs`＝`orz/crates/codegen/orz-tools/src/implementations/grok_build/task_output/mod.rs`。

### 3.2 账本与合约

- 账本 `ReportedTaskCompletions`（`task_completion.rs:86-116`）：`mark_reported` 仲裁；`drain_between_turn_bash_completions`（`bridge.rs:648-686`）消费；`peek_between_turn_bash_completions`（`bridge.rs:710-750`）非消费观察（idle wake 用）。
- 交付契约 `result_delivered` v0.2（`runtime/result-delivered-event-payload-v0.2.schema.json`）：`boundary` 闭枚举四位（B1_tool_result／B2_turn_end／B3_mid_generation／idle_wake）；`delivery_mode` 三位（direct／sentence_resume／digest）；`suppressed_reason` 三位（duplicate／model_read_directly／class_capped）；`result_source` 五位（background_task／subagent_result／retrieval_segment／retrieval_progress／tool_result）。
- loop 写点三处：`agent_loop.rs:2546`（idle_wake）／`4698`（B2）／`6061`（B1）；另有检索段 suppressed 记账 `tool_run.rs:5244`。
- 开关：主开关 `ORZ_IMMEDIATE_RESULT_DELIVERY` 与 `ORZ_IDLE_WAKE` 皆缺省 on（`immediate_delivery.rs:52-60`／`360-377`）。
- 去抖：2s tick（`acp_server.rs:6900`）＋5s 窗（`immediate_delivery.rs:375`）。
- 队列：`DeliveryQueue` admit/due/seen（`immediate_delivery.rs:522-528`）／close_drop 不跨 run（`560-564`）。

## §4 缺口（G1–G4）

### G1 交付账不闭合：reminder 通道零 `result_delivered`
- 事实：`TaskCompletionReminder::collect_reminders` 把 `ReportedTaskCompletions` 标 reported（`task_completion.rs:709-721`），但全仓 `EventType::ResultDelivered` 写点只有 loop 三处＋检索一处（`agent_loop.rs:2546/4698/6061`；`tool_run.rs:5244`）——**经 inline reminder 送达的完成事实没有任何交付账**。
- 影响：`result_delivered` 审计不完整（「送达了几条、在哪条边界」问不出来）；`verify_result_delivered_accounting`（`orz-assurance/src/journal/immediate_feedback.rs:127-…`）只见 B 类；「到达→交付」闭环统计出现黑洞。
- 设计：D1。

### G2 auto-bg 中间状态丢 task id 与取件提示
- 事实：auto-bg 走 `pre_formatted` 分支（`bash/mod.rs:2642-2684`）；`to_prompt_format` 在 `pre_formatted` 存在时**直接返回它、不再拼 `retrieval_hint`**（`types/output.rs:1070-1088`）。中间状态文案（`2651-2671`）只有 PID/部分输出/落盘路径/中断法——**没有 task id、没有 get_task_output 提示**。同文件的 is_background 起始面（R4）两者都有。
- 影响：「后台入口统一回执」不一致：auto-bg 之后模型取增量/杀任务只能凭 PID；task id（＝tool_call_id）在文本面缺席。
- 设计：D2。

### G3 回执字段词典三套并存
- 事实：状态 `exit: N`（R1）／`exit code: N`（R5）／`Exit Code: N`（R6）／`Status: running`；耗时 `took=1.2s`（R1）／`Duration: 1.0s`（R5）／`Duration: 1.23s`（R6）；指针三句式；产出量只有 R1 有 `chars/lines/FFFD`（R5/R6 是字节数）。多处 pin 死在测试里（例 `bash/mod.rs:4405-4415`、`4439-4467`）。
- 设计：D3（词典成文；不改 wire 词面，缺的补上）。

### G4 提示头槽／心跳边界未成文
- 事实：头槽三件（volume_hint、commit_hint、poll_hint）在 `call_tool_inner` 同一槽按固定顺序前置（`orz-host/src/lib.rs:1700-1725`），各自去重口径散落各模块（每 run 每卷一次／每 run 一条／每 run 至多一条）；`tool_heartbeat` 只落 journal（`tool_run.rs:58-59` 注释）无成文契约。
- 设计：D4、D5。

> 已闭合记：B3/B4 已修（410 批）；`is_background` 的「you are notified on completion」承诺句（`bash/mod.rs:341-349`）自 410 起在 run 内/run 外都真实（M1–M5 全通道）——不再列缺口。

## §5 设计差量（D1–D8）

### D1（P1，账本闭合）：reminder 通道补 `result_delivered`
- 机制：`TaskCompletionReminder` 在 collect 时把本次命中的 task ids 写一份一次性槽（如 `SharedResources` 的 `LastReminderTaskIds`）；`FinalizedToolset::finalize_output`（`registry/types.rs:1892-1941`）把该槽并进 `ToolRunResult` 新字段 `completion_reminder_ids: Vec<String>`（清槽）；`OrzHost::call_tool_inner` 透传；loop 在该 tool result 写入处对每个 id 落一条与 `delivered_fact_payload` 同构的 `result_delivered`（`result_source:"background_task"`、`boundary:"B1_tool_result"`、`delivery_mode:"direct"`、`delivery_class:"I1_immediate_material"`、`suppressed:false`、`dedupe_key:"background_task:<id>"`、`latency_ms≈0`）。
- 契约：**不加枚举位**（复用 B1_tool_result/direct）；`verify_result_delivered_accounting` 要求同 dedupe_key 至多一条 suppressed=false ⇒ 由账本互斥天然保证（reminder 命中即 reported，B1 drain 不再见该任务）。
- 备选（否决）：host 侧解析 `prompt_text` 的 `<system-reminder>`——脆，不做。
- 验收：V2。

### D2（P1，取件三件套）：auto-bg 中间状态补 task id＋取件 hint
- 改动：`[Command still running after Ns]` 头后加一行 `Task: <task_id>`；尾部在「最终结果随后续工具结果送达」后追加 `Use <get_task_output> with task_ids=["<task_id>"] for incremental output.`（工具名从 `TemplateRenderer::tool_for_kind(BackgroundTaskAction)` 解析，复用 `background_retrieval_hint` 同源，别硬编码——`bash/mod.rs:1611-1629`）。同时 `to_prompt_format` 的 `pre_formatted` 分支**追加** `retrieval_hint`（若 pre_formatted 已含则不重复——以「hint 已在 pre_formatted 内」为单源判据）。
- 验收：V3。

### D3（P2，回执五元组词典）

| 元组位 | 既有词面 | 规范化 |
|---|---|---|
| 状态 | `exit: N`／`exit: killed (reason)`（R1）；`completed (exit code: N)`／`terminated by signal S`／`idle-killed (…)`（R5）；`Status: …`（R6） | 语义同指；R1/R5 词面不动（测试 pin）；新文案只用 R5 词典 |
| 耗时 | `took=1.2s`（R1）／`Duration: 1.0s`（R5）／`Duration: 1.23s`（R6） | 统一秒、一位小数（R6 `{:.2}`→`{:.1}` 可选，非必须） |
| 产出量 | `chars/lines/FFFD`（R1）；`New output: N bytes`／`N bytes total`（R6）；`Partial output (x of y)`（R2） | 字节面不扩散 FFFD（FFFD＝解码信号，仅 R1）；各自单位保留 |
| 指针 | `Full output is being written to: <path>`（R2）；`Use read_file on <path> for full content`（R5）；`Output File: <path>`（R6） | 三句式同一语义，成文为「指针三句式」；新面任选其一 |
| 下一步 | `Use get_task_output tool with task_ids=["…"]`（R4）；`You do not need to call this again.`／`You will be notified automatically when the task completes.`（M5）；`[轮询提示]`（R7） | 只在有动作可做时给；不得空承诺 |

- 落码：只做「缺位补」（D2；D6 描述句），不做全量词面重写（避免 300+ 测试 pin 大面积动）。

### D4（P2，提示头槽契约）
- 定死：`OrzHost::call_tool_inner` 头部槽（`orz-host/src/lib.rs:1700-1725`）是**唯一**软提示槽；顺序 `volume → commit → poll`（现状）；每条 ≤2 行，仅前置不改写正文；每条自带去重位（volume＝每 run 每卷一次／commit＝每 run 一条／poll＝每 run 至多一条）；**永不阻断、永不作为拒绝理由**。新增快提示一律入槽。

### D5（P2，心跳边界）
- `tool_heartbeat`（20s tick，`ORZ_TOOL_HEARTBEAT_SECS` 可调、0 禁用）与 `tool_running` **只落 journal**（模型面零注入，`tool_run.rs:58-59`）；UI（console/TUI）可读。**明禁**：不得以心跳/中途事件往模型面注入（破 §7.5「每工具结果至多 1 行」预算与头槽排他性）。「中间状态」唯一合法模型面入口＝R2（auto-bg）。

### D6（P2，承诺句单源）
- 三类承诺句（`bash/mod.rs:341-349` 的 is_background 描述；`task_output/mod.rs:111` 的仍运行提示；`bash/mod.rs:1805` 的 auto-bg「reported with a later tool result」）为**唯一合法承诺**；新文案不得另造承诺。
- 可选补句：`get_task_output` 描述（`orz/crates/common/xai-tool-types/src/task.rs:1007-1047`）现只讲用法，建议加一句 `Completion is announced automatically (later tool result or idle wake); polling is optional.`（低风险；可免）。

### D7（P3，idle wake 守卫维持）
- 现守卫（peek-then-drain、创建回执、`persist_state_and_flush` 写盘确认、窗内 prompt 取消唤醒留账）不变；**不加**「空唤醒不建 run」的额外闸（极小窗：drain 空⇒零投递零事件，run 照常）。记为设计决定。

### D8（P3，多通道互斥与优先级）
- 优先级（先到先得）：**M1 reminder > M2 B1 > M3 B2 > M4 idle_wake**；仲裁＝`ReportedTaskCompletions` 账本；同 run 内 `DeliveryQueue.seen`（`immediate_delivery.rs:522-528`）二次防重。
- 多任务合并：M2/M3 每边界一条 `[结果投递] <facts>`；M4 开局一条（合并）；M1 每个工具结果一条 `<system-reminder>`（可多任务同条）。
- 不跨 run：`DeliveryQueue` run 关闭即 `close_drop`（`immediate_delivery.rs:560-564`）。

## §6 验收判据（V1–V8，S5-2／S6 用）

- **V1 不轮询合流（三情形）**：①模型继续调工具→下一条工具结果即含完成事实（M1 或 M2）；②模型终答→B2 注入续跑；③run 外完成→idle wake 起 `result_delivered{idle_wake}`。
- **V2 交付账闭合（D1 后）**：任一后台任务在 journal 里**恰一条** `result_delivered{suppressed:false}`（四通道不论）；`verify_result_delivered_accounting` 零违规；既有 corpus 零回溯误判。
- **V3 取件三件套**：auto-bg 结果文本含 task id 与 `get_task_output … task_ids` 提示（与 is_background 起始面同源同辞）。
- **V4 回执五元组**：抽查 R1/R2/R4/R5/R6 五面，五问（状态/耗时/产出量/指针/下一步）各有答案（缺项按 D3 判定「合法缺位」，如 R1 终态无需下一步）。
- **V5 无假承诺**：「notified on completion／will be notified automatically」出现处，对应通道（M1–M4）真实可达；反例零命中。
- **V6 轮询自由**：同 run 连续 N 次 `get_task_output` 全部成功（零拒绝零限速）；`[轮询提示]` ≤1 条/run（S4 既有钉扩）。
- **V7 兼容回放**：不改 schema 枚举（D1 复用 B1/direct）；v0.2 journal 回放安全；Rust／Python 双法官持平。
- **V8 文本预算**：新文案不破 §7.5 每工具结果 1 行预算（头槽 ≤2 行；D2 头/尾行属 R2 既有文本块内）。

## §7 边界与不做

- **不做**：轮询检测／限速／拒绝／惩罚；轮询 per-run 次数帽；Start-Sleep 循环检测（裁决③明文）。
- 不引入新模型工具；不改 `get_task_output` schema；不改 v0.2 `result_delivered` 枚举位（D1 复用 B1/direct）。
- 不把 heartbeat/tool_running 注入模型面（D5）。
- 不并轨 0eb C1/C2（未裁决，保持隔离）；不动 0ea S6/S7。
- 本批零源码：D1–D4/D6 落码候选建议 S5-2（下一源码批）；D5/D7/D8 即成文契约（零码）。

## §8 入口

- 立项：[407 批档](audits/407_0EA_SURVEY_BUGS_AND_FEEDBACK_REGISTRATION_2026-12-29.md)（§B6、§5 S5、裁决③）
- 前批：[410](audits/410_0EA_S1_IDLE_WAKE_LOCALSET_AND_BG_TIMEOUT_2026-12-29.md)／[411](audits/411_0EA_S2_BTW_USER_NOTICE_RECEIPTS_2026-12-29.md)／[412](audits/412_0EA_S3_SWEEP_SCOPE_AND_CLOSE_ARCHIVE_CLEANUP_2026-12-29.md)／[413](audits/413_0EA_S4_FRICTION_POWERSHELL_NOTES_STATE_WRITE_POLL_HINT_2026-12-30.md)
- 父设计：[0ac 即时结果投递设计](IMMEDIATE_RESULT_DELIVERY_AND_STREAMING_RETRIEVAL_DESIGN_2026-09-13.md)／[0dv idle 唤醒设计](IDLE_WAKE_BACKGROUND_COMPLETION_DESIGN_2026-11-19.md)
- 契约：`runtime/result-delivered-event-payload-v0.2.schema.json`

## §9 S5-2 落码对照（2026-12-30，415 批）

> 落码批：[`415 批档`](audits/415_0EA_S5_2_FEEDBACK_FIRST_INFORMATION_FLOW_IMPL_2026-12-30.md)；子仓 orz `5a238c52`；计数 75 不变；零 bump 零重建零换装。

| 差量 | 状态 | 落点 |
|---|---|---|
| D1 reminder 路 `result_delivered` | **已落码（417 处置：call-keyed 槽）** | `LastReminderTaskIds` call-keyed 一次性槽（`task_completion.rs`；0ea 417 P3-1 处置）→ `finalize_output` 按 `tool_call_id` 清槽入 `ToolRunResult.completion_reminder_ids` → host 透传 → loop 在 `tool_completed` 后写 `reminder_delivered_payload`（B1_tool_result/direct，不加枚举位） |
| D2 auto-bg 取件三件套 | **已落码** | `bash/mod.rs` auto-bg `pre_formatted`：`Task: <id>` 行＋同源 `retrieval_hint`；`types/output.rs` `pre_formatted` 分支已含不重复补 hint |
| D3 五元组词典 | 成文（零码；全量词面重写未做，`{:.2}`→`{:.1}` 未取） | 本稿 §5 D3 |
| D4 头槽契约 | 成文（零码） | 本稿 §5 D4 |
| D5 心跳边界 | 成文（零码） | 本稿 §5 D5 |
| D6 承诺句单源 | **已落码（描述句）** | `build_task_output_description`＋`terminal_command` 模板同句（`Completion is announced automatically (later tool result or idle wake); polling is optional.`） |
| D7 idle wake 守卫 | 成文（零码，维持） | 本稿 §5 D7 |
| D8 通道互斥优先级 | 成文（零码） | 本稿 §5 D8（reminder＞B1＞B2＞idle_wake；同一 `ReportedTaskCompletions` 账本） |

**验收对照（V1–V8）**：V1① B1／V1② B2 新钉＋V1③ idle wake 既有 e2e；V2 D1 交付账钉＋`verify_result_delivered_accounting` 零违规；V3 D2 三件套钉；V4/V5 描述句与既有回执面；V6 S4 既有钉扩（5 连轮询不挂提示）；V7 枚举位不动（assurance 311 持平）；V8 每结果 1 行预算未增块。详见 [`415 批档`](audits/415_0EA_S5_2_FEEDBACK_FIRST_INFORMATION_FLOW_IMPL_2026-12-30.md) §4。
