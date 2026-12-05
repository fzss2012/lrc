/**
 * 被控端块编码器：**块级差分 + zstd 无损**，对齐 D:\lrc\crates\lrc-codec 的设计目标
 * （零变化零发送 / 只传脏块 / 文字无损）。
 *
 * 协议侧（lrc-proto）：VIDEO_FRAME 里每个块
 *   LOSSLESS(0) 载荷 = [mode u8][w u16le][h u16le][zstd]
 *   mode 1 = 纯 zstd 的 BGRA 原始像素（本编码器用这个）
 * 解码端（net/ScreenBuffer.ets + 原生 lrc_frame.cpp）按 mode 1 走「zstd 解压 → BGRA→RGBA 行拷贝」。
 *
 * 性能：脏块判定与块编码都在原生完成（各 1 次 NAPI 调用/帧），ArkTS 只做调度：
 *   tileHashes(rgba) → 与上一帧哈希数组比较 → encodeTiles(变化的块)
 * 这样每帧不需要在 JS 里逐字节比 3MB。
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

  private prevHashes: Uint32Array | null = null;
  private prevW: number = 0;
  private prevH: number = 0;
  private forceFull: boolean = true;
  /** 诊断：上一帧的脏块数。 */
  private lastChanged: number = 0;

  requestFull(): void {
    this.forceFull = true;
  }

  reset(): void {
    this.prevHashes = null;
    this.prevW = 0;
    this.prevH = 0;
    this.forceFull = true;
  }

  lastChangedBlocks(): number {
    return this.lastChanged;
  }

  /**
   * 编码一帧。
   * @returns null = 与上一帧完全相同（静止），调用方不应发送任何数据
   */
  encode(frame: RawFrame, zstdLevel: number = 3): EncodedFrame | null {
    const w = frame.width;
    const h = frame.height;
    const bs = HostEncoder.BLOCK_SIZE;
    const tiles = BlockDiff.tileCount(w, h, bs);
    const bx = tiles[0];
    const by = tiles[1];
    const total = bx * by;
    if (total === 0) {
      return null;
    }
    const rgba = frame.rgba.buffer as ArrayBuffer;
    const hashes: Uint32Array = nativeEntry.tileHashes(rgba, w, w, h, bs) as Uint32Array;
    if (hashes.length !== total) {
      // 原生异常：退回整帧
      this.forceFull = true;
      return null;
    }
    const dimsChanged = w !== this.prevW || h !== this.prevH || this.prevHashes === null;
    const full = this.forceFull || dimsChanged;
    const prev = dimsChanged ? null : this.prevHashes;

    // 收集变化的块矩形 [x, y, bw, bh]
    const rects: number[] = [];
    const rectIdx: number[] = [];
    for (let i = 0; i < total; i++) {
      if (!full && prev !== null && hashes[i] === prev[i]) {
        continue;
      }
      const r = BlockDiff.tileRect(i, bx, bs, w, h);
      if (r[2] <= 0 || r[3] <= 0) {
        continue;
      }
      rects.push(r[0]);
      rects.push(r[1]);
      rects.push(r[2]);
      rects.push(r[3]);
      rectIdx.push(i);
    }

    this.prevHashes = hashes;
    this.prevW = w;
    this.prevH = h;
    this.forceFull = false;
    this.lastChanged = rectIdx.length;

    if (rectIdx.length === 0) {
      return full ? new EncodedFrame(bs, bx, by, [], true, 0, 0) : null;
    }

    const rectArray = new Int32Array(rects.length);
    for (let i = 0; i < rects.length; i++) {
      rectArray[i] = rects[i];
    }
    const payloads: Uint8Array[] = nativeEntry.encodeTiles(rgba, w, rectArray, zstdLevel) as Uint8Array[];
    const entries: BlockEntry[] = [];
    let rawBytes = 0;
    for (let i = 0; i < payloads.length && i < rectIdx.length; i++) {
      const data: Uint8Array = payloads[i];
      if (data.length === 0) {
        continue;
      }
      entries.push(new BlockEntry(rectIdx[i], CodecTag.LOSSLESS, data));
      rawBytes += data.length;
    }
    return new EncodedFrame(bs, bx, by, entries, full, rawBytes, entries.length);
  }
}
