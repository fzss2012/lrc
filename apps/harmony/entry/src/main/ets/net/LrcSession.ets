/**
 * 主控端会话：建链（P2P 打洞/中继）→ HMAC 握手 → 收 VideoFrame 解码到 ScreenBuffer。
 * 逐函数对齐 Y:\pico-desktop 的 LrcSession.kt。
 *
 * ArkTS 侧没有独立会话线程，改成一个 async 收流循环（await 消息队列），
 * 与 UI 在同一事件循环里协作；解码/渲染都是 await 点，不会阻塞 UI。
 *
 * 窗口模式（窗口模式规范 §7.2）：
 *   - 收到 WINDOW_LIST 即认定对端支持窗口模式；1 秒内没收到则回调 onWindowModeAvailable(false)
 *   - 收到 CAPTURE_RECT → 重建视口 → 清脏区 → 发 REQUEST_FULL → 回调
 *   - selectWindow 后 3 秒没有收到对应切换原因的 CAPTURE_RECT 回调 onWindowSelectTimeout
 */
import { PathSelector, Endpoint } from './PathSelector';
import { LinkDeadException, LinkStats, Path, UdpLink } from './UdpLink';
import {
  AuthReason, Caps, CaptureRectInfo, DisplayInfo, Incoming, IncomingKind, InputEvent, Proto, ServerHello,
  SessionRoute, TextStatus, WindowInfo, WindowTopic
} from './Proto';
import { RemoteKeyboard } from './RemoteKeyboard';
import { WindowSelection } from './WindowSelection';
import { SessionAuth } from './SessionAuth';
import { ScreenBuffer } from './ScreenBuffer';
import { LrcLog } from './LrcLog';

/** 会话事件回调（全部在主线程事件循环上触发）。 */
export interface SessionListener {
  onStatus(text: string): void;
  onConnected(hello: ServerHello, path: string): void;
  onCapabilities(caps: Caps): void;
  onDisplays(list: DisplayInfo[]): void;
  onWindows(list: WindowInfo[]): void;
  onWindowModeAvailable(available: boolean): void;
  onViewportChanged(rect: CaptureRectInfo, confirmedId: number): void;
  onWindowSelectTimeout(): void;
  /** 远端光标位置（视口坐标）；visible=false 表示隐藏。 */
  onCursor(x: number, y: number, visible: boolean): void;
  onFrameReady(): void;
  onDisconnected(reason: string): void;
}

class AuthException extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'AuthException';
  }
}

/** 消息队列：把 UdpLink 的同步回调变成可 await 的读取（模拟 Kotlin 的阻塞读）。 */
class MsgQueue {
  private q: Uint8Array[] = [];
  private waiter: ((v: Uint8Array | null) => void) | null = null;
  private wakeId: number = -1;

  push(payload: Uint8Array): void {
    const waiter = this.waiter;
    if (waiter !== null) {
      this.waiter = null;
      if (this.wakeId >= 0) {
        clearTimeout(this.wakeId);
        this.wakeId = -1;
      }
      waiter(payload);
      return;
    }
    this.q.push(payload);
  }

  read(timeoutMs: number): Promise<Uint8Array | null> {
    if (this.q.length > 0) {
      const head = this.q.shift();
      return Promise.resolve(head === undefined ? null : head);
    }
    return new Promise<Uint8Array | null>((resolve) => {
      this.waiter = resolve;
      this.wakeId = setTimeout(() => {
        this.waiter = null;
        this.wakeId = -1;
        resolve(null);
      }, Math.max(1, timeoutMs));
    });
  }

  isEmpty(): boolean {
    return this.q.length === 0;
  }

  /** 队列里还有多少条未处理消息（判断是否积压）。 */
  size(): number {
    return this.q.length;
  }

  clear(): void {
    this.q = [];
    if (this.wakeId >= 0) {
      clearTimeout(this.wakeId);
      this.wakeId = -1;
    }
    const reader = this.waiter;
    this.waiter = null;
    if (reader !== null) {
      reader(null);
    }
  }
}

export class LrcSession {
  static readonly WINDOW_LIST_WAIT_MS: number = 1000;
  static readonly HANDSHAKE_TIMEOUT_MS: number = 8000;
  static readonly READ_TICK_MS: number = 250;
  static readonly DEFAULT_FRAME_RATE: number = 60;

  private endpoint: Endpoint;
  private password: string;
  private screen: ScreenBuffer;
  private listener: SessionListener;
  private initialFrameRate: number;
  private secret: string | null;
  private clientIdHex: string | null;

  private queue: MsgQueue = new MsgQueue();
  private link: UdpLink | null = null;
  private running: boolean = false;
  private currentPath: string = '';
  private receivedBytes: number = 0;

  private windowModeSeen: boolean = false;
  private windowCapabilityTimer: number = -1;
  /** 被控端能力（HOST_CAPS；老被控端不发时保持 null = legacy）。 */
  private hostCaps: Caps | null = null;
  /** 被控端声明 VIEW_ONLY：只观看/协助，本端不发任何输入。 */
  private hostViewOnly: boolean = false;
  private connectedAt: number = 0;
  private selection: WindowSelection = new WindowSelection();
  private applyingTarget: boolean = false;
  private windows: WindowInfo[] = [];
  private keyboard: RemoteKeyboard;
  private lastFlushAt: number = 0;
  private framesApplied: number = 0;
  private framesDropped: number = 0;
  /** 积压超过这个条数就丢弃旧帧（解码不过来时优先降时延，而不是降帧率）。 */
  private static readonly BACKLOG_DROP_AT: number = 6;

  constructor(endpoint: Endpoint, password: string, screen: ScreenBuffer, listener: SessionListener,
              secret: string | null = null, clientIdHex: string | null = null,
              initialFrameRate: number = LrcSession.DEFAULT_FRAME_RATE) {
    this.endpoint = endpoint;
    this.password = password;
    this.screen = screen;
    this.listener = listener;
    this.secret = secret;
    this.clientIdHex = clientIdHex;
    this.initialFrameRate = initialFrameRate;
    this.keyboard = new RemoteKeyboard((payload: Uint8Array, id: number): boolean => {
      // 旧端分批发送时重新核验会话和焦点，切窗后不再把余下文字打入新窗口。
      return this.keyboardStatus(id) === TextStatus.OK && this.send(payload);
    });
  }

  start(): void {
    this.running = true;
    this.run().catch((e: Error) => {
      // run() 内部已兜底，这里只防止未捕获的 Promise 拒绝
    });
  }

  stop(): void {
    this.running = false;
    this.clearWindowTimers();
    this.closeQuietly();
    this.queue.clear();
  }

  sendInput(event: InputEvent): void {
    // VIEW_ONLY（被控端只投屏/协助）：本地丢弃，不上传输入
    const release = event.kind === InputEvent.KIND_MOUSE_BUTTON && !event.down;
    if (this.hostViewOnly || (!release && (this.applyingTarget || this.selection.confirmed() < 0))) {
      return;
    }
    this.send(Proto.input(event));
  }

  private keyboardStatus(windowId: number): number {
    if (!this.running || this.link === null || this.link.isDead() || this.connectedAt === 0 ||
      this.hostViewOnly) {
      return TextStatus.UNAVAILABLE;
    }
    // 旧主机不发 HOST_CAPS；在探测期内不能抢先回退，特别是仅观看会话。
    if (this.hostCaps === null && Date.now() - this.connectedAt < LrcSession.WINDOW_LIST_WAIT_MS) {
      return TextStatus.UNAVAILABLE;
    }
    if (this.applyingTarget || windowId < 0 || windowId !== this.selection.confirmed()) {
      return TextStatus.FOCUS_CHANGED;
    }
    if (windowId === WindowTopic.DESKTOP) {
      return TextStatus.OK;
    }
    const win = this.windows.find((w: WindowInfo) => w.id === windowId);
    return win !== undefined && win.isFocused() && !win.isMinimized() ? TextStatus.OK : TextStatus.FOCUS_CHANGED;
  }

  async sendText(windowId: number, text: string): Promise<number> {
    const status = this.keyboardStatus(windowId);
    if (status !== TextStatus.OK) {
      return status;
    }
    return this.keyboard.sendText(this.hostCaps, windowId, text);
  }

  async sendKey(scancode: number, extended: boolean = false, ctrl: boolean = false): Promise<number> {
    const windowId = this.selection.confirmed();
    const status = this.keyboardStatus(windowId);
    if (status !== TextStatus.OK) {
      return status;
    }
    return this.keyboard.sendKey(this.hostCaps, windowId, scancode, extended, ctrl);
  }

  /** 能力协商结果（诊断用；null = 老被控端/还没收到）。 */
  capabilityInfo(): Caps | null {
    return this.hostCaps;
  }

  /** 处理 HOST_CAPS：记录能力 + VIEW_ONLY + 窗口入口可用性。 */
  private onHostCaps(caps: Caps): void {
    this.hostCaps = caps;
    this.hostViewOnly = caps.viewOnly();
    this.listener.onCapabilities(caps);
    LrcLog.i('能力协商：host features=0x' + caps.features.toString(16) +
      ' window=' + caps.windowMode() + ' viewOnly=' + caps.viewOnly());
    if (!caps.windowMode()) {
      // 被控端明确说不支持窗口模式：不必再等 WINDOW_LIST 的 1 秒探测
      this.clearWindowTimers();
      this.listener.onWindowModeAvailable(false);
    }
  }

  selectDisplay(index: number): void {
    this.send(Proto.selectDisplay(index));
  }

  /** 切换采集窗口；0 = 整桌面，0xFFFFFFFF = 刷新列表。 */
  selectWindow(id: number): boolean {
    if (!this.running || this.link === null || this.link.isDead() || this.applyingTarget) {
      return false;
    }
    if (id === WindowTopic.REFRESH) {
      this.refreshWindows();
      return true;
    }
    return this.selection.request(id, Date.now(), () => this.send(Proto.selectWindow(id)));
  }

  /**
   * 只刷新窗口列表：对端回的是 WINDOW_LIST 而不是 CAPTURE_RECT，
   * 所以**不能**像 selectWindow 那样挂 3 秒切换超时（否则必然误报"对端未响应"）。
   */
  refreshWindows(): void {
    if (this.link === null) {
      return;
    }
    this.send(Proto.selectWindow(WindowTopic.REFRESH));
  }

  requestFrameRate(fps: number): void {
    this.send(Proto.frameRate(fps));
  }

  /** 请求整帧（视口建立后兜底再要一次，规范 §5.4）。 */
  requestFull(): void {
    this.send(Proto.requestFull());
  }

  stats(): LinkStats | null {
    return this.link === null ? null : this.link.stats();
  }

  path(): string {
    return this.currentPath;
  }

  frameCount(): number {
    return this.framesApplied;
  }

  droppedFrameCount(): number {
    return this.framesDropped;
  }

  /** 已收到的字节数（诊断带宽用）。 */
  receivedByteCount(): number {
    return this.receivedBytes;
  }

  /** 链路质量快照（诊断用一行文本）。 */
  linkStatsText(): string {
    const link = this.link;
    if (link === null) {
      return 'link=none';
    }
    const s = link.stats();
    return 'rtt=' + s.rttMs.toFixed(0) + 'ms loss=' + s.lossPermille + '‰ retr=' + s.retransmits +
      ' inflight=' + s.inflight + ' pending=' + s.pending + ' amp=' + s.amplification.toFixed(2);
  }

  isRunning(): boolean {
    return this.running;
  }

  // ------------------------------------------------------------------

  private async run(): Promise<void> {
    let reason = '连接已关闭';
    try {
      this.status('P2P 打洞连接…');
      const selector = new PathSelector(this.endpoint);
      const link = await selector.connect((text: string) => {
        this.status(text);
      });
      if (!this.running) {
        link.close();
        return;
      }
      this.link = link;
      this.currentPath = link.path;
      link.onMessage = (payload: Uint8Array) => {
        this.queue.push(payload);
      };
      link.start();

      this.status('握手…');
      const hello = await this.handshake(link);
      if (!this.running) {
        return;
      }
      this.connectedAt = Date.now();
      this.status('已连接 ' + hello.width + 'x' + hello.height + ' · ' + link.path);
      LrcLog.i('session 连接成功 ' + hello.width + 'x' + hello.height + ' path=' + link.path);
      this.listener.onConnected(hello, link.path);
      // 能力协商（CAPABILITIES.md §3）：鉴权成功后先声明本端能力。
      // 不声明视频/音频 → 被控端不启动编码器（不再需要 --video off）。
      link.sendMessage(Proto.clientCaps(Proto.mobileControllerCaps()));
      link.sendMessage(Proto.requestFull());
      link.sendMessage(Proto.frameRate(this.initialFrameRate));

      // 能力探测：鉴权成功后 1 秒内没发 WINDOW_LIST 就认定不支持（规范 §5.6）
      this.windowCapabilityTimer = setTimeout(() => {
        if (this.running && !this.windowModeSeen) {
          this.listener.onWindowModeAvailable(false);
        }
      }, LrcSession.WINDOW_LIST_WAIT_MS);

      await this.readLoop(link);
      reason = '对端关闭了连接';
    } catch (e) {
      const err = e as Error;
      if (err instanceof AuthException) {
        reason = err.message;
      } else if (err instanceof LinkDeadException) {
        reason = this.running ? err.message : '已断开';
      } else {
        reason = this.running ? err.message : '已断开';
      }
      LrcLog.e('session 结束 reason=' + reason);
    } finally {
      this.running = false;
      this.clearWindowTimers();
      this.closeQuietly();
      this.listener.onDisconnected(reason);
    }
  }

  private clearWindowTimers(): void {
    if (this.windowCapabilityTimer >= 0) {
      clearTimeout(this.windowCapabilityTimer);
      this.windowCapabilityTimer = -1;
    }
  }

  private async handshake(link: UdpLink): Promise<ServerHello> {
    const managed = this.secret !== null;
    let clientId: Uint8Array;
    if (managed) {
      const parsed = SessionAuth.parseId(this.clientIdHex === null ? '' : this.clientIdHex);
      if (parsed === null) {
        throw new AuthException('会话 ID 非法：' + this.clientIdHex);
      }
      clientId = parsed;
    } else {
      clientId = SessionAuth.randomId16();
    }
    const nonceC = SessionAuth.randomId16();
    const route = SessionRoute.of(link.path);
    const opening = managed ? Proto.sessionHello(clientId, nonceC, route) : Proto.clientHello(clientId, nonceC);
    link.sendMessage(opening);

    const first = Proto.parse(await this.readOrThrow(link, '期望 ServerHello'));
    if (first.kind !== IncomingKind.HELLO || first.hello === null) {
      throw new AuthException('期望 ServerHello，收到其他消息');
    }
    const hello = first.hello;
    if (hello.version !== 1) {
      throw new AuthException('协议版本不匹配：对端 v' + hello.version);
    }

    let mac: Uint8Array;
    if (managed) {
      const key = this.secret as string;
      const serverBytes = Proto.serverHello(hello);
      const proofMsg = Proto.parse(await this.readOrThrow(link, '期望 HostProof'));
      if (proofMsg.kind !== IncomingKind.PROOF || proofMsg.proof === null) {
        throw new AuthException('期望 HostProof，收到其他消息');
      }
      if (!SessionAuth.verifyHost(key, opening, serverBytes, proofMsg.proof)) {
        throw new AuthException('目标设备身份验证失败');
      }
      mac = SessionAuth.controllerProof(key, opening, serverBytes);
    } else {
      const data = new Uint8Array(nonceC.length + hello.nonceS.length);
      data.set(nonceC, 0);
      data.set(hello.nonceS, nonceC.length);
      mac = SessionAuth.hmacBytes(SessionAuth.utf8(this.password), data);
    }
    link.sendMessage(Proto.authRequest(mac));
    const result = Proto.parse(await this.readOrThrow(link, '期望 AuthResult'));
    if (result.kind !== IncomingKind.AUTH) {
      throw new AuthException('期望 AuthResult，收到其他消息');
    }
    if (!result.authOk) {
      throw new AuthException('认证失败：' + AuthReason.text(result.authReason));
    }
    return hello;
  }

  private async readOrThrow(link: UdpLink, what: string): Promise<Uint8Array> {
    const payload = await this.queue.read(LrcSession.HANDSHAKE_TIMEOUT_MS);
    if (payload === null) {
      if (link.isDead()) {
        throw new LinkDeadException('握手期间链路断开');
      }
      throw new AuthException(what + ' 超时（' + LrcSession.HANDSHAKE_TIMEOUT_MS + 'ms）');
    }
    return payload;
  }

  private async readLoop(link: UdpLink): Promise<void> {
    let lastSeq = 0;
    while (this.running) {
      const payload = await this.queue.read(LrcSession.READ_TICK_MS);
      if (!this.running) {
        break;
      }
      this.checkWindowSelectTimeout();
      if (payload === null) {
        if (link.isDead()) {
          throw new LinkDeadException('对端 6 秒无响应（NAT 映射可能已过期）');
        }
        this.maybeFlush();
        continue;
      }
      this.receivedBytes += payload.length;
      let msg: Incoming;
      try {
        msg = Proto.parse(payload);
      } catch (e) {
        continue;
      }
      if (msg.kind === IncomingKind.FRAME && msg.frame !== null) {
        if (this.screen.width === 0) {
          continue;
        }
        // 积压丢帧：链路带宽 > 本机解码能力时，追最新帧比逐帧补画更不容易累积延迟
        if (this.queue.size() > LrcSession.BACKLOG_DROP_AT) {
          this.framesDropped += 1;
          lastSeq = msg.frame.seq;
          this.send(Proto.videoAck(lastSeq, this.receivedBytes));
          continue;
        }
        await this.screen.applyFrame(msg.frame);
        this.framesApplied += 1;
        lastSeq = msg.frame.seq;
        // 队列里还有积压时先不刷屏：把同一批块的解码合并成一次上屏
        if (this.queue.isEmpty()) {
          await this.flushFrame();
        }
        this.send(Proto.videoAck(lastSeq, this.receivedBytes));
      } else if (msg.kind === IncomingKind.HOST_CAPS && msg.caps !== null) {
        this.onHostCaps(msg.caps);
      } else if (msg.kind === IncomingKind.TEXT_RESULT) {
        this.keyboard.result(msg.requestId, msg.textStatus);
      } else if (msg.kind === IncomingKind.WINDOWS) {
        this.windows = msg.windows;
        const first = !this.windowModeSeen;
        this.windowModeSeen = true;
        if (first) {
          this.clearWindowTimers();
        }
        this.listener.onWindows(msg.windows);
        if (first) {
          this.listener.onWindowModeAvailable(true);
        }
      } else if (msg.kind === IncomingKind.CAPTURE_RECT && msg.captureRect !== null) {
        await this.onCaptureRect(link, msg.captureRect);
      } else if (msg.kind === IncomingKind.CURSOR_POS) {
        this.listener.onCursor(msg.cursorX, msg.cursorY, msg.cursorVisible);
      } else if (msg.kind === IncomingKind.DISPLAYS) {
        this.listener.onDisplays(msg.displays);
      } else if (msg.kind === IncomingKind.PING) {
        this.send(Proto.pong(msg.tsMs));
      } else if (msg.kind === IncomingKind.SESSION_ENDED) {
        throw new Error('被控端结束了会话');
      }
    }
  }

  private async onCaptureRect(link: UdpLink, rect: CaptureRectInfo): Promise<void> {
    LrcLog.i('session: CAPTURE_RECT ' + rect.width + 'x' + rect.height + ' reason=' + rect.reason +
      ' valid=' + rect.isValid());
    if (!rect.isValid()) {
      // 规范 §9：非法 viewport（0 或 > 16384）忽略消息，保持当前视口并记录日志
      return;
    }
    this.applyingTarget = rect.reason !== CaptureRectInfo.REASON_MOVE && rect.reason !== CaptureRectInfo.REASON_RESIZE;
    const changed = await this.screen.setViewport(rect.width, rect.height);
    if (!this.running) {
      return;
    }
    LrcLog.i('session: 视口已切换 changed=' + changed + ' 当前=' + this.screen.width + 'x' + this.screen.height);
    const confirmedId = this.selection.accept(rect.reason);
    this.applyingTarget = false;
    // 规范 §5.3：应用视口后应当再发一次 REQUEST_FULL（幂等，兜底）
    link.sendMessage(Proto.requestFull());
    this.listener.onViewportChanged(rect, confirmedId);
    if (confirmedId < 0 && !this.selection.waiting()) {
      this.listener.onWindowSelectTimeout();
    }
  }

  private checkWindowSelectTimeout(): void {
    if (this.selection.expire(Date.now())) {
      LrcLog.w('session: 等待 CAPTURE_RECT 超时，需要重新确认桌面');
      this.listener.onWindowSelectTimeout();
    }
  }

  private async flushFrame(): Promise<void> {
    const now = Date.now();
    if (now - this.lastFlushAt < 8 && !this.queue.isEmpty()) {
      return;
    }
    this.lastFlushAt = now;
    await this.screen.flushToPixelMap();
    this.listener.onFrameReady();
  }

  private maybeFlush(): void {
    if (this.framesApplied === 0) {
      return;
    }
    this.flushFrame().catch((e: Error) => {
      // 忽略刷屏异常
    });
  }

  private send(payload: Uint8Array): boolean {
    const link = this.link;
    if (link === null) {
      return false;
    }
    try {
      link.sendMessage(payload);
      return true;
    } catch (e) {
      return false;
    }
  }

  private status(text: string): void {
    this.listener.onStatus(text);
  }

  private closeQuietly(): void {
    this.keyboard.close();
    this.connectedAt = 0;
    const link = this.link;
    this.link = null;
    if (link !== null) {
      link.close();
    }
  }
}
