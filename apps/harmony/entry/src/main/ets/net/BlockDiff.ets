/**
 * 块级差分的纯函数部分（不依赖 NAPI / 系统 API，可在 PC 上做本地单测）。
 *
 * 被控端编码器（HostEncoder）用它做两件事：
 *   1. 判断某个 64×64 块相对上一帧是否变化（逐字节比较）
 *   2. 把 RGBA 的块转成协议要求的 BGRA（解码端 lrc_frame.cpp 的 blitBgra 按 BGRA 读）
 */
export class BlockDiff {
  /** 某个尺寸在给定块大小下的瓦片数：[blocksX, blocksY]。 */
  static tileCount(width: number, height: number, blockSize: number): number[] {
    if (width <= 0 || height <= 0 || blockSize <= 0) {
      return [0, 0];
    }
    return [Math.ceil(width / blockSize), Math.ceil(height / blockSize)];
  }

  /** 第 idx 个块在帧内的像素原点 [x, y] 与尺寸 [bw, bh]（末行末列可能不足整块）。 */
  static tileRect(idx: number, blocksX: number, blockSize: number, width: number, height: number): number[] {
    if (idx < 0 || blocksX <= 0 || blockSize <= 0) {
      return [0, 0, 0, 0];
    }
    const gx = idx % blocksX;
    const gy = Math.floor(idx / blocksX);
    const x = gx * blockSize;
    const y = gy * blockSize;
    const bw = Math.min(blockSize, width - x);
    const bh = Math.min(blockSize, height - y);
    return [x, y, bw, bh];
  }

  /**
   * 块内容是否变化。prev 为上一帧同尺寸像素（null 视为全变）。
   * stride 是整帧的像素宽度（不是字节数）。
   */
  static changed(cur: Uint8Array, prev: Uint8Array | null, stride: number,
                 x: number, y: number, bw: number, bh: number): boolean {
    if (prev === null) {
      return true;
    }
    const rowBytes = bw * 4;
    for (let row = 0; row < bh; row++) {
      const off = ((y + row) * stride + x) * 4;
      for (let i = 0; i < rowBytes; i++) {
        if (cur[off + i] !== prev[off + i]) {
          return true;
        }
      }
    }
    return false;
  }

  /** 从 RGBA 整帧里抠出一块并换成 BGRA（协议块载荷要求）。 */
  static toBgraBlock(rgba: Uint8Array, stride: number, x: number, y: number,
                     bw: number, bh: number): Uint8Array {
    const out = new Uint8Array(bw * bh * 4);
    let d = 0;
    for (let row = 0; row < bh; row++) {
      let s = ((y + row) * stride + x) * 4;
      for (let col = 0; col < bw; col++) {
        out[d] = rgba[s + 2];
        out[d + 1] = rgba[s + 1];
        out[d + 2] = rgba[s];
        out[d + 3] = rgba[s + 3];
        s += 4;
        d += 4;
      }
    }
    return out;
  }
}
