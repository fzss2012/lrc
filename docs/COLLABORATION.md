# 三仓库协同开发现状与建议

> 分析时间：2026-12-05
> 范围：`D:\lrc`（Rust，仓库 `fzss2012/lrc`）、`C:\Projects\lrc`（HarmonyOS，仓库 `fzss2012/lrc-harmony`）、`Y:\pico-desktop`（PICO/Android，仓库 `fzss2012/pico-desktop`）
> 方法：阅读三个仓库的代码、文档、git 工作区；实际运行 Rust workspace 测试与 Kotlin 单测；HarmonyOS 引用仓库内记录的测试结果，本次未重跑。

## 0. 一页结论

1. **这不是三个产品，而是同一协议栈的三个平台端。** Rust 是协议/服务端事实核心，Kotlin 与 ArkTS 是两套手工移植的客户端；三端在直连/中继、块模式、账号会话等基础链路上已经能互通，这是很好的底子。
2. **现在最大的风险不是功能不够，而是契约没有收口。** 窗口模式（0x33–0x36）只在两个客户端实现，Rust 被控端完全没有；能力协商缺失，导致移动端必须靠 `--video off` 这类命令行开关才能连；账号/目录/设备文案被三语言各写一遍。
3. **工程状态是“功能已验证、协作未就绪”。** PICO 仓库只有 1 个提交，当前 22 个修改 + 11 个新增全部未提交；Rust 有 12 个修改 + 3 个新增未提交；三仓都没有 CI、tag、跨端 conformance。远程 HEAD 不代表本机现状，别人无法复现。
4. **建议的路线是“先契约、后共享”，不是立刻重写。** 把线格式、能力位、目录协议、测试向量做成单一真相源；Rust 先补窗口模式对端契约；再用 conformance + 互操作矩阵把三端锁住。中期目标可以合并为单仓，但不建议现在做大规模代码重写。
5. **近期三件事：提交 WIP、Rust 补窗口模式 C1–C7、加能力协商与跨端协议测试。**

## 1. 三个项目的关系与定位

```
                  ┌──────────────────────────────────┐
                  │  spec/  协议 + 能力 + 测试向量    │  ← 建议的单一真相源
                  └───────────────┬──────────────────┘
          ┌───────────────────────┼────────────────────────┐
          │                       │                        │
   Rust core + desktop      HarmonyOS ArkTS + NAPI      PICO Kotlin
   host / controller        controller + 受限 host      controller
   Windows / Linux          HarmonyOS 6.x               PICO OS 6 / Android
```

| 项目 | 实际定位 | 主要角色 | 关键事实 |
|---|---|---|---|
| `D:\lrc` | 协议源头 + Windows/Linux 桌面端 + relay/目录/面板 | 被控端、主控端、relay、目录客户端 | 17 个 crate、约 4.1 万行 Rust、37 个提交；Windows 功能最完整 |
| `C:\Projects\lrc` | HarmonyOS 移植版，同一 App 双角色 | 主控端 + 受限被控端 | 12 个提交、工作区干净；ArkTS 约 6.2k 行 + NAPI C++；真机验证较多 |
| `Y:\pico-desktop` | PICO Spatial 主控端 | 仅主控端 | 1 个提交；Kotlin 约 14.2k 行 + 1.8k 测试；账号/窗口模式已做，当前大量 WIP |

### 1.1 当前能力矩阵

| 能力 | Windows/Linux Rust | HarmonyOS | PICO |
|---|---|---|---|
| 主控端 | ✅ | ✅ | ✅ |
| 被控端 | ✅ | ⚠️ 投屏/协助级，输入注入受系统限制 | ❌ |
| 块模式（LOSSLESS/JPEG/RAW） | ✅ | ✅ | ✅ |
| 视频通道（H.264/HEVC） | ✅ NVENC | ❌ | ❌ |
| 音频（Opus） | ✅ | ❌ | ❌ |
| 窗口模式协议 0x33–0x36 | ❌ 被控端未实现 | ✅ 客户端；对端为 fake host | ✅ 客户端；对端为 fake peer |
| 多显示器 | ✅ DisplayList/SelectDisplay | 协议有，UI 未接 | 协议有，UI 未接 |
| 输入 | ✅ SendInput / XTEST | ⚠️ 无障碍扩展，需手动开启 | ⚠️ 触摸，真机未完全验证 |
| 账号目录 | ✅ | ✅ 代码完成，未用真实账号验证 | ✅ 已用真实目录/真实 host 验证 |
| 直连/中继 | ✅ direct/relay/tcp/tunnel | ✅ direct/relay | ✅ direct/relay（TCP 已移除） |

## 2. 现状盘点

### 2.1 `D:\lrc`（Rust）

**做得好的地方：**

- 协议层 `lrc-proto` 零第三方依赖，消息编码/解码、握手、输入事件、视频帧、显示切换都有单测。
- 传输层完整：可靠 UDP、relay 信令/打洞/转发、TCP 兜底、账号会话 HMAC、目录客户端。
- 桌面端功能最完整：DXGI 采集、块级差分、zstd/JPEG、多屏、光标、音频、NVENC、面板、Linux X11。
- 测试数量最多：339 个 `#[test]` 标记；本次 `cargo test --workspace --locked` 能编译并跑完。

**当前工作区：**

- 12 个修改 + 3 个新增未提交，集中在 Linux 输入端：`lrc-linux/src/ime.rs`（IBus 输入法守卫）、`physical_keys.rs`、`lrc-host-linux.rs`、`lrc-panel/src/viewer.rs`（显示切换下拉）。
- `dist/` 下有一个 `lrc-0.1.0-0a9cdd9-dirty-win64.zip`，未提交且未被 `.gitignore` 忽略。发布物命名带 `dirty`，不适合对外分发。

**关键缺口：**

- `lrc-proto` 消息表只到 0x32，完全没有窗口模式 0x33–0x36；PICO/Harmony 的窗口 UI 没有真实被控端可连。
- 没有能力协商：`ClientHello` 只有 `version`，没有 feature bits；host 默认 `--video auto`、`--audio on`，移动端必须显式关掉。
- `docs/DESIGN.md` 还是 M1 基线，缺 0x05–0x07、0x14、0x15、0x31–0x36、账号会话、relay 细节；不能当现行协议规范用。

### 2.2 `C:\Projects\lrc`（HarmonyOS）

**做得好的地方：**

- 工作区干净，12 个提交，提交粒度相对清晰。
- 同一个 App 双角色：主控端和受限被控端都跑通了；真机上主控 1080p、relay 中继、窗口模式 UI 都有截图证据。
- 被控端做了块级差分 + zstd 无损、自适应码率、NAPI 批量哈希/编码；文档 `04-状态与里程碑.md` 记录很细。
- 已有 33 个本地单测（文档记录全通过），测试基础设施 `fake-host.mjs` / `fake-controller.mjs` 很实用。

**关键缺口/限制：**

- 被控端输入注入受 HarmonyOS 权限限制，需要用户手动启用无障碍扩展；后台常驻、采集帧率（约 8fps）也有硬约束。它更适合定位为“投屏/协助”，不是无人值守的完整被控端。
- 账号目录代码完成，但没有真实账号验证（文档明确写了）；窗口模式只对 `fake-host` 验证过，真实 Rust host 没有 C1–C7。
- 真机主控渲染目前仍是 PixelMap + Canvas，XComponent 原生路径会崩溃，默认禁用。
- bundleName 仍是临时调试身份 `art.twinasset.dsh`，依赖本机 debug 证书，正式发布前必须换。

### 2.3 `Y:\pico-desktop`（PICO）

**做得好的地方：**

- 91 个 JVM 单测全部通过（本次实测），覆盖协议、UDP 可靠性、relay、窗口模式、目录、会话证词、relay 信封。
- 账号会话链路已经用真实目录 + 真实 host + 真实 relay 验证；direct/relay 两条路径都能显示画面。
- 窗口模式客户端完整：能力探测、列表、选择、CAPTURE_RECT、返回桌面、超时、跨显示器禁选。
- 文档 `p2p-transport-spec.md` 和 `window-mode-spec.md` 是三个仓库里最细的传输/窗口协议资料。

**关键缺口/风险：**

- **仓库只有 1 个提交**；当前 22 个修改 + 11 个新增全部未提交。远程 HEAD 还是旧架构（TCP 路径阶梯、手动地址/密码入口），和当前工作区差异巨大。
- 文档互相矛盾：`docs/p2p-transport-spec.md` 头部写“direct-only，已移除 relay/tcp”，`AGENTS.md` 又写“已恢复 relay 兜底”；`verification-2026-12-04.md` 也写“已移除 relay_udp”。新协作者无法判断哪份是现行行为。
- 真实被控端的窗口模式不存在；窗口模式只在 `FakePeerServer` 上验证。
- 视频/音频未实现；真实 host 必须 `--video off`，否则客户端只认块模式。

## 3. 已经做对的地方（要保留）

1. **基础互操作是真的跑通了**：PICO/Harmony 都能连真实 Rust host，direct/relay 都能出画面；账号会话的 HMAC 转录标签三端一致。这不是纸上架构。
2. **测试文化已经建立**：Rust 339 个测试、Kotlin 91 个、Harmony 33 个；fake peer/fake relay/fake host 都有。现在缺的是跨语言契约测试，不是从零建测试。
3. **文档记录了真实的坑**：字节序、Selector 阻塞、zstd AAR、Harmony 权限、relay 打洞失败条件等。这些是宝贵资产。
4. **“先改 Rust，再同步 Kotlin，最后鸿蒙”的规则已经写进文档**。问题不是没有规则，而是没有机制强制执行。

## 4. 关键问题（按优先级）

### P0-1 协议事实源正在漂移：窗口模式只有客户端

- PICO 和 Harmony 都实现了 `WINDOW_LIST(0x33)/SELECT_WINDOW(0x34)/CAPTURE_RECT(0x35)/FRAME_RATE(0x36)`，但 Rust `lrc-proto` 里一个都没有；Rust host 收到 0x36 只会走“未知消息”分支，记一条 warning 后丢弃。
- 窗口规范明确写了“**不提升协议版本号**；能力由是否收到 `WINDOW_LIST` 判定；1 秒内没收到就认为不支持”。这等于把“功能发现”寄托在时序上，而不是协议协商上。
- 结果：两个客户端的窗口功能目前是“死功能”，只能对着 fake host 演示；一旦 Rust host 以后补上，客户端又可能因为 1 秒超时/旧版本兼容出现新的边界问题。

**建议：** 把 0x33–0x36 正式并入 `lrc-proto`（即使 host 还没实现，至少要有类型/编解码/单测），并把“能力探测”改为显式能力位。窗口模式是当前最值得先做的垂直切片。

### P0-2 没有能力协商，媒体开关靠命令行

- Rust host 默认 `--video auto`、`--audio on`；移动端不支持视频/音频，联调命令必须显式带 `--video off`（PICO 的联调命令也带 `--audio off`）才能稳定工作。
- PICO/Harmony 连接后会无条件发 `FRAME_RATE(0x36)`，老 Rust host 不认识；虽然只记 warning 不崩，但说明“协议向前兼容”目前靠“未知消息被丢弃”的副作用。
- 没有 feature bits，host 无法知道对面是“块模式客户端”“支持窗口的客户端”还是“支持 HEVC 的客户端”。

**建议：** 增加 `CLIENT_CAPS(0x08) / HOST_CAPS(0x09)`（详见 §6）。旧 host 不认识 0x08 会丢弃，新客户端超时后回退旧行为；旧客户端不发 0x08，新 host 就按“仅块模式、无音频/视频/窗口”处理。这样既向后兼容，又能让移动端不再依赖命令行开关。

### P0-3 大量 WIP 未提交，远程 HEAD 不代表现状

- PICO：1 个提交；22 个修改、11 个新增未提交；`TcpLink.kt` 在工作区被删除，但远程 HEAD 还在；`AGENTS.md` 改了 156 行。别人 clone 下来看到的是旧架构。
- Rust：12 个修改 + 3 个新增未提交，Linux IME/物理键/面板显示切换还在工作区。
- Harmony：干净，是三个仓库里唯一“提交状态 = 可协作状态”的。

**影响：** 无法 code review、无法 bisect、无法复现实验、无法打 tag；三个人（或未来的你）同时改会直接冲突。

**建议：** 先把 WIP 按主题拆成小提交并推送；再打一个 `pre-collab` tag。PICO 尤其要优先，因为它的远程 HEAD 和当前架构已经相反。

### P0-4 规格/文档分散且互相矛盾

- 最详细的传输/窗口规范在 PICO 仓库，而不是协议源头 Rust 仓库；Rust `DESIGN.md` 是 M1 基线；Harmony 文档 `01` 又是对前两者的二次总结。三份文档各自演化。
- PICO 的 `p2p-transport-spec.md` 写 direct-only，`AGENTS.md` 写 relay 已恢复，`verification-2026-12-04.md` 写移除 relay——同一仓库内自相矛盾。
- 文档大量使用 `D:\lrc`、`Y:\pico-desktop` 绝对路径；换机器、CI、协作者环境直接失效。
- 没有单一入口说明“先读什么、怎么构建、怎么联调、当前支持矩阵”。

**建议：** 建立 `spec/` 作为唯一协议真相源；平台文档只保留平台差异；所有跨仓引用改相对路径/环境变量；把历史内容移到 `docs/history/`，现行文档头部统一加“状态/日期/适用版本”。

### P1-5 没有 CI、tag、发布矩阵；Rust 有时序 flaky

- 三仓都没有 `.github/workflows`、没有 tag、没有统一发布清单。
- 本次 Rust 全量测试出现一次 `lrc-udp::wan_like_amplification_stays_low` 失败；该用例单独跑通过。它依赖 45ms 单向延迟代理和并行负载，属于时序敏感测试，不是稳定红灯，但会破坏“测试全绿”的信任。
- Kotlin 91 个测试本次全绿；Harmony 本次未重跑，文档记录 33/33。

**建议：** 先加最小 CI（Rust Windows + Ubuntu、PICO JDK17），Harmony 用 self-hosted/nightly；对 `lrc-udp` 的时序测试单独串行或改成确定性代理；所有 tag 走 `protocol-vX.Y` + `app-vX.Y` 两条线。

### P1-6 账号/目录/设备文案三份实现

- `SessionAuth`、`DirectoryClient`、`AccountPrefs`、`DeviceCatalog` 在 Rust/Kotlin/ArkTS 各有一份；注释都写着“逐函数对齐”。
- 目录协议不是 JSON，是“HTTPS 表单 + 制表符行 + 逐字段百分号编码”；这类手写协议最容易在边界（空字段、UTF-8、房间号 u32、错误码）上漂移。
- 设备状态文案（可连接/正在准备/被控已关闭/使用中/离线）三端各写一遍，产品上要求一致，但没有任何共享断言。

**建议：** 不一定要共享代码（平台 HTTP 栈不同），但必须共享**契约测试向量**和**状态文案表**。用同一组登录/心跳/allocate 请求响应样例跑三端。

### P1-7 平台能力边界没有产品化

- HarmonyOS 被控端受输入注入、后台、采集帧率限制；PICO 只有主控；Linux 还在 X11/IME 深化。三端不是“功能对等”，但文档/路线图有时默认对等。
- 例如窗口模式：两个移动客户端都做了 UI，但 Windows host 没做；这是“客户端先行”的典型浪费。反过来，Rust 的视频/音频能力移动端又完全用不上。

**建议：** 明确“平台 × 角色 × 能力”矩阵，路线图按“垂直切片”推进：每个功能必须包含 host + 至少一个真实客户端 + 契约测试，才算完成。

### P1-8 发布身份、端点、安全基线未收口

- PICO 包名 `com.example.lrcdesktop.p3c9f2a17`、Harmony bundleName `art.twinasset.dsh` 都是临时身份；Harmony 依赖本机 debug 证书，不能正式发布。
- 目录/信令端点硬编码为 `118.24.79.47`（Rust 是编译期 env，Kotlin/ArkTS 是常量）；没有 dev/staging/prod 配置。
- 当前 relay 媒体是明文 UDP；HMAC 只做身份认证，不做媒体加密。自用/可信 VPS 可接受，对外发布需要排期 DTLS/QUIC 或应用层加密。
- 登录 token 在 PICO 存 SharedPreferences，Harmony 存 preferences；未统一到 Keystore/HUKS/凭据管理器。

**建议：** 发布前单独做一轮“身份/签名/端点/凭据/加密”收口，不要和协议重构混在一起。

### P2-9 能力缺口（不是当前协同的阻塞项）

- 移动端多显示器只有协议编解码，没有 UI；剪贴板三端都没有；移动端键盘/滚轮/右键不完整。
- PICO 真机 60fps、输入回放、1 小时内存未验证；Harmony XComponent 渲染仍实验性。
- 这些是产品深化项，建议等协议/窗口/账号三条主线稳定后再排。

### P2-10 代码复用边界不清

- 三份协议/传输/目录代码在万行量级；手工同步的成本会随功能增长而上升。
- 但不建议现在把移动端重写成 Rust：UDP 状态机、解码、渲染都是平台热路径，JNI/NAPI 迁移风险和收益不成正比。
- 建议共享“契约 + 测试 + 工具”，代码共享只从纯函数/非热路径开始评估（见 §5）。

## 5. 建议的目标架构

### 5.1 原则：契约共享 > 代码共享

| 层 | 是否共享 | 做法 |
|---|---|---|
| 线格式/消息 ID/握手/能力位 | **必须共享** | `spec/PROTOCOL.md` + 机器可读 vectors；三端各自实现，测试同一组字节 |
| UDP 参数/ACK/NACK/relay 信封 | **必须共享** | 规范 + 向量；实现可保留各语言版本 |
| 目录 HTTP 契约/错误码/设备文案 | **必须共享** | 请求/响应样例 + 文案表 |
| 编解码（zstd/JPEG/调色板） | 契约共享，实现不共享 | 各平台原生实现；用交叉解码测试锁格式 |
| 采集/渲染/输入注入/UI | 不共享 | 平台适配层，各自演进 |
| 纯函数（proto 编解码、HMAC 转录、目录解析） | 可选共享 | 中期可做 Rust C ABI + JNI/NAPI，先测量再决定 |
| UDP 状态机/热路径 | 不建议现在共享 | 平台 socket/线程模型差异大，保持原生 |

### 5.2 目标仓库布局（单仓）

```
lrc/
├─ crates/                 # 现有 Rust core + desktop（尽量不搬）
├─ apps/
│  ├─ pico/                # 现有 Kotlin/Gradle 工程
│  └─ harmony/             # 现有 ArkTS/DevEco 工程
├─ spec/
│  ├─ PROTOCOL.md          # 线格式、消息表、握手、UDP、relay、目录
│  ├─ CAPABILITIES.md      # 能力位、版本规则
│  ├─ vectors/             # 二进制/HTTP/HMAC 测试向量
│  └─ rfcs/                # 协议变更提案
├─ tools/                  # fake peer、interop lab、release
├─ docs/                   # 平台矩阵、互操作、发布
└─ Cargo.toml              # 仍作为 Rust workspace 根
```

**为什么建议单仓：** 协议改动可以一次 PR 改完 Rust/Kotlin/ArkTS + vectors；CI 一次跑三端；issue/roadmap/release 只有一个入口。对个人/小团队，收益大于仓库体积成本。

**过渡期（不建议等单仓）：** 在 Rust 仓库建 `spec/`，用 `tools/sync-spec.ps1` 把 `spec/` + vectors 同步到两个 app 仓库；等下一次稳定发布再迁单仓。不要为了“规范”先拆第四个仓库。

### 5.3 协议治理

建议写进 `spec/PROTOCOL.md` 的硬规则：

1. **消息 ID 只增不改**；废弃 ID 保留，不复用。
2. **同一协议版本内只做向后兼容的追加**：新消息、新可选字段、未知消息忽略；字段顺序/宽度/字节序不变。
3. **破坏性变更必须升 `PROTO_VERSION`**；窗口模式这种“新增可选能力”不应靠 1 秒超时探测。
4. **能力位优先于版本号**：客户端/服务端各自声明支持的可选特性；老端不认识就回退。
5. **协议变更 DoD**：`lrc-proto` 类型/编解码/单测 + `spec` 文档 + vectors + Rust 参考实现 + 至少一个客户端互操作 + 发布说明，缺一不可。
6. **禁止客户端单方面定义消息 ID**；如果先做客户端原型，也必须先在 `spec` 占位并在 Rust 侧补类型。

### 5.4 测试与 CI

**三层测试：**

1. **单元测试**：保留现有 Rust/Kotlin/ArkTS 测试。
2. **Conformance（新增，最高优先级）**：同一组 vectors 在三端解码/编码，断言字节完全一致。覆盖：
   - 所有消息（含 0x33–0x36、0x08/0x09）
   - 握手/账号 HMAC 转录（固定 secret/nonce/route 的期望 HMAC）
   - UDP 分片/ACK/NACK/信封
   - relay 信令
   - 目录请求/响应/错误码/UTF-8/空字段
3. **Interop（新增）**：真实进程级互操作，至少覆盖矩阵：

| # | 场景 | 期望 |
|---|---|---|
| 1 | Rust host ↔ Rust client（TCP/UDP direct/relay） | 基线不回归 |
| 2 | Rust host ↔ PICO（direct/relay，账号） | 出画面、输入 |
| 3 | Rust host ↔ Harmony（direct/relay，账号） | 出画面、输入 |
| 4 | Rust host ↔ PICO/Harmony（窗口模式） | WINDOW_LIST/CAPTURE_RECT/FULL/输入 origin |
| 5 | Rust host ↔ 旧客户端（无 caps） | 自动块模式、无音频/视频、不崩 |
| 6 | 新客户端 ↔ 旧 host（无 caps） | 回退块模式、窗口入口隐藏 |

**CI 建议：**

- Rust：Windows + Ubuntu，`cargo test --workspace --locked`；`lrc-udp` 时序测试串行。
- PICO：JDK 17，`gradlew testDebugUnitTest`；Android SDK 缓存。
- Harmony：DevEco CLI 在 self-hosted Windows 或 nightly；至少跑 `hvigorw test`。
- Spec：vectors 变更时三端 conformance job 必须全绿。
- 设备相关（真机打洞、窗口、输入）放 nightly/手动，不阻塞每个 PR。

### 5.5 发布与版本

- 协议版本与 App 版本分开：
  - `protocol-v1.1.0`：窗口模式 + 能力协商
  - `desktop-v0.2.0`、`pico-v0.2.0`、`harmony-v0.2.0`
- 每个 Release 附 `RELEASES.md` 矩阵：App 版本 / 协议版本 / 支持特性 / 对应 core commit。
- 产物走 GitHub Releases + SHA256；不要把 `dist/`、APK、HAP 提交进仓库（Rust 当前 `dist/` 未忽略，需要补）。
- 发布构建必须 clean：禁止 `-dirty` 版本对外；用 `git describe --tags --dirty` 检查。
- 正式包名/签名：
  - PICO：替换 `com.example.lrcdesktop.p3c9f2a17`
  - Harmony：替换 `art.twinasset.dsh`，申请自有证书
  - 桌面端：确定安装器/升级策略

## 6. 能力协商草案（建议先评审再实现）

保持 `PROTO_VERSION=1` 不变，新增两条可选消息；客户端在鉴权成功后主动发，服务端只在收到时回复。老端不认识就丢弃，新端超时回退。

```
CLIENT_CAPS (0x08)  C → H
  u32 feature_bits
  u16 max_fps
  u16 max_block_size
  u8  codec_mask        # bit0 LOSSLESS, bit1 JPEG, bit2 RAW, bit3 H264, bit4 HEVC
  u8  audio_mask        # bit0 Opus

HOST_CAPS (0x09)    H → C
  u32 feature_bits
  u16 max_fps
  u16 max_block_size
  u8  codec_mask
  u8  audio_mask
```

建议 feature bits：

| bit | 名称 | 含义 |
|---|---|---|
| 0 | WINDOW_MODE | 支持 0x33–0x36 与 C1–C7 |
| 1 | MULTI_DISPLAY | 支持 DisplayList/SelectDisplay |
| 2 | AUDIO_OPUS | 支持 Opus 音频帧 |
| 3 | VIDEO_H264 | 支持 H.264 VideoAu |
| 4 | VIDEO_HEVC | 支持 HEVC VideoAu |
| 5 | KEYBOARD | 支持键盘事件 |
| 6 | IME | 支持输入法/Unicode 文本 |
| 7 | CLIPBOARD | 支持剪贴板（未来） |
| 8 | FRAME_RATE_HINT | 支持 0x36 帧率提示 |
| 9 | VIEW_ONLY | host 只投屏/协助，不接收远程控制（HarmonyOS host） |

**行为规则：**

- 老客户端不发 caps → host 按“仅块模式、无音频/视频/窗口、无多屏”处理；不要默认推视频/音频。
- 新客户端发 caps，host 在 300ms 内回 `HOST_CAPS`；未收到则客户端按 legacy 处理。
- host 只在客户端声明 `WINDOW_MODE` 时发 `WINDOW_LIST`；客户端只在 host 声明时显示窗口入口。
- host 只在客户端声明 `AUDIO_OPUS` 时启动音频；视频同理。
- host 在 `HOST_CAPS` 声明 `VIEW_ONLY` 时，客户端隐藏/禁用键鼠入口，显示“仅观看/协助”。
- 这样可以直接去掉“必须 `--video off`”的隐式契约，同时不破坏老版本。

> 注意：这是一条新消息，不是修改 `ClientHello`；因此不需要升 `PROTO_VERSION`。如果未来要改 `ClientHello` 字段，再升 v2。

## 7. 分阶段路线图

> 注：以下为 2026-12-05 决策前的通用版本；自用、单仓、移动视频/音频、HarmonyOS 投屏/协助四项决策后的顺序以 §9–§10 为准。

### 第 0 周：收口（1–2 天）

| # | 任务 | 验收 |
|---|---|---|
| 1 | PICO WIP 按主题拆提交并推送 | `git status` 干净；远程 HEAD = 当前架构 |
| 2 | Rust WIP 拆提交/分支（Linux IME 与面板显示切换分开） | 可回滚；不混在协议改动里 |
| 3 | 打 `pre-collab` tag | 三仓各有一个可复现基线 |
| 4 | 修 PICO 文档 direct-only/relay 矛盾 | 现行文档只有一种说法 |
| 5 | 建 `spec/PROTOCOL.md`、`spec/CAPABILITIES.md`、`spec/vectors/` 骨架 | 三仓都能引用 |

### 第 1–2 周：P0 垂直切片

| # | 任务 | 验收 |
|---|---|---|
| 6 | 0x33–0x36 进 `lrc-proto` + 单测 | Rust 能编解码窗口消息 |
| 7 | Rust host 实现 C1–C7（先 W-A 裁剪式） | PICO/Harmony 真机选窗口→CAPTURE_RECT→FULL→输入 origin |
| 8 | `CLIENT_CAPS/HOST_CAPS` + 媒体开关 | 移动端不传 `--video off` 也不收视频/音频 |
| 9 | 三端 conformance vectors | 同一组字节三端全绿 |
| 10 | PICO/Harmony 接真实 host 窗口联调 | 至少一端真机通过；另一端至少模拟器/回环 |

### 第 3–6 周：协同基础设施

| # | 任务 | 验收 |
|---|---|---|
| 11 | 跨端账号流程测试（Windows/PICO/Harmony） | 登录→设备列表→allocate→连接→active/disconnected |
| 12 | CI：Rust + PICO；Harmony nightly | PR 必须全绿 |
| 13 | 修 Rust `wan_like_amplification_stays_low` 时序 flaky | 连续 20 次全绿或串行稳定 |
| 14 | `RELEASES.md` + tag 规范 | 首个三端 release candidate |
| 15 | 包名/签名/端点配置收口 | 不依赖临时身份和硬编码 IP |

### 第 2–3 个月：目标态

| # | 任务 | 说明 |
|---|---|---|
| 16 | 单仓迁移 | `git subtree` 保留历史；旧仓归档只读 |
| 17 | 评估共享 Rust core | 只从 proto/目录/HMAC 纯函数开始；不做 UDP/渲染重写 |
| 18 | 移动端视频/音频 | 先能力协商，再接 MediaCodec/AVCodec |
| 19 | 多屏/剪贴板/键盘 | 按产品优先级 |
| 20 | 媒体加密决策 | 对外发布前必须拍板 |

**验收指标：**

- 三端 conformance 100%；
- 互操作矩阵 6/6；
- 主分支无未提交 WIP；
- 发布产物可复现、带 tag/SHA256；
- 文档只有一个协议入口，无绝对路径、无自相矛盾。

## 8. 第一周建议直接做的 10 件事

1. 在 PICO 建分支提交当前 WIP（账号/目录、relay 恢复、窗口模式测试分开），推送。
2. 在 Rust 建分支提交 Linux IME/物理键/面板显示切换，推送。
3. 给三仓各打一个 `pre-collab` tag（Harmony 已有干净提交，可直接打）。
4. 把 PICO `p2p-transport-spec.md` 的 direct-only 头改成“relay 已恢复；TCP 已移除”，历史段落移到 `docs/history/`。
5. 在 Rust 建 `spec/PROTOCOL.md`，先把现有消息表 + 字节序 + 握手 + UDP + relay + 目录写全。
6. 在 `lrc-proto` 补 0x33–0x36 类型/编解码/单测（先不实现 host）。
7. 在 `lrc-proto` 加 `ClientCaps/HostCaps` 类型/编解码/单测。
8. 在 Rust host 实现 W-A 窗口裁剪（WINDOW_LIST/SELECT_WINDOW/CAPTURE_RECT/FRAME_RATE + 输入 origin）。
9. 把 PICO/Harmony 现有 fake peer 场景整理成 `spec/vectors` + interop 脚本。
10. 加最小 CI：Rust Windows/Ubuntu + PICO JDK17；Harmony 先做 nightly/手动。

## 9. 决策记录（2026-12-05）

| # | 决策 | 对方案的影响 |
|---|---|---|
| 1 | **自用** | 媒体加密、正式签名、商店合规从 P0 降为 P2；保留目录 TLS、HMAC、token 不落日志；优先“自己用顺手” |
| 2 | **接受单仓** | 目标布局改为 `crates/ + apps/pico + apps/harmony + spec/`；迁移提前到第 1 周，避免在旧仓做窗口/视频大改 |
| 3 | **移动端视频/音频要做** | 从 P2 提前为独立 12 周工作流；先能力协商，再 H.264/Opus，HEVC 后置；块模式保留兜底 |
| 4 | **HarmonyOS 被控 = 投屏/协助** | 不做全量输入注入；host 声明 `VIEW_ONLY`；客户端显示“仅观看/协助”；无障碍注入降为实验项 |

## 10. 决策后的修订路线

### 10.1 单仓迁移（第 1 周）

> 2026-12-05 已执行：`monorepo-migration` 分支完成 `apps/pico`、`apps/harmony` 的 subtree 导入，三端构建验证通过。

先提交/推送三仓 WIP，打 `pre-monorepo` tag，再迁移。目标布局：

```
D:\lrc\
├─ crates\              # 现有 Rust core + desktop
├─ apps\
│  ├─ pico\             # 从 Y:\pico-desktop 导入
│  └─ harmony\          # 从 C:\Projects\lrc 导入
├─ spec\                # 协议/能力/vectors
├─ tools\               # 跨仓工具
└─ docs\
```

- 用 `git subtree` 保留历史；不要直接 `cp -r` 覆盖（会丢历史/误带构建产物）。
- 迁移前先处理：PICO 的 `local.properties`、Harmony 的 `build-profile.json5` 都是本地/签名文件，不进入仓库。
- 迁移后分别验证：`cargo test --workspace`、`apps/pico/gradlew testDebugUnitTest`、`apps/harmony` 的 `hvigorw assembleHap`。
- 详细命令与回滚方案见 `docs/MONOREPO-MIGRATION.md`。

### 10.2 移动端视频/音频（12 周）

| 周 | 任务 | 验收 |
|---|---|---|
| 1–2 | 能力协商；PICO/Harmony 解码器可用性 spike（H.264、Opus） | `CLIENT_CAPS/HOST_CAPS` 生效；两端能拿到首帧 H.264 |
| 3–5 | PICO：MediaCodec H.264 → Surface；Opus → AudioTrack | 真实 Rust host 连续 30 分钟，音画同步，块模式可回退 |
| 6–8 | Harmony：AVCodec H.264 → Surface/XComponent；Opus 播放 | 真机 720p/1080p，延迟/CPU 可接受 |
| 9–10 | 自适应码率、丢帧/关键帧请求、窗口模式与视频互切 | 弱网自动降档；切窗口不黑屏 |
| 11–12 | 真机稳定性、功耗/发热、文档与回归 | PICO/Harmony 各一份验收记录 |

范围控制：**先 H.264，HEVC 后置；先全桌面视频，窗口模式暂时保持块模式**；音频先 Opus，平台解码器不可用再评估内置 libopus。视频/音频都必须保留“块模式兜底”，不能把移动端锁死在视频路径上。

### 10.3 HarmonyOS 被控：投屏/协助

- 只做屏幕采集 + 块级差分/zstd + 观看；不做向其他应用注入输入。
- `HOST_CAPS` 增加 `VIEW_ONLY`；客户端收到后隐藏/禁用键鼠入口，状态栏显示“仅观看”。
- 验收：PC/PICO 能看到 Harmony 屏幕，稳定 8–15fps（先用 screenshot；要 30fps 再上 AVScreenCapture），前台稳定；不承诺远程操作其他应用。
- 无障碍注入代码保留为实验开关，不再作为 P0 里程碑。

### 10.4 修订后的优先级

- **P0（第 1–2 周）**：单仓迁移 → `spec/` + conformance → 能力协商 → Rust host 窗口 C1–C7。
- **P1（第 3–8 周）**：PICO 视频/音频 → Harmony 视频/音频 → Harmony 投屏/协助 + `VIEW_ONLY`。
- **P2（第 9–12 周）**：HEVC、媒体加密（自用可选）、多屏/剪贴板、发布打磨。

> 12 周内同时做两端视频/音频 + 窗口 host 偏紧。建议 PICO 先行（Spatial 场景收益最大），Harmony 复用同一套 caps/vectors/测试；如果时间冲突，Harmony 视频可顺延 2–4 周。

---

## 附录：关键证据索引

- Rust 协议版本/消息表：`crates/lrc-proto/src/lib.rs`、`crates/lrc-proto/src/message.rs`
- Rust host 默认媒体开关：`crates/lrc-host/src/cli.rs`
- Rust host 未知消息处理：`crates/lrc-host/src/session.rs`
- PICO 窗口能力探测/帧率提示：`app/src/main/java/com/example/lrcdesktop/p3c9f2a17/net/LrcSession.kt`
- PICO 窗口规范：`docs/window-mode-spec.md`（§5.6、§8）
- PICO direct-only 文档矛盾：`docs/p2p-transport-spec.md`、`AGENTS.md`、`docs/verification-2026-12-04.md`
- Harmony 窗口模式/对端缺口：`docs/04-状态与里程碑.md`、`entry/src/main/ets/net/LrcSession.ets`
- Harmony 账号未真实验证：`docs/04-状态与里程碑.md`
- 三端账号证词：`crates/lrc-transport/src/account.rs`、`SessionAuth.kt`、`SessionAuth.ets`
- 三端目录客户端：`crates/lrc-directory/src/lib.rs`、`DirectoryClient.kt`、`DirectoryClient.ets`
