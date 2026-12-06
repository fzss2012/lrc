/**
 * 账号会话的双向证词，逐函数对齐 D:\lrc\crates\lrc-transport\src\account.rs
 * 与 Y:\pico-desktop 的 SessionAuth.kt。
 *
 * 转录内容固定为：角色标签 || 编码后的 SESSION_HELLO || 编码后的 SERVER_HELLO，
 * 用目录下发的、仅用于本次会话的密钥做 HMAC-SHA256。
 */
import { cryptoFramework } from '@kit.CryptoArchitectureKit';
import { ProtocolException } from './Wire';
import { Utf8 } from './Utf8';

export class SessionAuth {
  static readonly ROLE_HOST: string = 'LRC/session/v1/host';
  static readonly ROLE_CONTROLLER: string = 'LRC/session/v1/controller';

  /** HMAC-SHA256(secret, role || sessionHello || serverHello)，同步实现。 */
  static proof(secret: string, role: string, sessionHello: Uint8Array, serverHello: Uint8Array): Uint8Array {
    const generator = cryptoFramework.createSymKeyGenerator('HMAC');
    const keyBlob: cryptoFramework.DataBlob = { data: SessionAuth.utf8(secret) };
    const symKey = generator.convertKeySync(keyBlob);
    const mac = cryptoFramework.createMac('SHA256');
    mac.initSync(symKey);
    mac.updateSync({ data: SessionAuth.utf8(role) });
    mac.updateSync({ data: sessionHello });
    mac.updateSync({ data: serverHello });
    const out = mac.doFinalSync();
    if (out === null || out.data === undefined) {
      throw new ProtocolException('HMAC 计算失败');
    }
    return new Uint8Array(out.data);
  }

  /** 被控端应当下发的证词。 */
  static hostProof(secret: string, sessionHello: Uint8Array, serverHello: Uint8Array): Uint8Array {
    return SessionAuth.proof(secret, SessionAuth.ROLE_HOST, sessionHello, serverHello);
  }

  /** 主控端应当回送的证词。 */
  static controllerProof(secret: string, sessionHello: Uint8Array, serverHello: Uint8Array): Uint8Array {
    return SessionAuth.proof(secret, SessionAuth.ROLE_CONTROLLER, sessionHello, serverHello);
  }

  static verifyHost(secret: string, sessionHello: Uint8Array, serverHello: Uint8Array, tag: Uint8Array): boolean {
    return SessionAuth.equal(SessionAuth.hostProof(secret, sessionHello, serverHello), tag);
  }

  /** 旧式密码握手用的裸 HMAC-SHA256（无角色前缀）：HMAC(password, nonceC || nonceS)。 */
  static hmacBytes(key: Uint8Array, data: Uint8Array): Uint8Array {
    const generator = cryptoFramework.createSymKeyGenerator('HMAC');
    const keyBlob: cryptoFramework.DataBlob = { data: key };
    const symKey = generator.convertKeySync(keyBlob);
    const mac = cryptoFramework.createMac('SHA256');
    mac.initSync(symKey);
    mac.updateSync({ data: data });
    const out = mac.doFinalSync();
    return new Uint8Array(out.data);
  }

  /** 定长比较（避免提前返回的时序差异）。 */
  static equal(a: Uint8Array, b: Uint8Array): boolean {
    if (a.length !== b.length) {
      return false;
    }
    let diff = 0;
    for (let i = 0; i < a.length; i++) {
      diff |= a[i] ^ b[i];
    }
    return diff === 0;
  }

  /** 目录下发的 32 位十六进制会话 ID → 16 字节 client_id。 */
  static parseId(text: string): Uint8Array | null {
    if (text.length !== 32) {
      return null;
    }
    const out = new Uint8Array(16);
    for (let i = 0; i < 16; i++) {
      const hi = SessionAuth.hex(text.charCodeAt(i * 2));
      const lo = SessionAuth.hex(text.charCodeAt(i * 2 + 1));
      if (hi < 0 || lo < 0) {
        return null;
      }
      out[i] = ((hi << 4) | lo) & 0xff;
    }
    return out;
  }

  /** 目录下发的会话密钥是 64 位十六进制。 */
  static validSecret(secret: string): boolean {
    if (secret.length !== 64) {
      return false;
    }
    for (let i = 0; i < secret.length; i++) {
      if (SessionAuth.hex(secret.charCodeAt(i)) < 0) {
        return false;
      }
    }
    return true;
  }

  /** 加密安全随机字节。 */
  static randomBytes(n: number): Uint8Array {
    const rnd = cryptoFramework.createRandom();
    return new Uint8Array(rnd.generateRandomSync(n).data);
  }

  static randomId16(): Uint8Array {
    return SessionAuth.randomBytes(16);
  }

  /** 32 位十六进制随机串（用作本机 device_id 的兜底）。 */
  static randomHexString(bytes: number): string {
    const raw = SessionAuth.randomBytes(bytes);
    const hex = '0123456789abcdef';
    let out = '';
    for (let i = 0; i < raw.length; i++) {
      out += hex.charAt(raw[i] >> 4) + hex.charAt(raw[i] & 0x0f);
    }
    return out;
  }

  // 统一走项目自带纯 UTF-8 实现：真机上 util.TextEncoder.encodeInto 对空字符串返回
  // undefined（心跳空字段曾因此崩溃），纯实现没有这个坑，也便于本地单测。
  static utf8(text: string): Uint8Array {
    return Utf8.encode(text);
  }

  static text(bytes: Uint8Array): string {
    return Utf8.decode(bytes);
  }

  private static hex(c: number): number {
    if (c >= 48 && c <= 57) {
      return c - 48;
    }
    if (c >= 97 && c <= 102) {
      return c - 97 + 10;
    }
    if (c >= 65 && c <= 70) {
      return c - 65 + 10;
    }
    return -1;
  }
}
