# HDC 远控通道实现说明（Windows → HarmonyOS）

> 状态：2026-12-05 已实现并通过真机链路验证（视频 + 输入）。
> 规范：[../spec/HDC-REMOTE.md](../spec/HDC-REMOTE.md)
> 代码：crates/lrc-hdc（库 + 两个 exe）、crates/lrc-panel（入口 UI）、scripts/verify-hdc.ps1。

## 1. 实现范围

| 规范组件 | 实现位置 | 说明 |
| --- | --- | --- |
| HdcBridge | crates/lrc-hdc/src/hdc.rs、assets.rs、ports.rs、session.rs | 设备发现、uitest 版本门禁、组件（server/agent .so）定位与推送、fport、daemon 起停、清理 |
| VideoClient | crates/lrc-hdc/src/grpc.rs、proto.rs、h264.rs、decoder.rs | h2 手写 gRPC（onStart/onRequestIDRFrame/onEnd）、protobuf 解析、Annex-B 组帧、SPS 解析、FFmpeg H.264 解码 |
| InputClient | crates/lrc-hdc/src/uitest.rs、input.rs + session 控制线程 | uitest agent JSON-RPC（同步、串行、2s 超时、节流）、uinput 按键、uitest uiInput 文本注入、坐标映射 |
| UI | crates/lrc-panel/src/ui.rs「HDC 远控」区块 + crates/lrc-hdc/src/bin/lrc-hdc-viewer.rs | 面板入口、许可提示（E_LICENSE）、设备列表、独立远控窗口（D3D11 呈现 + 鼠键/按键/文本） |
| 诊断/验收 | crates/lrc-hdc/src/bin/lrc-hdc.rs、scripts/verify-hdc.ps1 | list / probe / control 子命令 |

本通道独立于 lrc-proto：没有新增消息、没有改 PROTO_VERSION，不影响现有账号/App 通道。

## 1.1 路线 A 决策：HDC = 「真远控」模式，账号/P2P = 「App 内被控」模式

Windows 控制器里同时保留两条到 HarmonyOS 的通道，在**同一个设备列表**里并列展示（HDC 设备行带「（HDC 真远控，需要开发者模式）」后缀，账号/App 设备保持原样；规范 §1.3）：

| 模式 | 面板入口 | 依赖 | 能力 | 适用 |
| --- | --- | --- | --- | --- |
| **HDC 真远控**（本轮实现） | 面板设备列表里的「（HDC 真远控，需要开发者模式）」行；选中后点「打开远控窗口」 | hdc + 设备开发者模式 + hosScrcpy 组件 | 视频 + 触摸/鼠标 + Home/Back/电源/音量 + 文本；不依赖手机 App 前端 | 零售机真远控 |
| **App 内被控**（账号 / P2P） | 面板上方「我的其他电脑（App 内被控，仅观看）」 | 账号目录 + 手机 App 登录并「允许被控」 | VIEW_ONLY 投屏/协助，不注入输入 | 协助/观看、无开发者模式时 |

HDC 通道的数据流（与路线 A 完全对应）：

```text
面板选中「（HDC 真远控，需要开发者模式）」行 → 点「打开远控窗口」
  → lrc-hdc-viewer（Win32 + D3D11，复用 lrc-render / lrc-video 解码）
      → HdcBridge：hdc list/shell/file send/fport，uitest 版本门禁，server 变体 md5 推送与回退
      → VideoClient：h2 手写 gRPC ScrcpyService/onStart → ReplyMessage → Annex-B H.264
                    → FFmpeg 解码 BGRA → Presenter 上屏
      → InputClient：uitest agent JSON-RPC（touch/mouse/wheel）+ hdc shell uinput（Home/Back/电源/音量）
```

真实链路已验证（Windows 面板 → 手机，PLA-AL10 / HarmonyOS 7.0.0.111 / uitest 7.0.0.1）：
面板设备列表发现「（HDC 真远控，需要开发者模式）」行 → 选中并打开远控窗口（标题「投屏中」，D3D11 呈现手机实时画面）→ 在窗口内点击手机图标，手机立即响应（触摸注入生效）。

### 1.2 健壮性：残留 fport / 投屏 daemon 清理（本轮实测问题）

反复起停（尤其控制端被强杀）会在设备端留下大量：
- `fport` 规则（一次实测残留 30+ 条指向 `localabstract:uitest_socket/scrcpy_grpc_socket`）；
- `uitest start-daemon ... --extension-name` 投屏进程（一次实测 10+ 个，抢同一个 abstract socket）。

表现是 `gRPC 建流超时（10s）` + 重连。修复（crates/lrc-hdc）：
- Preparing 前先按 `ps -ef` 解析 **所有** extension-name 投屏进程并 `kill -9`（不再依赖设备端 grep/awk 管道）；
- 解析 `hdc fport ls`，移除本机 SN 名下指向 uitest/scrcpy socket 的残留规则；
- 启动 server 的存活校验排除 `sh -c` 包装行，避免把启动命令本身误判成 daemon 已就绪。

## 2. 组件（Huawei hosScrcpy / hdc）从哪来

组件**随仓库内置**（个人自用/研究，见根目录 `THIRD-PARTY-NOTICES.md`；禁止商用/再分发）：

- `tools/hos-scrcpy/hosScrcpy-1.0.20-beta.jar`：HDC 真远控设备侧 server/agent 组件；
- `tools/hdc/hdc.exe` + `libusb_shared.dll`（hdc 3.2.0d）：HDC 连接工具（`NOTICE.txt` 为华为 SDK 许可声明原文）。

查找顺序（先仓库内置，后本机其它来源）：

1. 显式参数 `--assets` / `--hdc`；
2. `LRC_HOS_SCRCPY_DIR` / `LRC_HOS_SCRCPY_JAR` / `LRC_HDC`；
3. exe 同目录 `hos-scrcpy/`（jar）、`hdc-assets/`（.so）、`hdc/hdc.exe`；
4. 源码树/发行包沿 exe 目录向上 5 层的 `tools/hos-scrcpy`、`tools/hdc`；
5. `%LOCALAPPDATA%\lrc\hdc-assets\` 缓存（jar 解压结果，自动生成）；
6. DevEco Testing / Hypium 插件目录（如本机安装）。

找到 jar 后自动解压 server/agent .so 到缓存目录并算 md5（按 md5 跳过重复推送）；找不到时报 `E_COMPONENT`。
发行包（`scripts/release.ps1`）会把 `tools/hos-scrcpy`、`tools/hdc` 拷到 exe 同级，因此解压即用、无需配环境变量。

首次使用 HDC 远控会展示规范 §6 要求的使用提示（面板/窗口各一次），未接受则阻止启动（E_LICENSE）。

## 3. 怎么用

面板：`lrc-panel.exe` → 底部「HDC 远控（需要开发者模式，内置华为组件仅限个人研究）」→ 刷新设备 → 选中设备 → 打开远控窗口。
功能开关（规范 §11 回滚）：设置 `LRC_HDC_OFF=1` 后面板隐藏 HDC 入口，其他通道完全不受影响。

命令行：

```
lrc-hdc list [--json]
lrc-hdc control --sn <SN> [--tap X,Y] [--key home|back|power|vol+|vol-|recent|enter|backspace|tab|up|down|left|right] [--rotate landscape|portrait] [--text "..."] --accept-license
lrc-hdc probe   --sn <SN> [--seconds N] [--save-frame frame.bgra] [--tap X,Y] --accept-license
lrc-hdc-viewer --sn <SN> [--title 名称]
```

`probe` 走完整 Discovering→Preparing→Streaming 并等首帧；`--save-frame` 输出 BGRA 原始像素 + `.dim`（宽x高），
可用 Pillow 转 PNG 目检：`Image.frombytes('RGBA', (w,h), data, 'raw', 'BGRA')`。

## 4. 实测结论（2026-12-05，PLA-AL10 / HarmonyOS 7.0.0.111，hdc 3.2.0d，uitest 7.0.0.1，无线调试）

- 设备发现/版本门禁：`lrc-hdc list` 正常；uitest 7.0.0.1 走 ≥6.0.2.1 分支。
- 输入：agent 变体 `uitest_agent_1.2.3.so`（≥1.2.0 → localabstract:uitest_socket），
  touchDown/Up JSON-RPC 与 `uinput -K -d 1 -u 1`(Home) 均生效。
- 视频：server 变体 **`libscrcpy_server_unix_6.8-20260801.z.so` 可用**（日志 `Server Listening on Unix Abstract Socket: scrcpy_grpc_socket`，
  `video encoder was successfully started`），首帧 1316×2832 BGRA 解码成功并可转 PNG 目检。
  6.9 变体在本机 uitest 上因 protobuf ABI 不匹配加载失败（`UntypedMapBase::ClearTableImpl` 符号缺失），
  实现按「新→旧」逐个尝试变体，第一个能起的即采用；其它 ROM 若 6.9 可用会自动选中 6.9。
- gRPC 线格式（实测，反编译+抓包校正了规范里的猜测）：
  - `ReplyMessage.payload` 是 **field 3**（不是 1），每个 map entry 为 key=1/value=2；
  - `ParamValue.valBytes` 是 **field 5**；`pts`/flags/len 走 map 里其它 key；
  - 实现对所有 length-delimited 字段做 map-entry 尝试，兼容不同 server 版本。
- 首个 gRPC 消息一般先给 SPS/PPS（可变尺寸），随后 IDR/P 帧；本机 server 的 onRequestIDRFrame 实测为空实现，
  所以「静止画面」完全靠初始 GOP/用户操作触发新帧（规范 §4.1：静止无帧 ≠ 断流）。

## 5. 状态机 / 超时 / 清理（对应规范 §3）

- 状态：Idle→Discovering→Preparing→Streaming→{Degraded|Reconnecting}→Closing→Idle（state.rs 有迁移合法性单测）。
- 超时：Discovering 3×5s、Preparing 15s 预算、首帧 10s（超时先请求 IDR，锁屏则提示等待，否则 E_NO_VIDEO）、
  30s 无帧 → Degraded、60s 无帧 → 先探活（设备在线 + 控制 daemon 存活）；健康则保持 Degraded（静止画面），不误判重连。
- gRPC 重连 3 次失败后重建 server；重建失败 2 次后报 E_GRPC。
- 清理：fport rm 全部本会话端口 → kill 本通道拉起的 `--extension-name` daemon → 本会话拉起的 uitest daemon 才 stop/兜底 kill
  （`uitest stop-daemon` 在本机 7.0.0.1 不存在，按规范「尽力」+ kill 兜底）。
- 端口：36000–36999 随机分配、冲突重试 10 次、fport 只绑 127.0.0.1。

## 6. 验收矩阵（规范 §9）

| 编号 | 场景 | 结果 | 证据/说明 |
| --- | --- | --- | --- |
| H1 | USB + 解锁 | ✅（输入+视频） | 本机为无线设备，等价路径 H2 全程实测；视频首帧见 §4，输入见 control 命令 |
| H2 | 无线调试 | ✅ | `hdc list targets` → SN `192.168.124.10:35963`；probe 全程通过 |
| H3 | 旋转 | ⚠️ 部分 | SPS 变化重建解码器/窗口尺寸已实现（h264/decoder 单测）；`Driver.setDisplayRotation` 在本机 agent 1.2.3 返回成功但屏幕未转（需物理旋转/其他 ROM 验证） |
| H4 | 静止画面 | ✅（逻辑） | 30s→Degraded、60s→探活健康则保持、恢复操作后回 Streaming；真机 60s 静默未跑满 |
| H5 | 锁屏 | ⚠️ 部分 | 探测走 `hidumper -s 3302`，本机返回不可解析 → 按未知处理（提示分支存在，未真机验证解锁恢复） |
| H6 | 断线重连 | ✅（逻辑） | 真机多次触发 gRPC 重连/重建 server 路径（日志可见）；无线拔插未测 |
| H7 | 多设备 | 未测 | 只有一台设备；端口每会话随机、清理按本会话端口列表执行 |
| H8 | 长稳 | 未测 | 多次起停无残留 fport/daemon（每次 probe 后复查）；30 分钟浸泡待排期 |
| H9 | 错误注入 | ✅ | 变体 ABI 不匹配时返回 E_DAEMON 并带 Dlopen 原因（实测列出 5 个候选）；版本过低/模拟器路径有单测 |

## 7. 已知限制

- 华为 hosScrcpy/hdc 组件不随仓库分发；商用需华为授权（规范 §10）。
- 不同 ROM 的 uitest 可能与某个 server 变体 ABI 不匹配：实现会逐个回退，但需要至少一个可用变体；全部失败报 E_DAEMON（带原因）。
- onRequestIDRFrame 在部分 server 版本是空实现：完全静止时可能长时间无帧，属于设备行为（规范 §4.1）。
- 锁屏探测依赖 `hidumper` 输出，ROM 差异大；探测失败时按「无帧 + 提示」兜底，不误导重连。
- 文本注入走 `uitest uiInput inputText`（设备 IME 通道，中文可用但比逐键慢）；按键走 uinput 子进程（~200ms/次）。
- Windows 呈现用 D3D11（lrc-render），鼠标坐标按「铺满拉伸」映射（与 lrc-client 同口径）。

## 8. 复现（本机）

```powershell
# 1) 组件（个人研究用，不提交）：把 hosScrcpy*.jar 放到任意位置
# 组件已内置 tools/（hosScrcpy jar + hdc），默认无需任何环境变量；
# 如需换版本：$env:LRC_HOS_SCRCPY_JAR = 'C:\path\hosScrcpy-*.jar'  或 $env:LRC_HDC = 'C:\path\hdc.exe'
# 2) 设备（开发者模式 + USB/无线调试）
cargo build -p lrc-hdc
target\debug\lrc-hdc.exe list
target\debug\lrc-hdc.exe control --sn <SN> --tap 658,1500 --key home --accept-license
target\debug\lrc-hdc.exe probe --sn <SN> --seconds 5 --save-frame frame.bgra --accept-license
# 3) 一键验收
powershell -NoProfile -File scripts/verify-hdc.ps1 -Sn <SN> -AcceptLicense
```

## 9. 回滚

- 运行时：`LRC_HDC_OFF=1` 隐藏面板入口；不启动 HDC 通道。
- 代码：删除 `crates/lrc-hdc` + 面板依赖/入口即可；lrc-proto、host、client、PICO/Harmony 均无改动。