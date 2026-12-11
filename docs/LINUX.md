# Linux（X11）被控端/控制端

Windows 版的 `lrc-host` / `lrc-client` 依赖 DXGI/D3D11/Win32，不能直接在 Linux 跑。
`crates/lrc-linux` 只重写**平台相关**的三块，协议/编码/传输/视频全部复用：

| 复用（未改一行） | 新写（lrc-linux） |
|---|---|
| lrc-proto 线格式、lrc-codec 块编码、lrc-transport/udp/relay 传输与 P2P | capture.rs（x11rb + MIT-SHM）、input.rs（XTEST）、cursor.rs（XFixes） |
| | lrc-host-linux（被控端）、lrc-client-linux（控制端，x11rb 窗口） |

两端可以**互连**：Windows ↔ Linux 任意方向都行。

## 实测环境：yanfa2

> 这台机器的进程拓扑、账号模式、构建目录（`~/lrc-build` + `~/build.sh`）、
> 部署/回滚与排障见 **[YANFA2.md](YANFA2.md)**；本节只保留平台相关的实测数据。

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

**现状是账号模式**：开机自启的常驻面板 `lrc-panel-linux` 登录个人目录后按需拉起
`--managed` 的 host；旧的密码模式单元 `lrc-host-linux.service` 已停用（保持 disabled）。
完整拓扑与命令见 [YANFA2.md](YANFA2.md) §2。

| 组件 | 作用 | 端口 |
|---|---|---|
| `lrc-panel-linux`（autostart） | 常驻面板：登录账号、管理 host、发起连接 | — |
| `lrc-host-linux`（按需，managed） | 被控端，采集 `:1` 推流 | `127.0.0.1:7800` |
| `lrc-x11vnc` | 图形通道（VNC，可选） | `127.0.0.1:5900` |

二进制在 `~/lrc/bin/`，host 日志 `~/lrc/host.log` / `~/lrc/host-debug.log`，vnc 日志 `~/lrc/x11vnc.log`。
所有端口都**只绑 127.0.0.1**，外部访问一律走 SSH 隧道或 relay。

## 怎么用

### 从 Windows 控 yanfa2（日常用法）

**推荐：账号模式**——打开 `lrc-panel`，设备列表选中 `yanfa2` → 连接（详见 [YANFA2.md](YANFA2.md)）。

旧密码模式仍可用（需要 yanfa2 上跑着密码模式 host）：

```powershell
cd D:\lrc
# 1) 建立隧道（把 yanfa2 的 7800 映射到本机 7800）
ssh -F C:\Users\sss\.ssh\lrc-ssh-config -N -L 7800:127.0.0.1:7800 yanfa2

# 2) 另一个窗口起客户端
target\release\lrc-client.exe --password 1234 --connect 127.0.0.1:7800 --stats
```

> 注意：账号模式的 host 带 `--managed`，只接受个人目录授权的控制器；
> 直接 `--password` 连它会得到「对端在 ServerHello 之前关闭连接」。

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

### 运行中切屏（多显示器）

`--monitor` / `--region` 只决定**开局**推哪块。鉴权后 host 还会下发 `DisplayList`：

- **0 = 整屏**（X root，双屏合成的那张 3840×1080）
- **1.. = 每台 RandR 显示器**（按左上角排序；名字、分辨率、主屏标记都在列表里）

客户端随时可以回 `SelectDisplay{index}` 切过去：

| 入口 | 操作 |
|---|---|
| 独立客户端窗口 | `Ctrl+Alt+1..9`（1 = 整屏、2 = 排序第一的显示器…） |
| 面板 | 连上后「显示器」下拉框直接选（被控端只有一路输出时不显示） |

host 收到请求后重建采集器、更新输入/光标原点，下一帧发整帧（`FULL|KEY`）重同步；
画面尺寸变了客户端会重新按被控端宽高比调整窗口。切到不同分辨率的屏时**本次会话的视频
通道会禁用**（块模式继续，与 Windows 版一致）。日志里有
「显示输出 N 路」「已切换到显示输出 #N」两行可以核对。

### 从 yanfa2 控 Windows

```bash
# 反向隧道：yanfa2:17800 → 本机 7805
ssh -F ... -N -R 17800:127.0.0.1:7805 yanfa2@127.0.0.1   # 在 Windows 侧执行
# yanfa2 上：
DISPLAY=:1 XAUTHORITY=/run/user/1000/gdm/Xauthority ~/lrc/bin/lrc-client-linux --password 1234 --connect 127.0.0.1:17800 --stats
```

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

## ⚠️ `p2p=direct` 会关掉 relay 回退

面板配置 `~/.config/lrc/config.txt` 里的 `p2p=` 会原样传给 host：

| 取值 | 托管链路的行为 |
|---|---|
| `auto`（推荐） | 打洞失败自动降级 `relay_udp`，任何 NAT 组合都能连 |
| `direct` | `direct_only=true`：打洞失败就丢弃这条链路重新登记，**永远不回退 relay** |
| `relay` | 不打洞，直接走 relay |

移动端（PICO/Harmony）在对称 NAT、同 NAT 无 hairpin 等环境下打洞必然失败，只能靠 relay。
所以服务端如果要给移动端连，**必须用 `auto`**；配成 `direct` 时现象是：客户端日志显示
`link established path=relay_udp` 之后就再没有 `handshake ok`，6 秒后报
「对端 6 秒无响应（NAT 映射可能已过期）」。

另外 `peer_wait` 建议给大一点（如 10 秒）：host 每个等待窗口结束都会关掉 socket 重新登记，
窗口太短会让客户端偶发错过配对的 `PEER_WANTS`（relay 侧已补发兜底，但少换几次更稳）。

## 本期没做

- **音频**（lrc-audio 是 WASAPI，Linux 要重写 PulseAudio/PipeWire）
- 视频通道（NVENC）、自适应降级
- **Wayland**（只支持 X11；Wayland 会话下采集要换 PipeWire+portal）
- 显示器热插拔：会话开始时枚举一次，插拔后要重连（见 docs/DISPLAY-SWITCH.md §6）

## 构建/测试

```powershell
# 同步源码到 yanfa2 并构建
powershell -NoProfile -File scripts\remote\linux-build.ps1
powershell -NoProfile -File scripts\remote\linux-build.ps1 -CargoArgs "test -p lrc-linux"
# 一键安装（构建 + 装 bin + systemd 用户服务）；只要一台屏时加 -Monitor
powershell -NoProfile -File scripts\remote\install-linux-clients.ps1 -Monitor DP-1
```
## 排障：鼠标正常，但键盘没有输入

> **现在默认有输入法守卫**：每次会话开始时 host 执行一次 `ibus engine`，如果当前是
> libpinyin 这类会做拼音组合的引擎，就临时切到英文引擎（`xkb:us::eng`，没有就找
> `*::eng`），**断开时还原**。日志里是「输入法守卫：libpinyin → xkb:us::eng」。
> 只切英文布局；做不到（没 ibus、没会话总线、没有英文引擎）就安静跳过。
> 不想让它碰输入法：`--ime-guard off`。
>
> 下面是当时的手工排查记录，守卫失效时照这套流程查。

在 `yanfa2` 上，用户通过 LRC 能移动鼠标，但在文本框里打字看不到结果。检查时 IBus 正在用
`libpinyin`。切到英文后，用户在同一个远程桌面确认 `abc` 和回车都正常。

### 用鼠标恢复输入

在远程 GNOME 桌面右上角打开输入源菜单，选 **英语（美国）**。点回空白文本框，输入
`abc`，再按回车。需要中文时，可以在同一菜单切回中文拼音。

### 从 SSH 切换当前输入源

```bash
# 以 yanfa2 桌面用户执行，连接它的 X11 和 IBus 会话
export DISPLAY=:1 XAUTHORITY=/run/user/1000/gdm/Xauthority
export DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus
ibus engine
ibus engine xkb:us::eng && ibus engine
```

最后一行应输出 `xkb:us::eng`。输入源列表里的顺序和当前选中的输入源可以不同。
此次检查时，列表中英语已经排第一，但实际引擎仍是中文拼音。

### 在独立 X11 显示器验证按键注入

```bash
xvfb-run -a sh -c 'LRC_TEST_X11_DISPLAY="$DISPLAY" cargo test -p lrc-linux --test keyboard_x11 -- --ignored'
```

文本（非 ASCII 字符）走的是另一条路径，单独有一个测试：临时借用空闲 keycode 写下
Unicode keysym（`0x01000000|码点`），按下后立刻归还。所以**字符只在 KeyPress 那一刻可查**：

```bash
xvfb-run -a sh -c 'LRC_TEST_X11_DISPLAY="$DISPLAY" cargo test -p lrc-linux --test unicode_key_x11 -- --ignored'
```

> 没有 Xvfb 的机器可以直接对真实 `:1` 跑：测试会把自己的窗口设为输入焦点、
> 结束后还原原焦点，因此不会把字符打进用户正在用的窗口。

### 已排除的原因（本次排查记录）

| 怀疑点 | 实测结论 |
|---|---|
| XTEST 扩展缺失 | 排除：`xdpyinfo` 有 XTEST，`xinput list` 有 Virtual core XTEST keyboard |
| 键盘被独占 grab | 排除：`XGrabKeyboard` 返回 `Success`，没人抢 |
| 键盘布局错乱 | 排除：keymap 正常，`xdotool type` 能注入 |
| 屏幕锁定 | 排除：`ScreenSaver.GetActive` = false |
| 窗口无焦点 | 部分相关：焦点确实要正确，但焦点正确时仍打不进去 |
| lrc 客户端 bug | 排除：debug 日志显示 `input -> Key` 正常发出；**ToDesk 同样失败** |
| lrc host 未注入 | 排除：host debug 日志有 `输入注入 Key { scancode: ... }` |
| **IBus 引擎 = libpinyin** | **根因**：A/B 对照可稳定复现 |

### A/B 对照实验（结论来源）

| 组 | IBus 引擎 | 注入 `aaa111` 的结果 |
|---|---|---|
| A | `libpinyin` | `GOT:啊啊啊11` —— 字母被当成拼音转成了汉字 |
| B | `xkb:us::eng` | `GOT:bbb222` —— 完全正确 |
| C | 再切回 `libpinyin` | `GOT:从此次33` —— 复现 |

> 注意 A 组不是「没收到」而是「被转成了汉字」：拼音引擎会把 `aaa` 解释成拼音并在候选框中处理，
> 字母被吃掉、只漏出数字。这也解释了为什么用户会觉得「完全打不进去」。
