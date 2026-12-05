# lrc 协议规范

- [PROTOCOL.md](PROTOCOL.md)：线格式、消息表、握手、窗口、UDP/relay、目录契约。
- [CAPABILITIES.md](CAPABILITIES.md)：0x08/0x09 能力协商、feature bits、legacy 行为。
- [DEVELOPMENT-GUIDE.md](DEVELOPMENT-GUIDE.md)：开发指南/工程规范（构建、测试、协议变更、发布）。
- [vectors/](vectors/)：三端 conformance 测试向量。
- [HDC-REMOTE.md](HDC-REMOTE.md)：HDC 远控通道（Windows → HarmonyOS）规范（Draft）。
  实现与真机验收：`crates/lrc-hdc` + [docs/HDC-REMOTE-IMPLEMENTATION.md](../docs/HDC-REMOTE-IMPLEMENTATION.md)（2026-12-05 视频/输入链路已验证）。
- [rfcs/](rfcs/)：协议变更提案与模板。
- [长期路线图](../docs/PLATFORM-ROADMAP.md)：24 个月规划、阶段/指标/风险。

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