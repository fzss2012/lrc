/**
 * 三端一致性测试（conformance）：读取 spec/vectors 生成的同一组向量
 * （Rust = crates/lrc-conformance，PICO = ConformanceVectorsTest.kt，Harmony = 本测试）。
 *
 * 覆盖 Phase 0 要求的三块：caps + 窗口 + HMAC，外加非法输入必须被拒绝。
 * 向量文件由 scripts/gen-vectors-ets.mjs 生成，CI 会校验生成结果与 spec/vectors 一致。
 */
import { describe, it, expect } from '@ohos/hypium';
import {
  Caps, FeatureBits, IncomingKind, MsgType, Proto, ServerHello, SessionRoute
} from '../main/ets/net/Proto';
import { Utf8 } from '../main/ets/net/Utf8';
import { ByteReader } from '../main/ets/net/Wire';
import {
  CAPS_VECTORS, CAPTURE_RECT_VECTORS, HMAC_VECTORS, INVALID_VECTORS,
  TEXT_COMMIT_VECTORS, TEXT_RESULT_VECTORS, WINDOW_KEY_VECTORS, WINDOW_LIST_VECTORS
} from './ConformanceVectors';

function hexToBytes(text: string): Uint8Array {
  const clean = text.replace(/\s/g, '');
  const out = new Uint8Array(clean.length / 2);
  for (let i = 0; i < out.length; i++) {
    out[i] = parseInt(clean.substring(i * 2, i * 2 + 2), 16);
  }
  return out;
}

function bytesToHex(bytes: Uint8Array): string {
  let out = '';
  for (let i = 0; i < bytes.length; i++) {
    const v = bytes[i];
    out += (v < 16 ? '0' : '') + v.toString(16);
  }
  return out;
}

function concat(a: Uint8Array, b: Uint8Array): Uint8Array {
  const out = new Uint8Array(a.length + b.length);
  out.set(a, 0);
  out.set(b, a.length);
  return out;
}

export default function conformanceTest() {
  describe('conformance: caps', () => {
    it('host_caps_vectors_decode_to_spec_fields', 0, () => {
      let checked = 0;
      for (const v of CAPS_VECTORS) {
        if (v.message !== 'host_caps') {
          continue;
        }
        const msg = Proto.parse(hexToBytes(v.hex));
        expect(msg.kind).assertEqual(IncomingKind.HOST_CAPS);
        const caps = msg.caps;
        if (caps === null) {
          throw new Error(v.name + ': caps 为空');
        }
        expect(caps.features).assertEqual(v.features);
        expect(caps.maxFps).assertEqual(v.maxFps);
        expect(caps.maxBlockSize).assertEqual(v.maxBlockSize);
        expect(caps.codecMask).assertEqual(v.codecMask);
        expect(caps.audioMask).assertEqual(v.audioMask);
        checked += 1;
      }
      expect(checked > 0).assertTrue();
    });

    it('host_caps_view_only_is_detected', 0, () => {
      let found = false;
      for (const v of CAPS_VECTORS) {
        if (v.message !== 'host_caps' || !v.name.startsWith('host_caps-view-only')) {
          continue;
        }
        const msg = Proto.parse(hexToBytes(v.hex));
        const caps = msg.caps;
        expect(caps !== null).assertTrue();
        if (caps !== null) {
          expect(caps.viewOnly()).assertTrue();
          expect(caps.windowMode()).assertTrue();
          expect(caps.audioOpus()).assertFalse();
        }
        found = true;
      }
      expect(found).assertTrue();
    });

    it('client_caps_encoding_matches_mobile_profile', 0, () => {
      // 本端移动主控端：窗口 + 多屏 + 帧率提示 + 键盘/IME/整段输入，无视频/音频（被控端不会启动编码器）
      const caps = Proto.mobileControllerCaps(60);
      const payload = Proto.clientCaps(caps);
      expect(payload[0]).assertEqual(MsgType.CLIENT_CAPS);
      expect(payload.length).assertEqual(11);
      expect(bytesToHex(payload)).assertEqual('08630d00003c0040000700');
      expect(caps.windowMode()).assertTrue();
      expect(caps.audioOpus()).assertFalse();
      expect(caps.preferredVideoCodec()).assertEqual(0);
    });
  });

  describe('conformance: 可选整段输入兼容性', () => {
    it('window_keys_match_host_vectors', 0, () => {
      expect(Proto.mobileControllerCaps().supports(FeatureBits.WINDOW_KEY)).assertTrue();
      expect(Caps.mobileHost(true).supports(FeatureBits.WINDOW_KEY)).assertFalse();
      expect(WINDOW_KEY_VECTORS.length).assertEqual(4);
      for (const hex of WINDOW_KEY_VECTORS) {
        const r = new ByteReader(hexToBytes(hex));
        expect(r.u8()).assertEqual(MsgType.WINDOW_KEY);
        const requestId = r.u32();
        const windowId = r.u32();
        const scan = r.u16();
        const flags = r.u8();
        expect(bytesToHex(Proto.windowKey(requestId, windowId, scan, (flags & 1) !== 0, (flags & 2) !== 0)))
          .assertEqual(hex);
      }
    });

    it('text_commit_is_controller_only', 0, () => {
      const caps = Proto.mobileControllerCaps();
      expect(caps.supports(FeatureBits.TEXT_COMMIT)).assertTrue();
      expect(caps.supports(FeatureBits.KEYBOARD)).assertTrue();
      expect(caps.supports(FeatureBits.IME)).assertTrue();
      expect(Caps.mobileHost(true).supports(FeatureBits.TEXT_COMMIT)).assertFalse();
      expect(Caps.mobileHostViewOnly().supports(FeatureBits.TEXT_COMMIT)).assertFalse();
      expect(TEXT_COMMIT_VECTORS.length > 0).assertTrue();
      for (const hex of TEXT_COMMIT_VECTORS) {
        const payload = hexToBytes(hex);
        const wire = new ByteReader(payload);
        expect(wire.u8()).assertEqual(MsgType.TEXT_COMMIT);
        const requestId = wire.u32();
        const windowId = wire.u32();
        const submit = wire.bool();
        const text = Utf8.decode(wire.bytes(wire.u32()));
        expect(bytesToHex(Proto.textCommit(requestId, windowId, text, submit))).assertEqual(hex);
        expect(Proto.parseInput(payload) === null).assertTrue();
      }
    });

    it('text_result_decodes_request_and_status', 0, () => {
      expect(TEXT_RESULT_VECTORS.length > 0).assertTrue();
      for (const hex of TEXT_RESULT_VECTORS) {
        const bytes = hexToBytes(hex);
        const wire = new ByteReader(bytes);
        const msg = Proto.parse(bytes);
        expect(wire.u8()).assertEqual(MsgType.TEXT_RESULT);
        expect(msg.kind).assertEqual(IncomingKind.TEXT_RESULT);
        expect(msg.requestId).assertEqual(wire.u32());
        expect(msg.textStatus).assertEqual(wire.u8());
      }
    });
  });

  describe('conformance: 窗口模式', () => {
    it('window_list_vectors_decode_to_spec_fields', 0, () => {
      expect(WINDOW_LIST_VECTORS.length > 0).assertTrue();
      for (const v of WINDOW_LIST_VECTORS) {
        const msg = Proto.parse(hexToBytes(v.hex));
        expect(msg.kind).assertEqual(IncomingKind.WINDOWS);
        expect(msg.windows.length).assertEqual(v.count);
        for (let i = 0; i < v.windows.length; i++) {
          const got = msg.windows[i];
          const want = v.windows[i];
          expect(got.id).assertEqual(want.id);
          expect(got.x).assertEqual(want.x);
          expect(got.y).assertEqual(want.y);
          expect(got.width).assertEqual(want.w);
          expect(got.height).assertEqual(want.h);
          expect(got.flags).assertEqual(want.flags);
          expect(got.title).assertEqual(want.title);
        }
      }
    });

    it('capture_rect_vectors_decode_to_spec_fields', 0, () => {
      expect(CAPTURE_RECT_VECTORS.length > 0).assertTrue();
      for (const v of CAPTURE_RECT_VECTORS) {
        const msg = Proto.parse(hexToBytes(v.hex));
        expect(msg.kind).assertEqual(IncomingKind.CAPTURE_RECT);
        const rect = msg.captureRect;
        if (rect === null) {
          throw new Error(v.name + ': captureRect 为空');
        }
        expect(rect.originX).assertEqual(v.originX);
        expect(rect.originY).assertEqual(v.originY);
        expect(rect.width).assertEqual(v.width);
        expect(rect.height).assertEqual(v.height);
        expect(rect.reason).assertEqual(v.reason);
      }
    });
  });

  describe('conformance: HMAC', () => {
    it('hmac_vectors_match', 0, () => {
      expect(HMAC_VECTORS.length > 0).assertTrue();
      for (const v of HMAC_VECTORS) {
        const expectMac = v.mac;
        if (v.mode === 'password') {
          const data = concat(hexToBytes(v.nonceC), hexToBytes(v.nonceS));
          const got = Hmac.hmacSha256(Utf8.encode(v.password), data);
          expect(bytesToHex(got)).assertEqual(expectMac);
        } else if (v.mode === 'account') {
          // 转录格式与 SessionAuth.proof 一致：角色标签 || SESSION_HELLO || SERVER_HELLO。
          // 生产实现走 @ohos cryptoFramework（本地单测环境没有设备加密能力），
          // 所以这里用纯 ArkTS 实现校验向量本身与转录布局；真实设备上的 HMAC 走
          // 应用登录握手（登录成功即证明 cryptoFramework 路径可用）。
          const route = SessionRoute.of(v.route);
          const sessionHello = Proto.sessionHello(hexToBytes(v.clientId), hexToBytes(v.nonceC), route);
          const serverHello = Proto.serverHello(new ServerHello(1, v.width, v.height, 0, hexToBytes(v.nonceS)));
          const roleTag = v.role === 'host'
            ? Utf8.encode('LRC/session/v1/host')
            : Utf8.encode('LRC/session/v1/controller');
          const transcript = concat(concat(roleTag, sessionHello), serverHello);
          const got = Hmac.hmacSha256(Utf8.encode(v.secret), transcript);
          expect(bytesToHex(got)).assertEqual(expectMac);
        } else {
          throw new Error(v.name + ': 未知 mode ' + v.mode);
        }
      }
    });
  });

  describe('conformance: 非法输入', () => {
    it('invalid_vectors_are_rejected', 0, () => {
      expect(INVALID_VECTORS.length > 0).assertTrue();
      for (const v of INVALID_VECTORS) {
        let rejected = false;
        try {
          const msg = Proto.parse(hexToBytes(v.hex));
          rejected = msg.kind === IncomingKind.UNKNOWN;
        } catch (e) {
          rejected = true;
        }
        expect(rejected).assertTrue();
      }
    });
  });
}
// ---------------------------------------------------------------- 纯 ArkTS HMAC

/**
 * 纯 ArkTS SHA-256 / HMAC-SHA256，仅用于本地单测校验 conformance 向量。
 *
 * 生产路径是设备侧的 @ohos cryptoFramework（见 net/SessionAuth.ets）；本地单测
 * 跑在 PC 的类 Node 环境里没有该模块，因此用一个已用 RFC 4231 测试用例核对过的
 * 纯实现来验证向量数据与转录布局，避免"向量写错却三端都通过"的假绿。
 */
class Hmac {
  private static readonly K: number[] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
  ];

  private static rotr(x: number, n: number): number {
    return ((x >>> n) | (x << (32 - n))) >>> 0;
  }

  static sha256(msg: Uint8Array): Uint8Array {
    const h: number[] = [
      0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    const total = ((msg.length + 9 + 63) >> 6) << 6;
    const padded = new Uint8Array(total);
    padded.set(msg);
    padded[msg.length] = 0x80;
    const bitLen = msg.length * 8;
    const hi = Math.floor(bitLen / 0x100000000);
    const lo = bitLen >>> 0;
    padded[total - 8] = (hi >>> 24) & 255;
    padded[total - 7] = (hi >>> 16) & 255;
    padded[total - 6] = (hi >>> 8) & 255;
    padded[total - 5] = hi & 255;
    padded[total - 4] = (lo >>> 24) & 255;
    padded[total - 3] = (lo >>> 16) & 255;
    padded[total - 2] = (lo >>> 8) & 255;
    padded[total - 1] = lo & 255;

    const w: number[] = [];
    for (let i = 0; i < 64; i++) {
      w.push(0);
    }
    for (let off = 0; off < total; off += 64) {
      for (let t = 0; t < 16; t++) {
        const p = off + t * 4;
        w[t] = ((padded[p] << 24) | (padded[p + 1] << 16) | (padded[p + 2] << 8) | padded[p + 3]) >>> 0;
      }
      for (let t = 16; t < 64; t++) {
        const x15 = w[t - 15];
        const x2 = w[t - 2];
        const s0 = (Hmac.rotr(x15, 7) ^ Hmac.rotr(x15, 18) ^ (x15 >>> 3)) >>> 0;
        const s1 = (Hmac.rotr(x2, 17) ^ Hmac.rotr(x2, 19) ^ (x2 >>> 10)) >>> 0;
        w[t] = (w[t - 16] + s0 + w[t - 7] + s1) >>> 0;
      }
      let a = h[0];
      let b = h[1];
      let c = h[2];
      let d = h[3];
      let e = h[4];
      let f = h[5];
      let g = h[6];
      let hh = h[7];
      for (let t = 0; t < 64; t++) {
        const s1 = (Hmac.rotr(e, 6) ^ Hmac.rotr(e, 11) ^ Hmac.rotr(e, 25)) >>> 0;
        const ch = ((e & f) ^ (~e & g)) >>> 0;
        const t1 = (hh + s1 + ch + Hmac.K[t] + w[t]) >>> 0;
        const s0 = (Hmac.rotr(a, 2) ^ Hmac.rotr(a, 13) ^ Hmac.rotr(a, 22)) >>> 0;
        const maj = ((a & b) ^ (a & c) ^ (b & c)) >>> 0;
        const t2 = (s0 + maj) >>> 0;
        hh = g;
        g = f;
        f = e;
        e = (d + t1) >>> 0;
        d = c;
        c = b;
        b = a;
        a = (t1 + t2) >>> 0;
      }
      h[0] = (h[0] + a) >>> 0;
      h[1] = (h[1] + b) >>> 0;
      h[2] = (h[2] + c) >>> 0;
      h[3] = (h[3] + d) >>> 0;
      h[4] = (h[4] + e) >>> 0;
      h[5] = (h[5] + f) >>> 0;
      h[6] = (h[6] + g) >>> 0;
      h[7] = (h[7] + hh) >>> 0;
    }
    const out = new Uint8Array(32);
    for (let i = 0; i < 8; i++) {
      out[i * 4] = (h[i] >>> 24) & 255;
      out[i * 4 + 1] = (h[i] >>> 16) & 255;
      out[i * 4 + 2] = (h[i] >>> 8) & 255;
      out[i * 4 + 3] = h[i] & 255;
    }
    return out;
  }

  static hmacSha256(key: Uint8Array, data: Uint8Array): Uint8Array {
    let k = key;
    if (key.length > 64) {
      k = Hmac.sha256(key);
    }
    const block = new Uint8Array(64);
    block.set(k);
    const ipad = new Uint8Array(64);
    const opad = new Uint8Array(64);
    for (let i = 0; i < 64; i++) {
      ipad[i] = block[i] ^ 0x36;
      opad[i] = block[i] ^ 0x5c;
    }
    const inner = new Uint8Array(64 + data.length);
    inner.set(ipad);
    inner.set(data, 64);
    const innerHash = Hmac.sha256(inner);
    const outer = new Uint8Array(64 + 32);
    outer.set(opad);
    outer.set(innerHash, 64);
    return Hmac.sha256(outer);
  }
}

