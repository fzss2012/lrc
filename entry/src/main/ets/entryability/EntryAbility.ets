import { AbilityConstant, ConfigurationConstant, UIAbility, Want } from '@kit.AbilityKit';
import { hilog } from '@kit.PerformanceAnalysisKit';
import { window } from '@kit.ArkUI';

const DOMAIN = 0x0000;

/**
 * 入口 Ability。
 *
 * 调试用 Want 参数（对齐 Y:\pico-desktop 的调试 extras 做法）：
 *   hdc shell aa start -a EntryAbility -b com.example.lrc  *       --es lrc.signal 10.0.2.2:7801 --es lrc.room 1234 --es lrc.password 1234
 * 带上就自动直连（跳过账号登录），用于本机联调。
 */
export default class EntryAbility extends UIAbility {
  onCreate(want: Want, launchParam: AbilityConstant.LaunchParam): void {
    try {
      this.context.getApplicationContext().setColorMode(ConfigurationConstant.ColorMode.COLOR_MODE_NOT_SET);
    } catch (err) {
      hilog.error(DOMAIN, 'lrc', 'Failed to set colorMode. Cause: %{public}s', JSON.stringify(err));
    }
    this.captureDebugExtras(want);
    hilog.info(DOMAIN, 'lrc', '%{public}s', 'Ability onCreate');
  }

  onNewWant(want: Want, launchParam: AbilityConstant.LaunchParam): void {
    this.captureDebugExtras(want);
  }

  private captureDebugExtras(want: Want): void {
    const params = want.parameters;
    if (params === undefined) {
      return;
    }
    const signal = params['lrc.signal'];
    if (typeof signal === 'string' && (signal as string).length > 0) {
      AppStorage.setOrCreate<string>('lrc.signal', signal as string);
    }
    const room = params['lrc.room'];
    if (typeof room === 'string' && (room as string).length > 0) {
      AppStorage.setOrCreate<string>('lrc.room', room as string);
    }
    const password = params['lrc.password'];
    if (typeof password === 'string' && (password as string).length > 0) {
      AppStorage.setOrCreate<string>('lrc.password', password as string);
    }
    const dbgAccount = params['lrc.account'];
    if (typeof dbgAccount === 'string' && (dbgAccount as string).length > 0) {
      AppStorage.setOrCreate<string>('lrc.account', dbgAccount as string);
    }
    const dbgPassword = params['lrc.password'];
    if (typeof dbgPassword === 'string' && (dbgPassword as string).length > 0) {
      AppStorage.setOrCreate<string>('lrc.autoLoginPassword', dbgPassword as string);
    }
    const nativeRender = params['lrc.native'];
    if (typeof nativeRender === 'string' && (nativeRender as string).length > 0) {
      AppStorage.setOrCreate<string>('lrc.native', nativeRender as string);
    }
    const role = params['lrc.role'];
    if (typeof role === 'string' && (role as string).length > 0) {
      AppStorage.setOrCreate<string>('lrc.role', role as string);
    }
    const hostRoom = params['lrc.hostroom'];
    if (typeof hostRoom === 'string' && (hostRoom as string).length > 0) {
      AppStorage.setOrCreate<string>('lrc.hostroom', hostRoom as string);
    }
  }

  onDestroy(): void {
    hilog.info(DOMAIN, 'lrc', '%{public}s', 'Ability onDestroy');
  }

  onWindowStageCreate(windowStage: window.WindowStage): void {
    hilog.info(DOMAIN, 'lrc', '%{public}s', 'Ability onWindowStageCreate');
    windowStage.loadContent('pages/Index', (err) => {
      if (err.code) {
        hilog.error(DOMAIN, 'lrc', 'Failed to load the content. Cause: %{public}s', JSON.stringify(err));
        return;
      }
      hilog.info(DOMAIN, 'lrc', 'Succeeded in loading the content.');
    });
  }

  onWindowStageDestroy(): void {
    hilog.info(DOMAIN, 'lrc', '%{public}s', 'Ability onWindowStageDestroy');
  }

  onForeground(): void {
    hilog.info(DOMAIN, 'lrc', '%{public}s', 'Ability onForeground');
  }

  onBackground(): void {
    hilog.info(DOMAIN, 'lrc', '%{public}s', 'Ability onBackground');
  }
}
