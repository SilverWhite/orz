# 412 批：0ea S3 落码——B1 0cy sweep 作用域收窄＋旧 close 归档票清理（2026-12-29）

> 用户令：「请继续0ea S3。」范围＝0ea S3（[407 批档](407_0EA_SURVEY_BUGS_AND_FEEDBACK_REGISTRATION_2026-12-29.md) §2 B1／§3 F5／§5 S3）。**性质**：S3 落码批——计数 75 不变；零版本 bump 零重建零换装（S6 才换装）；不推送。子仓 orz `dfacfc59`（5 文件 +343/−273：`acp_server.rs`、`codex_app.rs`、`main.rs`、`SECURITY.md`、新 `hygiene_e2e.rs`）。

## §0 结论

1. **B1 修复（启动侧 sweep 收窄）**：
   - `hygiene_enabled` **缺省翻关**（仅 `ORZ_GSA_HYGIENE=1|on|true|yes` 显式开启）；headless `orz -p` 起点调用不再默认扫全部会话。
   - 新增 `recoverable_session_keys` 可恢复会话保护集＋`sweep_session_leftovers_startup_with` 收窄入口：任何带 `conversations/orientation/activations/grill` 侧车、`.gsa/sessions/*.owner.json|*.closed|*.lease` 或归档包的会话一律保护；即便显式开开关，也只收卷「只有孤儿 run/压缩足迹、没有任何会话记录且无 lease」的候选。
   - `session/new` 全部入口不再触发 0cy 收卷（`handle_session_new_with_options`／`_no_sweep` 兼容别名；codex app-server 随同收口）；低层 `sweep_session_leftovers_with` 保留为显式维护/钉子入口。
2. **F5 修复（旧 close 归档票清理）**：
   - 撤除 `PendingArchiveTicket`／`pending_archives`／`spawn_archive_task`／`take_deferred_archive` 全链；`close_session` 与 codex `thread/unsubscribe` 只释放元数据与运行资源，**不再归档**，侧车保留（0dk §6「close 不是 archive」）。
   - 显式单会话归档（Web「归档」→ `orz archive` → `archive_session_on_demand`）语义不动，补邻接会话保护断言。
3. **验收读数**：orz-host 全量串行 **470/0/6**（+1 孤儿测试；原 close 推迟票两钉改写为 no-archive 两钉）；orz-bin `hygiene_e2e` **1/0**＋`stdio_e2e` **1/0**；`cargo check` 下游 orz-bin／orz-tui／orz-codex 绿；fmt／diff-check 净；clippy 改动行零命中；manifest 1508 条（新增 1 文件后重算）valid；门禁 59 errors 全既有 ledger-slimming 类（触碰行零命中）。

## §1 B1：0cy sweep 作用域收窄

- **旧根因**：`orz-bin/src/main.rs` `run()` 起点无条件 `sweep_session_leftovers(&cwd, None, &[])`；`sweep_session_leftovers_with` 只排除 keep／live／OS lease，凡无 lease 的会话（包括已关闭与空闲可恢复会话）全被 `rollup_session` 收卷并删活区源。旧的 `handle_session_new_with_options`（329 后仅 codex app-server 等入口仍在用）也仍挂 sweep（`sweep_enabled=true`）。
- **改动**：
  - `acp_server.rs::hygiene_enabled_from`：缺省 false；显式真值 `1/on/true/yes` 才 true。
  - `acp_server.rs::recoverable_session_keys`（L2396）：扫描会话记录面（conversations/orientation/activations/grill）＋ `.gsa/sessions` 的 `.owner.json/.closed/.lease`＋归档包名，取 8 字符会话键集合。
  - `acp_server.rs::sweep_session_leftovers_startup_with`（L2470）：把保护集并入 `live_sessions` 后调用低层 sweep；生产入口 `sweep_session_leftovers` 只走此入口。
  - `orz-bin/src/main.rs`（L2375）：headless 起点仍调用 `sweep_session_leftovers`（显式开关开启时才动作），并传 `Some(&headless_session_id)` 作 keep；注释同步「默认关＋只扫孤儿」。
  - `handle_session_new_with_options`／`_no_sweep`（L4198/L4219）：删除 attach 路径上的 sweep 块，`_no_sweep` 保留为兼容别名；codex app-server 的 `thread/start` 自动随之不扫。
- **语义边界**：生产启动面缺省不扫；显式开 `ORZ_GSA_HYGIENE=1` 后只扫「无任何会话记录且无 lease」的孤儿足迹；显式单会话归档与低层显式维护 sweep 仍可全量处理候选。

## §2 F5：close 归档票清理

- **改动**：删除 `PendingArchiveTicket` 结构、`pending_archives` 字段/初始化/teardown 清理、`spawn_archive_task`、`take_deferred_archive` 及 prompt 五处早退/success 尾的消费调用；`close_session`（L6660）不再检查 run-in-flight、不构造 ticket、不 spawn archive。`codex_app.rs` unsubscribe 注释同步（归档是用户显式动作）。
- **语义**：close 只移除会话表行、释放 lease／取消终端 actor／关闭浏览器进程／清理 runs 与 pending_cancels；侧车与归档包都不动。run 结束也不再因历史 close 票补归档。
- **显式归档**：`archive_session_on_demand` 保持原样（单会话）；Web/CLI 链不改。

## §3 测试钉（本批）

| 钉 | 位置 | 断点 |
|---|---|---|
| `startup_sweep_protects_recoverable_sessions_and_close_does_not_archive`（N2 改写） | acp_server.rs tests :12789 | `session/new` 不扫兄弟；`close_session` 不落包不删侧车；启动收窄扫描（enabled=true）保护可恢复会话；低层显式 sweep 仍能收卷（显式维护路径保留） |
| `startup_sweep_only_takes_ownerless_orphan_footprints`（新） | acp_server.rs tests :12863 | 有侧车会话保留；无会话记录的孤儿 run 足迹被收卷并落包 |
| `close_session_does_not_archive_at_close_or_run_tail`（改写） | acp_server.rs tests :10262 | prompt 成功后 close：无 archive 包、无 ARC journal、侧车保留 |
| `close_with_active_run_leaves_no_deferred_archive`（改写） | acp_server.rs tests :10371 | run 在途时 close：等窗后无延迟归档包、侧车保留 |
| `archive_session_on_demand...`（扩） | acp_server.rs tests :9740 段 | 显式单会话归档只动目标；邻接会话侧车保留、不落包 |
| `hygiene_env_resolution_is_pure_and_total`（改） | acp_server.rs tests | 缺省关；`1/true/ON/yes` 开；`0/OFF/false/空` 关 |
| `headless_run_does_not_sweep_existing_sessions_by_default`（新 e2e） | orz-bin/tests/hygiene_e2e.rs | 真二进制 `orz -p` 默认不删既有侧车、不落其归档包；headless run 自身落 RUN-CLI journal |

**红证口径**：旧 `hygiene_enabled(None)=true`＋旧启动 sweep 无保护集 ⇒ e2e 种下的 `abcd1234.json` 会被收卷删除并生成 `.gsa/archives/abcd1234.json.gz`；旧 `close_session` 必挂票/spawn 归档 ⇒ 两条 close 钉会看到包存在。现逻辑下四者均绿；低层 N1/N3 仍证明 sweep 原语具备删源收卷能力（显式路径未被削弱）。

## §4 读数与门禁

| 套件 | 读数 | 备注 |
|---|---|---|
| orz-host --lib 串行（RUST_MIN_STACK=33554432，--test-threads=1） | **470/0/6**（67.00s 运行段） | 469→470（+1 孤儿测试；close 两钉与 N2 为改名/改写） |
| orz-bin `hygiene_e2e` | **1/0**（9.80s） | 新 e2e：headless 默认不归档既有会话 |
| orz-bin `stdio_e2e` | **1/0**（8.29s） | 会话新帧回归不破 |
| cargo check orz-bin／orz-tui／orz-codex | 绿（65.2s） | 签名清理后下游消费面 |
| cargo fmt --all -- --check | 净 | |
| `git -C orz diff --check` | 净 | |
| clippy orz-host lib test | 42 warnings（32 dup） | 改动行零命中（现存警告均既有函数/文件） |
| clippy orz-bin tests | 3 warnings（既有 bin 文件） | `hygiene_e2e.rs` 零告警；改动行零命中 |
| manifest | **1508 条；5 行变更（4 改＋1 新）** | `--check` valid（`dfacfc59` 提交后重算） |
| 仓库门禁 `check_repository.py` | **59 errors＝全 ledger slimming 既有类** | 触碰行零命中；批档入库 git add 后断链清零 |

## §5 边界与不做

- S4–S7 不动；零 bump 零重建零换装（S6 窗口）；不推送。
- 不改 ADR-0010 当前设计裁决；不做新 CLI 维护命令、不改 Web 显式归档链、不改 `archive_session_on_demand`/`headless_session_archive` 打包原语。
- `ORZ_GSA_HYGIENE` 缺省语义变更已同步 `SECURITY.md`、README 与两份设计稿差量注；`=0` 仍只关收卷闸、不关显式归档/无头里程碑打包。
- 低层 `sweep_session_leftovers_with` 保留完整候选语义（显式维护/测试入口）；生产启动面必须经 `sweep_session_leftovers` → `_startup_with`。

## §6 入口

- 立项：[407 批档](407_0EA_SURVEY_BUGS_AND_FEEDBACK_REGISTRATION_2026-12-29.md)（§2 B1/F5、§5 S3）
- 前批：[410 批档](410_0EA_S1_IDLE_WAKE_LOCALSET_AND_BG_TIMEOUT_2026-12-29.md)（S1）／[411 批档](411_0EA_S2_BTW_USER_NOTICE_RECEIPTS_2026-12-29.md)（S2）
- 设计差量：[0cy 设计稿](../GSA_SESSION_HYGIENE_DESIGN_2026-10-11.md) §6 注／[用户主权设计稿](../SESSION_LIFECYCLE_USER_SOVEREIGNTY_DESIGN_2026-10-16.md) §3 注
- 代码：`orz/crates/orz-host/src/{acp_server,codex_app}.rs`、`orz/crates/orz-bin/src/main.rs`、`orz/crates/orz-bin/tests/hygiene_e2e.rs`、`orz/SECURITY.md`
