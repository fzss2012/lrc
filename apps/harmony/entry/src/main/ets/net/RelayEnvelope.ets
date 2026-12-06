/**
 * relay 媒体信封（P2P 规范 §7.5），逐字节对齐 D:\lrc\crates\lrc-relay\src\lib.rs。
 *
 * 出站（peer→relay）：[0x10][dst_tag u32][内层包]
 * 入站（relay→peer）：[0x90][src_tag u32][内层包]
 *
 * dst_tag 恒为 0（"同房间的另一端"，由 relay 按房间路由）。
 */
export class RelayEnvelope {
  static readonly RELAY_OUT: number = 0x10;
  static readonly RELAY_IN: number = 0x90;
  static readonly DST_TAG_ROOM: number = 0;
  static readonly HEADER: number = 5;

  static wrap(inner: Uint8Array, dstTag: number = RelayEnvelope.DST_TAG_ROOM): Uint8Array {
    const out = new Uint8Array(RelayEnvelope.HEADER + inner.length);
    out[0] = RelayEnvelope.RELAY_OUT;
    out[1] = dstTag & 0xff;
    out[2] = (dstTag >>> 8) & 0xff;
    out[3] = (dstTag >>> 16) & 0xff;
    out[4] = (dstTag >>> 24) & 0xff;
    out.set(inner, RelayEnvelope.HEADER);
    return out;
  }

  /** 剥掉入站信封；不是 0x90 信封（或长度不足）返回 null，调用方按直连包处理。 */
  static unwrap(packet: Uint8Array): Uint8Array | null {
    if (packet.length < RelayEnvelope.HEADER) {
      return null;
    }
    if (packet[0] !== RelayEnvelope.RELAY_IN) {
      return null;
    }
    return packet.slice(RelayEnvelope.HEADER);
  }

  /** 入站信封里的 src_tag（诊断用）。 */
  static srcTag(packet: Uint8Array): number {
    if (packet.length < RelayEnvelope.HEADER) {
      return -1;
    }
    return (packet[1] | (packet[2] << 8) | (packet[3] << 16) | (packet[4] << 24)) >>> 0;
  }
}
