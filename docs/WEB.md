# LRC 浏览器远程桌面

外网访问时，登录[门户](https://118.24.79.47/portal)，在「公司」分组选择「LRC Web 远程桌面」，或[直接打开 LRC Web](https://118.24.79.47/lrc/)。门户登录后仍需使用下列一种方式连接。在运行 `lrc-web` 的电脑上也可打开 <http://127.0.0.1:8088/>。新部署见第 2 节。

| 连接方式 | 何时使用 | 认证与链路 |
|---|---|---|
| **LRC 账号**（默认） | 从「我的电脑」选择同一账号下允许被控的电脑 | 网关申请短期授权，依次尝试 WebRTC 浏览器直连、网关本机 TCP（可选）、网关 UDP 直连、UDP 中继 |
| **本机密码** | 连接网关管理员指定的独立被控端 | `/ws` → 固定 TCP 上游 `--host`，浏览器用共享密码完成 HMAC 握手 |

**账号密码会发送给当前 Web 网关。** 只在可信网关登录。账号入口限回环或明确配置的同源 HTTPS。WebRTC 直连时，浏览器与被控端助手之间的画面和输入由 DTLS 加密。若自动回退，网关到被控端的 UDP 流量为明文。部署前请阅读第 4 节的信任边界。

## 1. 登录和连接

1. 在目标电脑的 LRC 面板登录并开启「允许本机被控」，保持面板运行。
2. 浏览器选择「LRC 账号」，使用同一账号登录。在个人设备上可勾选「记住账号和密码」，登录成功后按浏览器提示保存。下次打开页面时可由密码管理器填写，仍需手动登录。在「我的电脑」中选择状态为「可连接」的设备。列表自动刷新，也可以点「刷新」。
3. 连接后点击状态栏中的链路名称查看传输路径或回退原因。若提示未收到应答，先检查目标电脑上的助手和信令。若已收到应答但直连未建立，再检查两端的 UDP 和 VPN 分流。点「断开」返回设备列表，可以再次连接或切换目标。被控端主动结束会话时也返回列表。
4. 在设备列表点「退出登录」。账号 WebSocket 断开或登录失效后需要重新登录。「忘记账号」会移除本页保存的账号名。已保存的密码可在浏览器密码管理器中删除。

| 状态栏 | 画面、键鼠和剪贴板的传输路径 |
|---|---|
| WebRTC 浏览器直连 | 浏览器与目标电脑上的 `lrc-webrtc` 建立加密通道。点击链路名称可查看是否通过浏览器所在电脑的指定网卡发送 |
| 网关本机 TCP | 浏览器通过 WebSocket 连接网关，网关通过 `127.0.0.1` 连接同一台电脑上的受管被控端 |
| 网关 UDP 直连 | 浏览器通过 WebSocket 连接网关，网关与目标电脑通过 UDP 直连 |
| UDP 中继 | 浏览器通过 WebSocket 连接网关，网关和目标电脑经 `lrc-relay` 转发数据 |

**WebRTC 浏览器直连也使用 UDP。** 端口 `7801/UDP` 同时提供 STUN、信令和中继，看到 UDP 流量无法判断桌面是否经过中继。通过门户访问时，只有第一行的画面和输入绕过门户。其余三行都经过门户的 WSS 和 SSH 隧道到达网关，「网关本机 TCP」可省去网关到被控端之间的公网绕行。

浏览器只能发起控制，不会出现在「我的电脑」中。换浏览器、清除网站数据或使用隐私窗口后重新登录，也不会留下离线的「Web 浏览器」记录。实际电脑离线时仍会保留在列表里。

### 设备模式与输入

登录页底部的「设备模式」默认显示识别结果。网页结合浏览器提供的设备标识、平台、触摸能力和屏幕尺寸推断当前控制端类型。浏览器的桌面模式或隐私保护可能隐藏这些信息。识别有误时可以手动选模式，当前浏览器会记住选择，选回「自动」即可清除。旋转、分屏和调整窗口大小只影响布局。

| 控制端 | 操作与布局 |
|---|---|
| 手机 | 轻点左击，单指滑动拖拽，长按半秒右击。双指可缩放、平移或滚动。横屏时隐藏底部统计栏 |
| 平板 | 轻点左击，单指滑动拖拽，长按半秒右击，双指滑动滚动。外接鼠标和触控笔保持直接操作 |
| MR 头显 | PICO 等头显优先使用更大的按钮和指向高亮，手柄点击画面不会自动拉起输入法 |
| 电脑 | 保留鼠标、实体键盘和输入法。即使缩小窗口也不会因此改成手机输入模式 |

**手机查看细节**时，在目标位置双指张开或捏合，可在完整画面和 5 倍之间缩放。也可点工具栏的「放大」直接放大到 2 倍。放大后双指同向滑动可平移画面，点工具栏的倍率即可还原。还原后双指同向滑动可滚动远端页面。缩放只影响本机显示，仅观看时也可使用。

手机、平板和 MR 输入文字时，先点远端的输入位置，再点工具栏的「键盘」。点回画面可收起软键盘，手机和平板收起键盘的第一次触摸不会点击远端。外接实体键盘仍可直接使用。只读会话不显示「键盘」按钮。窄窗口的显示器切换和剪贴板操作在「更多」内。

连接独立密码模式的被控端时选择「本机密码」，输入该被控端的共享密码。这里的“本机”指网关配置的上游。密码模式支持网络中断后自动重连，鉴权失败时返回登录页。账号授权和共享密码不能互换。

## 2. 启动网关

Linux 上的账号目录客户端需要 `curl` 和受信任的系统 CA。使用发行版内置的目录时，在仓库根目录执行

```bash
cargo build --release --locked -p lrc-web
./target/release/lrc-web --listen 127.0.0.1:8088 --host 127.0.0.1:7810
```

使用账号连接其他电脑时无需运行本地被控端。自建目录可追加 `--directory https://directory.example.org`，填写目标电脑使用的 HTTPS 目录地址，可含端口，不附加路径、`/v1` 或结尾斜杠。

如需同时使用「本机密码」，在目标 Linux X11 桌面的另一个 Bash 终端启动独立被控端。下面的命令从终端隐藏输入共享密码，使用当前 `DISPLAY`。

```bash
cargo build --release --locked -p lrc-linux --bin lrc-host-linux
(
  read -rs -p '共享密码 ' LRC_PASSWORD
  printf '\n'
  test -n "$LRC_PASSWORD" || exit 1
  export LRC_PASSWORD
  exec ./target/release/lrc-host-linux --listen 127.0.0.1:7810 \
    --display "$DISPLAY" --video off --p2p off
)
```

| 参数 | 默认值 | 用途 |
|---|---|---|
| `--listen` | `127.0.0.1:8088` | HTTP 与 WebSocket 入口 |
| `--directory` | 与桌面端相同的发行版配置 | 账号模式使用的 HTTPS 目录 |
| `--host` | `127.0.0.1:7800` | 仅供密码模式连接的 TCP 上游。yanfa2 指定 `7810`，避免与账号面板的 `7800` 混用 |
| `--allow-origin` | 空 | 可重复。反向代理部署账号入口时列出浏览器访问的完整 HTTPS 来源 |
| `--max-sessions` | `4` | 两个入口共用的 WebSocket 并发上限，范围 1–64。登录后停留在设备列表也占用一个名额 |
| `--title` | `lrc Web 远程桌面` | 自定义页面标题 |

`GET /healthz` 返回 `ok`，只表示网关可响应请求。`GET /api/info` 返回标题、版本、协议、`accountEnabled`、浏览器使用的 `rtcStun` 和网关是否支持重试的 `rtcRetry`。若 `--directory` 与编译时的默认目录不同，`rtcStun` 为空，浏览器仍可尝试局域网直连。

### 启用 WebRTC 浏览器直连

1. **账号目录**。更新[目录服务](../scripts/deploy/directory.py)。若反向代理按路径设置白名单，在保留原有账号接口的同时，允许向 `/v1/rtcwait`、`/v1/rtcoffer`、`/v1/rtcanswer`、`/v1/rtcclaim` 和 `/v1/rtcfallback` 发送 POST。让这五个接口使用同一目录进程，协商数据只保存在内存中。`rtcwait` 长轮询最长 18 秒，代理读取超时应大于 18 秒。
2. **网关和信令服务**。更新 `lrc-web` 和 [`lrc-relay`](../crates/lrc-relay/src/server.rs)。默认的 `118.24.79.47:7801/UDP` 同时提供 STUN 地址发现、LRC 信令和 UDP 中继。浏览器和助手还需能通过 UDP 互访。WebRTC 未配置 TURN。
3. **被控电脑**。将 [`lrc-webrtc`](../apps/lrc-webrtc/) 与新版面板放在同一目录，保持 `p2p=auto` 并允许本机被控。面板在受管被控端的 TCP 监听就绪后自动启动助手。助手通过 `127.0.0.1` 连接该端口，无需向公网开放。Windows 用户在托盘退出旧版 LRC，完整解压新版桌面包后运行包根目录的 [`start-lrc-p2p.cmd`](../scripts/start-lrc-p2p.cmd)。
4. **浏览器**。使用支持 `RTCPeerConnection` 和有序可靠 DataChannel 的浏览器，刷新页面后重新选择电脑。浏览器不支持 WebRTC、助手缺失或协商失败时，网关会接手连接。

目录接口的 Nginx 配置见[线上白名单片段](../scripts/deploy/lrc-directory-locations.conf)。Linux 从源码构建助手时，在仓库根目录用 Go 1.24 或更新版本执行 `(cd apps/lrc-webrtc && go build -o ../../target/release/lrc-webrtc .)`。安装时将该文件复制到实际运行的面板所在目录。

### 网关和被控端同机时启用回环 TCP

仅当网关所在电脑也在「我的电脑」中时需要此设置。让网关与面板使用同一系统用户和配置目录。将 `LRC_WEB_LOCAL_PORT` 设为面板管理的被控端端口，默认不启用此回退。下面的示例保留了独立的密码入口。

```bash
LRC_WEB_LOCAL_PORT=7800 ./target/release/lrc-web --listen 127.0.0.1:8088 --host 127.0.0.1:7810
```

网关从面板维护的 `$XDG_CONFIG_HOME/lrc/personal-device.txt`（默认 `~/.config/lrc/personal-device.txt`，Windows 为 `%APPDATA%\lrc\personal-device.txt`）读取设备 ID 和「允许本机被控」状态。只有设备 ID 与授权目标一致、允许被控且目录确认可以回退时，网关才连接 `127.0.0.1:7800`。无需开放公网 TCP 端口。浏览器和目录都不能指定此连接的地址。

## 3. 架构与协议

```text
账号信令    浏览器 ── /ws/account ── lrc-web ── HTTPS ── 账号目录 ── HTTPS ── 被控端面板和助手
首选传输    浏览器 ── WebRTC DataChannel ── lrc-webrtc ── 回环 TCP ── 受管被控端
本机网卡    浏览器 ── 回环 UDP ── 本机指定网卡 ── WebRTC ── lrc-webrtc ── 回环 TCP ── 受管被控端
同机回退    浏览器 ── /ws/account ── lrc-web ── 回环 TCP ── 本机受管被控端
UDP 回退    浏览器 ── /ws/account ── lrc-web ── UDP 直连或中继 ── 受管被控端
本机密码    浏览器 ── /ws ── lrc-web ── TCP ── 独立密码模式被控端
```

### 3.1 握手与会话

- **账号**。一条 WebSocket 对应一次目录登录。网关以「Web 浏览器」身份登录，约每 8 秒向目录发一次心跳。选机后，网关按设备 ID 申请授权，核对控制端与目标。直连期间保持这条 WebSocket，供心跳、断开和退出使用。
- **浏览器直连**。浏览器与助手经网关和目录交换 SDP，由 ICE 选择可用的直连地址。DataChannel 建立后，助手向目录领取本次会话密钥，与本机受管被控端完成 `SessionHello` 和双向身份验证。被控端仍通过面板核实授权。
- **首次 ICE 探测超时**。收到有效应答后约 4.5 秒仍未连通，支持重试的浏览器和网关会用同一授权发起一次新协商。助手发出第二次应答后延迟约 350 毫秒添加浏览器候选，让浏览器有机会先发探测包。此举有助于部分 NAT 建立映射，无法保证穿透。未收到应答、ICE 已连通或桌面已建立时跳过这次重试。重试不会延长授权有效期。
- **回退**。WebRTC 建立失败或持续断开时，网关在原授权有效且旧连接释放后重新握手。同机时优先尝试已配置的回环 TCP。目标不匹配、未启用或回环传输失败时，网关可按目录指定的 IPv4 信令地址和房间尝试 UDP 打洞，失败后使用 UDP 中继。网关忽略设备上报的 TCP 和 SSH 地址。回环认证被拒或用户取消时停止连接。回退后重新选机才会再次尝试浏览器直连。
- **本机密码**。网关在 `/ws` 和指定 TCP 连接之间透传二进制数据。网页发送 `ClientHello(version=1)`，用共享密码与双方随机数计算 HMAC-SHA256。受管被控端需要目录授权，只接受账号握手。

账号目录将 `web-` 加 32 位小写十六进制数的 ID 视为临时控制端。登录期间目录保留认证和会话关联所需的记录，设备列表不返回这些记录。退出登录时目录立即回收临时记录。若网关异常退出，目录在同一账号后续登录或心跳时回收超过 30 秒未更新且没有有效授权的记录。已发给被控端的授权会保留到被控端确认会话状态或会话结束。旧版遗留的离线记录也随登录或心跳清理。部署此修复需更新[账号目录服务](../scripts/deploy/directory.py)。

### 3.2 画面与输入

所有路径在鉴权后共用带 4 字节小端长度前缀的 v1 消息和浏览器绘制逻辑。WebRTC 助手按最多 16 KiB 分片传输，助手和网关均不转码。浏览器用内嵌的纯 JS fzstd 解码无损块，使用 Canvas 逐块显示，静止时无需重复发送画面。心跳与保活仍会产生流量。

| 环节 | 实现 |
|---|---|
| 能力 | `ClientCaps` 声明 `MULTI_DISPLAY \| KEYBOARD \| IME \| CLIPBOARD \| FRAME_RATE_HINT`；不声明 `VIDEO_*` / `AUDIO_OPUS` / `WINDOW_MODE` |
| 画面 | `VideoFrame(0x10)` 按 `seq` 归并分片。增量只替换同一 `idx` 的异步 JPEG 任务。整帧首片、换视口、换网格或断线时作废旧任务 |
| 块解码 | LOSSLESS mode 0–3（zstd + 左预测/原样/palette8/palette4）、JPEG（跳过 5 字节块头）、RAW（BGRA） |
| 光标 | `CursorShape` BGRA 位图与 `CursorPos` 局部坐标在独立 Canvas 上合成。移动时只擦除上次绘制的矩形，空位图隐藏光标 |
| 输入 | Pointer Events → MouseMove/MouseButton/Wheel；`KeyboardEvent.code` → PC set1 scancode + extended；IME `compositionend`/文本输入 → KeyUnicode（30ms 按下/抬起节奏） |
| 剪贴板 | 文本 `Clipboard(0x37)` SET 双向；工具栏“发送剪贴板/取回剪贴板” + paste 事件 |
| 多屏 | `DisplayList` 填充下拉框；`SelectDisplay` 切换并按目标尺寸重建画布 |
| 流控/保活 | 每个 VideoFrame 回 `VideoAck`，从成功的 `AuthResult` 起逐条累计完整 payload，排除 4 字节长度前缀。状态栏仍显示原始接收字节。每秒 `Ping`，异常或缺帧时发 `RequestFull` |
| 只读 | HostCaps 带 `VIEW_ONLY` 时禁用键鼠并提示 |

点击画面后键盘事件发往远端。工具栏提供切换显示器、全屏和文本剪贴板操作。剪贴板需要浏览器权限、安全上下文和被控端支持。部分系统快捷键由浏览器或操作系统截获。Web 端暂不支持 v2 媒体、H.264/HEVC、音频、单窗口选择、相对鼠标及文件传输。每个被控端仍是单会话。

### 3.3 VPN 环境与会话内切换

两端借同一个 VPS 出口上网时，VPN 可能隔离客户端或不支持同一公网地址下的 UDP 回流。即使双方都拿到 STUN 地址，仍可能互相收不到探测包。仅凭超时无法确定是 VPN 所致。先按第 7 节确认失败阶段。若网络策略允许，可让浏览器和被控端助手临时走各自的本地网络，再次连接对比。无需全局关闭 VPN，单独让门户域名绕过 HTTP 代理也无法控制发往对端的 ICE 探测。

`LRC_UDP_INTERFACE` 控制网关和被控电脑上 LRC 进程的 UDP 出口。**浏览器的 WebRTC 出口由浏览器、操作系统和 VPN 策略决定**，网页无法指定网卡。该变量不会改写系统路由表、其他应用代理、DNS 或 HTTPS 目录配置。选择物理网卡可能让 LRC 流量绕过 VPN，对端可以看到实际出口地址。

| 配置 | 作用 |
|---|---|
| 未设置 `LRC_UDP_INTERFACE` 或值为 `off` | 原生 UDP 采用系统路由，助手使用默认 ICE 候选 |
| `signal` | 采用系统到信令服务器的路由网卡，该网卡可能是 VPN |
| 网卡名或 `index:数字` | 指定 Linux 网卡名、Windows 网络连接别名或接口索引 |

**控制端浏览器和网关在同一台 Linux 电脑上**时，可在网关进程设置 `LRC_UDP_INTERFACE=signal` 和 `LRC_WEB_LOCAL_ICE=118.24.79.47:7801`。后一个值必须是可信的 LRC IPv4 STUN 服务，默认不启用。当前门户已启用。若 VPN 对 STUN 地址和对端地址使用不同路由，第二轮协商会同时尝试原有浏览器候选和本机固定网卡的 UDP 套接字，无需改变系统路由。物理网卡会让该会话的数据绕过 VPN。移除 `LRC_WEB_LOCAL_ICE` 可关闭此功能。

网关仅在本机 STUN 映射地址与浏览器声明的映射 IP 相符时附加候选。回环端口只接受本机浏览器公布的端口，核对本次 ICE 凭据和消息完整性，外侧套接字只与被控端应答中的公网 UDP 候选通信。双向验证后可转发加密 DTLS 数据包，密钥仍由浏览器和被控助手协商。断开或者切换到网关链路时回收套接字。远程浏览器不能借用这台电脑的端口。日志 `path=webrtc local_ice=true` 表示使用了本机网卡，画面和输入不经过门户服务器。这里的同机指**浏览器与网关**，与“网关本机 TCP”要求的**被控端与网关**不同。

WebRTC 助手在选定网卡上收集 ICE 候选，尝试固定 IPv4 UDP 出口。找不到可用网卡时采用默认候选。若选中的 VPN 网卡阻止直连，助手不会自动改试另一张物理网卡。即使选择物理网卡，VPN 的强制隧道、防火墙或 NAT 限制仍可能使直连失败。

网关和被控端的原生 UDP 信令、打洞和数据共用各自的套接字。若指定接口无法使用、首轮信令发送失败或 1 秒内无回复，端点会通过系统路由重试。

- **Linux** 可在启动命令前添加 `LRC_UDP_INTERFACE=signal`。本机的网关和面板通过各自的 systemd 用户服务配置 `80-lrc-p2p.conf` 启用此设置。面板启动的子进程会继承它。
- **Windows** 的 `start-lrc-p2p.cmd` 优先使用有 IPv4 默认路由的活动物理网卡。若未找到，则采用信令网卡。多网卡时可在 PowerShell 中执行 `$env:LRC_UDP_INTERFACE='Wi-Fi'` 后运行 `.\lrc-panel.exe`，需填实际网卡名。启动器不会写全局环境变量，也不会更改现有开机启动设置。
- **网关 UDP 链路切换**。初始打洞限时 2 秒。退回中继后，支持此功能的账号端点会在完成双向身份验证后通过中继协商，再向原信令返回的对端发送带会话认证的探测。双方均有收包且连续两次挑战应答成功后，各自切为网关 UDP 直连。保留原序号、ACK、画布与会话。直连期间每 4 秒经中继保活。若持续约 1.75 秒未能验证直连，恢复中继并继续探测。强制中继、旧版端点和独立密码模式不会在会话中升级。新版控制端完成身份验证后会通知信令服务停止重发已经处理的连接请求。若同一公网 IP 上的端口变化，收到新端口的有效签名探测后，连续两次验证返回路径才允许切换。公网 IP 改变或两边都无法收到探测时仍可能需要重新连接。
- **后台连接**。窗口失焦时释放按键，仍可观看。隐藏标签页时请求每秒最多一帧，返回时恢复原帧率并请求完整画面。账号网关每两秒探测浏览器的 WebSocket 连接。仅在收到本轮响应且网页控制消息暂停时，网关才向被控端补发心跳。WebRTC 助手根据当前 ICE 连接的新响应独立保活。电脑休眠、标签页被系统回收、网络中断或授权撤销后仍可能需要重新连接。
- **帧率和解码** Web 中继目标从 20 FPS 开始。往返延迟达到 250 毫秒、心跳超时或数据积压时连续两次降一档。延迟不超过 150 毫秒且队列稳定五次后升一档。各档为 8、12、16、20 FPS。直连和本机 TCP 的目标上限为 60 FPS，实际受主机配置和画面变化量限制。浏览器最多同时解码 8 个 JPEG 块，同一位置尚未开始的解码只保留最新一份。

状态栏显示实际链路、往返延迟、实测帧率和目标帧率。网关日志记载 WebRTC 建立或回退、网关 UDP 链路变化及其每 10 秒的网络统计。看到「UDP 中继」时可以继续操作。

## 4. 访问和信任边界

- **回环**。默认入口使用 `127.0.0.1`。账号模式检查对端地址、`Host` 和同源 `Origin`。页面还要求浏览器安全上下文。普通局域网 HTTP 地址不开放账号登录。
- **HTTPS 反向代理**。让代理终止 TLS 并支持 WebSocket 升级，保留浏览器原始 `Host`（含非默认端口）和 `Origin`。网关追加例如 `--allow-origin https://remote.example.org`，账号 WebSocket 仍要求同源。保持代理到网关的链路私有，限制外部直接访问网关端口。`--allow-origin` 不提供 TLS，也不会检查代理证书。对密码入口，此参数会额外放行所列来源。
- **账号凭据**。网页把账号密码交给网关，网关在内存中短暂使用它向 HTTPS 目录登录。目录令牌和会话密钥不发给页面。面板通过标准输入将被控端令牌交给助手。协商时浏览器、网关、目录与助手会接触包含网络地址的 SDP。前端在 `localStorage` 中保存随机生成的浏览器设备 ID、用户选择的设备模式和主动勾选记住的账号名。密码由浏览器密码管理器保管，网页不会把密码写入 Web Storage。若禁用自动填充、使用隐私模式或浏览器不支持静默填写，可手动选择已保存的登录信息。退出或 WebSocket 断开时网关尝试向目录注销。同一浏览器配置下多标签页共用设备 ID，重复登录可能使之前的会话失效。
- **共享密码**。本机密码模式由浏览器计算认证应答，协议中不传共享密码。意外断线时页面使用内存中的密码重连。仍需信任提供网页脚本的网关。
- **画面与输入**。WebRTC 的 DTLS 加密终止于目标电脑上的助手，助手到本机被控端走明文回环 TCP。回退后，HTTPS/WSS 或 SSH 转发只保护浏览器到网关这一段。网关到被控端的回环 TCP、UDP 直连、UDP 中继及密码模式 TCP 均传输明文 v1 消息。这一段应使用可信网络或另加保护。不要将明文 HTTP 或裸被控端端口直接暴露到公网。

## 5. yanfa2 部署

| 用户服务 | 本机地址 | 职责 |
|---|---|---|
| `lrc-web.service` | `127.0.0.1:8088` | 提供两个入口，账号模式直接请求目录 |
| `lrc-host-web.service` | `127.0.0.1:7810` | 「本机密码」使用的 X11 被控端，显示 `:1` 的 `DP-1`，视频和 P2P 关闭 |
| `lrc-web-tunnel.service` | VPS 回环 `127.0.0.1:39090` | 用 SSH 反向转发到 yanfa2 的 `127.0.0.1:8088`，断线后自动重连 |

公网入口依赖 yanfa2 在线。VPS 的 HTTPS 站点 `ip-minio` 引入 [Nginx 路由](../scripts/deploy/lrc-web-portal.nginx.conf)，对整个 `/lrc/` 应用 `portal-auth.inc`。认证后剥掉路径前缀、门户 Cookie 和 Authorization，再把 HTTP 和 WebSocket 转发到隧道。`/lrc` 会跳到带尾斜线的 `/lrc/`，页面资源、信息接口和两种 WebSocket 都相对于该目录解析。门户卡片由 VPS 的 `/usr/local/bin/dsh-portal-refresh` 在生成选择页时添加。

yanfa2 的 [网关配置](../scripts/deploy/lrc-web-portal.conf) 安装在 `~/.config/systemd/user/lrc-web.service.d/90-portal.conf`，允许同源入口 `https://118.24.79.47`。其中 `[Service]` 下的 `Environment=LRC_WEB_LOCAL_PORT=7800` 启用同机回退。更新配置后执行 `systemctl --user daemon-reload` 并重启 `lrc-web.service`。[隧道服务](../scripts/deploy/lrc-web-tunnel.service) 使用 `~/.ssh/lrc-ssh-config` 中的 `lrc-vps`。无需开放公网 8088、7800、7810 或 39090 端口。

账号面板按需拉起的 `lrc-host-linux.real` 保持原有配置。`~/.config/lrc/web.env` 的 `LRC_PASSWORD` 只用于 `lrc-host-web`，文件权限保持 600。更改该配置后重启 `lrc-host-web.service`。只升级网关时重启 `lrc-web.service` 即可，已有 Web 会话会断开。

Windows 上可通过已有 SSH 配置转发网关，然后打开 <http://127.0.0.1:8088/>。

```powershell
ssh -F "$env:USERPROFILE\.ssh\lrc-ssh-config" -N -L 8088:127.0.0.1:8088 yanfa2
```

在 yanfa2 检查状态

```bash
systemctl --user is-active lrc-web.service lrc-host-web.service lrc-web-tunnel.service
curl -fsS http://127.0.0.1:8088/healthz
curl -fsS http://127.0.0.1:8088/api/info
ssh -F ~/.ssh/lrc-ssh-config lrc-vps 'curl -fsS -H "Host: 118.24.79.47" http://127.0.0.1:39090/api/info'
journalctl --user -u lrc-web -u lrc-host-web -u lrc-web-tunnel -n 30
```

## 6. 验证记录

```bash
cargo test --locked -p lrc-web
node --test crates/lrc-web/tests/*.test.mjs
python3 -B scripts/deploy/test_directory.py
(cd apps/lrc-webrtc && go test ./...)
```

### WebRTC 与网关回退

[隔离验证脚本](../scripts/verify-web-rtc.py) 在 Linux 上启动临时 HTTPS 目录、测试账号、Chrome、独立 Xvfb 桌面和真实受管被控端。[浏览器测试](../scripts/verify-web-rtc.cjs) 检查协商次数、DataChannel 与 WebSocket 的二进制流量、画面像素和鼠标坐标。脚本还核对目录记录、授权复用和会话清理。测试在同一主机上模拟故障，无法复现实际跨网 NAT 和 VPN 策略。

| 用例 | 预期路径 |
|---|---|
| `direct` | 首次 WebRTC 直连成功，空闲后仍可操作 |
| `retry` | 首轮 ICE 超时，第二轮 WebRTC 直连 |
| `local_timeout`、`local_drop` | 两轮 ICE 超时或已建立的直连中断，回退到「网关本机 TCP」。网页显示 `local_tcp`，目录记录 `tcp` |
| `broken`、`drop` | 目标 ID 与网关本机不同，协商失败或连接中断后使用网关 UDP 直连 |
| `legacy` | 无助手且目标强制中继，使用 UDP 中继 |

先安装 Chrome、Node.js 的 Playwright、OpenSSL、Xvfb、Python Tk 和 `xdotool`，按第 2 节构建助手，再在仓库根目录执行

```bash
cargo build --release --locked -p lrc-web -p lrc-relay -p lrc-linux --bin lrc-web --bin lrc-relay --bin lrc-host-linux
python3 -B scripts/verify-web-rtc.py
```

设置 `LRC_TEST_IDLE_SECONDS=70 python3 -B scripts/verify-web-rtc.py direct local_timeout legacy` 可在三条链路上暂停网页脚本 70 秒，再检查画面、输入和会话编号。

可只运行部分用例，例如 `python3 -B scripts/verify-web-rtc.py retry local_timeout local_drop`。要同时检查公网 STUN 和助手的信令网卡，执行 `LRC_TEST_STUN=stun:118.24.79.47:7801 python3 -B scripts/verify-web-rtc.py`。此时浏览器和助手会向公网 STUN 发送地址发现请求，测试账号、信令目录及桌面仍在本机。

### 门户上线，2026-12-26

已在浏览器从门户打开 `/lrc/`，确认两种登录方式可切换，静态资源及 `/lrc/api/info` 返回 200。账号入口 `/lrc/ws/account` 升级为 101，浏览器收到了网关对超长模拟账号的校验提示。未登录门户时页面、资源、接口和 WebSocket 跳转到门户登录页，跨来源 WebSocket 返回 403。通过 VPS 回环隧道测试 `/ws` 收到了 v1、1920×1080 的 `ServerHello`，随后断开。本次未使用真实账号或共享密码，未操作真实桌面。

### 6.1 账号模式，2026-12-25

[账号登录页](images/web-account-login.png)

隔离环境使用 Chrome、临时 HTTPS 目录与测试账号、本机 `lrc-relay`、Xvfb 和真实 `lrc-host-linux --managed`。登录、列出设备、UDP 直连与强制中继、首帧和重绘、主动断开、再次连接、被控端结束及退出登录均通过。直连测试还在隔离桌面的输入框中确认了鼠标点击和键盘输入，核对了从浏览器发到 X11 的 72,000 字节剪贴板文本。测试未使用生产账号、Windows 真机或公网。

本机更新后，Chrome 打开 8088 默认进入账号登录页。检查了 7810 的 `ServerHello`（1920×1080，v1），未向真实桌面提交密码或发送键鼠事件。跨来源账号握手返回 HTTP 403。

在隔离环境中先阻断两端直连，再放开直连并阻断中继数据，最后恢复中继并再次阻断直连。三段实际画面像素和鼠标坐标均匹配，Web 与主机报告的链路一致，目标帧率依次为 20、60、20。全过程只有一次授权、一条 WebSocket，未重连。Windows 版本经 GNU 工具链交叉编译，尚未用 Windows 真机和两端实际 VPN 验证。

### 6.2 本机密码模式，2026-12-17

历史画面见 [密码登录页](images/web-login.png) 与 [隔离测试桌面](images/web-desktop-test.png)。当时的登录页早于账号入口。

环境：真实 `lrc-host-linux`（1280×800，`--video off --p2p off`）+ `lrc-web` + Chrome 151（1440×900 视口）。

| 验收项 | 结果 |
|---|---|
| 登录页/标题加载 | 通过 |
| 错误密码提示“密码错误”并回登录页 | 通过 |
| 正确密码握手、HostCaps、DisplayList、首帧 FULL | 通过（1280×800，0 解码错误） |
| 画面像素 | 通过（Canvas 非黑、多颜色） |
| 鼠标移动/点击 | 通过（Xvfb 指针到 300,159；Tk Entry 获得焦点） |
| 键盘 scancode：`hello`、Backspace、Shift+1=`!` | 通过（Tk Entry 文本逐项匹配） |
| 中文组合输入 `你好`（KeyUnicode） | 通过（Tk Entry 文本 `hell!你好`） |
| 剪贴板 host→browser | 通过（X11 xclip 文本进入浏览器快照） |
| 剪贴板 browser→host | 通过（paste 事件文本写入 X11 剪贴板） |
| 主机重启后自动重连 | 通过（浏览器自动恢复 connected 并重新出画） |
| 控制台错误/警告 | 无（修复重复 Close 帧后） |

### 6.3 本机密码模式部署态只读验证，2026-12-17（真实 display :1，1920×1080）

- `systemctl --user is-active lrc-host-web.service lrc-web.service` → 两个 `active`。
- `http://127.0.0.1:8088/` 登录成功；HostCaps features=0x163（窗口/多屏/键鼠/IME/帧率提示）；
  首屏 729 块（JPEG 493 + 无损 236）、0 解码错误、Canvas 采样 2070 个非黑点/201 种颜色。
- 验证后已主动断开，未向真实桌面注入任何键鼠输入。

## 7. 排障

| 现象 | 检查项 |
|---|---|
| 只看见本机密码 | 检查 `/api/info` 中的 `accountEnabled`、浏览器安全上下文、网关版本和反向代理的 Host/Origin |
| 账号登录失败 | 检查目标和网关是否使用同一个 HTTPS 目录、证书是否受信、Linux 网关能否调用 `curl` |
| 设备未出现或不可选 | 确认目标面板登录同一账号、允许被控并保持在线，确认没有其他会话占用，然后刷新列表 |
| 未收到 WebRTC 应答 | 确认目标面板已启动 `lrc-webrtc`，目录代理放行五个协商接口，网关、目录和助手均已更新 |
| 收到应答后 ICE 超时 | 点击链路名称查看哪端缺少 STUN 公网候选。网关日志 `WebRTC ICE` 中的 `host`、`srflx` 分别统计本地和 STUN 映射候选，`retry=true` 表示第二轮。两端都有候选仍不通时检查 NAT、防火墙和第 3.3 节的 VPN 分流 |
| 第二轮日志出现 `legacy_helper=true` | 旧助手能再次应答，但无法让浏览器先探测。请在被控电脑上更新助手。Windows 用户可在已登录的门户下载新版，完全退出旧面板，解压后运行 `start-lrc-p2p.cmd` |
| 怀疑双方共用 VPN 出口 | 网关的 `shared_egress=yes` 表示两端至少有一个 STUN 映射 IP 相同，`no` 表示无重合，`unknown` 表示缺少映射。日志不保存具体地址。共用地址也可能来自同一局域网或运营商 NAT，不能单凭此项判定 VPN 故障 |
| ICE 已连通但仍回退 | 查看助手的 `WebRTC timeout` 日志中的 ICE、DTLS 状态。若数据通道已打开，检查本机受管端口、面板授权和桌面认证 |
| 网关与目标同机却回退到 UDP | 检查网关服务的 `LRC_WEB_LOCAL_PORT`、面板配置目录、目标设备 ID 和允许被控状态，确认受管端口可从回环访问。`--host` 只影响本机密码模式 |
| 网关日志提示「P2P 探测超时」 | 这是网关与被控端之间的原生 UDP 打洞超时。若连中继也不可用，检查这两端能否访问 UDP 信令与中继服务 |
| 本机密码错误或 HTTP 502 | 检查独立被控端状态、共享密码配置及 `--host` 地址。不要向该入口输入账号密码 |
| 键盘没反应 | 点击画面使其获得焦点，确认会话没有标为只读 |
| HTTP 503 | 检查两种入口占用的 WebSocket 总数，退出闲置页面 |

## 8. 实现参考

[账号控制与心跳](../crates/lrc-web/src/account.rs) · [受管连接与授权](../crates/lrc-web/src/managed.rs) · [密码模式 TCP 桥](../crates/lrc-web/src/proxy.rs) · [浏览器交互与绘制](../crates/lrc-web/web/app.js) · [协议](../spec/PROTOCOL.md) · [技术调研](WEB-REMOTE-SURVEY.md)
