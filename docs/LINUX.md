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
## 排障：远程键盘打不进去（IBus 抢键）

**现象**：鼠标能正常操作、画面正常，但键盘完全没反应——打字、回车、方向键都没反应。
**lrc 和 ToDesk 两个工具同时都这样**，说明不是远控软件的问题。

### 根因

GNOME 桌面默认输入法处于 **IBus + libpinyin（中文拼音）** 引擎时，XTEST 注入的按键会被
IBus 的输入法预编辑层截获并缓存，不会送到应用。表现就是「按了没反应」，
切回英文引擎的一瞬间，之前缓存的按键才一起提交（实测 `GOT:focusonlyafteribus`）。

关键点：**输入法引擎状态是全局的**，它同时影响 lrc、ToDesk、VNC 等所有走 XTEST 注入的工具。

### 诊断（30 秒）

```bash
# 1) 看当前 IBus 引擎——如果是 libpinyin/其他中文引擎，基本就中招了
DISPLAY=:1 XAUTHORITY=/run/user/1000/gdm/Xauthority ibus engine

# 2) 看默认输入源顺序（第一项就是默认）
gsettings get org.gnome.desktop.input-sources sources
```

典型「有问题」的配置：`[('xkb', 'cn'), ('ibus', 'libpinyin')]` —— 默认是 cn 布局 + 拼音引擎。

### 修复

```bash
# 把英文设为第一输入源（默认），中文拼音保留为第二项，用户仍可用 Super+Space 切换
gsettings set org.gnome.desktop.input-sources sources "[('xkb', 'us'), ('ibus', 'libpinyin')]"
gsettings set org.gnome.desktop.input-sources current 0

# 重启 ibus 让引擎与 gsettings 重新同步
systemctl --user restart org.freedesktop.IBus.session.GNOME.service
```

验证：`ibus engine` 应输出 `xkb:us::eng`。

### 验证方法（不依赖 lrc，排除法）

```bash
# 开个终端，用 XTEST 注入文字，看能否收到
DISPLAY=:1 XAUTHORITY=/run/user/1000/gdm/Xauthority DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus \
  gnome-terminal --title=VERIFY -- bash -c 'read -r l; echo "GOT:$l" > /tmp/verify.txt; sleep 30' &
sleep 5
W=$(DISPLAY=:1 XAUTHORITY=/run/user/1000/gdm/Xauthority xdotool search --name VERIFY | tail -1)
DISPLAY=:1 XAUTHORITY=/run/user/1000/gdm/Xauthority xdotool windowactivate --sync $W
DISPLAY=:1 XAUTHORITY=/run/user/1000/gdm/Xauthority xdotool type --clearmodifiers 'hello123'
DISPLAY=:1 XAUTHORITY=/run/user/1000/gdm/Xauthority xdotool key --clearmodifiers Return
sleep 2; cat /tmp/verify.txt   # 期望：GOT:hello123
```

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
