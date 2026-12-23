/** 每条连接一份键盘状态。整段提交只允许一个在途请求，旧端逐字发送不重试。 */
import { Caps, FeatureBits, Proto, TextStatus, WindowTopic } from './Proto';

interface PendingInput {
  resolve: (status: number) => void;
  timer: number;
}

export class RemoteKeyboard {
  private static readonly MAX_PENDING_KEYS: number = 16;
  private static readonly REPLY_TIMEOUT_MS: number = 5000;
  private send: (payload: Uint8Array, windowId: number) => boolean;
  private lastId: number = 0;
  private pending: Map<number, PendingInput> = new Map<number, PendingInput>();
  private pendingText: number = 0;
  private writingLegacy: boolean = false;
  private closed: boolean = false;

  constructor(send: (payload: Uint8Array, windowId: number) => boolean) {
    this.send = send;
  }

  private busy(): boolean {
    return this.closed || this.pendingText !== 0 || this.writingLegacy;
  }

  result(id: number, status: number): void {
    const item = this.pending.get(id);
    if (item === undefined) {
      return;
    }
    this.pending.delete(id);
    if (id === this.pendingText) {
      this.pendingText = 0;
    }
    clearTimeout(item.timer);
    item.resolve(status);
  }

  close(): void {
    this.closed = true;
    this.pending.forEach((item: PendingInput, id: number) => {
      this.result(id, TextStatus.UNCERTAIN);
    });
  }

  private request(id: number, windowId: number, payload: Uint8Array): Promise<number> {
    return new Promise<number>((resolve) => {
      const timer = setTimeout(() => { this.result(id, TextStatus.UNCERTAIN); }, RemoteKeyboard.REPLY_TIMEOUT_MS);
      this.pending.set(id, { resolve: resolve, timer: timer });
      if (!this.send(payload, windowId)) {
        this.result(id, TextStatus.UNCERTAIN);
      }
    });
  }

  async sendText(caps: Caps | null, windowId: number, text: string): Promise<number> {
    if (this.busy() || (caps !== null && caps.viewOnly())) {
      return TextStatus.UNAVAILABLE;
    }
    if (caps === null || !caps.supports(FeatureBits.TEXT_COMMIT)) {
      // 裸 Unicode 事件没有窗口 ID，单窗不得绕开主机焦点校验。
      if (windowId !== WindowTopic.DESKTOP || (caps !== null && !caps.supports(FeatureBits.IME))) {
        return TextStatus.UNAVAILABLE;
      }
      if (!Proto.validText(windowId, text)) {
        return TextStatus.INVALID;
      }
      return this.legacy(windowId, text);
    }
    if (this.lastId === 0xffffffff) {
      return TextStatus.UNAVAILABLE;
    }
    const id = this.lastId + 1;
    let payload: Uint8Array;
    try {
      // 编码器先把 CRLF 转为 LF，再校验规范化后的正文和 UTF-8 字节数。
      payload = Proto.textCommit(id, windowId, text);
    } catch (e) {
      return TextStatus.INVALID;
    }
    this.lastId = id;
    this.pendingText = id;
    return this.request(id, windowId, payload);
  }

  private async legacy(windowId: number, text: string): Promise<number> {
    const points: number[] = [];
    for (let i = 0; i < text.length; i++) {
      const cp = text.codePointAt(i);
      if (cp === undefined || cp === 9 || cp === 10 || points.length >= Proto.LEGACY_TEXT_LIMIT) {
        return TextStatus.INVALID;
      }
      points.push(cp);
      if (cp > 0xffff) {
        i++;
      }
    }
    this.writingLegacy = true;
    try {
      for (let i = 0; i < points.length; i++) {
        // 每批至多 16 条消息，让出事件循环给 UDP ACK 和窗口状态更新。
        if (i !== 0 && i % 8 === 0) {
          await new Promise<void>((resolve) => { setTimeout(resolve, 20); });
          if (this.closed) {
            return TextStatus.UNCERTAIN;
          }
        }
        const down = this.send(Proto.keyUnicode(points[i], true), windowId);
        const up = this.send(Proto.keyUnicode(points[i], false), windowId);
        if (!down || !up) {
          return TextStatus.UNCERTAIN;
        }
      }
      return TextStatus.LEGACY_SENT;
    } finally {
      this.writingLegacy = false;
    }
  }

  async sendKey(caps: Caps | null, windowId: number, scancode: number, extended: boolean, ctrl: boolean): Promise<number> {
    if (this.busy() || !Number.isInteger(scancode) || scancode < 1 || scancode > 0x7f ||
      (caps !== null && (caps.viewOnly() || !caps.supports(FeatureBits.KEYBOARD)))) {
      return TextStatus.UNAVAILABLE;
    }
    if (windowId !== WindowTopic.DESKTOP) {
      if (caps === null || !caps.windowKey() || this.lastId === 0xffffffff ||
        this.pending.size >= RemoteKeyboard.MAX_PENDING_KEYS ||
        !Number.isInteger(windowId) || windowId <= 0 || windowId >= WindowTopic.REFRESH) {
        return TextStatus.UNAVAILABLE;
      }
      const id = ++this.lastId;
      return this.request(id, windowId, Proto.windowKey(id, windowId, scancode, extended, ctrl));
    }
    const modifier = !ctrl || this.send(Proto.key(0x1d, true, false), windowId);
    const down = modifier && this.send(Proto.key(scancode, true, extended), windowId);
    const up = modifier && this.send(Proto.key(scancode, false, extended), windowId);
    // 即使中途发送失败也尽力松开 Ctrl。
    const released = !ctrl || this.send(Proto.key(0x1d, false, false), windowId);
    return down && up && released ? TextStatus.LEGACY_SENT : TextStatus.UNCERTAIN;
  }
}
