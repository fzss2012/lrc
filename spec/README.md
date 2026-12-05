# lrc 协议规范

- [PROTOCOL.md](PROTOCOL.md)：线格式、消息表、握手、窗口、UDP/relay、目录契约。
- [CAPABILITIES.md](CAPABILITIES.md)：0x08/0x09 能力协商、feature bits、legacy 行为。
- [vectors/](vectors/)：三端 conformance 测试向量。

## 当前状态（2026-12-05）

- lrc-proto 已实现 0x08/0x09 与 0x33–0x36 的编解码和单测。
- PICO/Harmony 客户端已有窗口模式；Rust host 的 C1–C7 待实现。
- ClientCaps/HostCaps 尚未接入三端会话层，下一步在 Rust host/client 接入。
- 协议版本仍为 1；本文与 vectors 是后续改协议的第一入口。

## 变更规则

1. 先改 spec 和 vectors。
2. 再改 crates/lrc-proto + 单测。
3. 再接 Rust host/client 参考实现。
4. 最后同步 Kotlin/ArkTS，并跑互操作。
5. 破坏性变更升 PROTO_VERSION。
