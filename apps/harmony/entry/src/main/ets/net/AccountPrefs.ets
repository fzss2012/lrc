/**
 * 账号登录状态与本机登记信息，对齐 Y:\pico-desktop 的 AccountPrefs.kt。
 *
 * 服务端要求 device_id 是 16 位十六进制。App 内生成一次并固定下来，
 * 保证「设备身份不随网络/重装变化」——注意：卸载重装会丢，正式版应改用系统级标识。
 * token 明文存 preferences（应用私有目录），正式发布应换系统凭据存储。
 */
import { preferences } from '@kit.ArkData';
import { common } from '@kit.AbilityKit';
import { deviceInfo } from '@kit.BasicServicesKit';
import { DirectoryClient } from './DirectoryClient';
import { SessionAuth } from './SessionAuth';

export class SavedAccount {
  token: string;
  account: string;
  name: string;
  deviceId: string;

  constructor(token: string, account: string, name: string, deviceId: string) {
    this.token = token;
    this.account = account;
    this.name = name;
    this.deviceId = deviceId;
  }
}

export class AccountPrefs {
  private static readonly STORE: string = 'lrc.account';
  private static readonly KEY_TOKEN: string = 'token';
  private static readonly KEY_ACCOUNT: string = 'account';
  private static readonly KEY_NAME: string = 'name';
  private static readonly KEY_DEVICE_ID: string = 'device_id';
  private static readonly KEY_PASSWORD: string = 'password';
  private static readonly KEY_HOST_ALLOW: string = 'host_allow';

  private store: preferences.Preferences | null = null;
  private context: common.UIAbilityContext;
  private cachedDeviceId: string = '';

  constructor(context: common.UIAbilityContext) {
    this.context = context;
  }

  async init(): Promise<void> {
    if (this.store !== null) {
      return;
    }
    const opts: preferences.Options = { name: AccountPrefs.STORE };
    this.store = await preferences.getPreferences(this.context, opts);
  }

  /** 上次登录用过的账号名：登录页预填。 */
  async savedAccount(): Promise<string> {
    if (this.store === null) {
      return '';
    }
    const v = await this.store.get(AccountPrefs.KEY_ACCOUNT, '');
    return typeof v === 'string' ? v as string : '';
  }

  /** 登录尝试时就记住账号，失败也不用重输。 */
  async rememberAccount(account: string): Promise<void> {
    if (this.store === null) {
      return;
    }
    await this.store.put(AccountPrefs.KEY_ACCOUNT, account);
    await this.store.flush();
  }

  async load(): Promise<SavedAccount | null> {
    if (this.store === null) {
      return null;
    }
    const tokenValue = await this.store.get(AccountPrefs.KEY_TOKEN, '');
    const token = typeof tokenValue === 'string' ? (tokenValue as string).trim() : '';
    if (token.length === 0) {
      return null;
    }
    const accountValue = await this.store.get(AccountPrefs.KEY_ACCOUNT, '');
    return new SavedAccount(token, typeof accountValue === 'string' ? accountValue as string : '',
      await this.name(), await this.deviceId());
  }

  async save(token: string, account: string, name: string): Promise<void> {
    if (this.store === null) {
      return;
    }
    await this.store.put(AccountPrefs.KEY_TOKEN, token);
    await this.store.put(AccountPrefs.KEY_ACCOUNT, account);
    await this.store.put(AccountPrefs.KEY_NAME, name);
    await this.store.flush();
  }

  /**
   * 记住密码（应用私有 preferences，明文）。
   *
   * 手机被控端场景要求「打开就能用」：token 过期后仍能静默重新登录，
   * 否则每次都要手输密码。与 token 同级存储（正式发布应换系统凭据存储）。
   */
  async savedPassword(): Promise<string> {
    if (this.store === null) {
      return '';
    }
    const v = await this.store.get(AccountPrefs.KEY_PASSWORD, '');
    return typeof v === 'string' ? (v as string) : '';
  }

  async savePassword(password: string): Promise<void> {
    if (this.store === null || password.length === 0) {
      return;
    }
    await this.store.put(AccountPrefs.KEY_PASSWORD, password);
    await this.store.flush();
  }

  /** 「允许被控」开关持久化：关掉 App/切后台再回来不再需要手动重开。 */
  async savedHostAllow(): Promise<boolean> {
    if (this.store === null) {
      return false;
    }
    const v = await this.store.get(AccountPrefs.KEY_HOST_ALLOW, false);
    return typeof v === 'boolean' ? (v as boolean) : false;
  }

  async saveHostAllow(allow: boolean): Promise<void> {
    if (this.store === null) {
      return;
    }
    await this.store.put(AccountPrefs.KEY_HOST_ALLOW, allow);
    await this.store.flush();
  }

  /** 退出登录：清 token 但**保留账号名与密码**，下次打开/切换可自动登录。 */
  async clear(): Promise<void> {
    if (this.store === null) {
      return;
    }
    await this.store.delete(AccountPrefs.KEY_TOKEN);
    await this.store.flush();
  }

  /** 本机显示名，默认用设备型号。 */
  async name(): Promise<string> {
    if (this.store === null) {
      return AccountPrefs.defaultName();
    }
    const v = await this.store.get(AccountPrefs.KEY_NAME, '');
    const text = typeof v === 'string' ? (v as string).trim() : '';
    return text.length > 0 ? text : AccountPrefs.defaultName();
  }

  async rename(name: string): Promise<void> {
    if (this.store === null) {
      return;
    }
    await this.store.put(AccountPrefs.KEY_NAME, name);
    await this.store.flush();
  }

  /** 稳定的设备 ID（16 位十六进制）。 */
  async deviceId(): Promise<string> {
    if (this.cachedDeviceId.length > 0) {
      return this.cachedDeviceId;
    }
    if (this.store !== null) {
      const v = await this.store.get(AccountPrefs.KEY_DEVICE_ID, '');
      const text = typeof v === 'string' ? v as string : '';
      if (DirectoryClient.validDeviceId(text)) {
        this.cachedDeviceId = text;
        return text;
      }
    }
    const generated = SessionAuth.randomHexString(8);
    this.cachedDeviceId = generated;
    if (this.store !== null) {
      await this.store.put(AccountPrefs.KEY_DEVICE_ID, generated);
      await this.store.flush();
    }
    return generated;
  }

  private static defaultName(): string {
    const model = deviceInfo.marketName;
    if (model !== undefined && model.length > 0) {
      return model;
    }
    const product = deviceInfo.productModel;
    if (product !== undefined && product.length > 0) {
      return product;
    }
    return 'HarmonyOS 设备';
  }
}
