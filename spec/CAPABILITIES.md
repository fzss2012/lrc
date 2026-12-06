# lrc 能力协商 v1

> 状态：2026-12-05。协议版本仍为 1；ClientCaps/HostCaps 是可选追加消息。
> 目标：让被控端知道客户端支持什么，避免“移动端必须加 --video off”这类隐式契约。

## 1. 消息

### ClientCaps（0x08，C→H）

    u32 features
    u16 max_fps
    u16 max_block_size
    u8  codec_mask
    u8  audio_mask

固定 10 字节。客户端在鉴权成功后发送一次。

### HostCaps（0x09，H→C）

同上。被控端**只在收到 ClientCaps 后**回复；老客户端不发，新被控端不要主动发。

## 2. feature bits

| bit | 名称 | 含义 |
|---|---|---|
| 0 | WINDOW_MODE | 支持 0x33–0x36 与 C1–C7 |
| 1 | MULTI_DISPLAY | 支持 DisplayList / SelectDisplay |
| 2 | AUDIO_OPUS | 支持 Opus 音频帧 |
| 3 | VIDEO_H264 | 支持 H.264 VideoAu |
| 4 | VIDEO_HEVC | 支持 HEVC VideoAu |
| 5 | KEYBOARD | 支持键盘事件 |
| 6 | IME | 支持输入法 / KeyUnicode |
| 7 | CLIPBOARD | 支持剪贴板（预留） |
| 8 | FRAME_RATE_HINT | 支持 FrameRate(0x36) |
| 9 | VIEW_ONLY | 被控端只投屏/协助，不接收远程控制（仅 HostCaps 有意义） |

codec_mask：bit0 LOSSLESS，bit1 JPEG，bit2 RAW，bit3 H264，bit4 HEVC。
audio_mask：bit0 Opus。

## 3. 协商流程

    鉴权成功
      C → H  ClientCaps
      H → C  HostCaps（可选；收到才回）
      C 等待 300ms
        收到 HostCaps → 使用双方交集
        未收到       → legacy 默认

规则：

- 客户端只在 HostCaps 声明 WINDOW_MODE 时显示窗口入口；不再依赖 1 秒内是否收到 WindowList。
- 被控端只在客户端声明 WINDOW_MODE 时发 WindowList。
- 被控端只在客户端声明 AUDIO_OPUS 时启动音频；视频同理。
- 双方能力取交集；任一方未声明即视为不支持。
- **VIEW_ONLY 例外**：它只有被控端有意义（客户端不需要、也不应该声明它），所以按
  “被控端声明即生效”（OR）处理，不参与交集裁剪。
- HostCaps 声明 VIEW_ONLY 时，客户端隐藏/禁用键鼠入口，显示“仅观看/协助”；
  客户端实现上等价于本地丢弃输入事件（不发 InputEvent）。
- 未知 feature bit 保留，不得因为不认识而断开。

## 4. Legacy 行为

老客户端不发 ClientCaps。新被控端按以下默认值处理：

| 能力 | legacy 默认 |
|---|---|
| 块模式 | LOSSLESS + JPEG + RAW |
| 视频 | 不支持 |
| 音频 | 不支持 |
| 窗口模式 | 不支持 |
| 多显示器 | 支持（沿用旧行为） |
| 键盘/IME | 支持（旧密码/账号模式原有行为） |

老被控端不认 0x08/0x09，按未知消息丢弃；新客户端 300ms 后回退 legacy，不会卡住。

## 5. 媒体选择

- 块模式是永远可用的兜底；视频/音频是可选加速。
- 视频先 H.264，HEVC 后置；两者都通过 VideoAu 发送，互斥于 VideoFrame。
- 客户端声明 VIDEO_H264 后，被控端可在内容适合时切视频；切回块模式时客户端必须清旧帧/残影。
- 音频默认 Opus 48k/2ch/20ms；客户端声明 AUDIO_OPUS 才启动。
- 窗口模式 v1 先保持块模式；窗口 + 视频的组合后续版本再开。

## 6. 兼容矩阵（2026-12-05，Phase 0 收口后）

| 端 | ClientCaps | HostCaps | 窗口模式 | 视频 | 音频 |
|---|---|---|---|---|---|
| Rust desktop（Windows） | 已接 | 已接 | **host C1–C7 已实现（W-A）；客户端选择 UI 未做（不声明 WINDOW_MODE）** | 已有（按 caps 门控） | 已有（按 caps 门控） |
| Rust Linux（lrc-host-linux / lrc-client-linux） | 待接（Phase 1 主线 C） | 待接 | 未做 | 已有 | 已有 |
| PICO | 已接 | 不适用 | 客户端已有 + 真机联调待做 | 待做 | 待做 |
| HarmonyOS | 已接（真机验证 2026-12-05） | **已接：账号被控上线后回 HostCaps 并声明 VIEW_ONLY（2026-12-05 真机验证）** | 客户端已有 + **真机窗口模式已验证（C1–C5）** | 待做 | 待做 |

> 本表是实施状态，不是协议能力。协议层 0x08/0x09/0x33–0x36 已进 lrc-proto。
> Harmony 被控（投屏/协助）2026-12-05 真机验证：账号模式上线→控制端连接→受管握手→HostCaps(VIEW_ONLY)
> →客户端禁用输入→画面投屏；Windows 主控端（lrc-client 受管）验证通过。
> 采集通路 2026-12-05 改为原生 AVScreenCapture（原始 RGBA），screenshot 仅兜底（连续截图会被系统加隐私白罩）。
> 移动端不声明视频/音频能力，被控端因此不会启动编码器/音频回环——**不再需要给被控端加 --video off**。

## 7. 测试用例

1. 老客户端（无 caps）→ 新 host：只发块模式，不发视频/音频/WindowList。
2. 新客户端（WINDOW_MODE）→ 新 host：host 回 HostCaps，随后发 WindowList。
3. 新客户端 → 老 host：300ms 后回退，窗口入口隐藏，块模式正常。
4. HostCaps 带 VIEW_ONLY：客户端禁用输入，状态栏显示“仅观看”。
5. 双方 codec 交集为空：回退块模式，不报错。
6. 未知 feature bit：忽略，不影响会话。

以上 1/2/3/4/6 由 conformance 向量 + Rust 单测覆盖；真实链路由
scripts/verify-window-host.ps1（新客户端 17 项 + 老客户端 5 项）覆盖。

## 8. conformance（三端同一组向量）

- 唯一事实来源：spec/vectors/{caps,window,hmac,invalid}.json。
- Rust：cargo run -p lrc-conformance -- verify --dir spec/vectors
  （decode → re-encode 逐字节、字段抽查、HMAC、非法输入必须拒绝）。
- PICO：apps/pico/.../ConformanceVectorsTest.kt 直接读 spec/vectors（Gradle 注入 lrc.spec.dir）。
- Harmony：scripts/gen-vectors-ets.mjs 从 spec/vectors 生成 entry/src/test/ConformanceVectors.ets，
  由 Conformance.test.ets 断言；CI 校验生成物无漂移。
- 改线格式的顺序：改 spec + vectors → Rust 参考实现 → conformance 全绿 → 两个客户端同步。
