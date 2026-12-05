/**
 * 被控端帧空间像素缓冲（窗口模式规范 §7.1），对齐 Y:\pico-desktop 的 ScreenBuffer.kt。
 *
 * 差异：Android 用 Bitmap.setPixels；这里是「RGBA8888 Uint8Array + image.PixelMap」。
 * 块解码热路径全部下沉到原生（libentry.so 的 zstd / 调色板 / 左预测），ArkTS 只做调度：
 *   - LOSSLESS / RAW：原生解码直接写进像素缓冲（零拷贝，传 ArrayBuffer 指针）
 *   - JPEG：用系统 image 模块解码成 PixelMap → readPixelsToBuffer → 原生 blit 进帧缓冲
 *
 * 视口切换（CAPTURE_RECT）会重建像素缓冲与 PixelMap。
 */
import { image } from '@kit.ImageKit';
import nativeEntry from 'libentry.so';
import { BlockEntry, CodecTag, VideoFrame, WindowTopic } from './Proto';

/** 一帧里待并行解码的 JPEG 块。 */
interface PendingJpeg {
  data: Uint8Array;
  x: number;
  y: number;
  w: number;
  h: number;
}

export class ScreenBuffer {
  private _width: number = 0;
  private _height: number = 0;
  private pixels: Uint8Array = new Uint8Array(0);
  private pixelMap: image.PixelMap | null = null;
  private decodeErrors: number = 0;
  private lastError: string = '';
  /** 性能埋点（EMA，毫秒）：解码一帧 / 写一次 PixelMap。 */
  avgDecodeMs: number = 0;
  avgFlushMs: number = 0;
  private jpegBlocksLast: number = 0;

  get width(): number {
    return this._width;
  }

  get height(): number {
    return this._height;
  }

  /** 当前帧像素（RGBA8888）。 */
  pixelBytes(): Uint8Array {
    return this.pixels;
  }

  getPixelMap(): image.PixelMap | null {
    return this.pixelMap;
  }

  decodeErrorCount(): number {
    return this.decodeErrors;
  }

  lastErrorText(): string {
    return this.lastError;
  }

  /**
   * 设置帧空间尺寸（窗口模式视口切换）。
   * @return true = 尺寸发生变化
   */
  async setViewport(w: number, h: number): Promise<boolean> {
    if (w < 1 || w > WindowTopic.MAX_VIEWPORT || h < 1 || h > WindowTopic.MAX_VIEWPORT) {
      this.lastError = '非法视口 ' + w + 'x' + h;
      return false;
    }
    if (w === this._width && h === this._height && this.pixels.length > 0) {
      return false;
    }
    this._width = w;
    this._height = h;
    this.pixels = new Uint8Array(w * h * 4);
    // 初始填充为不透明黑
    for (let i = 0; i < this.pixels.length; i += 4) {
      this.pixels[i + 3] = 0xff;
    }
    await this.rebuildPixelMap();
    return true;
  }

  private async rebuildPixelMap(): Promise<void> {
    const old = this.pixelMap;
    this.pixelMap = null;
    if (old !== null) {
      await old.release();
    }
    const opts: image.InitializationOptions = {
      size: { width: this._width, height: this._height },
      pixelFormat: image.PixelMapFormat.RGBA_8888,
      editable: true,
      alphaType: image.AlphaType.OPAQUE
    };
    const buf = this.pixels.buffer as ArrayBuffer;
    this.pixelMap = await image.createPixelMap(buf, opts);
  }

  /** 解码一帧增量，返回是否整帧重建。 */
  async applyFrame(frame: VideoFrame): Promise<boolean> {
    const t0 = Date.now();
    try {
      return await this.applyFrameInner(frame);
    } finally {
      const dt = Date.now() - t0;
      this.avgDecodeMs = this.avgDecodeMs === 0 ? dt : this.avgDecodeMs * 0.8 + dt * 0.2;
    }
  }

  private async applyFrameInner(frame: VideoFrame): Promise<boolean> {
    const bs = frame.blockSize;
    const bx = frame.blocksX;
    if (bs <= 0 || bx <= 0 || frame.blocksY <= 0 || this._width <= 0 || this._height <= 0) {
      return false;
    }
    const blockCount = frame.blockCount();
    const jpegs: PendingJpeg[] = [];
    for (const e of frame.entries) {
      const idx = e.idx;
      if (idx < 0 || idx >= blockCount) {
        continue;
      }
      const gx = idx % bx;
      const gy = Math.floor(idx / bx);
      const x = gx * bs;
      const y = gy * bs;
      const w = Math.min(bs, this._width - x);
      const h = Math.min(bs, this._height - y);
      if (w <= 0 || h <= 0) {
        continue;
      }
      if (e.codec === CodecTag.JPEG) {
        // JPEG 走系统 image 解码：单块一次 createImageSource 开销很大，
        // 一帧里可能有几百块，必须并行（真机上串行只有 ~2fps）
        const job: PendingJpeg = { data: e.data, x: x, y: y, w: w, h: h };
        jpegs.push(job);
        continue;
      }
      await this.decodeBlock(e, x, y, w, h);
    }
    this.jpegBlocksLast = jpegs.length;
    if (jpegs.length > 0) {
      await this.decodeJpegBatch(jpegs);
    }
    return frame.isFull();
  }

  private async decodeBlock(block: BlockEntry, x: number, y: number, w: number, h: number): Promise<void> {
    const data = block.data;
    const dst = this.pixels.buffer as ArrayBuffer;
    if (block.codec === CodecTag.RAW) {
      const rc: number = nativeEntry.blitRaw(data.buffer as ArrayBuffer, dst, this._width, this._height, x, y, w, h) as number;
      this.checkRc(rc, 'RAW');
      return;
    }
    if (block.codec === CodecTag.LOSSLESS) {
      const rc: number = nativeEntry.decodeLossless(data.buffer as ArrayBuffer, dst, this._width, this._height, x, y, w, h) as number;
      this.checkRc(rc, 'LOSSLESS');
      return;
    }
    if (block.codec === CodecTag.JPEG) {
      await this.decodeJpeg(data, x, y, w, h);
      return;
    }
    this.decodeErrors += 1;
    this.lastError = '未知 codec ' + block.codec;
  }

  /** JPEG 块的并行解码池（并发度 8：系统解码在 native 线程，能真正并行）。 */
  private async decodeJpegBatch(jobs: PendingJpeg[]): Promise<void> {
    if (jobs.length === 1) {
      const only = jobs[0];
      await this.decodeJpeg(only.data, only.x, only.y, only.w, only.h);
      return;
    }
    const concurrency = Math.min(8, jobs.length);
    let cursor = 0;
    const workers: Promise<void>[] = [];
    for (let i = 0; i < concurrency; i++) {
      workers.push(this.jpegWorker(jobs, cursor));
      cursor += 1;
    }
    await Promise.all(workers);
  }

  private async jpegWorker(jobs: PendingJpeg[], slot: number): Promise<void> {
    let i = slot;
    while (i < jobs.length) {
      const job = jobs[i];
      await this.decodeJpeg(job.data, job.x, job.y, job.w, job.h);
      i += 8;
    }
  }

  private checkRc(rc: number, what: string): void {
    if (rc !== 0) {
      this.decodeErrors += 1;
      this.lastError = what + ' 解码失败 rc=' + rc;
    }
  }

  /** JPEG 块：[0][w u16le][h u16le][jpeg bytes]；用系统 image 模块软解。 */
  private async decodeJpeg(data: Uint8Array, x: number, y: number, w: number, h: number): Promise<void> {
    if (data.length < 6) {
      return;
    }
    const bw = data[1] | (data[2] << 8);
    const bh = data[3] | (data[4] << 8);
    if (bw !== w || bh !== h) {
      return;
    }
    const payload = data.slice(5);
    try {
      const source = image.createImageSource(payload.buffer as ArrayBuffer);
      const opts: image.DecodingOptions = {
        desiredPixelFormat: image.PixelMapFormat.RGBA_8888,
        desiredSize: { width: w, height: h },
        editable: false
      };
      const tile = await source.createPixelMap(opts);
      const stride = w * 4;
      const raw = new ArrayBuffer(stride * h);
      await tile.readPixelsToBuffer(raw);
      nativeEntry.blitRgba(raw, stride, this.pixels.buffer as ArrayBuffer, this._width, this._height, x, y, w, h);
      await tile.release();
      await source.release();
    } catch (e) {
      this.decodeErrors += 1;
      this.lastError = 'JPEG 解码失败: ' + (e as Error).message;
    }
  }

  /** 把当前帧写进 PixelMap（供 UI 用 drawImage 绘制）。 */
  async flushToPixelMap(): Promise<void> {
    const pm = this.pixelMap;
    if (pm === null) {
      return;
    }
    const t0 = Date.now();
    try {
      await pm.writeBufferToPixels(this.pixels.buffer as ArrayBuffer);
    } catch (e) {
      this.lastError = 'writeBufferToPixels 失败: ' + (e as Error).message;
    } finally {
      const dt = Date.now() - t0;
      this.avgFlushMs = this.avgFlushMs === 0 ? dt : this.avgFlushMs * 0.8 + dt * 0.2;
    }
  }

  /** 一帧里 JPEG 块的数量（诊断：串行/并行解码的成本来源）。 */
  jpegBlocks(): number {
    return this.jpegBlocksLast;
  }
}
