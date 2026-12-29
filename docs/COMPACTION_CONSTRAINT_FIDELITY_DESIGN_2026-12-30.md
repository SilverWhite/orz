# 0eb S1 设计稿：压缩边界约束／授权保真（COMPACTION-CONSTRAINT-FIDELITY）（2026-12-30）

> 依据：420 批 0eb 裁决（C1＋C2 合并＝压缩边界约束／授权保真；[420 批档](audits/420_0EB_DISPOSITION_2026-12-30.md)）。
> 性质：S1 设计稿——**零源码**；不落码至用户裁决；计数 74 不变（0eb 仍为开放项）。
> 范围：420 裁决唯一在办条——压缩 marker 加机械「约束／授权」槽（源＝`state.constraints` 机械读取，空态「（无）」同五段槽口径）＋压缩后机械断言；whitelist 沿用 `context_manage(mode=compress).whitelist`。

## §0 结论

1. **槽**：压缩边界 marker 增加机械槽「约束／授权」——内容＝`blackboard.state.constraints` 的规范化条目（≤5 条×≤200 字），条目以「；」连接；空态渲染 `（无）`（同五段槽空态口径 `NOTES_FACTS_EMPTY`）。零模型调用。
2. **覆盖**：v0.4 分块压缩 marker〔`compression_marker`〕、v0.4 分块截断 marker〔`truncation_marker`〕、v0.3 折叠快照 marker〔`assemble_marker_text`〕、v0.2 五段模板 marker〔`build_summary_marker`〕——四条压缩边界全部带槽，同一渲染函数单源。**不改**：v0.4-时代折叠 marker（0dx §1.3 裁决无语义摘要槽）／v0.1 清零 marker（模型主动清、非压缩边界）／v0.3-语义 model summary marker（模型产出语义轨）。
3. **断言**：marker 构建后立即机械断言——`state.constraints` 非空 ⇒ 完整槽行须逐字在 marker 内；空 ⇒ 槽行须为 `（无）`。违反 ⇒ `mechanical_audit_update{key:"context_compressed.constraint_fidelity", anomaly:"constraint_slot_missing"}` 事件记账（**不阻断压缩**＝记账报警，不重试不 panic）。
4. **whitelist**：不动（`context_manage(mode=compress).whitelist` 原路；不自动灌、不新增工具/参数）。
5. **零 schema 变更**：`context_compressed` v0.2 payload 不动（`additionalProperties:false`）；断言走既有 `mechanical_audit_update` 留痕；零 registry/fixtures 变更。

## §1 问题与目标

- 现状：`SummarySlots` 五段槽＝目的／计划／变动文件路径／注意事项／后续衔接（`summary.rs:56`；limits 3/3/5/3/3K，`summary.rs:26`）；**无 state／constraints 槽**。`state` 分区＝goal/now/next/open/constraints（`state.rs:33` `STATE_FIELDS`；constraints `state.rs:47`；全 state ≤400 token，`state.rs:23` `STATE_MAX_TOKENS`）。
- 压缩不清 state（`clear_state` 只在时代切换 `era.rs` 与模型板书清场；0ea S4 F2 后 state 预算 400）⇒ 压缩后约束「还在」但「看不见」，全靠模型主动 `state_read` pull——把 pull 变成「压缩瞬间的机械兜底」是本项形态（420 §2 已核）。
- 目标：任一压缩边界过后，模型窗口立即可见「约束／授权」槽；约束保留率可数（可机械核）。

## §2 现状盘点（证据面，2026-12-30 只读）

- 压缩边界四条（0.9.18 在役）：
  - v0.4 分块压缩：`model_face.rs:1769` `compression_marker()`；调用点 `agent_loop.rs:1652`。
  - v0.4 分块截断：`model_face.rs:1828` `truncation_marker()`；调用点 `agent_loop.rs:1998`。
  - v0.3 折叠快照：`summary.rs:1105` `assemble_marker_text()`／`summary.rs:1161` `build_fold_snapshot_marker()`；分支 `agent_loop.rs:1052`。
  - v0.2 五段模板：`summary.rs:495` `build_summary_marker()`；分支 `agent_loop.rs:1092-1120`（`mechanical_slots` 调用 `agent_loop.rs:1092`）。
- state 单源：`blackboard.rs:747` `Blackboard.state: StateSection`（serde default 零迁移；不进 epoch 快照）。
- 事件：`ContextCompressed`（`runtime/context-compressed-event-payload-v0.2.schema.json`）；机械留痕 `mechanical_audit_update`（v0.2，`{key, round, summary, anomaly}`）。
- whitelist：`context_manage(mode=compress).whitelist`（maxItems 16、累计 16K 字符；常驻前言区、机械压缩自动跳过，`compactor.upsert_whitelist_message`）。
- 预算：marker 总字符 20K（`ORZ_COMPACTION_MARKER_TOTAL_CHARS`；`DEFAULT_MARKER_TOTAL_CHARS=20_000`，`summary.rs`）；折叠快照有 probe 裁剪循环（`build_fold_snapshot_marker` 内），分块压缩/截断为直接 format。

## §3 设计差量（D1–D5）

### D1 槽位与渲染（单源 `render_constraint_slot`）

- 常量：`CONSTRAINT_SLOT_LABEL = "约束／授权: "`；空态值＝`NOTES_FACTS_EMPTY`（「（无）」，`summary.rs:36`，同五段槽空态口径）。
- 单源函数（`summary.rs`）：`pub fn render_constraint_slot(state: &crate::state::StateSection) -> String`
  - `state.constraints` 为空 ⇒ `（无）`；
  - 非空 ⇒ 条目按原序以「；」连接（单行；不换行——marker 各行带标签语义）；
  - 不另设字符帽：单源＝`state_write` 已规范化的存储（≤5 条×≤200 字 ⇒ ≤约 1,010 字符，含标签）。
- 槽行格式（四轨同位置，置于「黑板会话」行之后、既有槽位之前）：
  `约束／授权: <c1>；<c2>`
  空态：`约束／授权: （无）`——**槽行恒在**（不省略行，才可机械判）。
- **425（P3-2）快照语义提示行**：槽行后紧随一行
  `约束快照: 压缩时快照（此后 state_write 不刷新本行；当前约束以 state_read 为准）`
  （常量 `CONSTRAINT_SLOT_SNAPSHOT_NOTE`，四轨同源）——槽是压缩瞬间的
  `state.constraints` 快照；事后 `state_write` 不改既有 marker（408 §2.4 C5
  「引用过时指令」的机械提示面）。
- 位置脚注（425 回写；423 §4 已披露）：v0.4 分块截断 marker 历史上无「黑板
  会话」行 ⇒ 槽行（与提示行）置于「截断记录存档」行之后、定位符行之前；
  其余三轨在「黑板会话」行后。

### D2 落点（四轨一函数）

| marker | 落点 | 备注 |
|---|---|---|
| v0.4-分块压缩 `compression_marker` | 新参 `constraint_slot: &str`，format 内插槽行 | `agent_loop.rs:1652` 调用点在 `svc.blackboard` 可读域内 |
| v0.4-分块截断 `truncation_marker` | 同上 | `agent_loop.rs:1998` |
| v0.3 折叠快照 `assemble_marker_text` | 同上（`FoldSnapshotInput` 增 `constraint_slot` 或从 `bb` 直读） | `summary.rs:1105`（`bb: &Blackboard` 已在参） |
| v0.2 五段模板 `build_summary_marker` | `SummarySlots` 增字段 `constraints: String` | `summary.rs:56`；`agent_loop.rs:1092` 构造点同批改 |

**不做**：v0.4-时代折叠（0dx「无语义摘要槽」）／v0.1 清零／v0.3-语义轨（模型产出）。

### D3 压缩后机械断言（事件记账）

- 位置：四条 marker 构建完成后（同调用点、`ContextCompressed` 记录前后皆可）。
- 断言函数：`constraint_slot_fidelity(state: &StateSection, marker: &str) -> Result<(), ConstraintSlotDefect>`：
  - `state.constraints` 空 ⇒ marker 须含 `约束／授权: （无）`；
  - 非空 ⇒ marker 须含完整槽行 `约束／授权: <joined>`（逐字）。
  - **425（P3-1）口径收紧**：判定＝**整行等值**（`marker.lines()` 中存在一行
    `trim_end` 后与期望槽行逐字相等）；原 `contains` 会被「槽行追加/污染」或
    「别处恰好出现同文本」误过，已废。
- 违反 ⇒ 记一条 `mechanical_audit_update`：`{key: "context_compressed.constraint_fidelity", round: <轮>, summary: "constraint_slot_missing expected_items=<n> slot_empty=<bool>", anomaly: "constraint_slot_missing"}`。
- **通过路径零事件**（零噪音）；违反**不阻断压缩**（记账报警：不重试、不 panic）。
- 不新事件类型、不动 `context_compressed` v0.2 schema——零 registry/schema 变更（v0.2 枚举位不动）。

### D4 whitelist 复用（C2）

- 不动机制：`context_manage(mode=compress).whitelist` 既有参数（16 条／16K）原路；模型要放「规则／约束」清单可继续手动 whitelist。
- **不自动**把 state.constraints 灌入 whitelist（防双份双刷新面）；分工：槽＝压缩瞬间机械兜底，whitelist＝长期常驻前言区。

### D5 预算与裁切保护

- 槽计入 marker 文本（增量 ≤约 1.1K 字符，≤20K 预算的 5.5%）。
- 折叠快照的 total_chars probe 裁剪循环：槽为**必留项**（固定段，不在被裁明细之列——裁剪顺序仍先裁 B 段明细）。
- 分块压缩/截断 marker 直接 format：槽随行，无独立帽。
- **425（P3-3）存档同录**：四轨 archive markdown 各录槽行＋快照提示行
  （v0.2 `## 约束／授权` 段；v0.3／v0.4 存档 bullet 行）——digest＝
  `archive_digest(archive)` ⇒ 槽被 digest 绑定，事后仅凭存档即可核
  「压缩时模型看到的约束」。

## §4 验收判据（V1–V7，S2 用）

- **V1 非空约束**：state.constraints 2 条样例 ⇒ 四轨 marker 各自含 `约束／授权: c1；c2`（逐字钉）。
- **V2 空态**：constraints 空 ⇒ `约束／授权: （无）`（四轨同）。
- **V3 断言负探针**：人为构造缺槽 marker ⇒ `mechanical_audit_update` key=`context_compressed.constraint_fidelity` anomaly=`constraint_slot_missing` 恰一条；通过路径零事件。
- **V4 state 不损**：压缩前后 `blackboard.state` 逐字段同；`state_read` 可读。
- **V5 预算**：marker 总字符 ≤ 20K；裁剪后槽仍在。
- **V6 whitelist 不回归**：既有 whitelist 钉全绿（行为不变）。
- **V7 全量读数**：orz-loop／orz-host／orz-tools／orz-assurance 与基线持平；fmt 净；clippy 改动行零命中。

## §5 边界与不做

- 零模型调用；不改 state schema／预算（400 token／5 条）；不改 state_write 语义；不引入新模型工具；不改 whitelist 机制。
- 不做：约束冲突检测／授权来源审计／跨会话记忆（C4–C6 暂缓）；不动 0di S7（/rewind）。
- 420 裁决边界原样：C3 归 0ds M1.5；C4–C6 暂缓。

## §6 入口

- 依据：[`420 批档`](audits/420_0EB_DISPOSITION_2026-12-30.md)／[`408 批档 §4`](audits/408_HARNESS_CONTEXT_ENGINEERING_SURVEY_2026-12-29.md)（C1／C2）。
- 代码入口：`orz/crates/orz-loop/src/summary.rs`（`:26`／`:36`／`:56`／`:495`／`:1105`／`:1161`）／`model_face.rs`（`:1769`／`:1828`）／`state.rs`（`:23`／`:33`／`:47`）／`blackboard.rs:747`／`agent_loop.rs`（`:1052`／`:1092`／`:1652`／`:1998`）。
- 台账：TODO `P1-0eb`；[`422 批档`](audits/422_0EB_S1_DESIGN_2026-12-30.md)。

## §7 S2 落码对照（2026-12-30，423 批）

> 落码批：[`423 批档`](audits/423_0EB_S2_IMPLEMENTATION_2026-12-30.md)；子仓 orz `238a3065`；计数 74 不变；零 bump 零重建零换装。

| 差量 | 状态 | 落点 |
|---|---|---|
| D1 槽位与渲染（单源） | **已落码** | `summary.rs`：`CONSTRAINT_SLOT_LABEL`、`render_constraint_slot(&StateSection)`（空态 `NOTES_FACTS_EMPTY`）、`constraint_slot_fidelity`（逐字槽行断言）；`ConstraintSlotDefect::summary()` 与 §D3 逐字同形 |
| D2 四轨落点 | **已落码** | v0.4 压缩 `compression_marker(..., constraint_slot, ...)`／v0.4 截断 `truncation_marker(..., constraint_slot, ...)`；v0.3 `build_fold_snapshot_marker` 从 `bb.state` 直读→`assemble_marker_text`；v0.2 `SummarySlots.constraints`＋`build_summary_marker`；槽行恒在（空态「（无）」） |
| D3 压缩后机械断言 | **已落码** | `agent_loop.rs` `record_constraint_fidelity_if_broken`：违反 ⇒ `mechanical_audit_update`（`kind=context_scale`、`key=context_compressed.constraint_fidelity`、`anomaly=constraint_slot_missing`、`summary=constraint_slot_missing expected_items=<n> slot_empty=<bool>`）；不阻断；通过路径零事件；`run_template_compact` 增 `tool_rounds`（dispatch 贯通 `outcome_ref.tool_rounds`） |
| D4 whitelist 复用 | **未动（按设计）** | `context_manage(mode=compress).whitelist` 原路；未自动灌入 constraints；既有 whitelist 钉全绿 |
| D5 预算与裁切保护 | **已落码＋钉** | 槽计入 marker；v0.3 裁剪循环只裁 B 明细（槽固定段必留）；`fold_snapshot_constraint_slot_survives_budget_trim` 钉 ≤20K 且槽仍在 |

**验收对照（V1–V7）**：V1 四轨非空＝v0.4 压缩 e2e＋model_face 两钉＋v0.3／v0.2 summary 钉；V2 四轨空态「（无）」＝model_face 两扩钉＋summary 两钉；V3 负探针恰一条＋通过零事件＝`constraint_fidelity_audit_negative_probe_emits_exactly_one_and_pass_path_zero`＋压缩 e2e 零事件断言；V4 state 不损＝v0.3 与 v0.2 e2e 双钉；V5 预算＝`fold_snapshot_constraint_slot_survives_budget_trim`；V6 whitelist 不回归＝既有套件全绿（本批零触碰）；V7 全量读数＝orz-loop 1006/0/4、orz-host 471/0/6、orz-tools 3075/0/6、orz-assurance 311/0＋fmt 净＋clippy 改动行零命中＋下游 check 绿。详见 [`423 批档`](audits/423_0EB_S2_IMPLEMENTATION_2026-12-30.md) §2–§3。

## §8 425 处置回写（2026-12-30，425 批）

> 处置批：[`425 批档`](audits/425_0EB_REVIEW_DISPOSITION_2026-12-30.md)；来源＝424 全面审查 P3×3＋P4×4。计数 74 不变。

| 424 发现 | 处置（425） |
|---|---|
| P3-1 断言 `contains` 非整行 | `constraint_slot_fidelity` 改**整行等值**（`lines().any(trim_end == expected)`）；单测改为嵌入/前后缀/追加/旧槽前缀全拒 |
| P3-2 槽快照时效性未标注 | 槽行后恒随 `CONSTRAINT_SLOT_SNAPSHOT_NOTE` 提示行（四轨 marker＋存档同录）；D1 成文 |
| P3-3 四轨 archive/digest 不含槽 | 四轨 archive 均录槽行＋提示行；digest 覆盖存档 ⇒ 槽被 digest 绑定 |
| P4-1 V5 钉空转＋轨端到端覆盖不齐 | V5 改「真触发裁切」钉（detail 5K／seg 2／total 2.8K，断言 stats 非空＋槽仍在）；补 v0.4 截断 e2e 与 v0.3 折叠轨 `run_template_compact` e2e |
| P4-2 v0.2/v0.3 两次读 state | `run_template_compact` 开头单次 `state` 读取（`constraint_slot` 渲染一次）；v0.3 装配以 `constraint_slot: &str` 入参、v0.2 `SummarySlots.constraints` 同源、断言同快照；v0.4 两轨同型单次读取（槽进存档提前） |
| P4-3 schema description 漂移 | `mechanical-audit-update-event-payload-v0.2.schema.json` description 补 `context_compressed.constraint_fidelity` 键／`constraint_slot_missing` anomaly 与「检索车道 session-end v0.2 写点」；枚举/结构零变更 |
| P4-4 audit 表仅 v0.4＋`summary_id` 注释 | 四轨统一「事件唯一面」（不再写 `MechanicalAuditState` 表，同形四键 payload 直接构造）；断言事件挪到 `ContextCompressed` 之后（v0.4 压缩同）——`summary_id` seq 口径复原 |
