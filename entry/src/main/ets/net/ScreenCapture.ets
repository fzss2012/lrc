/**
 * 被控端屏幕采集 + JPEG 编码。
 *
 * HarmonyOS 第三方应用的采集路径：`@ohos.screenshot` 的 capture()（一次拿一张 PixelMap），
 * 需要用户授权的 ohos.permission.CUSTOM_SCREEN_CAPTURE（availableLevel=normal，user_grant）。
 * 这是「普通应用能拿到屏幕像素」的唯一公开途径；更高帧率/更低延迟需要
 * AVScreenCapture 的 Surface 通路（本原型未用，见 docs/ 的可行性分析）。
 *
 * 编码走系统 image 模块的 ImagePacker：packToData(PixelMap, {format:'image/jpeg'})。
 * 复用同一个 ImagePacker 实例，按帧 quality 控制体积。
 */
import { image } from '@kit.ImageKit';
import screenshot from '@ohos.screenshot';
import { BusinessError } from '@kit.BasicServicesKit';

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
  private packer: image.ImagePacker = image.createImagePacker();
  private lastError: string = '';
  private captureCount: number = 0;

  errorText(): string {
    return this.lastError;
  }

  count(): number {
    return this.captureCount;
  }

  /** 抓一帧并编码为 JPEG；失败返回 null（不抛异常，避免打断发送循环）。 */
  async capture(quality: number): Promise<CapturedFrame | null> {
    let pixelMap: image.PixelMap | null = null;
    try {
      pixelMap = await screenshot.capture();
      const info = pixelMap.getImageInfoSync();
      const opts: image.PackingOption = {
        format: 'image/jpeg',
        quality: quality
      };
      const buf = await this.packer.packToData(pixelMap, opts);
      this.captureCount += 1;
      return new CapturedFrame(info.size.width, info.size.height, new Uint8Array(buf));
    } catch (e) {
      const err = e as BusinessError;
      this.lastError = '屏幕采集失败：' + err.message + '（code=' + err.code + '）';
      return null;
    } finally {
      if (pixelMap !== null) {
        await pixelMap.release();
      }
    }
  }

  async release(): Promise<void> {
    await this.packer.release();
  }
}
