# 425 批：0eb 审查发现处置——P3×3＋P4×4（2026-12-30）

> 用户令：「请对审查出的全部问题进行处理，不将其登记为边界，直接处理即可」。
> 范围＝[424 批档](424_0EB_COMPREHENSIVE_REVIEW_2026-12-30.md) 的七项发现（P3-1／P3-2／P3-3／P4-1／P4-2／P4-3／P4-4）。**性质**：425 处置批——计数 74 不变；零版本 bump 零重建零换装；不推送。子仓 orz **`e4de4fba`**（3 文件 +399/−93：`orz-loop/src/{summary.rs,model_face.rs,agent_loop.rs}`）；运行时 schema description 同步（`runtime/mechanical-audit-update-event-payload-v0.2.schema.json`，结构零变更）。

## §0 结论

1. **P3-1 已处理（整行等值断言）**：`constraint_slot_fidelity` 由 `marker.contains(expected_line)` 改为**整行等值**——`marker.lines().any(|line| line.trim_end() == expected_line)`；嵌入/前缀/后缀/追加/旧槽前缀命中全拒，仅容忍行尾空白（`summary.rs:89`）。单测改为逐例反向钉；设计稿 D3 增「425 口径收紧」。
2. **P3-2 已处理（快照语义提示行）**：新常量 `CONSTRAINT_SLOT_SNAPSHOT_NOTE = "约束快照: 压缩时快照（此后 state_write 不刷新本行；当前约束以 state_read 为准）"`（`summary.rs:48`）；四轨 marker **槽行后紧随该行**、四轨存档同录；设计稿 D1 成文（槽＝压缩瞬间快照，`state_write` 不刷新既有 marker，当前约束以 `state_read` 为准）。
3. **P3-3 已处理（archive/digest 含槽）**：v0.2 存档新增 `## 约束／授权` 段（槽值＋提示行，`summary.rs:505`）；v0.3 存档 bullet `- 约束／授权: …` ＋ `- 约束快照: …`；v0.4 压缩／截断存档同形 bullet。digest＝`archive_digest(archive)` ⇒ **槽被 digest 绑定**，事后仅凭存档可核「压缩时模型看到的约束」。
4. **P4-1 已处理（V5 真裁切＋轨端到端补洞）**：V5 重做——budget `detail_chars=5_000`／`segment_lines=2`／`total_chars=2_800`（40 条 exec＋5×200 字约束）⇒ 实测 `marker_chars=2301`、`b_omitted_lines=8`、`c_omitted_segments=30`（**真裁切**，原钉 5706/20000、零 omissions 空转）；断言槽行整行仍在＋存档同录。`t1_truncation…` 钉扩写 v0.4 截断 e2e（槽行整行＋提示行＋截断存档槽＋零 `constraint_fidelity` 事件）；新钉 `fold_template_compact_carries_constraint_slot_and_keeps_state` 覆盖 v0.3 折叠轨 `run_template_compact` e2e。
5. **P4-2 已处理（单次读 state）**：`run_template_compact` 开头单次读 `state` → `constraint_slot`（`agent_loop.rs:1056`）；v0.3 `build_fold_snapshot_marker` 增 `constraint_slot: &str` 入参（不再内部读 `bb.state`）、v0.2 `SummarySlots.constraints` 同源克隆、D3 断言共用同一 `constraint_state`；v0.4 两轨单次读取并把槽进存档提前到 markdown 之前（`agent_loop.rs:1663`／`:2032`）。
6. **P4-3 已处理（schema description 同步）**：description 补 key `context_compressed.constraint_fidelity`、anomaly `constraint_slot_missing` 与「检索车道 session-end 的 v0.2 模板压缩同写」；原「主车道专属：检索子代理车道不产生本事件」改为「阶梯 context_scale 键专属＋0eb D3 例外（另产生 retrieval_batch 分支）」。kind 枚举／required／allOf **零结构变更**（jsonschema valid；契约钉绿）。
7. **P4-4 已处理（audit 统一＋断言后置）**：`record_constraint_fidelity_if_broken` 去 `audit` 参数——四轨统一「**事件唯一面**」（同形四键 payload 直接构造，不再写 `MechanicalAuditState` 表；原仅 v0.4 两轨入表）；断言事件挪到 `ContextCompressed` 之后（v0.2/v0.3 与 v0.4 压缩同）⇒ `summary_id` 的 seq 段仍等于 `context_compressed` 事件 seq（`agent_loop.rs:1001-1004` 注释恢复成立；消息持 marker 克隆）。
8. **读数**：orz-loop --lib 串行 **1007 passed / 0 failed / 4 ignored**（+1 钉）；orz-assurance 311/0；`runtime/tests/test_run_event_conformance.py` **18 passed**；下游 `cargo check -p orz-host -p orz-bin -p orz-tui -p orz-codex --tests` 绿；`cargo fmt --all -- --check` 净；clippy 改动行零命中；manifest 1508 条 3 行变更 valid；门禁 `check_repository.py` 59 errors 持平（既有 ledger-slimming 类；触碰行零命中）。

## §1 逐项处置

### P3-1 `constraint_slot_fidelity` 非整行等值

- 源码（`summary.rs:89-105`）：`if marker.lines().any(|line| line.trim_end() == expected_line)`（原 `marker.contains(&expected_line)`）。
- 单测（`summary.rs:2443-2490` `constraint_slot_renders_and_asserts_missing`）：
  - 通过：`[前文上下文已压缩 v0.2]\n约束／授权: c1；c2\n`；`约束／授权: c1；c2  \r\n`（行尾空白容忍）。
  - 拒绝：`x 约束／授权: c1；c2 y`／`x 约束／授权: c1；c2`／`约束／授权: c1；c2 y`／`约束／授权: c1；c2；c3`／`约束／授权: c1`；旧槽前缀探针（state=[c1] vs 槽行 `c1；c2`）；空态追加 `约束／授权: （无）；c1`。
- 边界：整行判定不覆盖「marker 之后隐藏/改写」（构建时自检，424 §7 边界未变）。

### P3-2 槽快照时效性

- 新常量（`summary.rs:48`）＋四轨落点：
  - v0.2 marker（`build_summary_marker`，`summary.rs:574`）槽行后 `{constraint_note}`；
  - v0.3 marker（`assemble_marker_text`，`summary.rs:1193`）槽行后 `{constraint_note}`；
  - v0.4 压缩／截断 marker（`model_face.rs:1769`／`:1836`）：`constraint_line = "{LABEL}{slot}\n{NOTE}"`（单源常量）。
- 设计稿 D1 成文（快照语义＋`state_read` 为准）。

### P3-3 四轨 archive/digest

- v0.2：`summary_archive_markdown` 增 `## 约束／授权\n{constraint}\n{note}\n` 段（空态「（无）」）。
- v0.3：`build_fold_snapshot_marker` 存档 bullet `- 约束／授权: {constraint_slot}` ＋ `- {note}`。
- v0.4 压缩（`agent_loop.rs:1663` 起）／截断（`:2032` 起）：存档 bullet 同形；`constraint_state` 读取提前到 markdown 之前（原在 marker 前才读）。
- 测试：v0.2／v0.3 单测断言 `archive` 含槽＋提示行、v0.3 断言 `摘要 digest: sha256:<archive_digest>` 匹配；v0.2／v0.3／v0.4 截断 e2e 读盘断言存档含槽。

### P4-1 测试证据

- V5 重做（`summary.rs:2599`）：40 条 exec（交替域段）＋5×200 字约束；budget `detail_chars: 5_000, segment_lines: 2, total_chars: 2_800, failure_chars: 300`；断言 `b_omitted_lines > 0 || c_omitted_segments > 0`（实测 8／30）、`marker.chars() ≤ 2_800`（实测 2301）、槽行整行仍在、存档同录。
- v0.4 截断 e2e：`t1_truncation_moves_blocks_out_of_the_model_face_and_keeps_the_local_face` 扩写（预置 constraints `c1；c2`；断言语料：[前文上下文已压缩 v0.4-分块截断] marker 槽行整行＋提示行、`.gsa/compaction/*.md` 含 `- 约束／授权: c1；c2`、零 `constraint_fidelity` 事件）。
- v0.3 折叠轨 e2e：新钉 `fold_template_compact_carries_constraint_slot_and_keeps_state`（轮章 r1/r2＋`fold_ctx=Some` ⇒ v0.3 分支；断言 marker 前缀 v0.3、槽行整行、提示行、state 不损、存档 `- 约束／授权: 禁止改协议；保留 0eb`、零事件）。

### P4-2 两次读 state

- `run_template_compact`（`agent_loop.rs:1056`）：`let constraint_state = svc.blackboard.read().state.clone(); let constraint_slot = render_constraint_slot(&constraint_state);` 一次读取；v0.3 `make` 闭包把 `&constraint_slot` 传入 `build_fold_snapshot_marker(bb, input, constraint_slot)`；v0.2 `SummarySlots { constraints: constraint_slot.clone(), .. }`；D3 断言传同一 `constraint_state`。
- v0.4 压缩／截断：`constraint_state` 单次读取，存档、marker、断言共用。
- 测试侧 `fold_snapshot(bb, budget, r_keep)` 同型 helper（单次读 → 渲染槽 → 传入）。

### P4-3 schema description

- `runtime/mechanical-audit-update-event-payload-v0.2.schema.json` description（仅文本）：
  - key 列表增 `context_compressed.constraint_fidelity〔0eb D3（2026-12-30）：压缩边界「约束／授权」槽保真断言失败键；四轨…同键，检索车道 session-end 的 v0.2 模板压缩同写〕`；
  - anomaly 列表增 `／槽缺失 constraint_slot_missing〔0eb D3：key=context_compressed.constraint_fidelity，summary 带 expected_items=／slot_empty=〕`；
  - 「主车道专属：检索子代理车道不产生本事件。」→「主车道专属（阶梯 context_scale 键）：…；例外——0eb D3 的断言键…由四轨压缩边界同写（含检索车道 session-end 的 v0.2 模板压缩）；检索车道另产生本 kind 的 retrieval_batch 分支（0av）。」
- 零结构变更：kind 枚举 10 值／required／allOf 分支未动；`mechanical_audit_update_schema_matches_kind_constants` 钉绿；Python conformance 18 passed。

### P4-4 audit 表与 `summary_id` 注释

- `record_constraint_fidelity_if_broken`（`agent_loop.rs:1290`）：去 `audit` 参数，四轨同形四键 payload 直接构造（`kind=KIND_CONTEXT_SCALE`），不再 `MechanicalAuditState::record`（原 v0.4 两轨 `Some(audit)`、v0.2/v0.3 无表可传）。
- 顺序：v0.2/v0.3 断言事件从 `ContextCompressed` 之前挪到之后（`agent_loop.rs:1192`）；v0.4 压缩同（`:1775`）；v0.4 截断无 `ContextCompressed`、断言位置不变（`:2084`）。
- `summary_id` 的 seq 段恢复与 `context_compressed` 同 seq（id 生成处注释 `agent_loop.rs:1001-1004` 重新成立）；消息持 `marker.clone()` 供断言读数。
- 负探针钉改：无 audit 表分支断言；二次负探针验证同形 payload 与 round 随调用。

## §2 测试钉（本批）

| 钉 | 位置 | 断言 |
|---|---|---|
| `constraint_slot_renders_and_asserts_missing`（改） | orz-loop summary.rs | 整行等值：嵌入/前缀/后缀/追加/旧槽前缀全拒；行尾空白容忍 |
| `summary_marker_v02_carries_constraint_slot_nonempty_and_empty`（扩） | orz-loop summary.rs | v0.2 槽行整行＋提示行＋存档 `## 约束／授权` 段（非空／空态「（无）」） |
| `fold_snapshot_marker_carries_constraint_slot_and_preserves_state`（扩） | orz-loop summary.rs | v0.3 槽行整行＋提示行＋存档槽＋digest 绑定含槽存档 |
| `fold_snapshot_constraint_slot_survives_budget_trim`（重做） | orz-loop summary.rs | 真裁切（b=8／c=30、marker 2301≤2800）＋槽整行仍在＋存档同录 |
| `markers_round_trip_block_numbers_and_never_get_hidden`（扩） | orz-loop model_face.rs | v0.4 压缩 marker 槽行＋提示行 |
| `truncation_marker_marks_blocks_idempotently`（扩） | orz-loop model_face.rs | v0.4 截断 marker 槽行＋提示行 |
| `constraint_fidelity_audit_negative_probe_emits_exactly_one_and_pass_path_zero`（改） | orz-loop agent_loop.rs | 负探针恰一条四键 payload；通过零新增；二次负探针 round 随调用（无 audit 表分支） |
| `t1_truncation_moves_blocks_out_of_the_model_face_and_keeps_the_local_face`（扩） | orz-loop agent_loop.rs | v0.4 截断 e2e：槽行整行＋提示行＋截断存档槽＋零 `constraint_fidelity` 事件 |
| `fold_template_compact_carries_constraint_slot_and_keeps_state`（新） | orz-loop agent_loop.rs | v0.3 折叠轨 `run_template_compact` e2e：v0.3 marker 槽行＋提示行＋存档槽＋state 不损＋零事件 |
| `template_compact_carries_constraint_slot_and_keeps_state`（扩） | orz-loop agent_loop.rs | v0.2 e2e 提示行＋存档 `## 约束／授权` 段＋槽文本 |

## §3 读数与门禁

| 项 | 读数 | 备注 |
|---|---|---|
| orz-loop --lib（串行，`RUST_MIN_STACK=33554432`） | **1007 passed / 0 failed / 4 ignored**（142.35s） | 1006 → +1 新钉（V5 重做不增数） |
| orz-assurance --lib | **311 passed / 0 failed** | 契约法官持平（schema 仅 description） |
| `python -m pytest runtime/tests/test_run_event_conformance.py -q` | **18 passed** | 负型 fixture 未动 |
| `cargo check -p orz-host -p orz-bin -p orz-tui -p orz-codex --tests` | exit 0 | 下游编译面（`build_fold_snapshot_marker` 新参仅 orz-loop 内用） |
| `cargo fmt --all -- --check` | 净 | |
| `cargo clippy -p orz-loop --lib --tests` | 既有 warning；**改动行零命中** | 脚本比对 diff 行区间＝0 |
| `python scripts/generate_orz_source_manifest.py --check` | **valid**（1508 条，3 行变更） | `e4de4fba` 后重算 |
| `check_repository.py` | **59 errors / 4 warnings**（全既有 ledger-slimming；`non_ledger=[]`） | 与 423／424 持平 |

## §4 边界与不做

- 零 bump 零重建零换装不推送；计数 74 不变；0eb 仍开放（下一裁决点＝闭合登记）。
- 不改 schema 枚举/结构（只改 description）；不改 `context_compressed` v0.2 payload；whitelist 原路不动。
- `state.constraints` 含「；」的分隔歧义（424 §7 边界）未改：state 写入口禁换行、≤5×200，槽仍 `；` join，不新增转义。
- 断言仍是**构建时自检**（424 §7）：不能覆盖 marker 之后的隐藏/改写。
- v0.4 截断 marker 无「黑板会话」行（424 §7 边界）：设计稿 D1 已回写位置脚注，不改 marker 布局。
- 未复跑 orz-host／orz-tools 全套（本批只触 orz-loop；取 423 读数 471/0/6、3075/0/6）；下游 compile check 已跑绿。

## §5 入口

- 审查来源：[`424 批档`](424_0EB_COMPREHENSIVE_REVIEW_2026-12-30.md)；设计稿：[`COMPACTION_CONSTRAINT_FIDELITY_DESIGN_2026-12-30.md`](../COMPACTION_CONSTRAINT_FIDELITY_DESIGN_2026-12-30.md)（§8 425 处置回写）
- 前批：[`423 批档`](423_0EB_S2_IMPLEMENTATION_2026-12-30.md)／[`422 批档`](422_0EB_S1_DESIGN_2026-12-30.md)／[`420 批档`](420_0EB_DISPOSITION_2026-12-30.md)
- 代码：orz `e4de4fba`（`crates/orz-loop/src/{summary.rs,model_face.rs,agent_loop.rs}`）
- 契约：`runtime/mechanical-audit-update-event-payload-v0.2.schema.json`（description 同步，结构零变更）
- 台账：TODO `P1-0eb`；BACKLOG `### 0eb.`；索引头 v4.384。
