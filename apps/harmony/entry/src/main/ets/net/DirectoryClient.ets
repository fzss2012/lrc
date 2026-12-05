/**
 * 账号与设备目录客户端，逐函数对齐 D:\lrc\crates\lrc-directory\src\lib.rs
 * 与 Y:\pico-desktop 的 DirectoryClient.kt。
 *
 * 线格式：HTTPS POST {endpoint}/v1/{action}，body 为 a=b&c=d（RFC3986 百分号编码），
 * 响应是制表符分隔、逐字段百分号编码的文本行。**不是 JSON**，不要按 JSON 解析。
 */
import { http } from '@kit.NetworkKit';
import { BusinessError } from '@kit.BasicServicesKit';
import { LrcLog } from './LrcLog';
import { Utf8 } from './Utf8';

export class DirectoryErrorKind {
  static readonly UNAUTHORIZED: string = 'unauthorized';
  static readonly UNAVAILABLE: string = 'unavailable';
  static readonly REJECTED: string = 'rejected';
}

export class DirectoryException extends Error {
  kind: string;

  constructor(kind: string, message: string) {
    super(message);
    this.kind = kind;
    this.name = 'DirectoryException';
  }
}

export class DirectoryLogin {
  token: string;
  room: number;

  constructor(token: string, room: number) {
    this.token = token;
    this.room = room;
  }
}

/** 心跳里上报的本机状态（控制端 App 只填 allow/ready，其余留空）。 */
export class DirectoryReport {
  allow: boolean = false;
  ready: boolean = true;
  tcp: string = '';
  tunnel: string = '';
  activeSession: string = '';
  activePath: string = '';
}

export class DeviceStatus {
  static readonly AVAILABLE: string = 'available';
  static readonly PREPARING: string = 'preparing';
  static readonly DISABLED: string = 'disabled';
  static readonly BUSY: string = 'busy';
  static readonly OFFLINE: string = 'offline';

  static parse(value: string): string {
    if (value === DeviceStatus.AVAILABLE || value === DeviceStatus.PREPARING || value === DeviceStatus.DISABLED ||
      value === DeviceStatus.BUSY || value === DeviceStatus.OFFLINE) {
      return value;
    }
    throw new DirectoryException(DirectoryErrorKind.UNAVAILABLE, '未知设备状态: ' + value);
  }
}

export class Device {
  id: string;
  name: string;
  status: string;
  lastSeen: number;
  /** 房间号是 32 位无符号数（0..4294967295）。 */
  room: number;

  constructor(id: string, name: string, status: string, lastSeen: number, room: number) {
    this.id = id;
    this.name = name;
    this.status = status;
    this.lastSeen = lastSeen;
    this.room = room;
  }
}

export class DirectorySession {
  id: string;
  controllerId: string;
  targetId: string;
  phase: string;
  path: string;

  constructor(id: string, controllerId: string, targetId: string, phase: string, path: string) {
    this.id = id;
    this.controllerId = controllerId;
    this.targetId = targetId;
    this.phase = phase;
    this.path = path;
  }
}

/** 一次心跳返回的目录快照。 */
export class DirectorySnapshot {
  updatedAt: number = 0;
  devices: Device[] = [];
  sessions: DirectorySession[] = [];
}

/** 目录分配的连接授权：目标、信令、房间和本次会话专用密钥。 */
export class ConnectionGrant {
  id: string = '';
  secret: string = '';
  controllerId: string = '';
  targetId: string = '';
  targetName: string = '';
  signal: string = '';
  room: number = 0;
  tcp: string = '';
  tunnel: string = '';
  ttlSecs: number = 0;
}

export class DirectoryClient {
  static readonly DEFAULT_ENDPOINT: string = 'https://118.24.79.47';
  static readonly DEFAULT_SIGNAL: string = '118.24.79.47:7801';
  private static readonly TIMEOUT_MS: number = 5000;
  private static readonly MAX_BODY: number = 1 << 20;

  private endpoint: string;

  constructor(endpoint: string = DirectoryClient.DEFAULT_ENDPOINT) {
    this.endpoint = endpoint;
  }

  /** 登录并登记本机。deviceId 必须是 16 位十六进制，否则服务端返回 400。 */
  async login(account: string, password: string, deviceId: string, name: string): Promise<DirectoryLogin> {
    const reply = await this.request('login', [
      'account=' + DirectoryClient.escape(account),
      'password=' + DirectoryClient.escape(password),
      'device_id=' + DirectoryClient.escape(deviceId),
      'name=' + DirectoryClient.escape(name)
    ]);
    const fields = DirectoryClient.row(DirectoryClient.trimEnd(reply));
    if (fields.length !== 2) {
      throw new DirectoryException(DirectoryErrorKind.UNAVAILABLE, '登录响应字段数量不符: ' + fields.length);
    }
    return new DirectoryLogin(fields[0], DirectoryClient.numberU32(fields[1]));
  }

  async heartbeat(token: string, report: DirectoryReport): Promise<DirectorySnapshot> {
    const reply = await this.request('heartbeat', [
      'token=' + DirectoryClient.escape(token),
      'allow=' + (report.allow ? '1' : '0'),
      'ready=' + (report.ready ? '1' : '0'),
      'tcp=' + DirectoryClient.escape(report.tcp),
      'tunnel=' + DirectoryClient.escape(report.tunnel),
      'active_session=' + DirectoryClient.escape(report.activeSession),
      'active_path=' + DirectoryClient.escape(report.activePath)
    ]);
    return DirectoryClient.decodeSnapshot(reply);
  }

  async rename(token: string, name: string): Promise<void> {
    await this.request('rename', ['token=' + DirectoryClient.escape(token), 'name=' + DirectoryClient.escape(name)]);
  }

  /** 控制端申请连接目标设备，返回本次会话的授权。 */
  async allocate(token: string, targetId: string): Promise<ConnectionGrant> {
    const reply = await this.request('allocate',
      ['token=' + DirectoryClient.escape(token), 'target=' + DirectoryClient.escape(targetId)]);
    return DirectoryClient.decodeGrant(reply);
  }

  /**
   * 被控端领取本次会话授权（只有 target 能调用）：/v1/incoming。
   *
   * 控制端 allocate 后目录里是 pending；被控端在心跳快照里看到 target == 自己的 session
   * 后调这里拿到 secret/signal/room，再启动 LrcHost（受管会话用 secret 做双向证词）。
   */
  async incoming(token: string, sessionId: string): Promise<ConnectionGrant> {
    const reply = await this.request('incoming',
      ['token=' + DirectoryClient.escape(token), 'session=' + DirectoryClient.escape(sessionId)]);
    return DirectoryClient.decodeGrant(reply);
  }

  async active(token: string, sessionId: string, path: string): Promise<void> {
    await this.request('active', [
      'token=' + DirectoryClient.escape(token),
      'session=' + DirectoryClient.escape(sessionId),
      'path=' + DirectoryClient.escape(path)
    ]);
  }

  async disconnected(token: string, sessionId: string): Promise<void> {
    await this.request('disconnected',
      ['token=' + DirectoryClient.escape(token), 'session=' + DirectoryClient.escape(sessionId)]);
  }

  /**
   * 结束本次会话授权（控制端可调用）。
   *
   * 目录的 active/disconnected 只接受**被控端**上报（服务端校验 identity == target，
   * 控制端调用会 403「无权操作此会话」）；控制端主动结束/返回时用 end 释放授权即可。
   */
  async end(token: string, sessionId: string): Promise<void> {
    await this.request('end', ['token=' + DirectoryClient.escape(token), 'session=' + DirectoryClient.escape(sessionId)]);
  }

  async logout(token: string): Promise<void> {
    await this.request('logout', ['token=' + DirectoryClient.escape(token)]);
  }

  private async request(action: string, fields: string[]): Promise<string> {
    const body = fields.join('&');
    const url = this.endpoint + '/v1/' + action;
    const req = http.createHttp();
    try {
      const headers: Record<string, string> = {
        'Content-Type': 'application/x-www-form-urlencoded'
      };
      LrcLog.i('dir: POST ' + url + ' body=' + body.length + 'B');
      const res = await req.request(url, {
        method: http.RequestMethod.POST,
        header: headers,
        extraData: body,
        connectTimeout: DirectoryClient.TIMEOUT_MS,
        readTimeout: DirectoryClient.TIMEOUT_MS,
        expectDataType: http.HttpDataType.STRING
      });
      const status = res.responseCode;
      const text = typeof res.result === 'string' ? res.result as string : '';
      LrcLog.i('dir: ' + action + ' status=' + status + ' resultType=' + typeof res.result +
        ' textLen=' + text.length + ' head=[' + text.substring(0, Math.min(60, text.length)) + ']');
      if (status === 200) {
        return text;
      }
      if (status === 401) {
        throw new DirectoryException(DirectoryErrorKind.UNAUTHORIZED, '账号或密码错误，或本机登录已失效');
      }
      if (status === 400 || status === 403 || status === 404 || status === 409 || status === 410) {
        const trimmed = text.trim();
        throw new DirectoryException(DirectoryErrorKind.REJECTED,
          trimmed.length > 0 ? trimmed : '请求被拒绝（HTTP ' + status + '）');
      }
      if (status === 429) {
        throw new DirectoryException(DirectoryErrorKind.UNAVAILABLE, '请求过于频繁（HTTP 429），请稍后再试');
      }
      throw new DirectoryException(DirectoryErrorKind.UNAVAILABLE, '暂时无法连接账号服务（HTTP ' + status + '）');
    } catch (e) {
      if (e instanceof DirectoryException) {
        throw e as DirectoryException;
      }
      const err = e as BusinessError;
      LrcLog.e('dir: ' + action + ' 请求异常 code=' + err.code + ' msg=' + err.message +
        ' stack=' + ((err as Error).stack ?? ''));
      throw new DirectoryException(DirectoryErrorKind.UNAVAILABLE, '暂时无法连接账号服务：' + err.message);
    } finally {
      req.destroy();
    }
  }

  // ------------------------------------------------------------------
  // 编解码工具
  // ------------------------------------------------------------------

  private static trimEnd(value: string): string {
    let end = value.length;
    while (end > 0) {
      const c = value.charCodeAt(end - 1);
      if (c === 10 || c === 13) {
        end -= 1;
      } else {
        break;
      }
    }
    return value.substring(0, end);
  }

  /** 逐字节对齐 Rust 的 escape()：仅保留 ASCII 字母数字和 -_.~ ，其余 %XX 大写。 */
  static escape(value: string): string {
    // 注意：不能用 util.TextEncoder.encodeInto —— 真机（API 26）上对空字符串会返回
    // undefined，heartbeat 的 tcp/tunnel/active_* 字段恰好是空串，整条心跳就崩了
    // （表现为设备一直 offline、控制端列表永远为空）。用项目自带纯 UTF-8 实现更稳。
    const bytes = Utf8.encode(value);
    const hex = '0123456789ABCDEF';
    let out = '';
    for (let i = 0; i < bytes.length; i++) {
      const c = bytes[i];
      const keep = (c >= 0x30 && c <= 0x39) || (c >= 0x41 && c <= 0x5a) || (c >= 0x61 && c <= 0x7a) ||
        c === 0x2d || c === 0x5f || c === 0x2e || c === 0x7e;
      if (keep) {
        out += String.fromCharCode(c);
      } else {
        out += '%' + hex.charAt((c >> 4) & 0xf) + hex.charAt(c & 0xf);
      }
    }
    return out;
  }

  static unescape(value: string): string {
    const bytes: number[] = [];
    let i = 0;
    while (i < value.length) {
      const ch = value.charCodeAt(i);
      if (ch === 37) {
        if (i + 2 >= value.length) {
          throw new DirectoryException(DirectoryErrorKind.UNAVAILABLE, '非法百分号编码');
        }
        const hi = DirectoryClient.hexDigit(value.charCodeAt(i + 1));
        const lo = DirectoryClient.hexDigit(value.charCodeAt(i + 2));
        bytes.push(((hi << 4) | lo) & 0xff);
        i += 3;
      } else {
        bytes.push(ch & 0xff);
        i += 1;
      }
    }
    const raw = new Uint8Array(bytes.length);
    for (let k = 0; k < bytes.length; k++) {
      raw[k] = bytes[k];
    }
    try {
      return Utf8.decode(raw);
    } catch (e) {
      throw new DirectoryException(DirectoryErrorKind.UNAVAILABLE, '非法 UTF-8：' + (e as Error).message);
    }
  }

  private static hexDigit(c: number): number {
    if (c >= 48 && c <= 57) {
      return c - 48;
    }
    if (c >= 97 && c <= 102) {
      return c - 97 + 10;
    }
    if (c >= 65 && c <= 70) {
      return c - 65 + 10;
    }
    throw new DirectoryException(DirectoryErrorKind.UNAVAILABLE, '非法百分号编码');
  }

  static row(line: string): string[] {
    const parts = line.split('\t');
    const out: string[] = [];
    for (const p of parts) {
      out.push(DirectoryClient.unescape(p));
    }
    return out;
  }

  static decodeSnapshot(value: string): DirectorySnapshot {
    const snap = new DirectorySnapshot();
    const lines = value.split('\n').filter((line: string) => line.length > 0);
    if (lines.length === 0) {
      throw new DirectoryException(DirectoryErrorKind.UNAVAILABLE, '空快照');
    }
    const head = DirectoryClient.row(lines[0]);
    if (head.length !== 2 || head[0] !== 'snapshot') {
      throw new DirectoryException(DirectoryErrorKind.UNAVAILABLE, '快照首行非法');
    }
    snap.updatedAt = DirectoryClient.numberLong(head[1]);
    for (let i = 1; i < lines.length; i++) {
      const f = DirectoryClient.row(lines[i]);
      if (f.length !== 6) {
        throw new DirectoryException(DirectoryErrorKind.UNAVAILABLE, '快照行字段数量不符: ' + f.length);
      }
      if (f[0] === 'device') {
        snap.devices.push(new Device(f[1], f[2], DeviceStatus.parse(f[3]),
          DirectoryClient.numberLong(f[4]), DirectoryClient.numberU32(f[5])));
      } else if (f[0] === 'session') {
        snap.sessions.push(new DirectorySession(f[1], f[2], f[3], f[4], f[5]));
      } else {
        throw new DirectoryException(DirectoryErrorKind.UNAVAILABLE, '未知快照行类型: ' + f[0]);
      }
    }
    return snap;
  }

  static decodeGrant(value: string): ConnectionGrant {
    const f = DirectoryClient.row(DirectoryClient.trimEnd(value));
    if (f.length !== 10) {
      throw new DirectoryException(DirectoryErrorKind.UNAVAILABLE, '授权字段数量不符: ' + f.length);
    }
    const grant = new ConnectionGrant();
    grant.id = f[0];
    grant.secret = f[1];
    grant.controllerId = f[2];
    grant.targetId = f[3];
    grant.targetName = f[4];
    grant.signal = f[5];
    grant.room = DirectoryClient.numberU32(f[6]);
    grant.tcp = f[7];
    grant.tunnel = f[8];
    const ttl = Number.parseInt(f[9], 10);
    grant.ttlSecs = Number.isNaN(ttl) ? 0 : ttl;
    return grant;
  }

  private static numberLong(value: string): number {
    const v = Number.parseInt(value, 10);
    if (Number.isNaN(v)) {
      throw new DirectoryException(DirectoryErrorKind.UNAVAILABLE, '非法数字: ' + value);
    }
    return v;
  }

  /** 32 位无符号整数（房间号）：0..4294967295。 */
  private static numberU32(value: string): number {
    const v = Number.parseInt(value, 10);
    if (Number.isNaN(v) || v < 0 || v > 0xffffffff) {
      throw new DirectoryException(DirectoryErrorKind.UNAVAILABLE, '房间号越界: ' + value);
    }
    return v;
  }

  /** 服务端要求 device_id 为 16 位十六进制。 */
  static validDeviceId(value: string): boolean {
    if (value.length !== 16) {
      return false;
    }
    for (let i = 0; i < value.length; i++) {
      const c = value.charCodeAt(i);
      const ok = (c >= 48 && c <= 57) || (c >= 97 && c <= 102) || (c >= 65 && c <= 70);
      if (!ok) {
        return false;
      }
    }
    return true;
  }
}
