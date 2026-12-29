# 414 批：0ea S5 设计稿——B6 反馈优先信息回流设计（FEEDBACK-FIRST INFORMATION FLOW）（2026-12-30）

> **用户令**：「请继续0ea S5吧。」范围＝0ea S5（[407 批档](407_0EA_SURVEY_BUGS_AND_FEEDBACK_REGISTRATION_2026-12-29.md) §B6／§5 S5／用户裁决③）。
> **性质**：S5 设计稿批——**零源码、零重建、零换装**；未闭合计数 **75 不变**；不推送。
> **入口**：[`docs/FEEDBACK_FIRST_INFORMATION_FLOW_DESIGN_2026-12-30.md`](../FEEDBACK_FIRST_INFORMATION_FLOW_DESIGN_2026-12-30.md)

## §0 结论

1. **设计稿落稿**（FEEDBACK-FIRST INFORMATION FLOW，2026-12-30）：
   - **四原则 P1–P4**：P1 完成事实单账本（`ReportedTaskCompletions`）／P2 事实文本单源（`format_bash_completion`）／P3 回执五元组（状态·耗时·产出量·指针·下一步）／P4 不机械禁轮询（裁决③）。
   - **通路矩阵 M1–M5**：「不轮询也有合理反馈」的机械保证＝inline reminder／B1 间隙／B2 终答／run 外 idle wake／阻塞等待臂。
   - **8 面现状** R1–R8（全 path:line）＋**4 缺口 G1–G4**＋**8 差量 D1–D8**＋**验收 V1–V8**。
2. **关键发现（新，本批勘定）**：
   - **G1 交付账黑洞**：`TaskCompletionReminder` 标 reported（`task_completion.rs:709-721`）但全仓 `EventType::ResultDelivered` 写点只有 `agent_loop.rs:2546/4698/6061`＋`tool_run.rs:5244`——经 inline reminder 送达的完成事实**零 `result_delivered` 账**。
   - **G2 auto-bg 丢取件件**：`pre_formatted` 分支直接返回、盖掉 `retrieval_hint`（`types/output.rs:1070-1088`）；中间状态文案（`bash/mod.rs:2651-2671`）没有 task id、没有 get_task_output 提示（is_background 起始面两者都有）。
   - **G3 词典三套**：`exit:`／`exit code:`／`Exit Code:`／`Status:`；`took=`／`Duration:`。
   - **G4 未成文**：提示头槽契约、`tool_heartbeat` 边界（只落 journal）。
3. **D1 设计**（账本闭合）：reminder 命中 ids → `ToolRunResult` 新字段 `completion_reminder_ids` → loop 落 `result_delivered{boundary:"B1_tool_result", delivery_mode:"direct"}`——**复用枚举位，不加新值**。**D2 设计**：auto-bg 中间状态补 `Task: <id>`＋`get_task_output … task_ids` hint（TemplateRenderer 同源）。
4. **零源码本批**：D1–D4/D6 为 S5-2 落码候选；D5/D7/D8 成文契约（零码）。不并轨 0eb。

## §1 设计输入与边界

| 输入 | 作用 |
|---|---|
| [407 批档](407_0EA_SURVEY_BUGS_AND_FEEDBACK_REGISTRATION_2026-12-29.md) §B6／§5 S5／裁决②③ | 范围＋三条方向裁决（反馈优先；不机械禁轮询） |
| 410–413 批（S1–S4 落码） | 现状基线：B3/B4 已修〔410〕；`/btw`〔411〕；sweep〔412〕；B5 摩擦〔413，含 `[轮询提示]` 每 run 一条〕 |
| [0ac 即时结果投递设计](../IMMEDIATE_RESULT_DELIVERY_AND_STREAMING_RETRIEVAL_DESIGN_2026-09-13.md) | 到达/交付面＋`result_delivered` v0.2 契约（父权威） |
| [0dv idle 唤醒设计](../IDLE_WAKE_BACKGROUND_COMPLETION_DESIGN_2026-11-19.md) | run 外推送闭环（idle wake 边界位） |
| 源码抽查（orz/crates 定向 read＋grep） | §3 全部 path:line 证据 |

**边界**：零源码；不改 v0.2 枚举位；不动 0ea S6/S7；0eb 不并轨（未裁决）。

## §2 通路矩阵（M1–M5）

| # | 完成时刻·模型位置 | 通道 | 模型面文本 | journal 记账 |
|---|---|---|---|---|
| M1 | 工具轮后（模型继续调工具） | `TaskCompletionReminder`（`task_completion.rs:636-…`＋`registry/types.rs:1917-1930`） | `<system-reminder>` 包裹 `format_bash_completion` | **（G1：现零记账）** |
| M2 | 工具批次间隙 | B1 drain（`agent_loop.rs:6032-6082`） | `[结果投递] <facts>` | `result_delivered{B1_tool_result}` |
| M3 | 纯文本终答候选 | B2/M1 注入一次（`agent_loop.rs:4655-4700`） | `[结果投递] <facts>`（续跑一段） | `result_delivered{B2_turn_end}` |
| M4 | run 已结束（idle） | idle wake（2s tick `acp_server.rs:6900`＋5s 去抖） | `[idle_wake] …` prompt → 开局 `[结果投递] 后台任务已完成，结果如下：…` | `result_delivered{idle_wake}` |
| M5 | 模型直接等 | `get_task_output` 正 `timeout_ms`（`task_output/mod.rs:93-111`） | 到点仍 running → `Waited …; You will be notified automatically when the task completes.` | `tool_completed` |

## §3 缺口 × 差量 对照

| 缺口 | 现状证据 | 差量 | 落码 |
|---|---|---|---|
| G1 reminder 零交付账 | `task_completion.rs:709-721`；`agent_loop.rs:2546/4698/6061`；`tool_run.rs:5244` | D1 | S5-2 候选 |
| G2 auto-bg 丢 task id＋hint | `bash/mod.rs:2642-2684`；`types/output.rs:1070-1088` | D2 | S5-2 候选 |
| G3 回执词典三套 | 设计稿 §4 G3 | D3 | 成文（零码）＋可选小改 |
| G4 头槽／心跳未成文 | `orz-host/src/lib.rs:1700-1725`；`tool_run.rs:58-59` | D4／D5 | 成文（零码） |
| （预防）承诺句单源 | `bash/mod.rs:341-349`；`task_output/mod.rs:111`；`bash/mod.rs:1805` | D6 | 可选描述句 |
| （维持）idle wake 守卫 | 设计稿 §5 D7 | D7 | 成文（零码） |
| （成文）通道互斥/优先级 | 设计稿 §5 D8 | D8 | 成文（零码） |

## §4 验收判据（S5-2／S6 用，摘要）

- V1 不轮询合流三情形；V2 交付账恰一条 `result_delivered{suppressed:false}`＋会计法官零违规；V3 取件三件套（auto-bg 文本含 task id＋hint）；V4 回执五元组五问；V5 无假承诺；V6 轮询自由（零拒绝零限速、`[轮询提示]`≤1/run）；V7 兼容回放（枚举位不动、双法官持平）；V8 文本预算（§7.5 每结果 1 行）。详见设计稿 §6。

## §5 门禁与读数（docs-only 批）

- 零源码零 cargo：无测试/无 clippy/无 manifest 变更（`orz` 子仓 HEAD 不动 `f8e95021`）。
- 仓库门禁 `python scripts/check_repository.py`：**59 errors／4 warnings**（＝413 批同基线 59；全 ledger-slimming 既有类；本批触碰行零命中；新增档链接自检通过——4 条被顶破 1200 字阀值的台账行已压缩回落 ≤1200：TODO 计数行 1066／414 批行 1197／BACKLOG 指针行 1191／BACKLOG 计数行 1115）。
- 新增文件：设计稿 1（`docs/FEEDBACK_FIRST_INFORMATION_FLOW_DESIGN_2026-12-30.md`）＋本批档 1；台账行 4 处（TODO 计数行／414 批行／0ea S5 [x]／P1 路由尾句）＋BACKLOG 指针行／计数行＋索引头 v4.374＋两份父设计稿差量注。

## §6 入口

- 本档：[`414 批档`](414_0EA_S5_FEEDBACK_FIRST_INFORMATION_FLOW_DESIGN_2026-12-30.md)
- 设计稿：[`FEEDBACK_FIRST_INFORMATION_FLOW_DESIGN_2026-12-30.md`](../FEEDBACK_FIRST_INFORMATION_FLOW_DESIGN_2026-12-30.md)
- 立项：[`407 批档`](407_0EA_SURVEY_BUGS_AND_FEEDBACK_REGISTRATION_2026-12-29.md)（§B6／§5 S5）
- 前批：[410](410_0EA_S1_IDLE_WAKE_LOCALSET_AND_BG_TIMEOUT_2026-12-29.md)／[411](411_0EA_S2_BTW_USER_NOTICE_RECEIPTS_2026-12-29.md)／[412](412_0EA_S3_SWEEP_SCOPE_AND_CLOSE_ARCHIVE_CLEANUP_2026-12-29.md)／[413](413_0EA_S4_FRICTION_POWERSHELL_NOTES_STATE_WRITE_POLL_HINT_2026-12-30.md)
