import { common } from '@kit.AbilityKit';
import { KeyboardAvoidMode, UIContext, window } from '@kit.ArkUI';
import { LrcLog } from '../net/LrcLog';

/** Index 的多个页面共用一个主窗口。只在主控串流期间更改方向和输入法避让。 */
export class StreamDisplay {
  private main: window.Window | null = null;
  private original: window.Orientation = window.Orientation.UNSPECIFIED;
  private previousAvoid: KeyboardAvoidMode = KeyboardAvoidMode.OFFSET;
  private active: boolean = false;
  private changes: Promise<void> = Promise.resolve();

  enter(ui: UIContext, context: common.UIAbilityContext, onFailure: () => void): void {
    if (this.active) {
      return;
    }
    this.active = true;
    this.previousAvoid = ui.getKeyboardAvoidMode();
    ui.setKeyboardAvoidMode(KeyboardAvoidMode.RESIZE);
    this.rotate(context, window.Orientation.AUTO_ROTATION_UNSPECIFIED, onFailure);
  }

  rotate(context: common.UIAbilityContext, mode: window.Orientation, onFailure: () => void): void {
    if (!this.active) {
      return;
    }
    // 串行执行，快速旋转后立即退出也保证最后一次写入为恢复原方向。
    this.changes = this.changes.then(async () => {
      if (this.main === null) {
        const main = await window.getLastWindow(context);
        this.original = main.getPreferredOrientation();
        this.main = main;
      }
      await this.main.setPreferredOrientation(mode);
    }).catch((e: Error) => {
      LrcLog.w('stream: 旋转窗口失败 ' + e.message);
      if (this.active) {
        onFailure();
      }
    });
  }

  leave(ui: UIContext): void {
    if (!this.active) {
      return;
    }
    this.active = false;
    ui.setKeyboardAvoidMode(this.previousAvoid);
    this.changes = this.changes.then(async () => {
      const main = this.main;
      this.main = null;
      if (main !== null) {
        await main.setPreferredOrientation(this.original);
      }
    }).catch((e: Error) => {
      LrcLog.w('stream: 恢复窗口方向失败 ' + e.message);
    });
  }
}
