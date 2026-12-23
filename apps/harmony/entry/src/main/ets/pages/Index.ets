/**
 * lrc 鸿蒙控制端主页：账号登录 → 设备列表 → 串流。
 *
 * 结构对齐 Y:\pico-desktop 的 HomePage.kt（SpatialUI 面板 → ArkUI 面板）：
 *   - 登录页：账号 + 密码，登录后 token 落 preferences
 *   - 首页：本机卡片 + 「我的其他电脑」列表（10 秒心跳刷新），状态文案与 Windows 面板一致
 *   - 串流页：Canvas 绘制远端画面（letterbox 缩放），自适应方向和键盘的底部工具栏，触摸回传输入
 */
import { common, wantAgent, WantAgent } from '@kit.AbilityKit';
import { window } from '@kit.ArkUI';
import { backgroundTaskManager } from '@kit.BackgroundTasksKit';
import { BusinessError } from '@kit.BasicServicesKit';
import { image } from '@kit.ImageKit';
import { AccountPrefs, SavedAccount } from '../net/AccountPrefs';
import {
  ConnectionGrant, Device, DirectoryClient, DirectoryException, DirectoryReport, DirectorySession,
  DirectorySnapshot
} from '../net/DirectoryClient';
import { DeviceCatalog } from '../net/DeviceCatalog';
import { Endpoint } from '../net/PathSelector';
import {
  Caps, CaptureRectInfo, DisplayInfo, FeatureBits, InputEvent, Proto, ServerHello, TextStatus, WindowInfo, WindowTopic
} from '../net/Proto';
import { StreamPointer, StreamViewport } from './StreamViewport';
import { StreamDisplay } from './StreamDisplay';
import { StreamDraft } from './StreamDraft';
import { LrcSession, SessionListener } from '../net/LrcSession';
import { ScreenBuffer } from '../net/ScreenBuffer';
import { HostConfig, HostListener, LrcHost } from '../net/LrcHost';
import { AccessibilityInputSink, NullInputSink } from '../net/InputInjector';
import { abilityAccessCtrl, Permissions } from '@kit.AbilityKit';
import { LrcLog } from '../net/LrcLog';
import { AccessibilityBridge } from '../net/AccessibilityBridge';
import nativeEntry from 'libentry.so';

const HEARTBEAT_MS: number = 10000;
/** 领取被控授权后，主控端最多多久内要完成握手；超时视为客户端已放弃，释放会话。 */
const HOST_GRANT_TIMEOUT_MS: number = 20000;

/** 信令地址必须是 host:port。 */
function EntryPoint_isBad(signal: string): boolean {
  const idx = signal.lastIndexOf(':');
  if (idx <= 0) {
    return true;
  }
  const port = Number.parseInt(signal.substring(idx + 1), 10);
  return Number.isNaN(port) || port < 1 || port > 65535;
}
const FRAME_RATE: number = 60;

/** 会话回调到 UI 的桥接：把 LrcSession 的事件映射成页面状态。 */
class PageSessionListener implements SessionListener {
  private page: Index | null;

  detach(): void {
    this.page = null;
  }

  onCapabilities(caps: Caps): void {
    this.page?.onSessionCapabilities(caps);
  }

  constructor(page: Index) {
    this.page = page;
  }

  onStatus(text: string): void {
    this.page?.onSessionStatus(text);
  }

  onConnected(hello: ServerHello, path: string): void {
    this.page?.onSessionConnected(hello, path);
  }

  onDisplays(list: DisplayInfo[]): void {
  }

  onWindows(list: WindowInfo[]): void {
    this.page?.onSessionWindows(list);
  }

  onWindowModeAvailable(available: boolean): void {
    this.page?.onSessionWindowMode(available);
  }

  onViewportChanged(rect: CaptureRectInfo, confirmedId: number): void {
    this.page?.onSessionViewport(rect, confirmedId);
  }

  onWindowSelectTimeout(): void {
    this.page?.onSessionWindowTimeout();
  }

  onCursor(x: number, y: number, visible: boolean): void {
    this.page?.onSessionCursor(x, y, visible);
  }

  onFrameReady(): void {
    this.page?.onFrameReady();
  }

  onDisconnected(reason: string): void {
    this.page?.onSessionDisconnected(reason);
  }
}

/** 被控端事件 → 页面状态。 */
class PageHostListener implements HostListener {
  private page: Index;

  constructor(page: Index) {
    this.page = page;
  }

  onStatus(text: string): void {
    this.page.onHostStatus(text);
  }

  onPeerConnected(peer: string, path: string): void {
    this.page.onHostPeer(peer, true, path);
  }

  onPeerGone(reason: string): void {
    this.page.onHostPeer('', false, '');
  }

  onFrameStats(fps: number, kbps: number, width: number, height: number): void {
    this.page.onHostStats(fps, kbps, width, height);
  }

  onAdaptive(text: string): void {
    this.page.onHostAdaptive(text);
  }

  onInputText(text: string): void {
    this.page.onHostInput(text);
  }

  onError(text: string): void {
    this.page.onHostError(text);
  }
}

@Entry
@Component
struct Index {
  @State currentScreen: string = 'login';
  @State statusText: string = '';
  @State errorText: string = '';

  @State account: string = '';
  @State password: string = '';
  @State loginBusy: boolean = false;

  @State localName: string = '';
  @State deviceList: Device[] = [];
  @State heartbeatBusy: boolean = false;

  @State streamStatus: string = '';
  @State streamPath: string = '';
  @State remoteSize: string = '';
  @State fpsText: string = '';
  @State windowMode: boolean = false;
  // ---- 窗口模式（协议 0x33–0x36）----
  @State windows: WindowInfo[] = [];
  @State windowPickerOpen: boolean = false;
  @State windowPage: number = 0;
  @State currentWindowId: number = 0;
  @State currentWindowTitle: string = '';
  @State windowNotice: string = '';
  // ---- 远端光标 ----
  @State cursorX: number = -1;
  @State cursorY: number = -1;
  @State cursorVisible: boolean = false;
  @State connectBusy: boolean = false;
  // 直连（调试）入口：不依赖账号目录，直接对 relay/房间/密码建链
  @State debugOpen: boolean = false;
  @State debugSignal: string = '10.0.2.2:7801';
  @State debugRoom: string = '1234';
  @State debugPassword: string = '1234';

  // ---- 被控端（本机作为被控）----
  @State hostMode: boolean = false;
  @State hostRunning: boolean = false;
  @State hostStatus: string = '';
  @State hostPeerText: string = '';
  @State hostStatsText: string = '';
  @State hostInputText: string = '';
  @State hostError: string = '';
  @State hostAdaptiveText: string = '';
  @State hostSignal: string = '118.24.79.47:7801';
  @State hostRoom: string = '1234';
  @State hostPassword: string = '1234';
  @State hostFps: string = '10';
  @State hostQuality: string = '55';
  /** true = 块级差分 + zstd 无损（静止 0 字节）；false = 整帧 MJPEG。 */
  @State hostBlockDiff: boolean = true;
  // ---- 账号模式被控（目录驱动上线 / 被连接；2026-12-05）----
  /** true = 心跳上报 allow=1，其它端可在设备列表看到本机「可连接」。 */
  @State hostAllow: boolean = false;
  /** 采集权限已就绪（心跳 ready）。 */
  @State hostReady: boolean = false;
  @State hostGrantText: string = '';
  /** 直连（调试）参数折叠开关。 */
  @State hostDebugOpen: boolean = false;
  /** 主控端是否已完成握手（用于识别「领取了授权但客户端已放弃」的僵尸会话）。 */
  private hostConnected: boolean = false;
  /** 领取授权的时间；0 = 当前没有待建立的被控会话。 */
  private hostGrantAt: number = 0;
  /** 被控期间保持屏幕常亮，避免手机息屏后投屏黑屏。 */
  private screenKeptOn: boolean = false;
  /** 被控期间的长时后台任务（0 = 未申请），避免切后台被冻结后主控端连不上。 */
  private backgroundTaskId: number = 0;

  private host: LrcHost | null = null;
  private hostSink: AccessibilityInputSink = new AccessibilityInputSink();
  private hostListener: PageHostListener = new PageHostListener(this);
  /** 账号模式下当前被控会话（目录 grant id / 链路 path）。 */
  private hostSessionId: string = '';
  private hostSessionPath: string = '';
  private incomingBusy: boolean = false;
  private lastIncomingId: string = '';
  private lastIncomingAt: number = 0;

  private prefs: AccountPrefs | null = null;
  private client: DirectoryClient = new DirectoryClient();
  private token: string = '';
  private saved: SavedAccount | null = null;

  private heartbeatTimer: number = -1;
  /** 调试入口接管页面后，boot() 的异步续段不得再改 currentScreen。 */
  private debugScreenLocked: boolean = false;
  private lastDevicesAt: number = 0;

  private screen: ScreenBuffer = new ScreenBuffer();
  private session: LrcSession | null = null;
  private listener: PageSessionListener = new PageSessionListener(this);
  private sessionId: string = '';
  private connectDeadline: number = 0;

  private ctx: CanvasRenderingContext2D = new CanvasRenderingContext2D(new RenderingContextSettings(true));
  @State viewport: StreamViewport = new StreamViewport(0, 0, 0, 0);
  private pointer: StreamPointer = new StreamPointer();
  private displayPolicy: StreamDisplay = new StreamDisplay();
  @State manualOrientation: boolean = false;
  @State landscape: boolean = false;
  @State toolsVisible: boolean = true;
  @State connected: boolean = false;
  @State readOnly: boolean = false;
  @State canType: boolean = false;
  @State canPressKeys: boolean = false;
  @State bulkText: boolean = false;
  @State keyboardKnown: boolean = false;
  @State keyboardMode: string = 'closed';
  @State draft: StreamDraft = new StreamDraft();
  @State composing: boolean = false;
  @State sending: boolean = false;
  @State inputNotice: string = '';
  @State selecting: boolean = false;
  @State uncertainWindow: boolean = false;
  private drafts: Map<number, StreamDraft> = new Map<number, StreamDraft>();
  private draftController: TextInputController = new TextInputController();
  private focusTimer: number = -1;
  private noticeTimer: number = -1;
  private streamEpoch: number = 0;
  /** true = 用 XComponent 原生直写 Surface（省掉整帧 PixelMap 上传）；默认 Canvas。 */
  @State nativeRender: boolean = false;
  private nativeErrorLogged: number = 0;
  private frameCounter: number = 0;
  private fpsStartedAt: number = 0;
  private avgPaintMs: number = 0;
  private perfLoggedAt: number = 0;
  private lastRxBytes: number = 0;
  private lastRxBytesAt: number = 0;
  private drawnOnce: boolean = false;

  aboutToAppear(): void {
    this.boot();
    this.applyDebugExtras();
  }

  /** 页面从后台回到前台：立刻补一次心跳，避免被系统挂起期间错过主控端连接。 */
  onPageShow(): void {
    if (this.token.length > 0) {
      if (this.heartbeatTimer < 0) {
        this.startHeartbeat();
      } else {
        this.tickHeartbeat();
      }
    }
  }

  /** 启动/登录后自动恢复「允许被控」（上次退出时是开启状态才恢复）。 */
  private async maybeResumeHost(): Promise<void> {
    if (this.token.length === 0 || this.saved === null || this.hostRunning || this.hostAllow) {
      return;
    }
    if (this.prefs === null) {
      return;
    }
    try {
      const auto = await this.prefs.savedHostAllow();
      if (auto && !this.hostRunning) {
        LrcLog.i('host: 自动恢复「允许被控」');
        await this.startHost();
      }
    } catch (e) {
      LrcLog.w('host: 读取被控开关失败 ' + (e as Error).message);
    }
  }

  /** 启动参数里带了 lrc.signal 就自动直连（联调便捷入口，见 EntryAbility 注释）。 */
  private applyDebugExtras(): void {
    // XComponent 原生渲染目前是**实验性**的：真机上会崩溃（见 docs/04 §9.2/§12），
    // 因此必须显式传 lrc.native=force 才会启用，避免误开。
    const nativeFlag = AppStorage.get<string>('lrc.native');
    if (nativeFlag === 'force') {
      this.nativeRender = true;
      LrcLog.w('render: 启用实验性 XComponent 原生渲染（可能崩溃）');
    }
    // 任何调试参数出现即接管页面，防止 boot() 异步续段把 currentScreen 改回列表页
    const anyExtra = AppStorage.get<string>('lrc.role') !== undefined ||
      AppStorage.get<string>('lrc.signal') !== undefined ||
      AppStorage.get<string>('lrc.account') !== undefined;
    if (anyExtra) {
      this.debugScreenLocked = true;
    }
    const autoAccount = AppStorage.get<string>('lrc.account');
    if (autoAccount !== undefined && autoAccount !== null && autoAccount.length > 0) {
      this.account = autoAccount;
      const pwd = AppStorage.get<string>('lrc.autoLoginPassword');
      if (pwd !== undefined && pwd !== null && pwd.length > 0) {
        this.password = pwd;
      }
      LrcLog.i('debug: 自动登录 account=' + autoAccount + ' pwdLen=' + this.password.length);
      setTimeout(() => {
        this.doLogin();
      }, 800);
      return;
    }
    const role = AppStorage.get<string>('lrc.role');
    if (role === 'host') {
      this.hostMode = true;
      this.currentScreen = 'host';
      const hostSignal = AppStorage.get<string>('lrc.signal');
      if (hostSignal !== undefined && hostSignal !== null && hostSignal.length > 0) {
        this.hostSignal = hostSignal;
      }
      const hostRoom = AppStorage.get<string>('lrc.hostroom');
      if (hostRoom !== undefined && hostRoom !== null && hostRoom.length > 0) {
        this.hostRoom = hostRoom;
      }
      const hostPassword = AppStorage.get<string>('lrc.password');
      if (hostPassword !== undefined && hostPassword !== null && hostPassword.length > 0) {
        this.hostPassword = hostPassword;
      }
      setTimeout(() => {
        this.startHost();
      }, 500);
      return;
    }
    const signal = AppStorage.get<string>('lrc.signal');
    if (signal === undefined || signal === null || signal.length === 0) {
      return;
    }
    this.debugOpen = true;
    this.debugSignal = signal;
    const room = AppStorage.get<string>('lrc.room');
    if (room !== undefined && room !== null && room.length > 0) {
      this.debugRoom = room;
    }
    const password = AppStorage.get<string>('lrc.password');
    if (password !== undefined && password !== null && password.length > 0) {
      this.debugPassword = password;
    }
    setTimeout(() => {
      this.connectDirect();
    }, 300);
  }

  onPageHide(): void {
    if (this.currentScreen === 'stream') {
      this.closeKeyboard();
      this.releasePointer();
    }
  }

  onBackPress(): boolean {
    if (this.currentScreen !== 'stream') {
      return false;
    }
    if (this.windowPickerOpen) {
      this.windowPickerOpen = false;
    } else if (this.keyboardMode !== 'closed') {
      this.closeKeyboard();
    } else if (!this.toolsVisible) {
      this.toolsVisible = true;
    } else {
      this.backToDevices();
    }
    return true;
  }

  aboutToDisappear(): void {
    this.stopHeartbeat();
    this.stopContinuousTask();
    this.closeSession('页面关闭');
  }

  // ------------------------------------------------------------------
  // 启动 / 登录
  // ------------------------------------------------------------------

  private async boot(): Promise<void> {
    const ctx = getContext(this) as common.UIAbilityContext;
    this.prefs = new AccountPrefs(ctx);
    try {
      await this.prefs.init();
      this.localName = await this.prefs.name();
      this.account = await this.prefs.savedAccount();
      const rememberedPwd = await this.prefs.savedPassword();
      if (rememberedPwd.length > 0) {
        // 登录页预填密码：手机被控端要求「打开就能用」，不能每次都手输
        this.password = rememberedPwd;
      }
      const saved = await this.prefs.load();
      LrcLog.i('boot: saved=' + (saved === null ? 'null' : 'yes') +
        ' rememberedPwd=' + (rememberedPwd.length > 0 ? 'yes' : 'no'));
      if (saved !== null) {
        this.saved = saved;
        this.token = saved.token;
        if (!this.debugScreenLocked) {
          this.currentScreen = 'devices';
        }
        this.startHeartbeat();
        if (!this.debugScreenLocked) {
          this.maybeResumeHost();
        }
      } else if (!this.debugScreenLocked && this.account.length > 0 && this.password.length > 0) {
        // 无可用 token（首登后 token 过期/被清）：用记住的账号密码静默登录
        LrcLog.i('boot: 使用记住的账号密码自动登录');
        setTimeout(() => {
          this.doLogin();
        }, 200);
      }
    } catch (e) {
      this.errorText = '初始化失败：' + (e as Error).message;
    }
  }

  private async doLogin(): Promise<void> {
    if (this.loginBusy) {
      return;
    }
    const account = this.account.trim();
    if (account.length === 0 || this.password.length === 0) {
      this.errorText = '请输入账号与密码';
      return;
    }
    this.loginBusy = true;
    this.errorText = '';
    try {
      const prefs = this.prefs as AccountPrefs;
      LrcLog.i('login: 步骤1 读取 deviceId');
      const deviceId = await prefs.deviceId();
      LrcLog.i('login: deviceId=' + deviceId);
      const name = await prefs.name();
      LrcLog.i('login: name=' + name);
      const login = await this.client.login(account, this.password, deviceId, name);
      this.token = login.token;
      // 关键：首次登录也要把 saved 填上，否则账号模式被控/心跳里的 self 设备号一直为空
      this.saved = new SavedAccount(login.token, account, name, deviceId);
      this.localName = name;
      await prefs.rememberAccount(account);
      await prefs.save(login.token, account, name);
      // 记住密码：token 过期后可以静默重新登录，无需用户每次输入
      await prefs.savePassword(this.password);
      this.currentScreen = 'devices';
      this.startHeartbeat();
      this.maybeResumeHost();
    } catch (e) {
      const err = e as Error;
      LrcLog.e('login: 失败 name=' + err.name + ' msg=' + err.message + ' stack=' + (err.stack ?? ''));
      this.errorText = err.message;
    } finally {
      this.loginBusy = false;
    }
  }

  private async doLogout(): Promise<void> {
    if (this.hostRunning || this.host !== null) {
      await this.stopHost();
    }
    this.stopHeartbeat();
    this.closeSession('退出登录');
    const token = this.token;
    this.token = '';
    this.saved = null;
    this.deviceList = [];
    this.currentScreen = 'login';
    const prefs = this.prefs;
    if (prefs !== null) {
      await prefs.clear();
    }
    if (token.length > 0) {
      try {
        await this.client.logout(token);
      } catch (e) {
        // 忽略
      }
    }
  }

  // ------------------------------------------------------------------
  // 心跳 / 设备列表
  // ------------------------------------------------------------------

  private startHeartbeat(): void {
    this.stopHeartbeat();
    this.tickHeartbeat();
    this.heartbeatTimer = setInterval(() => {
      this.tickHeartbeat();
    }, HEARTBEAT_MS);
  }

  private stopHeartbeat(): void {
    if (this.heartbeatTimer >= 0) {
      clearInterval(this.heartbeatTimer);
      this.heartbeatTimer = -1;
    }
  }

  private async tickHeartbeat(): Promise<void> {
    if (this.heartbeatBusy || this.token.length === 0) {
      return;
    }
    this.heartbeatBusy = true;
    try {
      const report = new DirectoryReport();
      // 账号模式被控：allow/ready 让本机在其它端显示「可连接」；
      // active_session/active_path 让目录把会话标成 active（被控端才是唯一合法上报方）。
      report.allow = this.hostAllow;
      report.ready = this.hostAllow && this.hostReady;
      report.activeSession = this.hostSessionId;
      report.activePath = this.hostSessionPath;
      const snap: DirectorySnapshot = await this.client.heartbeat(this.token, report);
      const self = (this.saved === null ? '' : this.saved.deviceId);
      const others: Device[] = [];
      for (const d of snap.devices) {
        if (d.id !== self) {
          others.push(d);
        }
      }
      this.deviceList = others;
      this.lastDevicesAt = Date.now();
      this.errorText = '';
      if (this.hostAllow) {
        // 先清理「领取了授权但主控端已放弃/超时」的僵尸会话，否则会一直占着 target，新连接永远领不到
        this.reapStaleHostSession(snap);
        this.acceptIncoming(snap);
      }
    } catch (e) {
      const err = e as DirectoryException;
      LrcLog.e('heartbeat: 失败 kind=' + err.kind + ' msg=' + err.message);
      if (err.kind === 'unauthorized') {
        this.token = '';
        this.saved = null;
        this.stopHeartbeat();
        if (this.currentScreen === 'stream') {
          this.closeSession('账号已失效');
        }
        this.currentScreen = 'login';
        if (this.account.length > 0 && this.password.length > 0 && !this.loginBusy) {
          // token 过期：用记住的账号密码静默重登，用户无感
          LrcLog.w('heartbeat: token 失效，使用记住的账号密码自动重新登录');
          this.errorText = '';
          this.doLogin();
        } else {
          this.errorText = '登录已失效，请重新登录';
        }
      } else {
        this.errorText = err.message;
      }
    } finally {
      this.heartbeatBusy = false;
    }
  }

  // ------------------------------------------------------------------
  // 建链 / 串流
  // ------------------------------------------------------------------

  private beginStream(status: string): number {
    this.streamEpoch++;
    this.listener = new PageSessionListener(this);
    this.screen = new ScreenBuffer();
    this.viewport = new StreamViewport(0, 0, 0, 0);
    this.streamStatus = status;
    this.streamPath = '';
    this.remoteSize = '';
    this.fpsText = '';
    this.windowNotice = '';
    this.toolsVisible = true;
    this.manualOrientation = false;
    this.readOnly = false;
    this.canType = false;
    this.canPressKeys = false;
    this.bulkText = false;
    this.keyboardKnown = false;
    this.currentScreen = 'stream';
    this.displayPolicy.enter(this.getUIContext(), getContext(this) as common.UIAbilityContext, () => {
      this.notifyInput('自动旋转不可用，请尝试手动横屏');
    });
    return this.streamEpoch;
  }

  private async connectTo(device: Device): Promise<void> {
    if (this.connectBusy || this.currentScreen === 'stream') {
      return;
    }
    this.connectBusy = true;
    this.errorText = '';
    const epoch = this.beginStream('正在申请连接授权…');
    const token = this.token;
    try {
      const grant: ConnectionGrant = await this.client.allocate(token, device.id);
      if (epoch !== this.streamEpoch) {
        this.client.end(token, grant.id).catch(() => {});
        return;
      }
      this.sessionId = grant.id;
      await this.screen.setViewport(1280, 720);
      if (epoch === this.streamEpoch) {
        this.openSession(grant);
      }
    } catch (e) {
      if (epoch === this.streamEpoch) {
        this.streamStatus = '连接失败：' + (e as Error).message;
      }
    } finally {
      if (epoch === this.streamEpoch) {
        this.connectBusy = false;
      }
    }
  }

  private openSession(grant: ConnectionGrant): void {
    const endpoint = new Endpoint(grant.signal, grant.room);
    // 控制端不需要密码；账号会话模式用目录下发的会话密钥做双向证词
    const session = new LrcSession(endpoint, '', this.screen, this.listener, grant.secret, grant.id, FRAME_RATE);
    this.session = session;
    this.connectDeadline = Date.now();
    session.start();
  }

  /** 直连：跳过账号目录，直接用信令地址 + 房间号 + 密码建链（本地联调/无账号服务时使用）。 */
  private async connectDirect(): Promise<void> {
    const signal = this.debugSignal.trim();
    if (EntryPoint_isBad(signal)) {
      this.errorText = '信令地址格式应为 ip:port';
      return;
    }
    const room = Number.parseInt(this.debugRoom, 10);
    if (Number.isNaN(room) || room < 0) {
      this.errorText = '房间号非法';
      return;
    }
    this.errorText = '';
    if (this.currentScreen === 'stream') {
      return;
    }
    const epoch = this.beginStream('直连中…');
    await this.screen.setViewport(1280, 720);
    if (epoch !== this.streamEpoch) {
      return;
    }
    const session = new LrcSession(new Endpoint(signal, room), this.debugPassword, this.screen, this.listener);
    this.session = session;
    session.start();
  }

  private resetStreamInput(): void {
    this.releasePointer();
    this.closeKeyboard();
    this.connected = false;
    this.connectBusy = false;
    this.sending = false;
    this.draft = new StreamDraft();
    this.drafts.clear();
    this.selecting = false;
    this.uncertainWindow = false;
    this.cursorVisible = false;
    this.windows = [];
    this.windowPickerOpen = false;
    this.currentWindowId = 0;
    this.currentWindowTitle = '';
    this.windowMode = false;
    this.inputNotice = '';
    if (this.noticeTimer >= 0) {
      clearTimeout(this.noticeTimer);
      this.noticeTimer = -1;
    }
  }

  private closeSession(reason: string): void {
    this.streamEpoch++;
    this.listener.detach();
    this.resetStreamInput();
    this.displayPolicy.leave(this.getUIContext());
    const session = this.session;
    this.session = null;
    if (session !== null) {
      session.stop();
    }
    const sessionId = this.sessionId;
    this.sessionId = '';
    if (sessionId.length > 0 && this.token.length > 0) {
      // 控制端结束会话：用 end 释放授权；active/disconnected 只允许被控端上报。
      this.client.end(this.token, sessionId).catch((e: BusinessError) => {
        // 忽略
      });
    }
  }

  private backToDevices(): void {
    this.closeSession('用户返回');
    this.drawnOnce = false;
    if (this.token.length === 0) {
      this.currentScreen = 'login';
      return;
    }
    this.currentScreen = 'devices';
    // 重启心跳定时器（而不是只 tick 一次）：会话结束到目录把目标释放为 available 有延迟，
    // 只 tick 一次会把「使用中」的旧快照留在列表上；重启后每 10s 会再刷新一次。
    this.startHeartbeat();
    setTimeout(() => {
      this.tickHeartbeat();
    }, 1200);
  }

  // ------------------------------------------------------------------
  // 被控端
  // ------------------------------------------------------------------

  private async requestCapturePermission(): Promise<boolean> {
    const perms: Permissions[] = ['ohos.permission.CUSTOM_SCREEN_CAPTURE'];
    try {
      const atManager = abilityAccessCtrl.createAtManager();
      const ctx = getContext(this) as common.UIAbilityContext;
      const result = await atManager.requestPermissionsFromUser(ctx, perms);
      return result.authResults.length > 0 && result.authResults[0] === 0;
    } catch (e) {
      this.hostError = '申请录屏权限失败：' + (e as Error).message;
      return false;
    }
  }

  /**
   * 开始被控。
   *
   * 已登录（账号模式）走目录驱动：心跳 allow=1 → 其它端在设备列表看到「可连接」→
   * 主控端 allocate 后本机在快照里看到 pending session → /v1/incoming 领 grant(secret)
   * → 带 secret 启动 LrcHost（块投屏；无障碍就绪时可控制）。未登录时回退到手动直连（调试）。
   */
  private async startHost(): Promise<void> {
    if (this.hostRunning) {
      return;
    }
    if (this.token.length > 0 && this.saved !== null) {
      await this.startHostAccount();
      return;
    }
    await this.startHostDirect();
  }

  /** 账号模式被控：上线（心跳 allow=1）后由目录快照驱动接受连接。 */
  private async startHostAccount(): Promise<void> {
    this.hostError = '';
    this.hostInputText = '';
    this.hostStatus = '申请屏幕采集权限…';
    const granted = await this.requestCapturePermission();
    if (!granted) {
      this.hostError = '未授予「屏幕采集」权限，无法被控';
      return;
    }
    this.hostAllow = true;
    this.hostReady = true;
    this.hostRunning = true;
    this.hostConnected = false;
    this.hostGrantAt = 0;
    this.hostPeerText = '';
    this.hostStatsText = '';
    this.hostGrantText = '';
    this.hostSessionId = '';
    this.hostSessionPath = '';
    this.hostStatus = '已上线账号被控，等待主控端…';
    LrcLog.i('host: 账号模式被控上线（allow/ready=1）');
    if (this.prefs !== null) {
      this.prefs.saveHostAllow(true).catch((e: BusinessError) => {
        LrcLog.w('host: 保存被控开关失败 ' + e.message);
      });
    }
    this.setKeepScreenOn(true);
    this.startContinuousTask();
    // 立即心跳一次，让目录尽快把本机标成「可连接」
    this.tickHeartbeat();
  }

  /** 手动直连被控（调试用；不经过账号目录，对端用密码握手）。 */
  private async startHostDirect(): Promise<void> {
    this.hostError = '';
    this.hostInputText = '';
    const granted = await this.requestCapturePermission();
    if (!granted) {
      this.hostError = '未授予「屏幕采集」权限，无法被控';
      return;
    }
    const room = Number.parseInt(this.hostRoom, 10);
    const fps = Number.parseInt(this.hostFps, 10);
    const quality = Number.parseInt(this.hostQuality, 10);
    if (Number.isNaN(room) || room < 0) {
      this.hostError = '房间号非法';
      return;
    }
    const config = new HostConfig();
    config.signal = this.hostSignal.trim();
    config.room = room;
    config.password = this.hostPassword;
    config.fps = Number.isNaN(fps) ? 10 : fps;
    config.quality = Number.isNaN(quality) ? 55 : quality;
    config.useBlockDiff = this.hostBlockDiff;
    config.adaptive = false;
    const host = new LrcHost(config, this.hostListener, this.hostSink);
    this.host = host;
    this.hostRunning = true;
    this.hostStatus = '正在启动被控（直连调试）…';
    this.setKeepScreenOn(true);
    this.startContinuousTask();
    host.start();
  }

  private async stopHost(): Promise<void> {
    const wasAccount = this.hostAllow;
    const sessionId = this.hostSessionId;
    this.hostAllow = false;
    this.hostReady = false;
    this.hostSessionId = '';
    this.hostSessionPath = '';
    this.hostGrantText = '';
    this.stopHostSession('用户停止被控');
    this.hostRunning = false;
    this.hostConnected = false;
    this.hostGrantAt = 0;
    this.hostPeerText = '';
    this.hostStatsText = '';
    this.hostAdaptiveText = '';
    this.hostStatus = '已停止被控';
    this.setKeepScreenOn(false);
    this.stopContinuousTask();
    if (this.prefs !== null) {
      this.prefs.saveHostAllow(false).catch((e: BusinessError) => {
        LrcLog.w('host: 保存被控开关失败 ' + e.message);
      });
    }
    if (wasAccount) {
      // 立刻心跳一次：allow=0 会让目录删除 target=本机的会话（释放占用）
      this.tickHeartbeat();
      LrcLog.i('host: 账号模式被控下线');
    }
    if (sessionId.length > 0 && this.token.length > 0) {
      try {
        await this.client.end(this.token, sessionId);
      } catch (e) {
        // 会话可能已被主控端结束，忽略
      }
    }
  }

  /** 停掉当前 LrcHost 实例（账号模式下保持 hostAllow，继续等下一次 incoming）。 */
  private stopHostSession(reason: string): void {
    const host = this.host;
    this.host = null;
    if (host !== null) {
      LrcLog.i('host: 停止会话（' + reason + '）');
      host.stop();
    }
  }

  /** 被控期间申请长时任务（dataTransfer）：切到后台/锁屏后 JS 心跳和 UDP 不会被系统冻结。 */
  private async startContinuousTask(): Promise<void> {
    if (this.backgroundTaskId !== 0) {
      return;
    }
    try {
      const ctx = getContext(this) as common.UIAbilityContext;
      const info: wantAgent.WantAgentInfo = {
        wants: [{
          bundleName: 'art.twinasset.dsh',
          abilityName: 'EntryAbility'
        }],
        actionType: wantAgent.OperationType.START_ABILITY,
        requestCode: 0,
        actionFlags: [wantAgent.WantAgentFlags.UPDATE_PRESENT_FLAG]
      };
      const agent: WantAgent = await wantAgent.getWantAgent(info);
      await backgroundTaskManager.startBackgroundRunning(ctx,
        backgroundTaskManager.BackgroundMode.DATA_TRANSFER, agent);
      this.backgroundTaskId = 1;
      LrcLog.i('host: 已申请后台保活（长时任务 dataTransfer）');
    } catch (e) {
      const err = e as BusinessError;
      LrcLog.w('host: 后台保活申请失败 code=' + err.code + ' msg=' + err.message);
    }
  }

  private stopContinuousTask(): void {
    if (this.backgroundTaskId === 0) {
      return;
    }
    this.backgroundTaskId = 0;
    const ctx = getContext(this) as common.UIAbilityContext;
    backgroundTaskManager.stopBackgroundRunning(ctx).then(() => {
      LrcLog.i('host: 已停止后台保活');
    }).catch((e: BusinessError) => {
      LrcLog.w('host: 停止后台保活失败 ' + e.message);
    });
  }

  /**
   * 清理僵尸被控会话：主控端 allocate 之后如果一直没完成握手（超时/客户端已取消/链路失败），
   * 本机会一直占着 hostSessionId，导致 acceptIncoming 永远跳过新的连接请求
   * （表现：Windows 一直"正在连接"，手机一直"等待主控端…"）。
   */
  private reapStaleHostSession(snap: DirectorySnapshot): void {
    const sid = this.hostSessionId;
    if (sid.length === 0) {
      return;
    }
    if (this.hostConnected) {
      return;
    }
    const still = snap.sessions.some((s: DirectorySession) => s.id === sid);
    const timedOut = this.hostGrantAt > 0 && Date.now() - this.hostGrantAt > HOST_GRANT_TIMEOUT_MS;
    if (still && !timedOut) {
      return;
    }
    LrcLog.w('host: 清理未建立的会话 session=' + sid.substring(0, 8) +
      ' still=' + still + ' timedOut=' + timedOut);
    this.hostSessionId = '';
    this.hostSessionPath = '';
    this.hostGrantText = '';
    this.hostGrantAt = 0;
    this.hostConnected = false;
    this.stopHostSession('会话未建立（超时或客户端已取消）');
    this.hostStatus = this.hostAllow ? '等待下一次连接…' : '未启动';
    if (still && this.token.length > 0) {
      this.client.end(this.token, sid).catch((e: BusinessError) => {
        LrcLog.w('host: 释放僵尸会话失败 ' + e.message);
      });
    }
  }

  /** 被控期间保持屏幕常亮（息屏后投屏会黑屏）；失败只记日志，不影响会话。 */
  private setKeepScreenOn(on: boolean): void {
    if (this.screenKeptOn === on) {
      return;
    }
    this.screenKeptOn = on;
    const ctx = getContext(this) as common.UIAbilityContext;
    window.getLastWindow(ctx).then((win: window.Window) => {
      win.setWindowKeepScreenOn(on).catch((e: BusinessError) => {
        LrcLog.w('host: 设置屏幕常亮失败 ' + e.message);
      });
    }).catch((e: BusinessError) => {
      LrcLog.w('host: 获取窗口失败 ' + e.message);
    });
  }

  /** 心跳快照里看到 target=自己的 pending 会话 → /v1/incoming 领授权 → 启动被控。 */
  private acceptIncoming(snap: DirectorySnapshot): void {
    if (!this.hostAllow || this.incomingBusy || this.token.length === 0) {
      return;
    }
    if (this.hostSessionId.length > 0) {
      return; // 同一时间只服务一个主控端
    }
    const self = this.saved === null ? '' : this.saved.deviceId;
    if (self.length === 0) {
      return;
    }
    let pending: DirectorySession | null = null;
    for (const s of snap.sessions) {
      if (s.targetId === self) {
        pending = s;
        break;
      }
    }
    if (pending === null) {
      return;
    }
    // 同一会话失败后 3 秒内不重复领取，避免打爆目录
    if (pending.id === this.lastIncomingId && Date.now() - this.lastIncomingAt < 3000) {
      return;
    }
    this.lastIncomingId = pending.id;
    this.lastIncomingAt = Date.now();
    this.incomingBusy = true;
    this.hostStatus = '收到主控端连接授权，准备被控…';
    this.client.incoming(this.token, pending.id).then((grant: ConnectionGrant) => {
      this.incomingBusy = false;
      this.startHostGrant(grant);
    }).catch((e: BusinessError) => {
      this.incomingBusy = false;
      LrcLog.w('host: incoming 领取授权失败 ' + e.message);
      this.hostStatus = '领取连接授权失败：' + e.message;
    });
  }

  /** 用目录 grant 启动受管被控会话（secret 做双向证词，只服务授权里的房间）。 */
  private startHostGrant(grant: ConnectionGrant): void {
    if (!this.hostAllow || this.hostSessionId.length > 0) {
      return;
    }
    this.hostSessionId = grant.id;
    this.hostSessionPath = '';
    this.hostConnected = false;
    this.hostGrantAt = Date.now();
    this.hostGrantText = '授权已领取（session=' + grant.id.substring(0, 8) + '…），建立链路…';
    this.hostError = '';
    const fps = Number.parseInt(this.hostFps, 10);
    const quality = Number.parseInt(this.hostQuality, 10);
    const config = new HostConfig();
    config.signal = grant.signal.length > 0 ? grant.signal : DirectoryClient.DEFAULT_SIGNAL;
    config.room = grant.room;
    config.secret = grant.secret;
    config.password = '';
    config.fps = Number.isNaN(fps) ? 10 : Math.max(1, Math.min(30, fps));
    config.quality = Number.isNaN(quality) ? 55 : Math.max(20, Math.min(90, quality));
    config.useBlockDiff = this.hostBlockDiff;
    // 桌面主控端在块模式下不发 VIDEO_ACK，自适应会把 fps/质量一路压到下限；
    // 投屏场景先用固定 fps/质量（等比稳定），等客户端补 ACK 再开自适应。
    config.adaptive = false;
    const host = new LrcHost(config, this.hostListener, this.hostSink);
    this.host = host;
    this.hostRunning = true;
    this.hostStatus = '主控端已申请连接，建立会话…';
    LrcLog.i('host: 领取授权 session=' + grant.id + ' room=' + grant.room + ' signal=' + config.signal);
    host.start();
  }

  onHostStatus(text: string): void {
    this.hostStatus = text;
  }

  onHostPeer(peer: string, connected: boolean, path: string): void {
    this.hostConnected = connected;
    this.hostGrantAt = 0;
    if (connected) {
      this.hostPeerText = peer;
      this.hostSessionPath = path;
      this.hostGrantText = '主控端在线 · ' + path;
      this.hostStatus = '主控端已连接（' + path + '，' +
        (AccessibilityBridge.isReady() ? '可控制本机：点击/滑动' : '仅观看/协助') + '）';
      const sid = this.hostSessionId;
      if (sid.length > 0 && this.token.length > 0) {
        this.client.active(this.token, sid, path).catch((e: BusinessError) => {
          LrcLog.w('host: 上报 active 失败 ' + e.message);
        });
      }
      return;
    }
    // 断开：释放目录占用（target 可以 end），停掉本实例，但保持 hostAllow 等下一次连接
    const sid = this.hostSessionId;
    this.hostPeerText = '';
    this.hostSessionPath = '';
    this.hostGrantText = '';
    this.hostStatus = this.hostAllow ? '主控端已断开，等待下一次连接…' : '主控端已断开';
    if (sid.length > 0 && this.token.length > 0) {
      this.client.end(this.token, sid).catch((e: BusinessError) => {
        LrcLog.w('host: 释放会话失败 ' + e.message);
      });
    }
    this.hostSessionId = '';
    this.stopHostSession('主控端断开');
    this.hostStatsText = '';
    this.hostAdaptiveText = '';
  }

  onHostStats(fps: number, kbps: number, width: number, height: number): void {
    this.hostStatsText = fps + ' fps · ' + kbps + ' kbps · 采集 ' + width + '×' + height;
  }

  onHostAdaptive(text: string): void {
    this.hostAdaptiveText = text;
  }

  onHostInput(text: string): void {
    this.hostInputText = text;
  }

  /** 无障碍服务是否已启用（决定被控端能否真正操作本机）。 */
  private a11yHint(): string {
    if (AccessibilityBridge.isReady()) {
      return '输入注入：已启用（无障碍服务）';
    }
    return '输入注入：未启用（零售 HarmonyOS 不开放第三方无障碍扩展入口；' +
      'OpenHarmony/开发版可在 设置 → 无障碍 开启「lrc 远控输入」；当前只回显）';
  }

  onHostError(text: string): void {
    this.hostError = text;
  }

  // SessionListener 的落地实现（由 PageSessionListener 转发）
  onSessionStatus(text: string): void {
    this.streamStatus = text;
  }

  onSessionCapabilities(caps: Caps): void {
    this.keyboardKnown = true;
    this.updateKeyboard(caps);
  }

  private updateKeyboard(caps: Caps | null): void {
    const desktop = this.currentWindowId === WindowTopic.DESKTOP;
    this.readOnly = caps !== null && caps.viewOnly();
    this.bulkText = caps !== null && caps.supports(FeatureBits.TEXT_COMMIT);
    const writable = this.keyboardKnown && !this.readOnly;
    this.canType = writable && (this.bulkText || (desktop && (caps === null || caps.supports(FeatureBits.IME))));
    this.canPressKeys = writable && (desktop ? (caps === null || caps.supports(FeatureBits.KEYBOARD)) :
      (caps !== null && caps.windowKey()));
    if ((!this.canType && this.keyboardMode === 'text') || (!this.canPressKeys && this.keyboardMode === 'keys')) {
      this.closeKeyboard();
    }
  }

  onSessionConnected(hello: ServerHello, path: string): void {
    this.connected = true;
    this.streamPath = path;
    // 旧主机不发能力声明。探测期结束前不展示可用的输入入口。
    const current = this.session;
    setTimeout(() => {
      if (current !== null && current === this.session && current.capabilityInfo() === null) {
        this.keyboardKnown = true;
        this.updateKeyboard(null);
      }
    }, LrcSession.WINDOW_LIST_WAIT_MS);
    this.remoteSize = hello.width + '×' + hello.height;
    this.streamStatus = '已连接';
    this.screen.setViewport(hello.width, hello.height).then(() => {
      if (current !== null && this.session === current) {
        current.requestFull();
      }
    }).catch((e: Error) => {
      this.streamStatus = '建立视口失败：' + e.message;
    });
    // 不在这里上报 active：目录的 active/disconnected 由被控端（lrc-host）在鉴权成功后上报，
    // 控制端调用会被服务端以 403「无权操作此会话」拒绝。
  }

  onSessionWindows(list: WindowInfo[]): void {
    this.windowMode = true;
    this.windows = list;
    this.windowPage = Math.min(this.windowPage, this.windowPageCount() - 1);
    if (this.windowNotice === '正在刷新窗口列表…') {
      this.windowNotice = '';
    }
  }

  onSessionWindowMode(available: boolean): void {
    this.windowMode = available;
    if (!available) {
      this.windowPickerOpen = false;
      this.windows = [];
    }
  }

  private confirmTarget(id: number): void {
    if (id !== this.currentWindowId) {
      this.releasePointer();
      this.closeKeyboard();
      this.drafts.set(this.currentWindowId, this.draft);
      this.draft = this.drafts.get(id) ?? new StreamDraft();
      this.drafts.delete(id);
      this.currentWindowId = id;
      const selected = this.windows.find((item: WindowInfo) => item.id === id);
      this.currentWindowTitle = id === WindowTopic.DESKTOP ? '' : (selected?.title || '窗口 ' + id);
      this.cursorVisible = false;
      this.updateKeyboard(this.session?.capabilityInfo() ?? null);
    }
    this.selecting = false;
    this.uncertainWindow = false;
    this.windowNotice = '';
  }

  onSessionViewport(rect: CaptureRectInfo, confirmedId: number): void {
    this.remoteSize = rect.width + '×' + rect.height;
    if (confirmedId >= 0) {
      this.confirmTarget(confirmedId);
    }
    // 同一窗口只移动了原点时继续拖动。尺寸变化由 resizeView 统一释放。
    this.resizeView(this.viewport.width, this.viewport.height);
  }

  onSessionWindowTimeout(): void {
    this.releasePointer();
    this.closeKeyboard();
    this.selecting = false;
    this.uncertainWindow = true;
    this.toolsVisible = true;
    this.windowNotice = '切换未确认，请在「窗口」中返回桌面或断开重连';
  }

  onSessionCursor(x: number, y: number, visible: boolean): void {
    this.cursorX = x;
    this.cursorY = y;
    this.cursorVisible = visible;
  }

  onSessionDisconnected(reason: string): void {
    this.streamStatus = '已断开：' + reason;
    this.session = null;
    this.resetStreamInput();
    this.toolsVisible = true;
    const epoch = this.streamEpoch;
    setTimeout(() => {
      if (this.currentScreen === 'stream' && epoch === this.streamEpoch) {
        this.backToDevices();
      }
    }, 800);
  }

  onFrameReady(): void {
    if (this.screen.width !== this.viewport.sourceWidth || this.screen.height !== this.viewport.sourceHeight) {
      this.resizeView(this.viewport.width, this.viewport.height);
    } else if (this.nativeRender) {
      this.presentNative();
    } else {
      this.paint();
    }
    this.frameCounter += 1;
    const now0 = Date.now();
    if (this.perfLoggedAt === 0) {
      this.perfLoggedAt = now0;
    } else if (now0 - this.perfLoggedAt >= 2000) {
      const session = this.session;
      let rxKbps = 0;
      let linkText = 'link=none';
      if (session !== null) {
        const bytes = session.receivedByteCount();
        if (this.lastRxBytesAt > 0) {
          rxKbps = Math.round(((bytes - this.lastRxBytes) * 8) / (now0 - this.lastRxBytesAt));
        }
        this.lastRxBytes = bytes;
        this.lastRxBytesAt = now0;
        linkText = session.linkStatsText();
      }
      LrcLog.i('perf: decode=' + this.screen.avgDecodeMs.toFixed(1) + 'ms flush=' +
        this.screen.avgFlushMs.toFixed(1) + 'ms paint=' + this.avgPaintMs.toFixed(1) +
        'ms jpegBlocks=' + this.screen.jpegBlocks() + ' rx=' + rxKbps + 'kbps ' + linkText +
        ' fps=' + this.fpsText);
      this.perfLoggedAt = now0;
    }
    const now = Date.now();
    if (this.fpsStartedAt === 0) {
      this.fpsStartedAt = now;
    } else if (now - this.fpsStartedAt >= 1000) {
      const fps = Math.round((this.frameCounter * 1000) / (now - this.fpsStartedAt));
      this.fpsText = fps + ' fps';
      this.frameCounter = 0;
      this.fpsStartedAt = now;
    }
  }

  // ------------------------------------------------------------------
  // 绘制 / 输入
  // ------------------------------------------------------------------

  /** 把 PixelMap 按 letterbox 画进 Canvas。 */
  private paint(): void {
    const t0 = Date.now();
    this.paintInner();
    const dt = Date.now() - t0;
    this.avgPaintMs = this.avgPaintMs === 0 ? dt : this.avgPaintMs * 0.8 + dt * 0.2;
  }

  private paintInner(): void {
    const pm = this.screen.getPixelMap();
    const view = this.viewport;
    if (pm === null || view.scale <= 0) {
      return;
    }
    this.ctx.fillStyle = '#000000';
    this.ctx.fillRect(0, 0, view.width, view.height);
    this.ctx.drawImage(pm, view.left, view.top, view.sourceWidth * view.scale, view.sourceHeight * view.scale);
    this.drawnOnce = true;
  }

  private resizeView(width: number, height: number): void {
    if (width !== this.viewport.width || height !== this.viewport.height ||
      this.viewport.sourceWidth !== this.screen.width || this.viewport.sourceHeight !== this.screen.height) {
      this.releasePointer();
      this.viewport = new StreamViewport(width, height, this.screen.width, this.screen.height);
    }
    // 静止画面可能没有下一帧，旋转和输入法避让后也要立即重绘。
    if (this.nativeRender) {
      this.presentNative();
    } else {
      this.paint();
    }
  }

  // ------------------------------------------------------------------
  // 窗口模式操作
  // ------------------------------------------------------------------

  private static readonly WINDOW_PAGE_SIZE: number = 5;

  private windowPageCount(): number {
    if (this.windows.length === 0) {
      return 1;
    }
    return Math.ceil(this.windows.length / Index.WINDOW_PAGE_SIZE);
  }

  private windowPageItems(): WindowInfo[] {
    const start = this.windowPage * Index.WINDOW_PAGE_SIZE;
    return this.windows.slice(start, start + Index.WINDOW_PAGE_SIZE);
  }

  /** 选择采集窗口；id=0 表示整桌面。 */
  private selectWindow(id: number): void {
    const session = this.session;
    if (session === null || this.sending || this.selecting) {
      return;
    }
    this.windowPickerOpen = false;
    if (!this.uncertainWindow && id === this.currentWindowId) {
      return;
    }
    this.releasePointer();
    this.closeKeyboard();
    if ((this.uncertainWindow && id !== WindowTopic.DESKTOP) || !session.selectWindow(id)) {
      this.notifyInput('未能切换，请返回桌面或断开重连');
      return;
    }
    this.selecting = true;
    this.windowNotice = '正在切换画面…';
  }

  private backToDesktop(): void {
    this.selectWindow(WindowTopic.DESKTOP);
  }

  private refreshWindows(): void {
    const session = this.session;
    if (session === null) {
      return;
    }
    session.refreshWindows();
    if (!this.uncertainWindow) {
      this.windowNotice = '正在刷新窗口列表…';
    }
  }

  /** XComponent 原生渲染：把当前 RGBA 帧直接画进 Surface（不经过 PixelMap）。 */
  private presentNative(): void {
    const w = this.screen.width;
    const h = this.screen.height;
    if (w <= 0 || h <= 0) {
      return;
    }
    if (!nativeEntry.surfaceReady()) {
      return;
    }
    const rc: number = nativeEntry.presentFrame(this.screen.pixelBytes().buffer as ArrayBuffer, w, h) as number;
    if (rc !== 0) {
      const now = Date.now();
      if (now - this.nativeErrorLogged > 3000) {
        this.nativeErrorLogged = now;
        LrcLog.w('render: presentFrame 失败 rc=' + rc);
      }
    }
  }

  private sendPointer(events: InputEvent[]): void {
    const session = this.session;
    if (session !== null) {
      for (const input of events) {
        session.sendInput(input);
      }
    }
  }

  private releasePointer(): void {
    this.sendPointer(this.pointer.release());
  }

  private sendTouch(event: TouchEvent): void {
    if (event.type === TouchType.Cancel || !this.connected || this.readOnly || this.windowPickerOpen ||
      this.selecting || this.uncertainWindow || this.sending) {
      this.releasePointer();
      return;
    }
    const changed = event.changedTouches;
    if (event.type === TouchType.Down) {
      const touch = changed.length > 0 ? changed[0] : event.touches[0];
      if (touch !== undefined) {
        this.sendPointer(this.pointer.down(this.viewport, touch.id, touch.x, touch.y));
      }
      return;
    }
    const id = this.pointer.activeId();
    if (id < 0) {
      return;
    }
    const up = event.type === TouchType.Up;
    const points = changed.length > 0 || up ? changed : event.touches;
    const point = points.find((item: TouchObject) => item.id === id);
    if (point !== undefined) {
      this.sendPointer(this.pointer.move(this.viewport, id, point.x, point.y));
    }
    if (up && (point !== undefined || changed.length === 0 || event.touches.length === 0)) {
      this.releasePointer();
    }
  }

  private rotateStream(auto: boolean): void {
    this.releasePointer();
    this.manualOrientation = !auto;
    const mode = auto ? window.Orientation.AUTO_ROTATION_UNSPECIFIED :
      (this.landscape ? window.Orientation.PORTRAIT : window.Orientation.AUTO_ROTATION_LANDSCAPE);
    this.displayPolicy.rotate(getContext(this) as common.UIAbilityContext, mode, () => {
      this.manualOrientation = false;
      this.notifyInput('当前窗口不支持切换方向，请在全屏下重试');
    });
  }

  private notifyInput(text: string): void {
    if (this.noticeTimer >= 0) {
      clearTimeout(this.noticeTimer);
    }
    this.inputNotice = text;
    this.noticeTimer = setTimeout(() => {
      this.inputNotice = '';
      this.noticeTimer = -1;
    }, 3200);
  }

  private closeKeyboard(): void {
    if (this.focusTimer >= 0) {
      clearTimeout(this.focusTimer);
      this.focusTimer = -1;
    }
    if (this.keyboardMode === 'text') {
      this.draftController.stopEditing();
      this.getUIContext().getFocusController().clearFocus();
    }
    this.keyboardMode = 'closed';
    this.composing = false;
  }

  private showKeyboard(mode: string): void {
    if (!this.connected || this.readOnly || this.selecting || this.uncertainWindow || this.sending) {
      return;
    }
    if ((mode === 'text' && !this.canType) || (mode === 'keys' && !this.canPressKeys)) {
      const feature = !this.canType && !this.canPressKeys ? '键盘输入' : (mode === 'text' ? '文字输入' : '按键');
      this.notifyInput(this.currentWindowId === WindowTopic.DESKTOP ? '主机不支持' + feature :
        '当前主机不支持单窗口' + feature + '，请返回桌面或升级主机');
      return;
    }
    this.releasePointer();
    this.closeKeyboard();
    this.keyboardMode = mode;
    if (this.currentWindowId !== WindowTopic.DESKTOP) {
      this.session?.refreshWindows();
    }
  }

  private focusDraft(): void {
    // TextInput 是按需挂载的。等本轮挂载结束再请求焦点，首次点击即可唤起输入法。
    if (this.focusTimer >= 0) {
      clearTimeout(this.focusTimer);
    }
    this.focusTimer = setTimeout(() => {
      this.focusTimer = -1;
      if (this.keyboardMode === 'text' && this.canType && this.currentScreen === 'stream') {
        try {
          this.getUIContext().getFocusController().requestFocus('remoteDraft');
        } catch (e) {
          this.notifyInput('请点输入栏唤起键盘');
        }
      }
    }, 0);
  }

  private async sendDraft(): Promise<void> {
    const session = this.session;
    if (session === null || !this.canType || this.keyboardMode !== 'text' || this.sending ||
      this.composing || this.selecting || this.uncertainWindow) {
      return;
    }
    const draft = this.draft;
    if (draft.recovery.length > 0) {
      this.notifyInput('请先恢复或放弃上一次填写的文字');
      return;
    }
    const value = draft.take();
    if (value.length === 0) {
      return;
    }
    const id = this.currentWindowId;
    this.releasePointer();
    this.sending = true;
    let result = TextStatus.UNCERTAIN;
    try {
      result = await session.sendText(id, value);
    } catch (e) {
      // 发送可能部分完成，保留草稿，不能自动重发。
    }
    if (session !== this.session) {
      return;
    }
    this.sending = false;
    if (result === TextStatus.OK || result === TextStatus.LEGACY_SENT) {
      if (result === TextStatus.LEGACY_SENT) {
        this.notifyInput('已逐字发送，请在电脑上核对');
      }
      return;
    }
    draft.failed(value, this.currentWindowId === id && this.composing);
    if (result === TextStatus.INVALID) {
      this.notifyInput(this.bulkText ? '文字过长或包含非法控制字符' :
        '旧主机每次限 ' + Proto.LEGACY_TEXT_LIMIT + ' 个单行字符');
    } else if (result === TextStatus.UNAVAILABLE || result === TextStatus.FOCUS_CHANGED) {
      this.notifyInput('未填写，请重新点击远端输入框并检查控制权限');
    } else {
      this.notifyInput('填写结果未确认，请先核对电脑画面，避免重复');
    }
  }

  private async pressRemoteKey(scan: number, extended: boolean, ctrl: boolean): Promise<void> {
    const session = this.session;
    if (session === null || !this.canPressKeys || this.sending || this.keyboardMode !== 'keys') {
      return;
    }
    let result = TextStatus.UNCERTAIN;
    try {
      result = await session.sendKey(scan, extended, ctrl);
    } catch (e) {
      // 结果未知，不能自动重复按键。
    }
    if (session !== this.session || result === TextStatus.OK || result === TextStatus.LEGACY_SENT) {
      return;
    }
    if (result === TextStatus.FOCUS_CHANGED) {
      this.notifyInput('按键未发送，请重新点击目标窗口');
    } else if (result === TextStatus.UNAVAILABLE) {
      this.notifyInput('按键未发送，请稍后再试或检查控制权限');
    } else {
      this.notifyInput('按键结果未确认，请先核对电脑画面');
    }
  }

  // ------------------------------------------------------------------
  // 视图
  // ------------------------------------------------------------------

  @Builder
  statusBar(title: string) {
    Row() {
      Text(title).fontSize(18).fontColor('#E6EDF3').fontWeight(FontWeight.Medium)
      Blank()
      Text(this.errorText.length > 0 ? this.errorText : '')
        .fontSize(12).fontColor('#F85149').maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis })
    }
    .width('100%')
    .padding({ left: 20, right: 20, top: 14, bottom: 14 })
    .backgroundColor('#161B22')
  }

  @Builder
  roleTabs() {
    Row({ space: 8 }) {
      Text('主控')
        .fontSize(14)
        .fontColor(this.hostMode ? '#8B949E' : '#E6EDF3')
        .padding({ left: 18, right: 18, top: 8, bottom: 8 })
        .backgroundColor(this.hostMode ? '#161B22' : '#1F6FEB')
        .borderRadius(8)
        .onClick(() => {
          this.hostMode = false;
          if (this.token.length > 0) {
            // 已登录：切回主控必须回到设备列表/正在进行的串流，不能退回登录页（登录结果丢失）
            this.currentScreen = this.session !== null ? 'stream' : 'devices';
            if (this.heartbeatTimer < 0) {
              this.startHeartbeat();
            }
          } else if (this.account.length > 0 && this.password.length > 0) {
            // 未登录但记住了账号密码：静默登录，避免每次切换都手输
            this.currentScreen = 'login';
            this.doLogin();
          } else {
            this.currentScreen = 'login';
          }
        })
      Text('被控')
        .fontSize(14)
        .fontColor(this.hostMode ? '#E6EDF3' : '#8B949E')
        .padding({ left: 18, right: 18, top: 8, bottom: 8 })
        .backgroundColor(this.hostMode ? '#1F6FEB' : '#161B22')
        .borderRadius(8)
        .onClick(() => {
          this.hostMode = true;
          this.currentScreen = 'host';
        })
    }
    .width('100%')
    .justifyContent(FlexAlign.Center)
  }

  @Builder
  hostView() {
    Column({ space: 10 }) {
      Row() {
        Column({ space: 2 }) {
          Text('本机被控').fontSize(12).fontColor('#8B949E')
          Text(this.hostRunning ? (this.hostPeerText.length > 0 ? '主控端在线' : '等待主控端…') : '未启动')
            .fontSize(15).fontColor(this.hostRunning ? '#3FB950' : '#E6EDF3')
        }
        .alignItems(HorizontalAlign.Start)
        .layoutWeight(1)
        Button(this.hostRunning ? '停止被控' : (this.token.length > 0 ? '允许被控' : '开始被控'))
          .height(34).fontSize(13)
          .backgroundColor(this.hostRunning ? '#DA3633' : '#238636')
          .onClick(() => {
            if (this.hostRunning) {
              this.stopHost();
            } else {
              this.startHost();
            }
          })
      }
      .width('100%')
      .padding(12)
      .backgroundColor('#161B22')
      .borderRadius(10)

      if (this.token.length > 0) {
        Text('账号模式：开启后，同账号的 Windows/PICO 主控端可在设备列表里连接本机。')
          .fontSize(12).fontColor('#8B949E').width('100%')
        Text(AccessibilityBridge.isReady()
          ? '能力声明：可控制（无障碍输入已启用）——对端可点击/滑动本机；键盘文本/滚轮暂不支持。'
          : '能力声明 VIEW_ONLY（投屏/协助）：零售 HarmonyOS 不开放第三方无障碍注入入口，对端只能看屏。')
          .fontSize(12).fontColor('#8B949E').width('100%')
      } else {
        Text('未登录账号：当前只能用下方「直连（调试）」手动连接。')
          .fontSize(12).fontColor('#8B949E').width('100%')
      }
      if (this.hostGrantText.length > 0) {
        Text(this.hostGrantText).fontSize(12).fontColor('#58A6FF').width('100%')
      }
      if (this.hostStatus.length > 0) {
        Text(this.hostStatus).fontSize(12).fontColor('#8B949E').width('100%')
      }
      if (this.hostStatsText.length > 0) {
        Text(this.hostStatsText).fontSize(12).fontColor('#3FB950').width('100%')
      }
      if (this.hostAdaptiveText.length > 0) {
        Text(this.hostAdaptiveText).fontSize(12).fontColor('#58A6FF').width('100%')
      }
      if (this.hostDebugOpen && this.hostInputText.length > 0) {
        Text('远端输入：' + this.hostInputText).fontSize(12).fontColor('#58A6FF').width('100%')
      }
      if (this.hostError.length > 0) {
        Text(this.hostError).fontSize(12).fontColor('#F85149').width('100%')
      }
      Row({ space: 8 }) {
        Toggle({ type: ToggleType.Checkbox, isOn: this.hostBlockDiff })
          .enabled(!this.hostRunning)
          .onChange((on: boolean) => {
            this.hostBlockDiff = on;
          })
        Text('块级差分 + zstd 无损（静止 0 字节，只传变化块）').fontSize(12).fontColor('#8B949E')
      }
      .width('100%')

      Row() {
        Text(this.hostDebugOpen ? '▾ 直连（调试）' : '▸ 直连（调试）').fontSize(13).fontColor('#8B949E')
      }
      .width('100%')
      .onClick(() => {
        this.hostDebugOpen = !this.hostDebugOpen;
      })
      if (this.hostDebugOpen) {
        Text('信令地址').fontSize(12).fontColor('#8B949E').width('100%')
        TextInput({ text: this.hostSignal }).width('100%').height(40)
          .backgroundColor('#161B22').fontColor('#E6EDF3').enabled(!this.hostRunning)
          .onChange((v: string) => {
            this.hostSignal = v;
          })
        Row({ space: 8 }) {
          TextInput({ text: this.hostRoom }).width('48%').height(40).type(InputType.Number)
            .backgroundColor('#161B22').fontColor('#E6EDF3').enabled(!this.hostRunning)
            .onChange((v: string) => {
              this.hostRoom = v;
            })
          TextInput({ text: this.hostPassword }).width('48%').height(40).type(InputType.Password)
            .backgroundColor('#161B22').fontColor('#E6EDF3').enabled(!this.hostRunning)
            .onChange((v: string) => {
              this.hostPassword = v;
            })
        }
        .width('100%')
        Row({ space: 8 }) {
          TextInput({ text: this.hostFps }).width('48%').height(40).type(InputType.Number)
            .backgroundColor('#161B22').fontColor('#E6EDF3').enabled(!this.hostRunning)
            .onChange((v: string) => {
              this.hostFps = v;
            })
          TextInput({ text: this.hostQuality }).width('48%').height(40).type(InputType.Number)
            .backgroundColor('#161B22').fontColor('#E6EDF3').enabled(!this.hostRunning)
            .onChange((v: string) => {
              this.hostQuality = v;
            })
        }
        .width('100%')
        Button('开始直连被控')
          .width('100%').height(40).fontSize(13)
          .backgroundColor('#1F6FEB')
          .enabled(!this.hostRunning)
          .onClick(() => {
            this.startHostDirect();
          })
      }
      Text(this.token.length > 0
        ? (AccessibilityBridge.isReady()
          ? '账号模式：无障碍输入已启用 → 主控端可点击/滑动本机。'
          : '账号模式：仅观看（零售系统不开放第三方无障碍注入）')
        : this.a11yHint())
        .fontSize(11).fontColor('#484F58').width('100%')
      if (this.hostDebugOpen) {
        Text(this.a11yHint()).fontSize(11)
          .fontColor(AccessibilityBridge.isReady() ? '#3FB950' : '#484F58').width('100%')
      }
      Blank()
    }
    .width('100%')
    .height('100%')
    .padding({ left: 16, right: 16, top: 12, bottom: 16 })
    .backgroundColor('#0D1117')
  }

  @Builder
  loginView() {
    Column({ space: 14 }) {
      Text('lrc').fontSize(44).fontColor('#58A6FF').fontWeight(FontWeight.Bold)
      Text('轻量自研远控 · 鸿蒙控制端').fontSize(13).fontColor('#8B949E')
      TextInput({ placeholder: '账号', text: this.account })
        .width('100%').height(46).type(InputType.Normal)
        .backgroundColor('#161B22').fontColor('#E6EDF3').placeholderColor('#6E7681')
        .onChange((v: string) => {
          this.account = v;
        })
      TextInput({ placeholder: '密码', text: this.password })
        .width('100%').height(46).type(InputType.Password)
        .backgroundColor('#161B22').fontColor('#E6EDF3').placeholderColor('#6E7681')
        .onChange((v: string) => {
          this.password = v;
        })
      Button(this.loginBusy ? '登录中…' : '登录')
        .width('100%').height(46).enabled(!this.loginBusy)
        .backgroundColor('#238636')
        .onClick(() => {
          this.doLogin();
        })
      if (this.errorText.length > 0) {
        Text(this.errorText).fontSize(12).fontColor('#F85149').width('100%')
      }
      Text('登录状态与密码保存在本机应用私有目录，下次打开/切换角色会自动登录。')
        .fontSize(11).fontColor('#484F58').width('100%')
      Divider().color('#21262D').margin({ top: 6 })
      Row() {
        Text(this.debugOpen ? '▾ 直连（调试）' : '▸ 直连（调试）').fontSize(13).fontColor('#8B949E')
      }
      .width('100%')
      .onClick(() => {
        this.debugOpen = !this.debugOpen;
      })
      if (this.debugOpen) {
        TextInput({ placeholder: '信令地址 ip:port', text: this.debugSignal })
          .width('100%').height(42).backgroundColor('#161B22').fontColor('#E6EDF3')
          .onChange((v: string) => {
            this.debugSignal = v;
          })
        TextInput({ placeholder: '房间号', text: this.debugRoom })
          .width('100%').height(42).type(InputType.Number).backgroundColor('#161B22').fontColor('#E6EDF3')
          .onChange((v: string) => {
            this.debugRoom = v;
          })
        TextInput({ placeholder: '被控密码', text: this.debugPassword })
          .width('100%').height(42).type(InputType.Password).backgroundColor('#161B22').fontColor('#E6EDF3')
          .onChange((v: string) => {
            this.debugPassword = v;
          })
        Button('直连')
          .width('100%').height(42).backgroundColor('#1F6FEB')
          .onClick(() => {
            this.connectDirect();
          })
      }
      Blank()
      Text('服务端：' + DirectoryClient.DEFAULT_ENDPOINT).fontSize(11).fontColor('#484F58')
    }
    .width('100%')
    .height('100%')
    .padding({ left: 28, right: 28, top: 80, bottom: 40 })
    .alignItems(HorizontalAlign.Start)
    .backgroundColor('#0D1117')
  }

  @Builder
  deviceRow(device: Device) {
    Row({ space: 10 }) {
      Column({ space: 4 }) {
        Text(DeviceCatalog.displayName(device.id, device.name, this.deviceList))
          .fontSize(16).fontColor('#E6EDF3').maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis })
        Text(DeviceCatalog.statusText(device)).fontSize(12).fontColor('#8B949E')
      }
      .alignItems(HorizontalAlign.Start)
      .layoutWeight(1)

      Button('连接')
        .height(34).fontSize(13)
        .backgroundColor('#1F6FEB')
        .enabled(device.status === 'available' || device.status === 'preparing')
        .onClick(() => {
          this.connectTo(device);
        })
    }
    .width('100%')
    .padding(12)
    .backgroundColor('#161B22')
    .borderRadius(10)
  }

  @Builder
  devicesView() {
    Column({ space: 12 }) {
      Row() {
        Column({ space: 2 }) {
          Text('本机').fontSize(12).fontColor('#8B949E')
          Text(this.localName).fontSize(15).fontColor('#E6EDF3')
        }
        .alignItems(HorizontalAlign.Start)
        .layoutWeight(1)
        Text('退出').fontSize(13).fontColor('#8B949E')
          .onClick(() => {
            this.doLogout();
          })
      }
      .width('100%')
      .padding(12)
      .backgroundColor('#161B22')
      .borderRadius(10)

      Text('我的其他电脑').fontSize(13).fontColor('#8B949E').width('100%')
      if (this.deviceList.length === 0) {
        Column({ space: 6 }) {
          Text('暂无可连接设备').fontSize(14).fontColor('#8B949E')
          Text('在被控电脑上登录同一账号并开启被控').fontSize(12).fontColor('#484F58')
        }
        .width('100%')
        .padding(24)
        .backgroundColor('#161B22')
        .borderRadius(10)
      } else {
        List({ space: 8 }) {
          // key 里必须带 status/name：ArkUI 的 ForEach 只在 key 变化时重建子项，
          // 只按 device.id 做 key 会让「使用中 -> 可连接」这类状态变化永远不刷新（真机踩坑）。
          ForEach(this.deviceList, (device: Device) => {
            ListItem() {
              this.deviceRow(device);
            }
          }, (device: Device) => device.id + ':' + device.status + ':' + device.name)
        }
        .layoutWeight(1)
        .width('100%')
      }
      Blank()
    }
    .width('100%')
    .height('100%')
    .padding({ left: 16, right: 16, top: 16, bottom: 16 })
    .backgroundColor('#0D1117')
  }

  @Builder
  windowPickerOverlay() {
    Column({ space: 8 }) {
      Row() {
        Text(this.uncertainWindow ? '请先返回桌面或重连' : '选择远程窗口')
          .fontSize(16).fontColor('#E6EDF3').fontWeight(FontWeight.Medium)
        Blank()
        Button('关闭').height(36).fontSize(14).backgroundColor('#30363D')
          .onClick(() => { this.windowPickerOpen = false; })
      }
      .width('100%')

      List({ space: 6 }) {
        if (this.windows.length === 0) {
          ListItem() {
            Text('暂无可选窗口').fontSize(14).fontColor('#8B949E')
          }
        }
        ForEach(this.windowPageItems(), (w: WindowInfo) => {
          ListItem() {
            Row({ space: 8 }) {
              Column({ space: 2 }) {
                Text(w.title.length > 0 ? w.title : ('窗口 ' + w.id))
                  .fontSize(14).fontColor(w.selectable() && !w.isMinimized() && !this.uncertainWindow ?
                    '#E6EDF3' : '#8B949E')
                  .maxLines(1).textOverflow({ overflow: TextOverflow.Ellipsis })
                Text(w.width + '×' + w.height + (w.isFocused() ? ' · 前台' : '') +
                  (w.isMinimized() ? ' · 已最小化' : '') + (w.isCrossDisplay() ? ' · 跨显示器' : ''))
                  .fontSize(11).fontColor('#8B949E')
              }
              .alignItems(HorizontalAlign.Start)
              .layoutWeight(1)
              if (w.selectable() && !w.isMinimized() && !this.uncertainWindow) {
                Text('选择').fontSize(14).fontColor('#79B8FF')
              }
            }
            .width('100%').padding(10).borderRadius(8)
            .backgroundColor(this.currentWindowId === w.id ? '#1F6FEB33' : '#21262D')
            .enabled(w.selectable() && !w.isMinimized() && !this.uncertainWindow)
            .onClick(() => { this.selectWindow(w.id); })
          }
        }, (w: WindowInfo) => w.id + ':' + w.title + ':' + w.flags + ':' + w.width + ':' + w.height)
      }
      .width('100%').layoutWeight(1)

      if (this.windowPageCount() > 1) {
        Row({ space: 16 }) {
          Button('上一页').height(34).fontSize(13).enabled(this.windowPage > 0)
            .onClick(() => { this.windowPage--; })
          Text((this.windowPage + 1) + ' / ' + this.windowPageCount()).fontSize(12).fontColor('#CDD9E5')
          Button('下一页').height(34).fontSize(13).enabled(this.windowPage < this.windowPageCount() - 1)
            .onClick(() => { this.windowPage++; })
        }
      }
      Row({ space: 8 }) {
        Button('返回桌面').fontSize(14).height(38).layoutWeight(1).backgroundColor('#1F6FEB')
          .onClick(() => { this.backToDesktop(); })
        Button('刷新列表').fontSize(14).height(38).layoutWeight(1).backgroundColor('#30363D')
          .onClick(() => { this.refreshWindows(); })
      }
      .width('100%')
    }
    .width('92%').height('92%').constraintSize({ maxWidth: 520, maxHeight: 500 })
    .padding(12).backgroundColor('#161B22').borderRadius(16)
  }

  @Styles
  toolStyle() {
    .backgroundColor('#26313E').borderRadius(9).height(40).padding(0).layoutWeight(1)
  }

  @Builder
  streamToolbar() {
    Column({ space: 4 }) {
      if (!this.landscape && this.connected) {
        Row({ space: 8 }) {
          Text(this.currentWindowId === 0 ? '桌面' : this.currentWindowTitle)
            .fontSize(12).fontColor('#CDD9E5').layoutWeight(1).maxLines(1)
            .textOverflow({ overflow: TextOverflow.Ellipsis })
          Text(this.remoteSize + '  ' + this.fpsText).fontSize(12).fontColor('#9BAAB9')
          Text(DeviceCatalog.pathName(this.streamPath)).fontSize(12).fontColor('#56D797')
        }.width('100%').padding({ left: 6, right: 6 })
      }
      Row({ space: 5 }) {
        Button('返回', { type: ButtonType.Normal })
          .toolStyle().fontSize(14).fontColor('#E6EDF3')
          .onClick(() => { this.backToDevices(); })
        if (this.windowMode) {
          Button('窗口', { type: ButtonType.Normal })
            .toolStyle().fontSize(14).fontColor('#E6EDF3')
            .enabled(!this.sending && !this.selecting)
            .onClick(() => {
              this.releasePointer();
              this.windowPickerOpen = true;
              this.windowPage = 0;
              this.refreshWindows();
            })
        }
        Button(this.landscape ? '竖屏' : '横屏', { type: ButtonType.Normal })
          .toolStyle().fontSize(14).fontColor('#E6EDF3')
          .onClick(() => { this.rotateStream(false); })
        if (this.manualOrientation) {
          Button('自动', { type: ButtonType.Normal })
            .toolStyle().fontSize(14).fontColor('#E6EDF3')
            .onClick(() => { this.rotateStream(true); })
        }
        Button(this.readOnly ? '仅观看' : '键盘', { type: ButtonType.Normal })
          .height(40).layoutWeight(1).fontSize(14).borderRadius(9).padding(0)
          .backgroundColor('#1F6FEB')
          .enabled(this.connected && this.keyboardKnown && !this.readOnly &&
            !this.selecting && !this.uncertainWindow && !this.sending)
          .onClick(() => { this.showKeyboard(this.canType ? 'text' : 'keys'); })
        Button('收起', { type: ButtonType.Normal })
          .toolStyle().fontSize(14).fontColor('#E6EDF3').enabled(this.connected)
          .onClick(() => {
            this.releasePointer();
            this.toolsVisible = false;
          })
      }
      .width('100%')
    }
    .width('100%').padding(6).backgroundColor('#111923')
  }

  @Builder
  shortcut(label: string, scan: number, extended: boolean, ctrl: boolean) {
    Button(label, { type: ButtonType.Normal })
      .height(38).constraintSize({ minWidth: 44 }).fontSize(14)
      .backgroundColor('#293747').borderRadius(8).padding({ left: 10, right: 10 })
      .onClick(() => { this.pressRemoteKey(scan, extended, ctrl); })
  }

  @Builder
  keyboardBar() {
    Row({ space: 5 }) {
      Button('收起').height(38).width(48).fontSize(14).padding(0).backgroundColor('#26313E')
        .onClick(() => { this.closeKeyboard(); })
      if (this.keyboardMode === 'text') {
        TextInput({
          text: this.draft.text,
          placeholder: this.bulkText ? '输入到远端' : '逐字输入 · 最多 ' + Proto.LEGACY_TEXT_LIMIT + ' 字',
          controller: this.draftController
        })
          .id('remoteDraft').layoutWeight(1).height(40).fontSize(15)
          .fontColor('#F0F6FC').placeholderColor('#9BAAB9').backgroundColor('#24303D')
          .padding({ left: 12, right: 12 }).borderRadius(10)
          .type(InputType.Normal).enterKeyType(EnterKeyType.Send)
          .enableKeyboardOnFocus(true).enableAutoFill(false)
          .onAppear(() => { this.focusDraft(); })
          .onChange((value: string, preview?: PreviewText) => {
            if (this.keyboardMode === 'text') {
              this.composing = preview !== undefined && preview.value.length > 0;
              this.draft.text = value;
            }
          })
          .onSubmit((key: EnterKeyType, event: SubmitEvent) => {
            event.keepEditableState();
            this.sendDraft();
          })
        if (this.draft.recovery.length > 0) {
          Button('恢复').height(38).width(52).padding(0).fontSize(14).focusOnTouch(false)
            .enabled(!this.composing).backgroundColor('#1F6FEB')
            .onClick(() => { this.draft.restore(); })
          Button('放弃').height(38).width(48).padding(0).fontSize(14).focusOnTouch(false)
            .backgroundColor('#26313E')
            .onClick(() => { this.draft.recovery = ''; })
        } else {
          Button(this.sending ? '等待' : '填写').height(38).width(52).padding(0)
            .fontSize(14).backgroundColor('#1F6FEB').focusOnTouch(false)
            .enabled(!this.sending && !this.composing && this.draft.text.length > 0)
            .onClick(() => { this.sendDraft(); })
          if (this.canPressKeys || this.currentWindowId !== WindowTopic.DESKTOP) {
            Button('按键').height(38).width(48).padding(0).fontSize(14).backgroundColor('#26313E')
              .enabled(!this.sending)
              .onClick(() => { this.showKeyboard('keys'); })
          }
        }
      } else {
        Scroll() {
          Row({ space: 5 }) {
            this.shortcut('回车', 0x1C, false, false)
            this.shortcut('退格', 0x0E, false, false)
            this.shortcut('Esc', 0x01, false, false)
            this.shortcut('Tab', 0x0F, false, false)
            this.shortcut('←', 0x4B, true, false)
            this.shortcut('↑', 0x48, true, false)
            this.shortcut('↓', 0x50, true, false)
            this.shortcut('→', 0x4D, true, false)
            this.shortcut('Delete', 0x53, true, false)
            this.shortcut('Ctrl+A', 0x1E, false, true)
            this.shortcut('Ctrl+C', 0x2E, false, true)
            this.shortcut('Ctrl+V', 0x2F, false, true)
            this.shortcut('Ctrl+Z', 0x2C, false, true)
          }
        }
        .scrollable(ScrollDirection.Horizontal).scrollBar(BarState.Off).layoutWeight(1).height(40)
        if (this.canType || this.currentWindowId !== WindowTopic.DESKTOP) {
          Button('文字').height(38).width(50).padding(0).fontSize(14).backgroundColor('#1F6FEB')
            .onClick(() => { this.showKeyboard('text'); })
        }
      }
    }
    .width('100%').height(52).padding({ left: 6, right: 6 }).backgroundColor('#111923')
  }

  @Builder
  streamCanvas() {
    Stack({ alignContent: Alignment.TopStart }) {
      if (this.nativeRender) {
        XComponent({ id: 'lrcSurface', type: XComponentType.SURFACE, libraryname: 'entry' })
          .width('100%').height('100%')
          .onLoad(() => { this.presentNative(); })
          .onAreaChange((oldArea: Area, area: Area) => {
            this.resizeView(Number(area.width), Number(area.height));
          })
          .onTouch((event: TouchEvent) => { this.sendTouch(event); })
      } else {
        Canvas(this.ctx)
          .width('100%').height('100%').backgroundColor('#000000')
          .onReady(() => {
            this.ctx.imageSmoothingEnabled = true;
            this.paint();
          })
          .onAreaChange((oldArea: Area, area: Area) => {
            this.resizeView(Number(area.width), Number(area.height));
          })
          .onTouch((event: TouchEvent) => { this.sendTouch(event); })
      }

      if (this.cursorVisible && this.viewport.scale > 0 && this.cursorX >= 0 && this.cursorY >= 0 &&
        this.cursorX < this.viewport.sourceWidth && this.cursorY < this.viewport.sourceHeight) {
        Circle()
          .width(12).height(12).fill('#FFFFFF').stroke('#000000').strokeWidth(1.5)
          .position({
            x: this.viewport.localX(this.cursorX) - 6,
            y: this.viewport.localY(this.cursorY) - 6
          })
          .hitTestBehavior(HitTestMode.None)
      }
      if (!this.connected || this.windowNotice.length > 0 || this.inputNotice.length > 0) {
        Text(this.inputNotice.length > 0 ? this.inputNotice :
          (this.connected ? this.windowNotice : this.streamStatus))
          .fontSize(13).fontColor('#F0F6FC').maxLines(2).textOverflow({ overflow: TextOverflow.Ellipsis })
          .padding(10).margin(8).borderRadius(10).backgroundColor('#E6222C38')
          .hitTestBehavior(HitTestMode.None)
      }
      if (!this.toolsVisible) {
        Column() {
          Button('工具').height(40).fontSize(14).backgroundColor('#DA1C354F')
            .onClick(() => {
              this.releasePointer();
              this.toolsVisible = true;
            })
        }
        .width('100%').height('100%').padding(8)
        .alignItems(HorizontalAlign.End).justifyContent(FlexAlign.End)
        .hitTestBehavior(HitTestMode.None)
      }
    }
    .width('100%').layoutWeight(1).clip(true).backgroundColor('#000000')
  }

  @Builder
  streamView() {
    Stack() {
      Column() {
        this.streamCanvas()
        if (this.keyboardMode !== 'closed') {
          this.keyboardBar()
        } else if (this.toolsVisible) {
          this.streamToolbar()
        }
      }
      .width('100%').height('100%')
      .onAreaChange((oldArea: Area, area: Area) => {
        this.landscape = Number(area.width) > Number(area.height);
      })
      if (this.windowPickerOpen) {
        Column() {
          this.windowPickerOverlay()
        }
        .width('100%').height('100%').justifyContent(FlexAlign.Center)
        .backgroundColor('#99000000').hitTestBehavior(HitTestMode.Default)
      }
    }
    .width('100%').height('100%')
  }

  build() {
    Column() {
      if (this.currentScreen !== 'stream') {
        this.roleTabs()
      }
      if (this.currentScreen === 'host') {
        this.hostView()
      } else if (this.currentScreen === 'login') {
        this.loginView()
      } else if (this.currentScreen === 'devices') {
        this.devicesView()
      } else {
        this.streamView()
      }
    }
    .width('100%')
    .height('100%')
    .padding({ top: this.currentScreen !== 'stream' ? 8 : 0 })
    .backgroundColor('#0D1117')
  }
}
