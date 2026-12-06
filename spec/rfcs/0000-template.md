# RFC 0000: 标题

- 状态：Draft / Accepted / Rejected / Superseded
- 日期：YYYY-MM-DD
- 作者：
- 目标协议版本：v1 / v2
- 影响端：Rust / PICO / HarmonyOS

## 1. 摘要

一句话说明改什么、为什么。

## 2. 动机

当前行为、问题、量化数据（延迟/带宽/崩溃/兼容性）。

## 3. 线格式

- 新消息 ID 或字段：
- 字段顺序/宽度/端序：
- 上限/边界：
- 与现有消息的关系（互斥/可选/替代）：

## 4. 兼容性

- 老客户端看到新消息会怎样：
- 新客户端连老服务端会怎样：
- 是否需要 caps/feature bit：
- 是否需要升 PROTO_VERSION：

## 5. 测试向量

- spec/vectors/ 新增文件：
- 边界/非法输入：
- 三端 conformance 断言：

## 6. 实现计划

1. lrc-proto 类型/编解码/单测
2. Rust host/client 参考实现
3. PICO
4. HarmonyOS
5. 互操作/真机验收

## 7. 风险与回滚

- 风险：
- 回滚方式：
- 兼容窗口：

## 8. 备选方案

为什么不用其他方案（不改/用现有消息/升版本/第三方协议）。
