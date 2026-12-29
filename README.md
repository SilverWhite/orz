**[中文](README.md) ｜ [English](docs/en/README.en.md)**

## 快速开始

### 前提

- Windows x86_64 或 Linux x86_64；
- DeepSeek API Key。

（注：目前 Linux 仅提供构建产物，未做专门体验适配与优化；其他厂商模型与api暂时未适配）

发布包包含三个程序：`orz`（主程序）、`orz-signer`（安全签发器）、`orz-acaf-provision`（一次性初始化工具），需要放在同一目录。Web 工作台（0.6.13 起）的静态前端内嵌在 `orz` 二进制内，`orz web` 只监听回环地址、需启动时打印的令牌访问。

## 配置方式

请按下表配置 Windows 环境与 Linux 环境：

| 步骤 | Windows（PowerShell） | Linux（sh） |
|---|---|---|
| 1. 解压 | 把 `orz.exe`、`orz-signer.exe`、`orz-acaf-provision.exe` 放入同一目录（例如 `C:\orz`）。 | `mkdir -p ~/orz && cd ~/orz`<br>`tar -xzf orz-0.9.18-linux-x86_64.tar.gz`<br>`chmod +x orz orz-signer orz-acaf-provision` |
| 2. 配置 API Key | 存入 Windows 凭据管理器（Generic，目标名 `orz-deepseek/agent`；一次即可）：<br>`cmdkey /generic:orz-deepseek/agent /user:agent /pass:你的DeepSeek_API_Key` | 用环境变量（Windows 凭据管理器通道的显式例外）：<br>`export ORZ_DEEPSEEK_API_KEY=你的DeepSeek_API_Key` |
| 3. 初始化安全签发（一次性） | `.\orz-acaf-provision.exe "$env:USERPROFILE\.orz-acaf\keystore" "$env:USERPROFILE\.orz-acaf\signer-manifest.json"`<br><br>ACAF 默认 fail-closed，未配置会拒绝启动 run（进程可用、run 拒绝执行）。 | `./orz-acaf-provision "$HOME/.orz-acaf/keystore" "$HOME/.orz-acaf/signer-manifest.json"` |
| 4. 设置启动环境 | `$env:ORZ_ACAF_KEYSTORE = "$env:USERPROFILE\.orz-acaf\keystore"`<br>`$env:ORZ_ACAF_MANIFEST = "$env:USERPROFILE\.orz-acaf\signer-manifest.json"`<br>`$env:ORZ_ACAF_BINARY = "C:\orz\orz-signer.exe"` | `export ORZ_ACAF_KEYSTORE="$HOME/.orz-acaf/keystore"`<br>`export ORZ_ACAF_MANIFEST="$HOME/.orz-acaf/signer-manifest.json"`<br>`export ORZ_ACAF_BINARY="$HOME/orz/orz-signer"` |
| 5. 运行 | `.\orz.exe`（交互 TUI）<br>`.\orz.exe -p "你的任务" --real`（无头模式）<br>`.\orz.exe web`（Web 工作台，打印本地带令牌地址） | `./orz`（交互 TUI）<br>`./orz -p "你的任务" --real`（无头模式）<br>`./orz web`（Web 工作台，打印本地带令牌地址） |

发布包说明与完整性校验见 GitHub Release（最新 [v0.9.18](https://github.com/SilverWhite/orz/releases/tag/v0.9.18)，双平台包＋`SHA256SUMS`；历史版本注意：0.9.12 与 0.9.14-6 的 tag 均带再发行后缀 `-1`——首发行 tag `v0.9.12` 因 immutable release 删除后 tag 名被保留而不可复用，见 [346 档](docs/audits/346_CARRIER_REBUILD_AND_RELEASE_V0912_2026-10-24.md)）；0.1.0–0.5.1 试用包入口在 [`releases/`](releases/)。

### 常用入口

| 场景 | 命令 |
|---|---|
| 交互 TUI | `orz` |
| Web 工作台（本地回环，启动时打印带令牌地址） | `orz web` |
| 无头执行 | `orz -p "<任务>" --real` |
| 计划模式（先记录计划再执行） | `orz --plan -p "<任务>" --real` |
| ACP stdio server | `orz --stdio` |
| 只读回放 journal | `orz --replay <events.jsonl>` |
| 离线试跑（无需凭据） | `orz --fake-provider -p "hello"` |
| 联网检索开关 | 默认开启；关闭用 `ORZ_RETRIEVAL_ENABLED=0`（`--retrieval-enabled` 保留为兼容显式开；旧 `--retrieval-mode` 已废弃，仅兼容解析） |

联网检索默认开启（286 起缺省开，ADR-0010 §14.85）；确定性离线/对照场景请用 `ORZ_RETRIEVAL_ENABLED=0` 显式关（legacy `--retrieval-mode off` 兼容）。启用后由外部检索子代理执行：本地浏览器通道优先（引擎 SERP，Google 主序、Bing 回退），浏览器不可用时由模型自主改走原生 web 检索通道，启动结果与换道在事件链留痕（`browser_launch_result`）。

无头与批量场景的权限开关：

- `--allow-write`：允许修改本地文件；Bash 与网络仍默认拒绝。
- `--allow-shell` / `--allow-network`：打开评测/批量场景的 shell 与网络轴；必须与 `--allow-write` 同用，否则报错退出。
- `--max-wallclock <秒>`：整轮墙钟上限；超时以 `run_invalidated` 终态结束，不做进程级硬杀。

常用调优环境变量：`ORZ_STALL_TIMEOUT`（卡住看门狗，默认 360 秒）、`ORZ_TOOL_TIMEOUT_SECS`（单工具超时，默认 300 秒）。`ORZ_ACAF_FAIL_CLOSED=0` 可临时关闭安全层，但不推荐用于正式工作。

## 框架介绍

orz 为**本地优先**、**保障优先**、**直接进入真机而非沙箱环境**的终端 AI 编程 Agent/harness，制作全程使用 AI coding。

其中，控制面、Agent loop 与保障体系为自研内容，除此之外，框架内直接复用了部分 [`grok-build`](https://github.com/xai-org/grok-build) 中已成熟的工具与工作区组件，参考了 [`codex`](https://github.com/openai/codex) 的代码设计语言，同时使用并借鉴了其命令审查部分。执行侧服务调用形态大量借鉴了 [`Home Assistant`](https://github.com/home-assistant)（`domain.service + target + data`），消息撤回和中途补充直接借鉴了 Claude Code 当前公开的设计与实现( https://github.com/claude )。除以上之外少量参考了 [`deepseek-harness`](https://github.com/deepseek-ai/deepseek-harness) 与其他成熟产品。Web 工作台的 UI 风格与形态取自本仓三份 UI 设计稿，外观实现直接照搬旧时代桌面主题 [`98.css`](https://github.com/jdan/98.css) 与 [`XP.css`](https://github.com/botoxparty/XP.css)；Markdown 渲染实现照搬 [`marked`](https://github.com/markedjs/marked)。

针对科研/研究/多纪律性任务与内容，借鉴并使用[`SlopCode Bench`](https://github.com/SprocketLab/slop-code-bench) 的检查点重置形态来处理 DeepSeek V4.1 Flash 1017 在连续会话中存在的明显质量劣化问题。

整体架构可主要分为两大块两小块。
两大块为**Agent 层**与**机械层**，两小块为作为核心面板的**黑板**和外挂的**时间与动作域判断组件**。

### Agent 层

- **主 Agent**：唯一任务推进者。系统提示近零，面对生产装配的固定 12 工具面——8 个保留工具 `read_file`/`grep`/`search_replace`/`run_terminal_cmd`/`web_search`/`web_fetch`/`get_task_output`/`kill_task`，加 `blackboard_read`、`blackboard_write`（向黑板计划/笔记/发现区写入，单条 ≤8K）、`context_manage`（单工具带 mode：压缩/清零/一键清理）与 `self_check`；`context_compress` 已退役（0cz 方案 A，压缩通道由 `context_manage mode=compress` 承继）。默认检索门开启时 `web_fetch` 按单入口投影退出主面（主面可见 11），检索显式关闭时 12 全见；计数以 `orz-loop/src/controller.rs` 生产装配为准（`orz-host/src/tools.rs` 保留面 8 + controller 增量）。默认模型注册为 DeepSeek v4 flash（thinking 默认 max）（因当前 DeepSeek 会自动路由至deepseek v4.1 flash，所以暂时没有变动接口名）。任务以 `[RUN_END]` 终态声明结束（有本 run 执行事实时；无声明最多 2 次机械提示后 fail-open）；终答前可主动调用 `self_check` 做三问反例自查（PULL，不再自动注入门）；`submit` 已从模型工具面退役，交付状态由 Web/TUI 按需展示。
- **外部检索子代理**：联网检索经外部检索子代理执行；检索启用门默认开——显式关闭即整族关闭（`ORZ_RETRIEVAL_ENABLED=0`），主面 `web_search` 保持单一派发入口、执行体在子代理（全局并发 1）。启用后子代理工具面恒注册本地浏览器与原生 web 双族检索工具（带车道名与推荐序的静态标注，本地浏览器优先），换道由模型自主选择：本地浏览器通道走引擎 SERP（Google 主序、Bing 回退、DDG 兜底；人化输入延迟＝逐字符键入 + 提交前停顿 + Enter，对模型不可见），HTTP 分段道为自建引擎链（缺省直连 `360search,baidu`，代理链加 `duckduckgo`；TLS/HTTP2 指纹伪装，结果质量判断交检索子代理）。浏览器启动可用性以事实事件（`browser_launch_result`）在事件链留痕。内部检索 lane 保留设计，触发工具当前封存。
- **会话与计划**：TUI 不跨进程恢复——交互会话面只做只读回看/`--replay`（`input.rs` 明确 never resumes）；ACP/Web 提供 `session/load` 附着既有侧车会话：取 `.gsa/sessions/<session_id>.lease` 跨进程 OS 锁（同会话第二进程 fail-closed）、要求绝对且可 canonicalize 的 cwd、交互式 `session/new`、`session/load` 与 codex app-server 入口均不触发 0cy 收卷（启动侧孤儿扫描缺省关，仅 `ORZ_GSA_HYGIENE=1` 显式开启且只收无主孤儿足迹；归档只走用户显式动作），并按 ACP v1 经 `session/update` 回放用户/助手历史（工具/系统消息不回放；文本上下文、黑板、LIF 侧车按侧车恢复；补充队列随子进程存活、不跨进程持久化）。Web 桥对 `orz --stdio` 子进程做**会话保活**：WS 断开只是 detach，子进程默认保活 1800 秒（`ORZ_WEB_KEEPALIVE_SECS` 可配，`0` 恢复旧的断线即回收），重开页面/重连经 `_orz/bridge_attached` 前置帧绑定仍在跑的会话并补发断线期间输出；超过保活窗口或桥进程退出才回收——此时排队补充与后台任务不恢复。`0dk` S2 已落码（332）：`_orz/session_close`（先 cancel、10s 上限、超时 busy 不半关、幂等）、`_orz/session_state` 通知、会话表默认上限 32（`ORZ_SESSION_CAP`，LRU 只驱逐无在途 run）、删除写 `.deleted` 墓碑且 prompt 不再复活；Web 工具栏提供「关闭会话」。仍未做：跨进程恢复与排队补充/后台任务的跨进程持久化。一次性 `-p` 不开启跨调用恢复，但同样落会话持久化，并按里程碑增量归档到 `.gsa/archives/`。`--plan` 提供机械计划状态机工作流，生产路径中 plan_first 休眠。

### 机械层

- **结构**：机械层承载全部机制、门禁与守卫；其执行侧可进一步拆解为**半助理层**（命令运行、写执行与检索派发，返回有界结构化结果）与**静默机械审查层**（运行中只记录审查事实、终答前给出事实报告，不给建议）。
- **执行**：模型直接提议工具调用，机械层按注册表路由 → 目标/契约校验 → 执行 → 验证逐层处理。命令、文件写入与联网访问（`web_fetch`/`browser_read`）先过权限与 ACAF 票据门，`web_search` 无 URL 目标不走票据；文件读写带内容锚点核证；去自身硬超时，长前台命令超阈（默认 180s）自动后台化并维持输出/CPU 活跃兜底（idle-kill）；失败由半助理层自动记录（进程/文件/环境实体登记），返回结构化错误信封（step/code/message/trace_id）。
- **安全**：指令来源门（IPG）、权限桥、ACAF（`orz-signer` 独立进程签发一次性票据，未配置即 fail-closed）、凭据目标注册与脱敏、URL 门禁与来源加权、检索候选计数。权限默认 **yolo 自动放行**（写／命令／网络默认批准、不逐次弹窗；`--yolo`／`--no-yolo` 启动旗与 `ORZ_YOLO` env 为显式用户开关，`--no-yolo` 得逐次确认 confirm-first；`ORZ_ALLOW_WRITE` 等三键切入 Benchmark 轴，`-p`/`--plan` 与 `orz web` 启动即打印 `[permission] mode=…` 并注明来源；§14.91 姿态，0.9.13 载体起在役）；**交互审批面已实现并接线**——TUI 审批对话框经 ACP 网关弹出（允许一次／取消，300 秒无应答即 fail-closed 拒绝），Codex app-server 面走 `approval/request`→`approval/response` 通道，浏览器 download／script 属强制审批类、yolo 下同样逐次人工批准；把普通写改为逐次审批属已登记的可选扩展。安全边界＝机械层门禁＋写入管控＋journal 审计（2026-10-02 按实现实况更正旧口径）。
- **写入管控**：写面保底（防扬盘级不可逆毁灭），工具面只拒**宿主状态两族窄目标**——`.gsa` 会话卷（含其祖先目录本体）与 ACAF 密钥库根／签名器清单（含 keystore／manifest 祖先链）；`run_terminal_cmd` 命令面按封闭枚举五条规则审查——根级递归删除（319 起含工作区根／祖先／无约束通配／`find -delete`／`xargs rm`／`cd` 受护目录后 `rm -rf *`）、块设备与卷毁写（`/dev/null` 豁免）、引导固件与安全机制翻转、注册表蜂巢删除、宿主状态写（`.gsa`／keystore／manifest 及其祖先链）。维护子命令（`orz archive`／`unarchive`／`delete-session`／`trust`／`rollback restore`）已有桥注入的 `ORZ_MAINTENANCE_TICKET` 令牌门（缺失/过短 exit 2）＋命令面 block（319；TTY 双保险未落，余项见 0dl）。提权（`elevation`）与其余破坏形态＝`[写入管控·提示]` 留痕不阻断。一般性写动作（装 `/usr`、编辑 `/etc`、`>/dev/null`、删过期补丁）放行，交回审批组件。此部分定位为**宿主机灾难保底**（保证／阻力／审计三档措辞），非绝对保证；不做可写根 allowlist。已知绕过面见下方「真机安全设计」第 3 条与「已知边界」。设计稿：[`docs/WRITE_CONTROL_BACKSTOP_REVISION_DESIGN_2026-09-29.md`](docs/WRITE_CONTROL_BACKSTOP_REVISION_DESIGN_2026-09-29.md)，对外口径见 [`orz/SECURITY.md`](orz/SECURITY.md)。
- **审计、状态、上下文**：每次运行写入 hash-chained 事件 journal（事件 schema v0.2）并经 verifier 交叉校验；机械审计事实报告、会话黑板单包归档；上下文由机械滑窗与模型共同承接，而模型面是自控注意力窗口（主滑块＋主滑块以外的分块指针，分块内容不流出模型面），机械按阶梯收窄模型面（软提醒 → 320K 硬打断 → 500K 必定压缩，两轮压缩窗口仍不产出才机械截断兜底），语义压缩经压缩窗口由模型产出结构化摘要（可经 `context_manage mode=compress` 知情发起）；压缩不覆盖本地面，全量留档、按块回放；ACP/Web 可按侧车附着恢复（历史经 `session/update` 回放；刷新/短时断线由桥保活重连，桥进程退出或超过保活窗口后后台任务/队列不恢复，0dk 待补），TUI 只读回看；journal 可 `--replay` 只读回放。
- **生成期守卫与轮预算**：复读检测（滚动哈希 + 3-gram 兜底）、空响应重试链、stall 看门狗（`ORZ_STALL_TIMEOUT`，默认 360 秒无活动即收尾）与整轮墙钟上限；轮预算默认无限制（`MAX_TOOL_ROUNDS=0`，撤除默认 120 轮硬限）；问询均为软门、不禁工具：首轮动作批次结束后一次性注入开局三问（方向自校验），此后每满 50 轮触发一次简短中立三问，询问动作目标与进度。

### 黑板

黑板是主 Agent 与机械层共用的单会话状态面板：分区保存计划、执行动作、实体（文件/进程/环境）、会话与门禁记录。主 Agent 通过 `blackboard_read` 按需读取（PULL），不常驻提示词；模型可经 `blackboard_write` 向计划/笔记区写入（单条 ≤8K），盖章、发放与归档仍由机械层完成；黑板为单会话作用域，写时按 `(domain, round)` 盖章；`blackboard_read` 按需进行域与轮数的折叠渲染（render fold），响应头携带黑板水位（【x.xM/10M】）与「滑块外可压缩 N 块」读数；会话归档包（`.gsa/archives/<session8>.json.gz`）由用户显式动作（web 归档键／`orz archive`）或显式卫生收卷发起；0ea S3 起会话关闭与新会话起点不再自动归档，无头 run 仍按里程碑增量归档（0dd：交互车道 run 结束不自动归档）。

### 时间与动作域判断组件

机械层维护本会话的时间性参考系（LIF）：持续计算时间、进度、错误率与“是否卡住”等特征（T̂、u_prog/u_err/u_stuck），按动作特征来做粗粒度的域区分并记录域切换（spike，随会话侧车存档）。计算与触发全在机械层完成、模型无感；模型需要时经 `blackboard_read` 的时间查询面（now/recent/history/feature）按需读取。RLI 提醒（fire）不是“只内部留痕”：触发当刻以「RLI提醒: …」附注随当批工具回传直投模型面，并逐条落 `mechanical_audit_update{kind:"rli_notice"}` journal 行；连续特征读数不常驻注入，仍按需 PULL。长任务的时间感知由框架记账＋触发式附注共同承担。

### 载体与组件

- 入口：`orz` 一个程序承载 TUI、`-p` 无头、`--plan`、`--stdio`（ACP）与 `--replay`；`orz-signer`/`orz-acaf-provision` 只用于安全层初始化（见上方配置）。
- Rust 生产 workspace（`orz/`）：`orz-loop`（Agent loop、黑板与守卫）、`orz-host`（工具执行、权限桥、凭据、本地浏览器）、`orz-assurance`（journal、事件、ACAF、verifier）、`orz-bin`（CLI 入口）、`orz-tui`（终端工作台）、`orz-web`（Web 工作台：回环桥＋内嵌静态前端，`orz web` 入口）。
- 支撑体系：`assurance/` 为 Python reference/conformance 参考；`runtime/` 为事件 Schema；`protocol/` 为结构化操作协议草案。

一次运行的路径大致是：入口 → 会话与 journal 初始化 → 主 Agent 轮次（近零提示 + 固定 12 工具面）→ 工具直接调用执行 → 机械层权限/票据门 → 执行与检索 → 结果与事件回流 → `[RUN_END]` 终态声明 → journal 收尾。之后可以 `--replay` 回放，或经 ACP/Web 附着会话复查（TUI 只读回看）。

机制的完整状态、稳定 ID 与深入入口见下方「开发者入口」；设计见 [`ADR-0010`](adr/ADR-0010-fusion-runtime-and-agent-architecture.md)，当前投影在 [`architecture/current/README.md`](architecture/current/README.md)。

### 真机安全设计

orz 直接运行在真机上是设计选择。

（注：狗粮轮中存在大量未补全写入面时的长且杂的任务轮作为风险测试，详情请查看仓库中狗粮轮相关内容。如无法接受，也可直接将整个 orz 放置进沙箱环境中）

模型与宿主之间默认没有沙箱，也**刻意不做可写根 allowlist**：可写面就是整个真实环境。因此安全不来自隔离，而来自**分层机械门禁＋全程审计**，措辞按「保证／阻力／审计」三档使用，绝非绝对安全。四层叠加：

1. **来源可信——ACAF**：每个跨越信任边界的动作都携带一枚由独立签发进程出具的一次性 HMAC 票据，密钥不进 Agent 进程；票据对模型不可见、绑定解析后的真实目标（TOCTOU 核证）、原子消费并全程留痕。在役载体默认 fail-closed：未配置即拒绝启动 run。→ 设计见 [`ACAF 设计档`](docs/AUTHENTICATED_CONTROL_AND_ACTION_FABRIC_DESIGN_2026-08-09.md)。
2. **策略——权限桥与审批组件**：无头与批量场景按轴开关（`--allow-write`、`--allow-shell`／`--allow-network`）；普通写／命令／网络默认 **yolo 自动放行、不逐次弹窗**（`--yolo`／`--no-yolo` 启动旗与 `ORZ_YOLO` env 为用户显式开关——§14.91，0.9.13 载体起在役），而**交互审批面已实现并接线**——TUI 审批对话框（允许一次／取消，300 秒无应答即拒，走 ACP 网关；Codex app-server 面走 `approval/request` 通道），浏览器 download／script 属强制审批类、yolo 下也逐次人工批准；把普通写改为逐次审批属已登记的可选扩展。
3. **灾难写保底——写入管控**：封闭枚举恰好五条拦截规则，只接住不可逆的毁灭形态——根级递归删除、裸设备／卷毁写、引导固件与安全机制翻转、注册表蜂巢删除、宿主状态写（`.gsa` 会话卷与其祖先目录、ACAF 密钥库根／签名器清单及其祖先链）。319 修复批把规则 1 扩到工作区根／祖先／无约束通配／`find -delete`／`xargs rm`／`cd` 受护目录后 `rm -rf *`，并新增维护子命令命令面 block（最终以 319 报告为准；余项 0dl）。一般写动作照常放行、归审批组件。三道实施面＝工具面、命令词法审查、Linux Landlock 内核守卫（仅子进程写面；内核 <5.13 或不可用时 fail-open 跳过）。→ 设计见 [`写控设计档`](docs/WRITE_CONTROL_BACKSTOP_REVISION_DESIGN_2026-09-29.md)，对外口径见 [`orz/SECURITY.md`](orz/SECURITY.md)。
4. **审计与恢复**：hash-chained journal（事件 schema v0.2）加 verifier 交叉校验、只读 `--replay`、编辑面回退窗口（`orz rollback list`／`orz rollback restore` 撤销 CLI）、载体完整性自检。

已知边界：不防已失陷的签发器、同用户恶意进程、内核级失陷与恶意模型服务；票据证明来源与授权，不证明命令明智；命令审查是尽力而为的词法匹配——变量拼接、别名、脚本内命令、`.NET`/解释器直调、编码混淆、Windows 短名／junction／UNC 未存在面仍不保证覆盖；维护 CLI 已有桥注入的 `ORZ_MAINTENANCE_TICKET` 令牌门＋命令面 block，TTY 确认未落（0dl 余项）；`.gsa` shell 读面为读全开放口径。真机默认无沙箱；权限缺省全自动审批（ADR-0010 §14.91 用户令 2026-10-25：日常与跑分姿态完全一致、全部能力缺省开启；`--no-yolo`／`ORZ_YOLO=0` 为唯一的 confirm-first 通路）——这是明确接受的高风险便利姿态，不应把 ACAF 票据描述为提示词注入后的独立意图授权；处理不可信网页、仓库或任务时应显式使用 `--no-yolo`，或把整套程序置于外部沙箱。该默认值按用户裁决保留，自 0.9.13 载体起在役（0.9.12 及更早为双轨过渡缺省或同态）。

## 0.9.18 更新（2026-12-30）

- **0ea 五问题修复（S1–S4）**：① 闲置唤醒崩溃修复——后台完成唤醒 run 改在 LocalSet 内创建（`spawn_local`），唤醒开火不再 panic（B3）；② 后台命令墙钟——`is_background: true` 不注入 600 秒默认超时（B4；省略 timeout 即无上限，显式 timeout 原样）；③ `/btw` 端到端生效——同代补充真正送达模型，`user_notice` 经 ACP `_meta` 透传并在 Web／TUI 可见，空闲态 slash 命令落新 journal 事件 `slash_command_received`（B2）；④ 会话卫生收窄——启动侧收卷缺省关（仅 `ORZ_GSA_HYGIENE=1` 显式开、只收无主孤儿），`session/new` 与关闭会话不再自动归档，显式归档不变（B1）；⑤ 摩擦修复——启用模板补 PowerShell 提示＋Windows heredoc pre-dispatch 纠正，`state_write` 预算 200→400 token（open／constraints ≤5）并回显各字段 token，非阻塞取件一次性 `[轮询提示]`（B5）。
- **反馈优先信息回流（S5-2）**：reminder 通道补 `result_delivered` 交付账（复用 B1／direct，不加枚举位）；auto-bg 结果带 `Task: <id>` 行＋同源取件 hint；`get_task_output` 承诺句单源——不轮询也有合理反馈，不机械禁轮询（B6）。
- **审查处置（416／417）**：state-write 事件 payload schema `estimated_tokens.maximum` 200→400 同步；reminder 交付槽改 per-call 键控（并行读批不串位）；`field_token_breakdown` 表头改为直接计数。
- 其余为自 0.9.17 以来的累计内部修复与审查处置（406–417 批，完整流水见 [`docs/audits/`](docs/audits/)）。本版为 Windows／Linux musl 双平台同源出件。

## 开发者入口

- 全项目路由、状态与稳定 ID：[`CLI_PROJECT_INDEX.md`](CLI_PROJECT_INDEX.md)
- 当前设计权威：[`ADR-0010`](adr/ADR-0010-fusion-runtime-and-agent-architecture.md)
- 当前架构投影：[`architecture/current/README.md`](architecture/current/README.md)
- 统一待办：[`docs/BACKLOG_AND_PRIORITIES.md`](docs/BACKLOG_AND_PRIORITIES.md) / [`TODO.md`](TODO.md)
- 实施审计：[`docs/audits/`](docs/audits/)
- Python reference/conformance：[`assurance/README.md`](assurance/README.md)
- 历史 README 快照：[`存档/readme/README.md`](存档/readme/README.md)

> [!IMPORTANT]
> 构建前置：`orz-tools-api` 的 build script 需要 `protoc`。仓库自带的 `orz/bin/protoc.exe`
> 是**未入库**的本地依赖（被 `.gitignore` 排除，干净克隆中不存在）——先设
> `PROTOC=<路径>/orz/bin/protoc.exe`（或安装 `protobuf-compiler`），否则依赖编译约 20 分钟后
> 才在 build script 处失败。

### 当前状态

- **设计**：ADR-0010 是唯一自然语言设计权威，`accepted / evolving`（演进变动见 ADR-0010 §14.79）。
- **实现**：Rust production workspace 可运行，当前整体 `partial`；自然语言语义以 ADR-0010 为准，代码与可复现测试记录实现事实，索引和审计只负责路由、状态与证据边界；未闭合差距集中登记在 [`CLI_PROJECT_INDEX.md` §3.1](CLI_PROJECT_INDEX.md#31-已登记实现差距)，不在本 README 展开。
- **发布**：0.1.0–0.5.1 试用发布包入口在 [`releases/`](releases/)；0.5.4 起双平台安装包发布于 [GitHub Releases](https://github.com/SilverWhite/orz/releases)；当前未提供 macOS 原生包。
- 测试全绿或单次跑分不构成架构符合性结论；符合性结论必须同时给出 ADR 语义、当前源码/测试事实与带边界的审计证据，三者冲突时登记为 gap，不允许由索引或审计反向改写设计。

## License

Apache License 2.0。见 [`LICENSE`](LICENSE) 与 [`NOTICE`](NOTICE)。

第三方与 vendored 件的许可与来源另见：[`orz/THIRD-PARTY-NOTICES`](orz/THIRD-PARTY-NOTICES)（crate 依赖、vendored 源码移植，以及 Web 工作台内嵌静态件 98.css／XP.css／marked 与 Pixelated MS Sans Serif 字体）、[`组件册`](upstream/fusion-component-register-v0.1.yaml)、以及内嵌前端资产的逐件摘要 [`vendor/MANIFEST.sha256.txt`](orz/crates/orz-web/assets/vendor/MANIFEST.sha256.txt)。
