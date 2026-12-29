# 413 批：0ea S4 落码——B5 摩擦修复（F1 PowerShell notes＋Windows heredoc 纠正／F2 state_write 放宽＋回显／F3 轮询一次性提醒）（2026-12-30）

> 用户令：「请继续0ea S4吧。」范围＝0ea S4（[407 批档](407_0EA_SURVEY_BUGS_AND_FEEDBACK_REGISTRATION_2026-12-29.md) §3 F1/F2/F3／§5 S4）。**性质**：S4 落码批——计数 75 不变；零版本 bump 零重建零换装（S6 才换装）；不推送。子仓 orz `f8e95021`（8 文件 +451/−41：`bash/mod.rs`、`types/output.rs`、`orz-assurance/{event,tool_names}.rs`、`orz-host/lib.rs`、`orz-loop/{state,controller,agent_loop}.rs`）。

## §0 结论

1. **F1（Windows PowerShell 教学＋heredoc pre-dispatch 纠正）**：
   - `default_description_template_enabled` 补 `Windows PowerShell notes` 块（旧只在内部 auto-bg 模板）＋新「No POSIX heredoc」句（here-string／临时 `.py` 替代）；`default_description_template_internal_auto_bg` 同步补 heredoc 句。
   - 新 `posix_heredoc_delimiters`＋`windows_heredoc_correction`（bash/mod.rs）在 `BashTool::call` 验证段（`&` 检查后）做 **pre-dispatch 纠正**：PowerShell 5.1／pwsh／cmd 语义（非 `PosixBackground`）下命中 `<<WORD` heredoc 运算符 → `ToolError::invalid_arguments`（文案给 `@' ... '@ | python -` 或临时 `.py` 替代）；Git Bash／Unix（`PosixBackground`）不拦；引号内、`<<<` here-string、heredoc 体都不算。
2. **F2（`state_write` 放宽＋拒绝回显）**：
   - `STATE_MAX_TOKENS` 200 → **400**（仍 provider tokenizer 硬计）；新 `STATE_ITEM_MAX_COUNT = 5`（`open`/`constraints` 上限 3 → 5）。
   - 数组输入**不禁分号**（分号只作文本形态的条目分隔符——`split_items` 已按 `;`/`；` 切分；数组条目里的分号原样保留）。
   - `StateError::BudgetExceeded` 增 `breakdown: String`＋新 `StateSection::field_token_breakdown(total)`：超限拒绝文案回显 `goal / now / next / open / constraints / 表头` 各字段 token；`TooManyItems` 文案带「合并或删减」建议。
   - 文案同步：`state_write` 描述（≤5／≤400／各字段回显／数组分号）、schema `maxItems 5`＋`0-5 条`、`blackboard_write` 描述与 `state` 分区描述、controller 教学行、assurance 文档注释。
3. **F3（轮询一次性提醒，非阻断）**：
   - orz-tools 新 `running_task_ids(&ToolOutput) -> Vec<String>`（TaskOutput Result/MultiResult 里 `status == "running"`）＋`task_output_args_wait(&Value) -> bool`（`timeout_ms` 缺省/0＝非阻塞快照）。
   - orz-host 新 `poll_hint_emitted: AtomicBool`（每 run 至多一条，同 `commit_hint_emitted` 先例）＋`poll_hint_for_result`；`call_tool_inner` 在 Ok 结果头部槽位（与 `volume_hint`/`commit_hint` 同槽）挂一行 `[轮询提示] … 完成时系统会自动推送完成提醒（无需轮询）；想等可直接传 timeout_ms 阻塞等待。本提示每 run 至多一条，不阻断任何调用。` **不拦任何调用**（裁决③：不机械禁轮询）；阻塞等待臂（`timeout_ms>0`）已有 still-running 提示，不重复挂。
4. **读数**：orz-tools --lib **3070/0/6**（+5）；orz-loop --lib 串行 **995/0/4**（持平）；orz-host --lib 串行 **471/0/6**（470 → +1）；`cargo check` orz-bin／orz-tui／orz-codex／orz-assurance 绿；fmt／diff-check 净；clippy 改动行零命中；manifest 1508 条（8 文件变更重算）valid。

## §1 F1：PowerShell notes 进 enabled 模板＋Windows heredoc pre-dispatch 纠正

- **旧根因**：`Windows PowerShell notes:` 只在内部 auto-bg 模板（`default_description_template_internal_auto_bg`）；生产 enabled 模板（`hide_background_input:false` 走它）没有；课程会话 `run_terminal_cmd` 35 条 exit 1（`python - <<'EOF'` 在 PowerShell 报「重定向运算符后面缺少文件规范」；`python -c` 多行引号被割裂等）。
- **改**：
  - `default_description_template_enabled`：追加 `is_windows` 块（原 notes 原文）＋`No POSIX heredoc: <command> <<'EOF' ... EOF is bash-only and fails under PowerShell/cmd … Feed the script via a PowerShell here-string (@' ... '@ | python -) or write a temp .py file and run it (python file.py).`
  - `default_description_template_internal_auto_bg`：补同一 heredoc 句（旧 notes 的 heredoc 缺口）。
  - `posix_heredoc_delimiters(command)`：与 `contains_background_operator` 同套引号/转义/heredoc 体跳过；`<<<`（here-string）与引号内的 `<<` 不算；`<<-`（tabs）与 `<<'EOF'`/`<<"EOF"` 定界符都识别。
  - `windows_heredoc_correction(command, semantics)`：`AmpersandSemantics::PosixBackground`（Unix／Git Bash）→ None；PowerShellCore／WindowsPowerShell／CmdSeparator 且命中 heredoc → Some(文案)。
  - `BashTool::call`：`&` 检查之后、pkill 检查之前调用纠正——`ToolError::invalid_arguments`（pre-dispatch，命令不执行）。
- **语义边界**：Git Bash 是 POSIX shell（heredoc 合法）→ 不拦；`<<<` here-string、引号里、heredoc 体内的 `<<` 都不算；仅 Windows PowerShell/cmd 语义拒绝。

## §2 F2：state_write 预算／分号／open 上限放宽＋拒绝回显

- **旧根因**：`STATE_MAX_TOKENS=200` 硬帽（课程会话约 10 次被拒、Desktop 2–3 次）；`normalized_items` 禁 `;`/`；`（连数组输入也拒）；`open`/`constraints` 上限 3（真机常见 4 条被拒）；`BudgetExceeded` 只说总量不给字段占用。
- **改**（`orz-loop/src/state.rs`）：
  - `STATE_MAX_TOKENS: u64 = 400`；新 `STATE_ITEM_MAX_COUNT: usize = 5`。
  - `normalized_items`：删分号拒绝；上限用 `STATE_ITEM_MAX_COUNT`。
  - `BudgetExceeded { estimated, max, breakdown }`＋`StateSection::field_token_breakdown(total)`（`goal x / now x / … / 表头 x`，同一 provider tokenizer）；Display 文案带 `各字段占用：…`。
  - `TooManyItems` Display 加「请合并或删减到 {max} 条以内」。
  - 描述面：`state_write` 工具描述（≤5／≤400／per-field breakdown／数组分号）、`open`/`constraints` schema `maxItems: 5`＋`0-5 条`、`blackboard_write` 描述 `≤400 tokens`、`state` 分区描述 `≤400 token`、controller 教学行、`orz-assurance/tool_names.rs` 注释、`event.rs` 注释、`agent_loop` 测试帽断言用常量。
- **语义边界**：文本形态（`blackboard_write section=state` 文档、`state_write` 字符串形 `open`）照旧按 `;`/`；`/换行切分；只有 JSON 数组条目内的分号被原样保留。

## §3 F3：轮询一次性提醒（非阻断）

- **旧现场**：Desktop `RUN-892080ab-1` 模型用 `Start-Sleep` 等待循环（auto-bg → idle_killed：480s／300s 无输出），且反复 `get_task_output` 轮询；407 §3 F3。
- **改**：
  - `orz-tools::types::output`：`running_task_ids(&ToolOutput)`（Result／MultiResult 的 running 任务 id）、`task_output_args_wait(&Value)`（`timeout_ms` 缺省/0＝非阻塞快照）；`pub use xai_tool_types::{TaskOutputOutput, TaskOutputResult}`。
  - `orz-host::lib`：`OrzHost.poll_hint_emitted: AtomicBool`（每 run 至多一条）＋`poll_hint_for_result(output)`；`call_tool_inner` 在 `args` 移入调用前先取 `task_output_waits`，Ok 结果头部槽位（volume_hint／commit_hint 同槽）挂 `[轮询提示] …`。
  - 文案：`[轮询提示] 任务 <id> 仍在运行（非阻塞快照）。完成时系统会自动推送完成提醒（无需轮询）；想等可直接传 timeout_ms 阻塞等待。本提示每 run 至多一条，不阻断任何调用。`
- **边界**：**不阻断／不拒绝**任何轮询（裁决③）；阻塞等待臂（`timeout_ms>0`）不挂（工具侧已有 still-running 提示：`Use timeout_ms to wait for completion. You will be notified automatically when the task completes.`）；每 run 至多一条。

## §4 测试钉（本批）

| 钉 | 位置 | 断言 |
|---|---|---|
| `enabled_template_carries_windows_powershell_notes` | bash/mod.rs tests | enabled 模板 is_windows 渲染含 `Windows PowerShell notes`／`No POSIX heredoc`／here-string 示例；Unix 不渲染；auto-bg 模板含 heredoc 句 |
| `heredoc_delimiters_detected_only_outside_quotes_and_here_strings` | bash/mod.rs tests | `<<'EOF'`／`<<EOF`／`<<-EOF` 识别；引号内、`<<<`、heredoc 体不算 |
| `correction_only_for_non_posix_shells` | bash/mod.rs tests | PowerShellCore／WindowsPowerShell／CmdSeparator → Some（含 `<<EOF`／here-string／temp `.py` 文案）；PosixBackground → None；无 heredoc → None |
| `token_budget_uses_provider_tokenizer_and_rejects_cjk_overrun`（改） | state.rs tests | `STATE_MAX_TOKENS == 400`；超限拒；错误文案含 `各字段占用`＋六项（goal/now/next/open/constraints/表头） |
| `multiline_values_rejected_and_array_semicolons_allowed`（改名/改） | state.rs tests | 换行值仍拒；`open: ["a;b"]` 现在通过并原样保留；文本 `open: a;b` 仍按分号切 |
| `too_many_items_and_empty_item_rejected`（改） | state.rs tests | 4 条／5 条通过；6 条拒（含「合并或删减」）；空条目仍拒 |
| `running_task_ids_only_reports_running` | orz-tools output.rs tests | Result running → id；completed → 空；MultiResult 混合 → 只 running；Text → 空 |
| `task_output_args_wait_reads_timeout_ms` | orz-tools output.rs tests | 缺省／0 → false；30000 → true |
| `poll_hint_is_one_shot_per_run_for_running_task_polls` | orz-host lib.rs tests | completed 不挂；首条 running 挂 `[轮询提示]`（含任务 id／timeout_ms／无需轮询）；第二条 running 不再挂 |

## §5 读数与门禁

| 套件 | 读数 | 备注 |
|---|---|---|
| orz-tools --lib | **3070/0/6** | +5 新钉 |
| orz-loop --lib（串行，RUST_MIN_STACK=33554432） | **995/0/4** | 持平（state 三钉改写） |
| orz-host --lib（串行） | **471/0/6** | 470 → +1 |
| cargo check orz-bin／orz-tui／orz-codex／orz-assurance | 绿 | 下游消费面 |
| cargo fmt --all -- --check | 净 | |
| `git -C orz diff --check` | 净 | |
| clippy（orz-loop／orz-host／orz-tools lib test） | 既有基线类 | 改动行零命中（host 3 条命中为既有测试行 3140/3172/3203） |
| manifest | 1508 条；8 文件变更 | `--check` valid（orz 提交后重算） |
| 仓库门禁 `check_repository.py` | 59 errors＝全 ledger-slimming 既有类 | 触碰行零命中；批档入库 git add 后断链清零 |

## §6 边界与不做

- S5–S7 不动；零 bump 零重建零换装（S6 窗口）；不推送。
- 不改 ADR-0010 既有裁决；不引入新模型工具；不重写用户数据。
- F1 只做描述＋pre-dispatch 纠正（不自动改写成 here-string）；F3 只挂一次性软提示（不拦轮询、不检测 Start-Sleep 循环）。

## §7 入口

- 立项：[407 批档](407_0EA_SURVEY_BUGS_AND_FEEDBACK_REGISTRATION_2026-12-29.md)（§3 F1/F2/F3、§5 S4）
- 前批：[410 批档](410_0EA_S1_IDLE_WAKE_LOCALSET_AND_BG_TIMEOUT_2026-12-29.md)（S1）／[411 批档](411_0EA_S2_BTW_USER_NOTICE_RECEIPTS_2026-12-29.md)（S2）／[412 批档](412_0EA_S3_SWEEP_SCOPE_AND_CLOSE_ARCHIVE_CLEANUP_2026-12-29.md)（S3）
- 设计差量：[`ORZ_AGENT_OS_ARCHITECTURE_V1_2026-10-27.md`](../ORZ_AGENT_OS_ARCHITECTURE_V1_2026-10-27.md) §4.1 注／[`STATE_RECENTER_AND_SYSTEM_LAYER_DESIGN_2026-10-27.md`](../STATE_RECENTER_AND_SYSTEM_LAYER_DESIGN_2026-10-27.md) §3.2 注
- 代码：`orz/crates/codegen/orz-tools/src/implementations/grok_build/bash/mod.rs`、`orz/crates/codegen/orz-tools/src/types/output.rs`、`orz/crates/orz-loop/src/{state,controller,agent_loop}.rs`、`orz/crates/orz-host/src/lib.rs`、`orz/crates/orz-assurance/src/{tool_names,journal/event}.rs`
