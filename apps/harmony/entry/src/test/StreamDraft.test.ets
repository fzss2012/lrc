import { describe, expect, it } from '@ohos/hypium';
import { StreamDraft } from '../main/ets/pages/StreamDraft';

export default function streamDraftTest() {
  describe('远端文字草稿', () => {
    it('success_keeps_new_text_even_with_an_identical_prefix', 0, () => {
      const draft = new StreamDraft();
      draft.text = '甲';
      const sending = draft.take();
      expect(draft.text).assertEqual('');
      draft.text = '甲乙';
      expect(sending).assertEqual('甲');
      expect(draft.take()).assertEqual('甲乙');
    });

    it('failure_during_composition_waits_for_explicit_recovery', 0, () => {
      const draft = new StreamDraft();
      draft.text = '甲';
      const sending = draft.take();
      draft.failed(sending, true);
      expect(draft.text).assertEqual('');
      draft.text = '乙';
      expect(draft.take()).assertEqual('');
      expect(draft.text).assertEqual('乙');
      draft.restore();
      expect(draft.take()).assertEqual('甲乙');
      expect(draft.recovery).assertEqual('');
    });

    it('discard_failed_submission_keeps_new_text', 0, () => {
      const draft = new StreamDraft();
      draft.text = '旧文字';
      const sending = draft.take();
      draft.text = '新文字';
      draft.failed(sending, false);
      expect(draft.text).assertEqual('新文字');
      expect(draft.recovery).assertEqual('旧文字');
      draft.recovery = '';
      expect(draft.take()).assertEqual('新文字');
    });

    it('failure_returns_to_original_idle_draft_only', 0, () => {
      const windowDraft = new StreamDraft();
      const desktop = new StreamDraft();
      windowDraft.text = '窗口';
      const sending = windowDraft.take();
      desktop.text = '桌面';
      windowDraft.failed(sending, false);
      expect(windowDraft.text).assertEqual('窗口');
      expect(windowDraft.recovery).assertEqual('');
      expect(desktop.text).assertEqual('桌面');
    });
  });
}
