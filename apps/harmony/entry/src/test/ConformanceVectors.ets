/**
 * 由 scripts/gen-vectors-ets.mjs 从 spec/vectors/*.json 生成，请勿手改。
 *
 * 三端共用同一组 conformance 向量：Rust = crates/lrc-conformance，
 * PICO = app/src/test/.../ConformanceVectorsTest.kt，Harmony = 本文件 + Conformance.test.ets。
 * 改协议流程：改 spec/vectors -> 重新生成 -> 三端实现对齐。
 */

export class CapsVector {
  name: string; message: string; direction: string; hex: string;
  features: number; maxFps: number; maxBlockSize: number; codecMask: number; audioMask: number;
  constructor(name: string, message: string, direction: string, hex: string, features: number, maxFps: number, maxBlockSize: number, codecMask: number, audioMask: number) {
    this.name = name; this.message = message; this.direction = direction; this.hex = hex;
    this.features = features; this.maxFps = maxFps; this.maxBlockSize = maxBlockSize;
    this.codecMask = codecMask; this.audioMask = audioMask;
  }
}

export class WindowEntry {
  id: number; x: number; y: number; w: number; h: number; flags: number; title: string;
  constructor(id: number, x: number, y: number, w: number, h: number, flags: number, title: string) {
    this.id = id; this.x = x; this.y = y; this.w = w; this.h = h; this.flags = flags; this.title = title;
  }
}

export class WindowListVector {
  name: string; hex: string; count: number; windows: WindowEntry[];
  constructor(name: string, hex: string, count: number, windows: WindowEntry[]) {
    this.name = name; this.hex = hex; this.count = count; this.windows = windows;
  }
}

export class CaptureRectVector {
  name: string; hex: string; originX: number; originY: number; width: number; height: number; reason: number;
  constructor(name: string, hex: string, originX: number, originY: number, width: number, height: number, reason: number) {
    this.name = name; this.hex = hex; this.originX = originX; this.originY = originY;
    this.width = width; this.height = height; this.reason = reason;
  }
}

export class HmacVector {
  name: string; mode: string; password: string; secret: string; role: string; route: string;
  clientId: string; nonceC: string; nonceS: string; width: number; height: number; mac: string;
  constructor(name: string, mode: string, password: string, secret: string, role: string, route: string,
              clientId: string, nonceC: string, nonceS: string, width: number, height: number, mac: string) {
    this.name = name; this.mode = mode; this.password = password; this.secret = secret;
    this.role = role; this.route = route; this.clientId = clientId; this.nonceC = nonceC;
    this.nonceS = nonceS; this.width = width; this.height = height; this.mac = mac;
  }
}

export class InvalidVector {
  name: string; hex: string;
  constructor(name: string, hex: string) {
    this.name = name; this.hex = hex;
  }
}

export const CAPS_VECTORS: CapsVector[] = [
  new CapsVector("client_caps-basic", "client_caps", "C2H", "080d010000780080000b01", 269, 120, 128, 11, 1),
  new CapsVector("host_caps-blocks-only", "host_caps", "H2C", "09620000001e0040000700", 98, 30, 64, 7, 0),
  new CapsVector("host_caps-view-only", "host_caps", "H2C", "09030200001e0040000700", 515, 30, 64, 7, 0),
  new CapsVector("client_caps-empty", "client_caps", "C2H", "0800000000000000000000", 0, 0, 0, 0, 0),
  new CapsVector("client_caps-unknown-bits", "client_caps", "C2H", "08010000803c0040001f01", 2147483649, 60, 64, 31, 1),
];

export const TEXT_COMMIT_VECTORS: string[] = [
  "2101000000020000800107000000e4b8adf09f9982",
  "21ffffffff000000000014000000e7acace4b880e8a18c0a09e7acace4ba8ce8a18c",
];

export const TEXT_RESULT_VECTORS: string[] = [
  "220100000000",
  "220200000001",
  "22ffffffff04",
];

export const WINDOW_KEY_VECTORS: string[] = [
  "2302000000020000801c0000",
  "2303000000020000801e0002",
  "2304000000020000804b0001",
  "23ffffffff020000804b0003",
];

export const WINDOW_LIST_VECTORS: WindowListVector[] = [
  new WindowListVector("window_list-empty", "3300", 0, []),
  new WindowListVector("window_list-one", "33010500000080f8ffff000000002003000058020000011700e8aeb0e4ba8be69cac20e2809420e697a0e6a087e9a298", 1, [new WindowEntry(5, -1920, 0, 800, 600, 1, "记事本 — 无标题")]),
  new WindowListVector("window_list-three", "33030100000000000000000000008007000038040000042400e585a8e5b18fe6b58fe8a788e599a820f09f9a80202d20476f6f676c65204368726f6d6502000000640000003200000080020000e00100000a7800e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa97e7aa9703000000c80000009cffffff1800000018000000000000", 3, [new WindowEntry(1, 0, 0, 1920, 1080, 4, "全屏浏览器 🚀 - Google Chrome"), new WindowEntry(2, 100, 50, 640, 480, 10, "窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗窗"), new WindowEntry(3, 200, -100, 24, 24, 0, "")]),
];

export const CAPTURE_RECT_VECTORS: CaptureRectVector[] = [
  new CaptureRectVector("capture_rect-switch", "3580f8ffff38ffffff200300005802000000", -1920, -200, 800, 600, 0),
  new CaptureRectVector("capture_rect-move", "35640000003200000080020000e001000001", 100, 50, 640, 480, 1),
  new CaptureRectVector("capture_rect-resize", "35640000003200000000050000d002000002", 100, 50, 1280, 720, 2),
  new CaptureRectVector("capture_rect-desktop", "350000000000000000800700003804000003", 0, 0, 1920, 1080, 3),
  new CaptureRectVector("capture_rect-max-viewport", "350000000000000000004000000040000004", 0, 0, 16384, 16384, 4),
];

export const HMAC_VECTORS: HmacVector[] = [
  new HmacVector("auth-password-hmac", "password", "correct horse battery staple", "", "", "", "", "22222222222222222222222222222222", "33333333333333333333333333333333", 0, 0, "6b44e00e819e7fe601771174be167858518c1ae1fddb9fe8de85616d333ee837"),
  new HmacVector("account-host-proof", "account", "", "abababababababababababababababababababababababababababababababab", "host", "direct_udp", "11111111111111111111111111111111", "22222222222222222222222222222222", "33333333333333333333333333333333", 1920, 1080, "e88518b23ae9c99d9e860a438bc2866bb641f8700a2f7c6bd6958c8df85a4174"),
  new HmacVector("account-controller-proof", "account", "", "abababababababababababababababababababababababababababababababab", "controller", "direct_udp", "11111111111111111111111111111111", "22222222222222222222222222222222", "33333333333333333333333333333333", 1920, 1080, "9b0db9f8ff58c03f1466b93030aab2f384813775daf861876bf0a70955bc71fd"),
  new HmacVector("account-host-proof-tunnel", "account", "", "abababababababababababababababababababababababababababababababab", "host", "ssh_tunnel", "11111111111111111111111111111111", "22222222222222222222222222222222", "33333333333333333333333333333333", 1920, 1080, "ba5b344b6083b8bda9783a379f6b5af3eb0f36410a200f7f8bf4439fe771ef64"),
];

export const INVALID_VECTORS: InvalidVector[] = [
  new InvalidVector("invalid-unknown-type", "7f"),
  new InvalidVector("invalid-empty", ""),
  new InvalidVector("invalid-window-list-title-utf8", "3301 01000000 00000000 00000000 40000000 40000000 00 0200 fffe"),
  new InvalidVector("invalid-caps-truncated", "080d01000078008000"),
];
