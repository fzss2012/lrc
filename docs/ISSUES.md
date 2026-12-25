# 问题清单（Issue 台账）

> 维护方式：新问题按 `LRC-xxx` 追加；修复后在「状态」写 `已修复（提交/版本）` 并保留原条目。
> 本文只记录**已确认**的问题（有代码位置或日志证据）；猜测性内容放「待验证」。

## 严重级

| 级别 | 含义 |
|---|---|
| **S1** | 正确性/协议合规问题，或会让用户明显感知的体验退化（含静默降级） |
| **S2** | 效率、带宽/成本、稳定性风险，或开发/构建流程被打断 |
| **S3** | 工程债、文档漂移、可维护性 |

## 索引

| ID | 级别 | 主题 | 状态 |
|---|---|---|---|
| LRC-001 | S1 | 客户端 v2 降级粘性，重连后整场退回 v1 | 已修复（b2a2055） |
| LRC-002 | S2 | 补丁态 FEC 冻结在 29–30%，丢包为 0 时仍然浪费带宽 | 已修复（b2a2055） |
| LRC-003 | S2 | 补丁帧突发无 pacing（单帧最大 745KB、秒峰 6.2Mbps） | 已修复（b2a2055） |
| LRC-004 | S2 | Windows `--all-targets` / `cargo test` 被 panel example 打断 | 已修复（b2a2055） |
| LRC-005 | S2 | Linux 上 `cargo check --workspace` 不可用（Windows-only crate 依赖未隔离） | 已修复（b2a2055） |
| LRC-006 | S2 | Linux 控制端 `lrc-client-linux` 仍是 v1 | 已修复（05b1303/1bb3fe6） |
| LRC-007 | S3 | 规范/发行说明与实现漂移（spec §15、RELEASES） | 已修复（b2a2055） |
| LRC-008 | S2 | v2 下切显示/窗口模式会断流 | 已修复（4d78337；窗口模式 v2 待接） |
| LRC-009 | S3 | PATCH 未实现 `dirty_pending` 重发（spec §6.4/§7 未达标） | 已修复（b2a2055） |
| LRC-010 | S3 | CC 的 target/step 只记日志，编码器不跟随 | 已修复（381a389：target 落地；step 待接） |
| LRC-011 | S3 | yanfa2 构建源不是 git，二进制不可追溯 | 已修复（b2a2055） |

---

## LRC-001 客户端 v2 降级粘性（S1）

**现象**：一次 v2 握手超时/竞争后，客户端在同一进程内**永久**只用 v1，窗口标题变成「（兼容模式）」。
2026-12-11 11:50 的会话即为此情况：

```
[11:38:46] ClientHello version=2 → negotiated=2      # 前一场 v2 正常
[11:50:20] ClientHello version=1 → negotiated=1      # 重连后变成 v1
```

**影响**：用户以为在用 v2，实际丢了补丁/FEC/时钟同步；同时也让「v2 是否正常」难以观测。

**根因**：
- `crates/lrc-client/src/net.rs:614-627`：`500ms 内未收到 ServerHello`、读失败 → `Downgrade`；
- `crates/lrc-client/src/net.rs:692-704`、`944-946`：AuthResult/能力交换同样处理；
- `crates/lrc-client/src/net.rs:258-261`：一旦 `Downgrade` 就 `force_v1 = true`，进程内不再尝试 v2。

**建议**：
1. 只有「对端明确不支持」（`auth.reason == VERSION_MISMATCH` 或 `ServerHello.version != 2`）才置粘性降级；
2. 超时/IO 错误归 `Transient`，用 v2 重试（同一路径 + 换路径各一次）；
3. v2 握手窗口 500ms → 1.5s（relay 下 RTT 实测 65–82ms，主机忙时 500ms 不够）；
4. 新链路重新协商，不继承上一进程/上一连接的降级状态。

**验收**：relay 路径连续 10 次「连接→断开→重连」均为 `negotiated=2`；host 忙时重连 3 次内回到 v2。

**修复记录（b2a2055）**：
- `V2_SERVER_HELLO_WAIT` 改为 1.5s；ServerHello 超时/IO/解码失败归 `Transient`，同路径最多重试一次 v2，再换路径/退避，全程不降级。
- 收到 `ServerHello.version=2` 后认证阶段改 5s；超时/断链按 v2 断线重连。只有 `ServerHello.version!=2`、`AuthResult.reason=VERSION_MISMATCH`（含 v1 host 先回 reason=2）才 `Downgrade`。
- `force_v1` 收窄到单次「连接建立」作用域，断线后重连重新以 v2 协商；v1 回退置兼容模式，v2 握手成功立即清除。
- 验证：`cargo test -p lrc-client` **105 passed**（超时/断链/显式 v1/重试分类/兼容模式复位）。真机 relay 连续 10 次重连未执行（本环境无 relay 客户端 GUI 现场），留待真机回归。

---

## LRC-002 补丁态 FEC 冻结（S2）

**证据**（11:38–11:50 v2 会话，691s）：`fec=29`（区间 29–30），同期 `udp_loss=0`、`drop 0`；
`FEC parity=34204 包`，约等于把 29% 的媒体带宽用于冗余。

**根因**：CC 只在 VIDEO 态 200ms tick；PATCH 态不喂 CC（这是对的），但进入 PATCH 时**不重置** FEC，
视频态一次抖动把比例抬到 30% 后整场不再下降。

**建议**：进入 PATCH 置 10%；或 CC 增加「loss=0 连续 N 个窗口 → 指数回落」；FEC 与 target 解耦。

**验收**：静止/轻运动 30s 后 `fec<=10`；注入 2% 丢包能升到 ≥20%；恢复后 30s 回落。

**修复记录（b2a2055）**：
- 新增 `PatchFecController`：进入 PATCH 重置 `min(10,fec_max)`；PATCH+UDP 每 200ms 按最新 feedback `loss_permille` 调整（≥20‰ +5%、10–20‰ +2%），无丢包连续 3s 后每拍 -1%，下限 5%、上限 `min(fec_max,50)`；只动 FEC，不动 target/step/编码器。
- 验证：lrc-linux 单测 43 passed（重置/上升≥20%/3s 回落/上限/floor）；真机注入 2% 丢包未执行（无可控丢包现场），留待真机回归。

---

## LRC-003 补丁突发无 pacing（S2）

**证据**：单帧补丁 blob 最大 `745663B`（整屏变化），秒级带宽峰值 6.27Mbps；`sec_bytes` 波动 0.6–6.2Mbps。

**根因**：Linux host 把 `send_media_batch` 一次性写出，没有令牌桶；`send_ts_us` 名义上是「pacing 后时刻」，实际未 pacing。

**建议**：复用 `lrc_udp::media::Pacer`（若已实现）或新增：按 8–20Mbps（可配）+ 1200B/包，1–2ms 一批；
锚点帧也过同一 pacer（可优先队列）。

**验收**：700KB 帧在 10Mbps 预算下 ~600ms 平滑发完；relay `udp_loss` 不升、客户端 `v2_late` 不升。

**修复记录（b2a2055）**：
- Linux host 新增 `send_media_batch_paced`：补丁/ANCHOR 大帧（>64KB）走 `lrc_udp::media::Pacer` 令牌桶，默认 8Mbps、`LRC_V2_PACE_MBPS=8..20` 可调；逐包 sleep ≤5ms 且不持写锁，发包前改写真实 `send_ts_us`；普通视频帧不 pacing。
- 客户端 `recv.rs` 给补丁/ANCHOR 的 deadline 叠加传输预算 `frame_bytes*8/8Mbps*120%+5ms`，避免正常 pacing 被误判 `late_drop`；普通 P 帧保持严格 deadline。
- 验证：单测模拟 700KiB@10Mbps≈568ms、单次等待≤5ms；真实 TCP 66KB 补丁耗时 >40ms 且 send_ts 覆盖 pacing；lrc-client 105 passed（700KB 补丁 717ms 接受/1.2s 丢/普通大 P 帧严格/ANCHOR 宽限+预算）。真机 relay 700KB e2e 未执行。

---

## LRC-004 Windows `--all-targets` / `cargo test` 失败（S2）

**证据**：`cargo check --workspace --all-targets` 与 `cargo test --workspace` 均报：

```
error[E0432]: unresolved import `lrc_panel_linux::draw`
error[E0432]: unresolved import `lrc_panel_linux::window`
  --> crates/lrc-panel-linux/examples/window_smoke.rs:12-13
```

**根因**：`lrc-panel-linux/src/lib.rs:15` 是 `#![cfg(target_os = "linux")]`，但 example 没有平台门。

**建议**：example 顶部用 `#[cfg(target_os = "linux")]` 包住 `use` 与主体，并加：

```rust
#[cfg(not(target_os = "linux"))]
fn main() { eprintln!("window_smoke 仅支持 Linux"); }
```

**验收**：Windows 上 `cargo check --workspace --all-targets`、`cargo test --workspace` 通过。

**修复记录（b2a2055）**：
- `window_smoke` 的 use/main/draw 加 `#[cfg(target_os="linux")]` + 非 Linux 空 main；同时给 lrc-capture/lrc-render 的 probe bin 加非 Windows 占位 main，保证 Linux 全目标检查也不被拖累。
- 验证：Windows `cargo check --workspace --all-targets` 通过；`cargo test --workspace -- --test-threads=1` **通过**（非单线程时既有 `lrc-udp::tests::lossy_10_percent_still_delivers_all_in_order` 在测试并行满载下 120s 超时，单独重跑 15s 通过，与本修复无关）。

---

## LRC-005 Linux 上 workspace check 不可用（S2）

**证据**：Linux 上 `cargo check --workspace` 在 `windows-future` 处失败（`cannot find type IMarshal`）；
`cargo tree -i windows-future` 显示父链：`lrc-audio`、`lrc-capture`、`lrc-client`、`lrc-host`、`lrc-panel`、`lrc-render`。

**根因**：这 6 个 Windows-only crate 直接无条件依赖 `windows`，没有 `[target.'cfg(windows)'.dependencies]`，
也没有空壳实现（对比 `lrc-directory`/`lrc-supervisor`/`lrc-udp` 已隔离）。

**建议**：依赖移到 `cfg(windows)`，lib/main 加 `#![cfg(windows)]` 或非 Windows 空 `main`；
CI 增加 Linux 侧 `cargo check --workspace` 门槛。

**验收**：Linux `cargo check --workspace` 通过；Windows 不受影响。

**修复记录（b2a2055）**：
- 6 个 crate（lrc-audio/lrc-capture/lrc-client/lrc-host/lrc-panel/lrc-render）的 `windows` 依赖移入 `[target.'cfg(windows)'.dependencies]`；lrc-audio/lrc-capture/lrc-render lib 加 `#![cfg(windows)]`；lrc-client/lrc-host/lrc-panel bin 加模块门与非 Windows 占位 main；probe bin 同步门控。
- CI：Windows leg 加 `cargo check --workspace --all-targets`；Ubuntu leg 加 `cargo check --workspace` 与 lrc-media/lrc-linux 测试。
- 验证：yanfa2（Ubuntu 24.04，cargo 1.99.1）`cargo check --workspace` 通过；Windows 全目标检查/测试通过。

---

## LRC-006 Linux 控制端仍是 v1（S2，已修复）

**证据**：`crates/lrc-linux/src/bin/lrc-client-linux.rs:1016` 固定 `version: PROTO_VERSION_V1`；
`:1053` 对 `ServerHello.version != V1` 直接报错。

**影响**：Linux 面板查看其它设备时走 v1（v2 host 兼容 v1，所以能连，但没有补丁/FEC/时钟同步）。

**建议**：按 `crates/lrc-client/src/net.rs` 的 v2 接入方式移植（MediaCaps/recv/feedback/ClockSync/patch 应用）。

**验收**：Linux 控制端连接 yanfa2 时 `proto=2`、补丁增长。

**修复记录（05b1303/1bb3fe6/c23d979）**：`lrc-client-linux` 新增 `lrc_client/v2.rs`，握手/收流/补丁呈递/stats 全接 v2；本机端到端已跑通（`proto=2`、补丁增长）。c23d979 把弱网握手从「误退 v1」改为瞬时错误继续 v2，只有对端明确拒绝才降级。真机 relay 回归未执行。

---

## LRC-007 文档漂移（S3）

- `spec/REALTIME-MEDIA.md:1087`「examples 与 lrc-linux 固定 v1」——已不成立（Linux host 已是 v2）；
- `spec/REALTIME-MEDIA.md:1093`「Linux/移动端仍 v1」——Linux host 已 v2，Linux 控制端仍 v1；
- `RELEASES.md:13-14` 同类表述，且「已知限制」未覆盖 Linux v2 现状。

**建议**：更新 §15 与 0.2.0 条目，指向 `docs/YANFA2.md §8`。

**修复记录（b2a2055）**：已同步 `spec/REALTIME-MEDIA.md` §5.1/§6.5/§7.1/§8.3/§15、`RELEASES.md`、`spec/CAPABILITIES.md`、`spec/rfcs/0002-realtime-media-v2.md`、`docs/YANFA2.md` §5/§6/§8，覆盖 Linux host v2、瞬时错误不降级、PATCH FEC/pacing/dirty_pending 与构建可追溯流程；Linux 控制端 v2 由 05b1303/1bb3fe6 补齐。

---

## LRC-008 v2 下切显示/窗口模式断流（S2，已修复显示源切换）

**现象**：v2 运行中切显示源或窗口模式，host 主动结束会话，客户端回退 v1。

**建议**：改为「重新协商 MediaCaps + 重发 ANCHOR」；窗口模式 v2 单独立项（窗口源+X11Source 已有基础）。

**验收**：连接中切 DP-1/HDMI-0 不断开，<1s 恢复画面。

**修复记录（4d78337）**：运行中切显示输出 / 采集尺寸变化时，host 重建编码器、重置补丁基底并重发 ANCHOR，同时发 `CaptureRect`；客户端按新尺寸重建解码器，会话不断。窗口模式 v2 仍未接（v2 不声明 `WINDOW_MODE`）。

---

## LRC-009 PATCH 缺 `dirty_pending`（S3，规范未达标）

**依据**：`spec/REALTIME-MEDIA.md:337`、`:549-550` 要求「维护自基底以来未确认的脏 tile 集合，每帧重发完整快照，
100ms 未确认重发，集合空则不发」。

**现状**：Linux host 搜不到 `dirty_pending`；丢一个补丁只能等下一次像素变化或客户端 `KeyframeRequest`。

**建议**：按 spec 实现；注意与 ANCHOR 流程的互动（锚点确认前不清集合）。

**修复记录（b2a2055）**：
- `V2CaptureState` 持 `DirtyTracker` + `PatchResendGate`：变化 tile 标脏、每帧发完整待确认快照、100ms 未确认重发、feedback.frame_id 确认后清除；ANCHOR 确认前不清，确认后才 `set_base`；VIDEO↔PATCH 切换清空。
- 共享修正 `lrc-media::patch::DirtyTracker.confirmed`：同一 tile 仍在更晚未确认快照里时保留 pending，避免丢一个新补丁后画面停在旧内容（Windows host 同样受益）。
- ANCHOR 未确认按 §6.4 改为重发：确认窗口 `max(500ms, 传输时间+400ms)`，最多发 4 次；确认前不开补丁、不切 base，4 次失败结束会话。
- 验证：lrc-media **45 passed**、lrc-linux host bin **43 passed**（100ms 重发/完整快照/确认前缀/锚点清空/确认窗口/重试上限）；yanfa2 `test -p lrc-linux` 通过。真机丢 feedback 注入未执行。

---

## LRC-010 CC target/step 未落地（S3，target 已落地）

**证据**：日志 `v2 CC: target=…（本轮只记日志，不重启编码器）`、`step=4（目标 1280x720@2；本轮不调编码分辨率）`。

**建议**：先做码率阶梯（`--video-bitrate` + 滞回，避免频繁重启 ffmpeg），分辨率档后续；
或明确「Linux 端 CC 只控 FEC」并写进规范。

**修复记录（b2a2055 + 381a389）**：PATCH 态 FEC 由 `PatchFecController` 单独自适应（b2a2055）；VIDEO 态 CC 的 `target_bps` 已落地为编码器码率（381a389：<20% 变化且 <2s 去抖，重启 ffmpeg 后首帧 IDR）。`step` 仍只记录、不调采集分辨率。原先「Linux 端 CC 只控 FEC」的决策已被本地实现取代，规范 §6.6/§15 已同步。

---

## LRC-011 yanfa2 构建源不可追溯（S3）

**背景**：本次部署曾因生产二进制源码不在仓库（`mxx/lrc` 18 个未推送提交）而阻塞并回滚。

**现状**：`~/lrc-build` 是 tar 快照；`~/lrc/bin/lrc-host-linux.real` 与源码无 commit 关联。

**建议**：`~/lrc-build` 改为 git 工作树（`git fetch && git checkout <branch>`）；部署脚本入库
（`scripts/deploy-yanfa2.sh`），并让 host 启动日志打印 `commit`/构建时间。

**验收**：从仓库任意 commit 可复现出相同 sha256 的二进制。

**修复记录（b2a2055）**：
- yanfa2 `~/lrc-build` 已由 tar 快照转为 **git 工作树**（本次验证 checkout 到 `b2a2055`）；旧快照归档在 `~/lrc-build-snapshot-20261211.tgz` 与 `~/lrc-build.snapshot-20261211/`（不含 target）。
- 新增 `scripts/deploy-yanfa2.sh`：fetch/checkout → 构建 → 备份 → 安装 → 重启面板 → `deploy.log` 记录 `commit/dirty/sha256/built/ref`；支持 `--ref/--repro/--rollback/--no-restart/--dry-run`。Windows 侧包装 `scripts/remote/deploy-yanfa2.ps1`。
- `crates/lrc-host/build.rs` 与 `crates/lrc-linux/build.rs` 注入 `LRC_GIT_COMMIT` / `LRC_GIT_DIRTY` / `LRC_BUILD_TIME`（`SOURCE_DATE_EPOCH` 优先）；`lrc-host` / `lrc-host-linux` 启动日志已打印。
- **验证（未触碰生产 `~/lrc/bin`）**：
  - 安全演练：`LRC_BIN_DIR=/tmp/lrc-deploy-test/bin bash scripts/deploy-yanfa2.sh --ref refs/heads/fix-verify --repro --no-restart --yes` 走通备份/安装/日志；`deploy.log` 记录 `commit=b2a2055… sha256=46ba6f39… built=2026-12-11T12:45:04Z`；`--rollback` 恢复成功。
  - 可复现：同一 commit + `SOURCE_DATE_EPOCH=1796993104`，在 `~/lrc-build/target` 与全新 `/tmp/lrc-repro-b` 各构建一次，sha256 均为 `46ba6f3982e290a1fd8f3a686a309d12f02b4e6bc212ff3b66d19072137a6ad4`。
  - 生产 `~/lrc/bin/lrc-host-linux.real` 仍是 15:04 的旧二进制（`06e1cea7…`，早于 build-info 机制）；本次未部署。
- 合并记录：本地 `~/mxx/lrc` 的 9 个 v2 提交（Linux 控制端 v2 / 补丁恢复 / 热切换 / CC 落地）已与 `b2a2055`/`e9bab13` 合并为 `c37ec58`（master）——冲突按「远端 dirty_pending + PatchFecController + ANCHOR 状态机，保留本地热切换/CC/验收脚本」收口；此前归档 `~/yanfa2-master-20261211.bundle` 保留。推送 origin 后，默认 `--ref origin/feat/linux-v2` 即可部署该合并。
- 本次修复提交 `b2a2055` 已用 bundle 归档到 `~/lrc-fix-b2a2055.bundle`，并在 `~/lrc-build` 建了本地分支 `fix-verify`；工作树默认仍 checkout `origin/feat/linux-v2`。

---

## 已确认正常（回归基线）

- v2 真机会话 691s：`drop 0`、`udp_loss 0`、feedback 确认正常、补丁 6358 帧、ANCHOR 13 次；
- managed 与 v2 共存：面板拉起 `--managed` host，连接后 `proto=2`；
- v1 兼容：旧客户端（v1）仍可连接并正常使用（当前会话即 v1）；
- 部署二进制与构建产物 sha256 一致（`06e1cea7…`）。

## 复现命令

```bash
# Windows：全目标检查（LRC-004，应通过）
cargo check --workspace --all-targets

# Windows：全量测试（LRC-004）。既有 lrc-udp lossy 用例对测试并行敏感，
# 满载时偶发 120s 超时；单线程模式稳定通过，也可单独重跑该用例。
cargo test --workspace -- --test-threads=1

# Linux：全 workspace 检查（LRC-005，应通过）
ssh yanfa2 'cd ~/lrc-build && ./build.sh check --workspace'

# Linux：跨平台/Linux 关键测试
ssh yanfa2 'cd ~/lrc-build && ./build.sh test -p lrc-proto -p lrc-udp -p lrc-transport \
  -p lrc-linux -p lrc-media -p lrc-conformance'

# 线上协议与 FEC
ssh yanfa2 'grep -E "ClientHello version|协议协商" ~/lrc/host-debug.log | tail -4'
ssh yanfa2 'grep "^t=" ~/lrc/host-debug.log | tail -1'
```

## 验收记录（2026-12-11）

环境：Windows 本机（rustc 1.93.1）；yanfa2（Ubuntu 24.04，rustc 1.99.1，32 核）。代码提交 `b2a2055`。

| 检查 | 结果 |
|---|---|
| Windows `cargo check --workspace --all-targets` | 通过 |
| Windows `cargo test --workspace -- --test-threads=1` | 通过；默认并行下既有 lrc-udp lossy 用例 120s 超时（单独重跑 15.22s 通过） |
| yanfa2 `cargo check --workspace` | 通过（从零首次检查亦通过） |
| yanfa2 `cargo test -p lrc-udp -p lrc-media -p lrc-linux -p lrc-proto -p lrc-transport -p lrc-conformance -- --test-threads=1` | 通过（lrc-udp 49 = 44 lib + 5 loopback、lrc-media 45、lrc-linux 80 + 2 ignored、lrc-proto 46、lrc-transport 15、conformance 3） |
| `cargo test -p lrc-client`（Windows） | 105 passed |
| `cargo test -p lrc-host`（Windows） | 88 passed |
| LRC-011 可复现构建 | 两次独立构建 sha256 一致：`46ba6f3982e290a1fd8f3a686a309d12f02b4e6bc212ff3b66d19072137a6ad4` |

未执行的真机验收：relay 连续 10 次重连、2% 丢包注入、700KB 补丁 pacing 的 relay e2e、丢 feedback 注入。这些需要可交互客户端 + 可控 relay/丢包现场；本轮以单测与安全演练覆盖。
