# 411 批：0ea S2 落码——B2 `/btw` 端到端（`user_notice` 透传＋`slash_command_received` 收执）（2026-12-29）

> 用户令：「请继续进行0ea S2吧」。范围＝0ea S2（[407 批档](407_0EA_SURVEY_BUGS_AND_FEEDBACK_REGISTRATION_2026-12-29.md) §2 B2／§5 S2）＋回归钉。**性质**：S2 落码批——计数 75 不变；零版本 bump 零重建零换装（S6 才换装）；不推送。子仓 orz `29f5253e`（12 文件，+459/−37）。

## §0 结论

1. **B2 三处断点同批闭合**：
   ① `stdio.rs` `PromptRequest` 旧 `Ok(_) => PromptResponse::new(EndTurn)` **把 `handle_session_prompt` 的整个 JSON 值丢弃**——`user_notice` 根本到不了任何 ACP 客户端（Web/TUI 都收不到）。新 `prompt_response_from_value`：`user_notice` → `PromptResponse._meta["user_notice"]`（无 notice 不写 `_meta`）。
   ② Web `main.js` `submitPrompt` 的 `void resp;` → `showUserNotice(resp)`（读 `resp._meta.user_notice` → `vm.addSystemMessage`＋`renderAll`）；`/checkpoint` 的 `.then` 改读 `resp.user_notice`／`switched`（旧实现一律报「检查点已建立」）。
   ③ 可观测：新 journal 事件 **`slash_command_received`**（EventType＋v0.2 契约链）——idle 路径（`run_started → [era_boundary] → slash_command_received → prompt_submitted`）与在途 loop-top drain 路径（分流点先落收执：EmptySameEra／Checkpoint／SameEra 三臂）双路径收执：`raw`＝原样 slash 命令、`command ∈ {btw,checkpoint}`、`character_count`＝raw chars。B2 现场「全 .gsa 零 /btw 痕迹」的可观测补口（`prompt_submitted` 只留剥前缀正文）。
2. **idle `/btw <text>` 可见收执**：成功 payload 的 `user_notice` 并入「同时代补充：已投递（不换时代，本时代继续）。」（负担→时代→btw 三段换行拼接）；`prompt_submitted.prompt` 为剥前缀正文、`era_boundary` 不出现（不换 era）。
3. **空 `/btw` 有可见反馈**：`EmptySameEra` 早返 `user_notice`（既有，零 run 零 journal 零 run 序号消耗）此后经 `_meta` 在 Web/TUI 上屏。
4. **全角「／」**：`submitFromInput` 对 `／` 开头输入给可见提示（flash）并保留草稿；`/help` 命令页 `/btw` 行明示「全角「／」不被识别为命令」，`/checkpoint` 行标「（换代）」。
5. **测试钉（红绿口径）**：见 §4。读数见 §5。

## §1 `user_notice` 透传（stdio `_meta` → Web/TUI）

- `crates/orz-host/src/stdio.rs`：新 `prompt_response_from_value(&serde_json::Value) -> PromptResponse`——`value["user_notice"]`（字符串）写 `response.meta = Some(Map{"user_notice": …})`；`PromptRequest` 分支 `Ok(value) => PromptResponse(prompt_response_from_value(&value))`。
- 载荷语义：ACP `PromptResponse._meta` 是协议预留扩展位（schema：`pub meta: Option<Meta=Map<String,Value>>`，serde `rename="_meta"`）；扁平键 `user_notice`。
- Web `crates/orz-web/assets/app/main.js`：新 `showUserNotice(resp)`（`resp._meta.user_notice` → `vm.addSystemMessage(notice, false)`＋`renderAll()`）；`submitPrompt` 尾部 `void resp;` → `showUserNotice(resp);`。`runSlash` 的 `/checkpoint`：`resp.user_notice` 优先 → 无 notice 按 `resp.switched === false` 报「检查点未执行（无可折叠内容）」，否则「检查点已建立：时代已切换」。
- TUI `crates/orz-tui/src/runner.rs`：`ClientMsg::PromptCompleted { Ok(response) }` 读 `response.meta["user_notice"]` → `app.content.add_system_message(notice, false)`。
- `crates/orz-web/assets/app/dialogs.js`：帮助命令页条目更新（`/btw` ＝「同代补充（不换时代）… 全角「／」不被识别为命令」；`/checkpoint` ＝「空闲时切换时代（换代）；可附输入并立即发送」）。
- 全角提示：`main.js` `submitFromInput`——`text.startsWith('／')` → `flash('全角「／」不被识别为命令：请改用半角 /（如 /btw 或 /checkpoint）')` 并 `return`（草稿保留）。

## §2 `slash_command_received` 事件契约（v0.2）

- Rust：`orz-assurance/src/journal/event.rs` `EventType::SlashCommandReceived`（无法官族／无 Python 镜像新族——`prompt_submitted`／`supplement_delivered` 同姿态）。
- 父仓：`runtime/slash-command-received-event-payload-v0.2.schema.json`（新，required `command`/`raw`/`character_count`；`command` enum `["btw","checkpoint"]`；`raw` minLength 1；`character_count` integer ≥1，chars 口径）；`runtime/run-event-v0.2.schema.json` enum +`slash_command_received`；`runtime/run-event-payload-registry-v0.1.json` v02 +条目（v02 50→51，v01=34）；fixtures 三件（envelope `slash-command-received.valid.json`／payload `slash-command-received.minimal.valid.json`／`slash-command-received.constraint.invalid.json`（command=help 违 enum 一处））；`scripts/generate_run_event_fixtures.py` 登记（注：生成器表预存落后三件 `era_boundary`/`model_call_usage`/`run_preflight` 系旧漂移，非本批引入，未修）；`assurance/run_event_journal_validation.py` 头注 v02=47→51 校准。
- 载荷构造单源：`orz-loop/src/era.rs::slash_command_receipt(command, raw)`（`character_count = raw.chars().count()`）。
- 落账时序：
  - **idle**（`acp_server.rs handle_session_prompt`）：`resolve_era_trigger` 后按 `parse_input_intent(prompt)` 造 `slash_command_payload`（SameEra→`btw`／Checkpoint→`checkpoint`，Plain/Empty→无）→ `controller.set_pending_slash_command(payload)` → `run_turn` 在 `journal_pending_era_boundary` 之后、`prompt_submitted` **之前** `journal_pending_slash_command`（取走即清）。
  - **在途**（`agent_loop.rs` loop-top drain 分流）：`EmptySameEra`／`Checkpoint`／`SameEra` 三臂先 `SlashCommandReceived{raw=剥前缀前原文}`，再走既有 GateDecision／剥前缀投递（`/btw` 投递事实随后由 `supplement_delivered` 承载）。
- 边界：空 `/btw`（idle 早返）与裸 `/checkpoint`（idle 走 `_orz/checkpoint` ext）**无 run 无 journal**——可见反馈走 `user_notice`，不落收执。idle `/btw <text>` **不**额外落 `supplement_delivered`（避免与 0di 队列 `supplement_seq` 撞号；在途 `/btw` 已有 `supplement_delivered`）。
- `orz-tui/src/bridge.rs`：新 EventType → `TuiEvent::Unknown`（journal-only 观测事实，同 `BudgetCueInjected`／`ToolHeartbeat` 姿态）；Web projection 默认臂忽略。

## §3 `/btw` 端到端（Web → 宿主 → journal）

- Web 既有 0dy 路由（`routeSlashInput`：`/btw …` 与带参 `/checkpoint …` 直通 `submitPrompt`；裸 `/checkpoint` 走 ext）**不动**。
- idle `/btw <text>`：host `resolve_era_trigger` 剥前缀（不触发 era）→ run prompt＝正文 → journal：`slash_command_received`（原样）＋`prompt_submitted`（正文）＋无 `era_boundary`；`user_notice` 含「同时代补充：已投递（不换时代，本时代继续）。」。
- 运行中 `/btw <text>`：Web `queueSupplement` → `_orz/queue_append` → loop-top drain：`slash_command_received`（原样）＋`supplement_delivered`（剥前缀正文）＋无 era 事件。
- 空 `/btw`：host 早返 `user_notice = 「同时代补充：内容为空，未拉起执行。」`（不消耗 run 序号）→ 经 `_meta` 上屏。

## §4 测试钉（本批）

| 钉 | 位置 | 断点 |
|---|---|---|
| `second_prompt_continues_hash_chain`（扩） | `acp_server.rs` tests | 首 run 12 事件／次 run（`/btw world`）13 事件；`slash_command_received{command:btw,raw:"/btw world",character_count:10}` 在 `prompt_submitted` 之前；`prompt_submitted.prompt=="world"`；无 `era_boundary`；`user_notice` 含「同时代补充：已投递」 |
| `idle_slash_receipt_lands_between_started_and_prompt_submitted`（新） | `controller.rs` tests | `run_started → slash_command_received → prompt_submitted` 序；载荷三键；待命一次性取走 |
| `era_queue_items_split_at_loop_top`（扩） | `controller.rs` tests | 在途三臂收执＝`[("btw","/btw 补充一点"),("btw","/btw"),("checkpoint","/checkpoint")]`；机械项／无前缀项无收执 |
| `slash_command_receipt_payload_shape`（新） | `era.rs` tests | 载荷三键＋chars 口径 |
| `prompt_response_carries_user_notice_in_meta`（新） | `stdio.rs` tests | `_meta.user_notice` 透传；无 notice 不写 `_meta` |
| `session_new_and_prompt_over_real_frames`（扩） | `orz-bin/tests/stdio_e2e.rs` | 真帧 `session/prompt /btw` → `result._meta.user_notice` 含「同时代补充」；run 目录仍 1 |
| `0ea S2` smoke 段（新） | `orz-web/tests/frontend_smoke.mjs` | `_meta.user_notice` 上屏；无 notice 不多行；全角「／」提示＋草稿保留 |

## §5 读数与门禁

| 套件 | 读数 | 备注 |
|---|---|---|
| orz-assurance --lib | **311/0** | 基线持平（新事件无法官族） |
| orz-loop --lib | **995/0/4**（14.74s） | 993→995（+2 新钉） |
| orz-host --lib 串行（RUST_MIN_STACK=33554432，--test-threads=1） | **469/0/6**（64.41s） | 468→469（+1 stdio 单测） |
| orz-web --lib | **79/0** | 基线持平 |
| orz-web frontend smoke（node） | **69 ok 全过** | 基线 68＋1 |
| orz-bin --test stdio_e2e | **1/0** | 扩帧断言 |
| orz-tui --lib | 186 过／9 败（预存 ACAF fail-closed 环境类，383/298 档在案）；`bridge::tests` **8/0** | 未新增失败（stash 对照类同） |
| pytest `runtime/tests/test_run_event_conformance.py` | **18 passed** | enum/fixture/registry 派生全覆盖 |
| cargo check | assurance／loop／host／tui／bin／web 全绿 | |
| cargo fmt --all -- --check | 净 | |
| clippy 四 crate（lib＋tests） | 改动行零命中（预存告警同基线） | 新符号零告警 |
| manifest 重算 | 1507 条，12 行变更（12 文件） | `--check` valid |
| 仓库门禁 `check_repository.py` | **59 errors＝全 ledger slimming 既有类**（410 基线 59 持平；触碰行零命中；批档 git add 后 6 条断链清零；INDEX 头行超长经压缩 1664→1189 ≤1200 清零） | 预存 ledger slimming 不自动改 |

**红绿证（语义逐位）**：旧 `Ok(_) => PromptResponse::new(EndTurn)` 与 `void resp;` 的丢弃行为由源码实证（改前）；新钉 `prompt_response_carries_user_notice_in_meta` 断言 `_meta` 透传、`0ea S2` smoke 断言上屏——如回退 `prompt_response_from_value`，e2e `session_new_and_prompt_over_real_frames` 的 `_meta` 断言 FAILED。

## §6 边界与不做

- 0ea 其余阶段（S3–S7）不动；零 bump 零重建零换装（S6 窗口）。
- 不推送（用户令未及）。
- 不改：`resolve_era_trigger` 判定语义；0di 队列语义；`supplement_delivered` 契约；Web `/btw` 路由（0dy）；`_meta` 其它键。
- 预存（不在本批）：`generate_run_event_fixtures.py` 表落后三件（`era_boundary`/`model_call_usage`/`run_preflight`）——本批注释登记，未修。
- 未做真机（S6 窗）：载体不含本批改动（0.9.17 在役）。

## §7 入口

- 立项：[407 批档](407_0EA_SURVEY_BUGS_AND_FEEDBACK_REGISTRATION_2026-12-29.md)（§2 B2／§5 S2）／[410 批档](410_0EA_S1_IDLE_WAKE_LOCALSET_AND_BG_TIMEOUT_2026-12-29.md)（S1）。
- 台账：TODO 0ea S2 → [x]＋411 批行；BACKLOG 本批记录指针；索引头 v4.370 → v4.371。
- 关联：0dx（era/`/btw`）／0dy（Web `/btw` 路由）／0di（`supplement_delivered`）／0dv（idle wake）。
