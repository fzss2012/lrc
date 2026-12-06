/**
 * 被控端会话：在 relay 登记房间 → 等主控端接入 → 打洞/降级 relay → 服务端握手 →
 * 采集屏幕并推 VIDEO_FRAME，同时接收 INPUT_EVENT 回放。
 *
 * 对齐 D:\lrc\crates\lrc-host（采集→差分流→编码→发送；回放输入）的**简化版**：
 *   - 画面：整帧单块 MJPEG（blocksX=blocksY=1，blockSize=画面长边），先跑通链路与解码闭环；
 *     块级差分 + zstd 无损（文字/办公场景的零变化零发送）是下一步优化，协议已预留。
 *   - 输入：收下并回显；真正注入受 HarmonyOS 权限限制，见 InputInjector.ets 的说明。
 *
 * 握手（服务端方向，逐函数对齐 lrc-transport）：
 *   CLIENT_HELLO(0x01) / SESSION_HELLO(0x05) → SERVER_HELLO(0x02)
 *   [受管会话] HOST_PROOF(0x06) = HMAC(secret, "LRC/session/v1/host" || hello || serverHello)
 *   ← AUTH_REQUEST(0x03) → 校验 → AUTH_RESULT(0x04)
 */
import { display } from '@kit.ArkUI';
import { ByteReader, ByteWriter } from './Wire';
import { Endpoint } from './PathSelector';
import { LinkDeadException, NetAddr, UdpLink } from './UdpLink';
import { Packet, RelayErrorKind, RelayException, RelayMsg, RelayType, UdpSession } from './RelayClient';
import { BlockEntry, Caps, CodecBits, CodecTag, FeatureBits, InputEvent, MsgType, Proto, ServerHello } from './Proto';
import { SessionAuth } from './SessionAuth';
import { RawFrame, ScreenCapture } from './ScreenCapture';
import { AvCapture } from './AvCapture';
import { InputSink } from './InputInjector';
import { AccessibilityBridge } from './AccessibilityBridge';
import { mapInputToScreen } from './InputMapping';
import { LrcLog } from './LrcLog';
import { EncodedFrame, HostEncoder } from './HostEncoder';

export class HostConfig {
  signal: string = '';
  room: number = 1;
  password: string = '';
  fps: number = 10;
  quality: number = 55;
  /** 采集长边上限（像素）；0 = 不缩放。真机 1316×2832 全量 JPEG 2–3MB，必须缩。 */
  maxLongSide: number = 1280;
  /** true = 块级差分 + zstd 无损（静止 0 字节）；false = 整帧单块 MJPEG（旧路径）。 */
  useBlockDiff: boolean = true;
  /** zstd 压缩级别 1..19。 */
  zstdLevel: number = 3;
  /** true = 按客户端 ACK 反馈自动调 fps/质量。 */
  adaptive: boolean = true;
  /** 自适应下 fps 的上下限。 */
  minFps: number = 4;
  maxFps: number = 30;
  /** 自适应下 JPEG 质量的上下限（仅整帧 MJPEG 路径生效）。 */
  minQuality: number = 40;
  maxQuality: number = 80;
  /** 受管会话（账号模式）下由目录下发；非空即校验 controller 证词。 */
  secret: string | null = null;
}

export interface HostListener {
  onStatus(text: string): void;
  /** 主控端已通过鉴权；path = direct_udp / relay_udp（账号模式用来上报 active）。 */
  onPeerConnected(peer: string, path: string): void;
  onPeerGone(reason: string): void;
  onFrameStats(fps: number, kbps: number, width: number, height: number): void;
  /** 自适应码率状态（"自动：8fps / q55 · 客户端 ~1200kbps"）。 */
  onAdaptive(text: string): void;
  onInputText(text: string): void;
  onError(text: string): void;
}

class HostMsgQueue {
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

  clear(): void {
    this.q = [];
    if (this.wakeId >= 0) {
      clearTimeout(this.wakeId);
      this.wakeId = -1;
    }
    this.waiter = null;
  }
}

export class LrcHost {
  private static readonly KEEPALIVE_MS: number = 1000;
  private static readonly PEER_WAIT_MS: number = 60000;
  private static readonly PUNCH_MS: number = 2000;
  private static readonly HANDSHAKE_TIMEOUT_MS: number = 8000;

  private config: HostConfig;
  private listener: HostListener;
  private sink: InputSink;
  private capture: ScreenCapture = new ScreenCapture();
  /** 投屏通路（AVScreenCapture）；启动失败时回退 screenshot 截图。 */
  private av: AvCapture = new AvCapture();
  private encoder: HostEncoder = new HostEncoder();
  private queue: HostMsgQueue = new HostMsgQueue();

  private running: boolean = false;
  private serving: boolean = false;
  private link: UdpLink | null = null;
  private session: UdpSession | null = null;
  private peerText: string = '';

  private seq: number = 0;
  private sending: boolean = false;
  private frameTimer: number = -1;
  private frameCount: number = 0;
  private frameBytes: number = 0;
  private idleFrames: number = 0;
  private firstFrameLogged: boolean = false;
  // ---- 自适应码率 ----
  private clientRxBytes: number = 0;
  private lastClientRxBytes: number = 0;
  private lastClientRxAt: number = 0;
  private clientRxBps: number = 0;
  private adaptFps: number = 10;
  private adaptQuality: number = 55;
  private adaptAt: number = 0;
  private statsAt: number = 0;
  private lastReportedFps: number = 0;
  private needFull: boolean = true;
  private targetFps: number = 15;
  /** 客户端能力（CLIENT_CAPS）；收到后才回 HOST_CAPS（CAPABILITIES.md §1）。 */
  private clientCaps: Caps | null = null;
  private capsSent: boolean = false;
  /** 与 SERVER_HELLO 一致的实际帧空间（缩放后的采集尺寸），FRAME_RATE 变更时不能丢。 */
  private frameW: number = 0;
  private frameH: number = 0;
  /** 物理屏幕尺寸（输入事件要映射回物理像素再注入）。 */
  private screenW: number = 0;
  private screenH: number = 0;

  constructor(config: HostConfig, listener: HostListener, sink: InputSink) {
    this.config = config;
    this.listener = listener;
    this.sink = sink;
    this.targetFps = Math.max(1, Math.min(60, config.fps));
  }

  isRunning(): boolean {
    return this.running;
  }

  isServing(): boolean {
    return this.serving;
  }

  peer(): string {
    return this.peerText;
  }

  start(): void {
    if (this.running) {
      return;
    }
    this.running = true;
    this.statsAt = Date.now();
    this.loop().catch((e: Error) => {
      this.listener.onError('被控端异常退出：' + e.message);
      this.running = false;
    });
  }

  stop(): void {
    this.running = false;
    this.stopFrames();
    this.av.stop();
    this.closeLink();
    const session = this.session;
    this.session = null;
    if (session !== null) {
      session.closeQuietly();
    }
    this.serving = false;
  }

  // ------------------------------------------------------------------

  private async loop(): Promise<void> {
    this.listener.onStatus('正在连接信令 ' + this.config.signal + ' …');
    const signal = NetAddr.parse(this.config.signal);
    if (signal === null) {
      throw new Error('信令地址无效：' + this.config.signal);
    }
    while (this.running) {
      try {
        await this.waitPeerAndServe(signal);
      } catch (e) {
        const err = e as Error;
        LrcLog.e('host: 会话结束/失败 ' + err.message);
        this.listener.onError(err.message);
        if (err instanceof RelayException) {
          const relayErr = err as RelayException;
          if (relayErr.kind === RelayErrorKind.IO) {
            this.listener.onError(err.message);
          }
        }
        if (this.running) {
          this.listener.onStatus('重新登记房间 ' + this.config.room + ' …');
          await new Promise<void>((resolve) => setTimeout(resolve, 1000));
        }
      }
    }
  }

  /** 登记 → 等 PEER_WANTS → 打洞/relay → 服务一次会话 → 回到登记。 */
  private async waitPeerAndServe(signal: NetAddr): Promise<void> {
    const session = await UdpSession.open();
    this.session = session;
    let tag = -1;
    try {
      for (let attempt = 0; attempt < 3 && tag < 0; attempt++) {
        const register = new RelayMsg(RelayType.REGISTER);
        register.room = this.config.room;
        register.role = RelayType.ROLE_HOST;
        session.send(signal, register.encode());
        const until = Date.now() + 3000;
        while (Date.now() < until) {
          const pkt = await session.next(Math.max(1, until - Date.now()));
          if (pkt === null) {
            break;
          }
          let msg: RelayMsg | null = null;
          try {
            msg = RelayMsg.decode(pkt.data);
          } catch (e) {
            msg = null;
          }
          if (msg !== null && msg.type === RelayType.REGISTER_OK && msg.room === this.config.room) {
            tag = msg.tag;
            break;
          }
        }
      }
      if (tag < 0) {
        throw new RelayException(RelayErrorKind.TIMEOUT, 'REGISTER room=' + this.config.room + ' 超时');
      }
      LrcLog.i('host: REGISTER_OK room=' + this.config.room + ' tag=' + tag + ' relay=' + signal.key());
      this.listener.onStatus('已登记房间 ' + this.config.room + '（tag=' + tag + '），等待主控端…');

      // 等主控端 CONNECT：期间每秒 KEEPALIVE 保活房间（TTL 60 秒）
      const deadline = Date.now() + LrcHost.PEER_WAIT_MS;
      let nextKeepalive = 0;
      let peer: NetAddr | null = null;
      while (this.running && Date.now() < deadline && peer === null) {
        const now = Date.now();
        if (now >= nextKeepalive) {
          const ka = new RelayMsg(RelayType.KEEPALIVE);
          ka.room = this.config.room;
          ka.tag = tag;
          session.send(signal, ka.encode());
          nextKeepalive = now + LrcHost.KEEPALIVE_MS;
        }
        const pkt = await session.next(Math.min(LrcHost.KEEPALIVE_MS, Math.max(1, deadline - now)));
        if (pkt === null) {
          continue;
        }
        let msg: RelayMsg | null = null;
        try {
          msg = RelayMsg.decode(pkt.data);
        } catch (e) {
          msg = null;
        }
        if (msg !== null && msg.type === RelayType.PEER_WANTS && msg.room === this.config.room) {
          peer = msg.addr;
        }
      }
      if (!this.running) {
        return;
      }
      if (peer === null) {
        this.listener.onStatus('60 秒内没有主控端接入，重新登记…');
        return;
      }
      this.listener.onStatus('主控端已接入，打洞中…');
      const punched = await this.punch(session, peer);
      const udp = session.detach();
      this.session = null;
      const link = new UdpLink(udp, peer, punched ? null : signal);
      this.link = link;
      this.peerText = peer.key();
      link.onMessage = (payload: Uint8Array) => {
        this.queue.push(payload);
      };
      link.start();
      LrcLog.i('host: 链路就绪 punched=' + punched + ' peer=' + peer.key());
      this.listener.onStatus(punched ? '链路：UDP 直连' : '链路：UDP 中继');
      await this.serve(link, punched ? 'direct_udp' : 'relay_udp');
    } finally {
      if (this.session !== null) {
        this.session.closeQuietly();
        this.session = null;
      }
      this.closeLink();
    }
  }

  /** 双向 0xFF 探测：拿到对端任意包即直连成功。 */
  private async punch(session: UdpSession, peer: NetAddr): Promise<boolean> {
    const deadline = Date.now() + LrcHost.PUNCH_MS;
    let nextSend = 0;
    while (Date.now() < deadline) {
      const now = Date.now();
      if (now >= nextSend) {
        session.send(peer, new Uint8Array([RelayType.PUNCH_BYTE]));
        nextSend = now + RelayType.PUNCH_INTERVAL_MS;
      }
      const wait = Math.max(1, Math.min(nextSend, deadline) - Date.now());
      const pkt = await session.next(wait);
      if (pkt === null) {
        continue;
      }
      if (pkt.from.key() === peer.key()) {
        return true;
      }
    }
    return false;
  }

  // ------------------------------------------------------------------
  // 服务端握手 + 推流
  // ------------------------------------------------------------------

  private async serve(link: UdpLink, path: string): Promise<void> {
    // 帧空间必须与 SERVER_HELLO 的宽高一致，否则客户端会按 CAPTURE_RECT/视口把整帧丢掉。
    // 采集带缩放，所以这里先探一帧拿**实际输出尺寸**，拿不到再按显示尺寸换算。
    const display = this.displaySize();
    this.screenW = display[0];
    this.screenH = display[1];
    let screen = ScreenCapture.targetSize(display[0], display[1], this.config.maxLongSide);
    // 首选投屏通路 AVScreenCapture（连续 screenshot 会被系统加隐私白罩）。
    // 采集尺寸要求偶数（编码/图形约束），先对齐再启动。
    const avW = screen[0] - (screen[0] % 2);
    const avH = screen[1] - (screen[1] % 2);
    let avEnabled = false;
    for (let attempt = 0; attempt < 2 && !avEnabled; attempt++) {
      const avRc = this.av.start(avW, avH, attempt === 1);
      if (avRc !== 0) {
        LrcLog.w('host: AVScreenCapture 模式' + attempt + ' 启动失败 rc=' + avRc);
        continue;
      }
      // 系统建流可能耗时 2–4 秒，给足首帧等待时间。
      const deadline = Date.now() + 3500;
      let avFrame: RawFrame | null = null;
      while (Date.now() < deadline && avFrame === null) {
        avFrame = this.av.latest();
        if (avFrame === null) {
          await new Promise<void>((resolve) => setTimeout(resolve, 40));
        }
      }
      if (avFrame !== null) {
        screen = [avFrame.width, avFrame.height];
        avEnabled = true;
        LrcLog.i('host: 投屏采集 AVScreenCapture 模式' + attempt + ' ' + display[0] + 'x' + display[1] +
          ' → 帧空间 ' + screen[0] + 'x' + screen[1]);
      } else {
        LrcLog.w('host: AVScreenCapture 模式' + attempt + ' 3.5s 内没有帧 status=' + this.av.statusText());
        this.av.stop();
      }
    }
    if (!avEnabled) {
      LrcLog.w('host: AVScreenCapture 不可用，回退 screenshot 截图（连续截图可能触发系统白罩）');
    }
    if (!this.av.isRunning()) {
      const probe = await this.capture.capture(this.config.quality, this.config.maxLongSide);
      if (probe !== null) {
        screen = [probe.width, probe.height];
        LrcLog.i('host: 采集尺寸 ' + display[0] + 'x' + display[1] + ' → 帧空间 ' + screen[0] + 'x' + screen[1]);
      } else {
        LrcLog.w('host: 握手前探测采集失败，按显示尺寸换算 ' + screen[0] + 'x' + screen[1] +
          '（' + this.capture.errorText() + '）');
      }
    }
    this.frameW = screen[0];
    this.frameH = screen[1];
    let peerLabel = this.peerText;
    try {
      const opening = await this.readMessage(link, LrcHost.HANDSHAKE_TIMEOUT_MS);
      if (opening === null) {
        throw new Error('等不到客户端握手包');
      }
      const r = new ByteReader(opening);
      const type = r.u8();
      if (type !== MsgType.CLIENT_HELLO && type !== MsgType.SESSION_HELLO) {
        throw new Error('握手首包类型非法：0x' + type.toString(16));
      }
      const version = r.u16();
      const clientId = r.bytes(16);
      const nonceC = r.bytes(16);
      let route = 0;
      if (type === MsgType.SESSION_HELLO) {
        route = r.u8();
      }
      const managed = this.config.secret !== null;

      const nonceS = SessionAuth.randomId16();
      const hello = new ServerHello(version === 1 ? 1 : 1, screen[0], screen[1], 0, nonceS);
      const serverHelloBytes = Proto.serverHello(hello);
      link.sendMessage(serverHelloBytes);

      if (managed) {
        const secret = this.config.secret as string;
        const tag = SessionAuth.hostProof(secret, opening, serverHelloBytes);
        link.sendMessage(Proto.hostProofMsg(tag));
      }

      const authReq = await this.readMessage(link, LrcHost.HANDSHAKE_TIMEOUT_MS);
      if (authReq === null || authReq[0] !== MsgType.AUTH_REQUEST || authReq.length < 33) {
        link.sendMessage(Proto.authResult(false, 1));
        throw new Error('客户端未回送 AUTH_REQUEST');
      }
      const mac = authReq.slice(1, 33);
      let ok = false;
      if (managed) {
        ok = SessionAuth.equal(SessionAuth.controllerProof(this.config.secret as string, opening, serverHelloBytes), mac);
      } else {
        const data = new Uint8Array(nonceC.length + nonceS.length);
        data.set(nonceC, 0);
        data.set(nonceS, nonceC.length);
        ok = SessionAuth.equal(SessionAuth.hmacBytes(SessionAuth.utf8(this.config.password), data), mac);
      }
      link.sendMessage(Proto.authResult(ok, ok ? 0 : 1));
      LrcLog.i('host: 握手完成 ok=' + ok + ' client=' + clientId.length + 'B managed=' + managed);
      if (!ok) {
        throw new Error('口令校验失败');
      }

      this.serving = true;
      this.encoder.reset();
      this.firstFrameLogged = false;
      this.adaptFps = this.targetFps;
      this.adaptQuality = this.config.quality;
      this.lastClientRxAt = 0;
      this.clientRxBytes = 0;
      this.lastClientRxBytes = 0;
      this.adaptAt = 0;
      this.clientCaps = null;
      this.capsSent = false;
      this.listener.onPeerConnected(peerLabel, path);
      this.listener.onStatus('已被主控：' + screen[0] + '×' + screen[1]);
      this.queue.clear();
      this.startFrames(link, screen[0], screen[1]);
      await this.readInputs(link);
    } finally {
      this.stopFrames();
      this.av.stop();
      this.frameW = 0;
      this.frameH = 0;
      this.encoder.reset();
      this.serving = false;
      this.listener.onPeerGone('会话结束');
    }
  }

  private async readMessage(link: UdpLink, timeoutMs: number): Promise<Uint8Array | null> {
    const payload = await this.queue.read(timeoutMs);
    if (payload === null && link.isDead()) {
      throw new LinkDeadException('打洞/握手期间链路断开');
    }
    return payload;
  }

  private async readInputs(link: UdpLink): Promise<void> {
    this.statsAt = Date.now();
    while (this.running && this.serving) {
      const payload = await this.queue.read(250);
      if (payload === null) {
        if (link.isDead()) {
          throw new LinkDeadException('主控端 6 秒无响应');
        }
        this.reportStats();
        continue;
      }
      const type = payload[0];
      if (type === MsgType.INPUT_EVENT) {
        const event = Proto.parseInput(payload);
        if (event !== null) {
          // 客户端用 SERVER_HELLO 帧空间坐标；注入需要物理屏幕坐标（maxLongSide 会缩放）。
          this.sink.handle(mapInputToScreen(event, this.frameW, this.frameH, this.screenW, this.screenH));
          this.listener.onInputText(this.sink.lastText());
        }
      } else if (type === MsgType.PING) {
        const r = new ByteReader(payload);
        r.u8();
        link.sendMessage(Proto.pong(r.u64()));
      } else if (type === MsgType.REQUEST_FULL) {
        this.needFull = true;
        this.encoder.requestFull();
      } else if (type === MsgType.CLIENT_CAPS) {
        // 只在收到 ClientCaps 后回 HostCaps（老客户端不发，新被控端不主动发）。
        const caps = Proto.readCaps(payload);
        if (caps !== null && !this.capsSent) {
          this.clientCaps = caps;
          this.capsSent = true;
          link.sendMessage(Proto.hostCaps(this.hostCaps()));
          const inputReady = AccessibilityBridge.isReady();
          LrcLog.i('host: 收到 ClientCaps features=0x' + caps.features.toString(16) +
            '，已回 HostCaps（' + (inputReady ? '可输入：无障碍注入已启用' : 'VIEW_ONLY：无障碍未启用') + '）');
          this.listener.onStatus(inputReady
            ? '主控端能力已协商（可点击/滑动本机；键盘文本不支持）'
            : '主控端能力已协商（仅观看/协助）');
        }
      } else if (type === MsgType.FRAME_RATE) {
        const r = new ByteReader(payload);
        r.u8();
        const fps = r.u16();
        this.targetFps = Math.max(1, Math.min(60, fps));
        this.restartFrameTimer();
      } else if (type === MsgType.VIDEO_ACK) {
        // VIDEO_ACK(seq u32, recvBytes u64)：客户端累计收到的字节数，用来估下行速率
        if (payload.length >= 13) {
          const r = new ByteReader(payload);
          r.u8();
          r.u32();
          this.clientRxBytes = r.u64();
        }
      }
      this.reportStats();
    }
  }

  /** 被控端能力声明：块编码，无视频/音频；无障碍注入就绪时不声明 VIEW_ONLY（允许对端输入）。 */
  private hostCaps(): Caps {
    return Caps.mobileHost(
      AccessibilityBridge.isReady(),
      Math.max(1, Math.min(60, this.config.maxFps)),
      Math.max(1, this.config.maxLongSide),
    );
  }

  private displaySize(): number[] {
    try {
      const d = display.getDefaultDisplaySync();
      return [d.width, d.height];
    } catch (e) {
      return [1280, 720];
    }
  }

  private startFrames(link: UdpLink, width: number, height: number): void {
    this.stopFrames();
    const interval = Math.max(16, Math.round(1000 / this.targetFps));
    this.frameTimer = setInterval(() => {
      this.sendOneFrame(link, width, height);
    }, interval);
  }

  private restartFrameTimer(): void {
    const link = this.link;
    if (link === null) {
      return;
    }
    if (this.frameW > 0 && this.frameH > 0) {
      this.startFrames(link, this.frameW, this.frameH);
      return;
    }
    const size = this.displaySize();
    this.startFrames(link, size[0], size[1]);
  }

  private stopFrames(): void {
    if (this.frameTimer >= 0) {
      clearInterval(this.frameTimer);
      this.frameTimer = -1;
    }
  }

  /** 抓一帧 → 块级差分编码（或旧路径整帧 MJPEG）→ VIDEO_FRAME。 */
  private async sendOneFrame(link: UdpLink, width: number, height: number): Promise<void> {
    if (this.sending || !this.serving) {
      return;
    }
    this.sending = true;
    try {
      if (this.config.useBlockDiff) {
        await this.sendDiffFrame(link, width, height);
        return;
      }
      const frame = await this.capture.capture(this.adaptQuality, this.config.maxLongSide);
      if (frame === null) {
        this.listener.onError(this.capture.errorText());
        return;
      }
      const w = frame.width;
      const h = frame.height;
      if (w !== width || h !== height) {
        LrcLog.w('host: 帧尺寸变化 ' + width + 'x' + height + ' → ' + w + 'x' + h + '（需重连才能更新视口）');
      }
      const blockSize = Math.max(w, h);
      // 块载荷：[0][w u16le][h u16le][jpeg]
      const block = new Uint8Array(5 + frame.jpeg.length);
      const bv = new DataView(block.buffer as ArrayBuffer);
      block[0] = 0;
      bv.setUint16(1, w & 0xffff, true);
      bv.setUint16(3, h & 0xffff, true);
      block.set(frame.jpeg, 5);
      const flags = this.needFull ? 1 : 0;
      this.needFull = false;
      const entry = new BlockEntry(0, CodecTag.JPEG, block);
      this.seq = (this.seq + 1) | 0;
      const msg = Proto.videoFrame(this.seq, flags, 0, blockSize, 1, 1, [entry]);
      link.sendMessage(msg);
      if (this.frameCount === 0) {
        LrcLog.i('host: 首帧 ' + w + 'x' + h + ' jpeg=' + frame.jpeg.length + 'B 帧消息=' + msg.length +
          'B 分片≈' + Math.ceil(msg.length / 1200));
      }
      this.frameCount += 1;
      this.frameBytes += msg.length;
    } catch (e) {
      const err = e as Error;
      this.listener.onError('发送帧失败：' + err.message);
    } finally {
      this.sending = false;
    }
  }

  /** 块级差分：只把变化的 64×64 块用 zstd 无损发出去；整帧无变化时一字节都不发。 */
  private async sendDiffFrame(link: UdpLink, width: number, height: number): Promise<void> {
    const raw = await this.grabFrame();
    if (raw === null) {
      return;
    }
    if (raw.width !== width || raw.height !== height) {
      LrcLog.w('host: 帧尺寸变化 ' + width + 'x' + height + ' → ' + raw.width + 'x' + raw.height);
    }
    const encoded = this.encoder.encode(raw, this.config.zstdLevel);
    if (encoded === null) {
      // 静止：零变化零发送（协议设计目标）
      this.idleFrames += 1;
      return;
    }
    this.seq = (this.seq + 1) | 0;
    const flags = encoded.full ? 1 : 0;
    const msg = Proto.videoFrame(this.seq, flags, 0, encoded.blockSize,
      encoded.blocksX, encoded.blocksY, encoded.entries);
    link.sendMessage(msg);
    if (!this.firstFrameLogged) {
      this.firstFrameLogged = true;
      LrcLog.i('host: 首帧(差分) ' + raw.width + 'x' + raw.height + ' blocks=' + encoded.blocksX + 'x' +
        encoded.blocksY + ' 脏块=' + encoded.changedBlocks + '/' + (encoded.blocksX * encoded.blocksY) +
        ' 载荷=' + encoded.rawBytes + 'B 帧消息=' + msg.length + 'B');
    }
    this.frameCount += 1;
    this.frameBytes += msg.length;
  }

  /**
   * 取一帧原始 RGBA：优先 AVScreenCapture（投屏通路，无白罩）；未启动时回退 screenshot。
   * 投屏通路启动但暂无新帧时返回 null（静止/未变帧，不重复发送）。
   */
  private async grabFrame(): Promise<RawFrame | null> {
    if (this.av.isRunning()) {
      return this.av.latest();
    }
    const raw = await this.capture.captureRaw(this.config.maxLongSide);
    if (raw === null) {
      this.listener.onError(this.capture.errorText());
    }
    return raw;
  }

  /**
   * 自适应码率：按「客户端实际收到多少」而不是「我们发了多少」来调。
   * 链路好 → 逐步升 fps（上限 maxFps）；客户端收得比我们发的少 → 降 fps/质量。
   */
  private adapt(sentKbps: number, now: number): void {
    if (!this.config.adaptive) {
      return;
    }
    // 客户端速率（2 秒窗口）
    if (this.lastClientRxAt === 0) {
      this.lastClientRxAt = now;
      this.lastClientRxBytes = this.clientRxBytes;
      this.adaptAt = now;
      return;
    }
    const dt = now - this.lastClientRxAt;
    if (dt >= 2000) {
      this.clientRxBps = Math.round(((this.clientRxBytes - this.lastClientRxBytes) * 8) / dt);
      this.lastClientRxBytes = this.clientRxBytes;
      this.lastClientRxAt = now;
    }
    if (now - this.adaptAt < 3000) {
      return;
    }
    this.adaptAt = now;
    const sentBps = sentKbps * 1000;
    let nextFps = this.adaptFps;
    let nextQuality = this.adaptQuality;
    const rxRatio = sentBps > 0 ? this.clientRxBps / sentBps : 1;
    if (sentBps > 0 && rxRatio < 0.7) {
      // 客户端只收到不到 70%：降
      nextFps = Math.max(this.config.minFps, Math.round(this.adaptFps * 0.7));
      nextQuality = Math.max(this.config.minQuality, this.adaptQuality - 8);
    } else if (sentBps > 0 && rxRatio > 0.9 && this.adaptFps < this.config.maxFps) {
      // 收得接近发得：升
      nextFps = Math.min(this.config.maxFps, this.adaptFps + 2);
      nextQuality = Math.min(this.config.maxQuality, this.adaptQuality + 2);
    }
    const fpsChanged = nextFps !== this.adaptFps;
    this.adaptFps = nextFps;
    this.adaptQuality = nextQuality;
    if (fpsChanged) {
      this.targetFps = nextFps;
      this.restartFrameTimer();
    }
    const rxKbps = Math.round(this.clientRxBps / 1000);
    LrcLog.i('host: 自适应 fps=' + this.adaptFps + ' quality=' + this.adaptQuality +
      ' 发送=' + sentKbps + 'kbps 客户端收到≈' + rxKbps + 'kbps ratio=' + rxRatio.toFixed(2));
    this.listener.onAdaptive('自动：' + this.adaptFps + 'fps / q' + this.adaptQuality +
      ' · 客户端 ≈' + rxKbps + 'kbps');
  }

  private reportStats(): void {
    const now = Date.now();
    if (now - this.statsAt < 1000) {
      return;
    }
    const elapsed = now - this.statsAt;
    const fps = Math.round((this.frameCount * 1000) / elapsed);
    const kbps = Math.round((this.frameBytes * 8) / elapsed);
    this.lastReportedFps = fps;
    const sentKbps = kbps;
    this.frameCount = 0;
    this.frameBytes = 0;
    this.idleFrames = 0;
    this.statsAt = now;
    const size = this.displaySize();
    this.listener.onFrameStats(fps, kbps, size[0], size[1]);
    this.adapt(sentKbps, now);
  }

  private closeLink(): void {
    const link = this.link;
    this.link = null;
    this.queue.clear();
    if (link !== null) {
      link.close();
    }
  }
}
