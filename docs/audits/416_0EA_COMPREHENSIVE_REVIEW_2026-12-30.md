# 416 批：0ea 全面检查——设计合理性／实现合理性／设计与实现符合性（2026-12-30）

> **用户令**：「请对当前完成的0ea项进行全面检查，包括设计合理性、实现合理性、设计与实现的符合性」。
> **范围**：0ea 当前已完成面＝S1（410）／S2（411）／S3（412）／S4（413）／S5 设计稿（414）／S5-2 落码（415）。**S6（重建换装＋真机复验）与 S7（B7 `/rewind`）未完成**，不在本轮对象内（只评其对已完成面的影响：S6 未换装 ⇒ 在役 0.9.17 不含任何 0ea 修改）。
> **性质**：审查批——只读复核＋报告；**零源码、零 bump、零重建、零换装**；计数 75 不变；不推送。
> **基线**：CLI_PROJECT_INDEX v4.375；orz 子仓 `5a238c52`（415）；父仓 `338a33af`（415 批）。

## §0 结论

1. **总体通过**：0ea 已完成面（S1–S5-2）的设计链自洽（407 立项 → 410–413 落码 → 414 设计稿 → 415 落码），设计有据（407 现场＋源码 path:line）、实现与批档声称逐条对拍成立；本轮自跑复核 6 套读数与 415 批档逐位吻合（§6）。
2. **发现 P1×1（符合性缺陷）**：S4 F2 把 state 预算 200→400，但 `runtime/state-write-event-payload-v0.2.schema.json:74` 的 `estimated_tokens.maximum` 仍是 **200**（L5/L64/L75 描述仍写 200-token 帽）；`orz-assurance/src/journal/conformance.rs:853-858` 还钉着「>200 必拒」。⇒ 201–400 token 的 accepted `state_write` 会被 payload schema 判违例（`validate_journal_file` payload 阶段，conformance.rs:464-535）⇒ 该 run journal 判 invalid。建议 417 处置批闭合。
3. **P3×1（415 §6 已登记，接受）**：`LastReminderTaskIds` 共享一次槽在**并行读批**并发 `finalize_output` 时可把 id 归因给兄弟工具的 `ToolRunResult`（账本 exactly-once 不受影响，`source_id`／`dedupe_key` 仍正确）。
4. **P4×2**：①BACKLOG 无 0ea 独立条目段（407 §6 措辞「＋条目段」与实况不符；近期 0dt–0eb 同型，属既有体例漂移）；②`field_token_breakdown` 的「表头＝total−Σ字段」在 provider tokenizer 非可加性下可低估（仅拒绝提示读数，不影响预算判定）。
5. **边界登记（非缺陷）**：D1 复用 `boundary=B1_tool_result`（M1 语义借用，为保 v0.2 枚举不动）；`switch_enabled()==false` 时 M1 reminder 照常送达而 D1 账被门控（与既有四写点同纪律）；D3 只成文不重写词面（G3 三套词典现状维持）。

## §1 审查口径与证据面

| 维度 | 口径 |
|---|---|
| 设计合理性 | 需求→设计覆盖、原则/裁决一致、取舍是否成立、边界是否诚实 |
| 实现合理性 | 代码是否按设计最小实现、竞态/幂等/门控、可测性、回归面 |
| 设计-实现符合性 | 批档声称 vs 源码逐条对拍＋读数复现 |

证据面：407／409–415 批档＋S5 设计稿＋orz 子仓 5 个提交 diff（`53949dd6`／`29f5253e`／`dfacfc59`／`f8e95021`／`5a238c52`）＋源码定点 read＋自跑测试（§6）。

## §2 设计合理性

### 2.1 立项与分阶段（407／409）

- 407 五组问题（B1–B5）逐条有现场证据（journal／sha256／run 号）与根因链；B6 缺「反馈面」设计〔裁决②③〕→ S5；B7 追补（409）独立成 S7。**覆盖无遗漏、无重复**。
- 三条用户裁决（`/btw` 实效、反馈优先、不机械禁轮询）逐条落到阶段与验收（①–⑦）。**合理**。

### 2.2 S1–S4 设计（410–413）

- **S1（B3/B4）**：根因链证据完整（watcher 内 `tokio::spawn` → `handle_session_prompt` → `build_host` → PermissionBridge `spawn_local` 出 LocalSet → panic → release abort → 只留 preflight；`inject_terminal_default_timeout` 不看 `is_background` → 600000 注入 → 600s 杀）。两修皆最小语义收口（`spawn_local`＋后台短路），不动 TER 前台语义。**合理**。
- **S2（B2）**：三断点（stdio `Ok(_)` 丢弃 prompt 响应、Web `void resp;`、无 slash 收执）与修法一一对应；新事件 `slash_command_received` 契约链完整（schema／registry／fixtures）。「idle `/btw` 不额外落 `supplement_delivered`」（避免 `supplement_seq` 撞号）是**明示取舍**，可接受。**合理**。
- **S3（B1/F5）**：把 0cy sweep 从「默认全扫」改为「缺省关＋显式开＋只扫无会话记录孤儿」，`session/new` 去扫、`close_session` 去归档票——与「用户主权：归档只由显式动作」（0dk/0de 线）同向。**合理**。
- **S4（F1–F3）**：F1 教学面＋pre-dispatch 纠正（不自动改写，只拒并给替代）；F2 放宽预算＋拒绝回显＋数组分号放行；F3 一次性非阻断软提示（裁决③）。**合理**；但 F2 的契约同步漏了一处 → P1-1。

### 2.3 S5 设计稿（414）

- 四原则 P1–P4、通路矩阵 M1–M5、8 面盘点 R1–R8（带 path:line）、4 缺口 G1–G4、8 差量 D1–D8、验收 V1–V8：**结构完整、可机械核**；「不做」清单（不检测／不限速／不拒轮询）直接对应用户裁决③。
- 取舍评估：D1 复用 `B1_tool_result`/`direct` 保 v0.2 枚举（回放安全）；D3 不重写 300+ 测试 pin 的词面（只成文＋缺位补）；D4/D5/D7/D8 成文契约。**都成立**；代价是 G3 词典三套现状维持（已如实登记）。

### 2.4 设计层观察（非缺陷）

- D1 的 boundary 借用：审计面无法从 boundary 区分 M1（inline reminder）与 M2（B1 间隙），只能靠 `dedupe_key`／时序旁证；为兼容性所必须，登记即可。
- D7 维持「不加空唤醒闸」的极小窗——设计已明示，可接受。

## §3 实现合理性

- **S1**：`acp_server.rs:7180` 改 `tokio::task::spawn_local`；两入口（`stdio.rs:409`、`codex_app.rs:860`）本就 `spawn_local` 起挂，合法；红绿证在 410 档。`tools.rs:295-331` 的 `args_is_background` 与 `BashToolInput` 共用 `deserialize_lenient_bool`（`true`／`"true"`／`1` 等一致；失败回落 false），只作注入短路，不越过工具侧严格校验。**合理**。
- **S2**：`prompt_response_from_value`（`stdio.rs:106`）只写 `_meta.user_notice` 且空值不写 `_meta`；Web `showUserNotice`（`main.js:427`）／`/checkpoint` 分支读 `switched`；TUI runner 读 `response.meta`。`slash_command_receipt`（`era.rs:123`）单源；idle 路径 `acp_server.rs:4890/4901` 判定，收执经 controller 在 `prompt_submitted` 前落账；在途三臂（`agent_loop.rs` loop-top drain）先收执后分流。事件契约 v02 50→51（registry 实测 v01=34／v02=51）。**合理**。
- **S3**：`hygiene_enabled_from`（`acp_server.rs:1686`）缺省 false；`recoverable_session_keys`（:2396）扫 conversations／orientation／activations／grill＋sessions 的 `.owner.json`／`.closed`／`.lease`＋归档包；`sweep_session_leftovers_startup_with`（:2470）并入保护集后调低层 sweep；headless `main.rs` 传 `Some(headless_session_id)` 作 keep；`close_session`（:6660）全链去掉归档票，侧车保留；显式 `archive_session_on_demand` 不动并加邻接断言。**合理**。
- **S4**：F1 scanner（`bash/mod.rs:935`）与 `contains_background_operator` 同套跳引号／转义／heredoc 体，`<<<` 不算；纠正（:994）仅非 POSIX 语义触发，`BashTool::call`（:2318）在 `&` 检查后 pre-dispatch 拒。F2 `STATE_MAX_TOKENS=400`（`state.rs:23`）、`STATE_ITEM_MAX_COUNT=5`、`field_token_breakdown`（:322）、描述/schema 同步。F3 `running_task_ids`／`task_output_args_wait`（`types/output.rs`）＋host `poll_hint_emitted` 每 run 一条（`lib.rs:1208`）挂 head 槽（顺序 volume→commit→poll，`lib.rs:1705-1714`）且不拦任何调用。**合理**；F2 契约面缺一处（P1-1）。
- **S5-2**：D1 链＝`LastReminderTaskIds`（`task_completion.rs:92`，只记 surfaced，压制臂不记）→ `finalize_output` 取槽入 `ToolRunResult.completion_reminder_ids`（`types/output.rs:158`，`skip_serializing_if` 空态）→ host 透传（`lib.rs:1745`）→ loop 在 `tool_completed` 之后逐 id 落 `result_delivered`（`tool_run.rs:5536-5545`，`switch_enabled()` 门控、复用 B1/direct 不加枚举位）。`reminder_delivered_payload`（`immediate_delivery.rs:599`）与 `delivered_fact_payload` 同构。共享槽归因问题已登记（P3-1）。
- **D2**：`bash/mod.rs:2650-2674` 头后 `Task: <id>` 行＋同源 `background_retrieval_hint` 句；`types/output.rs:1077-1090` pre_formatted 分支「已含不重复」补 hint。**D6** 描述双面同步（`xai-tool-types/src/task.rs:1043`／`task_output/terminal_command.rs:32`）。**合理**。

## §4 设计与实现符合性（逐件）

| 项 | 设计/批档声称 | 源码实证 | 判定 |
|---|---|---|---|
| S1 B3 | spawn_local 替换 | `acp_server.rs:7180` | ✓ |
| S1 B4 | is_background 短路 | `tools.rs:295-331` | ✓ |
| S2 user_notice | `_meta` 透传＋Web/TUI 上屏 | `stdio.rs:106`／`main.js:427`／runner | ✓ |
| S2 slash_command_received | 事件＋契约 v02 51＋双路径 | `event.rs`／registry 51／`acp_server.rs:4890`／loop 三臂 | ✓ |
| S3 B1 | hygiene 缺省关＋保护集＋只扫孤儿 | `acp_server.rs:1686/2396/2470`；`main.rs` | ✓ |
| S3 F5 | close 不归档、票链撤除 | `acp_server.rs:6660`；全仓零 `PendingArchiveTicket` 残留 | ✓ |
| S4 F1 | notes 模板＋heredoc 纠正 | `bash/mod.rs:1823/2318` | ✓ |
| S4 F2 | 400／5／分号／breakdown | `state.rs:23/30/322` | **部分**：runtime payload schema 未同步（P1-1） |
| S4 F3 | 一次性轮询提示 | `lib.rs:1208`；host 测试扩 5 连 | ✓ |
| S5-2 D1 | reminder 交付账 | `tool_run.rs:5536`；`immediate_delivery.rs:599` | ✓（并发归因边界 P3-1） |
| S5-2 D2 | auto-bg 取件三件套 | `bash/mod.rs:2650-2674`；`output.rs:1077` | ✓ |
| S5-2 D6 | 承诺句单源 | `task.rs:1043`；`terminal_command.rs:32` | ✓ |
| D3/D4/D5/D7/D8 | 成文零码 | 设计稿 §5 | ✓（G3 现状维持） |

## §5 发现与分级

### P1-1（符合性缺陷）state_write payload schema 的 200-token 帽未随 S4 F2 同步

- 证据：`runtime/state-write-event-payload-v0.2.schema.json:74` `"maximum": 200`（L5／L64／L75 description 仍写 200-token 帽）；`orz-assurance/src/journal/conformance.rs:853-858` 断言 `estimated_tokens: 201` 必拒；生产写点 `orz-loop/src/host_exec/tool_run.rs:2229/2271` 取 `state.estimated_tokens()`（上限 400，`state.rs:23`）。
- 影响：201–400 token 的 accepted `state_write`（含 `blackboard_write section=state`）写出的 journal 事件在 `validate_journal_file` payload 阶段违例（conformance.rs:464-535）⇒ 该 run journal 判 invalid（`journal-conformance`／doctor 读面）。本轮 jsonschema 复现：250-token accepted 载荷 → `250 is greater than the maximum of 200`。
- 处置建议（417 批）：schema `maximum` 200→400＋description 三处更新；conformance 钉改 401 拒＋补 400 边界正例。
- 关联：413 批档 §2 未提 runtime schema（漏项）。

### P3-1（415 §6 已登记，接受）D1 共享一次槽的并发归因

- `LastReminderTaskIds` 为全 toolset 共享一槽；并行读批（`PARALLEL_READ_TOOLS`）并发 `finalize_output` 时，取槽窗口可把 id 落进兄弟工具的 `ToolRunResult`。账本 `ReportedTaskCompletions` 在同一锁段内 insert ⇒ 同 id 至多一次、不重不丢；`source_id`／`dedupe_key` 正确，仅 `result_delivered` 紧随的 `tool_completed` call_id 归因可能非实际携带 reminder 的那条。
- 建议：登记为接受边界；若要精确归因，改 per-call 键控槽（不排期）。

### P4-1（台账）BACKLOG 无 0ea 独立条目段

- 407 批档 §6 写「BACKLOG … P1 开放项清单加 0ea＋条目段」；实测 `docs/BACKLOG_AND_PRIORITIES.md` 只有指针／计数／路由（4 行含 0ea），无条目段；详情段只在 `TODO.md:1332` 起（P1-0ea）。同型：0dt–0eb 均无 BACKLOG 段（近期体例漂移）。建议下次台账批统一，或勘误 407 §6 措辞。

### P4-2（读数口径）`field_token_breakdown` 的「表头＝total−Σ字段」

- `state.rs:322` 用 `saturating_sub` 推「表头」：provider tokenizer 非可加（跨行合并）时 Σ字段 可 ≥ total ⇒ 表头 记 0；只是拒绝提示读数，不影响预算判定。建议登记不修。

## §6 本轮自跑复核读数（2026-12-30）

| 套件 | 读数 | 与批档 |
|---|---|---|
| orz-tools --lib | **3074/0/6**（56.71s） | 415 同 |
| orz-loop --lib 串行 | **999/0/4**（140.66s） | 415 同 |
| orz-host --lib 串行（RUST_MIN_STACK=33554432） | **471/0/6**（64.62s） | 415 同 |
| xai-tool-types --lib | **100/0** | 415 同 |
| orz-assurance --lib | **311/0** | 415 同 |
| Python conformance | **18 passed** | 411 同 |
| orz-web frontend smoke（node 24） | 全部通过 | 411 同 |
| orz-bin hygiene_e2e（预编二进制） | **1/0** | 412 同 |
| `generate_orz_source_manifest.py --check` | valid（1508 条） | ✓ |
| `check_repository.py` | 59 errors／4 warnings（全 ledger-slimming 既有类） | 415 同 |

未复跑：orz-bin stdio_e2e（需重链接）、clippy／fmt（本轮零源码，无增量）。P1-1 复现＝Python jsonschema 对 250-token accepted 载荷判 `250 is greater than the maximum of 200`。

## §7 边界与未检查面

- S6（重建换装＋真机复验）与 S7（B7）未做：**在役 0.9.17 不含任何 0ea 修改**，真机验收（①–⑦）未发生。
- V4 五元组「抽查」无自动化钉（设计自认）；D3 不改词面 ⇒ G3 三套词典维持。
- 只读：未改任何源码／用户 `.gsa`；本批只新档＋台账行。

## §8 入口

- 审查对象：[407 批档](407_0EA_SURVEY_BUGS_AND_FEEDBACK_REGISTRATION_2026-12-29.md)／[409](409_0EB_CE_CANDIDATES_AND_0EA_REWIND_B7_2026-12-29.md)／[410](410_0EA_S1_IDLE_WAKE_LOCALSET_AND_BG_TIMEOUT_2026-12-29.md)／[411](411_0EA_S2_BTW_USER_NOTICE_RECEIPTS_2026-12-29.md)／[412](412_0EA_S3_SWEEP_SCOPE_AND_CLOSE_ARCHIVE_CLEANUP_2026-12-29.md)／[413](413_0EA_S4_FRICTION_POWERSHELL_NOTES_STATE_WRITE_POLL_HINT_2026-12-30.md)／[414](414_0EA_S5_FEEDBACK_FIRST_INFORMATION_FLOW_DESIGN_2026-12-30.md)／[415](415_0EA_S5_2_FEEDBACK_FIRST_INFORMATION_FLOW_IMPL_2026-12-30.md)／[S5 设计稿](../FEEDBACK_FIRST_INFORMATION_FLOW_DESIGN_2026-12-30.md)
- 证据：orz 子仓 `53949dd6`／`29f5253e`／`dfacfc59`／`f8e95021`／`5a238c52`；`runtime/state-write-event-payload-v0.2.schema.json`。
- 台账：TODO 416 批行／计数行；BACKLOG 本批记录指针／计数行；索引头 v4.376。
