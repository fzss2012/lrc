import { describe, it, expect } from '@ohos/hypium';
import { InputEvent } from '../main/ets/net/Proto';
import { StreamPointer, StreamViewport } from '../main/ets/pages/StreamViewport';

export default function streamViewportTest() {
  describe('主控画布与触摸', () => {
    it('portrait_landscape_and_ime_keep_the_same_target', 0, () => {
      for (const size of [[360, 718], [804, 308], [804, 104], [360, 288], [1216, 760]]) {
        const view = new StreamViewport(size[0], size[1], 1920, 1080);
        const px = view.localX(1312.5);
        const py = view.localY(759.5);
        expect(view.contains(px, py)).assertTrue();
        expect(view.remoteX(px)).assertEqual(1312);
        expect(view.remoteY(py)).assertEqual(759);
        expect(view.localX(960)).assertEqual(size[0] / 2);
        expect(view.localY(540)).assertEqual(size[1] / 2);
      }
    });

    it('no_click_in_bars_or_during_zero_size_layout', 0, () => {
      const pointer = new StreamPointer();
      expect(pointer.down(new StreamViewport(360, 720, 1920, 1080), 1, 90, 50).length).assertEqual(0);
      expect(pointer.down(new StreamViewport(720, 300, 1080, 1920), 2, 50, 100).length).assertEqual(0);
      expect(pointer.down(new StreamViewport(720, 0, 960, 600), 3, 0, 0).length).assertEqual(0);
      expect(pointer.down(new StreamViewport(720, 300, 0, 0), 4, 1, 1).length).assertEqual(0);
      expect(pointer.release().length).assertEqual(0);
    });

    it('only_primary_finger_can_drag', 0, () => {
      const view = new StreamViewport(840, 360, 1920, 1080);
      const pointer = new StreamPointer();
      const events = pointer.down(view, 7, 420, 180);
      expect(events.length).assertEqual(2);
      expect(events[0].kind).assertEqual(InputEvent.KIND_MOUSE_MOVE);
      expect(events[0].x).assertEqual(960);
      expect(events[0].y).assertEqual(540);
      expect(events[1].down).assertTrue();
      expect(pointer.down(view, 9, 421, 181).length).assertEqual(0);
      expect(pointer.move(view, 9, 590, 200).length).assertEqual(0);
      expect(pointer.activeId()).assertEqual(7);
      const edge = pointer.move(view, 7, 850, -10)[0];
      expect(edge.x).assertEqual(1919);
      expect(edge.y).assertEqual(0);
      const up = pointer.release()[0];
      expect(up.kind).assertEqual(InputEvent.KIND_MOUSE_BUTTON);
      expect(up.down).assertFalse();
      expect(up.x).assertEqual(1919);
      expect(up.y).assertEqual(0);
    });

    it('resize_or_cancel_releases_once_and_ignores_late_moves', 0, () => {
      const before = new StreamViewport(360, 720, 1600, 900);
      const after = new StreamViewport(720, 360, 1600, 900);
      const pointer = new StreamPointer();
      pointer.down(before, 2, 180, 360);
      const release = pointer.release();
      expect(release.length).assertEqual(1);
      expect(release[0].down).assertFalse();
      expect(pointer.move(after, 2, 110, 80).length).assertEqual(0);
      expect(pointer.release().length).assertEqual(0);
      expect(pointer.down(after, 2, 360, 180).length).assertEqual(2);
    });
  });
}
