/**
 * 建链策略，对齐 Y:\pico-desktop 的 PathSelector.kt：
 * 信令交换地址 → 双向 0xFF 打洞 → 成功走 direct_udp；失败自动降级 relay_udp。
 */
import { socket } from '@kit.NetworkKit';
import { Established, RelayClient, RelayException } from './RelayClient';
import { LinkException, NetAddr, Path, UdpLink } from './UdpLink';
import { LrcLog } from './LrcLog';

export class Endpoint {
  /** 信令地址 "ip:port"（用于房间登记、地址交换和打洞）。 */
  signal: string;
  room: number;

  constructor(signal: string, room: number) {
    this.signal = signal;
    this.room = room;
  }

  signalAddress(): NetAddr | null {
    return NetAddr.parse(this.signal);
  }

  toString(): string {
    return 'signal=' + this.signal + ' room=' + this.room;
  }
}

export class PathSelector {
  private endpoint: Endpoint;

  constructor(endpoint: Endpoint) {
    this.endpoint = endpoint;
  }

  /** 建立一条尚未握手的链路（直连或 relay 转发）。 */
  async connect(progress: (text: string) => void): Promise<UdpLink> {
    const signal = this.endpoint.signalAddress();
    if (signal === null) {
      throw new LinkException('信令地址无效：' + this.endpoint.signal);
    }
    progress('P2P 打洞连接 ' + signal.key() + ' …');
    LrcLog.i('PathSelector: signal=' + signal.key() + ' room=' + this.endpoint.room);
    let established: Established | null = null;
    try {
      established = await RelayClient.connectOrRelay(signal, this.endpoint.room, PathSelector.PUNCH_MS);
    } catch (e) {
      const err = e as RelayException;
      LrcLog.e('PathSelector: 建链失败 kind=' + err.kind + ' msg=' + err.message);
      throw new LinkException('P2P 打洞失败：' + err.message);
    }
    LrcLog.i('PathSelector: established viaRelay=' + established.viaRelay + ' peer=' + established.peer.key());
    const relay = established.viaRelay ? signal : null;
    const link = new UdpLink(established.udp, established.peer, relay);
    if (established.viaRelay) {
      progress('打洞失败，已改走 relay 转发');
    } else {
      progress('已建立 ' + link.path);
    }
    return link;
  }

  /** 双向 0xFF 探测预算；与被控端 lrc-host 的 PUNCH_TIMEOUT（2 秒）一致。 */
  static readonly PUNCH_MS: number = 2000;
}
