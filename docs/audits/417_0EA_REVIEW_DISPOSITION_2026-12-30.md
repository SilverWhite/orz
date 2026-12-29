# 417 批：0ea 审查发现处置——P1-1／P3-1／P4×2（2026-12-30）

> 用户令：「417处理批的P3-1不适合进行处理吗？如也可以进行处理，请进行；如不适合，请告诉我原因 P1-1和P4均可进行处理」。
> 范围＝[416 批档](416_0EA_COMPREHENSIVE_REVIEW_2026-12-30.md) 的四项发现：P1-1（state-write payload schema 200→400 未同步）、P3-1（D1 共享一次槽并发归因）、P4-1（BACKLOG 无 0ea 条目段）、P4-2（field_token_breakdown 表头减法推算）。**性质**：417 处理批——计数 75 不变；零版本 bump 零重建零换装（S6 窗口）；不推送。子仓 orz `1b5f02ec`（5 文件 +159/−35）。

## §0 结论

1. **P3-1 可以处理，已处理**（并非只能登记接受）：根因不是「设计上不可修」，而是 `LastReminderTaskIds` 为全 toolset 共享一次槽，并行读批并发 `finalize_output` 时存在「A collect 写入 → B collect 无新 id → B take 取走 A 的 id」交错窗口。417 将槽改为**按 `tool_call_id` 键控**（`HashMap<String, Vec<String>>`），`finalize_output` 用同一 id 收集并取回——归因错位闭合，账本 exactly-once 与 v0.2 契约零改动。
2. **P1-1 已处理**：`runtime/state-write-event-payload-v0.2.schema.json` 的 `estimated_tokens.maximum` 200→**400**；三处 description 同步为 provider tokenizer 口径（同时修掉旧「chars/2 estimate」措辞）；assurance conformance 钉改 400 正例／401 拒；v0.2 负型 fixture 由 201 改 401（并补 `updated`，确保其仍只因预算越界而无效）。
3. **P4-1 已处理**：`docs/BACKLOG_AND_PRIORITIES.md` 补 `### 0ea` 独立条目段（五组问题＋B6/B7、阶段进度、S6/S7 待续、详情指针），407 §6「BACKLOG … 条目段」的声明自此成真。
4. **P4-2 已处理**：`StateSection::field_token_breakdown` 不再用 `total − Σ字段` 推算表头（provider tokenizer 非可加，可把表头低估为 0），改为 `state v1`＋`updated` 两行**直接独立计数**；Display 明确「单字段独立计数，不可简单加和」；补直计钉。
5. **读数**：orz-tools --lib **3075/0/6**（+1 新钉）、orz-loop --lib 串行 **1000/0/4**（+1 新钉）、orz-assurance --lib **311/0**、Python run-event conformance **18 passed**、下游 cargo check（host/bin/tui/codex tests）绿、fmt 净、clippy 改动行零命中、manifest 1508 条 valid（5 行变更）。详见 §5。

## §1 P3-1：为什么可以处理＋修法

- **旧问题（415 §6／416 §5）**：`LastReminderTaskIds(Arc<Mutex<Vec<String>>>)` 是全 toolset 共享的一次性槽。`TaskCompletionReminder::collect_reminders` 先在 resources 锁内把 surfaced 的完成 id 写入槽；随后 `finalize_output` 再取锁 `take()`。并行读批（`PARALLEL_READ_TOOLS`）下，同批两个调用的 `collect_reminders`／`take` 可交错，导致 B 调用把 A 调用 surfaced 的 id 装进自己的 `ToolRunResult.completion_reminder_ids`；后续 `result_delivered` 紧跟的 `tool_completed` call_id 归因错误。账本 itself exactly-once（`ReportedTaskCompletions` 同锁段 insert），`source_id`／`dedupe_key` 正确，但 call 归因不精确。
- **修法（最小改动，不改变契约）**：
  - `LastReminderTaskIds`：`Arc<Mutex<HashMap<String, Vec<String>>>>`，API 改 `extend_for(call_id, ids)`／`take_for(call_id)`。
  - `Reminder` trait：新增有默认实现的 `collect_reminders_for_call(resources, output, tool_call_id)`，默认委托 `collect_reminders`；仅 `TaskCompletionReminder` 覆写并使用 `call_id`（其它 reminder 零改动）。
  - `FinalizedToolset::finalize_output`：新增 `tool_call_id: &str` 参数（由 `call_streaming_with_cancellation` 捕获的 `tool_call_id` 传入），收集时走 `collect_reminders_for_call`，取槽时 `take_for(tool_call_id)`。
- **测试**：`reminder_task_ids_are_keyed_by_call_id`（call-a 收集 → call-b 收集为空 → `take_for("call-b")` 空／`take_for("call-a")` 回到 `[t1]`）；既有 `reminder_hits_fill_one_shot_task_id_slot`／`suppressed_reminders_do_not_fill_task_id_slot` 改走新 API；`finalize_output_drains_reminder_task_ids_slot` 仍以 `call-d1`／`call-d1-2` 验证端到端。
- **边界**：不改 `ToolRunResult` 字段、不改 v0.2 schema/枚举、不改 `ReportedTaskCompletions` 账本；串行路径语义完全不变；call id 为空时退化为同一空键（真实宿主始终传模型工具调用 id）。

## §2 P1-1：state-write payload schema 同步 400

- 文件：`runtime/state-write-event-payload-v0.2.schema.json`
  - `estimated_tokens.maximum`: **200 → 400**。
  - 三处 description：去掉「chars/2 estimate」旧口径，改为 provider-tokenizer 计数；`state` 快照说明由「200-token cap … ≈400 chars」改为「400-token design cap bounds it」。
- 测试：`orz-assurance/src/journal/conformance.rs` `state_write_payload_schema_is_registered_and_bounded` 增 `estimated_tokens == 400` accepted 正例；201 拒改为 401 拒。
- fixture：`runtime/fixtures/run-event-v0.2/payloads/state-write.constraint.invalid.json` 201→401 并补 `updated`；Python `runtime/tests/test_run_event_conformance.py` 18 passed。
- 与 S4 F2 的 `STATE_MAX_TOKENS = 400` 与生产写点 `state.estimated_tokens()` 对齐：201–400 token 的 accepted `state_write` journal 不再被 payload 阶段判 invalid。

## §3 P4-1／P4-2

- **P4-1**：`docs/BACKLOG_AND_PRIORITIES.md` 在 P1 节 `0ds` 后新增 `### 0ea. 调查五问题修复与反馈优先信息回流（SURVEY-BUGS-AND-FEEDBACK-FIRST）` 条目段，含 B1–B7、阶段（S1–S5-2 已达成；417 处置批；S6/S7 待续）、验收指针与入口；P1 总览行原本已含 `（0ea） （0eb）`。
- **P4-2**：`orz-loop/src/state.rs` `field_token_breakdown()`（去 `total` 参数）直接计数 `state v1`＋`updated` 行；新增 `field_breakdown_counts_header_directly` 钉；Display 文案改为「各字段占用（单字段独立计数，不可简单加和）：…」。

## §4 测试钉（本批）

| 钉 | 位置 | 断言 |
|---|---|---|
| `reminder_task_ids_are_keyed_by_call_id`（新） | orz-tools task_completion.rs | call-a 收集后 call-b 取不到；call-a 取回自己的 `[t1]` |
| `reminder_hits_fill_one_shot_task_id_slot`（改） | orz-tools task_completion.rs | `collect_reminders_for_call(...,"call-test")` → `take_for` 精确 ids；取后即空；二次 collect 不再入槽 |
| `suppressed_reminders_do_not_fill_task_id_slot`（改） | orz-tools task_completion.rs | 压制臂不写 call-keyed 槽 |
| `finalize_output_drains_reminder_task_ids_slot`（沿用） | orz-tools registry/types.rs | 端到端 `completion_reminder_ids` 走 `take_for(tool_call_id)`；第二次空 |
| `state_write_payload_schema_is_registered_and_bounded`（改） | orz-assurance conformance.rs | 400 accepted／401 拒 |
| `field_breakdown_counts_header_directly`（新） | orz-loop state.rs | 表头 token 数 = 直接计数 `state v1\nupdated: …`，非减法 |

## §5 读数与门禁

| 项 | 读数 | 备注 |
|---|---|---|
| orz-tools --lib | **3075/0/6**（59.7s） | 3074 → +1 新钉 |
| orz-loop --lib（串行，`RUST_MIN_STACK=33554432`） | **1000/0/4**（152.8s） | 999 → +1 新钉 |
| orz-assurance --lib | **311/0** | 契约测试持平 |
| Python `runtime/tests/test_run_event_conformance.py` | **18 passed** | 负型 fixture 更新后仍绿 |
| `cargo check -p orz-host -p orz-bin -p orz-tui -p orz-codex --tests` | exit 0 | 下游编译面 |
| `cargo fmt --all -- --check` | 净 | |
| `cargo clippy -p orz-tools -p orz-loop -p orz-assurance --lib --tests` | exit 0；改动文件零告警 | 复检通过 |
| `python scripts/generate_orz_source_manifest.py --check` | **valid**（1508 条） | 5 文件 5 行变更 |
| `git -C orz diff --check` | 净 | |

## §6 边界与不做

- 零版本 bump 零重建零换装（S6 窗口）；S6–S7 不动；不推送。
- 不改 v0.2 契约枚举／`ToolRunResult` 字段形状；不改 `ReportedTaskCompletions` 账本；不改 reminder 文本词面。
- P4-2 只修回显口径；不改 `STATE_MAX_TOKENS=400`／`STATE_ITEM_MAX_COUNT=5`／预算判定。
- 未处理 0dt–0eb 其它 BACKLOG 缺段（只补 0ea，按 416 P4-1 范围）。

## §7 入口

- 审查来源：[416 批档](416_0EA_COMPREHENSIVE_REVIEW_2026-12-30.md)；前序：[415 批档](415_0EA_S5_2_FEEDBACK_FIRST_INFORMATION_FLOW_IMPL_2026-12-30.md)／[414 批档](414_0EA_S5_FEEDBACK_FIRST_INFORMATION_FLOW_DESIGN_2026-12-30.md)
- 代码（orz `1b5f02ec`）：`crates/codegen/orz-tools/src/{reminders/task_completion.rs,registry/types.rs,types/tool.rs}`、`crates/orz-assurance/src/journal/conformance.rs`、`crates/orz-loop/src/state.rs`
- 契约：`runtime/state-write-event-payload-v0.2.schema.json`、`runtime/fixtures/run-event-v0.2/payloads/state-write.constraint.invalid.json`
- 台账：`TODO.md` 417 批行／计数行／`P1-0ea` 417 行；`docs/BACKLOG_AND_PRIORITIES.md` `### 0ea` 条目段；索引头 v4.377；设计稿 §9 D1 行注
