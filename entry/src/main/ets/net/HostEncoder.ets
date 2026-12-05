/**
 * 被控端块编码器：**块级差分 + zstd 无损**，对齐 D:\lrc\crates\lrc-codec 的设计目标
 * （零变化零发送 / 只传脏块 / 文字无损）。
 *
 * 协议侧（lrc-proto）：VIDEO_FRAME 里每个块
 *   LOSSLESS(0) 载荷 = [mode u8][w u16le][h u16le][zstd]
 *   mode 1 = 纯 zstd 的 BGRA 原始像素（本编码器用这个）
 * 解码端（net/ScreenBuffer.ets + 原生 lrc_frame.cpp）按 mode 1 走「zstd 解压 → BGRA→RGBA 行拷贝」。
 *
 * 关键点：
 * - 像素统一 RGBA，但协议块是 BGRA，所以每块编码前换序（64×64 只有 16KB，成本可忽略）
 * - prev 直接接管上一帧的 Uint8Array（不拷贝），帧缓冲每帧本来就是新分配的
 * - 整块字节比较即可判定脏块；静止时返回 null，上层不发任何数据（0 B/s）
 */
import nativeEntry from 'libentry.so';
import { BlockEntry, CodecTag } from './Proto';
import { RawFrame } from './ScreenCapture';
import { BlockDiff } from './BlockDiff';

/** 一帧的编码结果。 */
export class EncodedFrame {
  blockSize: number;
  blocksX: number;
  blocksY: number;
  entries: BlockEntry[];
  full: boolean;
  rawBytes: number;
  changedBlocks: number;

  constructor(blockSize: number, blocksX: number, blocksY: number, entries: BlockEntry[],
              full: boolean, rawBytes: number, changedBlocks: number) {
    this.blockSize = blockSize;
    this.blocksX = blocksX;
    this.blocksY = blocksY;
    this.entries = entries;
    this.full = full;
    this.rawBytes = rawBytes;
    this.changedBlocks = changedBlocks;
  }
}

export class HostEncoder {
  static readonly BLOCK_SIZE: number = 64;

  private prev: Uint8Array | null = null;
  private prevW: number = 0;
  private prevH: number = 0;
  private forceFull: boolean = true;

  /** 下一帧强制整帧（客户端 REQUEST_FULL / 刚建立会话）。 */
  requestFull(): void {
    this.forceFull = true;
  }

  reset(): void {
    this.prev = null;
    this.prevW = 0;
    this.prevH = 0;
    this.forceFull = true;
  }

  /**
   * 编码一帧。
   * @returns null = 与上一帧完全相同（静止），调用方不应发送任何数据
   */
  encode(frame: RawFrame, zstdLevel: number = 3): EncodedFrame | null {
    const w = frame.width;
    const h = frame.height;
    const bs = HostEncoder.BLOCK_SIZE;
    const bx = Math.ceil(w / bs);
    const by = Math.ceil(h / bs);
    const dimsChanged = w !== this.prevW || h !== this.prevH || this.prev === null;
    const full = this.forceFull || dimsChanged;
    const prev = dimsChanged ? null : this.prev;

    const entries: BlockEntry[] = [];
    let rawBytes = 0;
    let changed = 0;

    for (let gy = 0; gy < by; gy++) {
      for (let gx = 0; gx < bx; gx++) {
        const x = gx * bs;
        const y = gy * bs;
        const bw = Math.min(bs, w - x);
        const bh = Math.min(bs, h - y);
        if (bw <= 0 || bh <= 0) {
          continue;
        }
        const idx = gy * bx + gx;
        if (!full && !BlockDiff.changed(frame.rgba, prev, w, x, y, bw, bh)) {
          continue;
        }
        const payload = HostEncoder.encodeBlock(frame.rgba, w, x, y, bw, bh, zstdLevel);
        if (payload === null) {
          continue;
        }
        entries.push(new BlockEntry(idx, CodecTag.LOSSLESS, payload));
        rawBytes += payload.length;
        changed += 1;
      }
    }

    this.prev = frame.rgba;
    this.prevW = w;
    this.prevH = h;
    this.forceFull = false;

    if (entries.length === 0 && !full) {
      return null;
    }
    return new EncodedFrame(bs, bx, by, entries, full, rawBytes, changed);
  }

  /** 组一个 LOSSLESS(mode=1) 块：[1][w u16le][h u16le][zstd(BGRA)]。 */
  private static encodeBlock(rgba: Uint8Array, stride: number, x: number, y: number,
                             bw: number, bh: number, level: number): Uint8Array | null {
    const bgra = BlockDiff.toBgraBlock(rgba, stride, x, y, bw, bh);
    const compressed = nativeEntry.compressBlock(bgra.buffer as ArrayBuffer, level);
    if (compressed.length === 0) {
      return null;
    }
    const out = new Uint8Array(5 + compressed.length);
    const view = new DataView(out.buffer as ArrayBuffer);
    out[0] = 1; // mode 1 = 纯 zstd
    view.setUint16(1, bw, true);
    view.setUint16(3, bh, true);
    out.set(compressed, 5);
    return out;
  }
}
