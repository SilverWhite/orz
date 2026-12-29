# 409 批：0eb 立项（harness／context engineering 候选改造）＋0ea B7 追补（/rewind 撤回问题）（2026-12-29）

> **用户令**（2026-12-29）：「工程改造先不急着做，这个要进一步根据你的实际需求和我们自己的设计和理念进行进一步考虑后再说，暂时先立为0eb吧，不直接进行」＋「我前面提到的“/rewind”的问题也加进0ea了吗？」。
> **性质**：立项登记＋问题追补批——**零源码、零重建、零换装**；未闭合计数 **74 → 75**（新增 P1 项 `0eb`）。
> **来源**：408 批 §4 六条候选改造（C1–C6）＋用户令；RUN-f58ccf94-11（2026-12-29 19:58:53，/rewind 问题 prompt）＋主会话复核（`recall_log`／消息索引／run 时间线）。

## §0 结论

1. **0eb 立项**：408 批 §4 的六条候选改造（C1–C6）立为 **P1 待办 `0eb`＝HARNESS-CE-CANDIDATES**；用户明令「不直接进行」——不排期、不落码，待按「实际需求＋自家设计理念」进一步考虑后再裁决（74 → 75）。
2. **回答用户问：/rewind 问题此前未入 0ea**——用户提出该问题的 RUN-f58ccf94-11（19:58:53）在 15 个模型轮后因 model error（Internal Server Error）失败，未落任何文档；随后 RUN-f58ccf94-12「请继续」接的是 408 批调研线，未回到这条。**本批补入 0ea＝B7**（0ea 批序增 S7）。
3. B7 现场事实与待勘定方向见 §2；关键：`recall_log` 唯一一条＝ordinal 6／removed 16／remaining 868；撤回后侧车止于 867（ERA marker 第 394 轮），最后可见答复＝866（对第 5 条用户消息 762 的答复＝用户说的「T5 最终输出」）；三套 ordinal 空间（侧车 recallable／journal prompt_submitted＋supplement_delivered／前端本地用户卡）不同源＋失败 run 的 prompt 不落侧车。

## §1 0eb 立项（HARNESS-CE-CANDIDATES）

- **优先级**：P1；**计数**：74 → 75。
- **内容**（408 §4 六条候选原样）：

| 序 | 候选 | 借自 | 成本 |
|---|---|---|---|
| C1 | 压缩摘要加「约束／授权」固定槽＋压缩后机械断言（无则该槽显示「（无）」，同五段槽空态口径） | C1 Cyrene／C4 LedgerGate | 低（模板字段＋钉） |
| C2 | 压缩摘要允许把「规则／约束」清单带入（既有 16K whitelist 常驻先例；`summary.rs` whitelist 机制在位） | C1／whitelist 先例 | 低 |
| C3 | `context_manage(mode=recenter)` 接 decisions 台账（0ds M1.5 已设计） | B4 5C「Carry over」 | 中 |
| C4 | 压缩选留 policy 视图（「为何保留／删去」） | C3 Glass-Box | 中 |
| C5 | harness 对照评测（同题两 harness 配置） | A3 MT-Marathon | 中高 |
| C6 | 跨会话「经验／教训」记忆层 | B8／D2 | 高（涉黑板作用域设计） |

- **用户裁决**（2026-12-29）：「工程改造先不急着做，这个要进一步根据你的实际需求和我们自己的设计和理念进行进一步考虑后再说，暂时先立为0eb吧，不直接进行」。
- **状态**：待考虑（不排期、不落码）。下一裁决点＝「要不要做／做哪几条／是否与 0ea S5 并轨」。
- **边界**：零源码；不动 0ea 任何阶段（C1/C2 与 0ea S5 可并轨但需裁决）；不引入新模型工具。
- **入口**：[`408 批档`](408_HARNESS_CONTEXT_ENGINEERING_SURVEY_2026-12-29.md)（§4 候选来源）。

## §2 0ea B7 追补：/rewind 撤回问题

### 2.1 用户原话（RUN-f58ccf94-11 prompt；2026-12-29 19:58:53）

> 请查看本对话的历史，看来“/rewind”也存在bug，刚刚我只撤回了最后一条，但目前在当前窗口就只显示到你的T5的最终输出，但“/rewind”界面中能看到我之前的追加输入，这个撤回逻辑存在问题，应该是只撤回单条消息

### 2.2 已核事实（主会话复核，2026-12-29）

- **recall_log（会话 f58ccf94，唯一一条）**：`recalled_at=1798545183.9616528`（＝2026-12-29 19:53:03.96）、`ordinal=6`、`removed_messages=16`、`remaining_messages=868`、`dropped_supplements=0`。
- **撤回后**侧车 868 条（索引 0..867）：末条 867＝ERA marker「[前文上下文已换代 … 时代边界: 第 394 轮]」（机械注入，窗口不外显）；最后一条可见模型输出＝866（对 762 的答复＝用户所说的「T5 的最终输出」）。
- **撤回前**侧车 884 条：被撤 16 条＝索引 868..883。
- **/rewind 预览面**（`_orz/recall_preview` → `recallable_user_message`：侧车 role=User 且非机械注入块、非状态行）撤回前 6 条：1=msg0 五问题／2=msg45「网络错误了？请继续」／3=msg65「请继续」／4=msg466「/btw 需要实际起作用才行…」／5=msg762「轮询＋harness」／6=被撤段内唯一可撤用户消息（索引 868；内容随撤回已不在侧车，按 run 时间线推断为 RUN-f58ccf94-7/8/9 某一轮 prompt，S7 勘定）。
- **失败 run 的 prompt 不落侧车**：RUN-8「请继续」（19:11:56）、RUN-9「请继续，刚刚又出现了网络问题」（19:52:18）、RUN-11 本问题 prompt（19:58:53）均不在侧车；成功 run（RUN-10／12）的 prompt 在。⇒ 侧车 ordinal 空间与用户感知的「我发过的输入」不一致。
- **三套 ordinal 不同源**：侧车 `recallable_user_message`（现 8 条）／journal `prompt_submitted`＋`supplement_delivered`（`filterEventsByRecall` 按此计数，现 14＋条）／前端本地「用户卡」计数（`droppedUserCards` 轴）——三者计数对象不同。
- **设计口径（0di D4）**：撤回＝「该条含自身及之后全部移除」＝编辑式重发（CC /rewind 同形）；`dialogs.js` 文案亦写「该条及其后的上下文将被移除」。用户本次预期＝「只撤回单条消息」——口径冲突。

### 2.3 待勘定（0ea S7）

1. **语义裁决**：维持「该条及其后全部截断」（并把文案写得更醒目），还是提供「只撤回单条」？
2. **「/rewind 界面能看到我之前的追加输入」**：复现撤回后 reopen /rewind 的清单，与窗口 items 逐项对账；核 `filterEventsByRecall`（journal 空间）与侧车 ordinal 空间错位会不会错裁。
3. **失败 run 的 prompt 归属**：是否落侧车／是否进 /rewind 清单（影响「我发过的输入」的完整感）。
4. **前端本地截断**（用户卡计数）与侧车 ordinal 的漂移窗口。

### 2.4 0ea 批序增补

- **S7（2026-12-29 追补）**：B7——S1 复现＋三套 ordinal 对账 → 语义裁决 → 落码＋回归钉（撤回后 reopen 清单与窗口一致；ordinal 同源或显式标注；失败 run prompt 口径）。
- 0ea 总验收加 ⑦：/rewind 撤回后「窗口可见内容与 /rewind 清单」一致；失败 run prompt 归属有明确口径；若裁「只撤回单条」则有对应回归钉。

## §3 台账 / 入口

- 本档：`docs/audits/409_0EB_CE_CANDIDATES_AND_0EA_REWIND_B7_2026-12-29.md`
- `TODO.md`：计数行 74 → 75；409 批行（新增）＋0ea 段（B7＋S7＋验收⑦）＋`### P1-0eb.` 段；P1 路由加 0eb。
- `docs/BACKLOG_AND_PRIORITIES.md`：本批记录指针→409；未闭合总数 74 → 75；P1 总览加 `（0eb）`；P1 开放项清单加 `0eb`＋0eb 条目；0ea 条目补 B7。
- `CLI_PROJECT_INDEX.md`：索引头 v4.368 → v4.369（最近整理 2026-12-29，409 批）。
- 关联：0ea（SURVEY-BUGS-AND-FEEDBACK-FIRST，B7 追补）／0di（消息撤回＋中途补充——B7 的上游设计）／408 批（§4 候选改造 → 0eb）。
