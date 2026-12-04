/**
 * 被控端输入回放。
 *
 * **HarmonyOS 的硬约束（务必和产品对齐）**：
 *   1. 公开 SDK 里没有「向其他应用注入输入」的接口：`@ohos.multimodalInput.inputEvent`
 *      不导出 injectEvent，ohos.permission.INJECT_EVENTS 也不在第三方可用权限清单里。
 *   2. 唯一合法通路是**无障碍扩展**（AccessibilityExtensionAbility +
 *      AccessibilityExtensionContext.injectGestureSync），由用户在系统设置里手动开启该服务。
 *      它只覆盖手势级注入（点击/滑动），键盘文本输入需要 root/系统签名。
 *   3. 所以普通签名的应用能做到「看屏 + 收输入事件」，但「真的动到别的应用」需要
 *      系统权限或无障碍扩展两条路之一。
 *
 * 本文件把「注入」抽成接口：默认实现是 NullInputSink（只做统计与 UI 回显），
 * 需要真正注入时换成 AccessibilityInputSink（见文档，属后续里程碑）。
 */
import { InputEvent } from './Proto';

export interface InputSink {
  handle(event: InputEvent): void;
  /** 最近一条输入的可读描述（UI 回显用）。 */
  lastText(): string;
  count(): number;
}

/** 默认实现：只统计/回显，不注入（未获系统能力时的安全缺省）。 */
export class NullInputSink implements InputSink {
  private last: string = '';
  private total: number = 0;

  handle(event: InputEvent): void {
    this.total += 1;
    if (event.kind === InputEvent.KIND_MOUSE_MOVE) {
      this.last = '移动 (' + event.x + ',' + event.y + ')';
    } else if (event.kind === InputEvent.KIND_MOUSE_BUTTON) {
      this.last = (event.down ? '按下' : '抬起') + ' 键' + event.button + ' (' + event.x + ',' + event.y + ')';
    } else {
      this.last = '滚轮 (' + event.dx + ',' + event.dy + ')';
    }
  }

  lastText(): string {
    return this.last;
  }

  count(): number {
    return this.total;
  }
}
