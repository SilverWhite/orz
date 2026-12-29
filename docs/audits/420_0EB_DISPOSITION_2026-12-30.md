# 420 批：0eb 裁决——六候选收缩（C1＋C2 合并＝压缩边界约束／授权保真；C3→0ds M1.5；C4–C6 暂缓）（2026-12-30）

> 用户令（2026-12-30）：「我同意你的判断，就按照你的想法来决断0eb吧，并更新相关文档」。
> 性质：裁决＋台账批——**零源码、零重建、零换装、零 bump**；未闭合计数 **75 不变**（0eb 仍为开放项，仅收窄范围；C3 归 0ds M1.5；C4–C6 暂缓，不另立条目）。

## §0 结论

1. **0eb 收缩为一条**：**C1＋C2 合并＝「压缩边界约束／授权保真」（COMPACTION-CONSTRAINT-FIDELITY）**——压缩 marker 增设机械「约束／授权」槽（内容源＝`state.constraints`，机械读取，空态「（无）」同五段槽口径）＋压缩后机械断言（state.constraints 非空却未进槽 ⇒ 事件记账报警）；whitelist 通路沿用既有 `context_manage(mode=compress).whitelist`（16K 常驻前言区、压缩自动跳过）。
2. **C3**（recenter 接 decisions 台账）→ **归 0ds M1.5**（decisions 台账为 M1.5 已设计未落码件，不在 0eb 里另起）。
3. **C4／C5／C6 → 暂缓**（理由见 §2）。
4. **排期**：0ea 之后（0ea 尚余 S6 真机复验＋S7 /rewind）。

## §1 裁决表（六候选 C1–C6）

| 序 | 候选（408 §4） | 裁决 | 去向 |
|---|---|---|---|
| C1 | 压缩摘要加「约束／授权」固定槽＋压缩后机械断言 | **保留**（与 C2 合并） | 0eb 唯一在办条＝压缩边界约束／授权保真 |
| C2 | 压缩摘要带入「规则／约束」清单（whitelist 先例） | **并入 C1** | 同上（whitelist 沿用既有通路） |
| C3 | `context_manage(mode=recenter)` 接 decisions 台账 | **移出 0eb** | 归 0ds M1.5（decisions 台账） |
| C4 | 压缩选留 policy 视图 | **暂缓** | 不另立条目 |
| C5 | harness 对照评测（同题两配置） | **暂缓** | 不另立条目 |
| C6 | 跨会话「经验／教训」记忆层 | **暂缓** | 不另立条目 |

## §2 逐条依据（2026-12-30 主会话核查）

- **C1 缺口为真**：`summary.rs` 五段槽＝目的／计划／变动文件路径／注意事项／后续衔接（3/3/5/3/3K、合计 ≤17K、零模型调用），实源＝黑板 plan（goal/steps）＋edits＋HA 结构化事实；**无 state／constraints 槽**。`state` 分区（goal/now/next/open/constraints，≤400 token 硬计，0ea S4 F2 200→400）是约束的结构化单源。
- **压缩不清 state**（`clear_state` 只在时代切换 `era.rs` 与模型板书清场）：压缩不丢数据，但压缩后「看不看得见」全靠主动 `state_read` ⇒ 把 pull 变成「压缩瞬间的机械兜底」是 C1 的正当形态。
- **C2 的机制先例在位**：`context_manage(mode=compress).whitelist` 参数（maxItems 16，累计 16K 字符）＝常驻前言区、机械压缩自动跳过（`compactor.upsert_whitelist_message`）；`compaction_whitelist_add` 已封存不向模型声明。缺的只是「谁来填」——与 C1 同一件事（压缩时从 state.constraints 机械填），故合并。
- **C3 属 0ds M1.5**：decisions 台账（`.gsa/decisions/<session>.jsonl` 追加）＋`context_manage` 九模式（decision_read／decision_write／edit／slider／pin／drop）为 M1.5 设计件（`DECISION_LEDGER_AND_CONTEXT_EDITOR_DESIGN_2026-10-27.md`），至今 TODO L1228 仍 `[ ]` 未落码；blackboard.plan 的 decisions／auth_grants 是旧字段、无写入面。在 0eb 里做 C3＝悄悄做 M1.5 一半，账会乱。
- **C4 暂缓**：orz 压缩是机械的、块号可回放、块表／台账／journal 三面在（「为何留／删」多数一查即知），可解释性已有替代，收益低。
- **C5 暂缓**：价值有但成本中高、且非「改造」（orz 评测＝狗粮轮＋审计）；C1 的验收本身就是机械判据（压缩后约束保留率可数），无需大评测面。
- **C6 暂缓**：成本最高（涉黑板作用域设计）；跨会话记忆现由仓库文档（TODO／BACKLOG／audits／INDEX）承载，已成稳定流程，再叠一层有 stale rule／注入风险。

## §3 边界

- 零源码、零重建、零换装、零 bump；不改 0ea 任何阶段；不引入新模型工具；**计数 75 不变**。
- C3 的落点＝0ds M1.5 原设计（不新增计数）；C4–C6 暂缓＝不另立条目、不占计数。
- 下一裁决点＝**0eb S1 设计稿**（压缩边界约束／授权保真：marker 槽位字段／事件断言口径／whitelist 复用）；排期＝0ea 之后。

## §4 台账 / 入口

- 本档：`docs/audits/420_0EB_DISPOSITION_2026-12-30.md`
- `TODO.md`：420 批行＋未闭合总数行＋`P1-0eb` 段（裁决／状态／候选处置）＋P1 路由尾句。
- `docs/BACKLOG_AND_PRIORITIES.md`：本批记录指针＋未闭合总数行＋新增 `### 0eb.` 条目段（420 批裁决）。
- `CLI_PROJECT_INDEX.md`：索引头 v4.378 → v4.379。
- 关联：[`409 批档`](409_0EB_CE_CANDIDATES_AND_0EA_REWIND_B7_2026-12-29.md)（0eb 立项）／[`408 批档`](408_HARNESS_CONTEXT_ENGINEERING_SURVEY_2026-12-29.md)（六候选来源）／[`419 批档`](419_SWAP_V0918_WIN_2026-12-30.md)（前批）／TODO `P1-0eb`／TODO `P1-0ds`（M1.5）。
