# RFC 流程

## 什么时候需要 RFC

- 新增消息 ID、字段、能力位
- 改握手/认证/目录契约
- 改 UDP/relay 线格式或参数
- 改窗口/视频/音频行为契约
- 任何会影响两个及以上端的改动

纯客户端 UI、平台内部重构、bugfix 不需要 RFC，但仍要遵守开发指南。

## 流程

1. 复制 0000-template.md 为 NNNN-短标题.md。
2. 填摘要、线格式、兼容性、测试向量。
3. 在 PR/issue 里评审；至少确认三端影响。
4. Accepted 后：先改 spec + vectors，再改 lrc-proto，再改实现。
5. 实现完成后把状态改为 Accepted/Implemented，并链接 PR/commit。
6. 被替代的 RFC 标 Superseded，不删除。

## 编号

- 0001 起递增；不要复用编号。
- 文件名用小写英文/数字/连字符，例如 0001-caps-negotiation.md。

## 与 spec 的关系

RFC 记录“为什么/取舍”，spec 记录“最终契约”。两者冲突时以已合并的 spec 和 lrc-proto 为准，并回填 RFC 状态。
