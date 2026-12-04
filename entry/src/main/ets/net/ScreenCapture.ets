/**
 * 被控端屏幕采集 + JPEG 编码。
 *
 * HarmonyOS 第三方应用的采集路径：`@ohos.screenshot` 的 capture()（一次拿一张 PixelMap），
 * 需要用户授权的 ohos.permission.CUSTOM_SCREEN_CAPTURE（availableLevel=normal，user_grant）。
 * 更高帧率/更低延迟需要 AVScreenCapture 的 Surface 通路（本原型未用，见 docs/03）。
 *
 * **必须缩采样**：真机 1316×2832 全量 JPEG 有 2–3MB，一帧 2000+ 分片，任何 NAT/中继都扛不住。
 * 这里按长边上限等比缩小后再编码（默认 1280，质量 55），一帧约 100–250KB。
 */
import { image } from '@kit.ImageKit';
import screenshot from '@ohos.screenshot';
import { BusinessError } from '@kit.BasicServicesKit';
import { LrcLog } from './LrcLog';

export class CapturedFrame {
  width: number;
  height: number;
  jpeg: Uint8Array;

  constructor(width: number, height: number, jpeg: Uint8Array) {
    this.width = width;
    this.height = height;
    this.jpeg = jpeg;
  }
}

export class ScreenCapture {
  /** 按长边上限等比换算目标尺寸（与 capture() 内的算法完全一致，保证握手尺寸和帧尺寸对得上）。 */
  static targetSize(srcW: number, srcH: number, maxLongSide: number): number[] {
    const longSide = Math.max(srcW, srcH);
    if (maxLongSide <= 0 || longSide <= maxLongSide) {
      return [srcW, srcH];
    }
    const ratio = maxLongSide / longSide;
    return [Math.max(1, Math.round(srcW * ratio)), Math.max(1, Math.round(srcH * ratio))];
  }

  private packer: image.ImagePacker = image.createImagePacker();
  private lastError: string = '';
  private captureCount: number = 0;
  private lastErrorAt: number = 0;

  errorText(): string {
    return this.lastError;
  }

  count(): number {
    return this.captureCount;
  }

  /** 抓一帧、按长边缩放、编码为 JPEG；失败返回 null（不抛异常，避免打断发送循环）。 */
  async capture(quality: number, maxLongSide: number = 1280): Promise<CapturedFrame | null> {
    let pixelMap: image.PixelMap | null = null;
    try {
      pixelMap = await screenshot.capture();
      const info = pixelMap.getImageInfoSync();
      const srcW = info.size.width;
      const srcH = info.size.height;
      if (srcW <= 0 || srcH <= 0) {
        this.fail('采集尺寸非法 ' + srcW + 'x' + srcH);
        return null;
      }
      const longSide = Math.max(srcW, srcH);
      let outW = srcW;
      let outH = srcH;
      if (maxLongSide > 0 && longSide > maxLongSide) {
        const ratio = maxLongSide / longSide;
        outW = Math.max(1, Math.round(srcW * ratio));
        outH = Math.max(1, Math.round(srcH * ratio));
        await pixelMap.scale(ratio, ratio);
      }
      const opts: image.PackingOption = {
        format: 'image/jpeg',
        quality: quality
      };
      const buf = await this.packer.packToData(pixelMap, opts);
      this.captureCount += 1;
      return new CapturedFrame(outW, outH, new Uint8Array(buf));
    } catch (e) {
      const err = e as BusinessError;
      this.fail('屏幕采集失败：' + err.message + '（code=' + err.code + '）');
      return null;
    } finally {
      if (pixelMap !== null) {
        await pixelMap.release();
      }
    }
  }

  private fail(text: string): void {
    this.lastError = text;
    const now = Date.now();
    if (now - this.lastErrorAt > 3000) {
      this.lastErrorAt = now;
      LrcLog.e('capture: ' + text);
    }
  }

  async release(): Promise<void> {
    await this.packer.release();
  }
}
