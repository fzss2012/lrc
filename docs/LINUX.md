# Linux（X11）被控端/控制端

Windows 版的 `lrc-host` / `lrc-client` 依赖 DXGI/D3D11/Win32，不能直接在 Linux 跑。
`crates/lrc-linux` 只重写**平台相关**的三块，协议/编码/传输/视频全部复用：

| 复用（未改一行） | 新写（lrc-linux） |
|---|---|
| lrc-proto 线格式、lrc-codec 块编码、lrc-transport/udp/relay 传输与 P2P | capture.rs（x11rb + MIT-SHM）、input.rs（XTEST）、cursor.rs（XFixes） |
| | lrc-host-linux（被控端）、lrc-client-linux（控制端，x11rb 窗口） |

两端可以**互连**：Windows ↔ Linux 任意方向都行。

## 实测环境：yanfa2

| 项 | 值 |
|---|---|
| 系统 | Ubuntu 24.04.4 LTS，内核 6.17，**X11**（Xorg 在 `:1`） |
| 硬件 | 32 核 / 64 GB / RTX 5090 |
| 屏幕 | 双屏：`DP-1` 1920×1080+0+0（primary）、`HDMI-0` 1920×1080+1920+0；X root = **3840×1080** |
| 单屏模式 | `--monitor DP-1`（RandR 输出名）或 `--region 1920x1080+0+0` → 推 1920×1080，30×17 块网格 |
| 采集 | MIT-SHM **3.5 ms/帧**（回退 GetImage 6.95 ms，`LRC_NO_SHM=1` 可强制回退） |
| 光标 | XFixes `GetCursorImage`，不动时 0 上报；poll 约 90–120 µs |
| 输入 | XTEST（含指针加速补偿、keysym→keycode 临时映射） |

## 部署（yanfa2 已装好）

两个 **systemd 用户服务**（`~/.config/systemd/user/`）：

| 服务 | 作用 | 端口 |
|---|---|---|
| `lrc-host-linux` | 被控端，采集 `:1` 推流 | `127.0.0.1:7800` |
| `lrc-x11vnc` | 图形通道（VNC，可选） | `127.0.0.1:5900` |

二进制在 `~/lrc/bin/`，日志 `~/lrc/host.log` / `~/lrc/x11vnc.log`。
两个端口都**只绑 127.0.0.1**，外部访问一律走 SSH 隧道。

## 怎么用

### 从 Windows 控 yanfa2（日常用法）

```powershell
cd D:\lrc
# 1) 建立隧道（把 yanfa2 的 7800 映射到本机 7800）
ssh -F C:\Users\sss\.ssh\lrc-ssh-config -N -L 7800:127.0.0.1:7800 yanfa2

# 2) 另一个窗口起客户端
target\release\lrc-client.exe --password 1234 --connect 127.0.0.1:7800 --stats
```

### 只推一台显示器（双屏被 X 合并时）

X11 的 root 是**一张合成画面**（yanfa2 是 3840×1080），默认推的是整张。
只要一台 1920×1080 的屏时，被控端裁一块出来：

```bash
# 按 RandR 输出名（推荐：名字跟着硬件走，左右换了也不用改参数）
~/lrc/bin/lrc-host-linux --password 1234 --display :1 --monitor DP-1

# 或者直接给区域（WxH+X+Y，root 坐标）
~/lrc/bin/lrc-host-linux --password 1234 --display :1 --region 1920x1080+1920+0
```

装上系统服务时用安装脚本的一行参数：`-Monitor DP-1`。

行为说明（三处都按"这块区域"算，不会串到另一台屏）：

| 环节 | 单屏模式下的行为 |
|---|---|
| ServerHello | 报**区域**尺寸（1920×1080），客户端窗口随之变成 16:9 |
| 采集 | `GetImage(ShmGetImage)` 只取 (x,y,w,h)，线上只有这块的像素 |
| 鼠标 | 客户端坐标 + 区域原点 → root 坐标；**实测**点 client (640,360) 落在 DP-1 的 (960,540)、HDMI-0 的 (2880,540) |
| 光标 | 位置换算成区域内坐标；跑到区域外按不可见处理，不会在画面上画出别处的光标 |

### 从 yanfa2 控 Windows

```bash
# 反向隧道：yanfa2:17800 → 本机 7805
ssh -F ... -N -R 17800:127.0.0.1:7805 yanfa2@127.0.0.1   # 在 Windows 侧执行
# yanfa2 上：
DISPLAY=:1 XAUTHORITY=/run/user/1000/gdm/Xauthority ~/lrc/bin/lrc-client-linux --password 1234 --connect 127.0.0.1:17800 --stats
```

### 从 Linux 控 Windows（控制端 = Linux，本次重点打磨的路径）

被控端跑 Windows 版 `lrc-host.exe`，控制端跑 `lrc-client-linux`：

```bash
# 在 Linux 上（X11 会话；被控端在同一内网）
DISPLAY=:1 XAUTHORITY=/run/user/1000/gdm/Xauthority \
  ~/lrc/bin/lrc-client-linux --password 1234 --connect 192.168.1.20:7800 --stats

# 跨公网 / 只开了一个 SSH 端口时，先建隧道再连本地端口
ssh -N -L 7800:127.0.0.1:7800 user@被控端公网地址
~/lrc/bin/lrc-client-linux --password 1234 --connect 127.0.0.1:7800 --stats
```

这条链路上客户端做了三件和 Windows 版对齐的事（否则会"连上了但很难用"）：

| 行为 | 为什么必须有 |
|---|---|
| 每 40 ms 回 `VideoAck`（`--stats` 里的 `acks=`） | host 靠它算"未确认字节"做背压；没有 ack 时流控整体关闭，拥塞退化成阻塞写（最长 15s），表现是画面卡住、鼠标也点不动 |
| 1 s 一个 `Ping` + 3 次无响应判失联（`stalled=true`） | 对端休眠/半开连接时能自动重连，而不是画面永久冻住 |
| 握手/连接都有超时（10 s / 5 s） | 对端卡住时快速报错重连，而不是永久挂住 |

`--stats` 行里新增两个字段：`acks=`（已发 ack 条数）、`stalled=`（是否判定失联）。
渲染改成了**只重绘脏矩形**（8 ms 合帧节拍、窗口与远端同尺寸时走纯拷贝、空闲 8 ms 轮询），
静态桌面下 CPU 占用和 X 传输量都显著下降。

已知限制（Linux 控制端特有）：

- **Alt+Tab / Super 组合被本地窗口管理器截获**，送不到被控端；请在远端用鼠标切换窗口。
- **Ctrl+Alt+Del 发不出去**（`SendInput` 本身受限，Windows 的 SAS 不接受模拟）。
- **中文输入靠远端的输入法**：客户端只发扫描码，本地输入法的候选词不会传过去。
  远端切换到中文输入法后，用 Shift / Ctrl+Space 这类标准热键切换即可。
- 窗口失焦（Alt+Tab 走开）时会自动补发所有按键抬起，远端不会卡住 Shift/Ctrl。

### 跨公网 P2P（走 VPS 信令/中继）

两边都加 `--signal 118.24.79.47:7801 --room <N> --p2p auto`，实测得到 `relay_udp`、udp_rtt 78–93 ms。

## ⚠️ VPS 上的一个坑（已修）

VPS 上跑着 `sing-box-client.service`（TUN + 策略路由 table 2022，默认所有流量走隧道去首尔）。
relay 的 UDP 回包也被送进隧道 → 对端收不到响应 → **REGISTER/CONNECT 一律超时**。

修复：加一条高优先级规则，让**源端口 7801** 的包走 main 表（物理网卡）：

```bash
sudo ip rule add sport 7801 lookup main pref 8998
```

已固化为 `/etc/systemd/system/lrc-relay-routing.service`（开机自动生效）。
**如果以后 VPS 上换了代理方案，这条规则要重新确认。**

## 本期没做

- **音频**（lrc-audio 是 WASAPI，Linux 要重写 PulseAudio/PipeWire）
- 视频通道（NVENC）、自适应降级、多显示器切换（Linux 端只有块模式；
  多屏要么整张 root 一起推，要么用 --monitor / --region 定死一台，运行中不能切）
- **Wayland**（只支持 X11；Wayland 会话下采集要换 PipeWire+portal）

## 构建/测试

```powershell
# 同步源码到 yanfa2 并构建
powershell -NoProfile -File scripts\remote\linux-build.ps1
powershell -NoProfile -File scripts\remote\linux-build.ps1 -CargoArgs "test -p lrc-linux"
# 一键安装（构建 + 装 bin + systemd 用户服务）；只要一台屏时加 -Monitor
powershell -NoProfile -File scripts\remote\install-linux-clients.ps1 -Monitor DP-1
```
