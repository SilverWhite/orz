# 408 批：Agent harness／context engineering 工程实践调研（2026-12-29）

> **用户令**（2026-12-29）：「目前的话待办中本身没有什么急迫的，是否考虑再额外查一下相关的harness或者工程实践论文来优化orz框架本身？你还需要什么？」＋「请继续」。
> **默认口径**（866 回复留 6 个拍板问题未获逐项裁决，按建议值推进）：范围＝harness＋context engineering＋评测；深度＝一轮 skim（10–20 源）；产出＝**只出调研档、零立项**；2026 年新文献纳入；时间＝现在。
> **性质**：只读调研批——零源码、零重建、零换装；未闭合计数 **74 不变**（不新立条目；候选见 §4 待用户裁决）。
> **方法**：arXiv API 直读 Atom（metadata＋abstract 正文）为准；`web_search` 车道本轮不可用（`browser_unavailable` 回退 local_http 合成文本，**不采信**）。证据强度逐条标注（摘要直读／metadata only）。
> **来源**：两轮检索合并（第一轮 6 源〔round 358〕＋第二轮 13 源／7 文本证据〔round 396+〕）。

## §0 摘要（给 orz 的六条可用结论）

1. **2026 年 harness 综述主干＝arXiv:2606.20683**《From Question Answering to Task Completion: A Survey on Agent System and Harness Design》——LLM agent＝foundation model＋execution harness；harness 六项运行时职责＝**observation / context / control / action / state / verification**；四范式演进 prompt engineering → workflows → context engineering → harness engineering → agent-native 共演化。
2. **compaction 的第一风险已从「丢信息」升级为「丢规则／丢授权证据」**：Cyrene（2612.42782）实证压缩后模型对规则注意力下降、过早调工具、为合法工具填不合规参数（ARCBench-100K 1.0% 违规率；确定性规则外化＋溯源索引＋接地策略执行器可 100% 规则保留）；Cost of Forgetting（2612.32538）证明「加权事实覆盖最大化」在 token 预算下 NP-hard，LedgerGate 把 Opus 授权完成率从 24→8 拉回 23/24。
3. **压缩的结构化方向有三条路线**：超图／图记忆（SMASH 2612.38062 跨 compaction 检查点回溯 +12.56pp F1；HarnessKG 2612.19018 超图记忆可跨模型迁移）；可解释压缩（Glass-Box 2612.37982 图编辑 + 少 33–39% 执行器 token）；异步后台摘要（InfiniRUA 2612.32891 工作记忆与已完成任务史分离，并出现「引用过时指令」）。
4. **上下文生命周期 5C**（Capture / Curate / Compose / Compress / Carry over）＋CONTEXT 七层栈＋L0–L6 成熟度阶梯见于 2612.12444；另有 ACE（2510.04618）的 **brevity bias / context collapse** 两诊断（结构化增量更新 +10.6%）、RACE（2612.03366）规则级进化、Marginal-Utility Gating（2612.09200）按「答案位移」而非相关性准入。
5. **记忆综述把 agent memory 与 context engineering 划清边界**（2512.13564：forms〔token/parametric/latent〕× functions〔factual/experiential/working〕× dynamics〔formed/evolved/retrieved〕）；2610.35089 补「遗忘、治理、审计」作为横切组件。
6. **harness 已是评测变量**：MT-Marathon（2612.44844）以两个 agent harness 作对照变量（17 模型最强均值 92.7%、全项通过仅 10.8%）；SEAMS（2612.44407）做 harness 自进化（Terminal-Bench 2.1 Pass@1 +3.37–4.49pp）；HarnessKG 证明 harness 记忆可迁移。

## §1 文献表（24 条）

### A. harness / harness engineering（6）

| # | 文献 | 日期 | 证据 | 一句话 |
|---|---|---|---|---|
| A1 | arXiv:2606.20683《From Question Answering to Task Completion: A Survey on Agent System and Harness Design》 | 2026-06-14 | 摘要直读 | harness 六职责；四范式；model×harness 耦合 |
| A2 | arXiv:2612.44407《SEAMS: Harness Self-Evolution with Adaptive Modification Scope》 | 2026-12-28 | 摘要直读 | harness 自进化三阶段；Terminal-Bench 2.1 +3.37–4.49pp |
| A3 | arXiv:2612.44844《MT-Marathon》 | 2026-12-28 | 摘要直读 | 长时程翻译基准，harness 作对照变量；17 模型全项通过 10.8% |
| A4 | arXiv:2612.42942 | 2026-12-26 | 摘要直读 | 分层 agent harness 金融文档 QA（OfficeQA Pro v2 51.1% vs 32.2%/34.4%） |
| A5 | arXiv:2612.42946《CRANE》 | 2026-12 | 摘要直读 | agent harness 包 VLM 免训练机器人（120/150 vs 0.53） |
| A6 | arXiv:2612.19018《HarnessKG: Evolving Hypergraph Memory for LLM Context Engineering》 | 2026-12-11 | 摘要直读 | harness 超图记忆；跨模型迁移；AAAI-27 扩版 |

### B. context engineering（8）

| # | 文献 | 日期 | 证据 | 一句话 |
|---|---|---|---|---|
| B1 | arXiv:2507.13334《A Survey of Context Engineering for Large Language Models》 | 2025-07 | 摘要直读 | 三层分类（retrieval/generation・processing・management）；理解—生成不对称 |
| B2 | arXiv:2510.04618《Agentic Context Engineering（ACE）》 | 2025-10 | 摘要直读 | brevity bias／context collapse；结构化增量 +10.6%／+8.6% |
| B3 | arXiv:2508.08322《Context Engineering for Multi-Agent LLM Code Assistants》 | 2025-08 | metadata only | 仅存在性 |
| B4 | arXiv:2612.12444《From Prompt Engineering to Context Engineering: A Practical Guide》 | 2026-12-08 | 摘要直读 | 5C 生命周期；CONTEXT 七层栈；L0–L6 成熟度；七类失效模式 |
| B5 | arXiv:2612.02484《Search-Based Context Engineering for AI Agents》 | 2026-12 | 摘要直读 | 检索式上下文选材 |
| B6 | arXiv:2612.03366《RACE: Rule-evolving Agentic Context Engineering》 | 2026-12 | 摘要直读 | 规则级进化；UCB 效用估值；抑上下文膨胀 |
| B7 | arXiv:2612.09200《Marginal-Utility Gating》 | 2026-12 | 摘要直读 | 按「答案位移」而非相关性准入上下文 |
| B8 | arXiv:2512.13564《Memory in the Age of AI Agents》 | 2025-12-15（v2 2026-01-13） | 摘要直读 | 记忆 forms×functions×dynamics 三维 |

### C. compaction（5）

| # | 文献 | 日期 | 证据 | 一句话 |
|---|---|---|---|---|
| C1 | arXiv:2612.42782《Cyrene》 | 2026-12 | 摘要直读 | 压缩后规则注意力下降＋不合规参数；确定性规则外化＋溯源索引＋接地策略执行器 |
| C2 | arXiv:2612.38062《SMASH》 | 2026-12 | 摘要直读 | 会话超图记忆跨 compaction 检查点回溯（+12.56pp F1；不安全写 0/48） |
| C3 | arXiv:2612.37982《Glass-Box Your Compaction》 | 2026-12 | 摘要直读 | 图编辑式压缩；少 33–39% 执行器 token |
| C4 | arXiv:2612.32538《The Cost of Forgetting》 | 2026-12 | 摘要直读 | security-relevant context loss；权覆盖 NP-hard；LedgerGate |
| C5 | arXiv:2612.32891《InfiniRUA》 | 2026-12 | 摘要直读 | 异步后台摘要；工作记忆与已完成任务史分离；过时指令引用 |

### D. memory 与其它（5）

| # | 文献 | 日期 | 证据 | 一句话 |
|---|---|---|---|---|
| D1 | arXiv:2404.13501《A Survey on the Memory Mechanism of LLM based Agents》 | 2024-04 | 摘要直读 | 经典基线（是什么／为何／设计／评估） |
| D2 | arXiv:2610.35089《Learning to Remember: Advances in Memory Mechanisms for LLMs》 | 2026-10-26 | 摘要直读 | 生命周期×存储基质×系统角色；遗忘／治理／审计横切 |
| D3 | arXiv:2604.08290《Tokalator》（context engineering toolkit） | 2026-04 | metadata only | 仅存在性 |
| D4 | "Agent Harness Engineering: A Survey"（Li 等，71 页） | 2026 | metadata only（Google 摘要） | **未核实**：arXiv 题名检索未命中 |
| D5 | "Agent Harness for LLM Agents: A Survey"（Meng 等） | 2026 | metadata only（Google 摘要） | **未核实**：同上（称含 labeled-transition-system 形式化） |

> 负面证据：arXiv API `ti:"context engineering"` 60 条与 `all:"context engineering" AND all:survey` 9 条中**无** “Agent Harness Engineering: A Survey” 题名；`all:"context compaction"` 79 条**无专门综述**（compaction 寄生在 context engineering 与 memory 综述之下）；`all:"agent harness"` 826 条（2026 已工程化，多为系统论文）。

## §2 做法归纳（可搬用面）

### 2.1 harness 六职责（A1）

- observation（观察）／context（上下文）／control（控制）／action（行动）／state（状态）／verification（验证）。
- 主张：agent 质量＝model capability × runtime infrastructure × task structure × evaluation design 的交互；开放问题含 value-aware evaluation、safety、harness generalization、model-harness co-evolution。

### 2.2 context 生命周期 5C（B4）＋ ACE 两诊断（B2）

- Capture → Curate → Compose → Compress → Carry over；CONTEXT 七层栈；L0–L6 成熟度阶梯；七类上下文失效模式。
- brevity bias（压缩摘要丢领域细节）／context collapse（迭代重写侵蚀细节）→ 结构化**增量**更新代替单体重写或追加。

### 2.3 compaction 治理三条路线

1. **选留**：LedgerGate 式加权事实／授权证据保留（C4）；Marginal-Utility Gating（B7）。
2. **结构**：SMASH 超图跨 checkpoint 回溯（C2）；HarnessKG 超图记忆（A6）；Glass-Box 图编辑（C3）。
3. **规则外化**：Cyrene 确定性规则外化＋溯源索引＋接地策略执行器（C1）——压缩不改写、只外化。

### 2.4 压缩后风险清单

- 规则／合规注意力下降（C1）；
- security-relevant context loss（C4）；
- 引用过时指令（C5）；
- 二次压缩的细节侵蚀（B2）。

### 2.5 harness 自进化与评测

- SEAMS 三阶段：原子分解 → 初始探针 → 作用域自适应自进化（A2）。
- harness 作评测对照变量（A3）；harness 记忆可跨模型迁移（A6）。

## §3 对 orz 的差距／启示

### 3.1 orz 已在位（六职责对标）

| 六职责 | orz 在役机制（source） |
|---|---|
| observation | env snapshot、temporal／rli、deps、journal（`orz-loop/src/env.rs`、`dep_graph.rs`、`failure_agg.rs`） |
| context | `context_manage`（compress／clear／recenter／map）、`compact.rs` 滑块 v8 投影、`era.rs` 时代折叠、`render_fold.rs` 黑板渲染折叠、`summary.rs` 五段模板摘要、`context_scale.rs` 注意力阶梯、`ruler.rs` tokenizer 单源 |
| control | `controller.rs`、`planning.rs`、`checkpoint.rs`（两个 pending round）、`orientation.rs`（7 轮 orientation） |
| action | `orz-tools`、`host_exec/tool_run.rs`、permission gate |
| state | `state.rs`（6 字段 ≤200 token）、`blackboard.rs` 分区、`.gsa/ledger/current.md` 台账 |
| verification | `orz-assurance`（journal sha 链、tool_envelope、counterexample）、`self_check` |

### 3.2 差距（按证据强度）

1. **压缩没有「规则／授权保真」槽**（C1 型）：`summary.rs` 五段固定槽＝目的／计划／变动文件路径／注意事项／后续衔接；**无**「硬约束／授权／禁令」槽，也**没有**压缩后规则保留的机械断言。文献里这是 2026 年 compaction 的头号失效面（Cyrene 1.0% 违规率、LedgerGate 24→8）。
2. **压缩决策缺「为什么删／留」的可解释面**（C3 型）：orz 折叠是投影层 marker＋可回放（强于多数文献）；但无「选留依据」的 policy 视图。
3. **跨会话经验记忆是空白**（B8／D2 型）：黑板是**会话作用域**（AUTH-BLACKBOARD-CONVERSATION-FOLD），会话归档即随档；无「经验／教训」跨会话复用层。0ds M1.5 的 decisions 台账设计（`context_manage` 九模式含 decision_read／decision_write／pin／drop）**尚未落码**（`recenter.rs` 注「active decisions 属 M1.5」）。
4. **无 harness 级对照评测面**（A3 型）：有 assurance 的机械审计与评测语料，但无把「harness 配置」当对照变量的评测。
5. **无 harness 自进化**（A2 型）：无自动 harness 调整；目前只能算观察项。
6. **上下文准入按阈值而非边际效用**（B7 型）：`context_scale.rs` 阶梯 192／224／256／288 → 320 → 500K（tokenizer 单源）已有；按「边际效用」的准入未做。

### 3.3 值得守住的方向（文献背书的既有设计）

- 「清零＝移出视野而非销毁」＋可回放（0cz／0da）与 Glass-Box／LedgerGate 的「可追溯」同向；
- 时代折叠（0dx）把「话题边界」外生为句法属性——比模型自觉的 compaction 更可预测，是 harness-designed boundary 的一个范例（A1 的 control 职责）；
- tokenizer 单源量尺（0dw）＋usage 对账——对应 B4 的「可度量」；
- journal sha 链＋机械审计——对应 D2 的 audit 横切。

## §4 候选改造（按收益／成本排序，**待用户裁决，不立条目**）

| 序 | 候选 | 借自 | 成本 | 判据（可机械核） |
|---|---|---|---|---|
| C1 | 压缩摘要加「约束／授权」固定槽＋压缩后机械断言（无则该槽显示「（无）」，同五段槽空态口径） | C1 Cyrene／C4 LedgerGate | 低（模板字段＋钉） | 压缩后摘要含该槽；样本压缩后约束保留率可数 |
| C2 | 压缩摘要允许把「规则／约束」清单带入（既有 16K whitelist 常驻先例；`summary.rs` 的 whitelist 机制在位） | C1／whitelist 先例 | 低 | whitelist 条目计数；压缩后仍在 |
| C3 | `context_manage(mode=recenter)` 接 decisions 台账（0ds M1.5 已设计） | B4 5C「Carry over」 | 中 | recenter ≤1K token 含 decisions active |
| C4 | 压缩选留 policy 视图（「为何保留／删去」） | C3 Glass-Box | 中 | `context_manage map` 增 policy 说明行 |
| C5 | harness 对照评测（同题两 harness 配置） | A3 MT-Marathon | 中高 | 可复算的两组读数 |
| C6 | 跨会话「经验／教训」记忆层 | B8／D2 | 高（涉黑板作用域设计） | 先设计稿 |

## §5 边界与未决

- 本批只读：未改任何源码／`.gsa`；不新立条目（未闭合计数 74 不变）。
- 证据边界：全部来自 arXiv API 摘要（abstract，未读全文正文）；D4／D5 仅 Google 元数据、arXiv 题名检索未命中——**引用需再核**。
- `web_search` 原生车道本轮不可用（`browser_unavailable` 回退 local_http），未使用出版商／会议侧证据。
- 未决：§4 的候选若用户拍板，可挂 `0ea` S5 或另立 `0eb`（届时 74 → 75）。
- 与 0ea 的关系：本批不改 0ea 任何阶段；C1／C2 与 0ea-S5「反馈优先」可并轨，不冲突。

## §6 台账 / 入口

- 本档：`docs/audits/408_HARNESS_CONTEXT_ENGINEERING_SURVEY_2026-12-29.md`
- `TODO.md`：计数行 74 不变（加本批要点）＋408 批行（入口）。
- `docs/BACKLOG_AND_PRIORITIES.md`：本批记录指针换 408；未闭合总数 74 不变。
- `CLI_PROJECT_INDEX.md`：索引头 v4.367 → v4.368（最近整理 2026-12-29，408 批）。
- 关联：0ea（SURVEY-BUGS-AND-FEEDBACK-FIRST）／0cz／0da／0dx／0dw／0ds M1.5；[`407 批档`](407_0EA_SURVEY_BUGS_AND_FEEDBACK_REGISTRATION_2026-12-29.md)（0ea 立项）／[`406 批档`](406_RELEASE_V0917_2026-11-21.md)。
