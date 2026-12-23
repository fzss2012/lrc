/**
 * 线格式消息层，逐函数对齐 D:\lrc\crates\lrc-proto\src\message.rs
 * 与 Y:\pico-desktop 的 Proto.kt。
 *
 * 一个 UDP 消息 = 一条 payload，首字节是消息类型；字段全部**小端**。
 */
import { ByteReader, ByteWriter, ProtocolException } from './Wire';
import { Utf8 } from './Utf8';

export class MsgType {
  static readonly CLIENT_HELLO: number = 0x01;
  static readonly SERVER_HELLO: number = 0x02;
  static readonly AUTH_REQUEST: number = 0x03;
  static readonly AUTH_RESULT: number = 0x04;
  static readonly SESSION_HELLO: number = 0x05;
  static readonly HOST_PROOF: number = 0x06;
  static readonly SESSION_ENDED: number = 0x07;
  /** 客户端能力声明（鉴权成功后发一次，CAPABILITIES.md §1）。 */
  static readonly CLIENT_CAPS: number = 0x08;
  /** 被控端能力回应（只在收到 CLIENT_CAPS 后回）。 */
  static readonly HOST_CAPS: number = 0x09;
  static readonly VIDEO_FRAME: number = 0x10;
  static readonly CURSOR_SHAPE: number = 0x11;
  static readonly CURSOR_POS: number = 0x12;
  static readonly VIDEO_ACK: number = 0x13;
  static readonly VIDEO_AU: number = 0x14;
  static readonly AUDIO_FRAME: number = 0x15;
  static readonly INPUT_EVENT: number = 0x20;
  static readonly TEXT_COMMIT: number = 0x21;
  static readonly TEXT_RESULT: number = 0x22;
  static readonly WINDOW_KEY: number = 0x23;
  static readonly REQUEST_FULL: number = 0x30;
  static readonly SELECT_DISPLAY: number = 0x31;
  static readonly DISPLAY_LIST: number = 0x32;
  static readonly WINDOW_LIST: number = 0x33;
  static readonly SELECT_WINDOW: number = 0x34;
  static readonly CAPTURE_RECT: number = 0x35;
  static readonly FRAME_RATE: number = 0x36;
  static readonly PING: number = 0x40;
  static readonly PONG: number = 0x41;
}

export class CodecTag {
  static readonly LOSSLESS: number = 0;
  static readonly JPEG: number = 1;
  static readonly RAW: number = 2;
  static readonly H264: number = 3;
  static readonly HEVC: number = 4;
}

export class FrameFlags {
  static readonly FULL: number = 1;
  static readonly KEY: number = 2;
}

/** CLIENT_CAPS / HOST_CAPS 的 feature bits（对应 lrc-proto 的 feature_bits）。 */
export class FeatureBits {
  static readonly WINDOW_MODE: number = 1;
  static readonly MULTI_DISPLAY: number = 1 << 1;
  static readonly AUDIO_OPUS: number = 1 << 2;
  static readonly VIDEO_H264: number = 1 << 3;
  static readonly VIDEO_HEVC: number = 1 << 4;
  static readonly KEYBOARD: number = 1 << 5;
  static readonly IME: number = 1 << 6;
  static readonly CLIPBOARD: number = 1 << 7;
  static readonly FRAME_RATE_HINT: number = 1 << 8;
  /** 被控端只投屏/协助（只有 HostCaps 有意义）。 */
  static readonly VIEW_ONLY: number = 1 << 9;
  static readonly TEXT_COMMIT: number = 1 << 10;
  static readonly WINDOW_KEY: number = 1 << 11;
}

export class TextStatus {
  static readonly OK: number = 0;
  static readonly FOCUS_CHANGED: number = 1;
  static readonly UNAVAILABLE: number = 2;
  static readonly INVALID: number = 3;
  static readonly UNCERTAIN: number = 4;
  /** 仅供本地 UI 区分旧主机无回执的逐字输入，不在线上传输。 */
  static readonly LEGACY_SENT: number = 5;
}

/** CAPS.codec_mask 的位定义（不是 CodecTag 的编号，是能力位）。 */
export class CodecBits {
  static readonly LOSSLESS: number = 1;
  static readonly JPEG: number = 2;
  static readonly RAW: number = 4;
  static readonly H264: number = 8;
  static readonly HEVC: number = 16;
  static readonly BLOCKS: number = CodecBits.LOSSLESS | CodecBits.JPEG | CodecBits.RAW;
}

/** CAPS.audio_mask 的位定义。 */
export class AudioBits {
  static readonly OPUS: number = 1;
}

/** 能力声明（CLIENT_CAPS 0x08 / HOST_CAPS 0x09，固定 10 字节）。 */
export class Caps {
  features: number;
  maxFps: number;
  maxBlockSize: number;
  codecMask: number;
  audioMask: number;

  constructor(features: number, maxFps: number, maxBlockSize: number, codecMask: number, audioMask: number) {
    this.features = features;
    this.maxFps = maxFps;
    this.maxBlockSize = maxBlockSize;
    this.codecMask = codecMask;
    this.audioMask = audioMask;
  }

  supports(feature: number): boolean {
    return (this.features & feature) !== 0;
  }

  windowMode(): boolean {
    return this.supports(FeatureBits.WINDOW_MODE);
  }

  windowKey(): boolean {
    return this.windowMode() && this.supports(FeatureBits.KEYBOARD) &&
      this.supports(FeatureBits.TEXT_COMMIT) && this.supports(FeatureBits.WINDOW_KEY);
  }

  viewOnly(): boolean {
    return this.supports(FeatureBits.VIEW_ONLY);
  }

  audioOpus(): boolean {
    return this.supports(FeatureBits.AUDIO_OPUS) && (this.audioMask & AudioBits.OPUS) !== 0;
  }

  /** 视频编码能力位：H.264 优先；0 = 不支持（CAPABILITIES.md §5）。 */
  preferredVideoCodec(): number {
    if (this.supports(FeatureBits.VIDEO_H264) && (this.codecMask & CodecBits.H264) !== 0) {
      return CodecBits.H264;
    }
    if (this.supports(FeatureBits.VIDEO_HEVC) && (this.codecMask & CodecBits.HEVC) !== 0) {
      return CodecBits.HEVC;
    }
    return 0;
  }

  /**
   * HarmonyOS 被控端能力（投屏/协助）：块编码，不声明视频/音频。
   *
   * - allowInput=false：声明 VIEW_ONLY，客户端隐藏/禁用键鼠入口；
   * - allowInput=true：不声明 VIEW_ONLY（客户端可发触摸/键鼠），实际注入依赖
   *   用户开启无障碍服务（AccessibilityBridge.isReady()）。
   * VIEW_ONLY 不参与 caps 交集裁剪（被控端声明即生效）。
   */
  static mobileHost(allowInput: boolean, maxFps: number = 15, maxBlockSize: number = 1280): Caps {
    const features = allowInput ? 0 : FeatureBits.VIEW_ONLY;
    return new Caps(features, maxFps, maxBlockSize, CodecBits.BLOCKS, 0);
  }

  /** 只投屏/协助（VIEW_ONLY）的便捷入口，兼容旧调用。 */
  static mobileHostViewOnly(maxFps: number = 15, maxBlockSize: number = 1280): Caps {
    return Caps.mobileHost(false, maxFps, maxBlockSize);
  }

  /** 主控端支持窗口、键盘、输入法和整段输入。画面沿用块模式，无音视频通道。 */
  static mobileController(maxFps: number = 60, maxBlockSize: number = 64): Caps {
    return new Caps(
      FeatureBits.WINDOW_MODE | FeatureBits.MULTI_DISPLAY | FeatureBits.FRAME_RATE_HINT |
        FeatureBits.KEYBOARD | FeatureBits.IME | FeatureBits.TEXT_COMMIT | FeatureBits.WINDOW_KEY,
      maxFps,
      maxBlockSize,
      CodecBits.BLOCKS,
      0,
    );
  }
}

export class AuthReason {
  static readonly OK: number = 0;
  static readonly BAD_PASSWORD: number = 1;
  static readonly VERSION_MISMATCH: number = 2;
  static readonly RATE_LIMITED: number = 3;
  static readonly SERVER_UNAVAILABLE: number = 4;

  static text(reason: number): string {
    if (reason === AuthReason.OK) {
      return '成功';
    }
    if (reason === AuthReason.BAD_PASSWORD) {
      return '密码错误';
    }
    if (reason === AuthReason.VERSION_MISMATCH) {
      return '协议版本不匹配';
    }
    if (reason === AuthReason.RATE_LIMITED) {
      return '尝试过于频繁';
    }
    if (reason === AuthReason.SERVER_UNAVAILABLE) {
      return '被控端当前不可用';
    }
    return '未知原因(' + reason + ')';
  }
}

/** 会话路由：标签 ↔ 路由字节（lrc-proto SessionRoute）。 */
export class SessionRoute {
  static readonly DIRECT_UDP: number = 0;
  static readonly RELAY_UDP: number = 1;
  static readonly TCP: number = 2;
  static readonly TUNNEL: number = 3;

  static of(label: string): number {
    if (label === 'relay_udp') {
      return SessionRoute.RELAY_UDP;
    }
    if (label === 'tcp') {
      return SessionRoute.TCP;
    }
    if (label === 'ssh_tunnel' || label === 'tunnel') {
      return SessionRoute.TUNNEL;
    }
    return SessionRoute.DIRECT_UDP;
  }
}

export class WindowFlags {
  static readonly FOCUSED: number = 1;
  static readonly MINIMIZED: number = 2;
  static readonly TOPMOST: number = 4;
  static readonly CROSS_DISPLAY: number = 8;
}

export class WindowTopic {
  /** 整桌面（回到桌面模式）。 */
  static readonly DESKTOP: number = 0;
  /** 刷新列表哨兵（SELECT_WINDOW 用）。 */
  static readonly REFRESH: number = 0xffffffff;
  static readonly MAX_COUNT: number = 64;
  static readonly MAX_TITLE_BYTES: number = 120;
  /** 合法视口尺寸上界（0 或 > 16384 视为非法）。 */
  static readonly MAX_VIEWPORT: number = 16384;
}

/** 被控端可投送的一个窗口（WINDOW_LIST 记录）。id 是 u32，这里用 number 承载。 */
export class WindowInfo {
  id: number;
  x: number;
  y: number;
  width: number;
  height: number;
  flags: number;
  title: string;

  constructor(id: number, x: number, y: number, width: number, height: number, flags: number, title: string) {
    this.id = id;
    this.x = x;
    this.y = y;
    this.width = width;
    this.height = height;
    this.flags = flags;
    this.title = title;
  }

  isFocused(): boolean {
    return (this.flags & WindowFlags.FOCUSED) !== 0;
  }

  isMinimized(): boolean {
    return (this.flags & WindowFlags.MINIMIZED) !== 0;
  }

  isTopmost(): boolean {
    return (this.flags & WindowFlags.TOPMOST) !== 0;
  }

  isCrossDisplay(): boolean {
    return (this.flags & WindowFlags.CROSS_DISPLAY) !== 0;
  }

  selectable(): boolean {
    return !this.isCrossDisplay();
  }
}

export class CaptureRectInfo {
  static readonly REASON_SWITCH: number = 0;
  static readonly REASON_MOVE: number = 1;
  static readonly REASON_RESIZE: number = 2;
  static readonly REASON_DESKTOP: number = 3;
  static readonly REASON_OTHER: number = 4;

  originX: number;
  originY: number;
  width: number;
  height: number;
  reason: number;

  constructor(originX: number, originY: number, width: number, height: number, reason: number) {
    this.originX = originX;
    this.originY = originY;
    this.width = width;
    this.height = height;
    this.reason = reason;
  }

  isValid(): boolean {
    return this.width >= 1 && this.width <= WindowTopic.MAX_VIEWPORT &&
      this.height >= 1 && this.height <= WindowTopic.MAX_VIEWPORT;
  }

  reasonText(): string {
    if (this.reason === CaptureRectInfo.REASON_SWITCH) {
      return '切换窗口';
    }
    if (this.reason === CaptureRectInfo.REASON_MOVE) {
      return '移动';
    }
    if (this.reason === CaptureRectInfo.REASON_RESIZE) {
      return '缩放';
    }
    if (this.reason === CaptureRectInfo.REASON_DESKTOP) {
      return '回桌面';
    }
    return '其他';
  }
}

export class ServerHello {
  version: number;
  width: number;
  height: number;
  rotation: number;
  nonceS: Uint8Array;

  constructor(version: number, width: number, height: number, rotation: number, nonceS: Uint8Array) {
    this.version = version;
    this.width = width;
    this.height = height;
    this.rotation = rotation;
    this.nonceS = nonceS;
  }
}

export class DisplayInfo {
  index: number;
  width: number;
  height: number;
  originX: number;
  originY: number;
  primary: boolean;

  constructor(index: number, width: number, height: number, originX: number, originY: number, primary: boolean) {
    this.index = index;
    this.width = width;
    this.height = height;
    this.originX = originX;
    this.originY = originY;
    this.primary = primary;
  }
}

export class BlockEntry {
  idx: number;
  codec: number;
  data: Uint8Array;

  constructor(idx: number, codec: number, data: Uint8Array) {
    this.idx = idx;
    this.codec = codec;
    this.data = data;
  }
}

export class VideoFrame {
  seq: number;
  flags: number;
  baseSeq: number;
  blockSize: number;
  blocksX: number;
  blocksY: number;
  entries: BlockEntry[];

  constructor(seq: number, flags: number, baseSeq: number, blockSize: number, blocksX: number, blocksY: number,
              entries: BlockEntry[]) {
    this.seq = seq;
    this.flags = flags;
    this.baseSeq = baseSeq;
    this.blockSize = blockSize;
    this.blocksX = blocksX;
    this.blocksY = blocksY;
    this.entries = entries;
  }

  isFull(): boolean {
    return (this.flags & FrameFlags.FULL) !== 0;
  }

  blockCount(): number {
    return this.blocksX * this.blocksY;
  }
}

export class VideoAu {
  tsMs: number;
  seq: number;
  codec: number;
  flags: number;
  data: Uint8Array;

  constructor(tsMs: number, seq: number, codec: number, flags: number, data: Uint8Array) {
    this.tsMs = tsMs;
    this.seq = seq;
    this.codec = codec;
    this.flags = flags;
    this.data = data;
  }
}

/** 入站消息统一用 kind 判别（ArkTS 没有 sealed class）。 */
export class IncomingKind {
  static readonly HELLO: string = 'hello';
  static readonly PROOF: string = 'proof';
  static readonly AUTH: string = 'auth';
  /** 被控端能力回应（HOST_CAPS）：只有发过 ClientCaps 才会收到。 */
  static readonly HOST_CAPS: string = 'host_caps';
  static readonly TEXT_RESULT: string = 'text_result';
  static readonly DISPLAYS: string = 'displays';
  static readonly WINDOWS: string = 'windows';
  static readonly CAPTURE_RECT: string = 'capture_rect';
  static readonly FRAME: string = 'frame';
  static readonly AU: string = 'au';
  static readonly CURSOR_POS: string = 'cursor_pos';
  static readonly CURSOR_SHAPE: string = 'cursor_shape';
  static readonly PING: string = 'ping';
  static readonly PONG: string = 'pong';
  static readonly SESSION_ENDED: string = 'session_ended';
  static readonly UNKNOWN: string = 'unknown';
}

export class Incoming {
  kind: string;
  type: number = 0;

  hello: ServerHello | null = null;
  proof: Uint8Array | null = null;
  authOk: boolean = false;
  authReason: number = 0;
  caps: Caps | null = null;
  requestId: number = 0;
  textStatus: number = TextStatus.UNCERTAIN;
  displays: DisplayInfo[] = [];
  windows: WindowInfo[] = [];
  captureRect: CaptureRectInfo | null = null;
  frame: VideoFrame | null = null;
  au: VideoAu | null = null;
  cursorX: number = 0;
  cursorY: number = 0;
  cursorVisible: boolean = false;
  cursorW: number = 0;
  cursorH: number = 0;
  tsMs: number = 0;

  constructor(kind: string, type: number) {
    this.kind = kind;
    this.type = type;
  }
}

/** 主控端 → 被控端输入事件（crates/lrc-proto/src/input.rs）。 */
export class InputEvent {
  static readonly KIND_MOUSE_MOVE: number = 0;
  static readonly KIND_MOUSE_BUTTON: number = 1;
  static readonly KIND_WHEEL: number = 2;

  kind: number;
  x: number = 0;
  y: number = 0;
  button: number = 0;
  down: boolean = false;
  dx: number = 0;
  dy: number = 0;

  constructor(kind: number) {
    this.kind = kind;
  }

  static mouseMove(x: number, y: number): InputEvent {
    const e = new InputEvent(InputEvent.KIND_MOUSE_MOVE);
    e.x = x;
    e.y = y;
    return e;
  }

  static mouseButton(button: number, down: boolean, x: number, y: number): InputEvent {
    const e = new InputEvent(InputEvent.KIND_MOUSE_BUTTON);
    e.button = button;
    e.down = down;
    e.x = x;
    e.y = y;
    return e;
  }

  static wheel(dx: number, dy: number, x: number, y: number): InputEvent {
    const e = new InputEvent(InputEvent.KIND_WHEEL);
    e.dx = dx;
    e.dy = dy;
    e.x = x;
    e.y = y;
    return e;
  }

  encode(w: ByteWriter): void {
    if (this.kind === InputEvent.KIND_MOUSE_MOVE) {
      w.u8(0);
      w.i32(this.x);
      w.i32(this.y);
    } else if (this.kind === InputEvent.KIND_MOUSE_BUTTON) {
      w.u8(1);
      w.u8(this.button);
      w.bool(this.down);
      w.i32(this.x);
      w.i32(this.y);
    } else {
      w.u8(2);
      w.i16(this.dx);
      w.i16(this.dy);
      w.i32(this.x);
      w.i32(this.y);
    }
  }
}

export class Proto {
  static readonly MAX_TEXT_BYTES: number = 16384;
  static readonly LEGACY_TEXT_LIMIT: number = 64;

  /** 解码一条 payload（首字节是消息类型）。 */
  static parse(payload: Uint8Array): Incoming {
    const r = new ByteReader(payload);
    const type = r.u8();
    if (type === MsgType.SERVER_HELLO) {
      const msg = new Incoming(IncomingKind.HELLO, type);
      msg.hello = new ServerHello(r.u16(), r.u32(), r.u32(), r.u16(), r.bytes(16));
      return msg;
    }
    if (type === MsgType.HOST_PROOF) {
      const msg = new Incoming(IncomingKind.PROOF, type);
      msg.proof = r.bytes(32);
      return msg;
    }
    if (type === MsgType.AUTH_RESULT) {
      const msg = new Incoming(IncomingKind.AUTH, type);
      msg.authOk = r.bool();
      msg.authReason = r.u8();
      return msg;
    }
    if (type === MsgType.HOST_CAPS) {
      const msg = new Incoming(IncomingKind.HOST_CAPS, type);
      msg.caps = new Caps(r.u32(), r.u16(), r.u16(), r.u8(), r.u8());
      return msg;
    }
    if (type === MsgType.TEXT_RESULT) {
      const msg = new Incoming(IncomingKind.TEXT_RESULT, type);
      msg.requestId = r.u32();
      msg.textStatus = r.u8();
      if (r.remaining() !== 0 || msg.textStatus > TextStatus.UNCERTAIN) {
        throw new ProtocolException('非法文本回执');
      }
      return msg;
    }
    if (type === MsgType.DISPLAY_LIST) {
      const msg = new Incoming(IncomingKind.DISPLAYS, type);
      const n = r.u8();
      const list: DisplayInfo[] = [];
      for (let i = 0; i < n; i++) {
        list.push(new DisplayInfo(r.u8(), r.u32(), r.u32(), r.i32(), r.i32(), r.bool()));
      }
      msg.displays = list;
      return msg;
    }
    if (type === MsgType.VIDEO_FRAME) {
      const msg = new Incoming(IncomingKind.FRAME, type);
      const seq = r.u32();
      const flags = r.u8();
      const baseSeq = r.u32();
      const blockSize = r.u16();
      const blocksX = r.u16();
      const blocksY = r.u16();
      const count = r.u16();
      const entries: BlockEntry[] = [];
      for (let i = 0; i < count; i++) {
        const idx = r.u32();
        const codec = r.u8();
        const len = r.u32();
        if (len > 1024 * 1024) {
          throw new ProtocolException('block too large: ' + len);
        }
        entries.push(new BlockEntry(idx, codec, r.bytes(len)));
      }
      msg.frame = new VideoFrame(seq, flags, baseSeq, blockSize, blocksX, blocksY, entries);
      return msg;
    }
    if (type === MsgType.WINDOW_LIST) {
      const msg = new Incoming(IncomingKind.WINDOWS, type);
      const count = r.u8();
      if (count > WindowTopic.MAX_COUNT) {
        throw new ProtocolException('窗口列表过长: ' + count);
      }
      const list: WindowInfo[] = [];
      for (let i = 0; i < count; i++) {
        const id = r.u32();
        const x = r.i32();
        const y = r.i32();
        const w = r.u32();
        const h = r.u32();
        const flags = r.u8();
        const titleLen = r.u16();
        if (titleLen > WindowTopic.MAX_TITLE_BYTES) {
          throw new ProtocolException('窗口标题过长: ' + titleLen);
        }
        list.push(new WindowInfo(id, x, y, w, h, flags, Proto.utf8(r.bytes(titleLen))));
      }
      msg.windows = list;
      return msg;
    }
    if (type === MsgType.CAPTURE_RECT) {
      const msg = new Incoming(IncomingKind.CAPTURE_RECT, type);
      msg.captureRect = new CaptureRectInfo(r.i32(), r.i32(), r.u32(), r.u32(), r.u8());
      return msg;
    }
    if (type === MsgType.VIDEO_AU) {
      const msg = new Incoming(IncomingKind.AU, type);
      const tsMs = r.u32();
      const seq = r.u32();
      const codec = r.u8();
      const flags = r.u8();
      const len = r.u32();
      msg.au = new VideoAu(tsMs, seq, codec, flags, r.bytes(len));
      return msg;
    }
    if (type === MsgType.CURSOR_POS) {
      const msg = new Incoming(IncomingKind.CURSOR_POS, type);
      msg.cursorX = r.i16();
      msg.cursorY = r.i16();
      msg.cursorVisible = r.bool();
      return msg;
    }
    if (type === MsgType.CURSOR_SHAPE) {
      const msg = new Incoming(IncomingKind.CURSOR_SHAPE, type);
      msg.cursorW = r.u16();
      msg.cursorH = r.u16();
      r.i16();
      r.i16();
      r.bytes(r.u32());
      return msg;
    }
    if (type === MsgType.PING) {
      const msg = new Incoming(IncomingKind.PING, type);
      msg.tsMs = r.u64();
      return msg;
    }
    if (type === MsgType.PONG) {
      const msg = new Incoming(IncomingKind.PONG, type);
      msg.tsMs = r.u64();
      return msg;
    }
    if (type === MsgType.SESSION_ENDED) {
      return new Incoming(IncomingKind.SESSION_ENDED, type);
    }
    return new Incoming(IncomingKind.UNKNOWN, type);
  }

  static clientHello(clientId: Uint8Array, nonceC: Uint8Array): Uint8Array {
    const w = new ByteWriter(64);
    w.u8(MsgType.CLIENT_HELLO);
    w.u16(1);
    w.bytes(clientId);
    w.bytes(nonceC);
    return w.toUint8Array();
  }

  /** SESSION_HELLO：ClientHello 字段 + 路由字节（账号会话模式）。 */
  static sessionHello(clientId: Uint8Array, nonceC: Uint8Array, route: number): Uint8Array {
    const w = new ByteWriter(64);
    w.u8(MsgType.SESSION_HELLO);
    w.u16(1);
    w.bytes(clientId);
    w.bytes(nonceC);
    w.u8(route);
    return w.toUint8Array();
  }

  /** SERVER_HELLO 的编码形式，仅用于会话证词转录（必须与对端逐字节一致）。 */
  static serverHello(hello: ServerHello): Uint8Array {
    const w = new ByteWriter(64);
    w.u8(MsgType.SERVER_HELLO);
    w.u16(hello.version);
    w.u32(hello.width);
    w.u32(hello.height);
    w.u16(hello.rotation);
    w.bytes(hello.nonceS);
    return w.toUint8Array();
  }

  static authRequest(mac: Uint8Array): Uint8Array {
    const w = new ByteWriter(64);
    w.u8(MsgType.AUTH_REQUEST);
    w.bytes(mac);
    return w.toUint8Array();
  }

  static requestFull(): Uint8Array {
    return new Uint8Array([MsgType.REQUEST_FULL]);
  }

  static videoAck(seq: number, recvBytes: number): Uint8Array {
    const w = new ByteWriter(16);
    w.u8(MsgType.VIDEO_ACK);
    w.u32(seq);
    w.u64(recvBytes);
    return w.toUint8Array();
  }

  static pong(tsMs: number): Uint8Array {
    const w = new ByteWriter(16);
    w.u8(MsgType.PONG);
    w.u64(tsMs);
    return w.toUint8Array();
  }

  static selectDisplay(index: number): Uint8Array {
    const w = new ByteWriter(4);
    w.u8(MsgType.SELECT_DISPLAY);
    w.u8(index);
    return w.toUint8Array();
  }

  /** SELECT_WINDOW(id)：0 = 整桌面，0xFFFFFFFF = 刷新列表。 */
  static selectWindow(id: number): Uint8Array {
    const w = new ByteWriter(8);
    w.u8(MsgType.SELECT_WINDOW);
    w.u32(id);
    return w.toUint8Array();
  }

  /** FRAME_RATE(fps)：目标帧率提示，对端可忽略。 */
  static frameRate(fps: number): Uint8Array {
    let f = fps;
    if (f < 1) {
      f = 1;
    }
    if (f > 120) {
      f = 120;
    }
    const w = new ByteWriter(4);
    w.u8(MsgType.FRAME_RATE);
    w.u16(f);
    return w.toUint8Array();
  }

  static input(event: InputEvent): Uint8Array {
    const w = new ByteWriter(32);
    w.u8(MsgType.INPUT_EVENT);
    event.encode(w);
    return w.toUint8Array();
  }

  static key(scancode: number, down: boolean, extended: boolean): Uint8Array {
    const w = new ByteWriter(6);
    w.u8(MsgType.INPUT_EVENT);
    w.u8(3);
    w.u16(scancode);
    w.bool(down);
    w.bool(extended);
    return w.toUint8Array();
  }

  static keyUnicode(codepoint: number, down: boolean): Uint8Array {
    const w = new ByteWriter(7);
    w.u8(MsgType.INPUT_EVENT);
    w.u8(4);
    w.u32(codepoint);
    w.bool(down);
    return w.toUint8Array();
  }

  static windowKey(requestId: number, windowId: number, scancode: number, extended: boolean, ctrl: boolean): Uint8Array {
    if (!Number.isInteger(requestId) || requestId < 1 || requestId > 0xffffffff ||
      !Number.isInteger(windowId) || windowId <= WindowTopic.DESKTOP || windowId >= WindowTopic.REFRESH ||
      !Number.isInteger(scancode) || scancode < 1 || scancode > 0x7f) {
      throw new ProtocolException('非法窗口按键');
    }
    const w = new ByteWriter(12);
    w.u8(MsgType.WINDOW_KEY);
    w.u32(requestId);
    w.u32(windowId);
    w.u16(scancode);
    w.u8((extended ? 1 : 0) | (ctrl ? 2 : 0));
    return w.toUint8Array();
  }

  static normalizeText(text: string): string {
    return text.replace(/\r\n/g, '\n');
  }

  static validText(windowId: number, raw: string, submit: boolean = false): boolean {
    return Proto.validNormalizedText(windowId, Proto.normalizeText(raw), submit);
  }

  private static validNormalizedText(windowId: number, text: string, submit: boolean): boolean {
    if (!Number.isInteger(windowId) || windowId < 0 || windowId >= WindowTopic.REFRESH ||
      (submit && windowId === WindowTopic.DESKTOP) || text.length === 0 || text.length > Proto.MAX_TEXT_BYTES) {
      return false;
    }
    for (let i = 0; i < text.length; i++) {
      const cp = text.codePointAt(i);
      if (cp === undefined || (cp >= 0xd800 && cp <= 0xdfff) || cp === 127 ||
        (cp < 32 && (submit || (cp !== 10 && cp !== 9)))) {
        return false;
      }
      if (cp > 0xffff) {
        i++;
      }
    }
    return Utf8.encode(text).length <= Proto.MAX_TEXT_BYTES;
  }

  static textCommit(requestId: number, windowId: number, raw: string, submit: boolean = false): Uint8Array {
    const text = Proto.normalizeText(raw);
    if (!Number.isInteger(requestId) || requestId < 1 || requestId > 0xffffffff ||
      !Proto.validNormalizedText(windowId, text, submit)) {
      throw new ProtocolException('非法文本请求');
    }
    const bytes = Utf8.encode(text);
    const w = new ByteWriter(14 + bytes.length);
    w.u8(MsgType.TEXT_COMMIT);
    w.u32(requestId);
    w.u32(windowId);
    w.bool(submit);
    w.u32(bytes.length);
    w.bytes(bytes);
    return w.toUint8Array();
  }

  /** 移动端主控端能力（PICO/Harmony 共用口径）。 */
  static mobileControllerCaps(maxFps: number = 60): Caps {
    return Caps.mobileController(maxFps);
  }

  static writeCaps(w: ByteWriter, caps: Caps): void {
    w.u32(caps.features);
    w.u16(caps.maxFps);
    w.u16(caps.maxBlockSize);
    w.u8(caps.codecMask);
    w.u8(caps.audioMask);
  }

  /** CLIENT_CAPS(0x08)：客户端能力声明（鉴权成功后发一次）。 */
  static clientCaps(caps: Caps): Uint8Array {
    const w = new ByteWriter(16);
    w.u8(MsgType.CLIENT_CAPS);
    Proto.writeCaps(w, caps);
    return w.toUint8Array();
  }

  /** HOST_CAPS(0x09)：被控端能力回应。 */
  static hostCaps(caps: Caps): Uint8Array {
    const w = new ByteWriter(16);
    w.u8(MsgType.HOST_CAPS);
    Proto.writeCaps(w, caps);
    return w.toUint8Array();
  }

  /** 解析 CLIENT_CAPS / HOST_CAPS 的 10 字节载荷（payload[0] 是消息类型）。 */
  static readCaps(payload: Uint8Array): Caps | null {
    if (payload.length < 11) {
      return null;
    }
    const r = new ByteReader(payload);
    r.u8();
    return new Caps(r.u32(), r.u16(), r.u16(), r.u8(), r.u8());
  }

  // ------------------------------------------------------------------
  // 被控端（服务端）方向：编码画面/握手响应，解析输入事件
  // ------------------------------------------------------------------

  /**
   * VIDEO_FRAME 编码。被控端用**整帧单块**（blocksX=blocksY=1，blockSize 取画面长边），
   * 也就是 MJPEG 流；解码头会按 min(blockSize, 视口) 裁出真实宽高，所以单块合法。
   */
  static videoFrame(seq: number, flags: number, baseSeq: number, blockSize: number,
                    blocksX: number, blocksY: number, entries: BlockEntry[]): Uint8Array {
    let capacity = 16 + 5;
    for (const e of entries) {
      capacity += 9 + e.data.length;
    }
    const w = new ByteWriter(capacity);
    w.u8(MsgType.VIDEO_FRAME);
    w.u32(seq);
    w.u8(flags);
    w.u32(baseSeq);
    w.u16(blockSize);
    w.u16(blocksX);
    w.u16(blocksY);
    w.u16(entries.length);
    for (const e of entries) {
      w.u32(e.idx);
      w.u8(e.codec);
      w.u32(e.data.length);
      w.bytes(e.data);
    }
    return w.toUint8Array();
  }

  static authResult(ok: boolean, reason: number): Uint8Array {
    const w = new ByteWriter(8);
    w.u8(MsgType.AUTH_RESULT);
    w.bool(ok);
    w.u8(reason);
    return w.toUint8Array();
  }

  static hostProofMsg(tag: Uint8Array): Uint8Array {
    const w = new ByteWriter(40);
    w.u8(MsgType.HOST_PROOF);
    w.bytes(tag);
    return w.toUint8Array();
  }

  static ping(tsMs: number): Uint8Array {
    const w = new ByteWriter(16);
    w.u8(MsgType.PING);
    w.u64(tsMs);
    return w.toUint8Array();
  }

  /** 解析客户端 → 被控端的输入事件（返回 null = 不是输入事件或非法）。 */
  static parseInput(payload: Uint8Array): InputEvent | null {
    if (payload.length < 2 || payload[0] !== MsgType.INPUT_EVENT) {
      return null;
    }
    const r = new ByteReader(payload);
    r.u8();
    const kind = r.u8();
    if (kind === InputEvent.KIND_MOUSE_MOVE) {
      return InputEvent.mouseMove(r.i32(), r.i32());
    }
    if (kind === InputEvent.KIND_MOUSE_BUTTON) {
      const button = r.u8();
      const down = r.bool();
      return InputEvent.mouseButton(button, down, r.i32(), r.i32());
    }
    if (kind === InputEvent.KIND_WHEEL) {
      const dx = r.i16();
      const dy = r.i16();
      return InputEvent.wheel(dx, dy, r.i32(), r.i32());
    }
    return null;
  }

  /** UTF-8 解码（纯实现，见 net/Utf8.ets）。 */
  static utf8(bytes: Uint8Array): string {
    return Utf8.decode(bytes);
  }

  static utf8Encode(text: string): Uint8Array {
    return Utf8.encode(text);
  }
}
