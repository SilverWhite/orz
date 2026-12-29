# 407 批：真机五问题调查 bug／问题记录＋0ea 立项（SURVEY-BUGS-AND-FEEDBACK-FIRST）（2026-12-29）

> **用户令**（2026-12-29）：「请先写一份本次调查的bug与问题记录文档吧，并将其明确立项成为新待办项，方便后续进行修复和回看，该做的都做掉，已发现的内部摩擦都需要处理，降低模型的工作压力」。
> **三条方向裁决**：①「/btw 需要实际起作用才行，虽然重置也能做任务，但在强连续情况下模型重新摸当前情况会带来更大的压力」；②「轮询太笨了，也一直在往上下文中塞入大量的轮询结果，我个人考虑，关键的还是做好给模型的信息补充与反馈，只要进程和命令结果的回传清晰且稳定，就可以避免轮询压力」；③（2026-12-29 追补）「模型自己喜欢轮询或者短期轮询是可以的，用户可以手工干预轮询，但我们并不机械阻止轮询，太死板的边界不加，我们只保障模型在不轮询的情况下能收到合理的信息反馈」。
> **性质**：立项登记＋bug／问题记录批——**零源码、零重建、零换装**；未闭合计数 **73 → 74**（新增 P1 项 `0ea`）。
> **来源**：2026-12-29 跨时代只读调查（五问题逐条根因定位，未改任何源码或用户 `.gsa`）＋用户上列反馈。

## §0 结论

1. 调查确认 5 组问题（B1–B5，总表见 §1，逐条记录见 §2）：
   - **B1** 归档全量：唯一批量收卷路径＝headless `run()` 的 0cy sweep；Web 单会话归档链只归档一个。
   - **B2** `/btw` 实际不起作用：课程会话 `e8617982` 全 `.gsa` 零 `/btw` 痕迹、6 条用户输入全 `unprefixed_input` 触发 era 边界；Web 已放行 `/btw`，但空 `/btw` 的 `user_notice` 被 `void resp;` 丢弃（无反馈、无日志）。
   - **B3** 后台完成不回传＋界面卡死＋重放失败：`idle_wake_watcher` 内 `tokio::spawn` 在 LocalSet 外调 `spawn_local` → panic → release `panic = "abort"` 整个 child 崩溃；`RUN-892080ab-3` 只有 `run_preflight`。
   - **B4** 墙钟：`inject_terminal_default_timeout` 不看 `is_background`，给 `.py` 命令注入 600000ms；`resolve_effective_timeout` 当显式后台墙钟 600s 杀；文案却承诺「后台省略/0＝无上限」。
   - **B5** 动作错误／内部摩擦：PowerShell notes 只在 auto-bg 模板（enabled 模板缺失）；`state_write` 200-token 预算／禁分号／open≤3 反复拒绝；轮询被 idle kill。
2. 以 **`0ea`＝`SURVEY-BUGS-AND-FEEDBACK-FIRST`（P1，73 → 74）**立项，覆盖 B1–B5 修复＋三条方向裁决（`/btw` 端到端实效＋反馈优先的信息回流 B6＋不机械禁轮询〔裁决③〕）。批序 S1–S6 见 §5。
3. 已发现内部摩擦全量入账（§3 摩擦台账）：每一项都归入 0ea 的某一 S 阶段并附处置与验收判据，无遗漏、无丢弃。

## §1 总表

| ID | 严重度 | 问题 | 根因（一句话） | 归口 |
|---|---|---|---|---|
| B1 | P1 | 归档一个会话变成全部归档 | headless `run()` 调 0cy sweep：`sweep_session_leftovers(&cwd, None, &[])`（`orz-bin/src/main.rs:2372`），keep=None/live=[] 扫全部非 lease 会话 | 0ea-S3 |
| B2 | P0 | `/btw` 实际不起作用（强连续断） | Web 已放行 `/btw`→submitPrompt（`main.js:1757-1778`），但空 `/btw` 的 `user_notice` 被 `void resp;` 丢弃（`main.js:483`）且无 slash 收执可观测；现场零 `/btw` 痕迹 | 0ea-S2 |
| B3 | P0 | 后台完成不回传＋界面卡死＋刷新重放失败 | `idle_wake_watcher` 内 `tokio::spawn`（`acp_server.rs:7197`）→ `build_host` → PermissionBridge `spawn_local`（`manager.rs:1347`）在 LocalSet 外 panic → release `panic="abort"`（`orz/Cargo.toml:315`） | 0ea-S1 |
| B4 | P0 | 墙钟提示不清晰＋600s 误杀 | `inject_terminal_default_timeout`（`tools.rs:288-304`）不看 `is_background` → 注入 600000；`bash/mod.rs:1424-1444` 当显式后台 deadline | 0ea-S1 |
| B5 | P1 | 动作错误／内部摩擦 | 见 §3（PowerShell notes 缺 enabled 模板／state_write 预算／轮询 kill） | 0ea-S4 |
| B6 | P1 | 轮询压力（用户裁决②） | 信息回流不稳（B3/B4 诱因）＋缺清晰稳定的进程/命令结果反馈；非单点 bug | 0ea-S5 |

## §2 逐条记录

### B1 归档一个活跃会话→全部归档

**现场（用户原话）**：「目前归档某一活跃会话会将全部的活跃会话和已关闭会话一同归档。」

**结论**：
- 当前 0.9.17 的 Web 单会话归档链只归档一个：`main.js:1332-1350` `ui.archiveSession(s8)` → `POST /api/archives/{s8}`（`orz-web/src/server.rs:680-698`）→ `orz archive <s8>`（`orz-bin/src/main.rs:458-461`）→ `archive_session_on_demand`（`acp_server.rs:1582-1640`）→ 只写 `.gsa/archives/{s8}.json.gz`。该链不调 sweep、不遍历其它会话。
- 唯一批量路径＝**0cy 启动 sweep**：`orz-host/src/acp_server.rs:2407-2490` 的 `sweep_session_leftovers_with` 扫描全部会话足迹、排除 keep/live/lease 后全部 `rollup_session` 收卷并删活区侧车。headless `run()` 以 `keep=None, live=[]` 调用（`orz-bin/src/main.rs:2372`）→ 任何非 lease 会话都会进入归档。
- Web `session/new` 已改 no_sweep（`orz-host/src/stdio.rs:196-206`），`session/load` 亦不 sweep；**残留**：`acp_server.rs:6654` 旧 `close_session()` 仍挂 `PendingArchiveTicket`，`codex_app.rs:642` 仍在调用（同族归档语义残留）。
- **证据**：`D:\CLI\.gsa\archives` 61 包中同秒聚簇（2026-10-26 22:07:22×7／22:07:21×6／22:07:14×4 等）＝sweep 批量签名；Desktop 工作区旧包为逐个不同时间生成。
- **置信度**：代码事实确认；用户所见「Web 点归档看到全量」与当前源码不一致——需按「当时是否另起 `orz -p`／旧 bridge」核对。若是「新起 headless run 导致全量归档」则 `run()` sweep 即直接根因。
- **修复方向**：① 收窄 0cy sweep：仅扫可证无主/无 lease 的遗留会话；不默认扫全部（或改显式命令/开关触发）；② 至少把当前可恢复活跃会话传入 keep；③ 清掉旧 `close_session()` 归档票残留；④ 明确「用户显式单会话归档」与「启动遗留扫描」两语义。
- **验收**：headless 起新 run 不改动既有会话归档状态；Web 归档单会话后其他会话仍在（活区/归档列表逐项核）；archives 不再出现同秒批量新增（除非显式触发）。

### B2 `/btw` 实际不起作用

**用户裁决**：「/btw 需要实际起作用才行……强连续情况下模型重新摸当前情况会带来更大的压力。」

**现场证据**（课程会话 `C:\Users\1\OneDrive\文档\学业\环境设计基础课程设计\.gsa`，会话 `e8617982`，7 runs，0.9.17）：
- 全 `.gsa`（排除 Chrome profile）无 `btw` 字面量；`conversations/e8617982.json` 无 `btw`。
- 6 条真实用户输入全部无 `/btw` 前缀；6 条 `era_boundary` 事件 `trigger = unprefixed_input`；无 `supplement_delivered`／无 `fold_refused_same_era`。
- 6 个 era 折叠块（`compaction/blocks/e8617982-era-001..006.md`，547 KB→3.59 MB）——每次都是换代而非同代补充。

**代码面（0.9.17 已有 0dy 修复）**：
- `main.js:1757-1778` `eraPrefixRest`/`routeSlashInput` 把 `/btw`、`/checkpoint` 直送 `submitPrompt`（不再进 `runSlash` 白名单）；
- `orz-loop/src/era.rs` 剥 `/btw` 前缀并走同代补充；宿主空 `/btw` 返回 `user_notice = "同时代补充：内容为空，未拉起执行。"`（`acp_server.rs:4687`），不拉起 run、不落日志；
- Web `submitPrompt`（`main.js:423-530`）对响应 `void resp;`（`main.js:483`）——**不显示 `user_notice`** ⇒ 裸 `/btw` 用户看到「按了没反应」，且 journal 无痕可诊断。

**推断（三选一，日志无法判定）**：① 裸 `/btw` 被前端静默吞；② 实际输入非 ASCII `/btw`（如全角 `／btw`）或非前缀；③ 当时页面/bridge 旧版或缓存（当前二进制有 0.9.17 路由字面量，但不能证明当时内存态）。**已确认**：该会话 `/btw` 零执行痕迹、每次输入都被当无前缀触发 era 切换。

**修复方向**：
1. `/btw <内容>` 端到端真正生效：Web → prompt → 宿主 era 解析 → 同代补充投递（不换代、不重置），且**可见回执**（前端系统消息）；
2. 显示 `user_notice`（至少空 `/btw` 要有「内容为空，未拉起执行」的反馈）；
3. 可观测：journal/ledger 落 `slash_command_received`（原样 slash 命令）＋`supplement_delivered`（同代补充已投递）事件；
4. 全角 `/`：帮助文案明确「全角不被识别为命令」＋可给可见提示；
5. 回归钉：web smoke 断言 `/btw` 走 submitPrompt 不走白名单；宿主同代补充不换代；空 `/btw` 有 `user_notice`；端到端一次 Web→journal；
6. 「强连续」语义写进教学面：`/btw` 是不换代的同代补充；`/checkpoint` 是换代；无前缀＝换代（现状）。

**验收**：Web 打 `/btw <text>` → 不生成新 era 块／`era_boundary` 不出现；模型收到补充文本；journal 有收执；空 `/btw` 有可见反馈；`/help` 有新条目。

### B3 后台完成后不回传＋前端卡死＋重放失败（P0）

**现场**（`C:\Users\1\OneDrive\Desktop\新建文件夹\.gsa`，会话 `892080ab`）：
- `RUN-892080ab-1` 17:54–19:38；`RUN-892080ab-2` 19:39–19:40；后台训练 `01a2b704…` 于 **20:57:17** 完成；**20:57:24** 生成 `RUN-892080ab-3`——**仅 1 条 `run_preflight`**，无 `run_started`/`result_delivered`/终态；conversation 停在 19:40。
- 7s 时差＝watcher 2s tick＋5s 去抖窗（吻合）。

**根因链**：
1. `orz-host/src/stdio.rs:389` 在 LocalSet 内 `spawn_local(server.idle_wake_watcher())`；
2. `acp_server.rs:7077-7224` watcher 内部用 **`tokio::spawn`**（L7197）建唤醒 run → 调 `handle_session_prompt` → `build_host`（L6739-6825）→ `PermissionBridge` → `orz-workspace/src/permission/manager.rs:1347` `tokio::task::spawn_local` 的 panic（`tokio::spawn` 的任务不在 LocalSet 上下文）；
3. `orz/Cargo.toml:315` release `panic = "abort"` ⇒ 不是单个 task 失败，而是整个 `orz --stdio` child 直接 abort；
4. `bootstrap_session` 先写 `run_preflight` 再进 `build_host` ⇒ 精确现象「RUN-3 只有 preflight」；
5. 于是：结果没投递（唤醒 run 没进模型循环）、界面以为 run 还在→发消息卡住、刷新重放见 RUN-3 无终态→重放失败。
（`codex_app.rs:858` 同形态 spawn_local watcher，同 bug 覆盖。）

**修复方向**：watcher 内 `tokio::spawn` 改 `tokio::task::spawn_local`（或 LocalSet 内安全入口）；`codex_app` 同修；补 LocalSet 内 e2e（触发已完成后台任务 → 断言 `run_started`＋`result_delivered{boundary:"idle_wake"}`＋终态）；唤醒创建失败要给可见终态/错误（不能只留 preflight）。

**验收**：run 外后台任务完成后 ≤ 去抖窗自动起新 run、journal 见 `result_delivered`（boundary=idle_wake）、模型面收到 `[结果投递]`；无「只有 preflight 的 run」；Web 不再卡死、重放不失败。

### B4 墙钟提示不清＋600s 误杀（P0）

**现场**（`RUN-892080ab-1`）：seq1046（18:02:27）模型调用 `run_terminal_cmd { is_background: true }`（**没传 timeout**）；seq1053（18:02:30）起 task `01a2b6f3…`；约 600s 后（18:12:40）收到完成通知；模型 18:21 自记教训：「is_background=true 但未给 timeout → 后台任务在 600000ms(10min) 被超时杀掉；以后长任务必须显式 timeout:0」——并因此删掉已跑的 partial 结果重起。

**根因**（不是 BashTool 默认值，而是 host 注入层）：
- `orz-host/src/lib.rs:1428` 每次 `run_terminal_cmd` 前调 `inject_terminal_default_timeout(args)`；
- `orz-host/src/tools.rs:288-304` 只查 `timeout` 是否显式存在，**不看 `is_background`**；
- `tools.rs:210-277` 对首 token 解释器或 `.py` 等扩展名命令返回 `600_000`（任务命令 `A_R241_LAUNCH_FLATBETA.py` 命中）；
- `bash/mod.rs:1424-1444` `resolve_effective_timeout` 对 `Some(600000)`＋`is_background=true` 按「后台显式正数 timeout」→600s 墙钟；
- 与工具文案相悖：`bash/mod.rs:1751-1759` 说后台 omitted/0「runs until it exits / you stop it / session ends」。

**修复方向**：`inject_terminal_default_timeout` 遇 `is_background == true` 时不注入（omitted 当 0）；工具描述明确「前台默认 300s／程序 600s；后台省略或 0＝无上限；正数＝唯一墙钟」；可在 `is_background=true && timeout 缺失` 时给一条 just-in-time 机械提醒（让模型显式选 `0` 或正数）挂启动结果行；补测试：`is_background=true` 省略不注入 600000。

**验收**：`run_terminal_cmd{is_background:true}` 不传 timeout → 无 600000 注入、不 600s 被杀；启动结果行含「未设墙钟」提醒（或显式选值）；现有 `inject_terminal_default_timeout_respects_class_and_override` 增后台臂。

### B5 动作错误与内部摩擦（详见 §3）

### B6 反馈优先与轮询治理（用户裁决②③）

- 现状：轮询压力存在且确实把大量轮询结果塞进上下文——Desktop 会话中 `Start-Sleep`/`get_task_output` 循环被 `idle_killed`（`seq3176`，`wall_ms=480334`，reason=`no output growth or CPU activity for 300s`），用户两次提醒「怎么一直在动作」「轮询太累了，等结果就行」，模型才杀 sleep 进程。
- 用户方向：「关键的还是做好给模型的信息补充与反馈，只要进程和命令结果的回传清晰且稳定，就可以避免轮询压力」。
- **用户追加裁决③（2026-12-29）**：「模型自己喜欢轮询或者短期轮询是可以的，用户可以手工干预轮询，但我们并不机械阻止轮询，太死板的边界不加，我们只保障模型在不轮询的情况下能收到合理的信息反馈」。
- 设计原则（0ea-S5 承载）：
  - 进程生命周期的**完成事实**必须被稳定推送（B3 修好后 idle wake 是主通道）；
  - 命令结果回执稳定清晰（`[output] chars=… lines=… FFFD=…`、`[page]`、`took=`、`tool_heartbeat` 已有；统一语义/口径）；
  - **不机械阻止轮询（裁决③）**：模型自行轮询或短期轮询可以，用户可手工干预；不加死板边界；「重复轮询检测／提醒」若有，只作一次性、非阻断的提示；
  - 硬验收只保「**不轮询也能收到合理反馈**」：完成事实稳定推送＋命令结果回执清晰稳定（上两条）；轮询结果若大量回灌，只做工具结果预算／增量口径（非阻断）；
  - 教学面：`is_background` 描述已写「do not poll or sleep-wait」；B4 修好后该承诺才真正成立（承诺「不必轮询」，不是「禁止轮询」）。

## §3 内部摩擦全量台账（已发现项，全部入 0ea）

| 编号 | 摩擦 | 现场／证据 | 现状根因 | 处置（0ea 阶段） |
|---|---|---|---|---|
| F1 | Windows PowerShell 语法教学缺位 | 课程会话 `run_terminal_cmd` 35 条 exit 1；`RUN-e8617982-1 seq101/102` `python - <<'EOF'` 报「重定向运算符后面缺少文件规范」；`RUN-e8617982-0 seq91/92` `python -c` 多行引号被 PowerShell 割裂；`RUN-e8617982-1 seq1313/1314` bytes ASCII 字面量；Desktop 6 条 exit 1 | auto-bg 模板有 `Windows PowerShell notes:`（`bash/mod.rs:1739-1741`），但生产 `default_description_template_enabled`（1744-1765）没有；`tools.rs:180` 设 `hide_background_input:false` 走 enabled 模板 | S4：把 notes 搬进 enabled 模板＋禁止 heredoc 示例（`@'…'@` 送 `python -` 或临时 `.py`）＋Windows 下检测 `<<'EOF'` 给 pre-dispatch 纠正错误 |
| F2 | `state_write` 预算过紧、规则不透明 | 课程会话约 10 次被拒，Desktop 2–3 次；常见 `state 超出预算（provider tokenizer 计数 238/200 token）`、`state open 条目过多（4 > 3）`、`不得包含分号` | `state.rs:19` `STATE_MAX_TOKENS=200`；`state.rs:368` 禁中英文分号；`open` 最多 3 条；拒绝只提示裁剪、不显示各字段占用 | S4：预算提高或软目标；拒绝时回显各字段 token；数组输入不禁分号（分号仅文本分割用）；`open` 上限放宽或自动合并 |
| F3 | 轮询被 idle kill | Desktop `RUN-892080ab-1 seq3176` `idle_killed`（480s，300s 无输出/CPU）；用户两次叫停轮询 | 诱因＝B4 600s 误杀＋B3 唤醒不可用；无「轮询无益」机械引导 | S1 修 B3/B4 后自然消解；S4 只做可选非阻断提示（裁决③：不机械禁轮询） |
| F4 | 前台/后台墙钟语义与文案不一致 | B4 同 | `inject` 不看 is_background | S1 随 B4 |
| F5 | 归档语义残留（旧 close_session 归档票） | `acp_server.rs:6654` 保留旧 close_session；`codex_app.rs:642` 调用 | 0dk 之后 Web 走 release_session，但旧路径未清 | S3 顺手核清／记边界 |
| F6 | `/btw` 无收执、不可观测 | B2 同：全 `.gsa` 零 `/btw` 痕迹、无日志可判 | 无 `slash_command_received` 落账；Web 丢 `user_notice` | S2 |
| F7 | 调查中观察到的其它错误（记录，不单列） | 课程会话 `browser_read` 11 次错误、对话侧非终端的其它错误 | 未定位到统一根因（未深挖，留观察） | 记入 0ea 观察；若复现再立项 |

（计数说明：event journal 的 `tool_completed` 错误计数＝课程 35／Desktop 6；对话文本里「exit:1」字样有内容误命中，**以 journal 口径为准**。）

## §4 调查置信度与边界

- 已确认（源码＋journal 双证）：B3、B4、B5、B1 的 sweep 路径。
- 事实确认、路径推断：B2（零痕迹是事实；三选一原因无法从日志区分）；B1（用户所见与 Web 单会话链不一致，需对当时动作）。
- 只读边界：本批未改任何源码/`.gsa`；用户会话数据原样保留。

## §5 `0ea` 立项（`SURVEY-BUGS-AND-FEEDBACK-FIRST`）

- **优先级**：P1；**计数**：73 → 74。
- **范围**：B1–B6 全量。
- **批序**：
  - **S1（P0 落码，随下一源码批）**：B3 idle-wake LocalSet panic 修复＋B4 `inject_terminal_default_timeout` 后台臂修复＋测试钉。
  - **S2**：B2 `/btw` 端到端实效＋`user_notice` 展示＋`slash_command_received`／`supplement_delivered` 可观测＋回归钉。
  - **S3**：B1 0cy sweep 作用域收窄＋归档语义清理＋验收。
  - **S4**：B5 摩擦（F1 PowerShell notes、F2 state_write、F3 轮询提醒）。
  - **S5**：B6 反馈优先信息回流设计（S1 设计稿：进程/命令回执面统一、唤醒完成投递闭环、不轮询也有合理反馈；不机械禁轮询〔裁决③〕）。
  - **S6**：载体重建/换装（下次窗口）＋真机复验（可与 0dv S4 等合并窗）。
- **验收（总）**：
  1. 后台任务 run 外完成 → 自动唤醒 run → `result_delivered{boundary:idle_wake}` 可见，无 preflight-only run；
  2. `is_background:true` 省略 timeout 不被注入 600000、不被 600s 杀；
  3. Web `/btw <text>` 同代补充生效、有收执、不换 era；空 `/btw` 有可见反馈；
  4. headless 启动不平白归档既有会话；Web 单会话归档只动该会话；
  5. PowerShell notes 进 enabled 模板；`state_write` 报错可读、数组分号放行；
  6. 不轮询也能收到合理反馈（无 600s 误杀＋完成推送/唤醒可用＋命令回执稳定）；不机械禁轮询（裁决③）。
- **边界**：不动 TER 前台语义；不改 ADR-0010 既有裁决（除本立项所需）；不引入新模型工具；不重写用户数据。

## §6 台账 / 入口

- 本档：[`407 批档`](407_0EA_SURVEY_BUGS_AND_FEEDBACK_REGISTRATION_2026-12-29.md)
- `TODO.md`：计数行 73 → 74；开放项路由 P1 加 `0ea`；P1 条目 `0ea`。
- `docs/BACKLOG_AND_PRIORITIES.md`：本批记录指针→407；未闭合计数 73 → 74；P1 总览加 `（0ea）`；P1 开放项清单加 `0ea`＋条目段（**417 批补**：独立条目段已于 417 处理批补入 `### 0ea`；416 P4-1 的缺段发现闭合）。
- `CLI_PROJECT_INDEX.md`：索引头 v4.366 → v4.367（最近整理 2026-12-29，407 批）。
- 关联：0dv（idle wake；B3 是它的 S2 落码缺陷）／0dx（era/`/btw`）／0dy（Web `/btw` 路由）／0dz（墙钟）／0cy（sweep）／0dk（会话生命周期）。
