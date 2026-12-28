import assert from "node:assert/strict";
import { test } from "node:test";
import { createTouchInput } from "../web/touch.js";

const event = (pointerId, clientX = 50, clientY = 100) => ({ pointerId, clientX, clientY });
function setup(t, beginPinch) {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const events = [];
  const record = type => ({ clientX, clientY }, ...args) => events.push([type, clientX, clientY, ...args]);
  const input = createTouchInput({ move: record("move"), button: record("button"), wheel: record("wheel"), beginPinch });
  return { input, events };
}

function phone(t, active = false) {
  const frames = new Map();
  let id = 0;
  const { requestAnimationFrame, cancelAnimationFrame } = globalThis;
  globalThis.requestAnimationFrame = callback => { frames.set(++id, callback); return id; };
  globalThis.cancelAnimationFrame = handle => frames.delete(handle);
  t.after(() => {
    if (requestAnimationFrame) globalThis.requestAnimationFrame = requestAnimationFrame;
    else delete globalThis.requestAnimationFrame;
    if (cancelAnimationFrame) globalThis.cancelAnimationFrame = cancelAnimationFrame;
    else delete globalThis.cancelAnimationFrame;
  });
  const { input, events } = setup(t, origin => ({
    active,
    update: current => events.push(["view", origin, current]),
  }));
  function flush() {
    const pending = [...frames.values()];
    frames.clear();
    for (const callback of pending) callback();
  }
  return { input, events, frames, flush };
}

test("触摸抖动不触发拖动，轻点只点击落点一次，抬起后不产生长按", t => {
  const { input, events } = setup(t);
  input.down(event(7));
  input.move(event(7, 53, 102));
  t.mock.timers.tick(499);
  assert.deepEqual(events, []);
  input.up(event(7, 54, 104));
  input.cancel(event(7));
  t.mock.timers.tick(500);
  assert.deepEqual(events, [
    ["move", 50, 100], ["button", 50, 100, "left", true], ["button", 50, 100, "left", false],
  ]);
});

test("长按触发一次右键，之后移动和抬起不再拖动或点击", t => {
  const { input, events } = setup(t);
  input.down(event(1));
  t.mock.timers.tick(500);
  assert.deepEqual(events, [
    ["move", 50, 100], ["button", 50, 100, "right", true], ["button", 50, 100, "right", false],
  ]);
  input.move(event(1, 90));
  input.up(event(1, 90));
  assert.equal(events.length, 3);
});

test("拖动从落点按下，按抬起事件的最终坐标松开", t => {
  const { input, events } = setup(t);
  input.down(event(2));
  input.move(event(2, 58));
  t.mock.timers.tick(700);
  input.up(event(2, 80));
  assert.deepEqual(events, [
    ["move", 50, 100], ["button", 50, 100, "left", true], ["move", 58, 100],
    ["move", 80, 100], ["button", 80, 100, "left", false],
  ]);
});

test("双指按中心点位移滚动，保留不足一格的余量，抬起任一指后不误点", t => {
  const { input, events } = setup(t);
  input.down(event(1));
  input.down(event(2, 90));
  t.mock.timers.tick(600);
  for (const y of [90, 70, 60, 28]) {
    input.move(event(1, 50, y));
    input.move(event(2, 90, y));
  }
  input.move(event(1, 14, 28));
  input.move(event(2, 54, 28));
  input.up(event(1, 14, 28));
  input.move(event(2));
  input.up(event(2));
  assert.deepEqual(events, [
    ["wheel", 70, 100, 0, -1], ["wheel", 70, 100, 0, -1], ["wheel", 70, 100, 1, 0],
  ]);
});

test("第二指、取消、丢失捕获以及断开都会取消候选单击并释放拖动", t => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  for (const interrupt of [
    input => input.down(event(2)),
    input => input.cancel(event(1, 0, 0)),
    input => input.reset(),
  ]) {
    const events = [];
    const input = createTouchInput({
      move() {}, wheel() {}, button: (p, key, down) => events.push([p.clientX, p.clientY, key, down]),
    });
    input.down(event(1));
    interrupt(input);
    t.mock.timers.tick(600);
    input.up(event(1));
    input.reset();
    assert.deepEqual(events, []);
    input.down(event(1));
    input.move(event(1, 70));
    interrupt(input);
    input.cancel(event(1, 0, 0));
    input.reset();
    input.up(event(1));
    assert.deepEqual(events, [[50, 100, "left", true], [70, 100, "left", false]]);
  }
});

test("手机同帧双指沿连线平移时只滚动，确认滚动后拉开双指不会切换成缩放", t => {
  const { input, events, frames, flush } = phone(t);
  input.down(event(1, 80, 60));
  input.down(event(2, 80, 160));
  input.move(event(1, 80, 100)); // 第一指先到，瞬时间距从 100 变为 60。
  input.move(event(2, 80, 200));
  assert.equal(frames.size, 1);
  assert.deepEqual(events, []);
  flush();
  input.move(event(1, 80, 20));
  input.move(event(2, 80, 280));
  flush();
  input.move(event(1, 80, 60));
  input.move(event(2, 80, 320));
  input.up(event(2, 80, 320)); // 末帧尚未绘制，抬指时仍应结算一次。
  input.up(event(1, 80, 60));
  assert.equal(frames.size, 0);
  assert.deepEqual(events, [["wheel", 80, 110, 0, 1], ["wheel", 80, 110, 0, 1]]);
});

test("手机固定一指拉开放大，捏回起始间距后继续平移不误发滚轮或单击", t => {
  const { input, events, flush } = phone(t);
  const origin = { clientX: 80, clientY: 150, distance: 100 };
  input.down(event(1, 30, 150));
  input.down(event(2, 130, 150));
  for (const x of [210, 130]) {
    input.move(event(2, x, 150));
    flush();
  }
  input.move(event(1, 30, 190));
  input.move(event(2, 130, 190));
  flush();
  input.up(event(1, 30, 190));
  input.move(event(2, 200, 230));
  input.up(event(2, 200, 230));
  t.mock.timers.tick(600);
  assert.deepEqual(events, [
    ["view", origin, { clientX: 120, clientY: 150, distance: 180 }],
    ["view", origin, origin],
    ["view", origin, { ...origin, clientY: 190 }],
  ]);
});

test("已放大时重新落下双指可小幅平移，跨越滚轮阈值也只改变本地视图", t => {
  const { input, events, flush } = phone(t, true);
  const origin = { clientX: 70, clientY: 100, distance: 40 };
  input.down(event(1));
  input.down(event(2, 90));
  for (const y of [97, 28]) {
    input.move(event(2, 90, y));
    input.move(event(1, 50, y));
    flush();
  }
  input.up(event(1, 50, 28));
  input.up(event(2, 90, 28));
  assert.deepEqual(events, [
    ["view", origin, { ...origin, clientY: 97 }],
    ["view", origin, { ...origin, clientY: 28 }],
  ]);
});

test("留白和只读触点不能点击远端，但允许参与双指缩放", t => {
  const { input, events, flush } = phone(t);
  input.down(event(1), true);
  t.mock.timers.tick(600);
  input.up(event(1));
  assert.deepEqual(events, []);
  for (const [first, second] of [[true, false], [false, true], [true, true]]) {
    input.down(event(1), first);
    input.down(event(2, 90), second);
    input.move(event(2, 170));
    flush();
    input.up(event(2, 170));
    input.up(event(1));
    assert.deepEqual(events.splice(0), [[
      "view", { clientX: 70, clientY: 100, distance: 40 }, { clientX: 110, clientY: 100, distance: 120 },
    ]]);
  }
});

test("取消、第三指或重置会撤销待绘制的捏合帧和长按，不把残留触点变成点击", t => {
  const { input, events, frames, flush } = phone(t);
  for (const interrupt of [
    () => input.cancel(event(1, 0, 0)),
    () => input.down(event(3, 120)),
    () => input.reset(),
  ]) {
    input.down(event(1));
    input.down(event(2, 90));
    input.move(event(2, 160));
    assert.equal(frames.size, 1);
    interrupt();
    assert.equal(frames.size, 0);
    t.mock.timers.tick(600);
    input.up(event(3, 120));
    input.up(event(1));
    input.move(event(2, 180));
    input.up(event(2, 180));
    flush();
    assert.deepEqual(events, []);
  }
});
