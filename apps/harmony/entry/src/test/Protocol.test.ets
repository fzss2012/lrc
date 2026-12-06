/**
 * 协议层单元测试（本地运行，不依赖设备）。
 *
 * 覆盖最容易出错、且错了就连不上的三块：
 *   1. Wire：消息层小端读写
 *   2. UdpWire：可靠 UDP 大端线格式（分片/ACK/控制包）
 *   3. RelayEnvelope：relay 0x10/0x90 信封
 * 另加 BlockDiff（被控端块级差分的纯逻辑）。
 */
import { describe, it, expect } from '@ohos/hypium';
import { ByteReader, ByteWriter, ProtocolException } from '../main/ets/net/Wire';
import { Caps, CodecBits, FeatureBits, InputEvent, Proto } from '../main/ets/net/Proto';
import { mapInputToScreen } from '../main/ets/net/InputMapping';
import { UdpConst, UdpWire } from '../main/ets/net/UdpWire';
import { RelayEnvelope } from '../main/ets/net/RelayEnvelope';
import { BlockDiff } from '../main/ets/net/BlockDiff';

export default function protocolTest() {
  describe('Wire 小端编解码', () => {
    it('u16_u32_u64_roundtrip', 0, () => {
      const w = new ByteWriter(64);
      w.u16(0x1234);
      w.u32(0xdeadbeef);
      w.u64(0x1122334455667788);
      const buf = w.toUint8Array();
      const r = new ByteReader(buf);
      expect(r.u16()).assertEqual(0x1234);
      expect(r.u32()).assertEqual(0xdeadbeef);
      expect(r.u64()).assertEqual(0x1122334455667788);
    });

    it('little_endian_byte_order', 0, () => {
      const w = new ByteWriter(8);
      w.u32(0x11223344);
      const b = w.toUint8Array();
      // 小端：低位在前
      expect(b[0]).assertEqual(0x44);
      expect(b[1]).assertEqual(0x33);
      expect(b[2]).assertEqual(0x22);
      expect(b[3]).assertEqual(0x11);
    });

    it('i32_and_i16_signed', 0, () => {
      const w = new ByteWriter(8);
      w.i32(-2);
      w.i16(-300);
      const r = new ByteReader(w.toUint8Array());
      expect(r.i32()).assertEqual(-2);
      expect(r.i16()).assertEqual(-300);
    });

    it('bool_and_bytes', 0, () => {
      const w = new ByteWriter(16);
      w.bool(true);
      w.bool(false);
      w.bytes(new Uint8Array([9, 8, 7]));
      const r = new ByteReader(w.toUint8Array());
      expect(r.bool()).assertTrue();
      expect(r.bool()).assertFalse();
      const b = r.bytes(3);
      expect(b.length).assertEqual(3);
      expect(b[0]).assertEqual(9);
      expect(b[2]).assertEqual(7);
    });

    it('truncated_throws', 0, () => {
      const r = new ByteReader(new Uint8Array([1]));
      expect(r.u8()).assertEqual(1);
      let thrown = false;
      try {
        r.u8();
      } catch (e) {
        thrown = e instanceof ProtocolException;
      }
      expect(thrown).assertTrue();
    });
  });

  describe('UdpWire 大端线格式', () => {
    it('fragCount', 0, () => {
      expect(UdpWire.fragCount(0)).assertEqual(0);
      expect(UdpWire.fragCount(1)).assertEqual(1);
      expect(UdpWire.fragCount(UdpConst.MTU_PAYLOAD)).assertEqual(1);
      expect(UdpWire.fragCount(UdpConst.MTU_PAYLOAD + 1)).assertEqual(2);
      expect(UdpWire.fragCount(UdpConst.MTU_PAYLOAD * 3)).assertEqual(3);
    });

    it('data_fragment_header', 0, () => {
      const payload = new Uint8Array([0xaa, 0xbb, 0xcc]);
      const frag = UdpWire.dataFragment(0x01020304, 0x11223344, 2, 5, payload, 0, 3);
      expect(frag.length).assertEqual(UdpConst.DATA_HDR + 3);
      expect(frag[0]).assertEqual(UdpConst.TYPE_DATA);
      // 大端：connId
      expect(frag[1]).assertEqual(0x01);
      expect(frag[4]).assertEqual(0x04);
      // seq
      expect(frag[5]).assertEqual(0x11);
      expect(frag[8]).assertEqual(0x44);
      // frag / fcnt / len
      expect(UdpWire.readU16(frag, 9)).assertEqual(2);
      expect(UdpWire.readU16(frag, 11)).assertEqual(5);
      expect(UdpWire.readU16(frag, 13)).assertEqual(3);
      expect(frag[UdpConst.DATA_HDR]).assertEqual(0xaa);
      expect(frag[UdpConst.DATA_HDR + 2]).assertEqual(0xcc);
    });

    it('ack_packet_layout', 0, () => {
      const missing = [1, 7, 9];
      const ack = UdpWire.ackPacket(7, 100, 0x80000001, 3, 42, missing);
      expect(ack[0]).assertEqual(UdpConst.TYPE_ACK);
      expect(ack.length).assertEqual(UdpConst.ACK_HDR + missing.length * 2);
      expect(UdpWire.readU32(ack, 5)).assertEqual(100);
      expect(UdpWire.readU32(ack, 9)).assertEqual(0x80000001);
      expect(UdpWire.readU16(ack, 13)).assertEqual(3);
      expect(UdpWire.readU32(ack, 15)).assertEqual(42);
      expect(ack[19]).assertEqual(3);
      expect(UdpWire.readU16(ack, 20)).assertEqual(1);
      expect(UdpWire.readU16(ack, 22)).assertEqual(7);
      expect(UdpWire.readU16(ack, 24)).assertEqual(9);
    });

    it('control_packet', 0, () => {
      const ping = UdpWire.controlPacket(UdpConst.TYPE_PING, 5, 77);
      expect(ping.length).assertEqual(UdpConst.CTRL_LEN);
      expect(ping[0]).assertEqual(UdpConst.TYPE_PING);
      expect(UdpWire.readU32(ping, 5)).assertEqual(77);
    });

    it('seq_lt_wraparound', 0, () => {
      expect(UdpWire.seqLt(1, 2)).assertTrue();
      expect(UdpWire.seqLt(2, 1)).assertFalse();
      // 回绕：0xffffffff 的下一个是 0
      expect(UdpWire.seqLt(0xffffffff, 0)).assertTrue();
      expect(UdpWire.seqLt(0, 0xffffffff)).assertFalse();
    });
  });

  describe('RelayEnvelope 中继信封', () => {
    it('wrap_header', 0, () => {
      const inner = new Uint8Array([1, 2, 3]);
      const out = RelayEnvelope.wrap(inner);
      expect(out.length).assertEqual(inner.length + RelayEnvelope.HEADER);
      expect(out[0]).assertEqual(RelayEnvelope.RELAY_OUT);
      // dst_tag 恒为 0
      expect(out[1]).assertEqual(0);
      expect(out[4]).assertEqual(0);
      expect(out[5]).assertEqual(1);
    });

    it('unwrap_roundtrip', 0, () => {
      const inner = new Uint8Array([0xaa, 0xbb]);
      const wrapped = RelayEnvelope.wrap(inner);
      // 模拟 relay 换成 0x90 入站信封
      const inbound = wrapped.slice();
      inbound[0] = RelayEnvelope.RELAY_IN;
      const out = RelayEnvelope.unwrap(inbound);
      expect(out !== null).assertTrue();
      if (out !== null) {
        expect(out.length).assertEqual(2);
        expect(out[0]).assertEqual(0xaa);
      }
    });

    it('unwrap_non_envelope_returns_null', 0, () => {
      expect(RelayEnvelope.unwrap(new Uint8Array([0x01, 0, 0, 0, 0, 9]))).assertNull();
      expect(RelayEnvelope.unwrap(new Uint8Array([0x90]))).assertNull();
    });
  });

  describe('BlockDiff 块级差分', () => {
    it('tile_count', 0, () => {
      const t = BlockDiff.tileCount(595, 1280, 64);
      expect(t[0]).assertEqual(10);   // ceil(595/64)=10
      expect(t[1]).assertEqual(20);   // ceil(1280/64)=20
    });

    it('tile_rect_last_column_partial', 0, () => {
      // 595 宽、10 列：最后一列只有 595-9*64=19 像素
      const r = BlockDiff.tileRect(9, 10, 64, 595, 1280);
      expect(r[0]).assertEqual(576);
      expect(r[2]).assertEqual(19);
      expect(r[3]).assertEqual(64);
    });

    it('changed_detects_single_pixel', 0, () => {
      const w = 64;
      const h = 64;
      const a = new Uint8Array(w * h * 4);
      const b = new Uint8Array(w * h * 4);
      expect(BlockDiff.changed(a, b, w, 0, 0, 64, 64)).assertFalse();
      b[(10 * w + 10) * 4] = 1;
      expect(BlockDiff.changed(a, b, w, 0, 0, 64, 64)).assertTrue();
    });

    it('changed_null_prev_is_true', 0, () => {
      const a = new Uint8Array(16);
      expect(BlockDiff.changed(a, null, 2, 0, 0, 2, 2)).assertTrue();
    });

    it('to_bgra_block_swaps_channels', 0, () => {
      // 1x1 RGBA = (10, 20, 30, 40) → BGRA = (30, 20, 10, 40)
      const rgba = new Uint8Array([10, 20, 30, 40]);
      const bgra = BlockDiff.toBgraBlock(rgba, 1, 0, 0, 1, 1);
      expect(bgra[0]).assertEqual(30);
      expect(bgra[1]).assertEqual(20);
      expect(bgra[2]).assertEqual(10);
      expect(bgra[3]).assertEqual(40);
    });

    it('to_bgra_block_offset', 0, () => {
      // 2x2 帧，取右下角 1x1（像素 (1,1)）
      const rgba = new Uint8Array(16);
      rgba[(1 * 2 + 1) * 4] = 1;      // R
      rgba[(1 * 2 + 1) * 4 + 2] = 3;  // B
      const bgra = BlockDiff.toBgraBlock(rgba, 2, 1, 1, 1, 1);
      expect(bgra[0]).assertEqual(3); // B
      expect(bgra[2]).assertEqual(1); // R
    });
  });

  describe('能力协商（账号被控 VIEW_ONLY）', () => {
    it('mobile_host_declares_view_only', 0, () => {
      const caps = Caps.mobileHostViewOnly(30, 1280);
      expect(caps.viewOnly()).assertTrue();
      expect(caps.windowMode()).assertFalse();
      expect(caps.audioOpus()).assertFalse();
      expect(caps.preferredVideoCodec()).assertEqual(0);
      expect(caps.codecMask).assertEqual(CodecBits.BLOCKS);
      expect(caps.features).assertEqual(FeatureBits.VIEW_ONLY);
    });

    it('host_caps_roundtrip', 0, () => {
      const caps = Caps.mobileHostViewOnly(15, 1280);
      const msg = Proto.hostCaps(caps);
      expect(msg[0]).assertEqual(0x09);
      expect(msg.length).assertEqual(11);
      const parsed = Proto.readCaps(msg);
      expect(parsed === null).assertFalse();
      const got = parsed as Caps;
      expect(got.features).assertEqual(caps.features);
      expect(got.maxFps).assertEqual(caps.maxFps);
      expect(got.maxBlockSize).assertEqual(caps.maxBlockSize);
      expect(got.codecMask).assertEqual(caps.codecMask);
      expect(got.audioMask).assertEqual(caps.audioMask);
      expect(got.viewOnly()).assertTrue();
    });

    it('read_caps_rejects_short_payload', 0, () => {
      expect(Proto.readCaps(new Uint8Array([0x08])) === null).assertTrue();
      expect(Proto.readCaps(new Uint8Array(0)) === null).assertTrue();
    });

    it('mobile_controller_has_no_view_only', 0, () => {
      const caps = Caps.mobileController(60);
      expect(caps.viewOnly()).assertFalse();
      expect(caps.windowMode()).assertTrue();
      expect(caps.supports(FeatureBits.FRAME_RATE_HINT)).assertTrue();
    });

    it('mobile_host_with_input_has_no_view_only', 0, () => {
      const caps = Caps.mobileHost(true, 30, 1280);
      expect(caps.viewOnly()).assertFalse();
      expect(caps.features).assertEqual(0);
      expect(caps.codecMask).assertEqual(CodecBits.BLOCKS);
      const viewOnly = Caps.mobileHost(false, 30, 1280);
      expect(viewOnly.viewOnly()).assertTrue();
      expect(viewOnly.features).assertEqual(FeatureBits.VIEW_ONLY);
    });
  });

  describe('输入坐标映射（帧空间 → 物理屏幕）', () => {
    it('mouse_button_scales_to_physical', 0, () => {
      const event = mapInputToScreen(InputEvent.mouseButton(0, true, 500, 1000), 1000, 2000, 2000, 4000);
      expect(event.kind).assertEqual(InputEvent.KIND_MOUSE_BUTTON);
      expect(event.button).assertEqual(0);
      expect(event.down).assertTrue();
      expect(event.x).assertEqual(1000);
      expect(event.y).assertEqual(2000);
    });

    it('clamps_out_of_screen_coordinates', 0, () => {
      const event = mapInputToScreen(InputEvent.mouseMove(-10, 5000), 1000, 2000, 2000, 4000);
      expect(event.x).assertEqual(0);
      expect(event.y).assertEqual(3999);
    });

    it('wheel_keeps_delta_and_maps_point', 0, () => {
      const event = mapInputToScreen(InputEvent.wheel(3, -4, 250, 500), 1000, 2000, 2000, 4000);
      expect(event.kind).assertEqual(InputEvent.KIND_WHEEL);
      expect(event.dx).assertEqual(3);
      expect(event.dy).assertEqual(-4);
      expect(event.x).assertEqual(500);
      expect(event.y).assertEqual(1000);
    });
  });
}
