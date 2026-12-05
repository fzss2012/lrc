/**
 * 无障碍注入桥。
 *
 * HarmonyOS 第三方应用**没有**系统级输入注入权限（`INJECT_EVENTS` 不在可申请清单里），
 * 唯一合法通路是「无障碍扩展」：
 *   - App 内声明 `AccessibilityExtensionAbility`（module.json5 里 type=accessibility）
 *   - 用户在 设置 → 无障碍 里手动启用本服务
 *   - 启用后系统回调 `onConnect()`，我们拿到 `AccessibilityExtensionContext`
 *   - 主控端发来的 INPUT_EVENT 转成 `GesturePath` 调 `injectGestureSync` 注入到**其他应用**
 *
 * 限制（务必与产品对齐）：
 *   - 只能注入**手势**（点击/长按/滑动），不能注入键盘文本、滚轮、右键
 *   - 用户必须手动开启，且系统设置页会显示"无障碍服务"提示
 *   - 未开启时自动回退到"只回显不注入"（NullInputSink）
 */
import { GesturePath, GesturePoint } from '@kit.AccessibilityKit';
import { LrcLog } from './LrcLog';

/** 无障碍扩展注册进来的上下文能力（只保留我们用到的方法，便于单测/降级）。 */
export interface GestureInjector {
  injectGestureSync(gesturePath: GesturePath): void;
}

export class AccessibilityBridge {
  private static injector: GestureInjector | null = null;
  private static lastError: string = '';

  /** 由 AccessibilityExtensionAbility.onConnect() 调用。 */
  static attach(injector: GestureInjector): void {
    AccessibilityBridge.injector = injector;
    LrcLog.i('a11y: 无障碍注入已就绪（用户已启用服务）');
  }

  /** 由 AccessibilityExtensionAbility.onDisconnect() 调用。 */
  static detach(): void {
    AccessibilityBridge.injector = null;
    LrcLog.i('a11y: 无障碍注入已断开');
  }

  static isReady(): boolean {
    return AccessibilityBridge.injector !== null;
  }

  static errorText(): string {
    return AccessibilityBridge.lastError;
  }

  /** 点击（tap）：同点两帧、短时长。 */
  static tap(x: number, y: number): boolean {
    const path = new GesturePath(100);
    path.points = [new GesturePoint(x, y), new GesturePoint(x, y)];
    return AccessibilityBridge.inject(path);
  }

  /** 长按（按住不放）。 */
  static longPress(x: number, y: number, durationMs: number): boolean {
    const path = new GesturePath(Math.max(300, Math.min(3000, durationMs)));
    path.points = [new GesturePoint(x, y), new GesturePoint(x, y)];
    return AccessibilityBridge.inject(path);
  }

  /** 拖动/滑动：起终点 + 中间点。 */
  static swipe(x1: number, y1: number, x2: number, y2: number, durationMs: number): boolean {
    const path = new GesturePath(Math.max(50, Math.min(3000, durationMs)));
    const midX = Math.round((x1 + x2) / 2);
    const midY = Math.round((y1 + y2) / 2);
    path.points = [new GesturePoint(x1, y1), new GesturePoint(midX, midY), new GesturePoint(x2, y2)];
    return AccessibilityBridge.inject(path);
  }

  private static inject(path: GesturePath): boolean {
    const injector = AccessibilityBridge.injector;
    if (injector === null) {
      AccessibilityBridge.lastError = '无障碍服务未启用';
      return false;
    }
    try {
      injector.injectGestureSync(path);
      return true;
    } catch (e) {
      AccessibilityBridge.lastError = '注入失败：' + (e as Error).message;
      LrcLog.e('a11y: ' + AccessibilityBridge.lastError);
      return false;
    }
  }
}
