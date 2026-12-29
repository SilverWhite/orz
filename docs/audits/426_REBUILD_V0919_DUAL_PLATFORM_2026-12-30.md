# 426 批：0.9.19 双平台载体重建出件（不换装、未推送未发行）（2026-12-30）

> **用户令**：「请进行重建吧」。沿 405 重建规程＋418 重建批先例（出件＋安装包＋本地核证＋台账）。载体源＝orz **`006313dd`**（425 `e4de4fba`＋版本 bump 恰两行 0.9.18→0.9.19；0eb S2＋425 审查处置在体）。**不换装**（装机位保持 0.9.18）；**未推送、未建 tag／Release**。计数 74 不变。

## §0 结论

双平台 0.9.19 载体重建出件完成：

| 资产 | 字节 | SHA-256 |
|---|---:|---|
| `orz-0.9.19-windows-x86_64.zip` | 31,573,241 | `e18f5485193576a62ea77d759744b4e7741fa40def52c62ede02f03fb370310f` |
| `orz-0.9.19-linux-x86_64.tar.gz` | 34,243,899 | `32ee094d6080672f56d1d858fc7165a978dc43ce2f7e423055b67a7c713b49c5` |
| `SHA256SUMS` | 193 | （随批生成，显式 LF） |

暂存：`D:\tb-eval\rel-426-stage\`（`pkg-win`／`pkg-lin`／两包／顶层 `SHA256SUMS`／`release-notes.md`）；Windows 原件 `D:\tb-eval\orz-windows-0.9.19\`；Linux 原件 `D:\tb-eval\orz-linux\`；解包核证在 `D:\tb-eval\rel-426-verify\`。

## §1 版本 bump

`0.9.18` → `0.9.19`：orz **`006313dd`** 恰两行（`crates/orz-bin/Cargo.toml`＋`Cargo.lock`；`env!("CARGO_PKG_VERSION")` 单源扇出同 400/405/418 口径）。源内含 0eb S2（423，`238a3065`）＋425 审查处置（`e4de4fba`）——**0eb 全部已落码改动自此进载体**。

## §2 Windows 构建（exit 0）

`vcvars64`（`B:\VS\BuildTools`）＋`cargo build -p orz-bin --release -j 2`（`D:\tb-eval\buildlogs\win_0.9.19_build.cmd`／`win_0.9.19_build.log`）：**3m49s exit 0**（级联重编 orz-loop／host／tui／bin）。

出件暂存 `D:\tb-eval\orz-windows-0.9.19\`（三件＋carrier-manifest 0.9.19，3 entries）：

- `orz.exe` 68,618,240 B `f9fd5ff3ea39714f1fd790a8b5fda7d88118559a03106e3033e7cb216fadc823`
- `orz-signer.exe` 6,740,480 B `660c5497872ec0c27ecbdbf9fae4043891d722ab7ba8aa68f8164e73f239f0bc`
- `orz-acaf-provision.exe` 6,644,736 B `51e3cb00b329092ae334f0d45d53ead7355affc9e161721b3939a05a427b34b8`
- 版本串：`--version`＝`orz 0.9.19 (windows/x86_64/release)`；`--build-info`＝`version=0.9.19 os=windows arch=x86_64 profile=release`。

**不换装**：未停栈、未备份、未复制装机位、未跑 ACAF 重 provision／doctor——装机位 `%LOCALAPPDATA%\orz\bin` 保持 0.9.18（419）。

## §3 Linux 构建（exit 0）

- Docker Desktop 拉起：开跑前 `com.docker.service` Stopped；经 **WMI `Win32_Process.Create`** 拉起 `Docker Desktop.exe`（`Start-Process` 起的进程会随工具调用 Job Object 回收、daemon 起后即灭——本批实测）；server 29.6.2；镜像 `rust:1.97-slim`／`alpine:3.20` 在位；宿主 Clash 7890 在听。
- 构建调用（ORZ-BUILD-MOUNT-001 四挂载，`orz/build_orz_aliyun_trixie.sh` 原样）：`docker run --rm -v D:\CLI:/orz -v D:\tb-eval\orz-linux:/orz/out -v D:\tb-eval\orz-linux-target:/orz/target -v D:\tb-eval\orz-linux-cargo:/orz/cargo -e CARGO_HOME=/orz/cargo -e CARGO_TARGET_DIR=/orz/target -w /orz/orz rust:1.97-slim sh /orz/orz/build_orz_aliyun_trixie.sh`。
- 结果：**4m37s**（`Finished release profile`）＋`LINUX_BUILD_EXIT=0`；日志 `D:\tb-eval\buildlogs\lin_0.9.19_build.log`。
- 出件 `D:\tb-eval\orz-linux`（0.9.18 旧件被覆盖）＋carrier-manifest 0.9.19（重算，540 B，3 entries）：
  - `orz` 98,361,296 B `6ded7486c3252d91e659e0c9538e23a17a777d83342d9b8a82200f1a861fa2cc`
  - `orz-signer` 1,401,632 B `19b53f529d7caf3d9def23239c1472ff11cf450f2adaa8e5bbdde0ff9907840e`
  - `orz-acaf-provision` 1,217,920 B `3366669173bec5b0f9d02e2c05f8d68f99258355dd4234933b7d9fa429dda91b`
- ELF 三件 `Type: DYN`＋无 `INTERP`＝static-PIE；冒烟＝alpine:3.20（musl）＋rust:1.97-slim（glibc）`orz 0.9.19 (linux/x86_64/release)`；alpine 容器内 doctor exit 0 **ok=10 warn=2 fail=0**（两 warn＝runs 空＋无浏览器，环境性）。**Linux 不换装**（部署面不在本机）。

## §4 进体字面量核证（双平台）

0eb 面（win／lin 计数）：`constraint_slot_missing` 8／8、`context_compressed.constraint_fidelity` 7／7、`约束快照: ` 9／9、`压缩时快照` 9／9、`state_write 不刷新本行` 9／9、`expected_items=` 1／1、`slot_empty=` 1／1、`约束／授权: `（win 17／lin 5，LLVM 常量合并差异，两平台均在体）。0.9.18 已核面（0ea 等）不再重复核（418 §4）。

## §5 安装包与本地核证

- 每包 6 顶层 entry（三件可执行＋`carrier-manifest.json`＋`README.md`（25,659 B）＋包内 `SHA256SUMS`）；包内 sums 408／396 B、顶层 193 B，显式 LF（`\r` 零命中）。
- 解包核证（`D:\tb-eval\rel-426-verify`）：WIN zip 解包 `orz.exe --version`＝`orz 0.9.19 (windows/x86_64/release)`、包内 `sha256sum -c` **5/5 OK**；LIN tar.gz（alpine:3.20 容器内实跑）`sha256sum -c` **5/5 OK**＋`./orz --version`＝`orz 0.9.19 (linux/x86_64/release)`；顶层 `sha256sum -c` **2/2 OK**。
- 包内件与载体原件＋README BYTE-IDENTICAL **10/10**。
- 包内执行位注记：tar 记录 0644（393／406／418 同构）——README `chmod +x` 指引覆盖。

## §6 README 双语同步

- 中文权威面：解压示例包名 `orz-0.9.19-linux-x86_64.tar.gz`、最新 Release 链接 `v0.9.19`、更新节「**0.9.19 更新（2026-12-30）**」取代 0.9.18 节＝0eb 压缩边界约束／授权保真（四轨 marker 槽＋快照提示行＋机械断言＋archive／digest 带槽）＋425 审查处置；累计 418–425 批。
- 英文镜像 `docs/en/README.en.md` 同步（face 注记 v0.9.19／2026-12-30、包名／链接／0.9.19 更新节）。

## §7 提交、manifest 与门禁

- 父仓提交：本批提交（README 中英＋426 批档＋TODO／BACKLOG／索引头 v4.385＋orz 指针＋manifest）。
- 子仓 orz：`006313dd`（bump）← `e4de4fba`（425）← `238a3065`（423）。
- `orz_source_manifest.sha256`：1508 条 valid（**2 行变更**：`Cargo.lock`＋`crates/orz-bin/Cargo.toml`）。
- 门禁 `check_repository.py`：**59 errors / 4 warnings 持平**（全既有 ledger-slimming 类；新批档入库后链接零错误）。

## §8 边界与不做清单（本批）

- **不换装**：装机位 0.9.18 在役（419）；0eb 改动尚未进装机位；换装待用户。
- **未推送**：orz `feat/fusion-architecture`（`e4de4fba..006313dd` 在途）与父仓 `main` 均未推；未建 tag `v0.9.19`；未 `gh release create`（418 口径的推送＋发行待用户令）。
- 未跑测试重跑（426＝构建批；源码零改动，425 收口读数有效：orz-loop 1007/0/4、orz-assurance 311/0）。
- 旧版 Release 不回收不改注记。

## §9 入口

- 前批：[425 批档](425_0EB_REVIEW_DISPOSITION_2026-12-30.md)／[423 S2 落码](423_0EB_S2_IMPLEMENTATION_2026-12-30.md)／[418 重建＋发行](418_REBUILD_V0918_DUAL_PLATFORM_RELEASE_2026-12-30.md)／[419 换装](419_SWAP_V0918_WIN_2026-12-30.md)。
- 子仓：`006313dd`（bump）← `e4de4fba`（425）。
- 台账：TODO 426 行／BACKLOG 本批记录指针／索引头 v4.385。
