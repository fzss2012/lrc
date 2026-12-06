# lrc 开发指南（工程规范 v1）

> 状态：2026-12-05。适用于 crates/、apps/pico、apps/harmony、spec/ 的所有改动。
> 目标：让一个人（或未来的协作者/AI）在 10 分钟内知道“改哪里、怎么验证、怎么发布”。

## 1. 先读什么

按顺序：

1. spec/PROTOCOL.md：线格式与行为契约。
2. spec/CAPABILITIES.md：能力协商与 legacy 行为。
3. docs/PLATFORM-ROADMAP.md：长期路线与当前阶段。
4. docs/COLLABORATION.md：三仓合并前的分析与决策记录。
5. 本文件：工程流程与规范。

冲突时以 spec/ 和 crates/lrc-proto 为准；平台文档只描述差异。

## 2. 仓库结构

    D:/lrc/
      Cargo.toml                 Rust workspace 根
      crates/                    proto/udp/relay/directory/transport/host/client/panel...
      apps/pico/                 PICO Kotlin/Gradle 工程
      apps/harmony/              HarmonyOS ArkTS/DevEco 工程
      spec/                      协议、能力、vectors、RFC
      docs/                      规划、协作、迁移、部署、使用
      scripts/                   桌面端验收/测量脚本
      tools/                     跨仓工具（后续）

应用自己的 docs/tools 留在 apps/* 下；根 tools 只放跨仓工具。

## 3. 环境准备

### 3.1 通用

- Windows 10/11 x64。
- Git for Windows（需要 git subtree）。
- Node.js 24（Harmony fake host 用到内置 zstd）。
- PowerShell 7。

### 3.2 Rust

- Rust 1.82+，MSVC toolchain。
- Visual Studio Build Tools（C++ 桌面开发）。
- Windows SDK（DXGI/D3D11/WinHTTP）。
- 首次构建：

    cd D:/lrc
    cargo build --release -p lrc-panel -p lrc-host -p lrc-client

### 3.3 PICO

- JDK 17（JDK 25 会挂 AGP）。
- Android SDK 35；compileSdk/minSdk 35。
- Spatial BOM 6.3.4；AGP 8.13.2；Kotlin 2.1.20。
- local.properties 指向本机 SDK（不提交）。

### 3.4 HarmonyOS

- DevEco Studio 6.1.1；SDK 6.0.2(22) 兼容级别。
- build-profile.json5、local.properties 在本机准备，均不提交。
- 真机需要签名；当前使用本机 debug 证书，正式发布前换自有证书。

## 4. 构建与测试

### 4.1 Rust

    cd D:/lrc
    cargo test --workspace --locked
    cargo test -p lrc-udp -- --test-threads=1
    cargo build --release -p lrc-panel -p lrc-host -p lrc-client

注意：

- lrc-udp 的 wan_like_amplification_stays_low 依赖 45ms 代理和负载，CI/并发下可能 flaky；单独跑用 --test-threads=1。
- cargo test 全量目标 <15 分钟；单 crate 应 <2 分钟。
- 不要为了过测试放宽阈值；先确认是测试环境还是实现问题。

### 4.2 PICO

    cd D:/lrc/apps/pico
    $env:JAVA_HOME = 'C:/Program Files/Microsoft/jdk-17.0.18.8-hotspot'
    ./gradlew.bat testDebugUnitTest
    ./gradlew.bat assembleDebug

- 纯 JVM 单测不依赖设备；FakePeerServer/FakeRelayServer 走 loopback。
- 真机/模拟器安装：adb install -r app/build/outputs/apk/debug/app-debug.apk。
- 不要提交 local.properties、build/、dist/、APK。

### 4.3 HarmonyOS

    cd D:/lrc/apps/harmony
    $env:DEVECO_SDK_HOME = 'C:/Program Files/Huawei/DevEco Studio/sdk'
    $env:JAVA_HOME = 'C:/Program Files/Huawei/DevEco Studio/jbr'
    & 'C:/Program Files/Huawei/DevEco Studio/tools/hvigor/bin/hvigorw.bat' --mode module -p module=entry@default -p product=default assembleHap --no-daemon

- 本地单测在 entry/src/test；结果文件 entry/.test/default/intermediates/test/coverage_data/test_result.txt。
- 真机安装：hdc install -r entry/build/default/outputs/default/entry-default-signed.hap。
- NAPI 类型：libentry.so 的默认导入在严格模式下会被当成 any；调用点必须显式标注返回类型。
- 不要提交 build-profile.json5、local.properties、build/、.hvigor/。

### 4.4 联调

    target/release/lrc-relay.exe --udp 0.0.0.0:7801 --stats
    target/release/lrc-host.exe --password 1234 --audio off --video off --stats --signal 127.0.0.1:7801 --room 1234 --p2p direct
    target/release/lrc-client.exe --signal 127.0.0.1:7801 --room 1234 --password 1234 --p2p direct

- 打洞失败会自动降级 relay_udp；看到 path=relay_udp 不等于 bug。
- 同 NAT/对称 NAT 下打洞物理上可能失败，必须保留 relay 兜底。
- 移动端（PICO/Harmony）不声明视频/音频能力，被控端按 caps 自动不启动编码器/音频回环——
  **不再需要给 host 加 --video off**；--video/--audio 仍可作为本机强制开关。
- 窗口模式真实桌面验收（C1–C7 + 老客户端兼容）：

    powershell -NoProfile -ExecutionPolicy Bypass -File scripts/verify-window-host.ps1

### 4.5 conformance（三端同一组向量）

    cargo run -p lrc-conformance -- verify --dir spec/vectors   # Rust 参考实现
    node scripts/gen-vectors-ets.mjs                            # 重新生成 Harmony 常量（改向量后）
    cd apps/pico && ./gradlew.bat testDebugUnitTest             # PICO 单测内含 conformance

- 向量在 spec/vectors/，是线格式的唯一事实来源；改协议先改向量（见 §6）。
- 本机没有 Harmony 工具链时，只能保证生成物可复现（CI 的 vectors-sync 任务校验）。

### 4.6 CI 与发布

- .github/workflows/ci.yml：Rust Windows 全量、Rust Ubuntu 共享核心、PICO JDK17、向量同步、
  self-hosted Windows 桌面窗口验收（变量 WINDOWS_DESKTOP_RUNNER=true 才跑）。
- .github/workflows/harmony-nightly.yml：Harmony 单测走 self-hosted（变量 HARMONY_RUNNER=true）。
- 发布：

    powershell -NoProfile -ExecutionPolicy Bypass -File scripts/release.ps1 -Version 0.2.0-rc.1

  产出 dist/lrc-<ver>-win64(.zip)、pico/harmony 产物（工具链缺失则 SKIP）、SHA256SUMS、
  RELEASE-<ver>.md；把条目补进 RELEASES.md。

## 5. 架构边界

### 5.1 核心与平台

| 层 | 位置 | 共享方式 |
|---|---|---|
| 线格式/能力 | crates/lrc-proto + spec | 三端各自实现，同一组 vectors |
| 可靠 UDP/relay | crates/lrc-udp、lrc-relay | 规范 + 各语言实现 |
| 目录/账号 | crates/lrc-directory、lrc-transport | 规范 + 各语言实现 |
| 采集/渲染/输入/UI | apps/* 与桌面 crates | 不共享，平台适配 |
| 编解码 | lrc-codec / Kotlin / ArkTS native | 契约共享，实现不共享 |

### 5.2 不做什么

- 不把 UDP 状态机/渲染热路径抽成跨语言共享库（收益低、风险高）。
- 不让某个客户端单方面定义消息 ID。
- 不为“代码统一”重写已经稳定的 Kotlin/ArkTS 热路径。
- 不在协议里复用已废弃 ID。

## 6. 协议变更流程

任何跨端改动必须走完：

1. 写 RFC：spec/rfcs/NNNN-标题.md（模板见 spec/rfcs/0000-template.md）。
2. 改 spec：PROTOCOL.md / CAPABILITIES.md。
3. 加 vectors：spec/vectors/。
4. 改 crates/lrc-proto：类型/编解码/单测。
5. 改 Rust host/client 参考实现。
6. 改至少一个客户端（Kotlin 或 ArkTS），跑通互操作。
7. 另一个客户端同步，跑 conformance（cargo run -p lrc-conformance -- verify；
   PICO 直接读 spec/vectors；Harmony 先 node scripts/gen-vectors-ets.mjs 再跑单测）。
8. 更新 release notes（RELEASES.md）并在 CI 全绿后打 tag。

DoD 缺一不可。禁止“先合客户端，Rust 以后补”。

### 6.1 版本规则

- 当前 PROTO_VERSION = 1。
- 追加消息/可选字段/能力位：不升版本，但必须有 caps 或未知消息忽略。
- 改字段顺序/宽度/握手：升 v2。
- 窗口模式 0x33–0x36 是 v1 可选扩展；C1 的 1 秒探测只保留给老端兼容。
- 新能力优先用 caps，不用“等某消息”猜。

### 6.2 字节序

- 消息层：小端。
- 可靠 UDP：大端。
- relay 媒体信封：字节流，不参与端序。
- 窗口 id/尺寸：消息层小端。
- 测试必须覆盖边界值和负坐标。

## 7. 编码规范

### 7.1 Rust

- 新代码先 cargo fmt；不要顺手格式化无关文件。
- 生产路径不 unwrap/expect；错误用 Result/thiserror/anyhow，日志带上下文。
- 协议边界检查长度/上限/UTF-8；不信任对端。
- 共享状态用 Arc/Atomic/Mutex，避免长持锁。
- 单测放同文件 cfg(test)；跨 crate 场景放 tests/。
- 日志级别：info 关键状态，debug/trace 细节；不要打印 token/secret/密码。

### 7.2 Kotlin

- 包名保持 com.example.lrcdesktop.p3c9f2a17（正式发布前再改）。
- net/ 不依赖 Android API，保证 JVM 单测可跑；Android API 放 content/UI。
- 网络线程/Selector 模型保持现状；不要为了“现代化”改协程大重构。
- UI 只用 SpatialUI + PicoTheme；禁止 Material/Material3。
- 异常分类：认证/链路/目录；错误文案与 Windows 面板一致。
- 测试用 FakePeerServer/FakeRelayServer/LoopbackUdpPair；不要依赖真实设备。

### 7.3 ArkTS

- 严格模式：不允许 any/unknown；NAPI 调用点显式标注返回类型。
- 不允许 str[i] 索引；用 charAt。
- import 必须在所有语句前。
- Uint8Array/ArrayBuffer 边界要 slice 成独立缓冲，避免 udp.send 覆盖。
- 窗口标题用 net/Utf8.ets，不用系统 util（PC 单测不可用）。
- NAPI 类型改动后必须跑 assembleHap 全量编译，不能只看增量缓存。
- 平台能力用 try/catch 降级；不要假设 API 一定存在。

### 7.4 文档

- 协议/能力写 spec/；平台差异写 apps/*/docs；规划写 docs/。
- 跨仓引用用相对仓库根的路径；示例命令可以在开头写一次工作区根，不要把绝对路径散落到正文。
- 不提交签名材料、token、密码、local.properties。
- 文档里的命令要能直接复制执行；过时命令移到 docs/history 或标注历史。

## 8. 测试规范

### 8.1 分层

1. 单元测试：纯函数、编解码、状态机、目录解析。
2. Conformance：同一组 vectors 三端 encode/decode 字节一致。
3. 互操作：真实进程/loopback fake peer，至少覆盖矩阵。
4. 设备：真机/模拟器，窗口/输入/音视频/长时。
5. 浸泡：30 分钟/1 小时会话，内存/句柄/丢帧。
6. 安全：非法长度、超大字段、坏 UTF-8、未知消息、重放/限流。

### 8.2 互操作矩阵

| # | 场景 | 期望 |
|---|---|---|
| 1 | Rust host ↔ Rust client | 基线不回归 |
| 2 | Rust host ↔ PICO | direct/relay/账号/窗口 |
| 3 | Rust host ↔ Harmony | direct/relay/账号/投屏 |
| 4 | 老客户端 ↔ 新 host | 块模式、无音视频、不崩 |
| 5 | 新客户端 ↔ 老 host | 300ms 回退、窗口入口隐藏 |
| 6 | 窗口模式 | 列表/选择/CAPTURE_RECT/FULL/输入 origin |

### 8.3 Flaky 政策

- 时序敏感测试（lrc-udp）单独串行；不要长期 ignore。
- 设备相关放 nightly/手动，不阻塞每个 PR。
- 失败先复现 3 次；记录环境/日志；不要用“重跑通过”掩盖。

## 9. CI 与发布

### 9.1 CI

- Rust：Windows + Ubuntu，cargo test --workspace --locked。
- PICO：Ubuntu + JDK17 + Android SDK，gradlew testDebugUnitTest。
- Harmony：self-hosted Windows 或 nightly，hvigorw test/assembleHap。
- Spec：vectors 变更时三端 conformance 必须全绿。
- 路径过滤：crates/、apps/pico、apps/harmony、spec/ 分别触发。

### 9.2 发布

- 协议版本：protocol-v1.x；应用版本：desktop-v0.x / pico-v0.x / harmony-v0.x。
- 每个 release 附 RELEASES.md：应用版本/协议版本/特性/core commit。
- 构建必须 clean：git describe --tags --dirty 不能带 dirty。
- 产物走 GitHub Releases + SHA256；仓库不提交 dist/APK/HAP。
- 签名/包名：PICO 临时 applicationId、Harmony 临时 bundleName 发布前必须替换。
- 回滚：保留上一个 release 和预发布 tag；旧仓库在验证前不删。

## 10. 平台约束

### 10.1 Windows

- DXGI Desktop Duplication；锁屏/UAC/切换用户会 ACCESS_LOST，必须挂起重试，不能结束会话。
- SendInput 受 UIPI 限制；高完整性窗口拒绝输入时提示一次，不要无限重试。
- DPI/多屏/负坐标：窗口/输入/光标统一用物理像素 + origin。
- 窗口模式先做 W-A 裁剪式；W-B 窗口级采集后续。

### 10.2 Linux

- 只支持 X11；Wayland 未支持，不要承诺。
- IBus 输入法会吃掉 XTEST 按键；会话期间切 ASCII 引擎，结束还原。
- 打包/依赖（X11、NVENC、ffmpeg）在目标发行版验证。

### 10.3 HarmonyOS

- 被控定位投屏/协助：screenshot/AVScreenCapture + VIEW_ONLY；不做全量输入注入。
- 后台常驻、采集帧率、签名是硬约束；验收必须真机。
- NAPI 严格模式：显式类型；全量编译；不要依赖增量缓存。
- 账号模式需真实账号验证后才能标“完成”。

### 10.4 PICO

- 仅主控端；Spatial SDK + SpatialUI；无 Material。
- 视频用 MediaCodec H.264 → Surface；音频 Opus → AudioTrack；先 spike 再排期。
- 真机/模拟器性能差异大；验收以真机为准。

## 11. 调试与排障

- Rust：$env:RUST_LOG='info'；--stats；lrc-relay --stats；抓 path/direct/relay、rtt、loss、mode。
- PICO：logcat -s lrc；JVM 单测；FakePeerServer。
- Harmony：hdc shell hilog；tools/fake-host.mjs；uitest dumpLayout。
- 网络：先确认 relay 可达、房间一致、密码/授权一致；再看打洞；最后看防火墙/NAT。
- 画面：先确认握手尺寸与帧尺寸一致；再确认块坐标/视口；最后看解码。
- 输入：确认坐标是视口局部坐标；被控端加 origin；UIPI/无障碍权限单独排查。

## 12. 安全基线

- 目录只走 HTTPS；token 只在 TLS 请求体；不写日志/不落到命令行。
- 会话 HMAC 必须绑定角色/会话/握手/路由；secret 只用于本次会话。
- 当前 relay 媒体明文；自用可信 VPS 可接受；外部分享前必须评估加密。
- 不提交签名材料、密钥、token、local.properties、build-profile.json5。
- 发布前检查：依赖审计、最小权限、错误信息不泄露 secret。

## 13. 协作流程

- 主干 master 始终可构建；功能用短分支；合并前跑对应测试。
- 提交信息：type(scope): summary；type 用 feat/fix/docs/test/chore/refactor。
- 一个提交只做一件事；协议改动必须带 spec/vectors。
- PR 模板：
  - 改了什么/为什么
  - 影响的端（Rust/PICO/Harmony）
  - 协议/兼容性影响
  - 测试命令与结果
  - 设备/环境
  - 文档更新
- 单人开发也建议走 PR/分支，保留检查点。
- 每个功能必须有“host + 至少一个客户端 + 契约测试”的垂直切片，才算完成。

## 14. 模板

- RFC：spec/rfcs/0000-template.md。
- PR 清单：见 §13。
- Release 清单：
  - 三端构建通过
  - conformance/互操作矩阵通过
  - 版本/tag/RELEASES.md
  - 产物 SHA256
  - 回滚点保留
  - 文档更新

## 15. 常见坑

1. 小端/大端混用：消息层小端，UDP 大端。
2. 一个 UDP 数据报 = 一条消息；不要加长度前缀。
3. 窗口标题按字节截断会切坏 UTF-8；按字符边界。
4. ArkTS 的 NAPI 默认导入可能是 any；显式类型。
5. 移动端视频/音频未实现时 host 默认会推；必须 --video off --audio off 或 caps 门控。
6. PICO 的 p2p 文档曾写 direct-only，但代码已恢复 relay；以 spec/ 和代码为准。
7. 不要提交 local.properties、build-profile.json5、dist/、APK/HAP。
8. 旧构建缓存可能掩盖 ArkTS 错误；改 NAPI/类型后跑全量 assembleHap。
9. 同 NAT/对称 NAT 打洞失败是物理限制；保留 relay 兜底。
10. 不要用绝对本机路径写文档/脚本。

## 16. 完成定义（DoD）

一个改动完成，必须同时满足：

- 代码：实现 + 错误处理 + 日志。
- 测试：对应单测/回归；协议改动有 vectors。
- 兼容：老端行为明确；caps/legacy 路径验证。
- 文档：spec/平台文档/README 更新。
- 验证：至少一个真实/loopback 端到端；设备相关标注环境。
- 提交：commit 信息清晰；无构建产物/密钥；CI 绿。
- 发布：如需发布，版本/tag/RELEASES.md/校验和齐全。
