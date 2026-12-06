/**
 * 投屏帧源封装（原生 AVScreenCapture）。
 *
 * 被控端采集有两条路：
 *   1. AVScreenCapture（本类，系统投屏/录屏通路，原始 RGBA 流）——**首选**；
 *   2. screenshot() 逐帧截图（ScreenCapture.ets）——旧通路/回退。
 *
 * 连续截图会被 HarmonyOS 加屏幕隐私白罩（设备整屏泛白，投屏画面随之发白）；
 * AVScreenCapture 不会。启动失败（权限/系统限制）时返回负错误码，由 LrcHost 回退截图。
 */
import nativeEntry from 'libentry.so';
import { LrcLog } from './LrcLog';
import { RawFrame } from './ScreenCapture';

export class AvCapture {
  private running: boolean = false;
  private startCode: number = 0;
  private lastError: number = 0;
  private frames: number = 0;

  /** 启动投屏采集；0 = 成功，<0 = 失败（LrcHost 回退 screenshot）。 */
  start(width: number, height: number, useRecording: boolean = false): number {
    this.stop();
    const rc = nativeEntry.avCaptureStart(width, height, useRecording ? 1 : 0) as number;
    this.startCode = rc;
    this.running = rc === 0;
    return rc;
  }

  stop(): void {
    if (!this.running) {
      return;
    }
    this.running = false;
    nativeEntry.avCaptureStop();
  }

  isRunning(): boolean {
    return this.running;
  }

  startError(): number {
    return this.startCode;
  }

  /** 取最新一帧（RGBA）；还没有新帧返回 null。 */
  latest(): RawFrame | null {
    if (!this.running) {
      return null;
    }
    const status = nativeEntry.avCaptureStatus() as Int32Array;
    const error = status[2];
    if (error !== 0 && error !== this.lastError) {
      this.lastError = error;
      LrcLog.w('host: AVScreenCapture 错误码 ' + error);
    }
    this.frames = status[1];
    if (status[3] <= 0 || status[4] <= 0) {
      return null;
    }
    const buffer = nativeEntry.avCaptureLatest() as ArrayBuffer | null;
    if (buffer === null || buffer.byteLength === 0) {
      return null;
    }
    return new RawFrame(status[3], status[4], new Uint8Array(buffer));
  }

  framesCaptured(): number {
    return this.frames;
  }

  /** 诊断用：[running, frames, error, width, height, stride]。 */
  statusText(): string {
    const st = nativeEntry.avCaptureStatus() as Int32Array;
    return 'run=' + st[0] + ' frames=' + st[1] + ' err=' + st[2] + ' ' + st[3] + 'x' + st[4] + ' stride=' + st[5];
  }
}
