# 410 批：0ea S1 落码——B3 idle-wake LocalSet panic 修复＋B4 后台墙钟注入臂（2026-12-29）

> 用户令：「请开始进行0ea S1吧」。范围＝0ea S1（[407 批档](407_0EA_SURVEY_BUGS_AND_FEEDBACK_REGISTRATION_2026-12-29.md) §2 B3/B4）两条＋测试钉。**性质**：S1 落码批——计数 75 不变；零版本 bump 零重建零换装（S6 才换装）；不推送。子仓 orz `53949dd6`（2 文件，+210/−3）。

## §0 结论

1. **B3 修复**：`acp_server.rs` `idle_wake_watcher` 内唤醒 run 创建 `tokio::spawn` → `tokio::task::spawn_local`（`acp_server.rs:7206`）。两入口（`stdio.rs:389`、`codex_app.rs:858`）均以 `spawn_local` 在 LocalSet 中起挂观察者——旧 `tokio::spawn` 建出的任务不在 LocalSet 上下文，`handle_session_prompt` → `build_host` → `PermissionBridge` → manager `spawn_local`（`orz-workspace/.../manager.rs:1347`）直接 panic；release `panic = "abort"` 整个 child 崩溃，`RUN-892080ab-3` 只留 `run_preflight`（407 档 B3 根因链）。doc 注释同步更正（旧「stdio 多线程走 `tokio::spawn`」不成立——stdio 也是 `spawn_local`）。
2. **B4 修复**：`tools.rs` `inject_terminal_default_timeout` 增 `is_background` 短路（新 `args_is_background`，与 `BashToolInput` 的 lenient bool 反序列化同源）：`is_background: true` 时不注入分层默认 600000/300000——后台 omitted／0 语义＝无上限（`resolve_effective_timeout` → `Duration::MAX`），显式 timeout（含 0）原样保留；`background_started_summary(timeout_explicit=false)` 既有「No timeout was set …」一行随修自动成立（验收「未设墙钟」提醒）。
3. **测试钉**：新 e2e `idle_wake_watcher_creates_wake_run_inside_local_set`（LocalSet 内 `spawn_local` 起观察者→预置 completed 后台任务→tick 2s 开窗→tick 4s 窗满开火→唤醒 run 落 `run_started`＋`prompt_submitted=IDLE_WAKE_PROMPT`＋`result_delivered{boundary:"idle_wake", source_id:task}`＋`run_finished`）＋`inject_terminal_default_timeout_respects_class_and_override` 扩后台五臂（true／字符串 "true" 不注入；false 仍注入 600000；显式 120000／0 原样）。**红绿证**：临时把 `spawn_local` 换回 `tokio::spawn` 跑新 e2e → 如实 FAILED（`spawn_local` called from outside of a `task::LocalSet` panic＋断言），恢复后绿。

## §1 B3 修复（idle-wake LocalSet panic）

- 改动：`crates/orz-host/src/acp_server.rs` `idle_wake_watcher` 窗满开火臂 `tokio::spawn(async move { … handle_session_prompt … })` → `tokio::task::spawn_local`（`acp_server.rs:7206`）；`idle_wake_watcher` doc 注释更正为「必须在 LocalSet 内经 spawn_local 起挂（stdio.rs:389 与 codex_app.rs:858 两入口同形）」。
- 根因链（407 档 B3，逐条已在案）：`stdio.rs:389`／`codex_app.rs:858` 在 LocalSet 里 `spawn_local(server.idle_wake_watcher())` → watcher 的 `tokio::spawn` 建出的任务不在 LocalSet 上下文 → `handle_session_prompt` → `build_host` → `PermissionBridge`（IP6）→ `manager.rs:1347 spawn_local` panic → release `panic = "abort"`（`orz/Cargo.toml:315`）⇒ 整个 `orz --stdio` child 崩，`bootstrap_session` 已写 `run_preflight` ⇒ `RUN-892080ab-3` 只有 preflight 的现场。
- 覆盖面：`codex_app.rs:858` 入口同调用同一 watcher，随修同愈（不改 codex_app.rs 本体）。两入口本就 `spawn_local` ⇒ watcher 内再 `spawn_local` 合法（LocalSet 上下文随任务）。
- 未动：观察者其余语义（2s tick、去抖窗、pending/seen 回执、冷却）不变。

## §2 B4 修复（后台墙钟注入臂）

- 改动：`crates/orz-host/src/tools.rs` `inject_terminal_default_timeout`（:295）增 `if args_is_background(&args) { return args; }`；新私有 `args_is_background`（:319）——用一个单字段 `serde::Deserialize` 结构借 `orz_tools::types::schema::deserialize_lenient_bool`（与 `BashToolInput.is_background` 同源：`true`/`"true"`/`"yes"`/`"1"`/`1`；`null`→false），失败回落 false（保持旧注入行为，最终由工具侧严格反序列化裁决）。
- 语义：`is_background:true`＋省略 timeout → 不注入 → `BashParams.timeout: None` → `resolve_effective_timeout(None, true, …)` → `Duration::MAX`（既有钉 `background_none_is_unbounded_without_max_config`）；显式 `timeout`（含 0、120000）原样保留（`timeout_present` 短路在前）。`background_started_summary` 的 `timeout_explicit = input.timeout.is_some_and(|ms| ms > 0)` 现为 false ⇒ 起任务结果行自带「No timeout was set: this task runs until it exits, you stop it, or the session ends. Set timeout explicitly …」一行（验收②的「未设墙钟」提醒；既有钉 `background_started_summary_states_session_domain_boundary` 在案）。
- 未动：教学模板（0dz 后已写「后台 omitted/0 无上限；正数＝唯一墙钟」）、`resolve_effective_timeout`、`max_timeout_secs` 语义、前台两档默认注入。

## §3 测试钉（本批）

| 钉 | 位置 | 断点 |
|---|---|---|
| `idle_wake_watcher_creates_wake_run_inside_local_set`（新 e2e） | `acp_server.rs` tests（:7753） | LocalSet 内 spawn_local 观察者；预置 completed 后台任务（`echo wake-e2e`，owner 本会话）；`ORZ_IDLE_WAKE_DEBOUNCE_MS=1000`（下限）；轮询至 `run_finished`；断言 `run_started`、`prompt_submitted.prompt==IDLE_WAKE_PROMPT`、恰一条 `result_delivered{boundary:"idle_wake",suppressed:false,source_id:task_id}` |
| `inject_terminal_default_timeout_respects_class_and_override`（扩臂） | `tools.rs` tests | 后台 true／字符串 "true" 不注入；false 仍注入 600000；显式 120000／0 原样 |

**红绿证（B3 e2e）**：临时把 `spawn_local` 换回 `tokio::spawn` → `thread … panicked at …tokio-1.52.3/src/task/local.rs:445:29: spawn_local called from outside of a task::LocalSet or runtime::LocalRuntime` ＋ 断言 FAILED（29.65s）。恢复后：`idle_wake` 三钉全绿（12.78s）。e2e 耗时构成探针：watcher tick 2s 开窗 → tick 4s 开火；`handle_session_prompt` 本机基线 ~8.25s（普通 prompt 测试 `session_prompt_produces_valid_journal_chain` 同为 8.27s）——非本批引入。

## §4 读数与门禁

| 套件 | 读数 | 备注 |
|---|---|---|
| orz-host 全量串行（RUST_MIN_STACK=33554432，--test-threads=1） | **468/0/6**（66.45s） | 467＋1 新 e2e |
| cargo check orz-bin／orz-tui／orz-codex | 绿 | 下游消费面 |
| clippy orz-host（lib test） | **43（33 dup）＝干净基线持平**（404 同读数） | 改动行零命中 |
| fmt／`git diff --check` | 净 | |
| manifest 重算 | 1507 条；恰 2 行变更（acp_server.rs、tools.rs） | `--check` valid |
| 仓库门禁 `check_repository.py` | error_count **59**＝全 `ledger slimming` 既有类（409 批 60 → 59：本批 P1 路由行加 2026-12-29 后不再越龄）；本批触碰行零命中 | 批档入库 git add 后 6 条断链清零 |

## §5 边界与不做

- 0ea 其余阶段（S2–S7）不动；零 bump 零重建零换装（S6 窗口）——在役 0.9.17 不含本修（S6 前真机仍可复现 B3/B4 窗口）。
- 不推送（用户令未及）。
- 范围外（本批未动）：B1／B2／B5–B7；`resolve_effective_timeout` 语义；教学模板文案。

## §6 入口

- 立项：[407 批档](407_0EA_SURVEY_BUGS_AND_FEEDBACK_REGISTRATION_2026-12-29.md)（§2 B3/B4、§5 S1）／[409 批档](409_0EB_CE_CANDIDATES_AND_0EA_REWIND_B7_2026-12-29.md)。
- 台账：TODO 0ea S1 → [x]＋410 批行；BACKLOG 本批记录指针；索引头 v4.370。
- 关联：0dv（idle wake，403/404）／0dz（墙钟，397）／0ea S6（重建换装）。
