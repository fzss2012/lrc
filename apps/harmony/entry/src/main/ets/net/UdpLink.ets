/**
 * 可靠有序 UDP 传输（P2P 传输层规范 §5/§6），逐函数对齐 D:\lrc\crates\lrc-udp
 * 与 Y:\pico-desktop 的 UdpLink.kt。
 *
 * ArkTS 侧的线程模型与 Kotlin 不同：没有「一条 udp-driver 线程 + 阻塞 select」，
 * 改成「socket 的 message 回调喂包 + 一个 10ms 的 drive 定时器驱动重传/保活」，
 * 全部跑在同一个事件循环上。行为（分片、ACK/NACK、RTO、死链）保持一致：
 *   - 一个 UDP 数据报 = 一个分片；完整消息重组后回调 onMessage
 *   - 读侧没有任何阻塞，网络协程被回调驱动
 *
 * relay 模式下所有包发给 relay 并加 0x10 信封，入站剥 0x90 信封。
 */
import { socket } from '@kit.NetworkKit';
import { BusinessError } from '@kit.BasicServicesKit';
import { UdpConst, UdpWire } from './UdpWire';
import { RelayEnvelope } from './RelayEnvelope';

export class LinkDeadException extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'LinkDeadException';
  }
}

export class LinkException extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'LinkException';
  }
}

export class Path {
  static readonly DIRECT_UDP: string = 'direct_udp';
  static readonly RELAY_UDP: string = 'relay_udp';

  static wireName(relay: boolean): string {
    return relay ? Path.RELAY_UDP : Path.DIRECT_UDP;
  }
}

export class LinkStats {
  rttMs: number = 0;
  lossPermille: number = 0;
  retransmits: number = 0;
  inflight: number = 0;
  pending: number = 0;
  amplification: number = 0;
}

export class NetAddr {
  address: string;
  port: number;
  family: number;

  constructor(address: string, port: number, family: number) {
    this.address = address;
    this.port = port;
    this.family = family;
  }

  static parse(text: string): NetAddr | null {
    const raw = text.trim();
    if (raw.length === 0) {
      return null;
    }
    const idx = raw.lastIndexOf(':');
    if (idx <= 0) {
      return null;
    }
    const host = raw.substring(0, idx);
    const port = Number.parseInt(raw.substring(idx + 1), 10);
    if (Number.isNaN(port) || port < 1 || port > 65535) {
      return null;
    }
    return new NetAddr(host, port, host.indexOf(':') >= 0 ? 2 : 1);
  }

  toSocketAddress(): socket.NetAddress {
    const out: socket.NetAddress = {
      address: this.address,
      port: this.port,
      family: this.family
    };
    return out;
  }

  key(): string {
    return this.address + ':' + this.port;
  }
}

class SendMsg {
  seq: number;
  frags: Uint8Array[];
  acked: boolean[];
  firstSent: number;
  lastSent: number;
  rto: number;
  retries: number = 0;
  resendCursor: number = 0;
  timely: boolean;
  wireBytes: number;

  constructor(seq: number, frags: Uint8Array[], acked: boolean[], now: number, rto: number,
              timely: boolean, wireBytes: number) {
    this.seq = seq;
    this.frags = frags;
    this.acked = acked;
    this.firstSent = now;
    this.lastSent = now;
    this.rto = rto;
    this.timely = timely;
    this.wireBytes = wireBytes;
  }
}

class RecvMsg {
  total: number;
  frags: (Uint8Array | null)[];
  notified: boolean[];
  got: number = 0;
  lastSeen: number;
  maxFrag: number = 0;
  firstSeen: number;

  constructor(total: number, now: number) {
    this.total = total;
    this.frags = new Array<Uint8Array | null>(total).fill(null);
    this.notified = new Array<boolean>(total).fill(false);
    this.lastSeen = now;
    this.firstSeen = now;
  }

  complete(): boolean {
    return this.got === this.total;
  }

  /**
   * 缺片下标（最多 MAX_NACK 个）。只报「已见到的最高分片」之前的缺口；
   * 尾缺口只有整条消息停滞 NACK_STALE 后才算真丢。
   */
  missing(now: number): number[] {
    const out: number[] = [];
    let i = 0;
    while (i < this.maxFrag && i < this.total) {
      if (this.frags[i] === null) {
        out.push(i);
      }
      if (out.length >= UdpConst.MAX_NACK) {
        return out;
      }
      i++;
    }
    if (out.length < UdpConst.MAX_NACK && now - this.lastSeen >= UdpConst.NACK_STALE_MS) {
      let j = this.maxFrag;
      while (j < this.total && out.length < UdpConst.MAX_NACK) {
        if (this.frags[j] === null) {
          out.push(j);
        }
        j++;
      }
    }
    return out;
  }
}

export class UdpLink {
  readonly path: string;

  private udp: socket.UDPSocket;
  private peer: NetAddr;
  private relay: NetAddr | null;
  private deadAfterMs: number;

  private connId: number = 0;
  private timerId: number = -1;

  // ---- 发送侧 ----
  private nextSeq: number = 0;
  private unacked: Map<number, SendMsg> = new Map<number, SendMsg>();
  private backlog: SendMsg[] = [];
  private inflightBytes: number = 0;
  private outQueue: Uint8Array[] = [];
  private sending: boolean = false;
  private sentFrags: number = 0;
  private retransmits: number = 0;

  // ---- 接收侧 ----
  private expectSeq: number = 0;
  private recvMsgs: Map<number, RecvMsg> = new Map<number, RecvMsg>();
  private ready: Uint8Array[] = [];
  private recvFrags: number = 0;
  private nackMissing: number = 0;
  private sentBytes: number = 0;
  private dataBytes: number = 0;
  private pendingSends: number = 0;
  private rtoRetrans: number = 0;
  private nackRetrans: number = 0;
  private acksSent: number = 0;
  private nacksSent: number = 0;
  private rttvarMs: number = 0;
  private srttMs: number = 0;

  // ---- 时间 / 保活 ----
  private lastSendAny: number = Date.now();
  private lastRecvAny: number = Date.now();
  private lastAckAt: number = -1;
  private nackTimes: Map<number, number> = new Map<number, number>();
  private nackCursor: number = 0;
  private pingNonce: number = 0;
  private lastPingAt: number = Date.now();
  private pingSentAt: number = -1;
  private queueDropped: number = 0;

  private dead: boolean = false;
  private closed: boolean = false;

  /** 完整消息回调（会话层消费）。 */
  onMessage: ((payload: Uint8Array) => void) | null = null;
  /** 死链回调。 */
  onDead: (() => void) | null = null;

  constructor(udp: socket.UDPSocket, peer: NetAddr, relay: NetAddr | null, deadAfterMs: number = UdpConst.DEAD_AFTER_MS) {
    this.udp = udp;
    this.peer = peer;
    this.relay = relay;
    this.deadAfterMs = deadAfterMs;
    this.path = Path.wireName(relay !== null);
    let seed = Date.now() ^ (peer.port << 8);
    seed = (seed ^ (seed >>> 16)) >>> 0;
    this.connId = seed | 0;
  }

  /** 挂上收包回调并启动驱动定时器。 */
  start(): void {
    this.udp.on('message', (info: socket.SocketMessageInfo) => {
      if (this.closed) {
        return;
      }
      const raw = new Uint8Array(info.message);
      const inner = this.relay !== null ? (RelayEnvelope.unwrap(raw) ?? raw) : raw;
      this.handlePacket(inner);
    });
    this.udp.on('error', (err: BusinessError) => {
      if (this.closed) {
        return;
      }
      this.dead = true;
      this.notifyDead();
    });
    this.timerId = setInterval(() => {
      if (this.closed) {
        return;
      }
      this.drive();
    }, 10);
  }

  // ------------------------------------------------------------------
  // 对外接口
  // ------------------------------------------------------------------

  sendMessage(payload: Uint8Array): void {
    if (payload.length === 0) {
      throw new LinkException('udp: 不允许发送空消息');
    }
    if (payload.length > UdpConst.MAX_MESSAGE) {
      throw new LinkException('udp: 消息 ' + payload.length + ' 字节超过上限 ' + UdpConst.MAX_MESSAGE);
    }
    const fcnt = UdpWire.fragCount(payload.length);
    if (fcnt > UdpConst.MAX_FRAGS) {
      throw new LinkException('udp: 需要 ' + fcnt + ' 个分片，超过上限 ' + UdpConst.MAX_FRAGS);
    }
    if (this.closed) {
      return;
    }
    this.dataBytes += payload.length;
    const seq = this.nextSeq;
    this.nextSeq = (this.nextSeq + 1) | 0;
    const frags: Uint8Array[] = [];
    let off = 0;
    for (let i = 0; i < fcnt; i++) {
      const len = Math.min(UdpConst.MTU_PAYLOAD, payload.length - off);
      frags.push(UdpWire.dataFragment(this.connId, seq, i, fcnt, payload, off, len));
      off += len;
    }
    let wire = 0;
    for (const f of frags) {
      wire += f.length;
    }
    const timely = this.outQueue.length === 0 && this.backlog.length === 0 && this.unacked.size === 0;
    this.backlog.push(new SendMsg(seq, frags, new Array<boolean>(fcnt).fill(false), Date.now(),
      this.rtoFor(), timely, wire));
    this.pumpBacklog();
    this.drive();
  }

  stats(): LinkStats {
    const s = new LinkStats();
    const expected = this.recvFrags + this.nackMissing;
    s.lossPermille = expected === 0 ? 0 : Math.min(1000, Math.floor((this.nackMissing * 1000) / expected));
    s.rttMs = this.srttMs;
    s.retransmits = this.retransmits;
    s.inflight = this.unacked.size;
    s.pending = this.recvMsgs.size;
    s.amplification = this.dataBytes === 0 ? 0 : this.sentBytes / this.dataBytes;
    return s;
  }

  isDead(): boolean {
    return this.dead;
  }

  close(): void {
    if (this.closed) {
      return;
    }
    this.closed = true;
    if (this.timerId >= 0) {
      clearInterval(this.timerId);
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

  // ------------------------------------------------------------------
  // 驱动
  // ------------------------------------------------------------------

  private drive(): void {
    if (this.closed) {
      return;
    }
    this.pumpBacklog();
    const now = Date.now();
    // 保活：每 1s 发一次 PING（不发数据也不会掉线）
    if (now - this.lastPingAt >= UdpConst.PING_IDLE_MS) {
      this.lastPingAt = now;
      this.pingNonce = (this.pingNonce + 1) | 0;
      this.pingSentAt = now;
      this.sendControl(UdpConst.TYPE_PING, this.pingNonce);
    }

    if (this.outQueue.length > 0) {
      if (now - this.lastRecvAny > this.deadAfterMs) {
        this.dead = true;
        this.notifyDead();
      }
      this.flush();
      return;
    }

    let budget = UdpConst.DRIVE_BATCH;
    const due: number[] = [];
    this.unacked.forEach((msg: SendMsg, seq: number) => {
      if (budget === 0) {
        return;
      }
      if (now - msg.lastSent >= msg.rto) {
        due.push(seq);
        budget -= 1;
      }
    });
    const resend: Uint8Array[] = [];
    for (const seq of due) {
      const msg = this.unacked.get(seq);
      if (msg === undefined) {
        continue;
      }
      const total = msg.frags.length;
      const start = total === 0 ? 0 : msg.resendCursor % total;
      let added = 0;
      for (let off = 0; off < total; off++) {
        const i = (start + off) % total;
        if (!msg.acked[i]) {
          resend.push(msg.frags[i]);
          added += 1;
          if (added >= UdpConst.RTO_BURST) {
            break;
          }
        }
      }
      if (added === 0) {
        continue;
      }
      msg.resendCursor = total === 0 ? 0 : (start + added) % total;
      msg.lastSent = now;
      msg.rto = Math.min(msg.rto * 2, UdpConst.MAX_RTO_MS);
      msg.retries += 1;
    }
    if (resend.length > 0) {
      this.retransmits += resend.length;
      this.rtoRetrans += resend.length;
      for (const d of resend) {
        this.emit(d);
      }
    }

    if (now - this.lastRecvAny > this.deadAfterMs) {
      this.dead = true;
      this.notifyDead();
    }
    this.pruneFullyAcked();

    if (this.recvMsgs.size > 0) {
      this.sendAck(false);
    }
    // 队列里还有数据就多刷几轮：被控端推流要靠这个把整帧分片送出去
    for (let round = 0; round < 8 && this.outQueue.length > 0; round++) {
      this.flush();
    }
  }

  private notifyDead(): void {
    if (this.onDead !== null) {
      this.onDead();
    }
  }

  // ------------------------------------------------------------------
  // 收包
  // ------------------------------------------------------------------

  private handlePacket(packet: Uint8Array): void {
    if (packet.length < UdpConst.CTRL_LEN) {
      return;
    }
    const now = Date.now();
    this.lastRecvAny = now;
    const type = packet[0];
    if (type === UdpConst.TYPE_DATA) {
      this.onData(packet, now);
    } else if (type === UdpConst.TYPE_ACK) {
      this.onAck(packet, now);
    } else if (type === UdpConst.TYPE_PING) {
      this.sendControl(UdpConst.TYPE_PONG, UdpWire.readU32(packet, 5));
    } else if (type === UdpConst.TYPE_PONG) {
      const nonce = UdpWire.readU32(packet, 5);
      if (nonce === (this.pingNonce >>> 0) && this.pingSentAt >= 0) {
        this.updateRtt(now - this.pingSentAt);
        this.pingSentAt = -1;
      }
    }
  }

  private onData(p: Uint8Array, now: number): void {
    if (p.length < UdpConst.DATA_HDR) {
      return;
    }
    const seq = UdpWire.readU32(p, 5);
    const frag = UdpWire.readU16(p, 9);
    const fcnt = UdpWire.readU16(p, 11);
    const len = UdpWire.readU16(p, 13);
    if (fcnt === 0 || fcnt > UdpConst.MAX_FRAGS || frag >= fcnt || p.length < UdpConst.DATA_HDR + len) {
      return;
    }
    let isNew = false;
    if (!UdpWire.seqLt(seq, this.expectSeq)) {
      let entry = this.recvMsgs.get(seq);
      if (entry === undefined) {
        entry = new RecvMsg(fcnt, now);
        this.recvMsgs.set(seq, entry);
      }
      if (frag + 1 > entry.maxFrag) {
        entry.maxFrag = frag + 1;
      }
      if (entry.total === fcnt && entry.frags[frag] === null) {
        entry.frags[frag] = p.slice(UdpConst.DATA_HDR, UdpConst.DATA_HDR + len);
        entry.got += 1;
        entry.lastSeen = now;
        isNew = true;
      }
    }
    if (isNew) {
      this.recvFrags += 1;
    }
    const before = this.expectSeq;
    this.deliverReady();
    this.sendAck(this.expectSeq !== before);
  }

  /** 按 seq 顺序把完整消息搬进 ready 队列。 */
  private deliverReady(): void {
    while (true) {
      const msg = this.recvMsgs.get(this.expectSeq);
      if (msg === undefined || !msg.complete()) {
        return;
      }
      this.recvMsgs.delete(this.expectSeq);
      let total = 0;
      for (const f of msg.frags) {
        total += f === null ? 0 : f.length;
      }
      const assembled = new Uint8Array(total);
      let off = 0;
      for (const part of msg.frags) {
        if (part === null) {
          continue;
        }
        assembled.set(part, off);
        off += part.length;
      }
      this.ready.push(assembled);
      this.nackTimes.delete(this.expectSeq);
      this.expectSeq = (this.expectSeq + 1) | 0;
    }
  }

  /** 把 ready 里的完整消息交给会话层。 */
  private drainReady(): void {
    while (this.ready.length > 0) {
      const msg = this.ready.shift();
      if (msg === undefined) {
        return;
      }
      if (this.onMessage !== null) {
        this.onMessage(msg);
      }
    }
  }

  // ------------------------------------------------------------------
  // ACK / NACK
  // ------------------------------------------------------------------

  private nackInterval(): number {
    return this.srttMs > 0 ? Math.max(this.srttMs, UdpConst.NACK_INTERVAL_MIN_MS) : UdpConst.NACK_INTERVAL_MIN_MS;
  }

  private nackReady(msg: RecvMsg, now: number): boolean {
    const delay = this.srttMs > 0 ? Math.max(this.srttMs * 1.5, 8) : 100;
    return now - msg.firstSeen >= delay;
  }

  private sendAck(force: boolean): void {
    let bits = 0;
    for (let i = 0; i < 32; i++) {
      const want = (this.expectSeq + 1 + i) | 0;
      const m = this.recvMsgs.get(want);
      if (m !== undefined && m.complete()) {
        bits = (bits | (1 << (31 - i))) | 0;
      }
    }
    const now = Date.now();
    const nackSeq = this.expectSeq;
    let missing: number[] = [];
    const head = this.recvMsgs.get(nackSeq);
    if (head !== undefined && this.nackReady(head, now)) {
      missing = head.missing(now);
    }
    if (missing.length > 0) {
      const interval = this.nackInterval();
      const last = this.nackTimes.get(nackSeq);
      const due = last === undefined || now - last >= interval;
      if (due) {
        this.nackTimes.set(nackSeq, now);
        this.nackMissing += this.markNotified(nackSeq, missing);
      } else {
        missing = [];
      }
    }

    const ackInterval = this.srttMs > 0 ?
      Math.max(this.srttMs / 8, UdpConst.ACK_INTERVAL_MIN_MS) : UdpConst.ACK_INTERVAL_MIN_MS;
    const ackDue = this.lastAckAt < 0 || now - this.lastAckAt >= ackInterval;
    if (!force && !ackDue && missing.length === 0) {
      return;
    }
    this.lastAckAt = now;

    this.acksSent += 1;
    this.nacksSent += missing.length;
    this.emitInner(UdpWire.ackPacket(this.connId, this.expectSeq, bits, this.recvMsgs.size, nackSeq, missing));

    // 顺便把其它乱序消息的缺口也告诉对端（轮转几条），否则它们只能等 RTO 全量重传
    const keys: number[] = [];
    this.recvMsgs.forEach((m: RecvMsg, seq: number) => {
      if (seq !== nackSeq && !m.complete()) {
        keys.push(seq);
      }
    });
    keys.sort((a: number, b: number) => a - b);
    if (keys.length === 0) {
      return;
    }
    const take = Math.min(keys.length, UdpConst.EXTRA_NACK);
    const start = this.nackCursor % keys.length;
    const extras: number[] = [];
    const extrasMissing: number[][] = [];
    for (let off = 0; off < take; off++) {
      const seq = keys[(start + off) % keys.length];
      const interval = this.nackInterval();
      const last = this.nackTimes.get(seq);
      const due = last === undefined || now - last >= interval;
      if (!due) {
        continue;
      }
      const m = this.recvMsgs.get(seq);
      if (m === undefined || !this.nackReady(m, now)) {
        continue;
      }
      const miss = m.missing(now);
      if (miss.length > 0) {
        this.nackTimes.set(seq, now);
        this.nackMissing += this.markNotified(seq, miss);
        this.acksSent += 1;
        this.nacksSent += miss.length;
        extras.push(seq);
        extrasMissing.push(miss);
      }
    }
    this.nackCursor += Math.max(take, 1);
    for (let i = 0; i < extras.length; i++) {
      this.emitInner(UdpWire.ackPacket(this.connId, this.expectSeq, bits, this.recvMsgs.size,
        extras[i], extrasMissing[i]));
    }
  }

  private markNotified(seq: number, missing: number[]): number {
    const m = this.recvMsgs.get(seq);
    if (m === undefined) {
      return 0;
    }
    let newly = 0;
    for (const f of missing) {
      if (f >= 0 && f < m.notified.length && !m.notified[f]) {
        m.notified[f] = true;
        newly += 1;
      }
    }
    return newly;
  }

  private onAck(p: Uint8Array, now: number): void {
    if (p.length < UdpConst.ACK_HDR) {
      return;
    }
    const ack = UdpWire.readU32(p, 5);
    const bits = UdpWire.readU32(p, 9);
    const nackSeq = UdpWire.readU32(p, 15);
    const nackCnt = p[19];

    const done: number[] = [];
    this.unacked.forEach((msg: SendMsg, seq: number) => {
      if (UdpWire.seqLt(seq, ack)) {
        done.push(seq);
      } else if (seq !== ack && UdpWire.seqLt(seq, (ack + 32) | 0)) {
        const i = (seq - ack - 1) & 0x1f;
        if (((bits >>> (31 - i)) & 1) === 1) {
          done.push(seq);
        }
      }
    });
    for (const seq of done) {
      const msg = this.unacked.get(seq);
      if (msg === undefined) {
        continue;
      }
      this.unacked.delete(seq);
      this.inflightBytes -= msg.wireBytes;
      if (msg.retries === 0 && msg.timely && msg.frags.length === 1) {
        this.updateRtt(now - msg.firstSent);
      }
    }

    this.pruneFullyAcked();

    if (nackCnt > 0 && p.length >= UdpConst.ACK_HDR + nackCnt * 2) {
      const msg = this.unacked.get(nackSeq);
      if (msg !== undefined) {
        const resend: Uint8Array[] = [];
        for (let i = 0; i < nackCnt; i++) {
          const f = UdpWire.readU16(p, UdpConst.ACK_HDR + i * 2);
          if (f < msg.frags.length && !msg.acked[f]) {
            resend.push(msg.frags[f]);
          }
        }
        if (resend.length > 0) {
          msg.lastSent = now;
          this.retransmits += resend.length;
          this.nackRetrans += resend.length;
          for (const d of resend) {
            this.emit(d);
          }
        }
      }
    }
  }

  // ------------------------------------------------------------------
  // 发送窗口 / 重传 / 保活
  // ------------------------------------------------------------------

  private pumpBacklog(): void {
    while (true) {
      if (this.backlog.length === 0) {
        return;
      }
      const front = this.backlog[0];
      if (this.unacked.size > 0 && (this.unacked.size >= UdpConst.MAX_INFLIGHT_MSGS ||
        this.inflightBytes + front.wireBytes > UdpConst.MAX_INFLIGHT_BYTES)) {
        return;
      }
      this.backlog.shift();
      const sentAt = Date.now();
      front.firstSent = sentAt;
      front.lastSent = sentAt;
      front.rto = this.rtoFor();
      front.timely = this.outQueue.length === 0;
      this.inflightBytes += front.wireBytes;
      this.sentFrags += front.frags.length;
      for (const d of front.frags) {
        if (this.outQueue.length >= UdpConst.OUT_QUEUE_MAX) {
          this.outQueue.shift();
          this.queueDropped += 1;
        }
        this.outQueue.push(d);
      }
      this.unacked.set(front.seq, front);
    }
  }

  private pruneFullyAcked(): void {
    const done: number[] = [];
    this.unacked.forEach((m: SendMsg, seq: number) => {
      let all = true;
      for (const a of m.acked) {
        if (!a) {
          all = false;
          break;
        }
      }
      if (all) {
        done.push(seq);
      }
    });
    for (const seq of done) {
      const msg = this.unacked.get(seq);
      if (msg === undefined) {
        continue;
      }
      this.unacked.delete(seq);
      this.inflightBytes -= msg.wireBytes;
    }
  }

  /** 尽力把 outQueue 刷出去；socket.send 是异步的，这里不等（UDP 丢了靠重传）。 */
  private flush(): void {
    NackMark: {
      // 有未完成的重组消息时也要让调用方继续跑 ACK 节奏，这里只负责发送
      break NackMark;
    }
    const addr = this.relay !== null ? this.relay : this.peer;
    let sent = 0;
    while (this.outQueue.length > 0 && sent < UdpConst.FLUSH_BURST &&
      this.pendingSends < UdpConst.MAX_PENDING_SENDS) {
      const front = this.outQueue.shift();
      if (front === undefined) {
        return;
      }
      sent += 1;
      const datagram = this.relay !== null ? RelayEnvelope.wrap(front) : front;
      this.sendDatagram(addr, datagram);
      this.sentBytes += front.length;
      this.lastSendAny = Date.now();
    }
    this.drainReady();
  }

  private sendDatagram(addr: NetAddr, data: Uint8Array): void {
    const opts: socket.UDPSendOptions = {
      data: data.buffer as ArrayBuffer,
      address: addr.toSocketAddress()
    };
    // 注意：data 必须是恰好覆盖 Uint8Array 的 ArrayBuffer；slice 出来的都是独立缓冲
    this.pendingSends += 1;
    this.udp.send(opts).then(() => {
      this.pendingSends -= 1;
    }).catch((err: BusinessError) => {
      // 非致命（例如 ICMP 端口不可达回灌）：丢掉这一包，交给重传
      this.pendingSends -= 1;
    });
  }

  /** 入队一个已组好的数据报并尽力刷出去。 */
  private emit(datagram: Uint8Array): void {
    if (this.outQueue.length >= UdpConst.OUT_QUEUE_MAX) {
      this.outQueue.shift();
      this.queueDropped += 1;
    }
    this.outQueue.push(datagram);
    this.flush();
  }

  private emitInner(inner: Uint8Array): void {
    this.emit(inner);
  }

  private sendControl(kind: number, nonce: number): void {
    this.emitInner(UdpWire.controlPacket(kind, this.connId, nonce));
  }

  private updateRtt(rtt: number): void {
    if (this.srttMs <= 0) {
      this.srttMs = rtt;
      return;
    }
    const diff = Math.abs(this.srttMs - rtt);
    this.rttvarMs = this.rttvarMs <= 0 ? diff : this.rttvarMs * 0.75 + diff * 0.25;
    this.srttMs = this.srttMs * 0.875 + rtt * 0.125;
  }

  private rtoFor(): number {
    if (this.srttMs <= 0) {
      return UdpConst.MIN_RTO_MS;
    }
    const jitter = Math.max(this.rttvarMs * 4, 20);
    const ms = this.srttMs * 2 + jitter;
    if (!Number.isFinite(ms) || ms <= 0) {
      return UdpConst.MIN_RTO_MS;
    }
    return Math.min(Math.max(Math.round(ms), UdpConst.MIN_RTO_MS), UdpConst.MAX_RTO_MS);
  }

  /** 诊断快照。 */
  debugCounters(): string {
    return 'sent=' + this.sentFrags + ' recv=' + this.recvFrags + ' retr=' + this.retransmits +
      ' rto=' + this.rtoRetrans + ' nackRetr=' + this.nackRetrans + ' acks=' + this.acksSent +
      ' nacks=' + this.nacksSent + ' qdrop=' + this.queueDropped + ' outq=' + this.outQueue.length +
      ' backlog=' + this.backlog.length + ' unacked=' + this.unacked.size +
      ' recvPending=' + this.recvMsgs.size + ' expect=' + this.expectSeq + ' srtt=' + this.srttMs +
      ' dead=' + this.dead + ' closed=' + this.closed;
  }
}
