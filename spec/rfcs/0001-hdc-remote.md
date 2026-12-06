# RFC 0001: HDC 远控通道（Windows → HarmonyOS）

- 状态：Draft
- 日期：2026-12-05
- 作者：lrc
- 目标协议版本：不改变 lrc-proto（v1）
- 影响端：Windows 控制端（lrc-panel）；不涉及 Rust host / PICO / Harmony App 协议

## 1. 摘要

为 Windows 控制 HarmonyOS 手机新增一条独立于 lrc-proto 的 HDC 远控通道：
通过 hdc 端口转发使用设备系统 uitest + hosScrcpy 投屏服务获取 H.264 流，并通过 uitest agent 注入触摸/鼠标。
规范见 [HDC-REMOTE.md](../HDC-REMOTE.md)。

## 2. 动机

当前 HarmonyOS 被控端存在三个硬限制：

1. AVScreenCapture 每次创建都弹系统“允许录屏”，无法作为常驻远控；
2. 采集 6s 无帧时回退 screenshot，实测只有约 6fps；
3. 能力声明 VIEW_ONLY，Windows 只能看不能控。

调研结论：

- 向日葵 HarmonyOS NEXT 官方仅支持控制端，不支持手机被控；
- ToDesk 声称支持 HarmonyOS NEXT 被控，但仍依赖“录屏授权 + 无障碍”，无法绕过系统授权；
- 华为多屏协同是系统级分布式能力，不开放第三方 API；
- 系统签名 HAP（如鸿镜）可无提示采集+注入，但零售机无法获得签名/白名单；
- HDC + hosScrcpy + uitest 已被开源项目（hnscrcpy、dsh-hos-scrcpy）在零售机验证：无需 root、无需白名单，可 30–60fps 投屏并注入输入。

## 3. 线格式

- 不新增、不修改任何 lrc-proto 消息 ID / 字段 / 能力位。
- 视频：hdc fport → gRPC <code>ScrcpyService/onStart</code>，H.264 Annex-B。
- 输入：hdc fport → uitest agent JSON-RPC（touchDown/Move/Up、鼠标键、滚轮），按键走 <code>hdc shell uinput</code>。
- 详细字段、状态机、错误码、兼容矩阵见 spec/HDC-REMOTE.md。

## 4. 兼容性

- 老客户端/老 host：完全无影响，不感知该通道。
- 新控制端连老设备：按 uitest 版本门禁，不支持则报 E_UNSUPPORTED 并回退 App 通道。
- 是否需要 caps/feature bit：否（独立传输，不进入 ClientCaps/HostCaps）。
- 是否需要升 PROTO_VERSION：否。

## 5. 测试向量

- 无新增 spec/vectors（非 lrc-proto）。
- 验收用例：HDC-REMOTE.md §9 H1–H9（USB/无线、旋转、静止、锁屏、重连、多设备、长稳、错误注入）。
- 回归：现有 Rust/PICO/Harmony 单测保持通过；功能开关关闭时行为与现在完全一致。

## 6. 实现计划

1. Windows 端 HdcBridge：发现设备、版本检查、推送 server/agent、fport、进程清理；
2. VideoClient：gRPC 流 + H.264 解码 + 旋转/尺寸跟随；
3. InputClient：坐标映射、节流、uitest RPC + uinput 按键；
4. UI：设备列表增加“HDC 远控”入口、许可提示、错误提示；
5. 真机验收 H1–H9，回填实测数据。

## 7. 风险与回滚

- 华为 hosScrcpy/hdc 组件许可：仅个人研究；商用需授权（UI 必须提示）。
- 依赖开发者模式与 hdc：非开发者用户不可用。
- 锁屏黑屏、系统升级导致变体失效：明确提示 + 版本门禁 + 回退 App 通道。
- 回滚：功能开关关闭，删除该通道 UI 入口即可；不影响现有协议与版本。

## 8. 备选方案

| 方案 | 不采用原因 |
| --- | --- |
| App 内 AVScreenCapture + 无障碍输入 | 每次录屏授权；后台/锁屏受限；只能做协助，不是真远控 |
| 系统签名 HAP（鸿镜路线） | 零售机无系统签名/白名单 |
| HDC 截图轮询（snapshot_display） | 帧率低、带宽差，仅适合排障 |
| 华为多屏协同 API | 系统级，不开放第三方 |
