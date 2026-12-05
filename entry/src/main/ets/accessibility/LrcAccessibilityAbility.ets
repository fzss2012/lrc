import { AccessibilityExtensionAbility, AccessibilityExtensionContext, GesturePath } from '@kit.AccessibilityKit';
import { AccessibilityBridge, GestureInjector } from '../net/AccessibilityBridge';
import { LrcLog } from '../net/LrcLog';

/** ArkTS 不允许"带方法的对象字面量"，这里用显式类包一层。 */
class ContextGestureInjector implements GestureInjector {
  private ctx: AccessibilityExtensionContext;

  constructor(ctx: AccessibilityExtensionContext) {
    this.ctx = ctx;
  }

  injectGestureSync(path: GesturePath): void {
    this.ctx.injectGestureSync(path);
  }
}

/**
 * 无障碍扩展：用户在本机「设置 → 无障碍 → 已安装的服务」里启用后，
 * 本扩展就能把主控端发来的点击/滑动注入到其他应用（远控的"能操作"部分）。
 *
 * 注意：这是**用户显式授权**的能力；未启用时被控端仍可看屏，只是不能操作。
 */
export default class LrcAccessibilityAbility extends AccessibilityExtensionAbility {
  onConnect(): void {
    LrcLog.i('a11y: onConnect');
    AccessibilityBridge.attach(new ContextGestureInjector(this.context));
  }

  onDisconnect(): void {
    LrcLog.i('a11y: onDisconnect');
    AccessibilityBridge.detach();
  }
}
