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
  return { style: {}, dataset: {}, focus: noop, addEventListener: noop, getContext: () => context };
}
globalThis.window = { addEventListener: noop };
globalThis.document = { addEventListener: noop, getElementById: element, createElement: element };
globalThis.location = { protocol: "http:", host: "localhost" };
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
