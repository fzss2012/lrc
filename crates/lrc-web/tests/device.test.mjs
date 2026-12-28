import assert from "node:assert/strict";
import { test } from "node:test";
import { classifyDevice } from "../web/device.js";

test("头显标识优先于桌面、手机、平板及模拟鼠标", () => {
  for (const userAgent of [
    "Mozilla/5.0 (X11; Linux x86_64) Chrome/133.0 PICO Browser",
    "Mozilla/5.0 (Linux; Android 12; PicoNeo3) Mobile Safari/537.36",
    "Mozilla/5.0 (X11; Linux x86_64; Quest 3) OculusBrowser/35.0",
    "Mozilla/5.0 (Linux; Android 12; Quest2) Mobile",
    "Mozilla/5.0 (Android 12; Tablet) Wolvic/1.8",
    "Mozilla/5.0 (Android XR) Chrome/140.0",
  ]) {
    assert.equal(classifyDevice({ userAgent, coarse: false, formFactors: ["Desktop"] }), "mr", userAgent);
  }
  assert.equal(classifyDevice({ mobile: true, formFactors: ["Mobile", "XR"] }), "mr");
});

test("iPadOS 桌面模式与 Mac、iPhone 分开识别", () => {
  const mac = { userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)", platform: "MacIntel" };
  assert.equal(classifyDevice({ ...mac, maxTouchPoints: 5, coarse: false }), "tablet");
  assert.equal(classifyDevice({ ...mac, maxTouchPoints: 0 }), "desktop");
  assert.equal(classifyDevice({ userAgent: "Mozilla/5.0 (iPad; CPU OS 17) Mobile/15E148" }), "tablet");
  assert.equal(classifyDevice({ userAgent: "Mozilla/5.0 (iPhone; CPU iPhone OS 17) Mobile/15E148" }), "phone");
  assert.equal(classifyDevice({ userAgent: "iPhone XR Mobile" }), "phone");
});

test("Android 手机、平板和客户端提示", () => {
  const android = "Mozilla/5.0 (Linux; Android 10; K) Chrome/136.0";
  assert.equal(classifyDevice({ userAgent: android + " Mobile Safari/537.36" }), "phone");
  assert.equal(classifyDevice({ userAgent: android + " Safari/537.36" }), "tablet");
  assert.equal(classifyDevice({ userAgent: android, screenWidth: 890, screenHeight: 412 }), "phone");
  assert.equal(classifyDevice({ platform: "Android", mobile: true }), "phone");
  assert.equal(classifyDevice({ mobile: true, formFactors: ["Tablet"] }), "tablet");
  assert.equal(classifyDevice({ userAgent: "Android; Tablet; Mobile" }), "tablet");
});

test("窄窗口和触屏电脑保留桌面输入", () => {
  const small = { screenWidth: 360, screenHeight: 600 };
  assert.equal(classifyDevice({ ...small, userAgent: "X11; Linux x86_64" }), "desktop");
  const touch = { ...small, coarse: true, maxTouchPoints: 10 };
  assert.equal(classifyDevice({ ...touch, platform: "Win32" }), "desktop");
  assert.equal(classifyDevice({ ...touch, userAgent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" }), "desktop");
  assert.equal(classifyDevice({ ...touch, formFactors: ["Desktop"] }), "desktop");
});

test("缺少 UA 时需要触摸证据，屏幕旋转不改变类别", () => {
  assert.equal(classifyDevice(), "desktop");
  assert.equal(classifyDevice({ screenWidth: 390, screenHeight: 844 }), "desktop");
  const touch = { maxTouchPoints: 5, coarse: true };
  assert.equal(classifyDevice({ ...touch, screenWidth: 0, screenHeight: 0 }), "desktop");
  for (const [width, height, expected] of [[390, 844, "phone"], [600, 960, "tablet"], [820, 1180, "tablet"]]) {
    assert.equal(classifyDevice({ ...touch, screenWidth: width, screenHeight: height }), expected);
    assert.equal(classifyDevice({ ...touch, screenWidth: height, screenHeight: width }), expected);
  }
});
