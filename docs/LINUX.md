# Linux（X11）被控端/控制端

Windows 版的 `lrc-host` / `lrc-client` 依赖 DXGI/D3D11/Win32，不能直接在 Linux 跑。
`crates/lrc-linux` 只重写**平台相关**的三块，协议/编码/传输/视频全部复用：

| 复用（未改一行） | 新写（lrc-linux） |
|---|---|
| lrc-proto 线格式、lrc-codec 块编码、lrc-transport/udp/relay 传输与 P2P | capture.rs（x11rb + XDamage + MIT-SHM）、input.rs（XTEST）、cursor.rs（XFixes） |
| | lrc-host-linux（被控端）、lrc-client-linux（控制端，x11rb 窗口） |

两端可以**互连**：Windows ↔ Linux 任意方向都行。

## 个人账号登录

在 X11 桌面终端构建并启动面板。三个程序需要在同一目录。账号界面使用系统 Python 3、PyGObject 和 GTK 3。登录需要 curl、libsecret 和当前桌面的 Secret Service 钥匙环。Ubuntu 可安装 `python3-gi gir1.2-gtk-3.0 curl libsecret-1-0 gnome-keyring`。

```bash
cargo build --release --locked -p lrc-linux --bin lrc-host-linux --bin lrc-client-linux \
    -p lrc-panel-linux --bin lrc-panel-linux
target/release/lrc-panel-linux
```

1. 用 Windows 端的同一账号和密码登录。仅用作控制端时，登录前取消「允许本机被控」。
2. 两端登录后，在「我的其他电脑」选中可连接的设备，点「连接」。设备名相同时可核对短标识。本机名称、被控开关和结束会话按钮都在首页。
3. 连接到有多台显示器的 Windows 电脑后，在「远程显示器」下拉框选一台并点「切换」。画面会在当前连接中切换，无需重连。
4. 关窗后账号后台继续运行，再打开面板可唤回窗口。登录成功会登记桌面自启动，下次从钥匙环恢复登录。点「退出程序」可结束本次运行，点「退出账号」会撤销本机凭据。

账号模式使用发行版配置的 HTTPS 目录和设备专属信令房间。部署自建目录时请使用与 Windows 相同的发行配置，并让 Linux 的系统信任库信任服务证书。[账号服务部署](PERSONAL-DIRECTORY-DEPLOY.md)

账号被控端默认以 60 FPS 为目标。`config.txt` 中的 `fps=60` 同时设置分块和视频的上限。实际刷新率可在主控面板的「连接详情」中查看。旧构建（以及 `--legacy` 按地址模式/独立 host）默认仍是 30 FPS；升级后的账号模式即使配置里保留旧的 `video_max_fps=30`，也会按 60 FPS 启动。

**从旧密码服务迁移。** 如果已有旧面板在后台，请先点「退出」。如旧版安装了常驻 `lrc-host-linux` 用户服务，准备切换被控端时运行 `systemctl --user disable --now lrc-host-linux`，这会断开旧服务上的连接并释放监听端口。账号面板随后按「允许本机被控」启动受管被控端。旧版独立服务有自己的密码和接入开关。

手工按地址连接仍可用 `lrc-panel-linux --legacy` 或直接运行 host/client。下文涉及地址输入框、systemd 托管和旧面板截图的说明适用于 `--legacy`。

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

### 静止桌面的采集

块模式下，主机在画面同步且没有待确认补丁时用 XDamage 监听 X root。没有重绘通知时跳过读回和块哈希，每隔约 250 ms 仍采样一次，防止漏报造成画面长期停滞。其他显示器的重绘也会唤醒采集，实际发送仍按所选区域的块哈希决定。光标独立轮询。

首帧、切屏、整帧请求、视频和未确认补丁照常采集。扩展不可用或失效时自动恢复逐帧采集。若某个应用有迟滞，可用 `LRC_NO_DAMAGE=1` 启动 host 对照，和 `LRC_NO_SHM=1` 可分别设置。详见[隔离桌面测试](TODESK-REA.md)。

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

独立模式也可以用环境变量 `LRC_PASSWORD` 代替 `--password`，避免密码出现在进程命令行里
（`--managed` 账号模式会忽略该变量）。Web 端浏览器入口（`lrc-web` 网关）见 [WEB.md](WEB.md)。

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

## 控制面板（lrc-panel-linux）

以下为旧版按地址面板的用法，启动时使用 `--legacy`。个人账号入口见[个人账号登录](#个人账号登录)。

Linux 上也有一块和 Windows `lrc-panel` 对应的图形控制面板：普通用户不用记命令行，
双击就能启动/暂停本机被控端、开关远程接入、打开远程画面。界面用 x11rb 直接画
（不依赖 GTK/Qt），中文字体内嵌（不依赖系统已装字体）；监督逻辑复用跨平台的
`lrc-supervisor`，按钮和状态文案与 Windows 面板同一套口径。

| 项 | 值 |
|---|---|
| 源码 | `crates/lrc-panel-linux/`（只有 Linux 编 GUI；其它平台编成提示空壳） |
| 产物 | `target/release/lrc-panel-linux` |
| 配置 | `~/.config/lrc/config.txt`（`$XDG_CONFIG_HOME/lrc/config.txt`） |
| 依赖 | 能连上 X11 即可；**不需要**单独起 supervisor/系统服务（面板进程内自带） |
| 同目录配套 | `lrc-host-linux`（直接拉起模式用）、`lrc-client-linux`（远程视口用） |

### 构建与安装

在 yanfa2 上直接构建：

```bash
cd ~/mxx/lrc        # 源码目录；从 Windows 侧同步构建的是 ~/lrc-build
cargo build --release -p lrc-linux --bin lrc-host-linux --bin lrc-client-linux \
                      -p lrc-panel-linux --bin lrc-panel-linux
mkdir -p ~/lrc/bin
cp target/release/lrc-panel-linux target/release/lrc-host-linux \
   target/release/lrc-client-linux ~/lrc/bin/
```

从 Windows 一键构建 + 安装（不用手工 scp）：

```powershell
# 构建三个二进制、装到 ~/lrc/bin/、写桌面入口，并保留原有 systemd 用户服务安装
powershell -NoProfile -File scripts\remote\install-linux-clients.ps1 -Legacy -Monitor DP-1
# 顺带把 P2P 参数写进 host 的 systemd 单元和面板配置（两端 signal+room 要一致）
powershell -NoProfile -File scripts\remote\install-linux-clients.ps1 -Legacy -Monitor DP-1 -Signal 118.24.79.47:7801 -Room 1
# 只重装（复用上次构建产物）
powershell -NoProfile -File scripts\remote\install-linux-clients.ps1 -Legacy -SkipBuild
```

桌面入口：`~/.local/share/applications/lrc-panel.desktop`（`Exec` 是
`~/lrc/bin/lrc-panel-linux` 的绝对路径、`Categories=Utility;`，装完应用菜单里可搜到）。

### 启动

- 桌面应用菜单里搜 **远程控制服务** 双击；或
- 命令行（SSH 进来跑必须显式带 DISPLAY/XAUTHORITY）：

```bash
DISPLAY=:1 XAUTHORITY=/run/user/1000/gdm/Xauthority ~/lrc/bin/lrc-panel-linux --legacy
```

第一次启动会自动生成带注释的配置模板（`~/.config/lrc/config.txt`，权限 0600）。

排障/脚本用命令行开关：

| 开关 | 作用 |
|---|---|
| `--hidden` | 启动时不显示窗口（开机自启用；之后双击图标唤回窗口） |
| `--config` | 用 `xdg-open` 打开配置目录 |
| `--reset-config` | 删除配置，下次启动重建默认模板 |
| `--demo` | 演示模式：不连监督器，用假状态渲染界面（截图/验收用） |
| `--dump-layout` | 打印每个控件的名字、坐标、尺寸后退出（验收脚本算点击坐标用） |
| `--print-default-config` | 把默认配置模板打到 stdout（安装脚本/自动化首次落盘用，不连 X） |

### 界面说明

窗口固定尺寸 660×600 逻辑像素（WM 标题「远程控制服务」，WM_CLASS `lrc-panel`/`LrcPanel`），
DPI 跟随 `Xft.dpi`（96 时 1:1）。状态区先给结论再给细节：

| 状态行 | 含义 |
|---|---|
| 服务运行中 | 被控端在跑，暂时没人连 |
| 正在被远程控制 | 有客户端正连着——单流 host 的正常状态，不是故障 |
| 服务已暂停 | 主开关关掉，被控端和隧道都停了 |
| 已运行 | 监督器起来后经过的时长 |
| 画面服务 | 正常 / 使用中 / 正在恢复 / 已暂停 |
| 远程连接 | 未连接 / 已连接（`ssh_host:remote_port`）/ 正在连接… / 已暂停 |
| 自动修复 | 被控端异常退出后被自动拉起的次数（为 0 时不显示） |
| 提示 | 需要用户处理时才出现（例如“程序已更新，请点重启服务”） |
| 详细信息 | 只在出错时出现：被控端/隧道最近一次失败原因 |

按钮：

| 控件 | 点击后 |
|---|---|
| 暂停服务 / 启动服务 | 主开关：暂停 = 停掉被控端并禁止自动重启；再点恢复 |
| 重启服务 | 重启被控端（换了新二进制后点它生效） |
| 允许远程接入 / 停止远程接入 | 开关反向 SSH 隧道（`ssh_host` 非空才可用）。和下面的“远程控制其他电脑”是两回事 |
| 设置 | `xdg-open` 打开配置文件；改完重启面板生效 |
| 地址输入框 + 打开远程画面 / 关闭远程画面 | 连到别的电脑：填 `host:port`，拉起同目录的 `lrc-client-linux` |
| 开机自动启动 | 写/删 `~/.config/autostart/lrc-panel-linux.desktop` |
| 退出 | 退出面板。systemd 模式下服务继续跑；直接拉起模式下同时停掉被控端和隧道 |

### 两种被控端托管模式

配置项 `systemd_unit` 决定面板怎么管被控端：

| 模式 | 何时生效 | 面板实际执行 | 适合 |
|---|---|---|---|
| systemd 用户服务 | `systemd_unit=lrc-host-linux`（默认）且该服务存在 | `systemctl --user start/stop/restart lrc-host-linux`，状态也读它 | 已用安装脚本装过服务（现有部署，推荐） |
| 直接拉起 | `systemd_unit=` 留空，或填的服务不存在 | 面板自己 spawn 同目录的 `lrc-host-linux`，参数取自本配置文件 | 没装服务，只想双击面板就用 |

两种模式下面板上的按钮和状态一样，只是背后命令不同。**切换后要重启面板**：

- 服务 → 直接拉起：`systemd_unit=` 留空，并先执行
  `systemctl --user disable --now lrc-host-linux`（否则 systemd 服务和面板拉起的 host
  会抢 `listen_port`）；
- 直接拉起 → 服务：保留 `systemd_unit=lrc-host-linux`，用安装脚本装好服务后重启面板。

注意：**systemd 模式下 host 的采集/端口/密码参数以 unit 文件为准**（配置里这些键不生效，
只有“远程视口用的密码”仍读配置）。要改采集参数就改 unit（或重跑安装脚本带 `-Monitor`），
要改端口/密码就同步改两边。

退出语义：**systemd 模式下点「退出」只退出面板，systemd 服务继续跑**；直接拉起模式退出时才会
一并停掉自己拉起的 host。详见下文「单实例、关窗后台与退出」。

直接拉起模式下，面板传给 host 的参数和安装脚本/systemd unit 一致：

```text
--listen 127.0.0.1:<listen_port> --password <password> --display <display>
[--monitor <monitor> | --region <region>] --video <video>
--video-bitrate <video_bitrate> --video-max-fps <video_max_fps> --stats
```

### 配置文件

位置 `$XDG_CONFIG_HOME/lrc/config.txt`（未设时 `~/.config/lrc/config.txt`），第一次启动
自动生成（权限 0600，里面有密码）。改完需要重启面板；`lrc-panel-linux --config` 可直接
打开目录，`--reset-config` 恢复默认模板。

| 键 | Linux 默认 | 含义 |
|---|---|---|
| `password` | `1234` | 共享密码，对方连接时输入；**建议改掉** |
| `listen_port` | `7800` | 被控端 TCP 监听端口（只绑 127.0.0.1） |
| `display` | `auto` | 跟随面板的 `DISPLAY`，也可显式指定 X11 显示名（如 `:1`） |
| `monitor` | 空 | RandR 输出名（如 `DP-1`）；留空 = 整张 X root |
| `region` | 空 | 采集区域 `WxH+X+Y`；与 `monitor` 二选一（都填时以 `monitor` 为准），都空 = 整张 root |
| `video` | `auto` | 视频通道：`off` 只用块模式 / `auto` 有 NVENC 就用 / `h264` 指定 H.264 |
| `video_bitrate` | `4000000` | 视频目标码率（bit/s） |
| `video_max_fps` | `30` | 视频模式帧率上限（旧版按地址模式默认 30；账号模式默认 60，`fps=60` 可同时改分块和视频上限） |
| `signal` | 空 | P2P 信令/中继服务器（VPS 上的 lrc-relay，如 `118.24.79.47:7801`）；**留空 = 只走 TCP** |
| `room` | `1` | P2P 房间号：被控端和控制端必须填同一个 |
| `p2p` | `auto` | P2P 模式：`auto`（失败回退 TCP）/ `off` / `direct` / `relay` |
| `peer_wait` | `3` | P2P 等对端登记的秒数；调小可以更快回退 TCP（等待期间不 accept） |
| `ssh_host` | 空 | 反向隧道的 SSH 主机名；留空 = 不开远程接入。**账号模式下面板启动/登录恢复后自动建立**（见下节） |
| `ssh_config` | 空 | `ssh -F` 的配置文件；留空自动找 `~/.ssh/lrc-ssh-config`、`~/.ssh/config` |
| `remote_port` | `17800` | 隧道在远端监听的端口 |
| `systemd_unit` | `lrc-host-linux` | 非空且服务存在 → systemd 托管；否则面板直接拉起 host |
| `ipc_port` | `17899` | 面板和监督器之间的本地 IPC 端口，一般不用改 |

### 面板启动时自动建立 SSH 隧道（账号模式）

配置了 `ssh_host` 后，账号面板一启动（登录恢复成功、被控端就绪后）就会自动建立反向隧道：

```
ssh -F <ssh_config> -N -R <remote_port>:127.0.0.1:<listen_port> <ssh_host>
```

不需要手动点「启用 SSH 隧道」；`~/.config/lrc/personal-device.txt` 里第三行为 `true` 才会自动起
（面板里关掉后就保持关闭，再点开即恢复）。`p2p=direct` 时 host 默认不监听 TCP，为了给隧道一个
真实目标，面板会给 host 追加 `--tcp-listen`：**只绑定 `127.0.0.1:<listen_port>`**，隧道断开或
面板退出时一起停。

本机（VPS `118.24.79.47`、私钥 `~/.ssh/yanfa2_tunnel`）的示例：

```ini
ssh_host=lrc-vps
ssh_config=/home/yanfa2/.ssh/lrc-ssh-config
remote_port=17800
```

`~/.ssh/lrc-ssh-config`（`chmod 600`）：

```
Host lrc-vps
    HostName 118.24.79.47
    User ubuntu
    IdentityFile ~/.ssh/yanfa2_tunnel
    IdentitiesOnly yes
    StrictHostKeyChecking accept-new
```

验证：

```bash
pgrep -af 'R 17800'                       # 应看到 ssh … -R 17800:127.0.0.1:7800 lrc-vps
ssh ubuntu@118.24.79.47 'ss -tln | grep 17800'   # 远端应监听 127.0.0.1:17800
```

隧道默认只绑 SSH 服务器自己的 `127.0.0.1`（不需要 GatewayPorts）；要从别的机器经它连入，
先过 SSH 跳板，例如 Windows 上 `ssh -L 17800:127.0.0.1:17800 ubuntu@118.24.79.47`，网络客户端再连
`127.0.0.1:17800`。

### 单实例、关窗后台与退出

- **单实例**：socket 在 `$XDG_RUNTIME_DIR/lrc-panel-<用户名>.sock`。重复启动只把已有窗口
  叫到前台，然后以退出码 0 结束，不会起第二套监督器。
- **关窗 = 缩后台**：点窗口的关闭按钮，窗口隐藏但面板进程和被控端继续跑（对应 Windows 版
  “缩到托盘”）。Linux/GNOME 没有传统托盘，**唤回方式 = 从应用菜单/命令行再启动一次**，
  单实例逻辑会把窗口弹回来。
- **退出**：点「退出」按钮退出面板。
  - **systemd 模式**：只退面板，**systemd 服务继续跑**（由 systemd 守护）；要停服务请点「暂停服务」
    或执行 `systemctl --user stop lrc-host-linux`；
  - **直接拉起模式**：退出时一并停掉面板自己拉起的 host（会等监督器清理完再退进程，不留孤儿）。
- **`kill -9` 属于异常终止**：systemd 模式服务不受影响；直接拉起模式可能残留 host（不走退出清理），
  用「暂停服务」或 `pkill -f lrc-host-linux` 清理。

### P2P（UDP 直连/中继）：先看是不是 P2P，再决定开不开

被控端相同时，**TCP（尤其是 TCP over SSH 隧道/VPS）在跨公网、高 RTT 下帧率会明显偏低**：
TCP 的丢包重传/队头阻塞会让画面卡顿，而块模式/视频通道都是"实时"数据，宁可丢帧也不该等重传。
P2P 走 UDP（直连或经 VPS 的 lrc-relay 中转），实测帧率/延迟都比 TCP 隧道好。

**怎么确认当前链路是不是 P2P**（面板已内置，不用抓包）：

| 位置 | 显示 | 含义 |
|---|---|---|
| 面板状态区「远程画面」行 | `P2P 中继 · 27 fps · 55 ms · 块模式` | 走 VPS 中转的 UDP |
| | `P2P 直连 · …` | 打洞成功，端到端 UDP |
| | `TCP（未走 P2P）· …` | 当前是 TCP（含 SSH 隧道），P2P 没启用或没打通 |
| `lrc-client-linux --stats` | `path=relay_udp` / `direct_udp` / `tcp`，`udp_rtt=…` | 同上，字段级 |

**开启条件：两端都必须填同一个 `signal` + `room`**（只开一端 = 永远 P2P 不通，会回退 TCP）：

```ini
# ~/.config/lrc/config.txt（Linux 面板，两端一致；Windows 面板在 %APPDATA%\lrc\config.txt）
signal=118.24.79.47:7801   # VPS 上 lrc-relay 的地址；留空 = 只走 TCP
room=1                     # 房间号，被控端/控制端必须相同（不同客户端请用不同 room）
p2p=auto                   # auto（优先直连，失败回退中继/TCP）/ direct（只直连，禁止中继/TCP）/ relay / off
peer_wait=3                # 仅 Linux host：等对端秒数，调小回退 TCP 更快
```

- **`p2p=direct`：只保留 P2P 直连，禁止 UDP 中继和 TCP 兜底。** 面板拉起远程画面时会把该策略
  下发给视口（`LRC_VIEWER_P2P=direct`）；打洞失败会报错并按 1s 间隔重试（视口建连超时 30s），
  不会静默回退中继。被控端也建议设成 `direct`，否则对端仍可能落到中继、导致两端路径不一致
  （表现是连不上或反复重连）。确认方式：面板「传输路径」显示 **主控 UDP 直连**，窗口标题后缀
  为 `direct_udp`。若显示中继/连接失败，点「重新连接」重试打洞即可。

- **Linux 被控端（systemd 托管）**：host 的参数以 unit 为准，配置里的 signal/room 只作用于
  「远程画面」（面板自己是控制端时）。装/改 unit 用安装脚本的
  `-Signal 118.24.79.47:7801 -Room 1 -P2p auto -PeerWait 3`；或者手动在 unit 的
  `ExecStart=…lrc-host-linux` 末尾加
  `--signal 118.24.79.47:7801 --room 1 --p2p auto --peer-wait 3`，然后
  `systemctl --user daemon-reload && systemctl --user restart lrc-host-linux`。
- **直接拉起模式**：上面 config.txt 里的 `signal/room/p2p/peer_wait` 会直接传给面板拉起的 host，
  不用改 unit。
- **Windows 被控端（暂未启用 P2P）**：Windows 上的 `lrc-host.exe` 还没移植「等不到
  peer 不算会话」的修复——它等 peer 时不 accept TCP，没有客户端时会长时间不可连。所以
  Windows 面板配置里的 signal/room/p2p **只作用于「远程画面」控制端**，不会传给
  lrc-host.exe；从 Linux 控 Windows 目前仍走 TCP 隧道，等 Windows host 移植后再放开。
- **控制端**：Linux 面板的「远程画面」会自动带上 P2P 参数（不填 signal 时只 `--connect` 走 TCP）；
  Windows 客户端/面板同理。命令行等价写法：

```powershell
# Windows 控制 Linux（保留 --connect 作为 TCP 兜底；SSH 隧道仍然可开着）
target\release\lrc-client.exe --password 1234 ^
  --signal 118.24.79.47:7801 --room 1 --p2p auto ^
  --connect 127.0.0.1:7800 --stats
```

**实测（2026-11-27，yanfa2 ↔ VPS relay，1920×1080 块模式 + NVENC 就绪，当时被控端上限 30 FPS）**：
`path=relay_udp`，客户端 fps 27–29、`udp_rtt` 40–90 ms，host 侧 `fps≈28`、`kbps≈0.4–4.6 Mbps`
（静止桌面几乎不发送）；同一时刻走 SSH 隧道的 TCP 路径明显更容易卡顿。
relay_udp 在 UdpConn 统计里 `udp_loss` 会有一定丢包（实测几十‰），属于正常——UDP 不做重传，
画面卡顿时优先看 fps/udp_rtt 而不是丢包率。

注意：
- host 的 fps 上限由 `--fps` / `video_max_fps` 决定（账号模式默认 60，旧构建或 `--legacy` 默认 30）；**静止画面 fps 显示 0 是正常的**
  （没有变化就不发帧）。
- P2P 开启后健康探测间隔会自动放长到 15 s（TCP 探测会打断 host 的 P2P 等待）；
  面板状态最多晚 15 s 更新，属正常。
- 房间号 `room` 不要和别人共用：同一房间内 relay 只配对一对 host/client。

### 帧率优化与排查（2026-12）

**实测基线（本机 `lrc-client-linux` 观看 `DESKTOP-KB56TG8`，HEVC 1080p 视频通道，显示 1280×720）**：
`path=relay_udp`，远端视频约 **31 AU/s**，客户端渲染 **26–31 fps**，`udp_rtt` **42–62 ms**，
UDP 丢包 **16–124‰**。客户端解码约 **6 ms/帧**、渲染约 **2 ms/帧**（i9-13900KF），
单核占用约 1/3，**客户端不是瓶颈**；上限来自被控端 30 fps 和 UDP 丢片后的有序交付停顿。

**第一步：被控端开 60 fps。** 账号模式被控端默认 60 FPS（`fps=60` 同时设分块和视频上限），
但旧构建、旧配置或 `--legacy` 按地址模式可能还是 30。确认 Windows 的
`%APPDATA%\lrc\config.txt` / Linux 的 `~/.config/lrc/config.txt` 没有被显式写成 30 的
`fps`/`video_max_fps`，需要时写：

```ini
fps=60
```

改完重启面板，再确认被控端命令行真的带上了 60：

```bash
# Linux 被控端（直接拉起或 --managed 都适用）
ps -eo args= | grep '[l]rc-host-linux'
# 期望能看到 --fps 60 --video-max-fps 60
# Windows：任务管理器「详细信息」看 lrc-host.exe 命令行，或
#   (Get-CimInstance Win32_Process -Filter "Name='lrc-host.exe'").CommandLine
```

验证看被控端 `--stats` 的 `video_fps=`（主机端实际出帧率），或面板「连接详情」里的
「画面刷新 N FPS · 视频 N FPS」；**静止画面 fps=0 是正常的**，要在滚动/播放视频时看。
客户端解码 6 ms/帧，60 fps 只需约 36% 单核，跟得上。

**第二步：链路。** 优先 P2P 直连；打洞失败会走 `relay_udp`（经 VPS 中继），RTT 和丢包都更差。
两端必须填同一个 `signal` + `room`，面板「远程画面」行和客户端 `--stats` 的 `path=` 可确认是
`direct_udp` / `relay_udp` / `tcp`。1080p60 视频建议 **8–12 Mbps**（`video_bitrate=8000000`
起步，按面板实测码率加减）；文字/代码类画面用块模式更清晰，视频模式适合滚动和播放。

**卡顿排查：丢片会让有序交付停一下。** 块/视频都是实时数据，但 UDP 传输层按消息**有序交付**：
一条消息缺片时它后面的消息都要等；NACK 至少等 **1.5×RTT** 再报缺口，重传还要一个 RTT。
relay RTT 42–62 ms 时，一次丢片大约造成 **85–142 ms** 的停顿，表现是画面一顿一顿、
但 fps 统计不一定掉。本仓库已加入 **「视频模式卡住即丢」**：Linux 客户端在 UDP 视频模式下
自动给传输层下发 `set_drop_stalled`，默认 250 ms 阈值（`LRC_VIDEO_DROP_MS` 可改，0 = 关闭），
队头消息卡住超时就跳过，不再让整个画面等一次重传；块模式必须关闭（缺一块像素会一直花，
宁可等）。块模式收到帧序号缺口会自动 `RequestFull` 重同步（限频），视频解码侧缺关键帧/
解码失败也会自动请求整帧恢复 IDR。面板「连接详情」已显示链路、RTT 和 `UDP 丢包 ‰`。

大帧突发还受本机 socket 缓冲限制：传输层启动时请求 4 MiB `SO_RCVBUF`，但 Linux 会被
`net.core.rmem_max`（本机默认只有 212992 ≈ 208 KiB）砍回去。被控端/控制端（以及 VPS 上的
relay）建议调大（需 root）：

```bash
sysctl net.core.rmem_max                     # 当前值，默认常见 212992
sudo sysctl -w net.core.rmem_max=4194304     # 临时生效
# 永久生效：/etc/sysctl.d/99-lrc-udp.conf 写入 net.core.rmem_max=4194304 后执行 sysctl --system
```

客户端/被控端日志里的 `lrc-udp: SO_RCVBUF 请求 4194304 字节，内核只给 … 字节`（被砍时会 WARN）可确认是否仍被限制。

**复测。** `scripts/measure-framerate.py` 用 X11 Damage 扩展统计窗口的真实重绘次数
（每秒更新数，和画面内容无关，静止就是 0），只要 Python 3 + `libX11`/`libXdamage`，不用编译：

```bash
DISPLAY=:1 python3 scripts/measure-framerate.py --seconds 10 --title relay_udp
```

`--title` 是窗口标题子串（不区分大小写）：lrc 视口连上后标题里带 `— relay_udp`
（或 `— direct_udp`/`— tcp`），断开/重连会带状态后缀，所以传 `relay_udp`、设备名或
`lrc viewer` 都行。视频模式每秒约 20–40 次是 25–30 fps 的正常范围；静止块模式 0 也正常。
输出每秒一行和汇总（平均/中位/p90/最大每秒刷新率、最大帧间隔毫秒）；改配置前后各跑一次
对比即可，卡顿时「最大帧间隔」通常明显超过 100 ms。

### 远程视口（从 yanfa2 看 Windows）

面板只负责拉起/关掉一个独立的 `lrc-client-linux` 窗口（视口），两者互不影响。
以现在的 Windows 反向隧道用法为例：

1. Windows 侧把被控端端口映射到 yanfa2（见上文「从 yanfa2 控 Windows」）：
   `ssh -F ... -N -R 17800:127.0.0.1:7805 yanfa2@127.0.0.1`；
2. 面板「远程控制其他电脑」填 `127.0.0.1:17800`，点「打开远程画面」；
3. 视口窗口出现，按钮变成「关闭远程画面」；再点一次（或直接关视口窗口）即关闭。

密码不用手输：面板从配置的 `password` 读，通过环境变量 `LRC_PASSWORD` 传给客户端
（命令行/`ps` 里看不到密码）。同机或内网直连时直接填 `<对方 IP>:<对方 listen_port>`。
`lrc-client-linux` 必须和面板在**同一目录**（安装脚本会一起装到 `~/lrc/bin/`）。

### 和 x11vnc / 远程桌面的关系

- 面板管的是 lrc 自己的被控端（块差分 + 可选视频通道 + XTEST 注入）；`lrc-x11vnc` 是
  另一条并行通道，两者互不影响；
- x11vnc 适合“主控端没装 lrc 客户端 / 想用任意 VNC 客户端”的场合，带宽和输入体验不如
  lrc 自己优化过的链路；
- 安装脚本仍可选装 `lrc-x11vnc` 服务；面板**不负责**启动它，需要时用
  `systemctl --user status lrc-x11vnc` 查看。

### 排障

| 现象 | 原因 / 处理 |
|---|---|
| 命令行起面板报 `cannot open display` 或窗口不出现 | 没有 `DISPLAY`/`XAUTHORITY`。当前桌面是 `DISPLAY=:1 XAUTHORITY=/run/user/1000/gdm/Xauthority`，SSH 进来跑必须显式带上 |
| 双击菜单图标没反应 | 先命令行跑一次看 stderr；确认 `~/.local/share/applications/lrc-panel.desktop` 的 `Exec` 指向存在的二进制 |
| 状态区“无法连接后台服务” | 监督器线程没起来或 `ipc_port` 被占；改 `ipc_port` 后重启面板，并确认没有另一个面板实例 |
| 状态区“服务正在恢复…”且详细信息有报错 | 按详细信息里的原因查：host 路径不对、`listen_port` 被占、systemd unit 不存在等 |
| 改了配置不生效 | 配置只在面板启动时读一次，重启面板 |
| 点「暂停服务」后服务又自己起来 | 还装着 systemd 服务（`systemctl --user status lrc-host-linux`），或另有一个面板实例；按“两种托管模式”处理 |
| 只看到一台屏 / 画面被拉成 3840×1080 | 默认推整张 X root（yanfa2 双屏合成）；改 `monitor=DP-1` 或 `region=1920x1080+0+0` 后重启面板 |
| 状态区中文变方框 | 正常不会（字体已内嵌）；出现请报告并附 `fc-list :lang=zh`、`echo $LANG` |
| 脚本找不到窗口 | 标题是「远程控制服务」，`xdotool search --name 远程控制服务`；用 `--onlyvisible` 可过滤关窗缩后台后的隐藏窗口 |
| 修饰键卡住（比如 Super 一直按着，打字都变成快捷键） | 主控端按住修饰键时掉线，被控端没补发抬起。现在的版本会在会话结束时统一补发（`release_all_keys`）；老版本或进程被 `kill -9` 时会残留。本机清理：`xdotool keyup Super_L`（Ctrl/Alt/Shift 同理）。用 `xinput --query-state 5 \| grep down` 能看出是哪个 keycode 卡在 XTEST 设备上 |
| 字符错位（按的键和出来的字符对不上） | 主控端只发扫描码，被控端按**写死的 US 键位**翻成 keysym：主控端不是 US 布局或用输入法时会错位。被控端切过布局的老版本还会用旧键盘表，新版本收到 `MappingNotify` 会重建 |

systemd 模式下的 host 日志：`journalctl --user -u lrc-host-linux`；直接拉起模式想看日志，
可先退出面板，再用同样的参数手动跑一次 `lrc-host-linux`。

### 已知限制

- **只支持 X11**。Wayland 会话下采集/注入要换 PipeWire + portal，本期不做；
- **键盘按 US 键位解释**：主控端只发扫描码（`InputEvent::Key`），被控端用写死的 US 表翻 keysym；
  主控端是德语/法语这类布局时会错位（中文输入法同理，客户端不发 `KeyUnicode`）；
- **没有系统托盘**（GNOME 已移除传统托盘）：关窗后只能“再次启动”唤回窗口；
- Linux 被控端启动时选定显示器或整张 X root。要更换采集范围，改 `monitor` / `region` 后重启被控端；
- 界面固定尺寸、跟随 `Xft.dpi` 缩放，不跟系统主题（浅色/深色）；
- 远程视口依赖同目录的 `lrc-client-linux`，只拷走面板会打不开画面。

### 实测（yanfa2，X11 `:1`）

v2 实时媒体验收：`scripts/remote/verify-v2-linux.sh`（TCP 基线断言 `proto=2` / 补丁落地 /
快照非黑；`--loss N` 时起 relay + `udp-proxy` 注入丢包，断言会话不断、FEC 恢复、ANCHOR 重发）。

验收脚本：`scripts/remote/verify-panel-linux.sh`（辅助 `panel_assert.py` 做像素断言、
`wm_delete.py` 模拟点关闭按钮；隔离 HOME/XDG 与临时端口 17880/17898，每步打印 PASS/FAIL，
可重复运行；截图输出到 `/tmp/lrc-panel-verify/`，不进仓库）。

测试环境：Ubuntu 24.04.4 LTS、Xorg `:1`（3840×1080 双屏）、`Xft.dpi=96`、release 构建
（脚本 `--build` 现场构建）。**2026-11-27 实测**：最终脚本连续跑 3 次（2 次干净 shell
`env -i` + 1 次普通 shell）均为 **66 PASS / 0 FAIL / 0 SKIP**（单次约 92–93 s）。

systemd 冒烟那一项只把 `HOME`/`XDG_CONFIG_HOME` 指到临时目录，`XDG_RUNTIME_DIR` 用
真实会话值——否则面板内监督器执行 `systemctl --user` 找不到 user bus，会误判 unit
不可用并回落 Direct 模式（验收脚本已把"没有回落 Direct"也作为断言）。

| 验证项 | 操作 | 结果 |
|---|---|---|
| 构建 | `cargo build --release -p lrc-linux -p lrc-panel-linux --bins` | PASS |
| 启动/窗口 | `--dump-layout` 9 个控件齐全；窗口 660×600（与布局一致，DPI=1）、标题「远程控制服务」；截图非纯色/非黑屏 | PASS |
| 服务启停 | 点主开关 → host 进程出现（pid 3411538）、17880 监听、`service_enabled=true`；再点 → host 退出、端口关闭、`service_enabled=false`；状态区两态像素差异 1.5% | PASS |
| 重启服务 | 点「重启服务」→ host PID 变化（3411538 → 3411740），端口持续监听 | PASS |
| 远程视口 | 填 `127.0.0.1:17880` 点「打开远程画面」→ `lrc-client-linux` 进程 + 「lrc viewer」窗口出现并截图；再点关闭 → 进程/窗口消失 | PASS |
| 单实例 | 第二次启动 2 ms 内退出码 0；面板进程数仍 1、窗口仍可见 | PASS |
| 关窗后台 | `WM_DELETE_WINDOW` 后窗口 IsUnMapped、面板/host 存活、17880 仍监听；再启动 → 窗口 IsViewable 唤回 | PASS |
| 开机自启 | 勾选 → `$XDG_CONFIG_HOME/autostart/lrc-panel-linux.desktop` 出现且 Exec 指向面板；取消 → 删除 | PASS |
| 退出清理（直接拉起模式） | 点「退出」→ 面板/host 退出、17880 关闭、单实例 socket 删除 | PASS |
| systemd 模式只读冒烟 | 临时 `HOME`/配置 + `systemd_unit=lrc-host-linux`：`host.running=true`、`service_enabled=true`、未回落 Direct；host 进程数 1→1、现有服务 `MainPID=1794264` 不变、7800 仍监听 | PASS |
| systemd 模式退出 | 点「退出」→ 面板退出后服务仍 active、`MainPID=1794264` 未变、7800 仍监听、host 进程数 1→1、`$XDG_RUNTIME_DIR/lrc-panel-<user>.sock` 已清理（只读，未 stop/restart 现有服务） | PASS |
| 面板显示 P2P 链路 | 面板拉起的视口连上后，状态区「远程画面」行显示 `P2P 中继 · 29 fps · 48 ms · 块模式`；被控中时标题为「正在被远程控制」；关掉视口后恢复「服务运行中」 | PASS |
| 本机 host 的 P2P 链路 | host unit 加 `--signal 118.24.79.47:7801 --room 1 --p2p auto --peer-wait 2`；Linux 控制端带同参数连接 → host 日志 `第 N 条链路接入：path=relay_udp`、客户端 `path=relay_udp`、fps 27–29、`udp_rtt` 40–90 ms；空闲时 host 停在「等客户端登记」，不占会话 | PASS |

截图（`/tmp/lrc-panel-verify/`，不提交仓库）：`panel_start.png`、`paused.png`、`running.png`、
`viewer.png`、`single_instance.png`、`wake.png`、`hidden_wake.png`、`systemd_mode.png`。

## 能力协商（CAPABILITIES v1）

Linux 被控端/主控端已接入 `spec/CAPABILITIES.md` 的 `CLIENT_CAPS(0x08)` / `HOST_CAPS(0x09)`
协商：鉴权成功后客户端先发 ClientCaps，被控端 300ms 内回 HostCaps；任何一端不发，
双方按 legacy 默认值（块模式 + 多屏，无窗口/音视频）继续，**不会断链、不触发重连**。

| 能力 | Linux 被控端 | Linux 主控端 |
|---|---|---|
| 块模式（LOSSLESS/JPEG/RAW） | ✅ 恒声明 | ✅ 恒声明 |
| 多显示器 / 切屏 | ✅ | ✅ |
| 键盘 / 输入法 | ✅（XKB 物理键位 + IBus 守卫） | ✅ |
| FRAME_RATE(0x36) 提示 | ✅ | ✅ |
| 窗口模式 v1（C1–C7） | ✅（X11 EWMH 枚举 + 裁剪式） | ✅（managed 选择） |
| 音频 Opus | ❌ 未接 | ❌ 未接 |
| 视频 H.264 / HEVC | ✅ 按 `--video` 声明 | ✅ ffmpeg 解码 |
| VIEW_ONLY | ❌ 本端不声明 | 收到即丢弃键鼠事件 |

要点：

- **视频通道按交集启动**：客户端没声明可解码的编码时，被控端不创建编码器；
  老客户端因此自动退回块模式，不再需要额外加 `--video off`。
- `DisplayList` 已挪到能力协商之后发送（此前它在 `AuthResult` 之前，
  老客户端会在握手阶段报“期望 AuthResult”）。
- 协商结果只降级能力，不会因为 300ms 没等到对端消息就把会话判失败。

## 窗口模式 v1（C1–C7）

被控端用 X11 EWMH 枚举可投送窗口（`_NET_CLIENT_LIST_STACKING`，标题取 `_NET_WM_NAME`），
跳过 dock/desktop/menu/tooltip 等外壳窗口；主控端在 managed 模式下输出窗口列表并接受选择。

| 契约 | 实现 |
|---|---|
| C1 | 鉴权 + 能力协商后立刻发 WindowList（新端不再走 1 秒探测） |
| C2 | 视口变更先发 CaptureRect，随后重建 X11 采集区域并强制下一帧 FULL |
| C3 | 帧空间 = 视口矩形，块坐标以视口左上角为原点（裁剪式抓取） |
| C4 | 输入注入原点 = 视口原点（`set_pointer_origin`），光标坐标同口径 |
| C5 | 窗口关闭/最小化由 `WindowHost::tick` 检测：回桌面或暂停发帧并刷新列表 |
| C6 | CaptureRect 节流 100ms（`lrc-window` 内部合并拖动/缩放） |
| C7 | 会话内 id 由窗口句柄单调分配，不复用 |

managed 协议（供 `lrc-panel-linux` 等上层调用）：

    被控端 → 客户端：windows <generation> <id>:<w>x<h>:<title> ...
    客户端 → 被控端：select-window <generation> <id>   # 0 = 整桌面，4294967295 = 刷新

`<generation>` 与 displays 一致：重连后旧命令会被丢弃。标题里的空白替换成 `_`，最多 40 字符。

限制（v1）：

- **裁剪式抓取**：被其他窗口遮挡时看到的是遮挡内容（截屏语义，与 Windows 版一致）。
- 窗口视口下**只用块模式**：切进窗口会丢弃视频编码器，本会话不再恢复。
- 仅 X11；Wayland 不在范围。
- 主控端非 managed 模式没有窗口选择 UI（能力位仍声明，列表只进日志）。

## 链路语义契约：EOF ≠ 读超时（P0，必须两端都重新编译）

`lrc-transport` 的 `LinkReader::recv_timeout` 从这次修复起严格区分两种"没拿到消息"：

| 结果 | 含义 | 上层该怎么处理 |
|---|---|---|
| `Ok(None)` | **真超时**，对端还活着 | 继续轮询（同时检查 stop/quit/看门狗） |
| `Err(UnexpectedEof)` | **对端关闭**（TCP 收到 FIN） | 立刻结束会话、置 peer_gone、回 accept |

以前两者都是 `Ok(None)`，被控端的 `reader_loop` 把 FIN 当"暂时没数据" `continue`，
而 `read` 在 EOF 上会立刻返回 —— 没有阻塞点的纯忙循环。后果：一个 CPU 核 100%、
`stop` 永不置位、会话不结束、单会话的 host 再也不 `accept`。**Linux 平台同样存在**
（不是 Windows 独有）。改动在共享 crate，所以**任何一端都要重新编译**才生效，
包括已经装在 `~/lrc/bin/` 的 `lrc-host-linux`。

### 所有调用点（截至本次修复）

| 位置 | 处理 | 结论 |
|---|---|---|
| `lrc-host-linux.rs` 握手 `recv_msg_timeout` | `Ok(None)`→握手超时；`Err`→读失败 | 正确 |
| `lrc-host-linux.rs` `reader_loop` | `Ok(None)`→continue；`Err`→break + peer_gone + stop | 正确 |
| `lrc-client-linux.rs` 握手 | `Ok(None)`→继续轮询；`Err`→Transient 重连 | 正确 |
| `lrc-client-linux.rs` 会话循环 | `Ok(None)`→查 quit/stalled；`Err`→Disconnected | 正确 |

新增调用点时请照此表处理：把 `Ok(None)` 当"断开"或把 `Err` 当"没数据"，都会重现问题。

### 回归验证（不需要 Windows 端）

`scripts/remote/eof_probe.py` 用纯 Python 走完握手后 `shutdown(SHUT_WR)`（只关写方向、
进程继续存活），然后采样 host CPU 并尝试第二个客户端：

```bash
PID=$(systemctl --user show -p MainPID --value lrc-host-linux)
python3 scripts/remote/eof_probe.py --port 7800 --pid "$PID" --seconds 4
```

实测对照（yanfa2，X11 :1，`--monitor DP-1`）：

| 构建 | 半断开后 CPU | 日志 | 第二个客户端 |
|---|---|---|---|
| 修复前（线上旧二进制） | **104.4%**（占满一核） | 停在推流统计，**无**"会话结束" | **握手超时** |
| 修复后 | **0.0%** | 立刻"客户端连接结束（对端关闭了连接）"→"会话结束"→"等待 TCP 客户端连接" | **握手成功** |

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
- 视频通道的**自适应降级**（Linux 端有 `--video off|auto|h264` 可手动指定）
- **Linux 被控端会话内切换采集范围**（`--monitor` / `--region` 在启动时生效，默认采集整张 X root）
- **Wayland**（只支持 X11；Wayland 会话下采集要换 PipeWire+portal）
- 显示器热插拔：会话开始时枚举一次，插拔后要重连（见 docs/DISPLAY-SWITCH.md §6）

## 构建/测试

```powershell
# 同步源码到 yanfa2 并构建
powershell -NoProfile -File scripts\remote\linux-build.ps1
powershell -NoProfile -File scripts\remote\linux-build.ps1 -CargoArgs "test -p lrc-linux"
# 一键安装（构建 + 装 bin + 桌面入口 + systemd 用户服务）；只要一台屏时加 -Monitor
# 面板 lrc-panel-linux 也一并装上，默认接管这个 systemd 服务
powershell -NoProfile -File scripts\remote\install-linux-clients.ps1 -Legacy -Monitor DP-1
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
