# lrc for HarmonyOS —— 鸿蒙版自研远控（主控 + 投屏/协助）

> **2026-12-05 已迁入单仓**：本文件中的 `D:\lrc` 指仓库根，`Y:\pico-desktop` 指 `apps/pico`，本仓库指 `apps/harmony`。历史命令里的绝对路径仅作背景。

`D:\lrc`（Rust 服务端/协议）与 `Y:\pico-desktop`（Kotlin/PICO 客户端）的 **HarmonyOS 移植版**。
同一个 App 两种角色：**主控端**连别人的电脑看桌面，**被控端**把本机屏幕推给别人。

- 协议源头：`D:\lrc\crates\lrc-proto`、`lrc-udp`、`lrc-relay`、`lrc-directory`
- 端到端参照：`Y:\pico-desktop`（Kotlin，`net/` 目录一对一映射到本仓库 `entry/src/main/ets/net/`）

## 文档

**手机控制电脑**　连接后点底部「横屏」或「键盘」。收起工具栏后点右下角「工具」恢复。单窗口按键需要同步升级 Windows 或 Linux X11 主机，旧主机可返回整桌面使用键盘。[屏幕方向、软键盘和真机验证](docs/05-手机横屏与键盘.md)

| 文档 | 内容 |
|---|---|
| [01-两个项目的分析](docs/01-两个项目的分析.md) | 两个参考项目做了什么、线格式/握手/可靠 UDP/信令/目录的完整拆解 |
| [02-鸿蒙架构](docs/02-鸿蒙架构.md) | 分层、和 Kotlin 版的三个根本差异、ArkTS 踩坑、构建与调试 |
| [03-双角色可行性](docs/03-双角色可行性.md) | **鸿蒙能做什么/不能做什么**：采集权限、输入注入的硬约束、后台常驻、签名 |
| [04-状态与里程碑](docs/04-状态与里程碑.md) | 已实测的证据（截图/帧）、性能数字、下一步优先级、已知问题 |

## 状态一览

| 角色 | 状态 | 证据 |
|---|---|---|
| 主控（鸿蒙看 Windows 桌面） | ✅ 模拟器 **1920×1080 · 30fps**；✅ 真机 Mate 70 Pro+ **1920×1080 · UDP 中继** | `artifacts/shot-stream.jpeg`、`artifacts/real-controller2.jpeg` |
| 被控（Windows 侧看鸿蒙屏幕） | ✅ 已实测 **握手通过 + 收到 7 帧 JPEG（8fps/2930kbps）** | `artifacts/host-frame2.jpg` |
| 输入回放（被控端真正操作其他应用） | ⚠️ 受阻于系统权限，见 03 §2 | — |
| 真机帧率（动态内容） | ⏳ host 推 30fps，手机渲染 ~4fps（瓶颈：PixelMap 整帧上传），见 04 §5.3 | — |
| 真机装包 | ✅ 需签名；当前用本机 debug 证书（bundle 临时改为 `art.twinasset.dsh`），见 04 §5.1 | — |
| 被控端块级差分 + zstd 无损 | ✅ **真机验证**：整帧 200 块仅 44KB，1200 块解压校验 0 失败，见 04 §12.2 | — |
| 单元测试 | ✅ 20 个用例本地全通过（Wire/UdpWire/RelayEnvelope/BlockDiff），见 04 §7.3 | — |
| 原生批量哈希/编码 | ✅ 每帧 2 次 NAPI 调用，见 04 §8.1 | — |
| 自适应码率 | ✅ 按客户端 ACK 速率调 fps/质量，见 04 §8.2 | — |
| 无障碍输入注入 | ✅ 已落地并装到真机（系统识别为 accessibility 扩展），⏳ 需启用服务后实测，见 04 §8.3 | — |
| ZSTD_CCtx 复用 | ✅ 被控端编码复用压缩上下文，见 04 §9.1 | — |
| XComponent 原生渲染 | ⚠️ 实验性：真机会崩溃，已改为 `lrc.native=force` 才启用；Canvas 仍是主路径，见 04 §12.4 | — |
| 主控端窗口模式 | ✅ **真机全链路验证**：列表/选择/CAPTURE_RECT/视口切换/输入回传，见 04 §12.1 | `artifacts/real-window-final3.jpeg` |
| 单元测试 | ✅ **31 个**用例本地全通过（含窗口模式协议与 UTF-8），见 04 §10.3 | — |

## 目录

```
entry/src/main/ets/net/     协议 + 传输 + 会话（主控 LrcSession / 被控 LrcHost）
entry/src/main/ets/pages/   双角色 UI
entry/src/main/cpp/         NAPI 块解码（vendored zstd 1.5.6）
tools/fake-controller.mjs   假主控端，验证被控端用
docs/                       分析与架构文档
artifacts/                  实测截图与被控帧
```

## 构建 & 装到模拟器

在 DevEco Studio 中打开本目录，使用 HarmonyOS 6.0.2（API 22）。若还没有本机 `build-profile.json5`，请复制 `build-profile.template.json5` 为同名配置文件。真机安装须在 Signing Configs 里配置与当前包名匹配的签名。保留已有签名，勿提交证书和口令。

```powershell
$env:DEVECO_SDK_HOME = 'C:\Program Files\Huawei\DevEco Studio\sdk'
$env:JAVA_HOME       = 'C:\Program Files\Huawei\DevEco Studio\jbr'
& 'C:\Program Files\Huawei\DevEco Studio\tools\hvigor\bin\hvigorw.bat' `
    --mode module -p module=entry@default -p product=default assembleHap --no-daemon

hdc install -r entry\build\default\outputs\default\entry-default-unsigned.hap
hdc shell aa start -a EntryAbility -b com.example.lrc
```

> 模拟器接受未签名 HAP；真机需要签名证书（见 03 §6）。

## 联调（本机，不依赖公网账号）

```powershell
# 1) relay + 被控（Windows 侧，来自 D:\lrc）
D:\lrc\target\release\lrc-relay.exe --udp 0.0.0.0:7801 --stats
D:\lrc\target\release\lrc-host.exe --password 1234 --audio off --video off --stats `
    --signal 127.0.0.1:7801 --room 1234 --p2p relay

# 2) 让鸿蒙 App 当主控，连 relay（模拟器访问宿主机用 10.0.2.2）
hdc shell aa start -a EntryAbility -b com.example.lrc `
    --ps lrc.signal 10.0.2.2:7801 --ps lrc.room 1234 --ps lrc.password 1234

# 3) 或让鸿蒙 App 当被控，用假主控验收（PC 侧）
hdc shell aa start -a EntryAbility -b com.example.lrc `
    --ps lrc.role host --ps lrc.signal 10.0.2.2:7801 --ps lrc.hostroom 1234 --ps lrc.password 1234
node tools/fake-controller.mjs --signal 127.0.0.1:7801 --room 1234 --password 1234 --frames 7
```

## 约束

- 线格式以 `D:\lrc\crates\lrc-*` 为准；**改协议先改 Rust，再同步 Kotlin，最后同步这里**。
- 消息层与信令层是**小端**，可靠 UDP 是**大端**，不要混用。
- 打洞在同 NAT/对称 NAT 下不可能成功，必须保留 2s 后降级 relay 的兜底。
