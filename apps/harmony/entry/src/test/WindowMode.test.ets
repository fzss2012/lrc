/**
 * 窗口模式协议 + UTF-8 单元测试（本地运行，不依赖设备）。
 *
 * 窗口模式 4 条消息：WINDOW_LIST(0x33) / SELECT_WINDOW(0x34) / CAPTURE_RECT(0x35) / FRAME_RATE(0x36)
 * 这层最容易错的是：变长标题（u16 长度 + UTF-8）、flags 位含义、u32 窗口 id、视口合法性判定。
 */
import { describe, it, expect } from '@ohos/hypium';
import { ByteWriter } from '../main/ets/net/Wire';
import {
  CaptureRectInfo, IncomingKind, MsgType, Proto, WindowFlags, WindowInfo, WindowTopic
} from '../main/ets/net/Proto';
import { Utf8 } from '../main/ets/net/Utf8';
import { WindowSelection } from '../main/ets/net/WindowSelection';

export default function windowModeTest() {
  describe('视口目标确认', () => {
    it('does_not_wait_for_a_noop_selection_on_earlier_hosts', 0, () => {
      const selection = new WindowSelection();
      let sent = 0;
      const send = (): boolean => { sent++; return true; };
      expect(selection.request(0, 0, send)).assertTrue();
      expect(selection.expire(5000)).assertFalse();
      expect(selection.confirmed()).assertEqual(0);
      expect(sent).assertEqual(0);
      expect(selection.request(7, 5000, send)).assertTrue();
      expect(selection.accept(CaptureRectInfo.REASON_SWITCH)).assertEqual(7);
      expect(selection.request(7, 6000, send)).assertTrue();
      expect(selection.expire(10000)).assertFalse();
      expect(sent).assertEqual(1);
    });

    it('waits_for_switch_even_if_previous_window_closes_first', 0, () => {
      const selection = new WindowSelection();
      const send = (): boolean => true;
      expect(selection.request(4, 0, send)).assertTrue();
      expect(selection.accept(CaptureRectInfo.REASON_SWITCH)).assertEqual(4);
      expect(selection.request(5, 80, send)).assertTrue();
      expect(selection.accept(CaptureRectInfo.REASON_DESKTOP)).assertEqual(-1);
      expect(selection.accept(CaptureRectInfo.REASON_MOVE)).assertEqual(-1);
      expect(selection.accept(CaptureRectInfo.REASON_OTHER)).assertEqual(-1);
      expect(selection.request(6, 200, send)).assertFalse();
      expect(selection.accept(CaptureRectInfo.REASON_SWITCH)).assertEqual(5);
      expect(selection.accept(CaptureRectInfo.REASON_MOVE)).assertEqual(5);
      expect(selection.accept(CaptureRectInfo.REASON_RESIZE)).assertEqual(5);
      expect(selection.accept(CaptureRectInfo.REASON_DESKTOP)).assertEqual(0);
    });

    it('after_timeout_requires_explicit_desktop_before_another_window', 0, () => {
      const selection = new WindowSelection();
      const send = (): boolean => true;
      expect(selection.request(7, 10, send)).assertTrue();
      expect(selection.expire(3009)).assertFalse();
      expect(selection.expire(3010)).assertTrue();
      expect(selection.accept(CaptureRectInfo.REASON_DESKTOP)).assertEqual(-1);
      expect(selection.request(8, 3100, send)).assertFalse();
      expect(selection.accept(CaptureRectInfo.REASON_SWITCH)).assertEqual(-1);
      expect(selection.request(0, 3200, send)).assertTrue();
      expect(selection.accept(CaptureRectInfo.REASON_SWITCH)).assertEqual(-1);
      expect(selection.accept(CaptureRectInfo.REASON_DESKTOP)).assertEqual(0);
      expect(selection.request(8, 3300, send)).assertTrue();
      expect(selection.accept(CaptureRectInfo.REASON_SWITCH)).assertEqual(8);
      expect(selection.request(0, 3400, (): boolean => false)).assertFalse();
      expect(selection.confirmed()).assertEqual(8);
    });
  });

  describe('Utf8 纯编解码', () => {
    it('ascii_roundtrip', 0, () => {
      const s = 'hello lrc';
      const bytes = Utf8.encode(s);
      expect(bytes.length).assertEqual(9);
      expect(Utf8.decode(bytes)).assertEqual(s);
    });

    it('chinese_roundtrip', 0, () => {
      const s = '记事本 — 无标题';
      const bytes = Utf8.encode(s);
      expect(bytes.length).assertEqual(s.length * 3 - 4); // '—' 与空格各 3/1 字节
      expect(Utf8.decode(bytes)).assertEqual(s);
    });

    it('emoji_surrogate_pair', 0, () => {
      const s = 'a\u{1F600}b';
      const bytes = Utf8.encode(s);
      expect(bytes.length).assertEqual(1 + 4 + 1);
      expect(Utf8.decode(bytes)).assertEqual(s);
    });
  });

  describe('SELECT_WINDOW 编码', () => {
    it('desktop_is_zero', 0, () => {
      const b = Proto.selectWindow(WindowTopic.DESKTOP);
      expect(b.length).assertEqual(5);
      expect(b[0]).assertEqual(MsgType.SELECT_WINDOW);
      expect(b[1]).assertEqual(0);
      expect(b[4]).assertEqual(0);
    });

    it('refresh_is_ffffffff_little_endian', 0, () => {
      const b = Proto.selectWindow(WindowTopic.REFRESH);
      expect(b[0]).assertEqual(MsgType.SELECT_WINDOW);
      expect(b[1]).assertEqual(0xff);
      expect(b[4]).assertEqual(0xff);
    });
  });

  describe('FRAME_RATE 编码与钳制', () => {
    it('normal', 0, () => {
      const b = Proto.frameRate(60);
      expect(b[0]).assertEqual(MsgType.FRAME_RATE);
      expect(b[1]).assertEqual(60);
      expect(b[2]).assertEqual(0);
    });

    it('clamp_low_and_high', 0, () => {
      expect(Proto.frameRate(0)[1]).assertEqual(1);
      expect(Proto.frameRate(999)[1]).assertEqual(120);
    });
  });

  describe('WINDOW_LIST 解析', () => {
    it('two_windows_with_flags_and_title', 0, () => {
      const w = new ByteWriter(128);
      w.u8(MsgType.WINDOW_LIST);
      w.u8(2);
      // 窗口 1：id=7, x=-10, y=20, w=800, h=600, flags=FOCUSED, title="记事本"
      w.u32(7);
      w.i32(-10);
      w.i32(20);
      w.u32(800);
      w.u32(600);
      w.u8(WindowFlags.FOCUSED);
      const title1 = Utf8.encode('记事本');
      w.u16(title1.length);
      w.bytes(title1);
      // 窗口 2：id=0xffffffff, 跨显示器, 标题空
      w.u32(0xffffffff);
      w.i32(0);
      w.i32(0);
      w.u32(100);
      w.u32(50);
      w.u8(WindowFlags.CROSS_DISPLAY | WindowFlags.MINIMIZED);
      w.u16(0);

      const msg = Proto.parse(w.toUint8Array());
      expect(msg.kind).assertEqual(IncomingKind.WINDOWS);
      expect(msg.windows.length).assertEqual(2);

      const a: WindowInfo = msg.windows[0];
      expect(a.id).assertEqual(7);
      expect(a.x).assertEqual(-10);
      expect(a.y).assertEqual(20);
      expect(a.width).assertEqual(800);
      expect(a.height).assertEqual(600);
      expect(a.isFocused()).assertTrue();
      expect(a.isMinimized()).assertFalse();
      expect(a.selectable()).assertTrue();
      expect(a.title).assertEqual('记事本');

      const b: WindowInfo = msg.windows[1];
      expect(b.id).assertEqual(0xffffffff);
      expect(b.isCrossDisplay()).assertTrue();
      expect(b.isMinimized()).assertTrue();
      expect(b.selectable()).assertFalse();   // 跨显示器不可选
      expect(b.title).assertEqual('');
    });
  });

  describe('CAPTURE_RECT 解析', () => {
    it('valid_rect', 0, () => {
      const w = new ByteWriter(32);
      w.u8(MsgType.CAPTURE_RECT);
      w.i32(100);
      w.i32(50);
      w.u32(1280);
      w.u32(720);
      w.u8(CaptureRectInfo.REASON_SWITCH);
      const msg = Proto.parse(w.toUint8Array());
      expect(msg.kind).assertEqual(IncomingKind.CAPTURE_RECT);
      const rect = msg.captureRect as CaptureRectInfo;
      expect(rect.originX).assertEqual(100);
      expect(rect.originY).assertEqual(50);
      expect(rect.width).assertEqual(1280);
      expect(rect.height).assertEqual(720);
      expect(rect.isValid()).assertTrue();
      expect(rect.reasonText()).assertEqual('切换窗口');
    });

    it('invalid_viewport_ignored', 0, () => {
      const rect = new CaptureRectInfo(0, 0, 0, 720, CaptureRectInfo.REASON_RESIZE);
      expect(rect.isValid()).assertFalse();
      const huge = new CaptureRectInfo(0, 0, 20000, 720, CaptureRectInfo.REASON_RESIZE);
      expect(huge.isValid()).assertFalse();
    });
  });

  describe('CURSOR_POS 解析', () => {
    it('position_and_visibility', 0, () => {
      const w = new ByteWriter(16);
      w.u8(MsgType.CURSOR_POS);
      w.i16(640);
      w.i16(-120);      // 允许负坐标（多显示器左侧）
      w.bool(true);
      const msg = Proto.parse(w.toUint8Array());
      expect(msg.kind).assertEqual(IncomingKind.CURSOR_POS);
      expect(msg.cursorX).assertEqual(640);
      expect(msg.cursorY).assertEqual(-120);
      expect(msg.cursorVisible).assertTrue();
    });

    it('hidden_cursor', 0, () => {
      const w = new ByteWriter(16);
      w.u8(MsgType.CURSOR_POS);
      w.i16(0);
      w.i16(0);
      w.bool(false);
      const msg = Proto.parse(w.toUint8Array());
      expect(msg.cursorVisible).assertFalse();
    });
  });

  describe('窗口 id 与保留值', () => {
    it('reserved_ids', 0, () => {
      expect(WindowTopic.DESKTOP).assertEqual(0);
      expect(WindowTopic.REFRESH).assertEqual(0xffffffff);
      expect(WindowTopic.MAX_COUNT).assertEqual(64);
    });
  });
}
