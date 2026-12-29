import assert from "node:assert/strict";
import { test } from "node:test";
import { createDesktopState, createFrameRecovery } from "../web/session.js";

test("没有首帧时最多自动补两次，超时后不再循环发送", () => {
  const recovery = createFrameRecovery();
  const sent = [];
  const tick = ms => recovery.tick(ms, () => Boolean(sent.push(ms)));
  recovery.expect(0, 2500);
  tick(2499);
  tick(2500);
  tick(6499);
  tick(6500);
  assert.equal(tick(10500), "timeout");
  tick(50000);
  assert.deepEqual(sent, [2500, 6500]);
});

test("收到新帧立即取消检查，静态桌面和切换设备后不自动重发", () => {
  const recovery = createDesktopState().recovery;
  recovery.expect(0, 2500);
  recovery.received();
  recovery.tick(3000, assert.fail);
  recovery.expect(4000);
  recovery.received();
  recovery.tick(10000, assert.fail);
  recovery.expect(11000);
  createDesktopState().recovery.tick(20000, assert.fail);
});

test("持续操作不推迟恢复，冷却期内的新操作会在限速结束后检查", () => {
  const recovery = createFrameRecovery();
  const sent = [];
  const tick = ms => recovery.tick(ms, () => Boolean(sent.push(ms)));
  recovery.expect(0);
  recovery.expect(1000);
  tick(1499);
  tick(1500);
  recovery.expect(1600);
  recovery.received();
  recovery.expect(1800);
  tick(3300);
  tick(6500);
  recovery.received();
  tick(12000);
  assert.deepEqual(sent, [1500, 6500]);
});

test("发送受限时不计入成功请求，手动刷新和自动恢复共用等待时间", () => {
  const recovery = createFrameRecovery();
  recovery.expect(0);
  recovery.tick(1500, () => false);
  recovery.requested(1700);
  recovery.tick(5500, assert.fail);
  recovery.tick(5700, () => true);
  assert.equal(recovery.tick(9700, assert.fail), "timeout");
});
