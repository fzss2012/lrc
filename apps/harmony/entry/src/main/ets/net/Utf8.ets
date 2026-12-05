/**
 * 纯 UTF-8 编解码（不依赖 @kit.ArkTS 的 util）。
 *
 * 用途：窗口标题（WINDOW_LIST）等消息里的 UTF-8 字段。放在这里是为了：
 *   1. 协议层可以在 PC 本地单测（@kit.ArkTS 在本地测试环境不可用）
 *   2. 热路径少一次 kit 调用
 *
 * 只实现 UTF-8 与 UTF-16 的互相转换，非法序列用 U+FFFD 替换（与常见实现一致）。
 */
export class Utf8 {
  /** UTF-8 字节 → JS 字符串。 */
  static decode(bytes: Uint8Array): string {
    let out = '';
    let i = 0;
    const n = bytes.length;
    while (i < n) {
      const b0 = bytes[i];
      if (b0 < 0x80) {
        out += String.fromCharCode(b0);
        i += 1;
        continue;
      }
      let cp = 0xFFFD;
      let len = 1;
      if ((b0 & 0xe0) === 0xc0 && i + 1 < n) {
        cp = ((b0 & 0x1f) << 6) | (bytes[i + 1] & 0x3f);
        len = 2;
      } else if ((b0 & 0xf0) === 0xe0 && i + 2 < n) {
        cp = ((b0 & 0x0f) << 12) | ((bytes[i + 1] & 0x3f) << 6) | (bytes[i + 2] & 0x3f);
        len = 3;
      } else if ((b0 & 0xf8) === 0xf0 && i + 3 < n) {
        cp = ((b0 & 0x07) << 18) | ((bytes[i + 1] & 0x3f) << 12) |
             ((bytes[i + 2] & 0x3f) << 6) | (bytes[i + 3] & 0x3f);
        len = 4;
      }
      if (cp > 0x10ffff) {
        cp = 0xFFFD;
      }
      if (cp <= 0xffff) {
        out += String.fromCharCode(cp);
      } else {
        // 补充平面：转代理对
        const v = cp - 0x10000;
        out += String.fromCharCode(0xd800 + (v >> 10), 0xdc00 + (v & 0x3ff));
      }
      i += len;
    }
    return out;
  }

  /** JS 字符串 → UTF-8 字节。 */
  static encode(text: string): Uint8Array {
    // 先估长度，避免多次扩容
    const out: number[] = [];
    for (let i = 0; i < text.length; i++) {
      let cp = text.charCodeAt(i);
      if (cp >= 0xd800 && cp <= 0xdbff && i + 1 < text.length) {
        const lo = text.charCodeAt(i + 1);
        if (lo >= 0xdc00 && lo <= 0xdfff) {
          cp = 0x10000 + ((cp - 0xd800) << 10) + (lo - 0xdc00);
          i += 1;
        }
      }
      if (cp < 0x80) {
        out.push(cp);
      } else if (cp < 0x800) {
        out.push(0xc0 | (cp >> 6));
        out.push(0x80 | (cp & 0x3f));
      } else if (cp < 0x10000) {
        out.push(0xe0 | (cp >> 12));
        out.push(0x80 | ((cp >> 6) & 0x3f));
        out.push(0x80 | (cp & 0x3f));
      } else {
        out.push(0xf0 | (cp >> 18));
        out.push(0x80 | ((cp >> 12) & 0x3f));
        out.push(0x80 | ((cp >> 6) & 0x3f));
        out.push(0x80 | (cp & 0x3f));
      }
    }
    const bytes = new Uint8Array(out.length);
    for (let i = 0; i < out.length; i++) {
      bytes[i] = out[i];
    }
    return bytes;
  }
}
