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
| LRC-001 | S1 | 客户端 v2 降级粘性，重连后整场退回 v1 | 待修 |
| LRC-002 | S2 | 补丁态 FEC 冻结在 29–30%，丢包为 0 时仍然浪费带宽 | 待修 |
| LRC-003 | S2 | 补丁帧突发无 pacing（单帧最大 745KB、秒峰 6.2Mbps） | 待修 |
| LRC-004 | S2 | Windows `--all-targets` / `cargo test` 被 panel example 打断 | 待修 |
| LRC-005 | S2 | Linux 上 `cargo check --workspace` 不可用（Windows-only crate 依赖未隔离） | 待修 |
| LRC-006 | S2 | Linux 控制端 `lrc-client-linux` 仍是 v1 | 待定 |
| LRC-007 | S3 | 规范/发行说明与实现漂移（spec §15、RELEASES） | 待修 |
| LRC-008 | S2 | v2 下切显示/窗口模式会断流 | 待定 |
| LRC-009 | S3 | PATCH 未实现 `dirty_pending` 重发（spec §6.4/§7 未达标） | 待修 |
| LRC-010 | S3 | CC 的 target/step 只记日志，编码器不跟随 | 待定 |
| LRC-011 | S3 | yanfa2 构建源不是 git，二进制不可追溯 | 待修 |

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

---

## LRC-002 补丁态 FEC 冻结（S2）

**证据**（11:38–11:50 v2 会话，691s）：`fec=29`（区间 29–30），同期 `udp_loss=0`、`drop 0`；
`FEC parity=34204 包`，约等于把 29% 的媒体带宽用于冗余。

**根因**：CC 只在 VIDEO 态 200ms tick；PATCH 态不喂 CC（这是对的），但进入 PATCH 时**不重置** FEC，
视频态一次抖动把比例抬到 30% 后整场不再下降。

**建议**：进入 PATCH 置 10%；或 CC 增加「loss=0 连续 N 个窗口 → 指数回落」；FEC 与 target 解耦。

**验收**：静止/轻运动 30s 后 `fec<=10`；注入 2% 丢包能升到 ≥20%；恢复后 30s 回落。

---

## LRC-003 补丁突发无 pacing（S2）

**证据**：单帧补丁 blob 最大 `745663B`（整屏变化），秒级带宽峰值 6.27Mbps；`sec_bytes` 波动 0.6–6.2Mbps。

**根因**：Linux host 把 `send_media_batch` 一次性写出，没有令牌桶；`send_ts_us` 名义上是「pacing 后时刻」，实际未 pacing。

**建议**：复用 `lrc_udp::media::Pacer`（若已实现）或新增：按 8–20Mbps（可配）+ 1200B/包，1–2ms 一批；
锚点帧也过同一 pacer（可优先队列）。

**验收**：700KB 帧在 10Mbps 预算下 ~600ms 平滑发完；relay `udp_loss` 不升、客户端 `v2_late` 不升。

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

---

## LRC-005 Linux 上 workspace check 不可用（S2）

**证据**：Linux 上 `cargo check --workspace` 在 `windows-future` 处失败（`cannot find type IMarshal`）；
`cargo tree -i windows-future` 显示父链：`lrc-audio`、`lrc-capture`、`lrc-client`、`lrc-host`、`lrc-panel`、`lrc-render`。

**根因**：这 6 个 Windows-only crate 直接无条件依赖 `windows`，没有 `[target.'cfg(windows)'.dependencies]`，
也没有空壳实现（对比 `lrc-directory`/`lrc-supervisor`/`lrc-udp` 已隔离）。

**建议**：依赖移到 `cfg(windows)`，lib/main 加 `#![cfg(windows)]` 或非 Windows 空 `main`；
CI 增加 Linux 侧 `cargo check --workspace` 门槛。

**验收**：Linux `cargo check --workspace` 通过；Windows 不受影响。

---

## LRC-006 Linux 控制端仍是 v1（S2，待定）

**证据**：`crates/lrc-linux/src/bin/lrc-client-linux.rs:1016` 固定 `version: PROTO_VERSION_V1`；
`:1053` 对 `ServerHello.version != V1` 直接报错。

**影响**：Linux 面板查看其它设备时走 v1（v2 host 兼容 v1，所以能连，但没有补丁/FEC/时钟同步）。

**建议**：按 `crates/lrc-client/src/net.rs` 的 v2 接入方式移植（MediaCaps/recv/feedback/ClockSync/patch 应用）。

**验收**：Linux 控制端连接 yanfa2 时 `proto=2`、补丁增长。

---

## LRC-007 文档漂移（S3）

- `spec/REALTIME-MEDIA.md:1087`「examples 与 lrc-linux 固定 v1」——已不成立（Linux host 已是 v2）；
- `spec/REALTIME-MEDIA.md:1093`「Linux/移动端仍 v1」——Linux host 已 v2，Linux 控制端仍 v1；
- `RELEASES.md:13-14` 同类表述，且「已知限制」未覆盖 Linux v2 现状。

**建议**：更新 §15 与 0.2.0 条目，指向 `docs/YANFA2.md §8`。

---

## LRC-008 v2 下切显示/窗口模式断流（S2，待定）

**现象**：v2 运行中切显示源或窗口模式，host 主动结束会话，客户端回退 v1。

**建议**：改为「重新协商 MediaCaps + 重发 ANCHOR」；窗口模式 v2 单独立项（窗口源+X11Source 已有基础）。

**验收**：连接中切 DP-1/HDMI-0 不断开，<1s 恢复画面。

---

## LRC-009 PATCH 缺 `dirty_pending`（S3，规范未达标）

**依据**：`spec/REALTIME-MEDIA.md:337`、`:549-550` 要求「维护自基底以来未确认的脏 tile 集合，每帧重发完整快照，
100ms 未确认重发，集合空则不发」。

**现状**：Linux host 搜不到 `dirty_pending`；丢一个补丁只能等下一次像素变化或客户端 `KeyframeRequest`。

**建议**：按 spec 实现；注意与 ANCHOR 流程的互动（锚点确认前不清集合）。

---

## LRC-010 CC target/step 未落地（S3，待定）

**证据**：日志 `v2 CC: target=…（本轮只记日志，不重启编码器）`、`step=4（目标 1280x720@2；本轮不调编码分辨率）`。

**建议**：先做码率阶梯（`--video-bitrate` + 滞回，避免频繁重启 ffmpeg），分辨率档后续；
或明确「Linux 端 CC 只控 FEC」并写进规范。

---

## LRC-011 yanfa2 构建源不可追溯（S3）

**背景**：本次部署曾因生产二进制源码不在仓库（`mxx/lrc` 18 个未推送提交）而阻塞并回滚。

**现状**：`~/lrc-build` 是 tar 快照；`~/lrc/bin/lrc-host-linux.real` 与源码无 commit 关联。

**建议**：`~/lrc-build` 改为 git 工作树（`git fetch && git checkout <branch>`）；部署脚本入库
（`scripts/deploy-yanfa2.sh`），并让 host 启动日志打印 `commit`/构建时间。

**验收**：从仓库任意 commit 可复现出相同 sha256 的二进制。

---

## 已确认正常（回归基线）

- v2 真机会话 691s：`drop 0`、`udp_loss 0`、feedback 确认正常、补丁 6358 帧、ANCHOR 13 次；
- managed 与 v2 共存：面板拉起 `--managed` host，连接后 `proto=2`；
- v1 兼容：旧客户端（v1）仍可连接并正常使用（当前会话即 v1）；
- 部署二进制与构建产物 sha256 一致（`06e1cea7…`）。

## 复现命令

```bash
# Windows：全目标检查（当前会失败，见 LRC-004）
cargo check --workspace --all-targets

# Linux：可编译子集（243 项测试）
ssh yanfa2 'cd ~ && ./build.sh test -p lrc-proto -p lrc-udp -p lrc-transport \
  -p lrc-linux -p lrc-media -p lrc-codec -p lrc-adapt -p lrc-relay -p lrc-conformance'

# Linux：全 workspace（当前会失败，见 LRC-005）
ssh yanfa2 'cd ~ && ./build.sh check --workspace'

# 线上协议与 FEC
ssh yanfa2 'grep -E "ClientHello version|协议协商" ~/lrc/host-debug.log | tail -4'
ssh yanfa2 'grep "^t=" ~/lrc/host-debug.log | tail -1'
```