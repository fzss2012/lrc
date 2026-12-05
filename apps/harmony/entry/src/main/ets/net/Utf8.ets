/**
 * 纯 UTF-8 编解码（不依赖 @kit.ArkTS 的 util）。
 *
 * 用途：窗口标题（WINDOW_LIST）等消息里的 UTF-8 字段。放在这里是为了：
 *   1. 协议层可以在 PC 本地单测（@kit.ArkTS 在本地测试环境不可用）
 *   2. 热路径少一次 kit 调用
 *
 * decode 是**严格**的：非法序列抛错（与 lrc-proto 的 Rust 实现、PICO 的 Kotlin 实现一致），
 * 不允许静默替换成 U+FFFD，否则三端对同一个窗口列表的行为会漂移
 * （conformance 向量 invalid-window-list-title-utf8 覆盖这一点）。
 */
export class Utf8 {
  /** UTF-8 字节 → JS 字符串；非法序列抛 Error。 */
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
      let cp = -1;
      let len = 0;
      if (b0 >= 0xc2 && b0 <= 0xdf) {
        if (i + 1 >= n) {
          throw new Error('UTF-8 不完整（2 字节序列被截断）');
        }
        const b1 = bytes[i + 1];
        if ((b1 & 0xc0) !== 0x80) {
          throw new Error('UTF-8 非法续字节');
        }
        cp = ((b0 & 0x1f) << 6) | (b1 & 0x3f);
        len = 2;
      } else if (b0 >= 0xe0 && b0 <= 0xef) {
        if (i + 2 >= n) {
          throw new Error('UTF-8 不完整（3 字节序列被截断）');
        }
        const b1 = bytes[i + 1];
        const b2 = bytes[i + 2];
        if ((b2 & 0xc0) !== 0x80) {
          throw new Error('UTF-8 非法续字节');
        }
        let lo = 0x80;
        let hi = 0xbf;
        if (b0 === 0xe0) {
          lo = 0xa0; // 拒绝 overlong
        } else if (b0 === 0xed) {
          hi = 0x9f; // 拒绝 UTF-16 代理区
        }
        if (b1 < lo || b1 > hi) {
          throw new Error('UTF-8 非法 3 字节序列');
        }
        cp = ((b0 & 0x0f) << 12) | ((b1 & 0x3f) << 6) | (b2 & 0x3f);
        len = 3;
      } else if (b0 >= 0xf0 && b0 <= 0xf4) {
        if (i + 3 >= n) {
          throw new Error('UTF-8 不完整（4 字节序列被截断）');
        }
        const b1 = bytes[i + 1];
        const b2 = bytes[i + 2];
        const b3 = bytes[i + 3];
        if ((b2 & 0xc0) !== 0x80 || (b3 & 0xc0) !== 0x80) {
          throw new Error('UTF-8 非法续字节');
        }
        let lo = 0x80;
        let hi = 0xbf;
        if (b0 === 0xf0) {
          lo = 0x90; // 拒绝 overlong
        } else if (b0 === 0xf4) {
          hi = 0x8f; // 拒绝 > U+10FFFF
        }
        if (b1 < lo || b1 > hi) {
          throw new Error('UTF-8 非法 4 字节序列');
        }
        cp = ((b0 & 0x07) << 18) | ((b1 & 0x3f) << 12) | ((b2 & 0x3f) << 6) | (b3 & 0x3f);
        len = 4;
      } else {
        throw new Error('UTF-8 非法起始字节: 0x' + b0.toString(16));
      }
      if (cp <= 0xffff) {
        out += String.fromCharCode(cp);
      } else {
        const v = cp - 0x10000;
        out += String.fromCharCode(0xd800 + (v >> 10), 0xdc00 + (v & 0x3ff));
      }
      i += len;
    }
    return out;
  }

  /** JS 字符串 → UTF-8 字节。 */
  static encode(text: string): Uint8Array {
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
