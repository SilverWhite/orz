# 415 批：0ea S5-2 落码——B6 反馈优先信息回流（D1 reminder 交付账＋D2 auto-bg 取件三件套＋D6 承诺句单源）（2026-12-30）

> 用户令：「请开始0ea S5-2吧。」范围＝0ea S5-2（[414 批档](414_0EA_S5_FEEDBACK_FIRST_INFORMATION_FLOW_DESIGN_2026-12-30.md) §0／[设计稿](../FEEDBACK_FIRST_INFORMATION_FLOW_DESIGN_2026-12-30.md) §5 D1–D8／§6 V1–V8）。**性质**：S5-2 落码批——计数 75 不变；零版本 bump 零重建零换装（S6 才换装）；不推送。子仓 orz `5a238c52`（11 文件 +712/−28：`orz-tools` 5、`xai-tool-types` 1、`orz-host` 1、`orz-loop` 4）。

## §0 结论

1. **D1（reminder 路 `result_delivered` 交付账，P1 单账本）**：`TaskCompletionReminder` 只把**实际 surfaced** 的已完成后台任务 id 记入一次性槽 `LastReminderTaskIds`（`surface_reminders=false` 的压制臂不记）→ `FinalizedToolset::finalize_output` 读走清槽 → `ToolRunResult.completion_reminder_ids` → `OrzHost::call_tool_inner` 透传 `ToolResult.completion_reminder_ids` → loop 在 `tool_completed` 之后逐 id 落 `result_delivered`（`reminder_delivered_payload`：`result_source:"background_task"`／`boundary:"B1_tool_result"`／`delivery_mode:"direct"`／`delivery_class:"I1_immediate_material"`／`suppressed:false`／`latency_ms:0`／`dedupe_key:"background_task:<id>"`）。**复用既有枚举位，不加新值**；`switch_enabled()` 门控与既有四写点同纪律。
2. **D2（auto-bg 取件三件套，P1/P2）**：`bash/mod.rs` auto-bg `pre_formatted` 头后补 `Task: <task_id>` 行、尾部在「最终结果随后续工具结果送达」句后插**同源** `retrieval_hint`（`background_retrieval_hint`，TemplateRenderer 解析，与 `is_background` 起始面同辞）；`types/output.rs` 的 `pre_formatted` 分支补 `retrieval_hint`（已含不重复——「hint 已在 pre_formatted 内」为单源判据）。
3. **D6（承诺句单源）**：`get_task_output` 描述补一句 `Completion is announced automatically (later tool result or idle wake); polling is optional.`（`xai-tool-types` `build_task_output_description` ＋ `terminal_command` 变体模板；两条精确断言同步）。
4. **D3/D4/D5/D7/D8 成文契约（零码）**：词典（D3）、提示头槽契约（D4）、心跳只落 journal（D5）、idle wake 守卫维持（D7）、通道互斥优先级 reminder＞B1＞B2＞idle_wake（D8）——以设计稿 §5 为契约文本；本批仅 D2/D6 的「缺位补」落码（D3 不重写词面，`{:.2}`→`{:.1}` 未取）。
5. **验收 V1–V8 机械对照**：V1① B1／V1② B2 新钉＋V1③ idle wake 既有 e2e；V2 D1 交付账钉＋契约法官零违规；V3 D2 文本三件套钉；V4/V5 描述句与既有回执面（抽查）；V6 S4 既有钉扩（5 连轮询不挂提示）；V7 枚举位不动（schema/法官 corpus 311 持平）；V8 每结果 1 行预算未增块。

## §1 D1：reminder 通道补 `result_delivered` 交付账

- **旧缺口（G1）**：`TaskCompletionReminder::collect_reminders` 把 `ReportedTaskCompletions` 标 reported（`task_completion.rs`），但全仓 `EventType::ResultDelivered` 写点只有 loop 三处（B1/B2/idle_wake）＋检索一处（`tool_run.rs`）——经 inline `<system-reminder>` 送达的完成事实**零交付账**。
- **改**：
  - `orz-tools/reminders/task_completion.rs`：新 `LastReminderTaskIds`（`Arc<Mutex<Vec<String>>>`，`extend`/`take`）＋一次 `register_resource!`；`collect_reminders` 在 `surface_reminders` 真臂收集 `surfaced` 任务 id，循环结束后写槽（压制臂只标 reported、不写槽）。
  - `orz-tools/registry/types.rs` `finalize_output`：在 reminder 收集之后（同一 `resources` 锁内）`get_mut::<LastReminderTaskIds>().map(take)` → `completion_reminder_ids`，随 `resources_persistence.save` 一并落档。
  - `orz-tools/types/output.rs`：`ToolRunResult` 新字段 `completion_reminder_ids: Vec<String>`（`#[serde(default, skip_serializing_if = "Vec::is_empty")]`，空态序列化面不变）。
  - `orz-host/src/lib.rs`：`call_tool_inner` 的 `ToolResult` 字面量透传 `completion_reminder_ids: result.completion_reminder_ids`。
  - `orz-loop/src/host.rs`：`ToolResult` 新字段 `completion_reminder_ids`（`#[derive(Default)]` 兼容全部既有构造点）。
  - `orz-loop/src/immediate_delivery.rs`：新 `reminder_delivered_payload(task_id)`——借 `PendingFact::background_task`＋`Delivery{mode:direct, latency_ms:0}` 调 `delivered_fact_payload(&d, BOUNDARY_B1)`，与既有四通道**同构同键**（`background_task:<id>`）。
  - `orz-loop/src/host_exec/tool_run.rs`：Ok 臂在 `ToolCompleted` 写点之后、`journal_pending_idle_kills` 之前，`switch_enabled()` 门控逐 id 写 `result_delivered`；重建 `ToolResult` 透传同字段（console/检索派发面同覆盖）。
- **幂等边界**：reminder 命中即 `state.reported.insert`（同一 `ReportedTaskCompletions` 账本）；B1/B2/idle_wake drain 走同一账本 ⇒ 同一任务不再重投，`verify_result_delivered_accounting` 的「同一 dedupe_key 至多一条 suppressed=false」天然成立。

## §2 D2：auto-bg 中间状态补 task id＋取件提示

- **旧缺口（G2）**：auto-bg `pre_formatted` 分支直接返回、盖掉 `retrieval_hint`（`types/output.rs`）——中间状态文案没有 task id、没有 `get_task_output … task_ids` 提示（`is_background` 起始面两者都有）。
- **改**：
  - `bash/mod.rs` auto-bg `pre_formatted` 格式串：`[Command still running after Ns]` 头后加 `Task: {task_id}\n`；「will be reported with a later tool result.」句后插 `{retrieval_hint}`（同一 `background_retrieval_hint` 结果，不另造词）。
  - `types/output.rs` `to_prompt_format` 的 `BackgroundTaskStarted.pre_formatted` 分支：`retrieval_hint` 非空且 `body` 未含时尾部补一行；已含（auto-bg 现文）不重复；空 hint 原样。
  - `BackgroundTaskStarted.pre_formatted` 文档注释同步（不再是「逐字原样返回」而是「已含不重复的 hint 补充」）。
- **边界**：不动 `is_background` 起始面 `retrieval_hint`（D2 的「同源同辞」即取自它）；不改 `summary`（结构化面）；`terminal_mid_run_from_output` 无文本判定。

## §3 D6：承诺句单源（描述句）

- **改**：`xai-tool-types/src/task.rs` `build_task_output_description` 末行补 `\n- Completion is announced automatically (later tool result or idle wake); polling is optional.`；`orz-tools/.../task_output/terminal_command.rs` 模板同句；`task.rs` 两条精确断言（`task_output_matches_cli_default`／`task_output_subagent_only_toolbox`）同步。
- **依据**：V5「无假承诺」——描述与 D1 之后的实际通道一致（later tool result＝M1/M2；idle wake＝M4）；不写「必到」；不承诺轮询有限速（裁决③）。
- **D3–D5/D7/D8**：仍以 414 设计稿 §5 成文（零码）；本批未增改词面/头槽/心跳/idle wake 守卫/互斥优先级。

## §4 测试钉（本批）

| 钉 | 位置 | 断言 |
|---|---|---|
| `reminder_hits_fill_one_shot_task_id_slot` | orz-tools task_completion.rs | 两条 completed 任务 surfaced → 槽取走恰 `[t1,t2]`；取后即空；二次 collect 不写 |
| `suppressed_reminders_do_not_fill_task_id_slot` | orz-tools task_completion.rs | `surface_bg_completion_reminders=false` 压制臂：零提醒且槽空（未送达 ≠ 已送达） |
| `finalize_output_drains_reminder_task_ids_slot` | orz-tools registry/types.rs | `finalize_output` 读槽入 `ToolRunResult.completion_reminder_ids`＋prompt_text 含完成事实；第二次调用 id 空（账本去重） |
| `background_started_pre_formatted_appends_retrieval_hint_once` | orz-tools types/output.rs | pre_formatted 不含 hint → 尾部补一次；已含不重复；空 hint 原样 |
| `auto_background_produces_mid_run_report`（改） | orz-tools bash/mod.rs | 报告含 `]\nTask: <id>\n` 行＋同源 hint（含 `task_ids=["<id>"]`）；`to_prompt_format` 中 hint 恰 1 次 |
| `reminder_delivered_payload_matches_delivery_contract` | orz-loop immediate_delivery.rs | payload 与 `delivered_fact_payload` 同构（B1/direct/I1/suppressed=false/latency 0/dedupe_key=background_task:<id>） |
| `completion_reminder_ids_land_result_delivered_after_tool_completed` | orz-loop host_exec/tool_run.rs | host 透传两 id → `tool_completed` 之后恰两条 `result_delivered`（同构字段）；`verify_result_delivered_accounting` 零违规 |
| `b1_gap_delivers_completion_without_polling`（V1①） | orz-loop agent_loop.rs | 工具轮后 B1 注入 `[结果投递]`（第二次请求可见）；`result_delivered{B1_tool_result}`；全程零 `get_task_output` |
| `b2_turn_end_delivers_completion_without_polling`（V1②） | orz-loop agent_loop.rs | 纯文本终答候选 → 注入 `[结果投递]` 后续跑（原 assistant 段保留）；`result_delivered{B2_turn_end}` |
| `poll_hint_is_one_shot_per_run_for_running_task_polls`（扩，V6） | orz-host lib.rs | 首条 running 挂 `[轮询提示]`；连续 5 次后续轮询快照无提示、无拒绝 |
| `task_output_matches_cli_default`／`task_output_subagent_only_toolbox`（改，D6） | xai-tool-types task.rs | 描述含承诺句单源；精确全串 |

## §5 读数与门禁

| 套件 | 读数 | 备注 |
|---|---|---|
| orz-tools --lib | **3074/0/6** | 3070 → +4 新钉（bash 既有钉改写不计） |
| orz-loop --lib（串行） | **999/0/4** | 995 → +4 |
| orz-host --lib（串行） | **471/0/6** | 持平（既有钉扩 5 连轮询） |
| xai-tool-types --lib | **100/0** | 描述精确断言通过 |
| orz-assurance --lib | **311/0** | 契约法官持平（V7） |
| cargo check orz-bin／orz-tui／orz-codex／orz-assurance | 绿 | 下游消费面 |
| cargo fmt --all -- --check | 净 | terminal_command.rs 误产 CRLF 已转回 LF（eol=lf） |
| `git -C orz diff --check` | 净 | |
| clippy（4 crate lib＋tests） | 改动行零命中 | 181 条既有 warning 全在未触碰行 |
| manifest | 1508 条；11 文件变更 | `--check` valid（orz 提交后重算） |
| 仓库门禁 `check_repository.py` | 59 errors＝全 ledger-slimming 既有类 | 触碰行零命中；新批档入库 git add 后断链清零 |

## §6 边界与不做

- 零 bump 零重建零换装（S6 窗口）；S6–S7 不动；不推送。
- 不改 v0.2 枚举位／schema（D1 复用 B1_tool_result/direct；`result_delivered` 契约文法官持平）。
- 不做轮询检测／限速／拒绝／惩罚（裁决③）；不引入新工具；不改 `get_task_output` schema。
- D3 全量词面重写未做；`{:.2}`→`{:.1}` 可选未取；subagent 完成事实不纳入本条 reminder 交付账（`completion_reminder_ids` 仅后台任务 id，子代理另案）。
- 并行工具批：`LastReminderTaskIds` 为共享一次槽——并发 finalize 窗外可能把某 id 落给同批兄弟工具的 `ToolRunResult`（同 run 同一 `dedupe_key` 仍恰一条、账不重不丢；串行批精确归因）。

## §7 入口

- 设计稿：[`FEEDBACK_FIRST_INFORMATION_FLOW_DESIGN_2026-12-30.md`](../FEEDBACK_FIRST_INFORMATION_FLOW_DESIGN_2026-12-30.md)（§5 D1–D8／§6 V1–V8＋S5-2 落码对照注）
- 前批：[`414 批档`](414_0EA_S5_FEEDBACK_FIRST_INFORMATION_FLOW_DESIGN_2026-12-30.md)／[`413`](413_0EA_S4_FRICTION_POWERSHELL_NOTES_STATE_WRITE_POLL_HINT_2026-12-30.md)／[`412`](412_0EA_S3_SWEEP_SCOPE_AND_CLOSE_ARCHIVE_CLEANUP_2026-12-29.md)／[`411`](411_0EA_S2_BTW_USER_NOTICE_RECEIPTS_2026-12-29.md)／[`410`](410_0EA_S1_IDLE_WAKE_LOCALSET_AND_BG_TIMEOUT_2026-12-29.md)
- 立项：[`407 批档`](407_0EA_SURVEY_BUGS_AND_FEEDBACK_REGISTRATION_2026-12-29.md)（§B6／§5 S5／裁决③）
- 代码：`orz/crates/codegen/orz-tools/src/{reminders/task_completion.rs,registry/types.rs,types/output.rs,implementations/grok_build/bash/mod.rs,implementations/grok_build/task_output/terminal_command.rs}`、`orz/crates/common/xai-tool-types/src/task.rs`、`orz/crates/orz-host/src/lib.rs`、`orz/crates/orz-loop/src/{host.rs,immediate_delivery.rs,agent_loop.rs,host_exec/tool_run.rs}`
