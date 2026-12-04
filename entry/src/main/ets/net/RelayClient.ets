/**
 * relay 信令 + 打洞客户端（P2P 规范 §7），逐函数对齐 D:\lrc\crates\lrc-relay
 * 与 Y:\pico-desktop 的 RelayClient.kt。
 *
 * **信令层全部小端**，与可靠 UDP（大端）相反。
 *
 * 打洞失败时（对称 NAT / 同 NAT 无 hairpin，物理上不可能成功）自动降级为
 * relay 转发：媒体包继续走同一个 UDP socket，只是外面多一层 0x10 信封。
 */
import { socket } from '@kit.NetworkKit';
import { BusinessError } from '@kit.BasicServicesKit';
import { ByteReader, ByteWriter, ProtocolException } from './Wire';
import { NetAddr } from './UdpLink';
import { LrcLog } from './LrcLog';

export class RelayErrorKind {
  static readonly ROOM_EMPTY: string = 'room_empty';
  static readonly TIMEOUT: string = 'timeout';
  static readonly PROTOCOL: string = 'protocol';
  static readonly IO: string = 'io';
}

export class RelayException extends Error {
  kind: string;

  constructor(kind: string, message: string) {
    super(message);
    this.kind = kind;
    this.name = 'RelayException';
  }
}

export class RelayType {
  static readonly REGISTER: number = 0x01;
  static readonly REGISTER_OK: number = 0x81;
  static readonly CONNECT: number = 0x02;
  static readonly CONNECT_OK: number = 0x82;
  static readonly PEER_WANTS: number = 0x83;
  static readonly ROOM_EMPTY: number = 0x84;
  static readonly KEEPALIVE: number = 0x03;
  static readonly RELAY_OUT: number = 0x10;
  static readonly RELAY_IN: number = 0x90;

  static readonly ROLE_HOST: number = 1;
  static readonly ROLE_CLIENT: number = 2;

  static readonly DEFAULT_RELAY_PORT: number = 7801;
  static readonly REGISTER_TRIES: number = 3;
  static readonly REGISTER_TIMEOUT_MS: number = 3000;
  static readonly KEEPALIVE_INTERVAL_MS: number = 1000;
  static readonly PUNCH_INTERVAL_MS: number = 50;
  static readonly PUNCH_BYTE: number = 0xff;
}

/** AddrPort 编解码：u8 版本(4/6) + u16 端口（小端） + 16 字节地址。 */
class AddrPort {
  static put(w: ByteWriter, addr: NetAddr): void {
    const octets = AddrPort.octets(addr.address);
    if (octets.length === 4) {
      w.u8(4);
      w.u16(addr.port);
      w.bytes(octets);
      w.bytes(new Uint8Array(12));
    } else {
      w.u8(6);
      w.u16(addr.port);
      w.bytes(octets);
    }
  }

  static read(r: ByteReader): NetAddr {
    const ver = r.u8();
    const port = r.u16();
    const raw = r.bytes(16);
    if (ver === 4) {
      return new NetAddr(AddrPort.text(raw.slice(0, 4)), port, 1);
    }
    if (ver === 6) {
      return new NetAddr(AddrPort.text(raw), port, 2);
    }
    throw new ProtocolException('非法 AddrPort 版本: ' + ver);
  }

  static octets(address: string): Uint8Array {
    const parts = address.split('.');
    if (parts.length === 4) {
      const out = new Uint8Array(4);
      for (let i = 0; i < 4; i++) {
        out[i] = Number.parseInt(parts[i], 10) & 0xff;
      }
      return out;
    }
    // IPv6 极简解析：按 ':' 分段展开（仅用于回填 16 字节，不参与路由）
    const out = new Uint8Array(16);
    let pos = 0;
    for (const group of address.split(':')) {
      if (group.length === 0) {
        continue;
      }
      const v = Number.parseInt(group, 16);
      if (pos + 2 <= 16) {
        out[pos] = (v >> 8) & 0xff;
        out[pos + 1] = v & 0xff;
        pos += 2;
      }
    }
    return out;
  }

  static text(octets: Uint8Array): string {
    if (octets.length === 4) {
      return octets[0] + '.' + octets[1] + '.' + octets[2] + '.' + octets[3];
    }
    const parts: string[] = [];
    for (let i = 0; i + 1 < octets.length; i += 2) {
      parts.push(((octets[i] << 8) | octets[i + 1]).toString(16));
    }
    return parts.join(':');
  }
}

export class RelayMsg {
  type: number;
  room: number = 0;
  tag: number = 0;
  role: number = 0;
  addr: NetAddr | null = null;
  payload: Uint8Array = new Uint8Array(0);

  constructor(type: number) {
    this.type = type;
  }

  encode(): Uint8Array {
    const w = new ByteWriter(64);
    w.u8(this.type);
    if (this.type === RelayType.REGISTER) {
      w.u32(this.room);
      w.u8(this.role);
    } else if (this.type === RelayType.REGISTER_OK) {
      w.u32(this.room);
      w.u32(this.tag);
    } else if (this.type === RelayType.CONNECT) {
      w.u32(this.room);
    } else if (this.type === RelayType.CONNECT_OK) {
      w.u32(this.room);
      w.u32(this.tag);
      AddrPort.put(w, this.addr as NetAddr);
    } else if (this.type === RelayType.PEER_WANTS) {
      w.u32(this.room);
      AddrPort.put(w, this.addr as NetAddr);
    } else if (this.type === RelayType.ROOM_EMPTY) {
      w.u32(this.room);
    } else if (this.type === RelayType.KEEPALIVE) {
      w.u32(this.room);
      w.u32(this.tag);
    } else if (this.type === RelayType.RELAY_OUT) {
      w.u32(this.tag);
      w.bytes(this.payload);
    } else if (this.type === RelayType.RELAY_IN) {
      w.u32(this.tag);
      w.bytes(this.payload);
    }
    return w.toUint8Array();
  }

  static decode(buf: Uint8Array): RelayMsg {
    const r = new ByteReader(buf);
    const type = r.u8();
    const msg = new RelayMsg(type);
    if (type === RelayType.REGISTER) {
      msg.room = r.u32();
      msg.role = r.u8();
    } else if (type === RelayType.REGISTER_OK) {
      msg.room = r.u32();
      msg.tag = r.u32();
    } else if (type === RelayType.CONNECT) {
      msg.room = r.u32();
    } else if (type === RelayType.CONNECT_OK) {
      msg.room = r.u32();
      msg.tag = r.u32();
      msg.addr = AddrPort.read(r);
    } else if (type === RelayType.PEER_WANTS) {
      msg.room = r.u32();
      msg.addr = AddrPort.read(r);
    } else if (type === RelayType.ROOM_EMPTY) {
      msg.room = r.u32();
    } else if (type === RelayType.KEEPALIVE) {
      msg.room = r.u32();
      msg.tag = r.u32();
    } else if (type === RelayType.RELAY_OUT || type === RelayType.RELAY_IN) {
      msg.tag = r.u32();
      msg.payload = r.bytes(r.remaining());
    } else {
      throw new ProtocolException('未知信令类型 0x' + type.toString(16));
    }
    return msg;
  }
}

export class Packet {
  data: Uint8Array;
  from: NetAddr;

  constructor(data: Uint8Array, from: NetAddr) {
    this.data = data;
    this.from = from;
  }
}

/**
 * 非阻塞 UDP 会话：信令/打洞阶段收发小包，完成后把 socket 交给 UdpLink。
 * ArkTS 没有 select，这里用「收包回调 + Promise 等待」模拟 next(timeout)。
 */
export class UdpSession {
  udp: socket.UDPSocket;
  private queue: Packet[] = [];
  private waiter: ((p: Packet | null) => void) | null = null;
  private timerId: number = -1;
  private closed: boolean = false;

  private constructor(udp: socket.UDPSocket) {
    this.udp = udp;
  }

  static async open(): Promise<UdpSession> {
    const udp = socket.constructUDPSocketInstance();
    const sess = new UdpSession(udp);
    const bindOpts: socket.NetAddress = {
      address: '0.0.0.0',
      port: 0,
      family: 1
    };
    await udp.bind(bindOpts);
    udp.on('message', (info: socket.SocketMessageInfo) => {
      if (sess.closed) {
        return;
      }
      const from = new NetAddr(info.remoteInfo.address,
        Number(info.remoteInfo.port ?? 0), Number(info.remoteInfo.family ?? 1));
      sess.push(new Packet(new Uint8Array(info.message), from));
    });
    udp.on('error', (err: BusinessError) => {
      // 信令阶段错误由上层超时处理
    });
    return sess;
  }

  private push(pkt: Packet): void {
    const waiter = this.waiter;
    if (waiter !== null) {
      this.waiter = null;
      if (this.timerId >= 0) {
        clearTimeout(this.timerId);
        this.timerId = -1;
      }
      waiter(pkt);
      return;
    }
    this.queue.push(pkt);
  }

  send(to: NetAddr, data: Uint8Array): void {
    const opts: socket.UDPSendOptions = {
      data: data.buffer as ArrayBuffer,
      address: to.toSocketAddress()
    };
    this.udp.send(opts).then(() => {
    }).catch((err: BusinessError) => {
      throw new RelayException(RelayErrorKind.IO, '信令发送失败: ' + err.message);
    });
  }

  /** 取下一包（最多等 timeoutMs）；超时返回 null。 */
  next(timeoutMs: number): Promise<Packet | null> {
    if (this.queue.length > 0) {
      const pkt = this.queue.shift();
      return Promise.resolve(pkt === undefined ? null : pkt);
    }
    return new Promise<Packet | null>((resolve) => {
      this.waiter = resolve;
      this.timerId = setTimeout(() => {
        this.waiter = null;
        this.timerId = -1;
        resolve(null);
      }, Math.max(1, timeoutMs));
    });
  }

  /** 交出 socket：摘掉本会话的回调，socket 保持绑定状态。 */
  detach(): socket.UDPSocket {
    this.closed = true;
    try {
      this.udp.off('message');
      this.udp.off('error');
    } catch (e) {
      // ignore
    }
    return this.udp;
  }

  closeQuietly(): void {
    this.closed = true;
    if (this.timerId >= 0) {
      clearTimeout(this.timerId);
      this.timerId = -1;
    }
    try {
      this.udp.off('message');
      this.udp.off('error');
    } catch (e) {
      // ignore
    }
    this.udp.close().catch((err: BusinessError) => {
      // ignore
    });
  }
}

/** 打洞/信令完成后的产物。viaRelay=true 表示媒体经 relay 转发。 */
export class Established {
  udp: socket.UDPSocket;
  peer: NetAddr;
  viaRelay: boolean;

  constructor(udp: socket.UDPSocket, peer: NetAddr, viaRelay: boolean) {
    this.udp = udp;
    this.peer = peer;
    this.viaRelay = viaRelay;
  }
}

export class RelayClient {
  /** 建链：CONNECT 拿对端地址 → 双向 0xFF 打洞 → 失败则降级 relay 转发。 */
  static async connectOrRelay(relay: NetAddr, room: number, punchTimeoutMs: number,
                              tries: number = RelayType.REGISTER_TRIES,
                              perTryTimeoutMs: number = RelayType.REGISTER_TIMEOUT_MS): Promise<Established> {
    const sess = await UdpSession.open();
    try {
      let tag = 0;
      let host: NetAddr | null = null;
      let attempt = 0;
      while (attempt < tries && host === null) {
        attempt += 1;
        const connect = new RelayMsg(RelayType.CONNECT);
        connect.room = room;
        sess.send(relay, connect.encode());
        LrcLog.i('relay: CONNECT room=' + room + ' → ' + relay.key() + ' (try ' + attempt + ')');
        const until = Date.now() + perTryTimeoutMs;
        while (Date.now() < until) {
          const remain = Math.max(1, until - Date.now());
          const pkt = await sess.next(remain);
          if (pkt === null) {
            break;
          }
          let msg: RelayMsg | null = null;
          try {
            msg = RelayMsg.decode(pkt.data);
          } catch (e) {
            msg = null;
          }
          if (msg === null) {
            continue;
          }
          if (msg.type === RelayType.CONNECT_OK) {
            if (msg.room === room) {
              tag = msg.tag;
              host = msg.addr;
            }
          } else if (msg.type === RelayType.ROOM_EMPTY) {
            if (msg.room === room) {
              throw new RelayException(RelayErrorKind.ROOM_EMPTY, 'relay 房间 ' + room + ' 无人注册');
            }
          }
          if (host !== null) {
            break;
          }
        }
      }
      if (host === null) {
        LrcLog.e('relay: CONNECT 超时，未收到 CONNECT_OK');
        throw new RelayException(RelayErrorKind.TIMEOUT,
          'CONNECT room=' + room + ' 超时（relay ' + relay.key() + ' 没响应）');
      }
      // 打洞：双方同时向对端公网地址发 0xFF，收到对端包即直连成功
      LrcLog.i('relay: CONNECT_OK host=' + host.key() + ' tag=' + tag);
      const punched = punchTimeoutMs > 0 && (await RelayClient.punch(sess, host, punchTimeoutMs));
      LrcLog.i('relay: punch=' + punched);
      if (!punched) {
        return new Established(sess.detach(), host, true);
      }
      return new Established(sess.detach(), host, false);
    } catch (e) {
      sess.closeQuietly();
      throw e as Error;
    }
  }

  /** 双方同时向 peer 发 0xFF 探测包；收到来自该地址的任意包即直连成功（规范 §7.4）。 */
  static async punch(sess: UdpSession, peer: NetAddr, timeoutMs: number): Promise<boolean> {
    const deadline = Date.now() + timeoutMs;
    let nextSend = 0;
    while (Date.now() < deadline) {
      const now = Date.now();
      if (now >= nextSend) {
        sess.send(peer, new Uint8Array([RelayType.PUNCH_BYTE]));
        nextSend = now + RelayType.PUNCH_INTERVAL_MS;
      }
      const wait = Math.max(1, Math.min(nextSend, deadline) - Date.now());
      const pkt = await sess.next(wait);
      if (pkt === null) {
        continue;
      }
      if (pkt.from.key() === peer.key()) {
        return true;
      }
    }
    return false;
  }
}
