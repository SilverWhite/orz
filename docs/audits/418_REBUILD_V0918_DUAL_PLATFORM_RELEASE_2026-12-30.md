# 418 批：0.9.18 双平台载体重建（不换装）＋推送＋版本发行——GitHub Release v0.9.18（2026-12-30）

> **用户令**：「请进行重建吧，暂时不换装，重建完成后请进行提交与推送，新版本安装包也跟着发布」——沿 405 重建规程＋406 发行规程（包＋校验＋tag＋Release＋回读）。载体源＝orz `c10e302a`（417 `1b5f02ec`＋版本 bump 恰两行 0.9.17→0.9.18；0ea S1–S5-2＋416/417 处置在体）。**不换装**（装机位保持 0.9.17）。计数 75 不变。

## §0 结论

双平台 0.9.18 载体重建出件＋提交推送＋版本发行完成（**发行名 `v0.9.18`**——create 命令内原子附三资产＝357 成功路径）：

| 资产 | 字节 | SHA-256 |
|---|---:|---|
| `orz-0.9.18-windows-x86_64.zip` | 31,547,572 | `6d1bca68c6d9e4f93613a5db8d76185ee40b4ef5f28f0a4bd893c08c471ed9a6` |
| `orz-0.9.18-linux-x86_64.tar.gz` | 34,218,336 | `932dfc7936dcad73bebbaf5acd4a75ac69ff57f2fd7f9aa95dccfa3afde0b66b` |
| `SHA256SUMS` | 193 | （随批生成，显式 LF） |

> **§0.1 发行结果（补记，2026-12-30）**：`gh release create v0.9.18 --repo SilverWhite/orz --latest --notes-file …` 原子附三资产**一发即成**——https://github.com/SilverWhite/orz/releases/tag/v0.9.18（draft=false／prerelease=false／immutable=true／target=main）；服务端 digest+size 与本地候选逐项一致 3/3（zip `6d1bca68…` 31,547,572／tar `932dfc79…` 34,218,336／SHA256SUMS `1a35762d…` 193 B）；下载回读 `D:\tb-eval\rel-418-readback` BYTE-IDENTICAL 3/3＋顶层 `sha256sum -c` 实跑 2/2 OK；`gh release list` 显示 v0.9.18 为 Latest。

## §1 版本 bump

`0.9.17` → `0.9.18`：orz `c10e302a` 恰两行（`crates/orz-bin/Cargo.toml`＋`Cargo.lock`；`env!("CARGO_PKG_VERSION")` 单源扇出同 400/405 口径）。源内含 0ea S1–S5-2（410–415）＋416 全面检查／417 审查处置（零源码）——**0ea 全部已落码改动自此进载体**（装机位 0.9.17 尚未换装，见 §8）。

## §2 Windows 构建（exit 0）

`vcvars64`（`B:\VS\BuildTools`）＋`cargo build -p orz-bin --release -j 2`（批文件包装＋日志重定向，405 跑法同形；`D:\tb-eval\buildlogs\win_0.9.18_build.cmd`／`win_0.9.18_build.log`）：**7m58s exit 0**（级联重编＝410–417 触碰 loop/tools/host/tui/web）。

出件暂存 `D:\tb-eval\orz-windows-0.9.18\`（三件＋carrier-manifest 0.9.18 3 entries）：

- `orz.exe` 68,549,632 B `b1a7c293d464d2e33396fd69ac6e95e3791046c1dbd4488edb4fbe0c8bc4a5be`（较 0.9.17 −348,672）
- `orz-signer.exe` 6,740,480 B `3d6611ae67ce371e0cb39b1c193156daeff282c4a13e7e162275e9c034a2ad5b`
- `orz-acaf-provision.exe` 6,644,736 B `355fffac6657a1c12bb96c0824dfc42335ffb411f7b84a31aa628dd43fb409d1`
- 版本串：`--version`／`--build-info`＝`0.9.18 (windows/x86_64/release)`。

**不换装**（用户令「暂时不换装」）：未停栈、未备份、未复制装机位、未跑 ACAF 重 provision／doctor——装机位 `%LOCALAPPDATA%\orz\bin` 保持 0.9.17。

## §3 Linux 构建（exit 0）

- Docker Desktop 拉起（开跑前未运行；`com.docker.service` Stopped）；镜像 `rust:1.97-slim`／`alpine:3.20` 本地在位。
- 代理：宿主 Clash 7890 本轮在听（TCP 通＋`static.rust-lang.org` HEAD 200）⇒ docker daemon 既有 manual 代理（127.0.0.1:7890）直通；**未做 052 处置**（`settings-store.json` 未改，非 405 的 dead-proxy 形态）。
- 构建调用（ORZ-BUILD-MOUNT-001 四挂载，`orz/build_orz_aliyun_trixie.sh` 原样）：`docker run --rm -v D:\CLI:/orz -v D:\tb-eval\orz-linux:/orz/out -v D:\tb-eval\orz-linux-target:/orz/target -v D:\tb-eval\orz-linux-cargo:/orz/cargo -e CARGO_HOME=/orz/cargo -e CARGO_TARGET_DIR=/orz/target -w /orz/orz rust:1.97-slim sh /orz/orz/build_orz_aliyun_trixie.sh`。
- 结果：`Finished release profile [optimized] target(s) in 5m 20s`＋`LINUX_BUILD_EXIT=0`（容器 exit 0；日志 `lin_0.9.18_build.log`）。
- 出件 `D:\tb-eval\orz-linux`（0.9.17 旧件被覆盖，出件暂存单例沿 393/405 口径）＋carrier-manifest 0.9.18 3 entries：
  - `orz` 98,320,800 B `31985677326f74201b43e510a5e110451c04295454fef9d3ceda8bdf45ca3790`
  - `orz-signer` 1,401,648 B `0a8674eee99dece8bc6a9032b29a0105c667dc3df6bb7a022cb2894ac4b0c6c9`
  - `orz-acaf-provision` 1,217,928 B `537ac6fe6900ebc56472917c63633cb9b3adcbbe8b3d54e818215d839bbe07a6`
- ELF 三件 `e_type=3`＋`PT_INTERP` 无＝static-PIE；冒烟＝alpine:3.20（musl）＋rust:1.97-slim（glibc）双容器 `orz 0.9.18 (linux/x86_64/release)`；alpine 容器内 doctor exit 0 **ok=10 warn=2 fail=0**（两 warn＝runs 空＋无浏览器，环境性）。**Linux 不换装**（部署面不在本机）。

## §4 进体字面量核证（双平台）

- 0ea 面（win/lin 计数）：`slash_command_received` 2/2、`ORZ_GSA_HYGIENE` 1/1、`[轮询提示]` 1/1、`Completion is announced automatically` 2/2、`ORZ_IDLE_WAKE` 3/3、`Task: ` 4/4。
- `result_delivered` win 3／lin 1＝LLVM 常量合并差异（两平台均在体），据实注记。
- 0.9.17 已核面（0dv/0dw 等）不再重复核（405 §4）。

## §5 安装包与本地核证

- 每包 6 顶层 entry（三件可执行＋`carrier-manifest.json`＋`README.md`＋包内 `SHA256SUMS`）；包内 sums 408／396 B、顶层 193 B，显式 LF（`\r` 零命中）。
- 解包核证（`D:\tb-eval\rel-418-verify`）：WIN zip 解包 `orz.exe --version`＝`orz 0.9.18 (windows/x86_64/release)`、包内 `sha256sum -c` **5/5 OK**；LIN tar.gz（alpine:3.20 容器内实跑）`sha256sum -c` **5/5 OK**＋`./orz --version`＝`orz 0.9.18 (linux/x86_64/release)`。
- 包内件与载体原件＋README BYTE-IDENTICAL **10/10**。
- 本地目录 `D:\tb-eval\rel-418-stage`（`pkg-win`/`pkg-lin`/`release-notes.md` 留档）。
- 包内执行位注记：tar 自 Windows 卷打包记录 0644（393/406 同构）——README `chmod +x` 指引覆盖。

## §6 README 双语同步（发行提交内）

- 中文权威面：解压示例包名 `orz-0.9.18-linux-x86_64.tar.gz`、最新 Release 链接 `v0.9.18`、更新节「**0.9.18 更新（2026-12-30）**」取代 0.9.17 节＝0ea S1–S4 五问题修复（B1–B5）／S5-2 反馈优先信息回流（B6）／416·417 审查处置；406–417 累计；本版 Windows／Linux musl 双平台同源出件。
- 英文镜像 `docs/en/README.en.md` 同步（face 注记 v0.9.18／2026-12-30）。

## §7 提交、推送、tag、Release 与回读

- 发行提交：父仓 `0af2e86a`（README 中英＋418 批档＋TODO／BACKLOG 换头＋索引头 v4.378＋orz 指针＋manifest）；本地 tag `v0.9.18` → 发行提交（lightweight，同 v0.9.17 口径）。
- 推送：orz `cli` remote `feat/fusion-architecture`（`51cea4ac..c10e302a`：410–417＋bump 在途）；父仓 `origin main`（`e9575dd7..0af2e86a`）＋tag `v0.9.18`。本轮宿主 Clash 7890 在听，git/gh 直连成功（非 406 的死代理形态，未剥代理）。
- Release 创建：`gh release create v0.9.18 --repo SilverWhite/orz --latest --notes-file D:\tb-eval\rel-418-stage\release-notes.md` 随命令原子附三资产（357 路径；393 §3.1 immutable 纪律）。
- 服务端核证＋下载回读 BYTE-IDENTICAL 3/3＋顶层 `sha256sum -c` 实跑 2/2 OK：全绿（§0.1 补记）。
- README 最新链接 `v0.9.18` 一发即中，无需再发行修正。

## §8 边界与不做清单（本批）

- **不换装**（用户令「暂时不换装」）：装机位 0.9.17 在役；0ea 全部改动＋417 处置**未进装机位**；**S6 部分达成**（重建出件＋发行；换装＋真机复验待续，随下次换装窗）。
- Linux 不换装（部署面不在本机）；出件暂存随发行/部署取用。
- 未跑测试重跑（418 是构建＋发行批；源码零改动，417 收口读数有效）。
- 旧版 Release 不回收不改注记。

## §9 入口

- 前批：[417 批档](417_0EA_REVIEW_DISPOSITION_2026-12-30.md)／[416 批档](416_0EA_COMPREHENSIVE_REVIEW_2026-12-30.md)／[405 重建档](405_REBUILD_V0917_DUAL_PLATFORM_SWAP_WIN_2026-11-20.md)／[406 发行档](406_RELEASE_V0917_2026-11-21.md)。
- 子仓：`c10e302a`（bump）← `1b5f02ec`（417）← `5a238c52`（415）。
- 台账：TODO 418 行／BACKLOG 本批记录指针／索引头 v4.378。
