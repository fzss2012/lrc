// Node 22.7+，在仓库根目录运行 node --test crates/lrc-web/tests/render.test.mjs
import assert from "node:assert/strict";
import { afterEach, beforeEach, test } from "node:test";
import { CODEC, FRAME_FLAG, FrameParser, MSG, frameMessage } from "../web/lrc.js";

// 通过实际 WebSocket 消息入口驱动画面，手动控制浏览器异步解码的完成顺序。
const draws = [], clears = [], pending = [], acks = [];
const noop = () => {};
const context = {
  fillRect: noop, putImageData: noop,
  clearRect: (...rect) => clears.push(rect),
  drawImage: (image, x, y) => draws.push([image.name, x, y]),
};
function element() {
  return { style: {}, dataset: {}, focus: noop, setAttribute: noop, addEventListener: noop, getContext: () => context };
}
globalThis.window = { addEventListener: noop };
globalThis.document = { addEventListener: noop, getElementById: element, createElement: element };
globalThis.location = new URL("http://localhost/");
globalThis.fetch = async () => ({ ok: false });
globalThis.requestAnimationFrame = noop;
globalThis.ImageData = class {};
globalThis.createImageBitmap = () => new Promise(resolve => pending.push(resolve));
let ws;
globalThis.WebSocket = class {
  static OPEN = 1;
  readyState = 1;
  constructor() { ws = this; }
  close() {}
  send(bytes) {
    if (bytes[4] === MSG.VIDEO_ACK) acks.push(new DataView(bytes.buffer).getBigUint64(9, true));
  }
};
await import("../web/app.js");

const u16 = n => [n & 255, (n >> 8) & 255];
const u32 = n => [...u16(n), ...u16(n >> 16)];
const auth = [MSG.AUTH_RESULT, 1, 0];
const pack = bytes => frameMessage(Uint8Array.from(bytes));
const receive = (...messages) => ws.onmessage({ data: Uint8Array.from(messages.flatMap(m => [...pack(m)])).buffer });
function video(seq, idx, flags = 0, codec = CODEC.JPEG) {
  const data = codec === CODEC.JPEG ? [0, ...u16(2), ...u16(2), 1] : Array(16).fill(0);
  return [MSG.VIDEO_FRAME, ...u32(seq), flags, ...u32(0), ...u16(2), ...u16(2), ...u16(1),
    ...u16(1), ...u32(idx), codec, ...u32(data.length), ...data];
}
async function finish(index, name) {
  let closed = false;
  pending[index]({ name, close() { closed = true; } });
  await Promise.resolve();
  assert.ok(closed, "无论是否绘制都要释放位图");
}
beforeEach(() => {
  draws.length = clears.length = pending.length = acks.length = 0;
  window.__lrcWeb.connect("test");
});
afterEach(() => window.__lrcWeb.disconnect());

test("新帧更新其他块时保留异步 JPEG，更新同一区域时只绘制最新块", async () => {
  receive(auth, video(1, 0, FRAME_FLAG.FULL), video(2, 1), video(3, 1));
  await finish(2, "new");
  await finish(1, "old");
  await finish(0, "base");
  assert.deepEqual(draws, [["new", 2, 0], ["base", 0, 0]]);
  receive(video(4, 0), video(5, 0, 0, CODEC.RAW));
  await finish(3, "replaced");
  assert.equal(draws.length, 2);
});

test("连续更新 300 次同一块只启动 8 个并发解码，等候期间只保留最新任务且 ACK 不丢", async () => {
  const queue = () => window.__lrcWeb.snapshot().jpegQueue;
  receive(auth);
  for (let i = 1; i <= 300; i++) receive(video(i, 0));
  assert.equal(acks.length, 300);
  assert.equal(pending.length, 8);
  assert.deepEqual(queue(), { active: 8, pending: 1 });
  await finish(0, "stale");
  assert.equal(pending.length, 9);
  assert.deepEqual(queue(), { active: 8, pending: 0 });
  await finish(8, "latest");
  for (let i = 1; i < 8; i++) await finish(i, "stale");
  assert.deepEqual(queue(), { active: 0, pending: 0 });
  assert.deepEqual(draws, [["latest", 0, 0]]);
});

test("RAW 覆盖、FULL 重绘和断开会清除对应的排队 JPEG", async () => {
  const waiting = () => window.__lrcWeb.snapshot().jpegQueue.pending;
  receive(auth);
  for (let i = 1; i <= 8; i++) receive(video(i, 0));
  receive(video(9, 0), video(9, 1));
  assert.equal(waiting(), 2);
  receive(video(10, 0, 0, CODEC.RAW));
  assert.equal(waiting(), 1);
  receive(video(11, 0, FRAME_FLAG.FULL, CODEC.RAW));
  assert.equal(waiting(), 0);
  receive(video(12, 1));
  assert.equal(waiting(), 1);
  window.__lrcWeb.disconnect();
  assert.equal(waiting(), 0);
  for (let i = 0; i < 8; i++) await finish(i, "old");
  assert.equal(pending.length, 8);
  assert.equal(draws.length, 0);
});

test("FULL 首片作废旧画面，同序号分片保留，断开后不再绘制", async () => {
  receive(auth, video(1, 0), video(2, 1, FRAME_FLAG.FULL));
  await finish(0, "old");
  receive(video(2, 0, 0, CODEC.RAW));
  await finish(1, "new");
  receive(video(3, 0));
  window.__lrcWeb.disconnect();
  await finish(2, "closed");
  assert.deepEqual(draws, [["new", 2, 0]]);
});

test("切换同尺寸视口后，先完成的旧 JPEG 不会影响新视口解码", async () => {
  receive(auth, video(1, 0), video(1, 1),
    [MSG.CAPTURE_RECT, ...u32(20), ...u32(10), ...u32(4), ...u32(2), 1]);
  await finish(0, "before");
  receive(video(2, 1));
  await finish(1, "obsolete");
  await finish(2, "current");
  assert.deepEqual(draws, [["current", 2, 0]]);
});

test("光标移动和隐藏只擦除旧热点矩形，重复位置不重画", () => {
  receive(auth, video(1, 0, FRAME_FLAG.FULL, CODEC.RAW));
  clears.length = 0;
  const pos = (x, y) => [MSG.CURSOR_POS, ...u16(x), ...u16(y), 1];
  receive([MSG.CURSOR_SHAPE, ...u16(2), ...u16(2), ...u16(1), ...u16(1), ...u32(16), ...Array(16).fill(255)],
    pos(0, 0), pos(0, 0), pos(3, 1), [MSG.CURSOR_SHAPE, ...Array(12).fill(0)]);
  assert.deepEqual(clears, [[-1, -1, 2, 2], [2, 0, 2, 2]]);
  assert.equal(window.__lrcWeb.snapshot().cursor.hasShape, false);
});

test("分片和粘包只按完成的 payload 计数，保留原始接收流量", () => {
  const samples = [];
  const parser = new FrameParser(() => samples.push(parser.payloadBytes));
  const bytes = Uint8Array.from([...pack(auth), ...pack([MSG.SESSION_ENDED])]);
  parser.feed(bytes.subarray(0, 2));
  parser.feed(bytes.subarray(2, 6));
  assert.equal(parser.totalBytes, 6);
  assert.equal(parser.payloadBytes, 0);
  parser.feed(bytes.subarray(6));
  assert.deepEqual(samples, [3, 4]);
  assert.equal(parser.totalBytes, bytes.length);
  parser.reset();
  assert.equal(parser.totalBytes, 0);
  assert.equal(parser.payloadBytes, 0);
});

test("大帧跨多个 WebRTC 分片，下一帧的长度头跨界仍可解析", () => {
  const payload = Uint8Array.from({ length: 2 ** 20 - 6 }, (_, i) => i % 251);
  const bytes = Buffer.concat([frameMessage(payload), pack(auth)]);
  const received = [];
  const parser = new FrameParser(frame => received.push(frame));
  for (let i = 0; i < bytes.length; i += 16384) parser.feed(bytes.subarray(i, i + 16384));
  assert.deepEqual(received, [payload, Uint8Array.from(auth)]);
  assert.equal(parser.payloadBytes, payload.length + auth.length);
  assert.throws(() => parser.feed(Uint8Array.from(u32(32 * 1024 * 1024 + 1))), /超长/);
});

test("ACK 从成功 AuthResult 开始逐条确认，重连后独立计数", () => {
  const first = video(1, 0), second = video(2, 1);
  const caps = [MSG.HOST_CAPS, ...Array(10).fill(0)];
  receive([MSG.SERVER_HELLO, ...u16(1), ...u32(4), ...u32(2), ...u16(0), ...Array(16).fill(0)],
    auth, caps, first, second);
  window.__lrcWeb.connect("test");
  receive(auth, first);
  const base = auth.length + caps.length + first.length;
  assert.deepEqual(acks, [BigInt(base), BigInt(base + second.length), BigInt(auth.length + first.length)]);
});
