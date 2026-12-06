# HDC 远控通道规范（Windows → HarmonyOS）

- 状态：Draft
- 版本：v1
- 日期：2026-12-05
- 影响端：Windows 控制端（lrc-panel）、HDC 桥接层、HarmonyOS 设备
- 参考实现：hnscrcpy / hosScrcpy 协议逆向 / dsh-hos-scrcpy（链接见 §12）

## 0. 术语与约定

| 术语 | 含义 |
| --- | --- |
| HDC | HarmonyOS Device Connector，hdc 可执行文件 + 本地 server（默认 8710） |
| 设备 | 已开启开发者模式、USB 调试或无线调试，并已被 <code>hdc list targets</code> 发现的 HarmonyOS NEXT 设备 |
| server | 设备侧 <code>libscreen_casting.z.so</code>（由 <code>uitest start-daemon</code> 拉起） |
| agent | 设备侧 uitest 注入 agent（<code>uitest_agent_*.so</code>），通过 JSON-RPC 注入触摸/鼠标 |
| 控制端 | Windows 端 lrc-panel 内的 HDC 通道实现 |
| 本文的 MUST/SHOULD/MAY | 按 RFC 2119 解释 |

本文描述的是**独立于 lrc-proto 的第三条传输通道**：不改变现有 UDP/relay 协议，也不改变 <code>PROTO_VERSION</code>。
它只解决“零售 HarmonyOS 手机被 Windows 真正远控”的场景。

## 1. 范围

### 1.1 目标

- Windows 端在**不安装 App、不需要手机每次点“允许录屏”**的前提下，实时查看并控制 HarmonyOS NEXT 手机。
- 视频：H.264 Annex-B，按屏幕变化推流，目标 30–60 fps，局域网/USB 延迟可接受。
- 输入：触摸（点/滑/长按）、鼠标左右中键、滚轮、Home/Back/电源/音量、文本输入。
- 会话可重连；设备旋转后画面与坐标自动跟随。
- 零售机可用：不需要 root、不需要改系统分区、不需要权限白名单。

### 1.2 非目标

- 不提供音频（hosScrcpy 无音频通道）。
- 不支持锁屏画面采集（系统安全限制，必须先解锁）。
- 不支持鸿蒙模拟器（server/agent 变体不匹配）。
- 不作为商业分发方案：内置 Huawei hosScrcpy 组件与 hdc 的再分发需华为授权。
- 不替代现有 App 内被控通道（账号/P2P 模式仍保留）。

### 1.3 与现有通道的关系

| 通道 | 用途 | 依赖 |
| --- | --- | --- |
| <code>direct_udp</code> / <code>relay_udp</code> | lrc 自研协议，App 被控/主控 | 账号 + 授权 |
| **HDC 远控（本文）** | 零售手机真远控 | 开发者模式 + hdc |
| App 内 VIEW_ONLY | 投屏/协助（零售 HarmonyOS 不开放第三方无障碍注入，实测无法变为可控制） | Harmony App |

控制端 MUST 在 UI 上明确标注“HDC 远控（需要开发者模式）”，不得与账号会话混淆。

## 2. 架构

<pre>
Windows lrc-panel
  ├─ HdcBridge（进程管理 / fport / 端口分配）
  ├─ VideoClient（gRPC over hdc forward，H.264 Annex-B）
  └─ InputClient（uitest agent JSON-RPC + uinput）
        │
        │ hdc（USB 或 hdc tconn 无线）
        ▼
HarmonyOS 设备
  ├─ /system/bin/uitest（系统自带）
  ├─ libscreen_casting.z.so（server，gRPC: ScrcpyService）
  └─ uitest_agent_*.so（agent，tcp:8012 或 localabstract:uitest_socket）
</pre>

### 2.1 组件职责

- **HdcBridge**：发现设备、检查版本、推送/校验 server 与 agent、分配本地端口、建立 fport、启动/停止 daemon、看门狗与重连。
- **VideoClient**：建立 gRPC 流、解析 <code>ReplyMessage</code>、按 Annex-B 组帧、上报分辨率/旋转、请求 IDR。
- **InputClient**：把 Windows 的鼠标/触摸/键盘事件映射成 uitest RPC 或 uinput 命令；串行化并节流。
- **设备侧**：不新增常驻 App；仅使用系统 uitest 与临时推送的 server/agent。

### 2.2 前提条件（MUST）

1. 设备已开启开发者模式与 USB 调试，或已通过 <code>hdc tconn &lt;ip&gt;:&lt;port&gt;</code> 建立无线调试。
2. <code>hdc list targets</code> 能看到目标设备序列号。
3. 设备未锁屏（锁屏时视频无像素，输入也可能被系统拦截）。
4. 设备 <code>/system/bin/uitest --version</code> ≥ 4.1.4.6；低于该版本 MUST 拒绝连接并提示升级系统。
5. 控制端进程有权限执行 hdc（内置或 PATH 中的 hdc）。

## 3. 连接与生命周期

### 3.1 状态机

<pre>
Idle
  └─(发现设备)→ Discovering
        └─(版本/权限检查通过)→ Preparing
              └─(server/agent 就绪 + fport 成功)→ Streaming
                    ├─(短时无帧)→ Degraded（保持会话，显示“静止/等待”）
                    ├─(流错误)→ Reconnecting（指数退避，最长 30s）
                    └─(用户停止/设备断开)→ Closing → Idle
</pre>

| 状态 | 超时 | 失败处理 |
| --- | --- | --- |
| Discovering | 5s | 重试 3 次，仍失败报 E_NO_DEVICE |
| Preparing | 15s | 清理端口与进程，报 E_PREPARE |
| Streaming | 无帧 30s | 进入 Degraded；60s 无帧触发重连 |
| Reconnecting | 单次 30s | 3 次失败后返回 Idle 并报错 |

### 3.2 启动流程（MUST）

1. **发现设备**：<code>hdc list targets</code>，选中目标 SN；无线设备 SN 形如 <code>ip:port</code>。
2. **版本检查**：<code>hdc -t &lt;sn&gt; shell /system/bin/uitest --version</code>，解析版本号并做兼容性判断（见 §8）。
3. **选择 server 变体**：按 uitest 版本选择 <code>libscrcpy_server_*.z.so</code>；若设备 <code>/data/local/tmp/libscreen_casting.z.so</code> 的 md5 已匹配则跳过推送。
4. **推送**：<code>hdc file send &lt;local&gt; /data/local/tmp/libscreen_casting.z.so</code>（以及 agent 变体）。
5. **启动 server**：
<pre>
uitest start-daemon singleness --extension-name libscreen_casting.z.so \
  -scale 1 -frameRate &lt;fps&gt; -bitRate &lt;bps&gt; -p 5000 -iFrameInterval &lt;ms&gt; &
</pre>
   uitest ≥ 6.0.2.1 时 server 监听 unix abstract <code>scrcpy_grpc_socket</code>，<code>-p 5000</code> 已废弃但可传。
6. **端口转发**：
   - uitest ≥ 6.0.2.1：<code>hdc fport tcp:&lt;D&gt; localabstract:scrcpy_grpc_socket</code>
   - 更老：<code>hdc fport tcp:&lt;D&gt; tcp:5000</code>
7. **启动 agent**（如未运行）：<code>uitest start-daemon singleness &amp;</code>，并按 agent 版本建立控制/布局/截图三条转发（本通道至少需要控制 socket）。
8. **点亮屏幕**：<code>hdc shell power-shell wakeup</code>；server 启动成功后应进入“禁止息屏”状态。
9. **建立 gRPC 流**：<code>ScrcpyService/onStart</code>（server-streaming），<code>maxInboundMessageSize=100MB</code>。
10. **首帧校验**：收到 SPS/PPS（首条消息可为 33B 合包）后进入 Streaming。

### 3.3 端口与进程管理（MUST）

- 本地端口 MUST 从 36000–36999 随机分配，冲突时重试，最多 10 次。
- fport MUST 在会话结束时移除：<code>hdc fport rm tcp:&lt;port&gt;</code>。
- 控制端退出/崩溃后 MUST 尽力执行 <code>hdc shell uitest stop-daemon</code>（仅停止本通道拉起的 daemon）。
- MUST NOT 并发启动同一设备的多个 server 实例；同一设备同一时刻只允许一个 HDC 会话。

### 3.4 重连

- 视频流断开时保留 agent 与控制端口，仅重建 gRPC 流；失败 3 次后再重建 server。
- 设备重新插拔/无线重连后，SN 可能变化（无线 SN 为 ip:port），按设备序列号或 USB 序列号重新匹配。
- 重连期间 UI MUST 显示“重连中（第 n 次）”与原因，禁止静默黑屏。

## 4. 视频通道

### 4.1 gRPC 服务

<pre>
service ScrcpyService {
  rpc onStart (Empty) returns (stream ReplyMessage);        // 视频流
  rpc onEnd (Empty) returns (ReplyEndMessage);              // 停止
  rpc onRequestIDRFrame (Empty) returns (ReplyEndMessage);  // 请求关键帧
}

message Empty {}
message ReplyMessage {
  map&lt;string, ParamValue&gt; payload = 1;
}
message ParamValue {
  bytes valBytes = 1; // 实际字段名为混淆后的变体，实现按反序列化结果读取
}
</pre>

- 每条 <code>ReplyMessage</code> = 一帧；<code>payload["data"].valBytes</code> 为 Annex-B H.264。
- 首条消息通常为 SPS+PPS（约 33B），随后 IDR/P 帧。
- 视频为设备原始分辨率；控制端负责缩放渲染。
- 设备按屏幕变化推流：静止时无帧属正常，控制端 MUST NOT 据此判定断流。
- 需要关键帧时 MUST 调用 <code>onRequestIDRFrame</code>，并限制频率（建议 ≤1 次/2s）。

### 4.2 解码与渲染

- 解码器 MUST 支持 H.264 Annex-B，不依赖额外 extradata。
- 收到 SPS/PPS 变化（旋转/分辨率变化）时 MUST 重建解码器，并按新宽高更新窗口与坐标映射。
- 首帧超时 10s → 报 E_NO_VIDEO；单帧解析失败最多跳过 3 帧，连续失败则重连。

### 4.3 视频参数

| 参数 | 默认 | 范围 | 说明 |
| --- | --- | --- | --- |
| frameRate | 30 | 1–60 | 设备编码上限 |
| bitRate | 8 Mbps | 1–50 Mbps | 按网络调整 |
| iFrameInterval | 2000 ms | 500–5000 | 关键帧间隔 |
| scale | 1 | 1–5 | 设备侧缩放；默认不缩放 |

## 5. 控制通道

### 5.1 uitest agent JSON-RPC

- 传输：裸 TCP（agent &lt;1.2.0，tcp:8012）或 unix abstract <code>uitest_socket</code>（agent ≥1.2.0），经 hdc fport 到本地端口。
- 编码：每条消息为 JSON，**无帧头**；**同步 RPC**：发一条、阻塞等一条响应。
- 通用结构：

<pre>
{"module":"com.ohos.devicetest.hypiumApiHelper","method":"Gestures",
 "params":{"api":"touchDown","args":{"x":600,"y":2000}}}
</pre>

| 能力 | api | args |
| --- | --- | --- |
| 触摸按下 | touchDown | {x,y} |
| 触摸移动 | touchMove | {x,y} |
| 触摸抬起 | touchUp | {x,y} |
| 鼠标左键 | ButtonLeftDown/Up、MouseMove | {x,y} |
| 鼠标右键 | ButtonRightDown/Up | {x,y} |
| 鼠标中键 | ButtonMiddleDown/Up | {x,y} |
| 滚轮 | AxisUp/AxisDown/AxisStop | {x,y} |
| 旋转 | Driver.setDisplayRotation | [0或1] |

### 5.2 按键注入（uinput）

- 按键不在 uitest 通道内，统一走：
<pre>
hdc -t &lt;sn&gt; shell uinput -K -d &lt;code&gt; -u &lt;code&gt;
</pre>
- 已标定的键码：

| 功能 | code |
| --- | --- |
| Home | 1 |
| Back | 2 |
| 电源 | 18 |
| 音量+ / 音量- | 按设备实测标定 |

- 文本输入：优先走 uitest agent 的文本注入能力；不可用时 MUST 提示“该设备不支持文本注入”，不得静默丢弃。

### 5.3 坐标映射（MUST）

- 视频帧坐标 (px, py)（左上原点）映射到设备屏幕坐标：
<pre>
x = px * deviceWidth  / frameWidth
y = py * deviceHeight / frameHeight
</pre>
- 旋转时以 server/SPS 上报的当前宽高为准，**不得**用连接时缓存的旧尺寸。
- 坐标 MUST 限制在 [0, deviceWidth-1] × [0, deviceHeight-1]。
- 高 DPI/缩放只影响渲染，不影响映射。

### 5.4 节流与顺序

- 指针移动 MUST 合并/节流到 ≤120 次/秒；触摸移动 ≤60 次/秒。
- 所有控制 RPC MUST 串行发送（单连接、单线程），收到响应后才能发下一条；超时 2s 视为失败。
- 连续 3 次 RPC 失败 → 重连控制通道；重连期间 MUST 丢弃未发送的移动事件，只保留最后一次按下状态。

## 6. 安全与隐私

- 仅连接本机 hdc server（127.0.0.1:8710）；MUST NOT 暴露公网监听。
- fport 仅绑定 127.0.0.1。
- 设备锁屏时 MUST 显示“请先解锁手机”，不得尝试绕过锁屏。
- 本通道不传输账号密码；设备授权依赖 hdc 调试授权。
- 控制端 MUST 在首次连接时展示“HDC 远控需要开发者模式，且内置华为组件仅限个人研究”的提示。
- 日志 MUST 脱敏：不记录屏幕内容、不记录用户输入文本。

## 7. 错误码

| 码 | 含义 | 处理 |
| --- | --- | --- |
| E_NO_DEVICE | hdc 未发现设备 | 提示检查 USB/无线调试与授权 |
| E_UNSUPPORTED | uitest &lt; 4.1.4.6 或变体不匹配 | 提示升级系统/换设备 |
| E_PUSH | server/agent 推送失败 | 清理后重试 1 次 |
| E_DAEMON | uitest start-daemon 失败 | 收集 hilog，提示重启设备 |
| E_FPORT | 端口转发失败 | 重新分配端口并重试 |
| E_GRPC | gRPC 建流失败 | 重建 server，最多 2 次 |
| E_NO_VIDEO | 10s 无首帧 | 请求 IDR；仍无帧则重连 |
| E_INPUT | 控制 RPC 连续失败 | 重连控制通道 |
| E_LOCKED | 锁屏 | 提示解锁 |
| E_LICENSE | 未接受许可提示 | 阻止启动 |

## 8. 兼容性矩阵

| uitest 版本 | server 变体 | agent | 转发方式 |
| --- | --- | --- | --- |
| &lt; 5.1.1.2 | libscrcpy_server1/2/3.z.so | 1.2.3 | tcp:8012 |
| 5.1.1.2–5.1.1.3 | libscrcpy_server_5.10-*.z.so | 1.1.3/1.1.5 | tcp:8012 |
| ≥ 6.0.2.1 | libscrcpy_server_unix_6.3.1/6.4/6.5-*.z.so | 1.1.12 | localabstract:scrcpy_grpc_socket / uitest_socket |
| 模拟器 | libscrcpy_server_emulator.z.so | — | 不支持（明确拒绝） |

- 版本判断 MUST 以设备实际 <code>uitest --version</code> 输出为准，不依赖系统版本号。
- md5 匹配失败时 MUST 重新推送对应变体；禁止混用变体。

## 9. 验收标准

| 编号 | 场景 | 通过条件 |
| --- | --- | --- |
| H1 | USB 连接 + 解锁 | 10s 内出画面，输入点击/滑动生效 |
| H2 | 无线调试（hdc tconn） | 与 H1 相同，允许 1 次重连 |
| H3 | 旋转 | 画面与坐标自动跟随，无需重连 |
| H4 | 静止画面 | 30s 无帧不误判断流；操作后 1s 内恢复 |
| H5 | 锁屏 | 明确提示解锁，不黑屏卡死；解锁后自动恢复 |
| H6 | 断线重连 | 拔插 USB/切换网络后 30s 内恢复 |
| H7 | 多设备 | 同一控制端可切换设备，端口/进程不串扰 |
| H8 | 长稳 | 连续 30 分钟操作，无崩溃/泄漏，fport 数不增长 |
| H9 | 错误注入 | uitest 版本过低/推送失败时错误码与提示正确 |

## 10. 许可与合规

- 本通道可复用 hnscrcpy 的 Apache-2.0 代码（保留署名）。
- 其中内置的 Huawei hosScrcpy jar 与 hdc 二进制**不在 Apache-2.0 范围内**，仅限个人学习/研究；商用 MUST 先取得华为授权。
- 控制端 UI/文档 MUST 保留上述声明。
- 本仓库为个人自用项目：内置组件放在 `tools/hos-scrcpy` 与 `tools/hdc`，仅供本机/个人设备研究使用，**禁止对外再分发或商用**（见根目录 `THIRD-PARTY-NOTICES.md`）。

## 11. 风险与回滚

| 风险 | 影响 | 缓解 |
| --- | --- | --- |
| 系统升级导致 uitest/server 变体失效 | 通道不可用 | 版本门禁 + 错误提示 + 回退 App 通道 |
| 华为组件许可 | 商用不可分发 | 仅个人使用；商用走系统签名/授权 |
| 锁屏/后台限制 | 无法远控 | 明确提示，要求解锁并保持前台 |
| hdc 端口冲突/残留 | 启动失败 | 随机端口、退出清理、看门狗 |
| 安全风险 | 调试通道被滥用 | 仅本机回环、授权提示、审计日志 |

回滚：功能开关关闭 HDC 通道，仅保留现有账号/App 通道；不修改 lrc-proto，故无协议兼容风险。

## 12. 参考

- hnscrcpy：https://github.com/taxiao213/hnscrcpy
- hosScrcpy 协议与工作机制（逆向）：https://github.com/taxiao213/hnscrcpy/blob/main/docs/HOS_SCRCPY_PROTOCOL.md
- dsh-hos-scrcpy：https://github.com/ns-zzj/dsh-hos-scrcpy