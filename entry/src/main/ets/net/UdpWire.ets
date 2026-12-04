/**
 * 可靠 UDP 线格式（P2P 传输层规范 §5），逐函数对齐 Y:\pico-desktop 的 UdpWire.kt。
 *
 * **本层全部大端（网络序）**，与消息层的小端相反，勿混用。这里只放纯函数。
 */
export class UdpConst {
  /** 单片负载上限；加 15 字节头 ≤ 1225，避免 IP 分片。 */
  static readonly MTU_PAYLOAD: number = 1200;
  static readonly MAX_FRAGS: number = 8192;
  static readonly MAX_MESSAGE: number = 8 * 1024 * 1024;
  static readonly DATA_HDR: number = 15;
  static readonly ACK_HDR: number = 20;
  static readonly CTRL_LEN: number = 9;
  static readonly MAX_NACK: number = 64;

  static readonly TYPE_DATA: number = 0x01;
  static readonly TYPE_ACK: number = 0x02;
  static readonly TYPE_PING: number = 0x03;
  static readonly TYPE_PONG: number = 0x04;
  static readonly PUNCH_BYTE: number = 0xff;

  // 发送侧窗口/限速（规范 §6.6）
  /** 单次 flush 最多放行的数据报数（4 太小：被控端整帧 JPEG 有 2000+ 分片，会卡死推流）。 */
  static readonly FLUSH_BURST: number = 64;
  /** 同时在途的 socket.send Promise 上限（ArkTS 不宜同时挂几千个未决 Promise）。 */
  static readonly MAX_PENDING_SENDS: number = 24;
  static readonly PUMP_BATCH: number = 256;
  static readonly OUT_QUEUE_MAX: number = 16384;
  static readonly MAX_INFLIGHT_MSGS: number = 32;
  static readonly MAX_INFLIGHT_BYTES: number = 256 * 1024;
  static readonly MIN_RTO_MS: number = 200;
  static readonly MAX_RTO_MS: number = 1000;
  static readonly DRIVE_BATCH: number = 1;
  static readonly RTO_BURST: number = 8;
  static readonly PING_IDLE_MS: number = 1000;
  static readonly DEAD_AFTER_MS: number = 6000;
  static readonly SOCKET_BUFFER: number = 4 * 1024 * 1024;

  // ACK/NACK 限流（规范 §6.3）
  static readonly ACK_INTERVAL_MIN_MS: number = 5;
  static readonly NACK_INTERVAL_MIN_MS: number = 20;
  static readonly EXTRA_NACK: number = 3;
  static readonly NACK_STALE_MS: number = 300;
}

export class UdpWire {
  /** 回绕安全比较：a < b。 */
  static seqLt(a: number, b: number): boolean {
    return ((a - b) | 0) < 0;
  }

  static readU16(b: Uint8Array, off: number): number {
    return (b[off] << 8) | b[off + 1];
  }

  static readU32(b: Uint8Array, off: number): number {
    return ((b[off] << 24) | (b[off + 1] << 16) | (b[off + 2] << 8) | b[off + 3]) >>> 0;
  }

  static putU32(b: Uint8Array, off: number, v: number): void {
    b[off] = (v >>> 24) & 0xff;
    b[off + 1] = (v >>> 16) & 0xff;
    b[off + 2] = (v >>> 8) & 0xff;
    b[off + 3] = v & 0xff;
  }

  static fragCount(size: number): number {
    return Math.floor((size + UdpConst.MTU_PAYLOAD - 1) / UdpConst.MTU_PAYLOAD);
  }

  /** 组一个数据分片（返回即一个完整 UDP 数据报）。 */
  static dataFragment(connId: number, seq: number, frag: number, fcnt: number,
                      payload: Uint8Array, offset: number, len: number): Uint8Array {
    const out = new Uint8Array(UdpConst.DATA_HDR + len);
    const view = new DataView(out.buffer as ArrayBuffer);
    out[0] = UdpConst.TYPE_DATA;
    view.setInt32(1, connId | 0, false);
    view.setUint32(5, seq >>> 0, false);
    view.setUint16(9, frag & 0xffff, false);
    view.setUint16(11, fcnt & 0xffff, false);
    view.setUint16(13, len & 0xffff, false);
    out.set(payload.subarray(offset, offset + len), UdpConst.DATA_HDR);
    return out;
  }

  /** ACK/NACK 包。 */
  static ackPacket(connId: number, ack: number, bits: number, recvWnd: number,
                   nackSeq: number, missing: number[]): Uint8Array {
    const cnt = Math.min(missing.length, UdpConst.MAX_NACK);
    const out = new Uint8Array(UdpConst.ACK_HDR + cnt * 2);
    const view = new DataView(out.buffer as ArrayBuffer);
    out[0] = UdpConst.TYPE_ACK;
    view.setInt32(1, connId | 0, false);
    view.setUint32(5, ack >>> 0, false);
    view.setUint32(9, bits >>> 0, false);
    view.setUint16(13, recvWnd & 0xffff, false);
    view.setUint32(15, nackSeq >>> 0, false);
    out[19] = cnt & 0xff;
    for (let i = 0; i < cnt; i++) {
      view.setUint16(UdpConst.ACK_HDR + i * 2, missing[i] & 0xffff, false);
    }
    return out;
  }

  /** PING/PONG 包。 */
  static controlPacket(kind: number, connId: number, nonce: number): Uint8Array {
    const out = new Uint8Array(UdpConst.CTRL_LEN);
    const view = new DataView(out.buffer as ArrayBuffer);
    out[0] = kind;
    view.setInt32(1, connId | 0, false);
    view.setUint32(5, nonce >>> 0, false);
    return out;
  }
}
