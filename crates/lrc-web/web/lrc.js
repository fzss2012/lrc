// lrc 浏览器端协议编解码（v1 块模式）。
//
// 线格式与 spec/PROTOCOL.md 保持一致；帧先由 4 字节小端长度前缀包裹，
// 再由网关在 WebSocket 二进制消息里原样透传到 lrc-host 的 TCP 连接。

export const PROTO_VERSION_V1 = 1;

export const MSG = Object.freeze({
  CLIENT_HELLO: 0x01,
  SERVER_HELLO: 0x02,
  AUTH_REQUEST: 0x03,
  AUTH_RESULT: 0x04,
  SESSION_HELLO: 0x05,
  HOST_PROOF: 0x06,
  SESSION_ENDED: 0x07,
  CLIENT_CAPS: 0x08,
  HOST_CAPS: 0x09,
  VIDEO_FRAME: 0x10,
  CURSOR_SHAPE: 0x11,
  CURSOR_POS: 0x12,
  VIDEO_ACK: 0x13,
  VIDEO_AU: 0x14,
  AUDIO_FRAME: 0x15,
  INPUT_EVENT: 0x20,
  REQUEST_FULL: 0x30,
  SELECT_DISPLAY: 0x31,
  DISPLAY_LIST: 0x32,
  WINDOW_LIST: 0x33,
  SELECT_WINDOW: 0x34,
  CAPTURE_RECT: 0x35,
  FRAME_RATE: 0x36,
  CLIPBOARD: 0x37,
  PING: 0x40,
  PONG: 0x41,
});

export const FEATURE = Object.freeze({
  WINDOW_MODE: 1 << 0,
  MULTI_DISPLAY: 1 << 1,
  AUDIO_OPUS: 1 << 2,
  VIDEO_H264: 1 << 3,
  VIDEO_HEVC: 1 << 4,
  KEYBOARD: 1 << 5,
  IME: 1 << 6,
  CLIPBOARD: 1 << 7,
  FRAME_RATE_HINT: 1 << 8,
  VIEW_ONLY: 1 << 9,
  FRESH_FULL: 1 << 12,
});

export const CODEC_BITS = Object.freeze({
  LOSSLESS: 1 << 0,
  JPEG: 1 << 1,
  RAW: 1 << 2,
  H264: 1 << 3,
  HEVC: 1 << 4,
  BLOCKS: 0x07,
});

export const CODEC = Object.freeze({ LOSSLESS: 0, JPEG: 1, RAW: 2, H264: 3, HEVC: 4 });

export const FRAME_FLAG = Object.freeze({ FULL: 1 << 0, KEY: 1 << 1 });

export const INPUT_KIND = Object.freeze({
  MOUSE_MOVE: 0,
  MOUSE_BUTTON: 1,
  WHEEL: 2,
  KEY: 3,
  KEY_UNICODE: 4,
});

export const MOUSE_BUTTON = Object.freeze({ LEFT: 0, RIGHT: 1, MIDDLE: 2, X1: 3, X2: 4 });
export const CLIPBOARD_KIND = Object.freeze({ SET: 0, REQUEST: 1 });

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder("utf-8");

class ByteWriter {
  constructor(capacity = 64) {
    this.bytes = new Uint8Array(capacity);
    this.length = 0;
  }
  ensure(extra) {
    if (this.length + extra <= this.bytes.length) return;
    let capacity = Math.max(16, this.bytes.length * 2);
    while (capacity < this.length + extra) capacity *= 2;
    const next = new Uint8Array(capacity);
    next.set(this.bytes.subarray(0, this.length));
    this.bytes = next;
  }
  u8(value) {
    this.ensure(1);
    this.bytes[this.length++] = value & 0xff;
  }
  u16(value) {
    this.ensure(2);
    new DataView(this.bytes.buffer).setUint16(this.length, value & 0xffff, true);
    this.length += 2;
  }
  i16(value) {
    this.ensure(2);
    new DataView(this.bytes.buffer).setInt16(this.length, value, true);
    this.length += 2;
  }
  u32(value) {
    this.ensure(4);
    new DataView(this.bytes.buffer).setUint32(this.length, value >>> 0, true);
    this.length += 4;
  }
  i32(value) {
    this.ensure(4);
    new DataView(this.bytes.buffer).setInt32(this.length, value | 0, true);
    this.length += 4;
  }
  u64(value) {
    this.ensure(8);
    new DataView(this.bytes.buffer).setBigUint64(this.length, BigInt(Math.trunc(value)), true);
    this.length += 8;
  }
  raw(bytes) {
    this.ensure(bytes.length);
    this.bytes.set(bytes, this.length);
    this.length += bytes.length;
  }
  finish() {
    return this.bytes.slice(0, this.length);
  }
}

class ByteReader {
  constructor(bytes, offset = 0) {
    this.bytes = bytes;
    this.offset = offset;
    this.view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  }
  need(count) {
    if (this.offset + count > this.bytes.length) {
      throw new Error(`消息截断：需要 ${count} 字节，剩余 ${this.bytes.length - this.offset}`);
    }
  }
  u8() {
    this.need(1);
    return this.bytes[this.offset++];
  }
  u16() {
    this.need(2);
    const value = this.view.getUint16(this.offset, true);
    this.offset += 2;
    return value;
  }
  i16() {
    this.need(2);
    const value = this.view.getInt16(this.offset, true);
    this.offset += 2;
    return value;
  }
  u32() {
    this.need(4);
    const value = this.view.getUint32(this.offset, true);
    this.offset += 4;
    return value;
  }
  i32() {
    this.need(4);
    const value = this.view.getInt32(this.offset, true);
    this.offset += 4;
    return value;
  }
  u64() {
    this.need(8);
    const value = Number(this.view.getBigUint64(this.offset, true));
    this.offset += 8;
    return value;
  }
  bool() {
    return this.u8() !== 0;
  }
  fixed(count) {
    this.need(count);
    const out = this.bytes.slice(this.offset, this.offset + count);
    this.offset += count;
    return out;
  }
  blob(max = 32 * 1024 * 1024) {
    const length = this.u32();
    if (length > max) throw new Error(`blob 过大：${length}`);
    return this.fixed(length);
  }
  rest() {
    return this.bytes.subarray(this.offset);
  }
}

/// 给一条消息 payload 加上 4 字节小端长度前缀。
export function frameMessage(payload) {
  const out = new Uint8Array(4 + payload.length);
  new DataView(out.buffer).setUint32(0, payload.length, true);
  out.set(payload, 4);
  return out;
}

export function encodeClientHello({ clientId, nonceC, version = PROTO_VERSION_V1 }) {
  const writer = new ByteWriter(64);
  writer.u8(MSG.CLIENT_HELLO);
  writer.u16(version);
  writer.raw(clientId);
  writer.raw(nonceC);
  return writer.finish();
}

export function encodeAuthRequest(mac) {
  const writer = new ByteWriter(64);
  writer.u8(MSG.AUTH_REQUEST);
  writer.raw(mac);
  return writer.finish();
}

export function encodeClientCaps({ features, maxFps, maxBlockSize, codecMask, audioMask = 0 }) {
  const writer = new ByteWriter(16);
  writer.u8(MSG.CLIENT_CAPS);
  writer.u32(features);
  writer.u16(maxFps);
  writer.u16(maxBlockSize);
  writer.u8(codecMask);
  writer.u8(audioMask);
  return writer.finish();
}

export function encodeInput(event) {
  const writer = new ByteWriter(24);
  writer.u8(MSG.INPUT_EVENT);
  switch (event.type) {
    case "mouseMove":
      writer.u8(INPUT_KIND.MOUSE_MOVE);
      writer.i32(event.x);
      writer.i32(event.y);
      break;
    case "mouseButton":
      writer.u8(INPUT_KIND.MOUSE_BUTTON);
      writer.u8(event.button);
      writer.u8(event.down ? 1 : 0);
      writer.i32(event.x);
      writer.i32(event.y);
      break;
    case "wheel":
      writer.u8(INPUT_KIND.WHEEL);
      writer.i16(event.dx);
      writer.i16(event.dy);
      writer.i32(event.x);
      writer.i32(event.y);
      break;
    case "key":
      writer.u8(INPUT_KIND.KEY);
      writer.u16(event.scancode);
      writer.u8(event.down ? 1 : 0);
      writer.u8(event.extended ? 1 : 0);
      break;
    case "keyUnicode":
      writer.u8(INPUT_KIND.KEY_UNICODE);
      writer.u32(event.codepoint);
      writer.u8(event.down ? 1 : 0);
      break;
    default:
      throw new Error(`未知输入事件 ${event.type}`);
  }
  return writer.finish();
}

export function encodeVideoAck(seq, recvBytes) {
  const writer = new ByteWriter(16);
  writer.u8(MSG.VIDEO_ACK);
  writer.u32(seq);
  writer.u64(recvBytes);
  return writer.finish();
}

export function encodeRequestFull() {
  return Uint8Array.of(MSG.REQUEST_FULL);
}

export function encodeSelectDisplay(index) {
  return Uint8Array.of(MSG.SELECT_DISPLAY, index & 0xff);
}

export function encodeFrameRate(fps) {
  const writer = new ByteWriter(4);
  writer.u8(MSG.FRAME_RATE);
  writer.u16(fps);
  return writer.finish();
}

export function encodeClipboard(kind, text = "") {
  const payload = textEncoder.encode(text);
  const writer = new ByteWriter(8 + payload.length);
  writer.u8(MSG.CLIPBOARD);
  writer.u8(kind);
  writer.u32(payload.length);
  writer.raw(payload);
  return writer.finish();
}

export function encodePing(tsMs) {
  const writer = new ByteWriter(12);
  writer.u8(MSG.PING);
  writer.u64(tsMs);
  return writer.finish();
}

export function encodePong(tsMs) {
  const writer = new ByteWriter(12);
  writer.u8(MSG.PONG);
  writer.u64(tsMs);
  return writer.finish();
}

export function decodeServerHello(payload) {
  const reader = new ByteReader(payload, 1);
  return {
    version: reader.u16(),
    width: reader.u32(),
    height: reader.u32(),
    rotation: reader.u16(),
    nonceS: reader.fixed(16),
  };
}

export function decodeAuthResult(payload) {
  const reader = new ByteReader(payload, 1);
  return { ok: reader.bool(), reason: reader.u8() };
}

export function decodeCaps(payload) {
  const reader = new ByteReader(payload, 1);
  return {
    features: reader.u32(),
    maxFps: reader.u16(),
    maxBlockSize: reader.u16(),
    codecMask: reader.u8(),
    audioMask: reader.u8(),
  };
}

export function decodeVideoFrame(payload) {
  const reader = new ByteReader(payload, 1);
  const seq = reader.u32();
  const flags = reader.u8();
  const baseSeq = reader.u32();
  const blockSize = reader.u16();
  const blocksX = reader.u16();
  const blocksY = reader.u16();
  const count = reader.u16();
  const entries = new Array(count);
  for (let i = 0; i < count; i++) {
    const idx = reader.u32();
    const codec = reader.u8();
    const data = reader.blob();
    entries[i] = { idx, codec, data };
  }
  return { seq, flags, baseSeq, blockSize, blocksX, blocksY, entries };
}

export function decodeCursorShape(payload) {
  const reader = new ByteReader(payload, 1);
  const width = reader.u16();
  const height = reader.u16();
  const hotspotX = reader.i16();
  const hotspotY = reader.i16();
  const bgra = reader.blob();
  const expected = width * height * 4;
  if (bgra.length !== expected) {
    throw new Error(`光标位图大小 ${bgra.length} 与 ${width}x${height} 不符`);
  }
  return { width, height, hotspotX, hotspotY, bgra };
}

export function decodeCursorPos(payload) {
  const reader = new ByteReader(payload, 1);
  return { x: reader.i16(), y: reader.i16(), visible: reader.bool() };
}

export function decodeDisplayList(payload) {
  const reader = new ByteReader(payload, 1);
  const count = reader.u8();
  const displays = [];
  for (let i = 0; i < count; i++) {
    displays.push({
      index: reader.u8(),
      width: reader.u32(),
      height: reader.u32(),
      originX: reader.i32(),
      originY: reader.i32(),
      primary: reader.bool(),
    });
  }
  return displays;
}

export function decodeCaptureRect(payload) {
  const reader = new ByteReader(payload, 1);
  return {
    originX: reader.i32(),
    originY: reader.i32(),
    width: reader.u32(),
    height: reader.u32(),
    reason: reader.u8(),
  };
}

export function decodeClipboard(payload) {
  const reader = new ByteReader(payload, 1);
  const kind = reader.u8();
  const textBytes = reader.blob();
  return { kind, text: textDecoder.decode(textBytes) };
}

export function decodePong(payload) {
  return { ts: new ByteReader(payload, 1).u64() };
}

export function decodeVideoAu(payload) {
  const reader = new ByteReader(payload, 1);
  const tsMs = reader.u32();
  const seq = reader.u32();
  const codec = reader.u8();
  const flags = reader.u8();
  const data = reader.blob();
  return { tsMs, seq, codec, flags, data };
}

export function decodeWindowList(payload) {
  const reader = new ByteReader(payload, 1);
  const count = reader.u8();
  const windows = [];
  for (let i = 0; i < count; i++) {
    const id = reader.u32();
    const x = reader.i32();
    const y = reader.i32();
    const width = reader.u32();
    const height = reader.u32();
    const flags = reader.u8();
    const titleLength = reader.u16();
    const title = textDecoder.decode(reader.fixed(titleLength));
    windows.push({ id, x, y, width, height, flags, title });
  }
  return windows;
}

/// WebSocket 和 WebRTC 共用长度前缀；整帧可能跨很多个 16 KiB 数据通道分片。
export class FrameParser {
  constructor(onMessage, maxPayload = 32 * 1024 * 1024) {
    this.onMessage = onMessage;
    this.maxPayload = maxPayload;
    this.reset();
  }
  feed(chunk) {
    this.totalBytes += chunk.length;
    let offset = 0;
    while (offset < chunk.length) {
      if (!this.payload) {
        const count = Math.min(4 - this.used, chunk.length - offset);
        this.header.set(chunk.subarray(offset, offset + count), this.used);
        this.used += count;
        offset += count;
        if (this.used < 4) return;
        const length = new DataView(this.header.buffer).getUint32(0, true);
        if (length > this.maxPayload) throw new Error(`收到超长 lrc 消息：${length} 字节`);
        // 按帧分配，避免收到每块分片时复制之前的全部画面数据。
        this.payload = new Uint8Array(length);
        this.used = 0;
      }
      const payload = this.payload;
      const count = Math.min(payload.length - this.used, chunk.length - offset);
      payload.set(chunk.subarray(offset, offset + count), this.used);
      this.used += count;
      offset += count;
      if (this.used < payload.length) return;
      this.payload = null;
      this.used = 0;
      // ACK 只确认当前已解出的 payload。
      this.payloadBytes += payload.length;
      this.onMessage(payload);
    }
  }
  reset() {
    this.header = new Uint8Array(4);
    this.payload = null;
    this.used = 0;
    this.totalBytes = 0;
    this.payloadBytes = 0;
  }
}

export function randomBytes(length) {
  const bytes = new Uint8Array(length);
  if (globalThis.crypto?.getRandomValues) {
    globalThis.crypto.getRandomValues(bytes);
  } else {
    for (let i = 0; i < length; i++) bytes[i] = Math.floor(Math.random() * 256);
  }
  return bytes;
}

// ---- SHA-256 / HMAC-SHA256：安全上下文用 WebCrypto，明文 HTTP 下用纯 JS 回退 ----

const SHA256_K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);

function rotr(value, bits) {
  return (value >>> bits) | (value << (32 - bits));
}

export function sha256(data) {
  const length = data.length;
  const bitLength = length * 8;
  const paddedLength = Math.ceil((length + 9) / 64) * 64;
  const padded = new Uint8Array(paddedLength);
  padded.set(data);
  padded[length] = 0x80;
  const view = new DataView(padded.buffer);
  view.setUint32(paddedLength - 8, Math.floor(bitLength / 0x100000000), false);
  view.setUint32(paddedLength - 4, bitLength >>> 0, false);
  const hash = new Uint32Array([
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
    0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
  ]);
  const w = new Uint32Array(64);
  for (let offset = 0; offset < paddedLength; offset += 64) {
    for (let i = 0; i < 16; i++) w[i] = view.getUint32(offset + i * 4, false);
    for (let i = 16; i < 64; i++) {
      const s0 = rotr(w[i - 15], 7) ^ rotr(w[i - 15], 18) ^ (w[i - 15] >>> 3);
      const s1 = rotr(w[i - 2], 17) ^ rotr(w[i - 2], 19) ^ (w[i - 2] >>> 10);
      w[i] = (w[i - 16] + s0 + w[i - 7] + s1) >>> 0;
    }
    let [a, b, c, d, e, f, g, h] = hash;
    for (let i = 0; i < 64; i++) {
      const s1 = rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25);
      const ch = (e & f) ^ (~e & g);
      const temp1 = (h + s1 + ch + SHA256_K[i] + w[i]) >>> 0;
      const s0 = rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22);
      const maj = (a & b) ^ (a & c) ^ (b & c);
      const temp2 = (s0 + maj) >>> 0;
      h = g;
      g = f;
      f = e;
      e = (d + temp1) >>> 0;
      d = c;
      c = b;
      b = a;
      a = (temp1 + temp2) >>> 0;
    }
    hash[0] = (hash[0] + a) >>> 0;
    hash[1] = (hash[1] + b) >>> 0;
    hash[2] = (hash[2] + c) >>> 0;
    hash[3] = (hash[3] + d) >>> 0;
    hash[4] = (hash[4] + e) >>> 0;
    hash[5] = (hash[5] + f) >>> 0;
    hash[6] = (hash[6] + g) >>> 0;
    hash[7] = (hash[7] + h) >>> 0;
  }
  const out = new Uint8Array(32);
  const outView = new DataView(out.buffer);
  for (let i = 0; i < 8; i++) outView.setUint32(i * 4, hash[i], false);
  return out;
}

export function hmacSha256Fallback(key, message) {
  const normalized = key.length > 64 ? sha256(key) : key;
  const block = new Uint8Array(64);
  block.set(normalized);
  const inner = new Uint8Array(64 + message.length);
  for (let i = 0; i < 64; i++) inner[i] = block[i] ^ 0x36;
  inner.set(message, 64);
  const innerHash = sha256(inner);
  const outer = new Uint8Array(64 + 32);
  for (let i = 0; i < 64; i++) outer[i] = block[i] ^ 0x5c;
  outer.set(innerHash, 64);
  return sha256(outer);
}

export async function hmacSha256(keyBytes, message) {
  if (globalThis.crypto?.subtle) {
    try {
      const key = await globalThis.crypto.subtle.importKey(
        "raw",
        keyBytes,
        { name: "HMAC", hash: "SHA-256" },
        false,
        ["sign"],
      );
      const signature = await globalThis.crypto.subtle.sign("HMAC", key, message);
      return new Uint8Array(signature);
    } catch {
      // 某些非安全上下文会隐藏 subtle，继续走纯 JS 实现。
    }
  }
  return hmacSha256Fallback(keyBytes, message);
}

/// 无损块重建：BGRA 原始字节 -> RGBA（给 canvas ImageData 用）。
export function bgraToRgba(bgra, width, height) {
  const pixels = width * height;
  const rgba = new Uint8ClampedArray(pixels * 4);
  for (let i = 0; i < pixels; i++) {
    const src = i * 4;
    const dst = i * 4;
    rgba[dst] = bgra[src + 2];
    rgba[dst + 1] = bgra[src + 1];
    rgba[dst + 2] = bgra[src];
    rgba[dst + 3] = bgra[src + 3] || 255;
  }
  return rgba;
}

/// 光标位图保留 alpha，用于透明叠加。
export function bgraToRgbaWithAlpha(bgra, width, height) {
  const pixels = width * height;
  const rgba = new Uint8ClampedArray(pixels * 4);
  for (let i = 0; i < pixels; i++) {
    const src = i * 4;
    const dst = i * 4;
    rgba[dst] = bgra[src + 2];
    rgba[dst + 1] = bgra[src + 1];
    rgba[dst + 2] = bgra[src];
    rgba[dst + 3] = bgra[src + 3];
  }
  return rgba;
}
