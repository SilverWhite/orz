# 424 批：0eb 全面审查——设计合理性／实现合理性／设计与实现符合性（2026-12-30）

> **用户令**：「请对当前完成的0eb进行全面审查，包括设计合理性，实现合理性，设计与实现的符合性」。
> **范围**：0eb 已完成面＝S1 设计稿（422 批）＋S2 落码（423 批，子仓 orz `238a3065`，4 文件 +476/−5）。
> **性质**：审查批——只读复核＋报告；**零源码、零 bump、零重建、零换装**；计数 **74 不变**；不推送。
> **基线**：CLI_PROJECT_INDEX v4.382；orz 子仓 `238a3065`（423）；父仓 `8b7cb05e`（423 批）。

## §0 结论

1. **总体通过（无 P1/P2）**：设计链 409 立项 → 420 裁决 → 422 设计稿 → 423 落码自洽；D1–D5 逐条有源码落点；四轨共用 `render_constraint_slot` 单源；断言事件形状与 `mechanical-audit-update-event-payload-v0.2.schema.json` 相容（jsonschema 实测有效）；whitelist 未动；V1–V7 基本达成。本轮自跑复核与 423 批档读数一致（§6）。
2. **发现 P3×3（实现/设计边界，建议 425 处置或裁决）**：
   - **P3-1（实现/符合性）** `constraint_slot_fidelity` 用 `marker.contains(expected_line)` 而不是**整行等值**（`summary.rs:83`）；带前后缀/嵌在别处的文本也会判通过（探针复现 `约束／授权: c1；c2` 对 `state.constraints=["c1"]` 判 Ok；`summary.rs:2402` 还把 `"x 约束／授权: c1；c2 y"` 钉成正例）。D3 要求「完整槽行逐字」，当前断言可在槽行被回归追加/污染或别处出现同文本时漏报。
   - **P3-2（设计完整性）** 槽是**压缩时快照**，但无鲜度标识：`state_write` 后续改/清 `constraints` 不会刷新已落 marker（`state_write` 只改黑板 `state.rs:178-215`；marker 静态、restore-retained），`render_constraint_slot` 也不带 `state.updated`。模型可能把过时约束当现状（与 408 §2.4「引用过时指令（C5）」同型）；需裁决「明示快照语义」或补鲜度提示/刷新策略。
   - **P3-3（审计可验证性）** 四轨存档与 digest 均**不含**新槽：v0.2 的 `summary_archive_markdown(slots)` 忽略新字段 `constraints`（`summary.rs:494-548`），v0.3/v0.4 的 archive markdown 也不写槽；digest 只覆盖 archive（`summary.rs:1391`／`agent_loop.rs:1688` 等）。事后仅凭存档无法核「压缩时模型看到的约束」，槽也不被 digest 绑定；建议把槽行写入各轨 archive（低代价）或在设计稿明示边界。
3. **P4×4（测试/一致性/文档）**：
   - **P4-1（测试空转）** V5 的 `fold_snapshot_constraint_slot_survives_budget_trim` 实际**未触发任何裁剪**：临时探针实测默认预算下 marker 仅 **5706/20000** 字符，`b_omitted_lines=0／c_omitted_segments=0／d_omitted_rows=0`（`render_exec_snapshot` 自身 50 行/4K cap 后已低于 `detail_chars=8000`，总量裁切循环 `b_sections.is_empty()` 直接 break）。既有总量裁切测试（`summary.rs:2288-2346`）有跑裁切但用的是空 state、未断言槽行。另：v0.4 截断轨只有 model_face 单测，无 agent_loop 端到端槽/零事件断言；v0.3 折叠轨无 `run_template_compact` 端到端断言。
   - **P4-2（竞态/同源）** v0.2/v0.3 的 marker 构建与断言**两次读 state**：v0.2 `slots` 在 `agent_loop.rs:1090-1108` 读一次（中间还夹着 archive 写入与 digest），断言在 `:1136` 再读；v0.3 在 `make` 闭包 `:1060-1084` 读，断言 `:1136` 再读。v0.4 两轨则是单次 clone 同一变量（`:1703`／`:2061`）。多线程 runtime 下若并发写黑板，可能误报 `constraint_slot_missing`；`:1131` 注释「state 与 marker 构建同一同步段读取」不严格成立。建议统一单次读取后同时传给渲染与断言。
   - **P4-3（契约描述/lane 口径）** `runtime/mechanical-audit-update-event-payload-v0.2.schema.json:5` 的 description 仍把 `context_scale` 的 key/anomaly 枚举写成 `context_scale:<...>` 一族，且明写「主车道专属：检索子代理车道不产生本事件」；但 `run_template_compact` 唯一生产调用方＝检索/grill 车道 session-end（`agent_loop.rs:880-895`／`retrieval/dispatch.rs:624-636`），失败路径会写 `mechanical_audit_update{kind:context_scale}`（`agent_loop.rs:1136-1138,1277-1313`）。schema 的 key/anomaly 是自由字符串、不判违例（本轮 jsonschema 实测 `SCHEMA_VALID`），属描述漂移/口径不一致，不是 P1；建议 425 选择「检索车道不写此事件」或同步描述。另：`context_scale` kind 被复用但事件非阶梯语义，`acp_server.rs:3116-3124` 只处理带 `context_scale:` 前缀的 key，当前无误伤。
   - **P4-4（审计面一致性/注释）** v0.2/v0.3 断言传 `audit=None`（`agent_loop.rs:1137`），v0.4 两轨传 `Some(audit)`（`:1727`／`:2080`）⇒ 同一异常只在 v0.4 轨进 `MechanicalAuditState` 表；且异常事件写在 `ContextCompressed` 之前，使 `:1001-1004`「id 生成到 context_compressed 之间无事件」注释在异常路径失效（`summary_id` 尾号不再等于 `context_compressed` 事件 seq；未找到下游按此关联的消费者，纯口径/注释问题）。
4. **边界登记（非缺陷）**：v0.4 截断 marker 历史上无「黑板会话」行，槽改置于「截断记录存档」行后（423 §4 已披露，建议回写设计稿 D1/D2 一句）；v0.3 折叠轨 v8 后主车道已退役、仅测试可达；`state.constraints` 经 JSON 数组允许含 `；`，槽渲染无转义（`state.rs:415-417`）；断言是**构建时自检**，不能覆盖 marker 之后的隐藏/改写；v0.1 清零/时代折叠/语义轨按设计排除，`prompt.rs:550` 的 v0.1-恢复 marker 全仓无生产调用点。

## §1 审查口径与证据面

| 维度 | 口径 |
|---|---|
| 设计合理性 | 问题是否真实、范围/取舍是否成立、原则与边界是否诚实、验收是否可机械核 |
| 实现合理性 | 是否按设计最小落码、单源/竞态/幂等/门控、可测性与回归面、事件契约相容性 |
| 设计-实现符合性 | 422 设计 D1–D5／V1–V7 与 423 批档声称 vs 源码/测试逐条对拍 |

证据面：420 裁决、422 设计稿、423 落码档、orz `238a3065` 完整 diff、`summary.rs`／`model_face.rs`／`agent_loop.rs`／`retrieval/dispatch.rs`／`state.rs`／`prompt.rs` 定点 read、schema 与 Python/Rust 校验面、自跑测试（§6）。

## §2 设计合理性

### 2.1 问题与目标（420／408）

- 问题为真：`SummarySlots` 五段槽（目的／计划／变动文件路径／注意事项／后续衔接）**无 state/constraints 槽**；`state.constraints` 是约束的结构化单源（`state.rs:33,47`，≤400 token／5 条×200 字）；压缩不清 state，但压缩后约束是否「看得见」全靠模型主动 `state_read`。
- 目标「把 pull 变成压缩瞬间的机械兜底」与 408 §3.2 C1 证据（压缩后规则注意力下降）一致；C1＋C2 合并为一条、C2 的 whitelist 通路原位保留（不自动灌、避免双份刷新面）是**成立的取舍**。

### 2.2 范围与取舍（D1–D5）

- **四轨覆盖**：v0.4 分块压缩／v0.4 分块截断／v0.3 折叠快照／v0.2 五段模板；排除 v0.4-时代折叠、v0.1 清零、v0.3-语义轨、v0.1-恢复（无生产调用）——盘点与源码一致（全仓 marker 构造点复核：`compression_marker`／`truncation_marker`／`build_summary_marker`／`assemble_marker_text` 四条；`recovery_truncation_marker` 仅测试）。
- **单源**：`CONSTRAINT_SLOT_LABEL`＋`render_constraint_slot(state)` 一处渲染，四轨引用，避免多处格式漂移；空态「（无）」与五段槽 `NOTES_FACTS_EMPTY` 同口径，使「槽行恒在」可机械判。
- **断言只报警不阻断**：不引入重试/新状态机、不改 `context_compressed` v0.2 payload、不动 registry/fixtures；零 schema 变更且复用 `mechanical_audit_update{kind:context_scale}`，代价是 kind 语义被借用（已登记）。
- **预算**：槽 ≤约 1,011 字符（5×200＋分隔＋标签），v0.3 的 20K 字符预算与 probe 裁剪循环把槽放在 `assemble_marker_text` 固定头段，结构上不可被 B 明细裁剪；v0.2/v0.4 无独立槽帽（按 423 设计披露）。
- **验收**：V1–V7 可机械核；但「约束保留率可数」没有落成率/计数口径，仅落成逐次布尔断言（成功零事件/失败一条事件），更接近「每次压缩是否带全量槽」而非保留率统计（设计观察，不判缺陷）。

### 2.3 设计层观察（非实现错误）

1. **快照时效性未成文**（→ P3-2）：设计称「压缩瞬间的机械兜底」，但未写明旧 marker 在 `state_write` 后仍显示旧约束，也未要求鲜度标注；与 408 §2.4 C5「引用过时指令」风险相邻。
2. **断言面是构建时自检**：`constraint_slot_fidelity` 只能验证刚拼出的 marker 字符串；模型面投影之后的隐藏/marker 删除/重建不在断言范围。作为回归护栏合理，但不等于端到端「压缩后模型面必见槽」。
3. **「授权」语义**：标签写「约束／授权」，源只有 `state.constraints`；`blackboard.plan` 的 `auth_grants` 是旧字段无写入面（420 §2 已核）。标签涵盖「授权」更多是命名意图，实际能力只到 `constraints`。
4. **存档/digest 绑定**（→ P3-3）：设计只要求 marker 槽，未要求 archive/digest 带槽；从审计角度建议补齐。

## §3 实现合理性

### 3.1 `summary.rs`

- D1 单源：`CONSTRAINT_SLOT_LABEL`（:42）、`render_constraint_slot`（:50-56，空态 `NOTES_FACTS_EMPTY`、非空 `join("；")`）、`constraint_slot_fidelity`（:78-91）齐全；`ConstraintSlotDefect.summary()` 与 D3 文本逐字一致。
- `SummarySlots` 增 `constraints`（:111-118），`total_chars()` 计入（:123-129；全仓无生产调用，属预留读数）；v0.2 `build_summary_marker`（:553-621）在黑板会话行后插槽，空串回退「（无）」；v0.3 `assemble_marker_text`（:1170-1225）与 `build_fold_snapshot_marker`（:1229-1425）从 `bb.state` 单源取值，probe 循环与 final 共用同一 `constraint_slot`（:1236/:1317/:1405），固定头段不被 B 裁切。
- 缺陷：断言用 `marker.contains`（P3-1）；`summary_archive_markdown` 未渲染 `slots.constraints`（P3-3）。

### 3.2 `model_face.rs`

- `compression_marker`（:1769-1826）与 `truncation_marker`（:1831-1871）新参 `constraint_slot`，用同一 `CONSTRAINT_SLOT_LABEL` 生成槽行；v0.4 压缩在「黑板会话」后插，v0.4 截断在「截断记录存档」后插（无会话行的历史形态，已披露）。
- 参数顺序/调用点全量更新（测试含 V1 非空、V2 空态）；`parse_marker_blocks`/`is_block_marker`/restore 过滤均按前缀/行首解析，槽行不改变 marker 识别。未发现格式串缩进/位置错误。

### 3.3 `agent_loop.rs`／`retrieval/dispatch.rs`

- `record_constraint_fidelity_if_broken`（:1277-1313）形状正确：失败时 `Some(audit)` 走 `audit.record`、`None` 手工构造同形四键 payload；`kind=KIND_CONTEXT_SCALE`；事件写失败随 `?` 上抛（与其它机械事件一致，见 §7）。
- 四轨接线：`compress_blocks_now` 单次 `constraint_state` clone（:1703）→ `render_constraint_slot` → `compression_marker` → 断言（:1723-1730）；`truncate_model_face_blocks` 同型（:2061/:2063/:2076-2081）；`run_template_compact` 在 v0.3/v0.2 分支后断言（:1136-1138），`tool_rounds` 新参由 `retrieval/dispatch.rs:624-636` 贯通 `outcome_ref.tool_rounds`，测试直调点全部补齐；`audit` 仅 v0.4 两轨传入（P4-4）。
- 竞态点：v0.2/v0.3 两次读 state（P4-2）；`id` 注释在异常路径失效（P4-4）。
- `tool_rounds` 语义与既有 `mechanical_audit_update.round` 同源（`context_scale` 写点同用 tool_rounds）；retrieval 侧 `outcome_ref.tool_rounds` 为子代理轮计数，`ContextCompressed`/`MechanicalAuditUpdate` 均接受 0+ 整数。

### 3.4 测试

- 新增 6 钉：`constraint_slot_renders_and_asserts_missing`、`summary_marker_v02_carries_constraint_slot_nonempty_and_empty`、`fold_snapshot_marker_carries_constraint_slot_and_preserves_state`、`fold_snapshot_constraint_slot_survives_budget_trim`、`constraint_fidelity_audit_negative_probe_emits_exactly_one_and_pass_path_zero`、`template_compact_carries_constraint_slot_and_keeps_state`；并扩写 model_face 两条 V2 钉、v0.4 压缩 e2e V1/V3 钉。
- 问题：V5 钉空转（P4-1）；v0.4 截断/v0.3 折叠轨缺 agent_loop 端到端断言（P4-1）；`summary_archive_markdown` 无槽断言（对应 P3-3）；断言单测 `summary.rs:2402` 把嵌入通过钉成正例（P3-1 的一部分）。

### 3.5 契约/校验

- 新事件载荷 `{kind:context_scale, payload:{key:context_compressed.constraint_fidelity, round, summary, anomaly:constraint_slot_missing}}` 通过 `runtime/mechanical-audit-update-event-payload-v0.2.schema.json`（jsonschema `SCHEMA_VALID`）；kind 枚举不变（9 值），无 registry/fixture 变更，符合「零 schema 变更」。
- 但 schema description 的 key/anomaly 列举与「主车道专属」陈述未同步（P4-3）；`context_scale` kind 借用使下游按 `context_scale:` 前缀过滤时忽略新键（`acp_server.rs:3116-3124`），无误伤。

## §4 设计与实现符合性（逐件）

| 项 | 设计/批档声称 | 源码实证 | 判定 |
|---|---|---|---|
| D1 槽位与渲染 | 常量＋`render_constraint_slot` 单源；空态「（无）」；不另设帽 | `summary.rs:42,50-56`；四轨引用 | ✓ |
| D1 位置 | 黑板会话行后、既有槽前 | v0.2 `summary.rs:591-599`／v0.3 `:1209`／v0.4 压缩 `model_face.rs:1818`；v0.4 截断无会话行，置存档行后 | ✓（截断为已披露边界） |
| D2 v0.4 压缩 | `compression_marker` 新参 | `model_face.rs:1769-1826`；`agent_loop.rs:1704-1719` | ✓ |
| D2 v0.4 截断 | `truncation_marker` 新参 | `model_face.rs:1831-1871`；`agent_loop.rs:2061-2074` | ✓ |
| D2 v0.3 折叠 | `assemble_marker_text` 从 `bb` 直读 | `summary.rs:1236,1317,1405` | ✓ |
| D2 v0.2 模板 | `SummarySlots.constraints` | `summary.rs:111-118,591-599`；`agent_loop.rs:1100` | ✓（archive 缺槽见 P3-3） |
| D3 断言函数 | `constraint_slot_fidelity` 完整槽行逐字 | `summary.rs:78-91`；`contains` 非整行 | **部分**（P3-1） |
| D3 事件 | 一条 `mechanical_audit_update` key/anomaly/summary 逐字 | `agent_loop.rs:1277-1313`；payload 四键 | ✓ |
| D3 不阻断 | 不重试、不 panic、只记账 | 无分支阻断；事件写失败 `?` 沿用既有语义 | ✓（边界见 §7） |
| D4 whitelist | 原路不动 | 本批零触碰；既有套件全绿 | ✓ |
| D5 预算 | 槽计入；v0.3 裁剪槽必留 | 槽在 `assemble_marker_text` 固定头段；V5 钉空转 | **结构✓／测试部分**（P4-1） |
| V1 四轨非空 | 四轨均含 `约束／授权: c1；c2` | v0.4 压缩 e2e＋两单测；v0.3/v0.2 单测＋v0.2 e2e | ✓（截断 wiring 仅单测） |
| V2 四轨空态 | 四轨 `约束／授权: （无）` | model_face 两扩钉、summary 两钉 | ✓ |
| V3 负探针/零事件 | 缺槽恰一条、通过零新增 | `agent_loop.rs:12239-12297`；v0.4 压缩 e2e 零事件 | ✓ |
| V4 state 不损 | 压缩前后逐字段同 | v0.3 单测（只读类型保证）＋v0.2 e2e `:12342` | ✓（v0.3 钉偏恒真） |
| V5 预算 | marker ≤20K、裁剪后槽仍在 | 默认预算探针 5706/20000、零 omissions；既有 trim 测试无槽断言 | **部分**（P4-1） |
| V6 whitelist 不回归 | 既有钉全绿 | orz-loop 1006/0/4 全绿 | ✓ |
| V7 读数 | 1006/0/4、471/0/6、3075/0/6、311/0；fmt/clippy/check | 本轮复跑 loop 1006/0/4、assurance 311/0；manifest valid；门禁 59 errors 持平；其余取 423 | ✓（见 §6） |

## §5 发现与分级

### P3-1（实现/符合性）`constraint_slot_fidelity` 不是整行等值判定

- **证据**：`summary.rs:83` 用 `marker.contains(&expected_line)`；`summary.rs:2402` 断言 `("x 约束／授权: c1；c2 y")` 为 `ok()`。临时探针（已删除）复现：
  - `state.constraints=["c1"]`，marker=`约束／授权: c1；c2` ⇒ `Ok`（旧槽前缀命中）；
  - `state` 空，marker=`约束／授权: （无）；c1` ⇒ `Ok`。
- **影响**：D3 要求「marker 须含**完整槽行** `约束／授权: <joined>`（逐字）」。当前判定允许槽行被追加/污染，或槽行缺失但 `mechanical_rows`／`summary`／B/C/D 明细中恰好出现同文本时误判通过；作为机械保真护栏的可信度下降。当前正常路径由同一 `constraint_slot` 拼装，不会自行触发，故非现网故障。
- **建议（425 处置）**：改为整行匹配（例：`marker.lines().any(|l| l.trim_end() == expected_line)`；如需容忍行尾空白再定口径），同步把单测改为「嵌入/后缀/前缀必须拒」，保留负探针事件测试。

### P3-2（设计边界）槽快照的时效性未成文/未标注

- **证据**：`render_constraint_slot` 只渲染条目（`summary.rs:50-56`），不含 `state.updated`；`state_write` 只 `apply` 改黑板（`state.rs:178-215`、`tool_run.rs:2103-2275`），不碰既有 marker；compaction marker 是 restore-retained（`prompt.rs:530-543`）；408 §2.4 已把「引用过时指令（C5）」列为压缩后风险。
- **影响**：压缩后模型通过 `state_write` 修改/清空 `constraints` 时，旧 marker 仍以同样标签展示旧约束（且无「压缩时快照」提示）；恢复会话后旧 marker 仍保留。模型可能按过时约束行动，与 0eb 的「保真」目标反向。
- **建议**：二选一并写入设计稿——(a) 明示快照语义并在槽行加「压缩时快照；当前以 state_read 为准」/`state.updated` 戳；(b) 后续批在 `state_write` 成功时给模型面加轻量刷新提示或重建相关 marker（成本更高）。在未裁决前登记为接受边界亦可。

### P3-3（审计完整性）四轨 archive/digest 不含新槽

- **证据**：v0.2 `summary_archive_markdown`（`summary.rs:494-548`）显式渲染 purpose/plan/paths/notes/continuation，**未渲染 `slots.constraints`**；v0.3 archive 组装（`summary.rs:1354-1394`）无槽；v0.4 压缩 archive markdown（`agent_loop.rs:1659-1688`）与截断 archive（`:2022-2048`）无槽；digest＝`archive_digest(markdown)`（`summary.rs:1391`／`agent_loop.rs:1688`），marker 以该 digest 绑定存档。
- **影响**：存档是摘要审计副本；新槽不在存档、也不被 digest 覆盖。审计/回放无法仅凭存档核对「压缩时模型看到的约束」，与 0eb 的「保留率可数」/保真叙事存在缺口。正常运行时槽仍在 marker（会话侧车可查），非数据丢失。
- **建议**：在四轨 archive markdown 中各加一行槽（与 marker 同源文本），并让 digest 自然覆盖；或若设计刻意不把 marker 元行写入 archive，在设计稿 §D5/§边界明示并给出替代审计口径。

### P4-1（测试证据）V5 钉空转＋轨端到端覆盖不齐

- **证据**：`summary.rs:2497-2532` 造 200 条 exec（每条约 92 字符）`r_keep=150` + 5×200 字约束，但 `render_exec_snapshot` 自身按 50 行/4K cap 后 `< detail_chars=8000`，探针实测 `marker_chars=5706/20000`、`b_omitted_lines=0`、`c_omitted_segments=0`、`d_omitted_rows=0`；总量裁切循环（`:1305-1342`）因 `b_sections.is_empty()` 立即 break。该测试未断言任何裁剪发生，几乎只验证「组合后 marker ≤20K 且槽在」。既有 `fold_snapshot_caps_c_segments_and_total_budget`（`:2288-2346`）确实跑裁切，但 state 为空、未断言槽行。
- **附加覆盖缺口**：v0.4 截断轨只有 `model_face` 单测（直接传 `"c1；c2"`），无 `agent_loop` 端到端断言槽/零事件；v0.3 轨无 `run_template_compact` 端到端钉（该轨 v8 后无生产调用方）。
- **建议**：加一条确实触发 B/总量裁切且非空 constraints 的 v0.3 钉（断言 `stats.b_omitted_lines > 0` 或 `c_omitted_segments > 0` 且槽行逐字仍在），并视成本补 v0.4 截断 e2e 槽断言。

### P4-2（实现健壮性）v0.2/v0.3 断言与 marker 非同一次 state 读取

- **证据**：`agent_loop.rs:1089-1108` 在 `slots` 块读 `bb.state` 生成 `constraints`（v0.2），`write_archive_retry`＋digest 之后构建 marker；`:1136` 再 `svc.blackboard.read().state.clone()` 做断言。v0.3 在 `make` 闭包 `:1060-1084` 读 `bb`，断言同样是 `:1136` 的第二次读。v0.4 两轨为单次 clone 同一变量（`:1703`、`:2061`）。
- **影响**：`run_template_compact` 无 `.await` 夹在两次读之间，单线程 runtime 下安全；但多线程 runtime／共享黑板并发写时可能读到不同 state（`state_write` 与压缩不在同一锁段），产生假 `constraint_slot_missing` 事件或反之。`:1131` 注释「state 与 marker 构建同一同步段读取」不严格。
- **建议**：在 `run_template_compact` 开头单次 `let constraint_state = svc.blackboard.read().state.clone()`，渲染槽与断言共用；v0.3 `make` 闭包也传入同一 state。

### P4-3（契约描述/lane）schema description 与检索车道写点不一致

- **证据**：`runtime/mechanical-audit-update-event-payload-v0.2.schema.json:5` description 枚举 `context_scale:<192k|...>` key 与 anomaly 族，并声明「主车道专属：检索子代理车道不产生本事件」；`agent_loop.rs:880-895` 明示 `run_template_compact` 唯一生产调用方＝检索/grill 车道 session-end（`retrieval/dispatch.rs:624-636`）；其失败路径 `agent_loop.rs:1136-1138` 写入 `mechanical_audit_update{kind:context_scale}`。schema 对 key/anomaly 无 enum（jsonschema 实测通过），校验器也不按 lane 拒绝 ⇒ 不是 P1，只是描述/口径漂移。
- **建议**：425 二选一——(a) 仅主车道写该事件（检索车道只日志/不落 `mechanical_audit_update`）；(b) 同步 schema description（补 key/anomaly 与新来源 lane 说明，不改 enum 结构）。同时保留「kind 复用 context_scale」的成文理由。

### P4-4（审计面一致性/注释）audit 表只覆盖 v0.4，且异常事件使 `summary_id` 注释失效

- **证据**：`agent_loop.rs:1137` 传 `None`；`:1727`、`:2080` 传 `Some(audit)`；`MechanicalAuditState::record` 仅 v0.4 路径更新（`mechanical_audit.rs:131-167`）。异常事件写在 `ContextCompressed` 之前，而 `agent_loop.rs:1001-1004` 注释称「id 生成到 context_compressed 之间无事件」；异常路径下 `summary_id` 尾号不再对应 `ContextCompressed` 事件 seq。
- **影响**：同一 `constraint_slot_missing` 在机械审查表/（已退役）报告面的可见性随轨道不同；未找到按 `summary_id` 尾号关联事件的消费者，故为口径/注释不一致。
- **建议**：统一要么都不进 audit 表（保持事件唯一面），要么 v0.2/v0.3 也传入 audit；顺手改注释/顺序（先断言记账再生成 id，或把断言事件挪到 `ContextCompressed` 之后）。

## §6 本轮自跑复核读数（2026-12-30）

| 套件／门禁 | 读数 | 与 423 批档 |
|---|---|---|
| orz-loop --lib（串行，`--test-threads=1`） | **1006 passed / 0 failed / 4 ignored**（144.28s） | 一致 |
| orz-assurance --lib | **311 passed / 0 failed**（2.84s） | 一致 |
| `generate_orz_source_manifest.py --check` | **valid** | 一致 |
| `check_repository.py` | **59 errors / 4 warnings**（全既有 ledger-slimming；`non_ledger=[]`） | 一致 |
| jsonschema（新事件载荷 v0.2） | **SCHEMA_VALID** | — |
| 临时探针（已删除，不入库） | P3-1 两例 false-pass=true；V5 marker **5706/20000**、b/c/d omissions 全 0 | — |

未复跑：orz-host 471/0/6、orz-tools 3075/0/6、clippy／fmt／下游 `cargo check`（本批零源码；取 423 批档读数）。注：本轮 PowerShell 管道把 `cargo test` 成功输出标为 exit 1（NativeCommandError），但测试摘要均为 `0 failed`。

## §7 边界与未检查面

- v0.4 截断 marker 无「黑板会话」行，槽位置按历史形态置于存档行后（423 §4 已披露）；D1 字面「黑板会话行后」只适用于另三轨，建议设计稿补一句。
- v0.3 折叠快照轨在 v8 主车道退役后仅测试可达（`agent_loop.rs:880-895`）；仍按四轨补码，属对未来路径/协议完整性的覆盖，不是当前生产面。
- `state.constraints` 经 JSON 数组可含 `；`（`state.rs:415-417`），`render_constraint_slot` 直接 `join("；")` 不转义；在 state 写入口（≤5×200、禁换行）下可接受，但读槽文本有分隔歧义可能。未为此新增转义。
- 断言是**构建时自检**：当前实现中 v0.4 用同一 `constraint_slot` 渲染又验证，正常路径恒通过；它只能抓「构建器丢槽」回归，不能证明模型面最终一定展示槽（后续隐藏/改写不在范围）。这是 D3 设计选择，登记不判缺陷。
- 「不阻断」指断言失败不触发重试/panic/分支；事件写入失败仍随 `EventWriter::record(...).await?` 上抛（与其它机械审计事件一致）。若要求「事件写失败也绝不阻断压缩」，需另设 best-effort 写点。
- 未检查面：在役 0.9.18 载体不含 0eb（零 bump、零重建、零换装），真机/端到端运行未发生；本批只审源码与测试面。

## §8 入口

- 设计稿：[`COMPACTION_CONSTRAINT_FIDELITY_DESIGN_2026-12-30.md`](../COMPACTION_CONSTRAINT_FIDELITY_DESIGN_2026-12-30.md)（§7 落码对照）
- 前批：[`420 批档`](420_0EB_DISPOSITION_2026-12-30.md)／[`422 批档`](422_0EB_S1_DESIGN_2026-12-30.md)／[`423 批档`](423_0EB_S2_IMPLEMENTATION_2026-12-30.md)
- 立项/调研：[`409 批档`](409_0EB_CE_CANDIDATES_AND_0EA_REWIND_B7_2026-12-29.md)／[`408 批档 §4`](408_HARNESS_CONTEXT_ENGINEERING_SURVEY_2026-12-29.md)
- 源码：`orz/crates/orz-loop/src/{summary.rs,model_face.rs,agent_loop.rs,retrieval/dispatch.rs}`；子仓 commit `238a3065`；schema `runtime/mechanical-audit-update-event-payload-v0.2.schema.json`
- 台账：TODO `P1-0eb`／424 批行；BACKLOG `### 0eb.`／424 记录；索引头 v4.383。
