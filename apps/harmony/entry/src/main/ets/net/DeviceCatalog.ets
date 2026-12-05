/**
 * 设备列表的展示规则，逐函数对齐 D:\lrc\crates\lrc-panel\src\devices.rs
 * 与 Y:\pico-desktop 的 DeviceCatalog.kt。
 *
 * 这些文案是 Windows 面板的产品口径，各端必须一致，否则两端看到的状态对不上。
 */
import { Device, DeviceStatus } from './DirectoryClient';

export class DeviceCatalog {
  /**
   * 同名设备加稳定短后缀：后缀取设备 ID 的**尾部**，长度取「与其他同名设备的最长公共后缀 + 1」，
   * 且不少于 6 位。这样 ID 尾部不同的两台同名设备一定显示得开。
   */
  static displayName(id: string, name: string, devices: Device[]): string {
    const others = devices.filter((d: Device) => d.name === name && d.id !== id);
    if (others.length === 0) {
      return name;
    }
    const reversed = DeviceCatalog.reverse(id);
    let common = 0;
    for (const other of others) {
      const o = DeviceCatalog.reverse(other.id);
      let n = 0;
      while (n < Math.min(o.length, reversed.length) && o.charCodeAt(n) === reversed.charCodeAt(n)) {
        n += 1;
      }
      if (n > common) {
        common = n;
      }
    }
    const take = Math.max(common + 1, 6);
    return name + ' · ' + DeviceCatalog.reverse(reversed.substring(0, take));
  }

  private static reverse(value: string): string {
    let out = '';
    for (let i = value.length - 1; i >= 0; i--) {
      out += value.charAt(i);
    }
    return out;
  }

  /** 首页一行：名称 + 状态。 */
  static row(device: Device, devices: Device[]): string {
    return DeviceCatalog.displayName(device.id, device.name, devices) + '    ' + DeviceCatalog.statusText(device);
  }

  static statusText(device: Device): string {
    if (device.status === DeviceStatus.AVAILABLE) {
      return '可连接';
    }
    if (device.status === DeviceStatus.PREPARING) {
      return '正在准备';
    }
    if (device.status === DeviceStatus.DISABLED) {
      return '被控已关闭';
    }
    if (device.status === DeviceStatus.BUSY) {
      return '使用中';
    }
    return '离线 · 最后在线 ' + DeviceCatalog.localTime(device.lastSeen);
  }

  /** 目录给的是 Unix 秒；0 表示从未在线。 */
  static localTime(unixSeconds: number): string {
    if (unixSeconds <= 0) {
      return '未知';
    }
    const d = new Date(unixSeconds * 1000);
    const pad = (v: number): string => (v < 10 ? '0' + v : '' + v);
    return d.getFullYear() + '-' + pad(d.getMonth() + 1) + '-' + pad(d.getDate()) + ' ' +
      pad(d.getHours()) + ':' + pad(d.getMinutes());
  }

  /** 传输路径的中文名，和 Windows 面板一致。 */
  static pathName(path: string): string {
    if (path === 'direct_udp') {
      return 'UDP 直连';
    }
    if (path === 'relay_udp') {
      return 'UDP 中继';
    }
    if (path === 'tcp' || path === 'direct_tcp') {
      return 'TCP 直连';
    }
    if (path === 'tunnel' || path === 'tunnel_tcp' || path === 'ssh' || path === 'ssh_tunnel') {
      return 'SSH 隧道';
    }
    return path;
  }
}
