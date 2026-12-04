/** 统一日志：hilog tag=lrc，配合 hdc shell hilog -x 查看。 */
import { hilog } from '@kit.PerformanceAnalysisKit';

export class LrcLog {
  static i(text: string): void {
    hilog.info(0x0000, 'lrc', '%{public}s', text);
  }

  static w(text: string): void {
    hilog.warn(0x0000, 'lrc', '%{public}s', text);
  }

  static e(text: string): void {
    hilog.error(0x0000, 'lrc', '%{public}s', text);
  }
}
