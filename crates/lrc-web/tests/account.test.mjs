// Node 22.7+，运行 node --test crates/lrc-web/tests/*.test.mjs
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { test } from "node:test";
import { INPUT_KIND, MSG, frameMessage } from "../web/lrc.js";

const html = await readFile(new URL("../web/index.html", import.meta.url), "utf8");
const noop = () => {};
const store = new Map();
globalThis.localStorage = {
  getItem: key => store.get(key) ?? null,
  setItem: (key, value) => store.set(key, value),
  removeItem: key => store.delete(key),
};
const storageKey = "lrc-web-device-id";
const sockets = [], draws = [];
const frames = new Map();
let nextFrame = 0;
globalThis.requestAnimationFrame = cb => { frames.set(++nextFrame, cb); return nextFrame; };
globalThis.cancelAnimationFrame = id => frames.delete(id);

class Element {
  dataset = {};
  style = {};
  clientWidth = 640;
  clientHeight = 480;
  value = "";
  children = [];
  handlers = {};
  setAttribute(name, value) { this[name] = value; }
  addEventListener(type, callback) { this.handlers[type] = callback; }
  emit(type, event = {}) { return this.handlers[type]({ preventDefault: noop, ...event }); }
  append(...children) { this.children.push(...children); }
  appendChild(child) { this.append(child); }
  replaceChildren(...children) { this.children = children; }
  focusCount = 0;
  focus() { this.focusCount++; document.activeElement = this; }
  blur() { if (document.activeElement === this) document.activeElement = document.body; }
  getContext() { return { fillRect: noop, clearRect: noop, drawImage: image => draws.push(image) }; }
  getBoundingClientRect() { return { left: 0, top: 0, width: this.clientWidth, height: this.clientHeight }; }
}

globalThis.WebSocket = class {
  static OPEN = 1;
  readyState = 0;
  sent = [];
  constructor(url) { this.url = url; sockets.push(this); }
  open() { this.readyState = 1; this.onopen(); }
  send(data) { this.sent.push(typeof data === "string" ? JSON.parse(data) : data); }
  reply(message) { this.onmessage({ data: JSON.stringify(message) }); }
  binary(...payload) { this.onmessage({ data: frameMessage(Uint8Array.from(payload)).buffer }); }
  close() { this.readyState = 3; this.onclose?.(); }
};

const devices = ["available", "available", "offline", "busy", "preparing", "disabled"].map((status, i) =>
  ({ id: "id-" + i, name: "电脑 " + i, status }));
const $ = id => document.getElementById(id);
const snapshot = () => window.__lrcWeb.snapshot();
const deviceButton = index => $("deviceList").children[index].children.at(-1);
const connected = { type: "connected", width: 640, height: 480, version: 1, rotation: 0, path: "direct_udp" };

let nextPage = 0;
async function page(info = { accountEnabled: true }, secure = true, href = "http://localhost:8088/") {
  frames.clear();
  const nodes = new Map();
  for (const [tag, id] of html.matchAll(/<[^>]*\bid="([^"]+)"[^>]*>/g)) {
    nodes.set(id, Object.assign(new Element(), { hidden: /\bhidden\b/.test(tag), disabled: /\bdisabled\b/.test(tag) }));
  }
  globalThis.window = new Element();
  globalThis.document = Object.assign(new Element(), {
    body: new Element(), getElementById: id => nodes.get(id), createElement: () => new Element(),
  });
  globalThis.location = new URL(href);
  globalThis.isSecureContext = secure;
  let infoUrl;
  globalThis.fetch = async path => {
    infoUrl = new URL(path, location).href;
    return { ok: true, json: async () => info };
  };
  await import("../web/app.js?test=" + ++nextPage);
  await new Promise(resolve => setImmediate(resolve));
  return infoUrl;
}

function login() {
  $("account").value = " alice ";
  $("password").value = "test-only";
  $("loginForm").emit("submit");
  const ws = sockets.at(-1);
  ws.open();
  return ws;
}

async function picoPage(t) {
  const previous = Object.getOwnPropertyDescriptor(globalThis, "navigator");
  Object.defineProperty(globalThis, "navigator", {
    configurable: true, value: { userAgent: "Mozilla/5.0 (X11; Linux x86_64) Chrome/133.0 PICO Browser" },
  });
  t.after(() => Object.defineProperty(globalThis, "navigator", previous));
  await page();
}

test("账号登录默认只保存浏览器设备 ID，按状态选择电脑，刷新、退出后可复用 ID", async () => {
  await page();
  assert.equal($("accountMode")["aria-pressed"], "true");
  assert.equal($("account").hidden, false);
  const ws = login();
  const id = store.get(storageKey);
  assert.match(id, /^[0-9a-f]{32}$/);
  assert.equal(store.size, 1);
  assert.equal(ws.url, "ws://localhost:8088/ws/account");
  assert.deepEqual(ws.sent, [{ type: "login", account: "alice", password: "test-only", deviceId: id }]);
  assert.equal($("password").value, "");
  assert.equal(ws.onopen, null);
  ws.reply({ type: "devices", devices });
  assert.equal($("devicesView").hidden, false);
  assert.equal($("deviceCount").textContent, "2 台可连接 · 共 6 台");
  for (const [index, device] of devices.entries()) {
    assert.equal(deviceButton(index).dataset.deviceId, device.id);
    assert.equal(deviceButton(index).disabled, device.status !== "available");
  }
  deviceButton(2).emit("click");
  assert.equal(ws.sent.length, 1);
  $("refreshBtn").emit("click");
  assert.deepEqual(ws.sent.at(-1), { type: "refresh" });
  ws.reply({ type: "devices", devices: [] });
  assert.equal($("emptyDevices").hidden, false);
  assert.equal($("refreshBtn").disabled, false);
  $("logoutBtn").emit("click");
  assert.deepEqual(ws.sent.at(-1), { type: "logout" });
  assert.equal(ws.readyState, 3);
  assert.equal($("account").value, "");
  await page({ accountEnabled: true }, true, "https://example.test/");
  const again = login();
  assert.equal(again.url, "wss://example.test/ws/account");
  assert.equal(again.sent[0].deviceId, id);
  again.close();
});

const loginBase = "https://example.test/lrc/";
const accountPage = (href = loginBase, secure = true) => page({ accountEnabled: true }, secure, href);
function mockPasswordManager(t) {
  const saved = [], reads = [];
  const manager = {
    store: async credential => saved.push(credential),
    get: async options => { reads.push(options); return saved.at(-1); },
  };
  class PasswordCredential {
    constructor(data) { Object.assign(this, data); }
  }
  for (const [key, value] of Object.entries({ navigator: { credentials: manager }, PasswordCredential })) {
    const previous = Object.getOwnPropertyDescriptor(globalThis, key);
    Object.defineProperty(globalThis, key, { configurable: true, value });
    t.after(() => previous ? Object.defineProperty(globalThis, key, previous) : delete globalThis[key]);
  }
  t.after(() => {
    for (const key of store.keys()) if (key.startsWith("lrc-web-account:")) store.delete(key);
  });
  return { saved, reads, manager };
}

function remember(checked = true) {
  $("rememberLogin").checked = checked;
  $("rememberLogin").emit("change");
}

test("勾选后只在认证成功时向浏览器保存一次，刷新只回填，忘记账号不影响设备 ID", async t => {
  const { saved, reads } = mockPasswordManager(t);
  await accountPage();
  assert.match(html, /<form id="loginForm" autocomplete="on"/);
  assert.match(html, /id="account" name="username"[^>]*autocomplete="username"/);
  assert.match(html, /id="password" name="password"[^>]*autocomplete="current-password"/);
  assert.equal($("rememberLogin").checked, false);
  assert.equal($("forgetAccount").hidden, true);
  remember();
  const ws = login();
  const id = store.get(storageKey);
  assert.deepEqual(saved, []);
  assert.deepEqual([...store.values()], [id]);
  assert.equal($("rememberLogin").disabled, true);
  ws.reply({ type: "devices", devices });
  ws.reply({ type: "devices", devices });
  assert.deepEqual(saved.map(c => [c.id, c.password]), [["alice", "test-only"]]);
  assert.deepEqual([...store.values()], [id, "alice"]);
  assert.equal(JSON.stringify(snapshot()).includes("test-only"), false);
  $("logoutBtn").emit("click");
  assert.equal($("account").value, "alice");
  assert.equal($("password").value, "");
  const count = sockets.length;
  await accountPage(loginBase + "index.html?source=portal#login");
  assert.deepEqual(reads, [{ password: true, mediation: "silent" }]);
  assert.equal($("account").value, "alice");
  assert.equal($("password").value, "test-only");
  assert.equal($("rememberLogin").checked, true);
  assert.equal(sockets.length, count);
  $("forgetAccount").emit("click");
  assert.equal($("account").value, "");
  assert.equal($("password").value, "");
  assert.equal($("rememberLogin").checked, false);
  assert.match($("rememberNote").textContent, /浏览器密码管理器/);
  assert.deepEqual([...store.values()], [id]);
  await accountPage();
  assert.equal(reads.length, 1);
  assert.equal($("account").value, "");
});

test("未勾选、登录失败及取消登录不保存凭据，旧连接迟到的认证不能写入", async t => {
  const { saved } = mockPasswordManager(t);
  await accountPage();
  remember();
  login().reply({ type: "error", message: "认证失败" });
  assert.equal($("password").value, "");
  remember();
  const ws = login();
  const lateMessage = ws.onmessage;
  window.__lrcWeb.disconnect();
  lateMessage({ data: JSON.stringify({ type: "devices", devices }) });
  assert.equal(snapshot().phase, "idle");
  assert.equal($("password").value, "");
  assert.equal($("rememberLogin").checked, false);
  const next = login();
  next.reply({ type: "devices", devices });
  next.close();
  assert.deepEqual(saved, []);
  assert.deepEqual([...store.keys()], [storageKey]);
});

test("同源不同目录、不同账号及本机模式不会通过脚本回填其他密码", async t => {
  const { manager, saved, reads } = mockPasswordManager(t);
  await accountPage();
  remember();
  const ws = login();
  ws.reply({ type: "devices", devices });
  ws.close();
  await accountPage("https://example.test/other/");
  assert.equal($("account").value, "");
  assert.equal(reads.length, 0);
  await accountPage(loginBase, false);
  assert.equal(reads.length, 0);
  for (const mismatch of [{ id: "another" }, { name: "LRC /other/" }]) {
    manager.get = async () => ({ ...saved[0], ...mismatch });
    await accountPage();
    assert.equal($("password").value, "");
  }
  manager.get = async () => saved[0];
  await accountPage();
  $("account").value = "another";
  $("account").emit("input");
  assert.equal($("password").value, "");
  assert.equal($("rememberLogin").checked, false);
  await accountPage();
  $("localMode").emit("click");
  assert.equal($("password").value, "");
  assert.equal($("password").autocomplete, "off");
  assert.equal($("rememberOptions").hidden, true);
  const local = login();
  local.close();
  assert.equal(saved.length, 1);
});

test("异步取回密码时不覆盖已输入内容、切换的模式或忘记操作", async t => {
  const { saved, manager } = mockPasswordManager(t);
  await accountPage();
  remember();
  const ws = login();
  ws.reply({ type: "devices", devices });
  ws.close();
  for (const action of ["typing", "switch", "forget"]) {
    let finish;
    manager.get = () => new Promise(resolve => { finish = resolve; });
    await accountPage();
    if (action === "typing") {
      $("password").value = "typed";
      $("password").emit("input");
    } else if (action === "switch") {
      $("localMode").emit("click");
      $("accountMode").emit("click");
    } else remember(false);
    finish(saved[0]);
    await new Promise(resolve => setImmediate(resolve));
    assert.equal($("password").value, action === "typing" ? "typed" : "");
  }
  await accountPage();
  assert.equal($("account").value, "");
});

test("浏览器拒绝或不支持保存密码时仍可记住账号，并提示使用密码管理器", async t => {
  const { manager } = mockPasswordManager(t);
  for (const api of [async () => { throw new Error("denied"); }, undefined]) {
    manager.store = api;
    await accountPage();
    remember();
    const ws = login();
    ws.reply({ type: "devices", devices });
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(snapshot().phase, "devices");
    assert.match($("deviceMessage").textContent, /密码管理器/);
    ws.close();
    await accountPage();
    assert.equal($("account").value, "alice");
    assert.equal($("password").value, "");
    $("forgetAccount").emit("click");
  }
});

test("禁用站点存储不影响登录，密码管理器迟到的拒绝不覆盖下一次登录的提示", async t => {
  const { manager } = mockPasswordManager(t);
  for (const method of ["getItem", "setItem"]) {
    t.mock.method(localStorage, method, () => { throw new Error("disabled"); });
  }
  let rejectSave;
  manager.store = () => new Promise((_, reject) => { rejectSave = reject; });
  await accountPage();
  remember();
  const first = login();
  first.reply({ type: "devices", devices });
  assert.equal(snapshot().phase, "devices");
  $("logoutBtn").emit("click");
  const second = login();
  second.reply({ type: "devices", devices });
  rejectSave(new Error("denied"));
  await new Promise(resolve => setImmediate(resolve));
  assert.equal($("deviceMessage").hidden, true);
  second.close();
});

test("门户子路径下的静态资源、信息接口和两种 WebSocket 都留在同一目录", async () => {
  const base = "https://example.test:8443/lrc/";
  for (const href of [base, base + "index.html?from=portal#login"]) {
    assert.equal(await page({ accountEnabled: true }, true, href), base + "api/info");
    for (const [, path] of html.matchAll(/(?:src|href)="([^"]+)"/g)) {
      assert.ok(new URL(path, href).href.startsWith(base), path);
    }
    const account = login();
    assert.equal(account.url, "wss://example.test:8443/lrc/ws/account");
    account.close();
    $("localMode").emit("click");
    const local = login();
    assert.equal(local.url, "wss://example.test:8443/lrc/ws");
    local.close();
  }
});

test("自动识别优先使用头显信息，设备覆盖只保存在当前浏览器并可恢复自动", async t => {
  await picoPage(t);
  assert.equal(snapshot().detectedDevice, "mr");
  assert.equal($("autoDevice").textContent, "自动 · MR 头显");
  const mode = type => {
    $("deviceMode").value = type;
    $("deviceMode").emit("change");
    assert.equal($("app").dataset.device, snapshot().deviceType);
  };
  mode("phone");
  await page();
  assert.equal(snapshot().deviceType, "phone");
  assert.equal($("deviceMode").value, "phone");
  mode("desktop");
  assert.equal($("loginForm").noValidate, false);
  mode("auto");
  assert.equal(store.has("lrc-web-device-mode"), false);
  assert.equal(snapshot().deviceType, "mr");
});

test("手机和平板区分手指与鼠标，收键盘和打开更多操作时不误触远端", async t => {
  const previous = Object.getOwnPropertyDescriptor(globalThis, "navigator");
  t.after(() => Object.defineProperty(globalThis, "navigator", previous));
  for (const [ua, type] of [["Android Mobile", "phone"], ["iPad", "tablet"]]) {
    Object.defineProperty(globalThis, "navigator", { configurable: true, value: { userAgent: ua } });
    await page();
    assert.equal(snapshot().deviceType, type);
    const ws = login();
    t.after(() => ws.close());
    ws.reply({ type: "devices", devices });
    deviceButton(0).emit("click");
    ws.reply(connected);
    ws.binary(MSG.AUTH_RESULT, 1, 0);
    const screen = $("screen");
    const finger = { pointerType: "touch", pointerId: 1, button: 0, clientX: 25, clientY: 60 };
    assert.equal($("keyboardBtn").hidden, false);
    assert.equal($("zoomBtn").hidden, type !== "phone");
    assert.equal(document.activeElement, screen);
    const before = ws.sent.length;
    $("keyboardBtn").emit("click");
    screen.emit("pointerdown", finger);
    screen.emit("pointerup", finger);
    assert.equal(document.activeElement, screen);
    assert.equal(ws.sent.length, before);
    $("toolsBtn").emit("click");
    assert.equal($("toolsShade").hidden, false);
    window.emit("keydown", { key: "Escape", code: "Escape" });
    assert.equal($("toolsShade").hidden, true);
    assert.equal($("toolsBtn")["aria-expanded"], "false");
    screen.emit("pointerdown", finger);
    assert.equal(ws.sent.length, before);
    screen.emit("pointerup", finger);
    assert.deepEqual(ws.sent.slice(before).map(m => m[5]), [
      INPUT_KIND.MOUSE_MOVE, INPUT_KIND.MOUSE_BUTTON, INPUT_KIND.MOUSE_BUTTON,
    ]);
    const mouse = { ...finger, pointerType: "mouse" };
    screen.emit("pointerdown", mouse);
    assert.equal(ws.sent.at(-1)[7], 1);
    screen.emit("pointerup", mouse);
    assert.equal(ws.sent.at(-1)[7], 0);
    screen.emit("pointerdown", finger);
    const second = { ...finger, pointerId: 2, clientX: 120 };
    screen.emit("pointerdown", second);
    screen.emit("pointermove", { ...finger, clientY: 24 });
    screen.emit("pointermove", { ...second, clientY: 24 });
    screen.emit("pointerup", { ...finger, clientY: 24 });
    screen.emit("pointerup", { ...second, clientY: 24 });
    assert.equal(ws.sent.at(-1)[5], INPUT_KIND.WHEEL);
    assert.equal(new DataView(ws.sent.at(-1).buffer).getInt16(8, true), -1);
    ws.close();
  }
});

async function phoneSession(t) {
  store.set("lrc-web-device-mode", "phone");
  await page();
  store.delete("lrc-web-device-mode");
  const ws = login();
  t.after(() => ws.close());
  ws.reply({ type: "devices", devices });
  deviceButton(0).emit("click");
  ws.reply(connected);
  ws.binary(MSG.AUTH_RESULT, 1, 0);
  return ws;
}

function finger(type, pointerId, clientX, clientY, target = $("screen")) {
  target.emit("pointer" + type, { target, pointerType: "touch", pointerId, clientX, clientY });
}

test("手机在目标位置放大并平移后，轻点命中相同的远端像素，倍率按钮可还原", async t => {
  const ws = await phoneSession(t);
  const before = ws.sent.length;
  finger("down", 1, 100, 200);
  finger("down", 2, 300, 200);
  finger("move", 1, 0, 200);
  finger("move", 2, 400, 200);
  for (const [id, callback] of [...frames]) {
    frames.delete(id);
    callback();
  }
  assert.deepEqual(snapshot().view, { scale: 2, x: 120, y: 40 });
  finger("move", 1, 40, 250);
  finger("move", 2, 440, 250);
  finger("up", 2, 440, 250);
  finger("up", 1, 40, 250);
  assert.equal(ws.sent.length, before);
  assert.equal($("viewport").style.transform, "translate(160px, 90px) scale(2)");
  assert.equal($("zoomBtn").textContent, "2×");
  $("screen").getBoundingClientRect = () => ({ left: -160, top: -150, width: 1280, height: 960 });
  finger("down", 3, 240, 250);
  finger("up", 3, 240, 250);
  const messages = ws.sent.slice(before);
  assert.deepEqual(messages.map(m => m[5]), [
    INPUT_KIND.MOUSE_MOVE, INPUT_KIND.MOUSE_BUTTON, INPUT_KIND.MOUSE_BUTTON,
  ]);
  for (const [i, message] of messages.entries()) {
    const data = new DataView(message.buffer, message.byteOffset);
    const offset = i === 0 ? 6 : 8;
    assert.equal(data.getInt32(offset, true), 200);
    assert.equal(data.getInt32(offset + 4, true), 200);
  }
  $("zoomBtn").emit("click");
  assert.equal($("viewport").style.transform, "");
  assert.equal($("zoomBtn").textContent, "放大");
});

test("手机只读模式可在留白处双指缩放，旋转保留倍率，切屏和断开复位", async t => {
  const ws = await phoneSession(t);
  ws.binary(MSG.HOST_CAPS, 0, 2, 0, 0, 60, 0, 64, 0, 7, 0);
  assert.equal(snapshot().readOnly, true);
  const before = ws.sent.length;
  const stage = $("stage");
  stage.clientWidth = 320;
  window.emit("resize");
  finger("down", 1, 120, 180);
  finger("down", 2, 120, 100, stage);
  finger("move", 2, 120, 20, stage);
  finger("up", 2, 120, 20, stage);
  finger("up", 1, 120, 180);
  assert.equal(snapshot().view.scale, 2);
  stage.clientWidth = 640;
  window.emit("resize");
  assert.equal(snapshot().view.scale, 2);
  $("zoomBtn").emit("click");
  $("zoomBtn").emit("click");
  assert.deepEqual(snapshot().view, { scale: 2, x: 0, y: 0 });
  finger("down", 3, 100, 100);
  finger("up", 3, 100, 100);
  assert.equal(ws.sent.length, before);
  const display = [128, 2, 0, 0, 224, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
  ws.binary(MSG.DISPLAY_LIST, 2, 0, ...display, 1, 1, ...display, 0);
  $("displaySelect").value = "1";
  $("displaySelect").emit("change");
  assert.equal(snapshot().view.scale, 1);
  $("zoomBtn").emit("click");
  ws.reply({ type: "ended" });
  assert.equal(snapshot().view.scale, 1);
  assert.equal($("zoomBtn").hidden, true);
});

test("PICO 手柄按鼠标工作，点击画面只发送鼠标输入，显式点键盘才启动输入法", async t => {
  await picoPage(t);
  const ws = login();
  t.after(() => ws.close());
  ws.reply({ type: "devices", devices });
  deviceButton(0).emit("click");
  ws.reply(connected);
  ws.binary(MSG.AUTH_RESULT, 1, 0);
  const screen = $("screen"), ime = $("imeInput"), button = $("keyboardBtn");
  assert.equal($("zoomBtn").hidden, true);
  assert.equal(document.activeElement, screen);
  assert.equal(button.hidden, false);
  const clickScreen = () => {
    const pointer = { pointerType: "mouse", pointerId: 1, button: 0, clientX: 80, clientY: 90 };
    screen.emit("pointerdown", pointer);
    $("viewport").handlers.pointerdown?.(pointer);
    screen.emit("pointerup", pointer);
  };
  for (let i = 0; i < 3; i++) clickScreen();
  assert.equal(ime.focusCount, 0);
  assert.deepEqual(ws.sent.slice(-3).map(m => m[5]), [
    INPUT_KIND.MOUSE_MOVE, INPUT_KIND.MOUSE_BUTTON, INPUT_KIND.MOUSE_BUTTON,
  ]);
  window.emit("keydown", { code: "KeyA" });
  window.emit("keyup", { code: "KeyA" });
  assert.deepEqual(ws.sent.slice(-2).map(m => [m[5], m[8]]), [[INPUT_KIND.KEY, 1], [INPUT_KIND.KEY, 0]]);
  button.emit("click");
  assert.equal(document.activeElement, ime);
  ime.emit("compositionstart");
  ime.emit("compositionend", { data: "字" });
  await Promise.resolve();
  assert.equal(ws.sent.at(-1)[5], INPUT_KIND.KEY_UNICODE);
  clickScreen();
  assert.equal(document.activeElement, screen);
  for (const id of ["fullscreenBtn", "clipboardSend", "clipboardGet"]) {
    button.emit("click");
    $(id).emit("mousedown");
    assert.equal(document.activeElement, screen);
  }
  button.emit("click");
  ws.binary(MSG.HOST_CAPS, 0, 2, 0, 0, 60, 0, 64, 0, 7, 0);
  assert.equal(snapshot().readOnly, true);
  assert.equal(button.hidden, true);
  clickScreen();
  button.emit("click");
  assert.notEqual(document.activeElement, ime);
  assert.equal(ime.focusCount, 5);
});

test("PICO 切换登录模式、显示密码、校验失败及断开时不自动聚焦输入框", async t => {
  await picoPage(t);
  assert.equal($("loginForm").noValidate, true);
  $("loginForm").emit("submit");
  assert.match($("loginError").textContent, /账号/);
  $("localMode").emit("click");
  $("togglePassword").emit("click");
  $("loginForm").emit("submit");
  assert.match($("loginError").textContent, /密码/);
  const ws = login();
  ws.binary(MSG.AUTH_RESULT, 1, 0);
  $("keyboardBtn").emit("click");
  $("disconnectBtn").emit("click");
  assert.equal($("keyboardBtn").hidden, true);
  assert.notEqual(document.activeElement, $("imeInput"));
  for (const callback of [...frames.values()]) callback();
  assert.equal($("account").focusCount, 0);
  assert.equal($("password").focusCount, 0);
});

test("同一条 WebSocket 上切换设备，等 ended 才能重选，旧输入、剪贴板和异步解码不串台", async () => {
  await page();
  let resolveClipboard, resolveBitmap;
  Object.defineProperty(globalThis, "navigator", { configurable: true, value: {
    clipboard: { readText: () => new Promise(resolve => { resolveClipboard = resolve; }) },
  } });
  globalThis.createImageBitmap = () => new Promise(resolve => { resolveBitmap = resolve; });
  const ws = login();
  ws.reply({ type: "devices", devices });
  deviceButton(0).emit("click");
  assert.deepEqual(ws.sent.at(-1), { type: "connect", target: "id-0" });
  ws.reply(connected);
  assert.equal(snapshot().phase, "handshake");
  assert.equal(ws.sent.length, 2);
  ws.binary(MSG.AUTH_RESULT, 1, 0);
  assert.equal($("keyboardBtn").hidden, true);
  assert.equal(document.activeElement, $("imeInput"));
  assert.equal(snapshot().phase, "connected");
  assert.equal(snapshot().remoteW, 640);
  assert.equal(snapshot().path, "direct_udp");
  assert.deepEqual(ws.sent.slice(2).map(data => data[4]), [MSG.CLIENT_CAPS, MSG.FRAME_RATE]);
  for (const data of ws.sent.slice(2)) assert.equal(new DataView(data.buffer).getUint32(0, true), data.length - 4);
  ws.binary(MSG.VIDEO_FRAME, 1,0,0,0, 1, 0,0,0,0, 64,0, 10,0, 8,0, 1,0, 0,0,0,0, 1, 6,0,0,0, 0,64,0,64,0,1);
  const clip = $("clipboardSend").emit("click");
  $("screen").emit("pointermove", { clientX: 40, clientY: 10 });
  const mouseMove = frames.get(nextFrame);
  window.emit("keydown", { code: "KeyA" });
  $("imeInput").emit("compositionstart");
  window.__lrcWeb.sendUnicode("文");
  await Promise.resolve();
  assert.equal(ws.sent.at(-1)[4], MSG.INPUT_EVENT);
  $("disconnectBtn").emit("click");
  assert.deepEqual(ws.sent.at(-1), { type: "disconnect" });
  const count = ws.sent.length;
  ws.reply({ type: "devices", devices });
  ws.binary(MSG.AUTH_RESULT, 1, 0);
  deviceButton(1).emit("click");
  assert.equal(snapshot().phase, "disconnecting");
  assert.equal(ws.sent.length, count);
  ws.reply({ type: "ended", message: "已结束" });
  assert.equal(snapshot().phase, "devices");
  deviceButton(1).emit("click");
  ws.reply({ ...connected, path: "relay_udp" });
  ws.binary(MSG.AUTH_RESULT, 1, 0);
  assert.equal(snapshot().target, "id-1");
  assert.equal(snapshot().path, "relay_udp");
  assert.equal($("sessionTitle").textContent, "电脑 1");
  resolveClipboard("旧会话");
  resolveBitmap({ close: noop });
  mouseMove();
  window.emit("keyup", { code: "KeyA" });
  $("imeInput").emit("compositionend", { data: "旧输入" });
  await clip;
  await new Promise(resolve => setTimeout(resolve, 50));
  assert.equal(draws.length, 0);
  assert.deepEqual(ws.sent.slice(count).map(x => x.type || x[4]), ["connect", MSG.CLIENT_CAPS, MSG.FRAME_RATE]);
  ws.close();
  assert.equal(snapshot().phase, "idle");
  assert.equal($("loginView").hidden, false);
  assert.equal($("deviceList").children.length, 0);
  assert.match($("loginError").textContent, /重新登录/);
});

test("等待连接可取消，迟到的 connected 无效，失败按 fatal 区分返回页", async () => {
  await page();
  const ws = login();
  ws.reply({ type: "devices", devices });
  deviceButton(0).emit("click");
  $("disconnectBtn").emit("click");
  ws.reply(connected);
  ws.binary(MSG.AUTH_RESULT, 1, 0);
  assert.equal(snapshot().phase, "disconnecting");
  ws.reply({ type: "ended", message: "已取消" });
  assert.equal($("deviceMessage").textContent, "已取消");
  deviceButton(1).emit("click");
  ws.reply({ type: "error", fatal: false, message: "设备忙" });
  assert.equal(snapshot().phase, "devices");
  assert.equal($("deviceMessage").textContent, "设备忙");
  ws.reply({ type: "error", fatal: true, message: "登录失效" });
  assert.equal(snapshot().phase, "idle");
  assert.equal($("loginError").textContent, "登录失效");
  assert.equal(ws.readyState, 3);
});

test("登录、连接、断开超时均能恢复，账号模式不保存密码自动重试", async t => {
  await page();
  t.mock.timers.enable({ apis: ["setTimeout"] });
  login();
  t.mock.timers.tick(15000);
  assert.equal(snapshot().phase, "idle");
  const ws = login();
  ws.reply({ type: "devices", devices });
  deviceButton(1).emit("click");
  t.mock.timers.tick(35000);
  assert.deepEqual(ws.sent.at(-1), { type: "disconnect" });
  t.mock.timers.tick(15000);
  assert.equal(snapshot().phase, "idle");
  assert.equal($("password").value, "");
});

test("本机重连只保留一个定时器，旧连接事件和手动断开不会触发下一轮重试", async t => {
  await page();
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval"] });
  $("localMode").emit("click");
  const first = login();
  const lateClose = first.onclose;
  const lateMessage = first.onmessage;
  first.binary(MSG.AUTH_RESULT, 1, 0);
  first.close();
  assert.equal(snapshot().phase, "reconnecting");
  const count = sockets.length;
  t.mock.timers.tick(999);
  assert.equal(sockets.length, count);
  t.mock.timers.tick(1);
  assert.equal(sockets.length, count + 1);
  const retry = sockets.at(-1);
  retry.open();
  lateClose();
  lateMessage({ data: frameMessage(Uint8Array.of(MSG.AUTH_RESULT, 1, 0)).buffer });
  assert.equal(snapshot().phase, "handshake");
  t.mock.timers.tick(10000);
  assert.equal(snapshot().phase, "reconnecting");
  $("disconnectBtn").emit("click");
  t.mock.timers.tick(30000);
  assert.equal(sockets.length, count + 1);
  assert.equal(snapshot().phase, "idle");
});

test("账号切换电脑沿用连接，上一台的断开超时和心跳均已取消", async t => {
  await page();
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval"] });
  const ws = login();
  ws.reply({ type: "devices", devices });
  for (const index of [0, 1]) {
    deviceButton(index).emit("click");
    ws.reply(connected);
    ws.binary(MSG.AUTH_RESULT, 1, 0);
    if (index === 0) {
      $("disconnectBtn").emit("click");
      ws.reply({ type: "ended" });
    }
  }
  for (let i = 0; i < 36; i++) t.mock.timers.tick(1000);
  assert.equal(snapshot().phase, "connected");
  assert.equal(snapshot().target, "id-1");
  assert.equal(ws.sent.filter(data => data[4] === MSG.PING).length, 36);
  ws.close();
});

test("老网关、未开启账号、非安全页面均保留本机入口，模式切换清空口令", async () => {
  for (const [info, secure] of [[{}, true], [{ accountEnabled: false }, true], [{ accountEnabled: true }, false]]) {
    await page(info, secure);
    assert.equal($("loginModes").hidden, true);
    assert.equal($("loginForm").hidden, false);
    assert.equal($("account").disabled, true);
  }
  await page();
  $("password").value = "test-only";
  $("localMode").emit("click");
  assert.equal($("password").value, "");
  assert.equal($("account").disabled, true);
  const ws = login();
  assert.equal(ws.url, "ws://localhost:8088/ws");
  assert.equal(ws.sent[0][4], MSG.CLIENT_HELLO);
  ws.binary(MSG.AUTH_RESULT, 1, 0);
  assert.equal($("statsPath").textContent, "本机 TCP");
  assert.equal(snapshot().targetFps, 60);
  $("disconnectBtn").emit("click");
  $("accountMode").emit("click");
  assert.equal($("account").disabled, false);
  assert.equal($("password").value, "");
});

function hints(ws) {
  return ws.sent.filter(m => m[4] === MSG.FRAME_RATE).map(m => new DataView(m.buffer).getUint16(5, true));
}

test("失焦仍允许观看，切后台限帧，返回恢复原帧率、刷新一次且不重复登录", async t => {
  await page();
  t.mock.timers.enable({ apis: ["Date", "setInterval"], now: 10000 });
  const ws = login();
  t.after(() => ws.close());
  ws.reply({ type: "devices", devices });
  deviceButton(0).emit("click");
  ws.reply({ ...connected, path: "relay_udp" });
  ws.binary(MSG.AUTH_RESULT, 1, 0);
  window.emit("blur");
  assert.deepEqual(hints(ws), [20]);
  document.hidden = true;
  document.emit("visibilitychange");
  document.emit("visibilitychange");
  t.mock.timers.tick(60000);
  assert.equal(snapshot().phase, "connected");
  assert.deepEqual(hints(ws), [20, 1]);
  ws.binary(MSG.PONG, ...Array(8).fill(0));
  assert.equal(snapshot().stats.rtt, null);
  document.hidden = false;
  document.emit("visibilitychange");
  document.emit("visibilitychange");
  assert.deepEqual(hints(ws), [20, 1, 20]);
  assert.equal(ws.sent.filter(data => data[4] === MSG.REQUEST_FULL).length, 1);
  assert.equal(ws.sent.filter(data => data.type === "login").length, 1);
  assert.equal(snapshot().target, "id-0");
  $("disconnectBtn").emit("click");
  const end = ws.sent.length;
  document.hidden = true;
  document.emit("visibilitychange");
  assert.equal(ws.sent.length, end);
});

test("中继按连续拥塞降帧、稳定后逐档恢复，P2P 切换保持当前桌面", async t => {
  await page();
  t.mock.timers.enable({ apis: ["Date", "setInterval"], now: 10000 });
  const ws = login();
  t.after(() => ws.close());
  ws.reply({ type: "devices", devices });
  deviceButton(0).emit("click");
  ws.reply({ ...connected, path: "relay_udp" });
  ws.binary(MSG.AUTH_RESULT, 1, 0);
  assert.equal($("statsPath").textContent, "UDP 中继");
  assert.equal($("statsTarget").textContent, "目标 20 FPS");
  assert.deepEqual(hints(ws), [20]);
  let next = Date.now() + 1000;
  const sample = (rtt, queued = 0) => {
    t.mock.timers.tick(next - Date.now());
    next += 1000;
    const ping = ws.sent.at(-1);
    assert.equal(ping[4], MSG.PING);
    t.mock.timers.tick(rtt);
    ws.bufferedAmount = queued;
    ws.binary(MSG.PONG, ...ping.subarray(5));
    assert.equal(snapshot().stats.rtt, rtt);
  };
  sample(360);
  sample(190);
  sample(280);
  assert.deepEqual(hints(ws), [20], "单次抖动和中间区间不会触发降档");
  sample(300);
  sample(55, 65536);
  sample(55, 65536);
  for (let i = 0; i < 5; i++) sample(400);
  assert.deepEqual(hints(ws), [20, 16, 12, 8]);
  for (let i = 0; i < 4; i++) sample(75);
  assert.equal(snapshot().targetFps, 8);
  sample(75);
  assert.equal(snapshot().targetFps, 12);
  for (let i = 0; i < 16; i++) sample(75);
  assert.deepEqual(hints(ws), [20, 16, 12, 8, 12, 16, 20]);
  ws.reply({ type: "path", path: "direct_udp" });
  assert.equal($("statsPath").textContent, "网关 UDP 直连");
  assert.equal($("statsTarget").textContent, "目标 60 FPS");
  assert.equal(snapshot().path, "direct_udp");
  assert.equal(snapshot().stats.rtt, null);
  assert.equal(snapshot().target, "id-0");
  assert.equal(snapshot().phase, "connected");
  assert.equal(ws.readyState, WebSocket.OPEN);
  ws.reply({ type: "path", path: "direct_udp" });
  ws.reply({ type: "path", path: "invalid" });
  sample(460);
  sample(530);
  assert.equal(snapshot().targetFps, 60);
  ws.reply({ type: "path", path: "relay_udp" });
  assert.deepEqual(hints(ws), [20, 16, 12, 8, 12, 16, 20, 60, 20]);
  $("disconnectBtn").emit("click");
  ws.reply({ type: "path", path: "direct_udp" });
  assert.equal(snapshot().phase, "disconnecting");
  assert.equal(snapshot().targetFps, null);
  assert.equal(ws.sent.at(-1).type, "disconnect");
});

test("Ping 连续超时提前降帧，迟到和跨链路 Pong 不重复计入", async t => {
  await page();
  t.mock.timers.enable({ apis: ["Date", "setInterval"], now: 10000 });
  const ws = login();
  t.after(() => ws.close());
  ws.reply({ type: "devices", devices });
  deviceButton(0).emit("click");
  ws.reply({ ...connected, path: "relay_udp" });
  ws.binary(MSG.AUTH_RESULT, 1, 0);
  t.mock.timers.tick(1000);
  const first = ws.sent.at(-1);
  t.mock.timers.tick(1000);
  ws.binary(MSG.PONG, ...first.subarray(5));
  assert.deepEqual(hints(ws), [20]);
  t.mock.timers.tick(1000);
  assert.deepEqual(hints(ws), [20, 16]);
  const previous = ws.sent.at(-1);
  t.mock.timers.tick(10);
  ws.reply({ type: "path", path: "direct_udp" });
  ws.binary(MSG.PONG, ...previous.subarray(5));
  assert.equal(snapshot().stats.rtt, null);
  assert.equal(snapshot().targetFps, 60);
});

const flush = () => new Promise(resolve => setImmediate(resolve));
const answer = { type: "rtcanswer", attempt: "1", answer: "v=0\r\n" };
const directHello = JSON.stringify({ ...connected, path: "webrtc" });

async function rtcPage(t, { stun = "stun:example.test:7801", gathering = "complete", retry = false } = {}) {
  const peers = [];
  const previous = Object.getOwnPropertyDescriptor(globalThis, "RTCPeerConnection");
  t.after(() => {
    if (previous) Object.defineProperty(globalThis, "RTCPeerConnection", previous);
    else delete globalThis.RTCPeerConnection;
  });
  globalThis.RTCPeerConnection = class {
    constructor(config) {
      peers.push(this);
      this.config = config;
      this.iceGatheringState = gathering;
    }
    createDataChannel(label, opts) {
      this.dc = {
        label, opts, readyState: "open", sent: [], bufferedAmount: 0,
        send(bytes) {
          this.sent.push(bytes.slice());
          this.bufferedAmount += bytes.length;
        },
        receive(data) { this.onmessage({ data }); },
        close() { this.readyState = "closed"; this.onclose?.(); },
      };
      return this.dc;
    }
    async createOffer() { return { type: "offer", sdp: "v=0\r\n" }; }
    async setLocalDescription(offer) { this.localDescription = offer; }
    async setRemoteDescription(remote) { this.remote = remote; }
    close() { this.closed = true; }
  };
  await page({ accountEnabled: true, rtcStun: stun, rtcRetry: retry });
  const ws = login();
  t.after(() => ws.close());
  ws.reply({ type: "devices", devices });
  return { peers, ws };
}

test("WebRTC 先发一次报价，桌面数据双向直连，分片与背压保持消息顺序", async t => {
  const { peers, ws } = await rtcPage(t);
  deviceButton(0).emit("click");
  await flush();
  const [peer] = peers;
  const dc = peer.dc;
  assert.deepEqual(peer.config, { iceServers: [{ urls: "stun:example.test:7801" }] });
  assert.equal(dc.label, "lrc-v1");
  assert.equal(dc.opts.ordered, true);
  assert.equal(dc.binaryType, "arraybuffer");
  assert.deepEqual(ws.sent[1], { type: "connect", target: "id-0", offer: peer.localDescription.sdp });
  ws.reply(answer);
  assert.deepEqual(peer.remote, { type: "answer", sdp: answer.answer });
  dc.receive(directHello);
  assert.deepEqual(ws.sent[2], { type: "rtcconnected", attempt: answer.attempt });
  // WebSocket 上的迟到数据不能参与直连握手。
  ws.binary(MSG.AUTH_RESULT, 1, 0);
  assert.equal(snapshot().phase, "handshake");
  const auth = frameMessage(Uint8Array.of(MSG.AUTH_RESULT, 1, 0));
  dc.receive(auth.slice(0, 2).buffer);
  dc.receive(auth.slice(2, 6).buffer);
  assert.equal(snapshot().phase, "handshake");
  dc.receive(auth.slice(6).buffer);
  assert.equal(snapshot().path, "webrtc");
  assert.equal(snapshot().phase, "connected");
  assert.equal($("statsPath").textContent, "WebRTC 浏览器直连");
  $("statsPath").emit("click");
  assert.match($("toast").textContent, /直接传输/);
  ws.reply({ type: "path", path: "webrtc", localIce: true });
  $("statsPath").emit("click");
  assert.match($("toast").textContent, /指定网卡直连/);
  assert.equal(snapshot().targetFps, 60);
  ws.reply({ type: "path", path: "relay_udp" });
  assert.equal(snapshot().path, "webrtc");
  assert.deepEqual(dc.sent.map(b => b[4]), [MSG.CLIENT_CAPS, MSG.FRAME_RATE]);
  $("screen").emit("paste", { clipboardData: { getData: () => "文".repeat(90000) } });
  assert.match($("toast").textContent, /超过 256 KiB/);
  assert.equal(dc.sent.length, 2);
  dc.bufferedAmount = 256 * 1024;
  const text = "剪贴板".repeat(14000);
  $("screen").emit("paste", { clipboardData: { getData: () => text } });
  window.emit("keydown", { code: "KeyA" });
  assert.equal(dc.sent.length, 2);
  dc.bufferedAmount = 0;
  dc.onbufferedamountlow();
  assert.ok(dc.sent.length > 5 && dc.sent.every(b => b.length <= 16384));
  const packet = Buffer.concat(dc.sent.slice(2));
  assert.equal(packet[4], MSG.CLIPBOARD);
  const end = packet.readUInt32LE(0) + 4;
  assert.equal(packet.subarray(10, end).toString(), text);
  assert.equal(packet[end + 4], MSG.INPUT_EVENT);
  assert.equal(ws.sent.length, 3);
  const lateClose = dc.onclose;
  dc.receive(frameMessage(Uint8Array.of(MSG.SESSION_ENDED)).buffer);
  assert.equal(snapshot().phase, "disconnecting");
  assert.equal(ws.sent.at(-1).type, "disconnect");
  assert.equal(peer.closed, true);
  lateClose();
  await flush();
  assert.equal(ws.sent.length, 4);
  ws.reply({ type: "ended" });
  assert.equal(snapshot().phase, "devices");
});

test("ICE 收集超时沿用局域网候选，取消或切换后不发送过期报价", async t => {
  const { peers, ws } = await rtcPage(t, { stun: "", gathering: "gathering" });
  t.mock.timers.enable({ apis: ["setTimeout"] });
  deviceButton(0).emit("click");
  await flush();
  assert.deepEqual(peers[0].config.iceServers, []);
  $("disconnectBtn").emit("click");
  assert.equal(snapshot().phase, "devices");
  assert.equal(peers[0].closed, true);
  deviceButton(1).emit("click");
  await flush();
  t.mock.timers.tick(1199);
  await flush();
  assert.equal(ws.sent.length, 1);
  t.mock.timers.tick(1);
  await flush();
  assert.deepEqual(ws.sent[1], { type: "connect", target: "id-1", offer: "v=0\r\n" });
  ws.close();
  assert.equal(peers[1].closed, true);
  assert.equal(snapshot().phase, "idle");
});

test("ICE 未连通只换一次探测顺序，两次失败后显示网关本机 TCP", async t => {
  const { peers, ws } = await rtcPage(t, { retry: true });
  t.mock.timers.enable({ apis: ["setTimeout"] });
  deviceButton(0).emit("click");
  await flush();
  for (const attempt of ["1", "2"]) {
    ws.reply({ ...answer, attempt });
    await flush();
    const peer = peers.at(-1);
    t.mock.timers.tick(4500);
    await flush();
    assert.equal(peer.closed, true);
    if (attempt === "1") {
      assert.deepEqual(ws.sent.at(-1), { type: "rtcretry", attempt, offer: "v=0\r\n" });
      assert.equal(peers.length, 2);
    }
  }
  assert.deepEqual(ws.sent.at(-1), { type: "rtcfailed", attempt: "2" });
  assert.equal(ws.sent.filter(msg => msg.type === "connect").length, 1);
  assert.equal(peers.length, 2);
  ws.reply({ type: "fallback" });
  ws.reply({ ...connected, path: "local_tcp" });
  ws.binary(MSG.AUTH_RESULT, 1, 0);
  assert.equal(snapshot().path, "local_tcp");
  assert.equal($("statsPath").textContent, "网关本机 TCP");
  assert.match($("statsPath").title, /浏览器未取得 STUN 公网候选/);
});

test("确认旧助手重试仍失败后，门户提示更新，不影响下次选机", async t => {
  const { ws } = await rtcPage(t, { retry: true });
  globalThis.location = new URL("https://118.24.79.47/lrc/");
  t.mock.timers.enable({ apis: ["setTimeout"] });
  for (const legacyHelper of [true, false]) {
    deviceButton(0).emit("click");
    await flush();
    ws.reply(answer);
    await flush();
    t.mock.timers.tick(4500);
    await flush();
    ws.reply({ ...answer, attempt: "2", legacyHelper });
    await flush();
    t.mock.timers.tick(4500);
    await flush();
    ws.reply({ type: "fallback" });
    ws.reply({ ...connected, path: "relay_udp" });
    ws.binary(MSG.AUTH_RESULT, 1, 0);
    assert.equal($("statsPath").title.includes("助手版本较旧"), legacyHelper);
    $("disconnectBtn").emit("click");
    ws.reply({ type: "ended" });
    assert.equal($("helperUpdate").hidden, !legacyHelper);
  }
});

test("ICE 已连通后只等待桌面认证，不启动第二次协商", async t => {
  const { peers, ws } = await rtcPage(t, { retry: true });
  t.mock.timers.enable({ apis: ["setTimeout"] });
  deviceButton(0).emit("click");
  await flush();
  ws.reply(answer);
  await flush();
  peers[0].iceConnectionState = "completed";
  t.mock.timers.tick(4500);
  await flush();
  assert.equal(ws.sent.at(-1).type, "connect");
  t.mock.timers.tick(1700);
  await flush();
  assert.deepEqual(ws.sent.at(-1), { type: "rtcfailed", attempt: "1" });
  assert.equal(peers.length, 1);
});

test("直连超时、通道中断和中继候选均只请求一次回退，不重复申请会话", async t => {
  const { peers, ws } = await rtcPage(t);
  t.mock.timers.enable({ apis: ["setTimeout"] });
  for (const failure of ["timeout", "lost", "turn", "ice"]) {
    deviceButton(0).emit("click");
    await flush();
    const peer = peers.at(-1);
    const dc = peer.dc;
    const before = ws.sent.length;
    ws.reply(failure === "turn" ? { ...answer, answer: "a=candidate:1 1 udp 1 127.0.0.1 123 typ relay\r\n" } : answer);
    const lateMessage = dc.onmessage;
    const active = failure === "lost" || failure === "ice";
    if (active) {
      dc.receive(directHello);
      dc.receive(frameMessage(Uint8Array.of(MSG.AUTH_RESULT, 1, 0)).buffer);
      // 回退必须清空只收到一部分的直连帧。
      dc.receive(Uint8Array.of(0, 0, 16, 0, MSG.VIDEO_FRAME, 42).buffer);
      if (failure === "lost") dc.close();
      else {
        peer.connectionState = "disconnected";
        peer.onconnectionstatechange();
        t.mock.timers.tick(2000);
        peer.connectionState = "connected";
        peer.onconnectionstatechange();
        t.mock.timers.tick(2000);
        assert.equal(snapshot().phase, "connected");
        peer.connectionState = "disconnected";
        peer.onconnectionstatechange();
      }
    }
    t.mock.timers.tick(4500);
    await flush();
    assert.equal(peer.closed, true);
    assert.equal(snapshot().phase, "connecting");
    assert.equal(snapshot().remoteW, 0);
    assert.equal(snapshot().everConnected, false);
    assert.equal(snapshot().path, "");
    assert.deepEqual(ws.sent.at(-1), { type: "rtcfailed", attempt: answer.attempt });
    assert.equal(ws.sent.length, before + (active ? 2 : 1));
    ws.reply({ type: "fallback" });
    lateMessage?.({ data: directHello });
    ws.reply({ ...connected, path: "relay_udp" });
    ws.binary(MSG.AUTH_RESULT, 1, 0);
    assert.equal(snapshot().path, "relay_udp");
    assert.equal(snapshot().phase, "connected");
    $("statsPath").emit("click");
    assert.match($("toast").textContent, active ? /已中断/ : /已收到 WebRTC 应答/);
    $("disconnectBtn").emit("click");
    ws.reply({ type: "ended" });
  }
});

test("旧被控端和浏览器不支持 WebRTC 时继续网关链路，网关主动接管会取消协商", async t => {
  const { peers, ws } = await rtcPage(t);
  for (const useFallback of [true, false]) {
    deviceButton(0).emit("click");
    await flush();
    if (useFallback) ws.reply({ type: "fallback" });
    ws.reply(connected);
    ws.binary(MSG.AUTH_RESULT, 1, 0);
    assert.equal(peers.at(-1).closed, true);
    assert.equal(snapshot().path, "direct_udp");
    if (useFallback) assert.match($("statsPath").title, /未收到 WebRTC 应答/);
    $("disconnectBtn").emit("click");
    ws.reply({ type: "ended" });
  }
  delete globalThis.RTCPeerConnection;
  deviceButton(1).emit("click");
  assert.deepEqual(ws.sent.at(-1), { type: "connect", target: "id-1" });
});
