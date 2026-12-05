# 协议测试向量

> 目标：三端（Rust/Kotlin/ArkTS）对同一组字节做 encode/decode，断言完全一致。
> 当前只是骨架；先放手工向量，后续用 Rust 参考实现生成。

## 格式

每个 JSON 文件至少包含：

    {
      "name": "caps-client-basic",
      "message": "client_caps",
      "hex": "08...",
      "fields": { ... }
    }

- hex 是完整 payload（首字节为消息类型）。
- 可选 direction：C2H / H2C。
- 可选 notes：解释字段。
- 多消息文件用数组。

## 必备用例

1. caps：legacy、window+video+audio、VIEW_ONLY、空 codec 交集。
2. window：0/1/64 个窗口、负坐标、中文/emoji、超长标题、非法 UTF-8。
3. select_window：0、0xFFFFFFFF、普通 id。
4. capture_rect：负 origin、0/16384/16385 宽高、5 种 reason。
5. frame_rate：0/1/60/120/999。
6. auth：固定 secret/nonce/route 的 host/controller proof。
7. video_frame/video_au/audio_frame 的最小与最大载荷。
8. UDP 分片/ACK/NACK/relay 信封。
9. directory：login/heartbeat/allocate 请求与响应原文。

## 使用方式

- 三端各自写一个 conformance test，读取同一目录的 JSON。
- Rust 侧可先用 crates/lrc-proto 的 encode 生成 hex，人工核对后提交。
- 修改 hex 必须同时改 spec 和至少一个参考实现，禁止只手改客户端。

## 当前文件

- caps-client.json：一个 ClientCaps 手工向量，作为格式示例。
