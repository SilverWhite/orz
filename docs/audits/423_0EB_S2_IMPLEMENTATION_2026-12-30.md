# 423 批：0eb S2 落码——压缩边界约束／授权保真（四轨 marker 槽＋机械断言＋V1–V7）（2026-12-30）

> 用户令（2026-12-30）：「请开始0eb吧，我同意S1设计稿」。范围＝[`422 批 0eb S1 设计稿`](../COMPACTION_CONSTRAINT_FIDELITY_DESIGN_2026-12-30.md)（D1–D5／V1–V7）。**性质**：S2 落码批——计数 **74 不变**；零版本 bump、零重建、零换装；不推送。子仓 orz **`238a3065`**（4 文件 +476/−5：`orz-loop/src/{summary.rs,model_face.rs,agent_loop.rs,retrieval/dispatch.rs}`）。

## §0 结论

1. **D1 槽位与渲染（单源）**：`summary.rs` 新增 `CONSTRAINT_SLOT_LABEL = "约束／授权: "`、`render_constraint_slot(state) -> String`（源＝`state.constraints`；非空按原序「；」连接，空态 `NOTES_FACTS_EMPTY`「（无）」同五段槽口径）、`constraint_slot_fidelity(state, marker) -> Result<(), ConstraintSlotDefect>`（非空须逐字含 `约束／授权: <joined>`；空须含 `约束／授权: （无）`）。零模型调用。
2. **D2 四轨落点**：v0.4 分块压缩 `compression_marker` 与 v0.4 分块截断 `truncation_marker` 新参 `constraint_slot: &str`；v0.3 折叠快照 `assemble_marker_text` 从 `bb.state` 直读经 `render_constraint_slot` 入槽；v0.2 五段模板 `SummarySlots` 增 `constraints: String`。四轨槽行恒在，位置在黑板会话行之后（v0.4 截断无黑板会话行，置于截断记录存档行之后、定位符行之前）、既有槽之前。
3. **D3 压缩后机械断言**：`agent_loop.rs` 新 `record_constraint_fidelity_if_broken`；四轨 marker 构建后立即校验，违反 ⇒ 记一条 `mechanical_audit_update{kind:"context_scale", payload:{key:"context_compressed.constraint_fidelity", round:<轮>, summary:"constraint_slot_missing expected_items=<n> slot_empty=<bool>", anomaly:"constraint_slot_missing"}}`——**不阻断**（不重试、不 panic），通过路径零事件；零 schema 变更（kind 复用既有 `KIND_CONTEXT_SCALE`）。
4. **D4 whitelist 原路不动**：未改 `context_manage(mode=compress).whitelist`、未自动灌入 constraints。
5. **D5 预算必留**：槽计入 marker 文本（v0.3 折叠快照裁剪循环只裁 B 明细，槽固定段必留）；`fold_snapshot_constraint_slot_survives_budget_trim` 钉 ≤20K 且槽仍在。
6. **验收 V1–V7 机械对照**：V1 四轨非空（v0.4 压缩 e2e＋两轨 unit＋v0.2 e2e）／V2 四轨空态「（无）」／V3 负探针恰一条＋通过零事件／V4 state 不损（v0.3 与 v0.2 e2e 双钉）／V5 预算（槽必留）／V6 whitelist 未触碰（既有钉全绿）／V7 四套件读数＋fmt＋clippy＋下游 check 见 §3。

## §1 落码明细

- `orz/crates/orz-loop/src/summary.rs`
  - 新常量：`CONSTRAINT_SLOT_LABEL`、`CONSTRAINT_SLOT_AUDIT_KEY`（`context_compressed.constraint_fidelity`）、`CONSTRAINT_SLOT_MISSING_ANOMALY`（`constraint_slot_missing`）。
  - 新类型/函数：`ConstraintSlotDefect { expected_items, slot_empty }`＋`summary()` 与设计稿逐字同形；`render_constraint_slot`；`constraint_slot_fidelity`。
  - `SummarySlots` 增 `constraints: String`（`total_chars` 计入）；`build_summary_marker` 在「黑板会话」行后插 `约束／授权: <...>`（空 `slots.constraints` 回退「（无）」）。
  - `assemble_marker_text` 增 `constraint_slot: &str` 参数；`build_fold_snapshot_marker` 从 `bb.state` 单源取槽并传入（probe 循环与 final 两处同值）。
- `orz/crates/orz-loop/src/model_face.rs`
  - `compression_marker` 增 `constraint_slot: &str`，在「黑板会话」行后插槽行（`CONSTRAINT_SLOT_LABEL` 单源）。
  - `truncation_marker` 增 `constraint_slot: &str`，在「截断记录存档」行后插槽行。
- `orz/crates/orz-loop/src/agent_loop.rs`
  - 新 `record_constraint_fidelity_if_broken(writer, state, marker, round, audit)`：断言失败时按 D3 写 `mechanical_audit_update`（有 `MechanicalAuditState` 时同步 `audit.record`，无则直接构造同形 payload）；`kind=KIND_CONTEXT_SCALE`。
  - `run_template_compact` 增 `tool_rounds: u32` 入参（v0.3／v0.2 两轨共用断言处使用），v0.2 `SummarySlots` 构造补 `constraints: render_constraint_slot(&bb.state)`；marker 构建后、写入 `messages` 前断言。
  - `compress_blocks_now`（v0.4 分块压缩）与 `truncate_model_face_blocks`（v0.4 分块截断）在 marker 构建后各自读 `state` 克隆、渲染槽并断言（`Some(audit)`）。
  - 测试：V2 空态断言补入既有 v0.4 压缩／截断 marker 钉；v0.4 压缩 e2e（`context_compress_end_to_end_request_window_summary_and_selected_reason`）补 constraints 预置＋marker 槽断言＋零 `constraint_fidelity` 事件断言。
- `orz/crates/orz-loop/src/retrieval/dispatch.rs`：`run_template_compact` 调用贯通 `outcome_ref.tool_rounds`。
- `orz_source_manifest.sha256`：重算 1508 entries（4 行变化），`--check` valid。

## §2 测试钉（本批）

| 钉 | 位置 | 断言 |
|---|---|---|
| `constraint_slot_renders_and_asserts_missing` | orz-loop summary.rs | 非空渲染 `c1；c2`；空态「（无）」；`constraint_slot_fidelity` 通过/缺失 Err 与 `expected_items`/`slot_empty` 及 summary 文本逐字 |
| `summary_marker_v02_carries_constraint_slot_nonempty_and_empty` | orz-loop summary.rs | V1/V2：v0.2 marker 非空含 `约束／授权: c1；c2`、空态含 `约束／授权: （无）` |
| `fold_snapshot_marker_carries_constraint_slot_and_preserves_state` | orz-loop summary.rs | V1/V2/V4：v0.3 marker 带槽；`bb.state` 前后逐字段相等 |
| `fold_snapshot_constraint_slot_survives_budget_trim` | orz-loop summary.rs | V5：大黑板＋5×200 字约束，marker ≤20K 且槽行仍在 |
| `markers_round_trip_block_numbers_and_never_get_hidden`（扩） | orz-loop model_face.rs | V1：v0.4 分块压缩 marker 含 `约束／授权: c1；c2` |
| `truncation_marker_marks_blocks_idempotently`（扩） | orz-loop model_face.rs | V1：v0.4 分块截断 marker 含 `约束／授权: c1；c2` |
| `model_face_hides_compressed_blocks_and_keeps_the_slider_verbatim`（扩） | orz-loop model_face.rs | V2：v0.4 压缩空态槽行「（无）」 |
| `open_residual_stops_before_the_slider_and_is_never_hidden`（扩） | orz-loop model_face.rs | V2：v0.4 截断空态槽行「（无）」 |
| `context_compress_end_to_end_request_window_summary_and_selected_reason`（扩） | orz-loop agent_loop.rs | V1/V3：v0.4 压缩 marker 含 `约束／授权: c1；c2`；通过路径零 `constraint_fidelity` 事件 |
| `constraint_fidelity_audit_negative_probe_emits_exactly_one_and_pass_path_zero` | orz-loop agent_loop.rs | V3：缺槽人工 marker ⇒ 恰一条事件（kind/key/round/anomaly/summary 逐字）；好 marker 零新增；`audit.record` 分支表内 1 条 |
| `template_compact_carries_constraint_slot_and_keeps_state` | orz-loop agent_loop.rs | V1/V4：v0.2 模板压缩 marker 带槽；`state` 不损；通过路径零事件 |

## §3 读数与门禁

| 套件 / 门禁 | 读数 | 备注 |
|---|---|---|
| orz-loop --lib（串行） | **1006 passed / 0 failed / 4 ignored** | 本批 +6 新钉（既有钉扩写不计） |
| orz-host --lib（串行，`scripts/run_orz_tests.ps1`） | **471 passed / 0 failed / 6 ignored** | 清 7 键 env＋`RUST_MIN_STACK=64MB`；与基线持平 |
| orz-tools --lib（串行） | **3075 passed / 0 failed / 6 ignored** | 本批未触 tools，持平 |
| orz-assurance --lib | **311 passed / 0 failed** | 契约法官持平（零 schema 变更） |
| cargo check orz-bin／orz-tui／orz-codex／orz-assurance | 绿 | 下游消费面 |
| cargo fmt --all -- --check | 净 | |
| `git -C orz diff --check` | 净 | |
| clippy（orz-loop --all-targets） | 改动行零命中 | 既有 warning 均在未触碰行 |
| manifest | 1508 条；4 行变化 | `--check` valid（orz `238a3065` 后重算） |
| 仓库门禁 `check_repository.py` | 59 errors＝全 ledger-slimming 既有类；触碰行零命中 | 新批档入库后断链清零；`valid: false` 仅因既有台账行龄类（与 421/422 批持平） |

## §4 边界与不做

- 零 bump、零重建、零换装、不推送；计数 74 不变；0eb 仍为开放项（S3／S4 或闭合待后续裁决）。
- 零 schema 变更：未动 `context-compressed-event-payload-v0.2`、`mechanical-audit-update-event-payload-v0.2`、registry/fixtures；断言走既有 `KIND_CONTEXT_SCALE`＋既有 `{key,round,summary,anomaly}` payload。
- whitelist 原路不动；不自动灌 state.constraints；不引入新工具／参数。
- 不做：v0.4-时代折叠 marker（0dx 无语义摘要槽）／v0.1 清零／v0.3-语义轨；约束冲突检测／授权来源审计／跨会话记忆（C4–C6 暂缓）；C3 仍归 0ds M1.5。
- v0.4 截断 marker 无「黑板会话」行（历史形态）：槽行按 D1 同位置意图置于存档行之后、定位符行之前；不为此新增会话行。

## §5 入口

- 设计稿：[`COMPACTION_CONSTRAINT_FIDELITY_DESIGN_2026-12-30.md`](../COMPACTION_CONSTRAINT_FIDELITY_DESIGN_2026-12-30.md)（§7 落码对照）
- 前批：[`422 批档`](422_0EB_S1_DESIGN_2026-12-30.md)／[`421 批档`](421_0EA_CLOSURE_2026-12-30.md)／[`420 批档`](420_0EB_DISPOSITION_2026-12-30.md)
- 立项：[`409 批档`](409_0EB_CE_CANDIDATES_AND_0EA_REWIND_B7_2026-12-29.md)／[`408 批档 §4`](408_HARNESS_CONTEXT_ENGINEERING_SURVEY_2026-12-29.md)
- 代码：`orz/crates/orz-loop/src/{summary.rs,model_face.rs,agent_loop.rs,retrieval/dispatch.rs}`；子仓 commit `238a3065`
- 台账：TODO `P1-0eb`；BACKLOG `### 0eb.`；索引头 v4.382。
