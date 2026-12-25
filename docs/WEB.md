# lrc Web 端远程桌面（lrc-web）

> 状态：2026-12-17。本文描述 **Web 端远程桌面** 的实现、使用、部署与验收；
> 浏览器接入技术选型与外部方案对比见 [WEB-REMOTE-SURVEY.md](WEB-REMOTE-SURVEY.md)。
> 协议本身未改动，仍以 [spec/PROTOCOL.md](../spec/PROTOCOL.md) 与 [spec/CAPABILITIES.md](../spec/CAPABILITIES.md) 为准。

![登录页](images/web-login.png)

![浏览器远程桌面（隔离测试）](images/web-desktop-test.png)

## 1. 一页结论

- 打开浏览器即可远控 lrc 被控端，无需安装客户端；复用现有 `lrc-host`，不改 host 协议。
- 新增一个轻量 Rust 网关 `lrc-web`：托管内嵌前端，并把 `/ws` 的 WebSocket 二进制消息与
  `lrc-host` 的 TCP 连接透明互转。它**不解析 lrc 协议、不保存密码**，只做同源校验与并发上限。
- 浏览器端直接说 **lrc v1 块模式协议**：`ClientHello(version=1)` → HMAC 鉴权 → `ClientCaps`
  → `VideoFrame` 逐块解码绘制 → `InputEvent` 回传。静止时 host 仍保持“零变化零发送”。
- 画面保真：浏览器同时支持 LOSSLESS（zstd + 左预测 / 原样 / palette8 / palette4）、JPEG、RAW，
  文字/UI 块保持无损；不使用整帧重编码，不把文本压成 JPEG。
- 安全默认：网关与独立被控端都只监听 `127.0.0.1`；WebSocket 默认只接受与 Host 同源的 Origin；
  密码只在浏览器内参与 HMAC，不经网关、不落日志。远程访问请走 SSH 隧道或 HTTPS 反向代理。

## 2. 架构

```text
浏览器（lrc-web 内嵌前端）
  app.js / lrc.js / keymap.js / zstd.js(fzstd)
    │  HTTP：/、/app.js、/style.css、/api/info、/healthz
    │  WebSocket：/ws（二进制 = lrc v1 帧，4 字节 LE 长度前缀 + payload）
    ▼
lrc-web（Rust，127.0.0.1:8088）
  ├─ 内嵌静态资源（include_bytes!）
  ├─ RFC 6455 WebSocket 服务端 + 同源 Origin 校验 + CSP
  └─ WebSocket ↔ TCP 透明二进制桥（/ws → lrc-host）
    ▼  TCP（127.0.0.1:7810，长度前缀 lrc v1 帧）
lrc-host-web（独立密码模式 lrc-host-linux）
  采集 X11 桌面 → 64×64 块哈希差分 → LOSSLESS/JPEG/RAW → 发送
  接收 InputEvent / Clipboard / Ping / VideoAck → XTEST / XFixes 回放
```

### 2.1 为什么是“薄网关 + 浏览器原生协议”

调研报告曾把“Rust 网关作为完整 lrc 控制端、浏览器说简化私有协议”列为候选方案；实现阶段经过对比，
MVP 选择了更薄的一层：

| 维度 | 薄网关 + 浏览器原生 v1（本实现） | Rust 网关完整客户端 + 浏览器私有协议 |
|---|---|---|
| 保真 | 直接保留 host 的逐块无损/JPEG 分流，文字无损 | 网关解块后需再编码，无损文字需额外 PNG/无损通道 |
| 延迟 | 无转码，WebSocket 只透传 | 多一次解码/编码；整帧 JPEG 在高分辨率下更重 |
| 密码 | 只在浏览器内参与 HMAC，网关不接触 | 网关持有设备密码或目录凭据 |
| 网关复杂度 | HTTP/WS + TCP 桥，无协议状态机 | 需复用 proto/codec/transport 并实现会话与重编码 |
| 浏览器复杂度 | 需要 JS 协议/块解码与 fzstd | 浏览器更简单 |
| 多观众/账号目录 | 暂不支持（host 单流） | 后续可扩展 |

关键事实：**host 的 v1 块编码器不按 `ClientCaps.codec_mask` 过滤 LOSSLESS**，只声明 JPEG+RAW 仍会收到
zstd 无损块（见 [lrc-codec](../crates/lrc-codec/src/lib.rs)）。因此浏览器端实现了全部 4 种 LOSSLESS 模式；
`zstd.js` 使用纯 JS 的 fzstd（MIT，约 24 KB，内嵌，无网络依赖），不依赖浏览器 `DecompressionStream("zstd")`。

### 2.2 协议映射

| 环节 | 实现 |
|---|---|
| 版本 | `ClientHello.version = 1`，强制 v1；不进入 v2 framing/MediaCaps |
| 鉴权 | `HMAC-SHA256(password UTF-8, nonce_c[16] || nonce_s[16])`；安全上下文用 WebCrypto，明文 HTTP 下回退纯 JS SHA-256/HMAC |
| 能力 | `ClientCaps` 声明 `MULTI_DISPLAY \| KEYBOARD \| IME \| CLIPBOARD \| FRAME_RATE_HINT`；不声明 `VIDEO_*` / `AUDIO_OPUS` / `WINDOW_MODE` |
| 画面 | `VideoFrame(0x10)` 按 `seq` 归并分片。增量只替换同一 `idx` 的异步 JPEG 任务。整帧首片、换视口、换网格或断线时作废旧任务 |
| 块解码 | LOSSLESS mode 0–3（zstd + 左预测/原样/palette8/palette4）、JPEG（跳过 5 字节块头）、RAW（BGRA） |
| 光标 | `CursorShape` BGRA 位图与 `CursorPos` 局部坐标在独立 Canvas 上合成。移动时只擦除上次绘制的矩形，空位图隐藏光标 |
| 输入 | Pointer Events → MouseMove/MouseButton/Wheel；`KeyboardEvent.code` → PC set1 scancode + extended；IME `compositionend`/文本输入 → KeyUnicode（30ms 按下/抬起节奏） |
| 剪贴板 | 文本 `Clipboard(0x37)` SET 双向；工具栏“发送剪贴板/取回剪贴板” + paste 事件 |
| 多屏 | `DisplayList` 填充下拉框；`SelectDisplay` 切换并按目标尺寸重建画布 |
| 流控/保活 | 每个 VideoFrame 回 `VideoAck`，从成功的 `AuthResult` 起逐条累计完整 payload，排除 4 字节长度前缀。状态栏仍显示原始接收字节。每秒 `Ping`，异常或缺帧时发 `RequestFull` |
| 只读 | HostCaps 带 `VIEW_ONLY` 时禁用键鼠并提示 |
| 重连 | 意外断开后 1s/2s/4s/8s/15s 自动重连；密码错/被拒则回登录页显示原因 |

> 说明：Linux host 的 `--ime-guard auto` 默认在会话期间把 IBus 引擎切到 ASCII、断开时还原；这是 host 既有行为。
> KeyUnicode 在 Linux host 上用“临时 keycode 映射”注入；若按下/抬起紧挨着发送，应用可能在映射已还原后
> 才处理 KeyPress 而看到 NoSymbol。浏览器端在按下/抬起间保留 30ms，已用 Tk Entry 实测可输入中文。

## 3. 快速使用

### 3.1 本机手动启动

```bash
# 1) 构建（Linux 被控端 + Web 网关）
cargo build --release -p lrc-linux --bin lrc-host-linux
cargo build --release -p lrc-web

# 2) 启动一个独立密码模式的被控端（示例：X11 :1，仅推 DP-1，仅 TCP）
DISPLAY=:1 XAUTHORITY=/run/user/1000/gdm/Xauthority \
  ./target/release/lrc-host-linux \
  --listen 127.0.0.1:7810 --display :1 --monitor DP-1 \
  --video off --p2p off --password 请换成强密码
# 也可用环境变量 LRC_PASSWORD 提供密码（lrc-host-linux 已支持，账号模式会忽略它）

# 3) 启动 Web 网关
./target/release/lrc-web --host 127.0.0.1:7810 --listen 127.0.0.1:8088
```

浏览器打开 <http://127.0.0.1:8088/>，输入被控端共享密码即可。

### 3.2 网关参数

```text
lrc-web --host <IP:PORT> [--listen <IP:PORT>] [--title <标题>]
        [--allow-origin <URL>]... [--max-sessions <N>]
```

| 参数 | 默认 | 说明 |
|---|---|---|
| `--host` | `127.0.0.1:7800` | 上游 lrc-host 的 TCP 地址；本机部署示例用 `127.0.0.1:7810` |
| `--listen` | `127.0.0.1:8088` | Web 入口监听地址；非回环会打印安全警告 |
| `--title` | `lrc Web 远程桌面` | 登录页/工具栏标题，经 `/api/info` 下发给前端 |
| `--allow-origin` | 空（仅同源） | 额外允许的 WebSocket Origin，可重复；用于反向代理改 Origin 的场景 |
| `--max-sessions` | `4` | 同时 WebSocket 会话上限（1..=64）；lrc-host 自身仍是单流 |
| `-h, --help` | — | 帮助 |

其他路由：`GET /healthz` 返回 `ok`；`GET /api/info` 返回标题/版本；其余路径为内嵌静态资源。

### 3.3 操作方式

- **点击画面**后键盘才进入远端；点击工具栏按钮不会抢走隐藏输入框焦点（`mousedown` 阻止默认聚焦）。
- **键盘**：字母/数字/方向键/功能键/小键盘/修饰键按物理位置映射；`Shift+1` 等组合键、`Backspace`、`Enter` 等均已实测。
  中文/emoji 等通过输入法组合或移动端虚拟键盘输入（`KeyUnicode`）。
- **鼠标/触摸**：左/中/右键、拖动、滚轮；单指触摸等同鼠标左键。
- **剪贴板**：远端复制后，浏览器在权限允许时自动同步并提示；也可点“取回剪贴板”。本机内容发远端：点“发送剪贴板”
  或在远端按 `Ctrl+V` 之前先发送（浏览器阻止了默认粘贴，不会直接把本地文本贴进远端）。
- **多屏**：右上角下拉框切换 host 上报的显示输出（Linux 的列表包含整张 X root 与物理显示器，编号以 host 为准）。
- **全屏**：工具栏“全屏”切换浏览器全屏；状态栏显示 FPS、RTT、码率、JPEG/无损/RAW 计数与分辨率。
- **断开**：点击“断开”返回登录页；若被控端重启或网络中断，页面会自动重连并显示进度。

## 4. yanfa2 部署（2026-12-17）

本机已部署为两个用户级 systemd 服务，独立于账号面板的 managed host（端口 7800）：

| 组件 | 单元 | 监听 | 说明 |
|---|---|---|---|
| 独立被控端 | `lrc-host-web.service` | `127.0.0.1:7810` | 新二进制 `~/lrc/bin/lrc-host-web`；`DISPLAY=:1`、`XAUTHORITY=/run/user/1000/gdm/Xauthority`、`--monitor DP-1`、`--video off`、`--p2p off` |
| Web 网关 | `lrc-web.service` | `127.0.0.1:8088` | `~/lrc/bin/lrc-web --host 127.0.0.1:7810 --listen 127.0.0.1:8088` |

- **登录密码**：`~/.config/lrc/web.env` 中的 `LRC_PASSWORD`（权限 600），与账号目录和旧面板的密码分开设置。
  修改后执行 `systemctl --user restart lrc-host-web.service`。
- **访问入口**：本机浏览器打开 <http://127.0.0.1:8088/>。从 Windows 开发机访问时通过既有 SSH 隧道：

  ```powershell
  ssh -F "$env:USERPROFILE\.ssh\lrc-ssh-config" -N -L 8088:127.0.0.1:8088 yanfa2
  # 然后在本机浏览器打开 http://127.0.0.1:8088/
  ```

- **常用运维命令**：

  ```bash
  systemctl --user status lrc-host-web.service lrc-web.service
  systemctl --user restart lrc-host-web.service lrc-web.service
  journalctl --user -u lrc-host-web -u lrc-web -f
  curl -sS http://127.0.0.1:8088/healthz
  ss -ltnp | grep -E ":(7810|8088)\b"
  ```

- **升级二进制**：在源码树构建后 `install -m 0755 target/release/lrc-web ~/lrc/bin/lrc-web`，
  `install -m 0755 target/release/lrc-host-linux ~/lrc/bin/lrc-host-web`，再重启两个服务。
  面板使用的 `~/lrc/bin/lrc-host-linux.real`、`lrc-panel-linux` 与 `~/.config/lrc/config.txt` 均未改动。
- **回滚**：`systemctl --user disable --now lrc-web.service lrc-host-web.service` 即可关闭 Web 入口；
  不影响原有面板/账号远控。

### 4.1 为什么没有直接连 7800 的 managed host

yanfa2 的账号模式面板按需拉起 `--managed` host，它只接受带目录授权的 `SessionHello` 与监督器注入的
一次性 secret，不接受密码模式 `ClientHello`。Web 首期不接目录授权，因此另起一个**独立密码模式**的
`lrc-host-web`（7810）供浏览器使用，和面板的账号远控互不冲突。后续接入账号目录/Grant 的路线见 §6。

## 5. 安全边界

1. **默认仅回环**：`lrc-host-web` 与 `lrc-web` 都只绑定 `127.0.0.1`。不要把 8088 明文 HTTP 直接暴露公网。
2. **远程访问**：用 SSH 端口转发（推荐，见 §4）或在网关前放 HTTPS 反向代理（WSS）。反向代理若改写 Host/Origin，
   用 `--allow-origin https://your.domain` 显式放行；不要用 `--allow-origin *`（不支持通配）。
3. **同源校验**：`/ws` 默认只接受 `Origin` 与 `Host` 同源的浏览器请求；非浏览器客户端无 Origin 时放行。
4. **密码**：只存在浏览器内存与 `web.env`；WebSocket 上只传 HMAC 挑战应答，不传明文密码。网关日志不记录密码。
5. **响应头**：静态资源带 `Content-Security-Policy`（仅 self、无内联脚本）、`X-Content-Type-Options`、
   `Referrer-Policy`、`X-Frame-Options: DENY`；静态响应 `Cache-Control: no-store`。
6. **媒体加密**：lrc v1 TCP 媒体本身不加密（协议现状），因此网关↔host 必须留在本机/受信网络；跨公网请走 SSH 隧道/WireGuard/HTTPS 反代。
7. **浏览器权限**：剪贴板 API 需要安全上下文（`localhost` 或 HTTPS）和用户手势；`http://局域网IP` 下会自动使用纯 JS HMAC 回退，
   但剪贴板可能被浏览器拒绝。

## 6. 已知限制与后续路线

- **只支持 v1 块模式**：不接 v2 媒体/补丁/CC/FEC，不支持 H.264/HEVC 视频、音频、窗口模式 UI、文件传输、相对鼠标。
  优势是保真、简单、静止零发送；运动画面帧率受块模式与 TCP 限制（与 lrc v1 一致，默认 30fps）。
- **只支持密码模式**：账号目录登录/设备列表/Grant 尚未接入；需要独立 `lrc-host-web`。后续可在网关侧接
  `lrc-directory` 的 `allocate/incoming` 与 `SessionHello`，复用现有 `lrc-transport::account`。
- **host 单流**：同时只服务一个浏览器会话；网关 `--max-sessions` 只限制排队，不改变 host 单流语义。
- **快捷键**：浏览器/OS 保留的快捷键（如 `Ctrl+W`、`Alt+Tab`、部分 `Meta` 组合）无法完全拦截；未启用 Keyboard Lock。
- **中文输入**：依赖 IME 提交事件 + KeyUnicode 节奏；长文本输入比原生客户端稍慢（每字符约 50ms）。
- **显示输出列表**：Linux host 把整张 X root 作为 #0 并附带物理显示器；下拉框编号即 host 的 `DisplayList.index`。
- **性能数据**：本机隔离测试 1280×800 全无损、真实桌面 1920×1080 初始帧 493 JPEG + 236 无损、0 解码错误；
  尚未做跨网络/弱网/多浏览器矩阵与 60fps 视频场景评测。
- **下一步**：账号 Grant 接入 → v2/WebCodecs H.264（视频时走块兜底）→ WebTransport/WebRTC → 移动端触控与虚拟按键优化。

## 7. 验证记录（2026-12-17）

### 7.1 单元测试

```bash
cargo test -p lrc-web
# 10 passed：HTTP 解析/Origin、WebSocket 握手/掩码/分片/控制帧、CLI 参数、JSON 转义
```

### 7.2 隔离端到端（Xvfb :99 + Tkinter 输入探针 + 无头 Chrome 151 CDP）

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

### 7.3 部署态只读验证（真实 display :1，1920×1080）

- `systemctl --user is-active lrc-host-web.service lrc-web.service` → 两个 `active`。
- `http://127.0.0.1:8088/` 登录成功；HostCaps features=0x163（窗口/多屏/键鼠/IME/帧率提示）；
  首屏 729 块（JPEG 493 + 无损 236）、0 解码错误、Canvas 采样 2070 个非黑点/201 种颜色。
- 验证后已主动断开，未向真实桌面注入任何键鼠输入。

## 8. 排障

| 现象 | 可能原因 | 处理 |
|---|---|---|
| 打开页面但点连接提示“无法连接被控端或网关” | 网关未启动、host 未监听、端口不一致 | `systemctl --user status lrc-web lrc-host-web`；`curl http://127.0.0.1:8088/healthz`；确认 `--host` 指向 7810 |
| 提示“密码错误” | 误用了面板旧密码或账号密码 | 读取 `~/.config/lrc/web.env` 中的 `LRC_PASSWORD`，或修改后重启 lrc-host-web |
| 502 / 连接立即关闭 | lrc-host 采集失败（X11 认证）或端口被占 | `journalctl --user -u lrc-host-web -n 50`；确认 `DISPLAY=:1`、`XAUTHORITY`、`--monitor DP-1` 存在 |
| 画面全黑 | host 采集失败/显示切换中/浏览器解码异常 | 看状态栏“错误 N”；点击断开重连；检查 host 日志 |
| 键盘没反应 | 焦点不在画面上（先点画面）或被 `VIEW_ONLY` 限制 | 点击远程画面；看状态栏是否显示“仅观看” |
| 剪贴板按钮无效 | 非安全上下文或无权限 | 用 `http://127.0.0.1:8088/` 或 HTTPS；允许浏览器剪贴板权限 |
| 页面 503 | 并发 WebSocket 会话达到 `--max-sessions` | 关闭其他标签页或调大上限（host 仍单流） |
| 与账号面板冲突 | 面板 managed host 占用了 7800 | Web 使用独立 7810，不冲突；不要把 `--host` 指向 managed host |

## 9. 相关文件

| 路径 | 内容 |
|---|---|
| `crates/lrc-web/` | 网关 Rust 代码、内嵌前端与 fzstd 许可 |
| `crates/lrc-web/src/main.rs` | CLI、HTTP 路由、Origin 校验、会话计数、`/ws` 处理 |
| `crates/lrc-web/src/ws.rs` | RFC 6455 WebSocket 服务端实现与测试 |
| `crates/lrc-web/src/proxy.rs` | WebSocket ↔ TCP 二进制桥 |
| `crates/lrc-web/src/http.rs` | 请求解析、响应、Origin 规则 |
| `crates/lrc-web/web/app.js` | 前端 UI、画面/光标、键鼠/IME/剪贴板、重连、统计 |
| `crates/lrc-web/web/lrc.js` | lrc v1 协议编解码、HMAC/SHA-256 回退、帧解析 |
| `crates/lrc-web/web/keymap.js` | `KeyboardEvent.code` → PC set1 scancode 表 |
| `crates/lrc-web/web/zstd.js` | 内嵌 fzstd 0.1.1（MIT，许可见 `web/licenses/fzstd-LICENSE.txt`） |
| `docs/WEB-REMOTE-SURVEY.md` | Web 端远控技术调研与选型 |
| `docs/images/web-*.png` | 登录页与隔离测试截图 |
