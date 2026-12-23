#!/usr/bin/env node
// 从 spec/vectors/*.json 生成 Harmony（ArkTS）本地单测用的向量常量。
//
// 为什么生成而不是让 ArkTS 单测直接读 JSON：Harmony 本地单测跑在 hvigor 的受限
// 运行时里，没有 fs/文件读取能力；生成一份类型化的 .ets 可以做到「同一份事实来源」，
// CI 里跑本脚本 + git diff --exit-code 保证生成文件与 spec/vectors 同步。
//
// 用法：node scripts/gen-vectors-ets.mjs
// 输出：apps/harmony/entry/src/test/ConformanceVectors.ets

import { readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = dirname(dirname(fileURLToPath(import.meta.url)));
const vectorsDir = join(root, 'spec', 'vectors');
const outFile = join(root, 'apps', 'harmony', 'entry', 'src', 'test', 'ConformanceVectors.ets');

const read = (name) => JSON.parse(readFileSync(join(vectorsDir, name), 'utf8'));
const caps = read('caps.json');
const text = read('text.json');
const windowVectors = read('window.json');
const hmac = read('hmac.json');
const invalid = read('invalid.json');

const q = (s) => JSON.stringify(s);

const lines = [];
lines.push('/**');
lines.push(' * 由 scripts/gen-vectors-ets.mjs 从 spec/vectors/*.json 生成，请勿手改。');
lines.push(' *');
lines.push(' * 三端共用同一组 conformance 向量：Rust = crates/lrc-conformance，');
lines.push(' * PICO = app/src/test/.../ConformanceVectorsTest.kt，Harmony = 本文件 + Conformance.test.ets。');
lines.push(' * 改协议流程：改 spec/vectors -> 重新生成 -> 三端实现对齐。');
lines.push(' */');
lines.push('');
lines.push('export class CapsVector {');
lines.push('  name: string; message: string; direction: string; hex: string;');
lines.push('  features: number; maxFps: number; maxBlockSize: number; codecMask: number; audioMask: number;');
lines.push('  constructor(name: string, message: string, direction: string, hex: string, features: number, maxFps: number, maxBlockSize: number, codecMask: number, audioMask: number) {');
lines.push('    this.name = name; this.message = message; this.direction = direction; this.hex = hex;');
lines.push('    this.features = features; this.maxFps = maxFps; this.maxBlockSize = maxBlockSize;');
lines.push('    this.codecMask = codecMask; this.audioMask = audioMask;');
lines.push('  }');
lines.push('}');
lines.push('');
lines.push('export class WindowEntry {');
lines.push('  id: number; x: number; y: number; w: number; h: number; flags: number; title: string;');
lines.push('  constructor(id: number, x: number, y: number, w: number, h: number, flags: number, title: string) {');
lines.push('    this.id = id; this.x = x; this.y = y; this.w = w; this.h = h; this.flags = flags; this.title = title;');
lines.push('  }');
lines.push('}');
lines.push('');
lines.push('export class WindowListVector {');
lines.push('  name: string; hex: string; count: number; windows: WindowEntry[];');
lines.push('  constructor(name: string, hex: string, count: number, windows: WindowEntry[]) {');
lines.push('    this.name = name; this.hex = hex; this.count = count; this.windows = windows;');
lines.push('  }');
lines.push('}');
lines.push('');
lines.push('export class CaptureRectVector {');
lines.push('  name: string; hex: string; originX: number; originY: number; width: number; height: number; reason: number;');
lines.push('  constructor(name: string, hex: string, originX: number, originY: number, width: number, height: number, reason: number) {');
lines.push('    this.name = name; this.hex = hex; this.originX = originX; this.originY = originY;');
lines.push('    this.width = width; this.height = height; this.reason = reason;');
lines.push('  }');
lines.push('}');
lines.push('');
lines.push('export class HmacVector {');
lines.push('  name: string; mode: string; password: string; secret: string; role: string; route: string;');
lines.push('  clientId: string; nonceC: string; nonceS: string; width: number; height: number; mac: string;');
lines.push('  constructor(name: string, mode: string, password: string, secret: string, role: string, route: string,');
lines.push('              clientId: string, nonceC: string, nonceS: string, width: number, height: number, mac: string) {');
lines.push('    this.name = name; this.mode = mode; this.password = password; this.secret = secret;');
lines.push('    this.role = role; this.route = route; this.clientId = clientId; this.nonceC = nonceC;');
lines.push('    this.nonceS = nonceS; this.width = width; this.height = height; this.mac = mac;');
lines.push('  }');
lines.push('}');
lines.push('');
lines.push('export class InvalidVector {');
lines.push('  name: string; hex: string;');
lines.push('  constructor(name: string, hex: string) {');
lines.push('    this.name = name; this.hex = hex;');
lines.push('  }');
lines.push('}');
lines.push('');

lines.push('export const CAPS_VECTORS: CapsVector[] = [');
for (const v of caps) {
  const f = v.fields;
  lines.push('  new CapsVector(' +
    [q(v.name), q(v.message), q(v.direction ?? ''), q(v.hex), f.features, f.max_fps, f.max_block_size, f.codec_mask, f.audio_mask]
      .join(', ') + '),');
}
lines.push('];');
lines.push('');

// 窗口按键、整段文字和共用回执。
for (const [message, direction] of [['text_commit', 'C2H'], ['text_result', 'H2C'], ['window_key', 'C2H']]) {
  lines.push('export const ' + message.toUpperCase() + '_VECTORS: string[] = [');
  const vectors = message === 'window_key' ? read('window-key.json') : text;
  for (const v of vectors.filter((x) => x.message === message && x.direction === direction)) {
    lines.push('  ' + q(v.hex) + ',');
  }
  lines.push('];');
  lines.push('');
}

lines.push('export const WINDOW_LIST_VECTORS: WindowListVector[] = [');
for (const v of windowVectors.filter((x) => x.message === 'window_list')) {
  const ws = v.fields.windows.map(
    (w) => 'new WindowEntry(' + [w.id, w.x, w.y, w.w, w.h, w.flags, q(w.title)].join(', ') + ')',
  );
  lines.push('  new WindowListVector(' + [q(v.name), q(v.hex), v.fields.count, '[' + ws.join(', ') + ']'].join(', ') + '),');
}
lines.push('];');
lines.push('');

lines.push('export const CAPTURE_RECT_VECTORS: CaptureRectVector[] = [');
for (const v of windowVectors.filter((x) => x.message === 'capture_rect')) {
  const f = v.fields;
  lines.push('  new CaptureRectVector(' +
    [q(v.name), q(v.hex), f.origin_x, f.origin_y, f.width, f.height, f.reason].join(', ') + '),');
}
lines.push('];');
lines.push('');

lines.push('export const HMAC_VECTORS: HmacVector[] = [');
for (const v of hmac) {
  lines.push('  new HmacVector(' +
    [
      q(v.name),
      q(v.mode),
      q(v.password ?? ''),
      q(v.secret ?? ''),
      q(v.role ?? ''),
      q(v.route ?? ''),
      q(v.client_id ?? ''),
      q(v.nonce_c),
      q(v.nonce_s),
      v.width ?? 0,
      v.height ?? 0,
      q(v.mac),
    ].join(', ') + '),');
}
lines.push('];');
lines.push('');

lines.push('export const INVALID_VECTORS: InvalidVector[] = [');
for (const v of invalid) {
  lines.push('  new InvalidVector(' + [q(v.name), q(v.hex)].join(', ') + '),');
}
lines.push('];');
lines.push('');

writeFileSync(outFile, lines.join('\n'), 'utf8');
console.log('WROTE ' + outFile);
