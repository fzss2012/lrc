/**
 * 小端 Reader / Writer，逐函数对齐 D:\lrc\crates\lrc-proto\src\wire.rs
 * 与 Y:\pico-desktop 的 Wire.kt。
 *
 * 小端用于「消息层」（握手/画面/输入）；可靠 UDP 的包格式是**大端**，见 UdpWire.ets。
 */
export class ProtocolException extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'ProtocolException';
  }
}

export class ByteReader {
  private buf: Uint8Array;
  private view: DataView;
  pos: number = 0;

  constructor(buf: Uint8Array) {
    this.buf = buf;
    this.view = new DataView(buf.buffer as ArrayBuffer, buf.byteOffset, buf.byteLength);
  }

  get length(): number {
    return this.buf.length;
  }

  remaining(): number {
    return this.buf.length - this.pos;
  }

  u8(): number {
    if (this.pos >= this.buf.length) {
      throw new ProtocolException('truncated');
    }
    return this.buf[this.pos++];
  }

  u16(): number {
    const v = this.view.getUint16(this.pos, true);
    this.pos += 2;
    return v;
  }

  u32(): number {
    const v = this.view.getUint32(this.pos, true);
    this.pos += 4;
    return v;
  }

  i32(): number {
    const v = this.view.getInt32(this.pos, true);
    this.pos += 4;
    return v;
  }

  i16(): number {
    const v = this.view.getInt16(this.pos, true);
    this.pos += 2;
    return v;
  }

  /** u64 在本工程只用于时间戳/累计字节数，number 足够（< 2^53）。 */
  u64(): number {
    const lo = this.u32();
    const hi = this.u32();
    return hi * 4294967296 + lo;
  }

  bool(): boolean {
    return this.u8() !== 0;
  }

  bytes(n: number): Uint8Array {
    if (n < 0 || this.pos + n > this.buf.length) {
      throw new ProtocolException('truncated');
    }
    const out = this.buf.slice(this.pos, this.pos + n);
    this.pos += n;
    return out;
  }
}

export class ByteWriter {
  private buf: Uint8Array;
  private view: DataView;
  private len: number = 0;

  constructor(capacity: number = 256) {
    this.buf = new Uint8Array(capacity);
    this.view = new DataView(this.buf.buffer as ArrayBuffer);
  }

  private ensure(need: number): void {
    if (this.len + need <= this.buf.length) {
      return;
    }
    let cap = this.buf.length === 0 ? 64 : this.buf.length;
    while (cap < this.len + need) {
      cap *= 2;
    }
    const next = new Uint8Array(cap);
    next.set(this.buf.subarray(0, this.len), 0);
    this.buf = next;
    this.view = new DataView(this.buf.buffer as ArrayBuffer);
  }

  u8(v: number): void {
    this.ensure(1);
    this.buf[this.len++] = v & 0xff;
  }

  u16(v: number): void {
    this.ensure(2);
    this.view.setUint16(this.len, v & 0xffff, true);
    this.len += 2;
  }

  u32(v: number): void {
    this.ensure(4);
    this.view.setUint32(this.len, v >>> 0, true);
    this.len += 4;
  }

  i32(v: number): void {
    this.ensure(4);
    this.view.setInt32(this.len, v | 0, true);
    this.len += 4;
  }

  i16(v: number): void {
    this.ensure(2);
    this.view.setInt16(this.len, v << 16 >> 16, true);
    this.len += 2;
  }

  u64(v: number): void {
    const lo = v % 4294967296;
    const hi = Math.floor(v / 4294967296);
    this.u32(lo);
    this.u32(hi);
  }

  bool(b: boolean): void {
    this.u8(b ? 1 : 0);
  }

  bytes(b: Uint8Array): void {
    this.ensure(b.length);
    this.buf.set(b, this.len);
    this.len += b.length;
  }

  toUint8Array(): Uint8Array {
    return this.buf.slice(0, this.len);
  }
}
