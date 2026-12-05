# 多屏幕切换功能设计

> 定位：本文把 `lrc` 已有的多显示器切换（M3，`a4727a5` 引入）**契约固化**，并给出补齐缺口的设计。
> 不是一个从零开始的新功能：线格式 `DisplayList/SelectDisplay`、host 重建采集器、客户端 `Ctrl+Alt+1..9`
> 均已存在且验收通过。文中「现状」指当前代码事实，「目标」指本文提出的改进。
> 相关文件：`docs/DESIGN.md` §2.3 / §4.5、`docs/USAGE.md` §3.2 / §6.4；
> 面板集成见 §10（`crates/lrc-panel/src/ui.rs`、`crates/lrc-supervisor/src/ipc.rs`）。

## 0. 目标与非目标

**目标**

1. 在**一条单流会话内**把被控端画面从显示输出 A 切到显示输出 B，不需要断线重连。
2. 切换后画面、鼠标键盘坐标、光标位置**同时换口径**，不出现「点不准 / 光标错位 / 旧屏残影」。
3. 切换失败（索引不存在、采集器重建失败）对主控端**可感知**，不能静默停在旧屏。
4. 显示器热插拔 / 分辨率变化后，主控端持有的显示列表**保持有效**。
5. 对 TCP / direct_udp / relay_udp 三条路径行为一致（切换是上层消息，与传输无关）。

**非目标**

- 同时观看多屏、画中画、把多屏拼成一个虚拟桌面。
- 自建 IddCx 虚拟显示器（无头机场景）。
- 显示器旋转补偿（当前 `ScreenInfo.rotation` 只记录不使用）与 HDR/10bit（采集侧直接拒绝）。
- Linux(X11) 版的多屏切换（当前明确忽略，见 §8）。

## 1. 概念与坐标口径（钉死）

| 概念 | 定义 | 谁产生 |
|---|---|---|
| `display index` | **DXGI 输出枚举序号**（0 起），不是虚拟桌面从左到右的顺序 | `lrc_capture::list_outputs()` |
| 本地坐标 | 被采集那一路输出内部的像素坐标，左上为 `(0,0)` | 客户端 `InputEvent.x/y`、`CursorPos` |
| 虚拟桌面坐标 | `local + (origin_x, origin_y)`，物理像素 | host 注入 `SendInput` 时用 |
| 客户端画布坐标 | 主控端窗口客户区像素 | 鼠标事件 `lParam` |

换算链（切换前后都用同一套，只是 `origin` 和 `remote_w/h` 变了）：

```
客户端: local_x = client_x * remote_w / client_w      // DESIGN §4.5 等比拉伸，再 clamp
被控端: virtual_x = local_x + origin_x                // DisplayMapping::from_screen
SendInput: normalized = virtual_x * 65535 / SM_CXVIRTUALSCREEN
```

**切换 = 换一路采集器**，不是把同一张虚拟桌面裁到不同区域。因此切换会改变
`remote_w/h`、`origin`、`block grid`、光标坐标系，必须整帧重同步。

## 2. 线格式（v1 向后兼容）

| type | 方向 | 名称 | 状态 |
|---|---|---|---|
| `0x31` | C→H | `SelectDisplay` | 已有 |
| `0x32` | H→C | `DisplayList` | 已有 |
| `0x33` | H→C | `ActiveDisplay` | **新增（本文）** |

已有布局（小端）：

```
DisplayList  : u8 count, count × { u8 index, u32 width, u32 height,
                                    i32 origin_x, i32 origin_y, u8 primary }
SelectDisplay: u8 index
```

新增 `ActiveDisplay`——切换结果的显式确认，解决「客户端发了请求却不知道成没成」：

```
ActiveDisplay { u8 index, u32 width, u32 height,
                i32 origin_x, i32 origin_y, u8 result }
result: 0 = 成功（此消息即新屏的权威尺寸/origin）
        1 = 索引不存在
        2 = 采集器重建失败（保持原屏）
        3 = 该输出不支持（HDR/10bit/尺寸非法）
```

兼容性：老端收到未知 `0x33` 只会在消息循环里打一条 warning 并丢弃（host `reader_loop`、
client `net.rs` 均为「解码失败 → 记录 → 继续」），不会断链；新端收不到 `0x33` 时退化到
「靠 `FULL|KEY` 帧判成功」的旧行为。`MAX_DISPLAYS = 16`，协议索引是 `u8`，合法性由 host 用
`list_outputs().len()` 校验，不能信任客户端。

## 3. 状态机与切换时序

**客户端状态**（`Shared` 中增加 `active_display: AtomicI32`，`-1` = 未知）：

```
UNKNOWN ──DisplayList──> READY ──按快捷键/菜单──> SWITCHING
   ^                       ^                          |
   +----断线/重连----------+----ActiveDisplay(result)-+
                                 成功 → READY + 重置呈现
                                 失败 → READY + 提示，不重置
```

**host 切换时序**（必须发生在 `capture_loop` 循环开头、没有任何 `grab_view()` 借用存活时）：

```
Client                     Host
  |  SelectDisplay{index}    |
  | -----------------------> | reader_loop → shared.request_display(index)  [AtomicI32, 新的覆盖旧的]
  |                          | 循环开头 take_display_request()
  |                          |  ① list_outputs() 校验 index < len
  |                          |  ② open_capturer(index) → ScreenInfo/DisplayMapping
  |                          |  ③ Track::new(W,H) + 清 cached/scaled + force_full
  |                          |  ④ cursor.set_mapping(mapping) + shared.set_origin()
  |                          |  ⑤ 视频编码器按新尺寸重建（相同尺寸则 force_blocks 回块模式）
  |                          |  ⑥ next_grab_at = now（立刻取新屏首帧）
  | <----------------------- | ActiveDisplay{index,W,H,origin,result=0}
  | <----------------------- | VideoFrame{FULL|KEY}（新网格）
  |  重置 surface/宽高比/光标缓存/输入映射；按新帧重绘
```

失败路径：任一步失败 → **不改动任何现有状态**（采集器、Track、origin、视频管线全部保留旧屏），
只回 `ActiveDisplay{result != 0}`，并在 host 日志留下原因。

## 4. 主控端交互设计

- **快捷键（现状）**：`Ctrl+Alt+1..9` → 输出 `0..8`，按下发 `SelectDisplay`，对应的 keyup 被
  `pending_switch_vk` 吃掉，避免把「无主 keyup」转发给被控端。长按重复消息只吃不发。
- **补齐（客户端窗口内）**：`Ctrl+Alt+0` → 主显示器（`DisplayInfo.primary` 为 true 的那个，未必是 index 0）；
  显示输出 `9..15` 通过右键菜单触发（从 `DisplayList` 动态生成）。
- **面板入口**：`lrc-panel` 上也要能点选显示器并看到当前屏，见 §10。
- **状态可见**：标题 / 叠加提示显示「第 N 屏 / 共 M 屏（WxH）」；`--stats` 的 `displays=` 已有，
  增加 `active=` 字段。收到失败 `ActiveDisplay` 时用短提示说明原因，不弹模态框。
- **请求合并**：200 ms 内的连续切换只发最后一次（快捷键连按场景），避免采集器反复重建。

## 5. 被控端切换细节

处理位置固定在 `crates/lrc-host/src/session.rs` 的 `capture_loop` 开头（当前实现已在此处），
原因是 `grab_view()` 返回借用视图，只有循环开头借用已结束，才能安全 `*capturer = fresh`。

切换成功必须同时重置的**全部**状态（漏一项就会出现残影 / 点不准）：

| 状态 | 处理 | 现状 |
|---|---|---|
| `capturer` / `info` | `open_capturer(idx)` 替换 | ✅ |
| `track`（网格 + 块哈希） | `Track::new(W,H)` 重建 | ✅ |
| `cached` / `scaled` / `last_cache_copy` | 清空或刷新 | ✅ |
| `cursor` + `shared.origin()` | `DisplayMapping::from_screen` 后更新 | ✅ |
| 编码管线 | 同尺寸 `force_blocks()`；异尺寸**重新初始化编码器** | ⚠ 现状是永久禁用视频 |
| `force_full` / `next_grab_at` | 强制下一帧 `FULL|KEY`，立即取帧 | ✅ |
| `ActiveDisplay` | 回切屏结果 | ❌ 新增 |

视频通道策略（目标）：尺寸不同时**重建**编码器到新分辨率（复用 `--video` 档位与码率），
重建失败才永久回块模式并告警；同尺寸只需 `force_blocks()` 让客户端重同步。这样切换显示器
不会顺带把视频能力弄丢。

## 6. 热插拔与显示列表刷新

现状：`DisplayList` 只在鉴权后下发一次（`session.rs` 握手段），会话中插拔显示器 / 改分辨率
列表就过期了。目标：

- `capture_loop` 每 **2 s**（或平台事件 `WM_DISPLAYCHANGE`，取先到者）调用 `list_outputs()`，
  把 `(index, W, H, origin, primary)` 签名与上次比较；**仅在变化时**下发新 `DisplayList`
  （静止零发送原则不受影响：该消息极低频）。
- 若当前 `index` 在新列表中消失 → 自动切到 `primary`，走完整切换流程并回 `ActiveDisplay`。
- 客户端收到新列表后更新菜单；若 `active` 不在列表中则置为未知，等待 `ActiveDisplay`。

## 7. 异常与边界

| 场景 | 现状 | 目标 |
|---|---|---|
| 请求不存在的 index | host 日志忽略 | 回 `ActiveDisplay(result=1)`，客户端提示 |
| `open_capturer` 失败 | 日志忽略，保持旧屏 | 同左 + `result=2`，已有重试预算不重置 |
| 快速连按 | `AtomicI32` 自然覆盖，只处理最后一个 | 加 generation 号，避免旧的 `ActiveDisplay` 覆盖新状态 |
| 新屏宽高比不同 | ✅ 客户端按（被控端尺寸）记住了对齐结果，尺寸一变就重新调客户区 | 保持 |
| 新屏尺寸不同 | 视频通道本会话永久禁用 | 重建编码器；失败才禁用 |
| 不同 DPI | 两端 `PER_MONITOR_AWARE_V2`，全物理像素 | 保持；`origin` 必须按物理像素 |
| 新屏是 HDR/10bit | 采集报 `Unsupported` | 回 `result=3`，保持旧屏 |
| TCP / UDP 路径 | 切换与路径无关 | 保持 |
| Linux host | ✅ 支持：`DisplayList` = 0 整屏 + 1.. RandR 显示器，`SelectDisplay` 重建采集区域；客户端（Linux 版）仍忽略 | 客户端侧保持非目标 |
| 面板 `lrc-panel` | ✅ 连上后出现「显示器」下拉框（经视口 stdin 下发 `display N`）；本机被控的 `display=` 配置仍需重启 | 见 §10：监督器 IPC 路由留给本机被控场景 |

## 8. 验收标准

**单元**

- `lrc-proto`：`DisplayList` / `SelectDisplay` / `ActiveDisplay` roundtrip（前两个已有，新增第三个）。
- `lrc-client::display_switch_index`：`Ctrl+Alt+1/9` 命中、缺修饰键不命中（已有）。
- `DisplayMapping`：`local + origin = virtual` 的换算与边界 clamp（新增）。
- `lrc-supervisor::ipc::Command::parse("select-display N")` 正确解析；越界/非数字被拒（新增，见 §10）。
- `lrc-panel::render`：`display=` / `active=` 字段在状态区的文案（新增）。

**集成（真实双屏）**

1. `probe-client --select-display 1` 已能验证：收到 `DISPLAY_LIST` 后发切换、host 日志出现
   「已切换到显示输出 #1」、下一帧为 `FULL|KEY` 且尺寸变为第二屏尺寸。
2. `acceptance.ps1` 增加一段：切屏后抓客户区像素与第二屏源图比对（无损块一致）；点击第二屏
   已知坐标，验证 `SendInput` 落点正确（不落在第一屏）。
3. 负例：发 `SelectDisplay{index=99}` → 收到 `ActiveDisplay(result=1)`，画面未变。
4. 新屏：`ActiveDisplay(result=0)` + `FULL` 帧 + 宽高比自动调整 + 无旧屏残影。
5. 视频模式切不同分辨率屏：编码器重建成功或明确降级块模式，无花屏；静止期仍 0 B/s。
6. 面板：状态区显示当前屏与总屏数；切屏下拉/按钮触发后，host 日志出现切换记录、视口收到新屏 `FULL` 帧；服务重启后从配置 `display=N` 启动对应屏。

**指标**：切换请求到新屏首帧 < 500 ms；切屏后 1 s 内输入映射正确；无残影；不触发重连。

## 9. 实施清单

- [x] 协议 `DisplayList` / `SelectDisplay` 与 proto 单测
- [x] host `capture_loop` 切换、坐标/光标/输入重映射、强制整帧
- [x] 客户端 `Ctrl+Alt+1..9` 拦截与 `displays=` 统计
- [ ] `ActiveDisplay`(0x33) 消息 + 双向处理 + 失败提示
- [ ] 热插拔时 `DisplayList` 刷新 + 当前屏消失自动回主屏
- [x] 客户端每次成功切换重置宽高比（按被控端尺寸记，尺寸变了就重新对齐）/ 光标缓存 / 输入映射
- [ ] 视频编码器按新尺寸重建（失败降级）
- [ ] `Ctrl+Alt+0` 回主屏 + 9..15 菜单 + `active=` 统计
- [ ] `acceptance.ps1` 增加切屏正负例；Linux 文档标注不支持
- [ ] **面板集成（§10）**：监督器 IPC `select-display N` + `status` 暴露 `display/active/display_list`
- [x] **面板集成（§10 的简化版）**：`lrc-panel` 加「显示器」下拉框；命令走视口 stdin（`display N`），显示列表走 stdout（`displays ...`），不占新连接
- [ ] **面板集成（§10 完整版）**：本机被控时经监督器 IPC 下发 `select-display N`（不依赖视口已打开）
- [ ] **面板集成（§10）**：`lrc-ctl display <N>` 命令行入口 + `lrc-ctl status` 显示当前屏

## 10. 面板（lrc-panel）集成设计

### 10.1 现状（代码事实）

- `lrc-panel`（[crates/lrc-panel/src/ui.rs](crates/lrc-panel/src/ui.rs)）只有：状态区、
  「暂停/启动服务」「重启服务」「允许远程接入」「设置」、远程视口地址框 + 「打开远程画面」。
  托盘菜单：显示窗口 / 设置 / 开机自启 / 退出。**没有任何切屏控件**。
- 面板通过 IPC（`crates/lrc-supervisor/src/ipc.rs`）与监督器通信，已支持的命令只有：
  `status` / `restart-host` / `accept on|off` / `start-tunnel` / `stop-tunnel` / `shutdown`。
  没有运行时切屏命令。
- 配置模板（[crates/lrc-supervisor/src/config_file.rs:27](crates/lrc-supervisor/src/config_file.rs#L27)）
  有 `display=0`，但模板注释明确「改完请关掉程序再重新打开，设置才会生效」——面板启动时
  监督器用 `--display <N>` 起 host（[crates/lrc-supervisor/src/daemon.rs:205](crates/lrc-supervisor/src/daemon.rs#L205)），
  这是**启动参数**，不是运行时切换。
- 切屏功能在独立的 `lrc-client.exe` 远程画面窗口里（`Ctrl+Alt+1..9`）。面板的
  「打开远程画面」只是拉起该 exe（[ui.rs:395-440](crates/lrc-panel/src/ui.rs#L395-L440)）。
- **已实现的简化版（2026-12）**：面板加了「显示器」下拉框。列表由受管的 `lrc-client.exe`
  经 stdout 上报（`displays <index>:<w>x<h>:<x>:<y>:<primary> ...`），用户选择后面板往
  视口 stdin 写 `display <N>`，由视口在**已有会话**里发 `SelectDisplay`。
  不占第二条连接、不依赖监督器 IPC；监督器 IPC 路线仍适用于「本机被控 + 面板不打开视口」。

### 10.2 目标

在面板上提供**面向普通用户**的选屏能力：不要求用户记快捷键、不要求打开 `config.txt`、
不用重启服务。点到即切，并在状态区看到「第几屏 / 共几屏 / 分辨率」。

### 10.3 分层：谁发 `SelectDisplay`

关键架构决策：面板**不**自己实现协议栈去连 host（host 是单流，面板连上去会把观看者挤掉，
而且面板没有画面窗口）。切屏请求必须复用现有的单条会话通道。两条可行路径：

| 方案 | 做法 | 评价 |
|---|---|---|
| A（推荐） | 面板经监督器 IPC 下发 `select-display N`；监督器把请求转给**正在运行的 host 会话** | 不占新连接；与 `Ctrl+Alt+N` 共用同一套 host 切换逻辑；面板无需懂协议 |
| B | 面板给视口 `lrc-client.exe` 发窗口消息，由视口在已有会话里发 `SelectDisplay` | 无需改监督器；但要求视口已打开、且要加跨进程消息通道 |

**选 A，B 作为兜底**：面板优先走 A；若监督器报告「无活动会话」（host 不在推流），则提示
「请先打开远程画面」，或退化到 B（后续迭代）。

### 10.4 监督器侧改动（方案 A）

1. **IPC 新命令**：`select-display N`（N 为输出序号，0..15）。
   - `ipc.rs::Command::parse` 增加 `SelectDisplay(u8)`；非数字或 >15 返回错误（新增单测）。
   - `daemon.rs::handle_ipc` 收到后，把请求写入共享状态 `Arc<AtomicI32> select_requested`
     （与 host 会话线程共享）；host 会话循环在循环开头取走（复用 §3 的切换机制）。
   - 若当前无 host 会话在推流：返回 `no active session`，不报错崩溃。
2. **`status` 增加字段**（供面板状态区渲染）：
   ```
   display=1                 // 当前采集的输出序号（host 会话启动时来自配置，切换后更新）
   display_active=1          // host 已确认的当前屏（ActiveDisplay result=0 后更新）
   display_count=2           // 可用输出数（host 枚举后通过监督器共享）
   display_list=0:1920x1080:P,1:2560x1440  // 简化的列表，供面板下拉生成
   ```
   数据源：host 会话在 `DisplayList` 下发 / `ActiveDisplay` 成功 / 热插拔刷新时，
   同步写给监督器共享状态（可通过本地文件/IPC 回写，具体机制在实现时定；面板只认 `status`）。
3. **配置 `display=N` 语义不变**：仍是启动屏。面板切屏**不写回配置**，避免下次启动跳屏；
   如需持久化，单独加 `startup_display` 配置项（可选，非必须）。

### 10.5 面板 UI 改动（ui.rs）

在「本机允许被远程控制」区块下加一行：

```
本机画面来源                      [下拉：第 1 屏 1920x1080 ▾]  [应用]
```

- 下拉项来自 `status` 的 `display_list`，每次 `refresh()`（每秒）刷新；
  当前项来自 `display_active`。没有活动会话时下拉禁用并显示提示文案。
- 点「应用」→ 发 IPC `select-display <index>`；按钮显示「切换中…」，
  下一次 `refresh()` 看到 `display_active` 变化后恢复。
- **状态区**（`render()`）在「画面服务」行下增加一行：
  `画面来源      第 2 屏 / 共 2 屏（2560x1440）`；无会话时显示 `-`。
- 收到切换失败（监督器返回 `result != 0`）时，用 `show_message()` 在状态区提示，
  不弹模态框（沿用现有约定）。
- 控件 ID 新增：`ID_CMB_DISPLAY`、`ID_BTN_DISPLAY_APPLY`（不与现有 100~303 冲突）。

### 10.6 lrc-ctl 命令行

同步加 `lrc-ctl display <N>`（映射到 `select-display N`）与 `lrc-ctl status` 的当前屏字段，
便于脚本/排障（[crates/lrc-supervisor/src/bin/lrc-ctl.rs](crates/lrc-supervisor/src/bin/lrc-ctl.rs)）。

### 10.7 边界与异常

| 场景 | 行为 |
|---|---|
| 无活动 host 会话 | 下拉禁用/提示「请先打开远程画面」；IPC 返回 `no active session` |
| host 会话中途重连 | 面板按 `display_active` 重新同步下拉，不保留未确认的选择 |
| 热插拔导致列表变化 | `refresh()` 自动更新下拉；当前屏消失则显示「来源已移除」并等 `ActiveDisplay` |
| 切换失败（result 1/2/3） | 状态区提示原因，下拉回滚到 `display_active` |
| 面板开着但服务暂停 | 下拉禁用，状态区显示「服务已暂停」 |
| 多客户端竞争 | host 单流，面板请求只作用于当前会话；其它客户端断线后不残留 |

### 10.8 验收（面板部分）

- 单元：`ipc::Command::parse("select-display 1")` 成功、`"select-display 99"` 失败；
  `render()` 包含「画面来源」行且正确显示 `display_active`/`display_count`。
- 集成（双屏）：面板状态区显示 2 屏；下拉选第 2 屏点「应用」→ host 日志出现
  「已切换到显示输出 #1」、视口收到 `FULL` 帧、状态区变为「第 2 屏 / 共 2 屏」；
  重启服务后仍从配置的 `display=0` 启动（切屏不改配置）。
- 负例：服务暂停时下拉禁用；无会话时提示而非崩溃。
