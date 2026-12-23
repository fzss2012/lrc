import { CaptureRectInfo, WindowTopic } from './Proto';

/** v1 的 CaptureRect 不带请求编号。只允许一次选择，超时后先确认桌面再选窗。 */
export class WindowSelection {
  static readonly TIMEOUT_MS: number = 3000;
  private current: number = WindowTopic.DESKTOP;
  private pending: number = -1;
  private deadline: number = 0;

  confirmed(): number {
    return this.pending < 0 ? this.current : -1;
  }

  waiting(): boolean {
    return this.pending >= 0;
  }

  request(id: number, now: number, send: () => boolean): boolean {
    if (!Number.isInteger(id) || id < 0 || id >= WindowTopic.REFRESH ||
      this.waiting() || (this.current < 0 && id !== WindowTopic.DESKTOP)) {
      return false;
    }
    // 旧主机对重选当前目标可能只返回窗口列表，不发送 CaptureRect。
    if (id === this.current) {
      return true;
    }
    if (!send()) {
      return false;
    }
    this.pending = id;
    this.deadline = now + WindowSelection.TIMEOUT_MS;
    return true;
  }

  expire(now: number): boolean {
    if (!this.waiting() || now < this.deadline) {
      return false;
    }
    this.pending = -1;
    this.current = -1;
    return true;
  }

  accept(reason: number): number {
    if (reason === CaptureRectInfo.REASON_DESKTOP) {
      // 旧窗口关闭可能在 SWITCH 前插入 DESKTOP。不能把它当作新窗口的确认。
      if (this.pending === WindowTopic.DESKTOP || (!this.waiting() && this.current >= 0)) {
        this.current = WindowTopic.DESKTOP;
        this.pending = -1;
      }
    } else if (reason === CaptureRectInfo.REASON_SWITCH) {
      if (this.pending > WindowTopic.DESKTOP) {
        this.current = this.pending;
        this.pending = -1;
      } else if (!this.waiting() && this.current === WindowTopic.DESKTOP) {
        // 没有可关联请求的切窗通知不能解锁桌面输入。
        this.current = -1;
      }
    } else if (reason !== CaptureRectInfo.REASON_MOVE && reason !== CaptureRectInfo.REASON_RESIZE) {
      // OTHER 也没有明确目标。保留正在等待的请求，否则要求重新确认。
      this.current = -1;
    }
    return this.confirmed();
  }
}
