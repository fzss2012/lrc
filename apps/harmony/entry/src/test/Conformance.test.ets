/**
 * 三端一致性测试（conformance）：读取 spec/vectors 生成的同一组向量
 * （Rust = crates/lrc-conformance，PICO = ConformanceVectorsTest.kt，Harmony = 本测试）。
 *
 * 覆盖 Phase 0 要求的三块：caps + 窗口 + HMAC，外加非法输入必须被拒绝。
 * 向量文件由 scripts/gen-vectors-ets.mjs 生成，CI 会校验生成结果与 spec/vectors 一致。
 */
import { describe, it, expect } from '@ohos/hypium';
import {
  IncomingKind, MsgType, Proto, ServerHello, SessionRoute
} from '../main/ets/net/Proto';
import { SessionAuth } from '../main/ets/net/SessionAuth';
import {
  CAPS_VECTORS, CAPTURE_RECT_VECTORS, HMAC_VECTORS, INVALID_VECTORS, WINDOW_LIST_VECTORS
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
      // 本端移动主控端：窗口 + 多屏 + 帧率提示，无视频/音频（被控端不会启动编码器）
      const caps = Proto.mobileControllerCaps(60);
      const payload = Proto.clientCaps(caps);
      expect(payload[0]).assertEqual(MsgType.CLIENT_CAPS);
      expect(payload.length).assertEqual(11);
      expect(bytesToHex(payload)).assertEqual('08030100003c0040000700');
      expect(caps.windowMode()).assertTrue();
      expect(caps.audioOpus()).assertFalse();
      expect(caps.preferredVideoCodec()).assertEqual(0);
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
          const got = SessionAuth.hmacBytes(SessionAuth.utf8(v.password), data);
          expect(bytesToHex(got)).assertEqual(expectMac);
        } else if (v.mode === 'account') {
          const route = SessionRoute.of(v.route);
          const sessionHello = Proto.sessionHello(hexToBytes(v.clientId), hexToBytes(v.nonceC), route);
          const serverHello = Proto.serverHello(new ServerHello(1, v.width, v.height, 0, hexToBytes(v.nonceS)));
          const got = v.role === 'host'
            ? SessionAuth.hostProof(v.secret, sessionHello, serverHello)
            : SessionAuth.controllerProof(v.secret, sessionHello, serverHello);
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
