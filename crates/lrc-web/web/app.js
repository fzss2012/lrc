// lrc Web 端远程桌面浏览器客户端。
// 本机密码连接 /ws，账号连接 /ws/account。两种模式共用 v1 块解码与输入。

import {
  MSG, FEATURE, CODEC, CODEC_BITS, FRAME_FLAG, MOUSE_BUTTON, CLIPBOARD_KIND, PROTO_VERSION_V1,
  encodeClientHello, encodeAuthRequest, encodeClientCaps, encodeInput, encodeVideoAck,
  encodeRequestFull, encodeSelectDisplay, encodeFrameRate, encodeClipboard, encodePing, encodePong,
  decodeServerHello, decodeAuthResult, decodeCaps, decodeVideoFrame, decodeCursorShape,
  decodeCursorPos, decodeDisplayList, decodeCaptureRect, decodeClipboard, decodePong, decodeVideoAu,
  FrameParser, frameMessage, randomBytes, hmacSha256, bgraToRgba, bgraToRgbaWithAlpha,
} from "./lrc.js";
import { decompress as zstdDecompress } from "./zstd.js";
import { scancodeForCode } from "./keymap.js";
import { classifyDevice } from "./device.js";
import { createTouchInput } from "./touch.js";
import { clampView, pinchView } from "./zoom.js";
import { createConnection, createDesktopState } from "./session.js";
import { createDirect } from "./rtc.js";

const $ = (id) => document.getElementById(id);
const els = {
  app: $("app"),
  deviceMode: $("deviceMode"),
  autoDevice: $("autoDevice"),
  loginView: $("loginView"),
  remoteView: $("remoteView"),
  loginForm: $("loginForm"),
  loginTitle: $("loginTitle"),
  loginSubtitle: $("loginSubtitle"),
  loginModes: $("loginModes"),
  accountMode: $("accountMode"),
  localMode: $("localMode"),
  account: $("account"),
  accountLabel: $("accountLabel"),
  accountHint: $("accountHint"),
  rememberOptions: $("rememberOptions"),
  rememberLogin: $("rememberLogin"),
  forgetAccount: $("forgetAccount"),
  rememberNote: $("rememberNote"),
  localHints: $("localHints"),
  passwordLabel: $("passwordLabel"),
  devicesView: $("devicesView"),
  signedInAs: $("signedInAs"),
  logoutBtn: $("logoutBtn"),
  refreshBtn: $("refreshBtn"),
  refreshScreen: $("refreshScreen"),
  deviceCount: $("deviceCount"),
  deviceList: $("deviceList"),
  deviceMessage: $("deviceMessage"),
  emptyDevices: $("emptyDevices"),
  helperUpdate: $("helperUpdate"),
  password: $("password"),
  togglePassword: $("togglePassword"),
  connectBtn: $("connectBtn"),
  loginError: $("loginError"),
  versionLabel: $("versionLabel"),
  sessionTitle: $("sessionTitle"),
  statusPill: $("statusPill"),
  statusText: $("statusText"),
  displaySelect: $("displaySelect"),
  zoomBtn: $("zoomBtn"),
  keyboardBtn: $("keyboardBtn"),
  toolsBtn: $("toolsBtn"),
  toolsShade: $("toolsShade"),
  clipboardSend: $("clipboardSend"),
  clipboardGet: $("clipboardGet"),
  fullscreenBtn: $("fullscreenBtn"),
  disconnectBtn: $("disconnectBtn"),
  stage: $("stage"),
  viewport: $("viewport"),
  screen: $("screen"),
  cursorLayer: $("cursorLayer"),
  imeInput: $("imeInput"),
  overlay: $("overlay"),
  overlaySpinner: $("overlaySpinner"),
  overlayTitle: $("overlayTitle"),
  overlayText: $("overlayText"),
  overlayRetry: $("overlayRetry"),
  overlayBack: $("overlayBack"),
  toast: $("toast"),
  statsFps: $("statsFps"),
  statsTarget: $("statsTarget"),
  statsRtt: $("statsRtt"),
  statsMode: $("statsMode"),
  statsPath: $("statsPath"),
  statsBytes: $("statsBytes"),
  statsCodec: $("statsCodec"),
  statsResolution: $("statsResolution"),
};

const screenCtx = els.screen.getContext("2d");
const cursorCtx = els.cursorLayer.getContext("2d");
const textEncoder = new TextEncoder();

// 设备类型不随分屏、旋转和软键盘改变。布局另按实际可用空间调整。
const deviceLabels = { phone: "手机", tablet: "平板", mr: "MR 头显", desktop: "电脑" };
const modeKey = "lrc-web-device-mode";
const nav = globalThis.navigator ?? {};
const detectedDevice = classifyDevice({
  userAgent: nav.userAgent,
  platform: nav.userAgentData?.platform || nav.platform,
  maxTouchPoints: nav.maxTouchPoints,
  mobile: nav.userAgentData?.mobile,
  formFactors: nav.userAgentData?.formFactors,
  screenWidth: window.screen?.width,
  screenHeight: window.screen?.height,
  coarse: window.matchMedia?.("(pointer: coarse)").matches,
});
let deviceType, manualKeyboard, touchGestures;

function setDeviceMode(mode) {
  const custom = Object.prototype.hasOwnProperty.call(deviceLabels, mode);
  deviceType = custom ? mode : detectedDevice;
  manualKeyboard = deviceType !== "desktop";
  touchGestures = deviceType === "phone" || deviceType === "tablet";
  els.app.dataset.device = deviceType;
  els.autoDevice.textContent = "自动 · " + deviceLabels[detectedDevice];
  els.deviceMode.value = custom ? mode : "auto";
  // 手动键盘模式用下方的表单校验，避免浏览器自动把焦点移到空输入框。
  els.loginForm.noValidate = manualKeyboard;
  syncViewport();
}

function syncViewport() {
  const visual = window.visualViewport;
  if (visual) {
    // 移动端的软键盘可能只压缩可见区域。用户缩放页面时不干预。
    if (touchGestures && visual.scale === 1) {
      els.app.style.setProperty("--view-height", visual.height + "px");
    } else {
      els.app.style.removeProperty("--view-height");
    }
  }
  fitViewport();
}

// 只声明块模式 + 多屏 + 键盘/IME/剪贴板/帧率提示；不声明视频/音频/窗口模式，
// 强制 v1 host 走块模式（画面由浏览器解码，静止时零发送）。
const CLIENT_FEATURES =
  FEATURE.MULTI_DISPLAY | FEATURE.KEYBOARD | FEATURE.IME | FEATURE.CLIPBOARD | FEATURE.FRAME_RATE_HINT;
const CLIENT_CAPS = {
  features: CLIENT_FEATURES,
  maxFps: 60,
  maxBlockSize: 128,
  codecMask: CODEC_BITS.BLOCKS,
  audioMask: 0,
};

const AUTH_REASONS = {
  0: "认证通过",
  1: "密码错误，请重新输入",
  2: "协议版本不匹配",
  3: "尝试过于频繁，请稍后再试",
  4: "被控端环境暂不可用（请检查桌面/采集）",
};

const RECONNECT_DELAYS = [1000, 2000, 4000, 8000, 15000];
const HANDSHAKE_TIMEOUT_MS = 10000;
const MAX_BLOCK_DIM = 256;
const MAX_JPEG_DECODES = 8;
const RELAY_FPS = [8, 12, 16, 20];

const connection = createConnection();
let rtcStun, direct, rtcRetry = false;
const local = { password: "", reconnectAttempt: 0, nonceC: null };
const state = {
  phase: "idle", // idle | login | devices | connecting | handshake | connected | disconnecting | reconnecting | error
  accountMode: false,
  accountSession: null,
  everConnected: false,
  ...createDesktopState(),
};

// ─────────────────────────── 工具函数 ───────────────────────────

function sendPayload(payload) {
  if (state.accountSession && state.phase !== "connected") return false;
  if (state.accountSession?.path === "webrtc") return direct?.send(frameMessage(payload)) ?? false;
  return connection.send(frameMessage(payload));
}

function setStatus(text, tone = "idle") {
  els.statusText.textContent = text;
  els.statusPill.dataset.tone = tone;
}

function showToast(message, duration = 2800) {
  els.toast.textContent = message;
  els.toast.hidden = false;
  if (state.toastTimer) clearTimeout(state.toastTimer);
  state.toastTimer = setTimeout(() => {
    els.toast.hidden = true;
    state.toastTimer = null;
  }, duration);
}

function formatBytes(bytes) {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

function formatRate(bytesPerSec) {
  if (!Number.isFinite(bytesPerSec) || bytesPerSec <= 0) return "0 B/s";
  if (bytesPerSec < 1024) return `${bytesPerSec.toFixed(0)} B/s`;
  if (bytesPerSec < 1024 * 1024) return `${(bytesPerSec / 1024).toFixed(1)} KB/s`;
  return `${(bytesPerSec / (1024 * 1024)).toFixed(2)} MB/s`;
}

function setLoginError(message) {
  els.loginError.textContent = message || "";
  els.loginError.hidden = !message;
}

function setConnecting(connecting) {
  els.deviceMode.disabled = connecting;
  els.connectBtn.disabled = connecting;
  els.accountMode.disabled = els.localMode.disabled = connecting;
  els.account.disabled = !state.accountMode || connecting;
  els.rememberLogin.disabled = els.forgetAccount.disabled = !state.accountMode || connecting;
  els.password.disabled = connecting;
  els.togglePassword.disabled = connecting;
  els.connectBtn.textContent = state.accountMode
    ? (connecting ? "登录中…" : "登录并查看设备")
    : (connecting ? "连接中…" : "连接远程桌面");
}

function showLoginView() {
  els.devicesView.hidden = true;
  els.loginView.hidden = false;
  els.remoteView.hidden = true;
}

function showRemoteView() {
  els.devicesView.hidden = true;
  els.loginView.hidden = true;
  els.remoteView.hidden = false;
  requestAnimationFrame(fitViewport);
}

function showOverlay(title, text, { spinner = false, retry = false, back = false } = {}) {
  els.overlayTitle.textContent = title;
  els.overlayText.textContent = text;
  els.overlaySpinner.hidden = !spinner;
  els.overlayRetry.hidden = !retry;
  els.overlayBack.hidden = !back;
  els.overlay.hidden = false;
}

function hideOverlay() {
  els.overlay.hidden = true;
}

function closeDirect() {
  direct?.close();
  direct = null;
}

function closeSocket() {
  closeDirect();
  touch.reset();
  els.zoomBtn.hidden = true;
  setToolsOpen(false);
  setKeyboardAvailable(false);
  discardJpegs();
  connection.close();
}

// ─────────────────────────── 画面尺寸 / 视口适配 ───────────────────────────

const fitted = { scale: 1, x: 0, y: 0 };
let view = fitted;
let viewSize;

function applyView(next) {
  view = next;
  const { scale, x, y } = view;
  const zoomed = scale > 1;
  // 两层画布一起变换。eventToRemote 读取变换后的实际矩形，无需再次换算倍率。
  els.viewport.style.transform = zoomed ? `translate(${x}px, ${y}px) scale(${scale})` : "";
  const label = zoomed ? Math.max(1.1, Math.round(scale * 10) / 10) + "×" : "放大";
  if (els.zoomBtn.textContent !== label) {
    els.zoomBtn.textContent = label;
    els.zoomBtn.title = zoomed ? "还原完整画面" : "放大画面，也可双指捏合";
    els.zoomBtn.setAttribute("aria-pressed", String(zoomed));
    els.zoomBtn.setAttribute("aria-label", zoomed ? `已放大至 ${label}，点击还原画面` : "放大画面");
  }
}

function beginPinch(origin) {
  if (deviceType !== "phone" || !viewSize) return;
  const initial = view;
  const rect = els.stage.getBoundingClientRect();
  const relative = point => ({
    x: point.clientX - rect.left - rect.width / 2,
    y: point.clientY - rect.top - rect.height / 2,
    distance: point.distance,
  });
  const start = relative(origin);
  return {
    active: initial.scale > 1,
    update(point) {
      const next = pinchView(initial, viewSize, start, relative(point));
      applyView(next.scale < 1.05 ? fitted : next);
    },
  };
}

function toggleZoom() {
  if (deviceType !== "phone" || state.phase !== "connected") return;
  setToolsOpen(false);
  touch.reset();
  if (view.scale > 1) {
    applyView(fitted);
  } else {
    applyView({ scale: 2, x: 0, y: 0 });
    showToast("双指缩放或平移，点上方倍率还原", 2300);
  }
}

function clearScreen() {
  discardJpegs();
  if (state.remoteW <= 0 || state.remoteH <= 0) return;
  screenCtx.fillStyle = "#000";
  screenCtx.fillRect(0, 0, state.remoteW, state.remoteH);
}

function resizeRemote(width, height) {
  if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0) return;
  if (width > 16384 || height > 16384) return;
  if (state.remoteW === width && state.remoteH === height) return;
  touch.reset();
  applyView(fitted);
  state.remoteW = width;
  state.remoteH = height;
  els.screen.width = width;
  els.screen.height = height;
  clearScreen();
  drawCursor();
  fitViewport();
  updateStatsUI();
}

function fitViewport() {
  if (els.remoteView.hidden) return;
  const stage = els.stage;
  const style = globalThis.getComputedStyle?.(stage);
  const padding = side => parseFloat(style?.[side]) || 0;
  const availW = Math.max(1, stage.clientWidth - padding("paddingLeft") - padding("paddingRight"));
  const availH = Math.max(1, stage.clientHeight - padding("paddingTop") - padding("paddingBottom"));
  const width = state.remoteW > 0 ? state.remoteW : 16;
  const height = state.remoteH > 0 ? state.remoteH : 9;
  const scale = Math.min(availW / width, availH / height);
  const cssW = Math.max(1, Math.floor(width * scale));
  const cssH = Math.max(1, Math.floor(height * scale));
  const size = { width: cssW, height: cssH, stageWidth: availW, stageHeight: availH };
  if (viewSize && (viewSize.stageWidth !== availW || viewSize.stageHeight !== availH)) {
    // 旋转或键盘收放时保留画面中心对应的远端位置，取消旧尺寸下的手势。
    touch.reset();
    applyView(clampView({
      scale: view.scale,
      x: view.x * cssW / viewSize.width,
      y: view.y * cssH / viewSize.height,
    }, size));
  }
  viewSize = size;
  els.viewport.style.width = `${cssW}px`;
  els.viewport.style.height = `${cssH}px`;
}

function updateStatsUI() {
  const stats = state.stats;
  els.statsFps.textContent = `${stats.fps.toFixed(0)} FPS`;
  els.statsTarget.textContent = state.rate ? `目标 ${state.rate.fps} FPS` : "";
  els.statsTarget.hidden = !state.rate;
  els.statsRtt.textContent = stats.rtt === null ? "RTT —" : `RTT ${Math.round(stats.rtt)} ms`;
  els.statsMode.textContent = state.readOnly ? "块模式 · 仅观看" : "块模式";
  els.statsBytes.textContent = `${formatBytes(stats.totalBytes)} · ${formatRate(stats.bytesPerSec)}`;
  els.statsCodec.textContent = `JPEG ${stats.jpeg} · 无损 ${stats.lossless} · RAW ${stats.raw}${stats.decodeErrors ? ` · 错误 ${stats.decodeErrors}` : ""}`;
  els.statsResolution.textContent = state.remoteW > 0 ? `${state.remoteW}×${state.remoteH}` : "—";
}

// 切换链路时只重置带宽估计。继续使用原有画布、帧序号和累计 ACK。
function startRateControl() {
  const path = state.accountSession?.path || "tcp";
  const fps = path === "relay_udp" ? RELAY_FPS.at(-1) : CLIENT_CAPS.maxFps;
  state.rate = { fps, background: !!document.hidden, since: Date.now(), pendingPing: null, lastPing: 0, good: 0, bad: 0 };
  state.stats.rtt = null;
  els.statsPath.textContent = {
    local_tcp: "网关本机 TCP",
    webrtc: "WebRTC 浏览器直连", direct_udp: "网关 UDP 直连", relay_udp: "UDP 中继", tcp: "本机 TCP",
  }[path];
  const reason = (state.accountSession?.legacyHelper
    ? "被控端助手版本较旧，无法调整探测顺序。请更新被控端 LRC。" : "")
    + (state.accountSession?.directReason || "");
  els.statsPath.title = {
    local_tcp: reason + "网关与被控端在同一台电脑。画面和输入通过网页连接转发到本机，无需 UDP 中继。",
    webrtc: state.accountSession?.localIce ? LOCAL_ICE_DETAIL : "画面和输入在浏览器与被控电脑之间直接传输。网关只处理账号和信令。",
    direct_udp: reason + "网关已通过 UDP 直连被控电脑。",
    relay_udp: reason + "网关也未能维持 UDP 直连，正在使用中继。",
    tcp: "本机密码模式使用网关指定的 TCP 连接。",
  }[path];
  els.statsPath.dataset.path = path;
  els.statsPath.hidden = false;
  sendPayload(encodeFrameRate(state.rate.background ? 1 : fps));
  updateStatsUI();
}

// 每秒至多一个样本。连续拥塞两次降一档，连续五次平稳才升档，忽略中间的抖动。
// 静止桌面本来就不会发画面，不能把低实测 FPS 当作拥塞。
function tuneRelay(rtt) {
  if (state.rate.background || state.accountSession?.path !== "relay_udp") return;
  const rate = state.rate;
  const busy = rtt >= 250 || connection.current.bufferedAmount >= 65536 || state.jpeg.pending.size >= 64;
  rate.bad = busy ? rate.bad + 1 : 0;
  rate.good = !busy && rtt <= 150 && !state.jpeg.pending.size ? rate.good + 1 : 0;
  const step = rate.bad >= 2 ? -1 : rate.good >= 5 ? 1 : 0;
  if (!step) return;
  rate.bad = rate.good = 0;
  const next = RELAY_FPS[RELAY_FPS.indexOf(rate.fps) + step];
  if (next && sendPayload(encodeFrameRate(next))) {
    rate.fps = next;
    updateStatsUI();
  }
}

function ping() {
  if (state.phase !== "connected") return;
  const rate = state.rate;
  // 上一条 Ping 一秒内没有回复，及时降速，不等长队列消化完才响应。
  if (rate.pendingPing !== null) tuneRelay(1000);
  const now = Date.now();
  if (sendPayload(encodePing(now))) rate.lastPing = rate.pendingPing = now;
}

function handlePong(payload) {
  const rate = state.rate;
  const { ts } = decodePong(payload);
  if (!rate || !ts || ts < rate.since) return;
  state.stats.rtt = Math.max(0, Date.now() - ts);
  // 迟到的回复已经按超时计入，仍显示实际 RTT，避免重复降档。
  if (ts === rate.pendingPing) {
    rate.pendingPing = null;
    tuneRelay(state.stats.rtt);
  }
  updateStatsUI();
}

// ─────────────────────────── 光标 ───────────────────────────

function handleCursorShape(payload) {
  const shape = decodeCursorShape(payload);
  if (shape.bgra.length === 0) {
    state.cursor.shape = null;
    state.cursor.shapeCanvas = null;
    drawCursor();
    return;
  }
  const canvas = document.createElement("canvas");
  canvas.width = shape.width;
  canvas.height = shape.height;
  const ctx = canvas.getContext("2d");
  const rgba = bgraToRgbaWithAlpha(shape.bgra, shape.width, shape.height);
  ctx.putImageData(new ImageData(rgba, shape.width, shape.height), 0, 0);
  state.cursor.shape = shape;
  state.cursor.shapeCanvas = canvas;
  drawCursor();
}

function handleCursorPos(payload) {
  const pos = decodeCursorPos(payload);
  const { x, y, visible } = state.cursor;
  if (pos.x === x && pos.y === y && pos.visible === visible) return;
  state.cursor.x = pos.x;
  state.cursor.y = pos.y;
  state.cursor.visible = pos.visible;
  drawCursor();
}

function drawCursor() {
  if (els.cursorLayer.width !== state.remoteW || els.cursorLayer.height !== state.remoteH) {
    els.cursorLayer.width = state.remoteW;
    els.cursorLayer.height = state.remoteH;
  } else if (state.cursor.drawn) {
    // 擦除上一次实际绘制的矩形，Canvas 自动裁剪越界部分。
    cursorCtx.clearRect(...state.cursor.drawn);
  }
  state.cursor.drawn = null;
  const { shape, shapeCanvas, x, y, visible } = state.cursor;
  if (!shape || !shapeCanvas || !visible) {
    els.screen.style.cursor = "default";
    return;
  }
  els.screen.style.cursor = "none";
  const left = x - shape.hotspotX;
  const top = y - shape.hotspotY;
  cursorCtx.drawImage(shapeCanvas, left, top);
  state.cursor.drawn = [left, top, shape.width, shape.height];
}

// ─────────────────────────── 帧解码 ───────────────────────────

function requestFullThrottled() {
  if (state.phase !== "connected") return false;
  const now = performance.now();
  if (now - state.lastFullRequestAt < 800 || !sendPayload(encodeRequestFull())) return false;
  state.lastFullRequestAt = now;
  state.stats.fullRequests++;
  return true;
}

function decodeLosslessBlock(data, x, y) {
  if (data.length < 5) throw new Error("无损块头不足");
  const mode = data[0];
  const width = data[1] | (data[2] << 8);
  const height = data[3] | (data[4] << 8);
  if (width <= 0 || height <= 0 || width > MAX_BLOCK_DIM || height > MAX_BLOCK_DIM) {
    throw new Error(`无损块尺寸非法 ${width}x${height}`);
  }
  const raw = zstdDecompress(data.subarray(5));
  if (mode === 0 || mode === 1) {
    const expected = width * height * 4;
    if (raw.length < expected) throw new Error(`无损块解压 ${raw.length} < ${expected}`);
    if (mode === 0) {
      const row = width * 4;
      for (let rowIndex = 0; rowIndex < height; rowIndex++) {
        const start = rowIndex * row;
        for (let i = 4; i < row; i++) {
          raw[start + i] = (raw[start + i] + raw[start + i - 1]) & 0xff;
        }
      }
    }
    const rgba = bgraToRgba(raw.subarray(0, expected), width, height);
    screenCtx.putImageData(new ImageData(rgba, width, height), x, y);
    state.stats.lossless++;
    return;
  }
  if (mode !== 2 && mode !== 3) throw new Error(`未知无损模式 ${mode}`);
  if (raw.length < 2) throw new Error("调色板载荷不足");
  const colors = raw[0] | (raw[1] << 8);
  if (colors === 0 || colors > 256) throw new Error(`调色板颜色数非法 ${colors}`);
  const paletteEnd = 2 + colors * 4;
  if (raw.length < paletteEnd) throw new Error("调色板载荷截断");
  const palette = raw.subarray(2, paletteEnd);
  const indices = raw.subarray(paletteEnd);
  const pixels = width * height;
  const rgba = new Uint8ClampedArray(pixels * 4);
  if (mode === 2) {
    if (indices.length < pixels) throw new Error("palette8 索引不足");
    for (let p = 0; p < pixels; p++) {
      const ci = indices[p];
      if (ci >= colors) throw new Error(`palette8 索引越界 ${ci}`);
      const src = ci * 4;
      const dst = p * 4;
      rgba[dst] = palette[src + 2];
      rgba[dst + 1] = palette[src + 1];
      rgba[dst + 2] = palette[src];
      rgba[dst + 3] = palette[src + 3] || 255;
    }
  } else {
    const needed = Math.ceil(pixels / 2);
    if (indices.length < needed) throw new Error("palette4 索引不足");
    for (let p = 0; p < pixels; p++) {
      const byte = indices[p >> 1];
      const ci = (p & 1) === 0 ? byte & 0x0f : byte >> 4;
      if (ci >= colors) throw new Error(`palette4 索引越界 ${ci}`);
      const src = ci * 4;
      const dst = p * 4;
      rgba[dst] = palette[src + 2];
      rgba[dst + 1] = palette[src + 1];
      rgba[dst + 2] = palette[src];
      rgba[dst + 3] = palette[src + 3] || 255;
    }
  }
  screenCtx.putImageData(new ImageData(rgba, width, height), x, y);
  state.stats.lossless++;
}

function decodeRawBlock(data, x, y, width, height) {
  const expected = width * height * 4;
  if (data.length < expected) throw new Error(`RAW 块 ${data.length} < ${expected}`);
  const rgba = bgraToRgba(data.subarray(0, expected), width, height);
  screenCtx.putImageData(new ImageData(rgba, width, height), x, y);
  state.stats.raw++;
}

function discardJpegs() {
  state.blockTokens.clear();
  state.jpeg.pending.clear();
}

// 解码并发达到上限时，每个块只保留最新的等待任务。Map 覆盖不改变顺序，
// 既能合并同一块的频繁更新，也不会让别处只更新过一次的块饿死。
function pumpJpegs(queue) {
  while (queue.active < MAX_JPEG_DECODES && queue.pending.size) {
    const [idx, { data, x, y }] = queue.pending.entries().next().value;
    queue.pending.delete(idx);
    queue.active++;
    decodeJpegBlock(data, x, y, idx).finally(() => {
      queue.active--;
      if (queue === state.jpeg) pumpJpegs(queue);
    });
  }
}

// 跨桌面也不能复用标记，旧桌面的位图可能比新桌面的同一块更晚完成。
let nextJpegToken = 0;
async function decodeJpegBlock(data, x, y, idx) {
  const token = ++nextJpegToken;
  state.blockTokens.set(idx, token);
  let bitmap, url;
  try {
    if (data.length < 5) throw new Error("JPEG 块头不足");
    const width = data[1] | (data[2] << 8);
    const height = data[3] | (data[4] << 8);
    if (width <= 0 || height <= 0 || width > 1024 || height > 1024) {
      throw new Error(`JPEG 块尺寸非法 ${width}x${height}`);
    }
    const blob = new Blob([data.subarray(5)], { type: "image/jpeg" });
    if (typeof createImageBitmap === "function") {
      bitmap = await createImageBitmap(blob);
    } else {
      url = URL.createObjectURL(blob);
      bitmap = await new Promise((resolve, reject) => {
        const image = new Image();
        image.onload = () => resolve(image);
        image.onerror = reject;
        image.src = url;
      });
    }
    if (state.blockTokens.get(idx) !== token) return;
    screenCtx.drawImage(bitmap, x, y);
    state.stats.jpeg++;
  } catch (error) {
    if (state.blockTokens.get(idx) !== token) return;
    state.stats.decodeErrors++;
    console.warn("JPEG 块解码失败", error);
    requestFullThrottled();
  } finally {
    if (state.blockTokens.get(idx) === token) state.blockTokens.delete(idx);
    bitmap?.close?.();
    if (url) URL.revokeObjectURL(url);
  }
}

function handleVideoFrame(payload) {
  let frame;
  try {
    frame = decodeVideoFrame(payload);
  } catch (error) {
    handleProtocolError(error);
    return;
  }
  if (state.remoteW <= 0 || state.remoteH <= 0) {
    resizeRemote(frame.blocksX * frame.blockSize, frame.blocksY * frame.blockSize);
  }
  if (frame.blockSize <= 0 || frame.blocksX <= 0 || frame.blocksY <= 0) {
    state.stats.decodeErrors++;
    requestFullThrottled();
    return;
  }
  const newFrame = frame.seq !== state.lastFrameSeq;
  if (newFrame) {
    if (frame.entries.length) state.recovery.received();
    if (!(frame.flags & FRAME_FLAG.FULL) && state.lastFrameSeq !== null && frame.seq !== ((state.lastFrameSeq + 1) >>> 0)) {
      requestFullThrottled();
    }
    state.lastFrameSeq = frame.seq;
    state.stats.frames++;
    state.frameWindow.frames++;
    if ((frame.flags & FRAME_FLAG.FULL) !== 0) {
      clearScreen();
      state.stats.fullFrames++;
    }
  }
  if (state.blockSize !== frame.blockSize || state.blocksX !== frame.blocksX || state.blocksY !== frame.blocksY) {
    discardJpegs();
  }
  state.blockSize = frame.blockSize;
  state.blocksX = frame.blocksX;
  state.blocksY = frame.blocksY;
  for (const entry of frame.entries) {
    try {
      const bx = entry.idx % frame.blocksX;
      const by = Math.floor(entry.idx / frame.blocksX);
      if (by >= frame.blocksY) throw new Error(`块索引越界 ${entry.idx}`);
      const x = bx * frame.blockSize;
      const y = by * frame.blockSize;
      if (x >= state.remoteW || y >= state.remoteH) continue;
      const tileW = Math.min(frame.blockSize, state.remoteW - x);
      const tileH = Math.min(frame.blockSize, state.remoteH - y);
      // 增量帧只替换同一位置的旧解码任务，其他块可能不会再次发送。
      state.stats.blocks++;
      if (entry.codec === CODEC.JPEG) {
        // 新任务真正开始解码时再替换令牌，避免持续滚动时所有在途解码都被作废。
        state.jpeg.pending.set(entry.idx, { data: entry.data, x, y });
        pumpJpegs(state.jpeg);
        continue;
      }
      state.blockTokens.delete(entry.idx);
      state.jpeg.pending.delete(entry.idx);
      if (entry.codec === CODEC.LOSSLESS) {
        decodeLosslessBlock(entry.data, x, y);
      } else if (entry.codec === CODEC.RAW) {
        decodeRawBlock(entry.data, x, y, tileW, tileH);
      } else {
        throw new Error(`未知块编码 ${entry.codec}`);
      }
    } catch (error) {
      state.stats.decodeErrors++;
      console.warn("块解码失败", error);
      requestFullThrottled();
    }
  }
  sendPayload(encodeVideoAck(frame.seq, state.parser.payloadBytes - state.ackBase));
}

// ─────────────────────────── 消息分发 ───────────────────────────

function handleServerHello(payload) {
  const hello = decodeServerHello(payload);
  state.serverHello = hello;
  if (hello.version !== PROTO_VERSION_V1) {
    failAuth(`协议版本不兼容：被控端返回 v${hello.version}，Web 端只支持 v1 块模式`);
    return;
  }
  resizeRemote(hello.width, hello.height);
  const ws = connection.current;
  const key = textEncoder.encode(local.password);
  const message = new Uint8Array(32);
  message.set(local.nonceC, 0);
  message.set(hello.nonceS, 16);
  hmacSha256(key, message).then((mac) => {
    if (connection.current !== ws || state.phase !== "handshake") return;
    sendPayload(encodeAuthRequest(mac));
  }).catch((error) => {
    if (connection.current === ws) failAuth(`握手计算失败：${error.message}`);
  });
}

function handleAuthResult(payload) {
  const result = decodeAuthResult(payload);
  if (!result.ok) {
    if (state.accountSession) {
      disconnectAccountDevice("目标电脑未能完成认证，请重新连接。");
      return;
    }
    failAuth(AUTH_REASONS[result.reason] || `认证失败（reason=${result.reason}）`);
    return;
  }
  // 两端 host 均从成功的 AuthResult（含本条）开始累计发送的 payload。
  state.ackBase = state.parser.payloadBytes - payload.length;
  state.everConnected = true;
  local.reconnectAttempt = 0;
  state.phase = "connected";
  els.zoomBtn.hidden = deviceType !== "phone";
  els.disconnectBtn.textContent = "断开";
  hideOverlay();
  setStatus("已连接", "ok");
  sendPayload(encodeClientCaps(CLIENT_CAPS));
  startRateControl();
  state.frameWindow.start = performance.now();
  state.recovery.expect(state.frameWindow.start, 2500);
  connection.startMonitoring(ping, tickStats);
  setKeyboardAvailable(true);
  focusDesktop();
}

function handleHostCaps(payload) {
  const caps = decodeCaps(payload);
  if (!state.readOnly && (caps.features & FEATURE.VIEW_ONLY)) releaseAllInputs();
  state.hostCaps = caps;
  els.refreshScreen.title = (caps.features & FEATURE.FRESH_FULL)
    ? "请求被控端重新采集并发送完整画面"
    : "请求完整画面。此被控端未声明支持重新采集，可能返回缓存画面";
  state.readOnly = (caps.features & FEATURE.VIEW_ONLY) !== 0;
  setKeyboardAvailable(!state.readOnly);
  if (state.readOnly) {
    showToast("对方已开启仅观看/协助模式，键鼠输入已禁用", 4000);
  }
  updateStatsUI();
}

function handleDisplayList(payload) {
  const displays = decodeDisplayList(payload);
  state.displays = displays;
  if (displays.length === 0) {
    els.displaySelect.hidden = true;
    return;
  }
  if (displays.length === 1) {
    state.currentDisplay = displays[0].index;
    els.displaySelect.hidden = true;
    return;
  }
  els.displaySelect.innerHTML = "";
  for (const display of displays) {
    const option = document.createElement("option");
    option.value = String(display.index);
    option.textContent = `显示器 ${display.index + 1} · ${display.width}×${display.height}${display.primary ? " · 主屏" : ""}`;
    els.displaySelect.appendChild(option);
  }
  const matching = displays.find((d) => d.width === state.remoteW && d.height === state.remoteH);
  if (matching && !displays.some((d) => d.index === state.currentDisplay && d.width === state.remoteW && d.height === state.remoteH)) {
    state.currentDisplay = matching.index;
  }
  if (!displays.some((d) => d.index === state.currentDisplay)) {
    state.currentDisplay = displays[0].index;
  }
  els.displaySelect.value = String(state.currentDisplay);
  els.displaySelect.hidden = false;
}

function handleCaptureRect(payload) {
  const rect = decodeCaptureRect(payload);
  if (rect.width > 0 && rect.height > 0 && rect.width <= 16384 && rect.height <= 16384) {
    discardJpegs();
    resizeRemote(rect.width, rect.height);
    requestFullThrottled();
  }
}

function handleClipboard(payload) {
  const clip = decodeClipboard(payload);
  if (clip.kind !== CLIPBOARD_KIND.SET) return;
  if (!clip.text || clip.text === state.lastRemoteClipboard) return;
  state.lastRemoteClipboard = clip.text;
  const chars = Array.from(clip.text).length;
  const generation = state.connectionGeneration;
  if (navigator.clipboard?.writeText) {
    navigator.clipboard.writeText(clip.text).then(() => {
      if (!sessionActive(generation)) return;
      showToast(`远端剪贴板已同步到本机（${chars} 字）`);
    }).catch(() => {
      if (!sessionActive(generation)) return;
      showToast("远端剪贴板已更新，可点击「取回剪贴板」");
    });
  } else {
    showToast("远端剪贴板已更新，可点击「取回剪贴板」");
  }
}

function handleMessage(payload) {
  if (payload.length === 0) return;
  const type = payload[0];
  if (state.accountSession) {
    if (state.phase !== "handshake" && state.phase !== "connected") return;
    if (type === MSG.SERVER_HELLO || (state.phase === "handshake") !== (type === MSG.AUTH_RESULT)) {
      disconnectAccountDevice("被控端的会话消息顺序异常，请重新连接。");
      return;
    }
  }
  switch (type) {
    case MSG.SERVER_HELLO:
      handleServerHello(payload);
      break;
    case MSG.AUTH_RESULT:
      handleAuthResult(payload);
      break;
    case MSG.HOST_CAPS:
      handleHostCaps(payload);
      break;
    case MSG.VIDEO_FRAME:
      handleVideoFrame(payload);
      break;
    case MSG.CURSOR_SHAPE:
      handleCursorShape(payload);
      break;
    case MSG.CURSOR_POS:
      handleCursorPos(payload);
      break;
    case MSG.DISPLAY_LIST:
      handleDisplayList(payload);
      break;
    case MSG.CAPTURE_RECT:
      handleCaptureRect(payload);
      break;
    case MSG.CLIPBOARD:
      handleClipboard(payload);
      break;
    case MSG.PING:
      sendPayload(encodePong(decodePong(payload).ts));
      break;
    case MSG.PONG:
      handlePong(payload);
      break;
    case MSG.SESSION_ENDED:
      handleSessionEnded();
      break;
    case MSG.VIDEO_AU: {
      const au = decodeVideoAu(payload);
      console.warn("收到未协商的视频帧", au.codec);
      requestFullThrottled();
      break;
    }
    default:
      // 未知消息按协议约定忽略。
      break;
  }
}

function handleSessionEnded() {
  if (state.accountSession) {
    disconnectAccountDevice("对方已结束会话。");
    return;
  }
  closeSocket();
  state.phase = "error";
  setStatus("已结束", "warn");
  showOverlay("对方已结束会话", "被控端结束了本次远程桌面会话。", { spinner: false, retry: false, back: true });
}

function handleProtocolError(error) {
  if (state.accountSession) {
    disconnectAccountDevice("远程桌面数据异常，请重新连接。");
    return;
  }
  console.error("协议错误", error);
  if (state.everConnected) {
    scheduleReconnect("协议错误：" + (error?.message || error));
  } else {
    showLoginError("握手失败：" + (error?.message || error));
  }
}

// ─────────────────────────── 连接生命周期 ───────────────────────────

function failAuth(message) {
  showLoginError(message, { keepPassword: false });
}

function showLoginError(message, { keepPassword = true } = {}) {
  closeSocket();
  state.phase = "idle";
  state.everConnected = false;
  local.reconnectAttempt = 0;
  state.readOnly = false;
  if (keepPassword) els.password.value = local.password;
  else local.password = "";
  setConnecting(false);
  setStatus("未连接", "idle");
  hideOverlay();
  showLoginView();
  setLoginError(message);
  focusPassword();
}

function scheduleReconnect(reason) {
  closeSocket();
  if (local.reconnectAttempt >= RECONNECT_DELAYS.length) {
    state.phase = "error";
    setStatus("连接断开", "error");
    showOverlay("无法重新连接", reason || "重试次数已用完，请检查被控端后重试。", { spinner: false, retry: true, back: true });
    return;
  }
  const delay = RECONNECT_DELAYS[local.reconnectAttempt];
  local.reconnectAttempt += 1;
  state.phase = "reconnecting";
  setStatus("重连中", "warn");
  showOverlay("连接已断开", reason ? `${reason}；正在重新连接（第 ${local.reconnectAttempt}/${RECONNECT_DELAYS.length} 次）…` : `正在重新连接（第 ${local.reconnectAttempt}/${RECONNECT_DELAYS.length} 次）…`, { spinner: true });
  connection.wait(delay, () => startConnect(local.password, { isReconnect: true }));
}

// 同一个账号 WebSocket 上可以顺序使用多台电脑，所有异步任务都按桌面会话隔离。
function sessionActive(generation) {
  return state.connectionGeneration === generation && state.phase === "connected";
}

function resetDesktop() {
  closeDirect();
  connection.clearTimers();
  applyView(fitted);
  viewSize = null;
  els.zoomBtn.hidden = true;
  setToolsOpen(false);
  setKeyboardAvailable(false);
  clearScreen();
  clearInputState();
  clearTimeout(state.toastTimer);
  Object.assign(state, createDesktopState());
  els.toast.hidden = true;
  els.statsPath.hidden = true;
  els.statsTarget.hidden = true;
  els.disconnectBtn.disabled = false;
  els.disconnectBtn.textContent = "断开";
  els.imeInput.value = "";
  els.refreshScreen.title = "向被控端请求一张完整画面";
  els.displaySelect.hidden = true;
  els.displaySelect.innerHTML = "";
  cursorCtx.clearRect(0, 0, els.cursorLayer.width, els.cursorLayer.height);
}

function startConnect(password, { isReconnect = false } = {}) {
  if (state.accountSession) return;
  releaseAllInputs();
  closeSocket();
  resetDesktop();
  if (!isReconnect) {
    state.everConnected = false;
    local.reconnectAttempt = 0;
  }
  local.password = password;
  state.phase = "connecting";
  const clientId = randomBytes(16);
  local.nonceC = randomBytes(16);
  state.parser = new FrameParser(handleMessage);
  els.sessionTitle.textContent = els.loginTitle.textContent;
  setLoginError("");
  showRemoteView();
  showOverlay("正在连接", isReconnect ? "正在重新连接被控端…" : "正在与被控端握手…", { spinner: true });
  setStatus(isReconnect ? "重连中" : "连接中", isReconnect ? "warn" : "connecting");
  updateStatsUI();
  try {
    connection.open("./ws", {
      onOpen() {
        state.phase = "handshake";
        sendPayload(encodeClientHello({ clientId, nonceC: local.nonceC, version: PROTO_VERSION_V1 }));
        connection.wait(HANDSHAKE_TIMEOUT_MS, () => {
          const message = "握手超时：被控端没有在 10 秒内完成认证";
          if (state.everConnected) scheduleReconnect(message);
          else failAuth(message);
        });
      },
      onMessage(data) {
        if (!(data instanceof ArrayBuffer)) return;
        try {
          state.parser.feed(new Uint8Array(data));
        } catch (error) {
          handleProtocolError(error);
        }
      },
      onClose() {
        if (state.everConnected) scheduleReconnect("连接被中断");
        else showLoginError("无法连接被控端或网关，请确认 lrc-host 与 lrc-web 正在运行");
      },
    });
  } catch (error) {
    showLoginError(`无法创建 WebSocket：${error.message}`);
  }
}

function tickStats() {
  if (state.phase !== "connected" || !state.parser) return;
  const now = performance.now();
  if (!document.hidden && state.recovery.tick(now, requestFullThrottled) === "timeout") {
    showToast("未收到新画面，请检查被控电脑是否已解锁，或点击「刷新画面」重试。", 6000);
  }
  const elapsed = Math.max(1, now - state.frameWindow.start);
  state.stats.fps = (state.frameWindow.frames * 1000) / elapsed;
  state.frameWindow.start = now;
  state.frameWindow.frames = 0;
  const totalBytes = state.parser.totalBytes;
  const sampleElapsed = Math.max(1, now - state.sample.at);
  state.stats.bytesPerSec = Math.max(0, ((totalBytes - state.sample.bytes) * 1000) / sampleElapsed);
  state.stats.totalBytes = totalBytes;
  state.sample = { at: now, bytes: totalBytes };
  updateStatsUI();
}

function disconnectToLogin() {
  if (state.phase === "login") return exitAccount();
  if (state.accountSession) {
    disconnectAccountDevice();
    return;
  }
  releaseAllInputs();
  closeSocket();
  resetDesktop();
  state.phase = "idle";
  state.everConnected = false;
  local.reconnectAttempt = 0;
  local.password = "";
  setConnecting(false);
  setStatus("未连接", "idle");
  hideOverlay();
  showLoginView();
  setLoginError("");
  els.password.value = "";
  focusPassword();
}

// ─────────────────────────── 键盘 / 鼠标 / 触摸输入 ───────────────────────────

function setKeyboardAvailable(available) {
  els.keyboardBtn.hidden = !manualKeyboard || !available;
  if (!available && document.activeElement === els.imeInput) els.imeInput.blur();
}

function focusDesktop() {
  if (state.phase !== "connected" || state.readOnly) return;
  const target = manualKeyboard ? els.screen : els.imeInput;
  if (document.activeElement !== target) target.focus({ preventScroll: true });
}

function focusPassword() {
  if (manualKeyboard) return;
  requestAnimationFrame(() => {
    try {
      els.password.focus();
      els.password.select();
    } catch {
      // ignore
    }
  });
}

function sendInput(event) {
  if (sendPayload(encodeInput(event)) && event.type !== "mouseMove") {
    state.recovery.expect(performance.now());
  }
}

function sendKey(scancode, extended, down) {
  if (state.phase !== "connected" || state.readOnly) return;
  if (down) state.stats.keysSent++;
  sendInput({ type: "key", scancode, extended, down });
}

function releaseAllInputs() {
  if (connection.ready && state.phase === "connected") {
    for (const [code, mapped] of state.pressedKeys) {
      sendInput({ type: "key", scancode: mapped.scancode, extended: mapped.extended, down: false });
      void code;
    }
    for (const [, pointer] of state.activePointers) {
      sendInput({ type: "mouseButton", button: pointer.button, down: false, x: pointer.x, y: pointer.y });
    }
  }
  clearInputState();
}

function clearInputState() {
  touch.reset();
  state.pressedKeys.clear();
  for (const pointerId of state.activePointers.keys()) {
    if (els.screen.hasPointerCapture?.(pointerId)) els.screen.releasePointerCapture(pointerId);
  }
  state.activePointers.clear();
  if (state.moveFrame) cancelAnimationFrame(state.moveFrame);
  state.moveFrame = 0;
  state.lastPointer = null;
}

let unicodeChain = Promise.resolve();
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function sendUnicodeText(text) {
  if (!text || state.phase !== "connected" || state.readOnly) return;
  const generation = state.connectionGeneration;
  // Linux host 用临时 keycode 映射注入 Unicode：按下与抬起之间留出时间，
  // 让被控端应用在映射仍有效时处理 KeyPress，否则 Tk/Qt 等会看到 NoSymbol。
  unicodeChain = unicodeChain.then(async () => {
    for (const ch of text) {
      if (!sessionActive(generation) || state.readOnly) break;
      if (ch === "\n" || ch === "\r") {
        sendKey(0x1c, false, true);
        await sleep(20);
        if (!sessionActive(generation)) break;
        sendKey(0x1c, false, false);
        await sleep(20);
        continue;
      }
      if (ch === "\t") {
        sendKey(0x0f, false, true);
        await sleep(20);
        if (!sessionActive(generation)) break;
        sendKey(0x0f, false, false);
        await sleep(20);
        continue;
      }
      const codepoint = ch.codePointAt(0);
      if (codepoint === undefined || codepoint < 0x20 || codepoint === 0x7f) continue;
      state.stats.unicodeSent++;
      sendInput({ type: "keyUnicode", codepoint, down: true });
      await sleep(30);
      if (!sessionActive(generation) || state.readOnly) break;
      sendInput({ type: "keyUnicode", codepoint, down: false });
      await sleep(20);
    }
  }).catch((error) => console.warn("Unicode 输入失败", error));
}

function keyboardCaptured() {
  if (state.phase !== "connected" || state.readOnly) return false;
  const active = document.activeElement;
  return active === els.imeInput || active === document.body || active === els.screen;
}

function onKeyDown(event) {
  if (!els.toolsShade.hidden) {
    if (event.key === "Escape") {
      event.preventDefault();
      setToolsOpen(false);
      els.toolsBtn.focus();
    }
    return;
  }
  if (!keyboardCaptured()) return;
  if (event.isComposing || state.composing || event.keyCode === 229) return;
  const mapped = scancodeForCode(event.code);
  if (!mapped) return;
  event.preventDefault();
  const already = state.pressedKeys.has(event.code);
  if (event.repeat && !already) return;
  if (!already) state.pressedKeys.set(event.code, mapped);
  if (!already || event.repeat) sendKey(mapped.scancode, mapped.extended, true);
}

function onKeyUp(event) {
  if (state.phase !== "connected" || state.readOnly) return;
  const mapped = state.pressedKeys.get(event.code);
  if (!mapped) return;
  event.preventDefault();
  state.pressedKeys.delete(event.code);
  sendKey(mapped.scancode, mapped.extended, false);
}

function pointerButton(button) {
  if (button === 0) return MOUSE_BUTTON.LEFT;
  if (button === 1) return MOUSE_BUTTON.MIDDLE;
  if (button === 2) return MOUSE_BUTTON.RIGHT;
  return MOUSE_BUTTON.LEFT;
}

function eventToRemote(event) {
  if (state.remoteW <= 0 || state.remoteH <= 0) return null;
  const rect = els.screen.getBoundingClientRect();
  if (rect.width <= 0 || rect.height <= 0) return null;
  const x = Math.floor(((event.clientX - rect.left) / rect.width) * state.remoteW);
  const y = Math.floor(((event.clientY - rect.top) / rect.height) * state.remoteH);
  return {
    x: Math.max(0, Math.min(state.remoteW - 1, x)),
    y: Math.max(0, Math.min(state.remoteH - 1, y)),
  };
}

function queueMouseMove(point) {
  state.lastPointer = point;
  if (state.moveFrame) return;
  const generation = state.connectionGeneration;
  state.moveFrame = requestAnimationFrame(() => {
    if (!sessionActive(generation)) return;
    state.moveFrame = 0;
    if (state.readOnly) return;
    const pointer = state.lastPointer;
    if (!pointer) return;
    sendInput({ type: "mouseMove", x: pointer.x, y: pointer.y });
  });
}

// 仅对真实的手指触摸解释手势。平板上的鼠标、触控笔和 MR 手柄仍走直接输入。
const isTouch = event => touchGestures && event.pointerType === "touch";
const touch = createTouchInput({
  beginPinch,
  move(event) {
    if (state.phase !== "connected" || state.readOnly) return;
    const point = eventToRemote(event);
    if (point) sendInput({ type: "mouseMove", ...point });
  },
  button(event, name, down) {
    if (state.phase !== "connected" || state.readOnly) return;
    const point = eventToRemote(event);
    const button = name === "right" ? MOUSE_BUTTON.RIGHT : MOUSE_BUTTON.LEFT;
    if (point) sendInput({ type: "mouseButton", button, down, ...point });
  },
  wheel(event, dx, dy) {
    if (state.phase !== "connected" || state.readOnly) return;
    const point = eventToRemote(event);
    if (point) sendInput({ type: "wheel", dx, dy, ...point });
  },
});

function onPointerDown(event) {
  if (state.phase !== "connected") return;
  if (state.readOnly && !(deviceType === "phone" && isTouch(event))) return;
  event.preventDefault();
  // 收起手机软键盘会重排画面，不能把这次落点按变化后的坐标发给远端。
  const dismissKeyboard = isTouch(event) && document.activeElement === els.imeInput;
  focusDesktop();
  if (dismissKeyboard && deviceType !== "phone") return;
  const point = eventToRemote(event);
  if (!point) return;
  try {
    (event.currentTarget || els.screen).setPointerCapture(event.pointerId);
  } catch {
    // ignore
  }
  if (isTouch(event)) return touch.down(event, dismissKeyboard || state.readOnly || event.target === els.stage);
  const button = pointerButton(event.button);
  state.activePointers.set(event.pointerId, { button, ...point });
  sendInput({ type: "mouseMove", x: point.x, y: point.y });
  sendInput({ type: "mouseButton", button, down: true, x: point.x, y: point.y });
}

function onPointerMove(event) {
  if (state.phase !== "connected") return;
  if (isTouch(event)) return touch.move(event);
  if (state.readOnly) return;
  const point = eventToRemote(event);
  if (!point) return;
  if (state.activePointers.has(event.pointerId)) {
    const active = state.activePointers.get(event.pointerId);
    active.x = point.x;
    active.y = point.y;
  }
  queueMouseMove(point);
}

function endPointer(event, cancelled = false) {
  if (isTouch(event)) return cancelled ? touch.cancel(event) : touch.up(event);
  const active = state.activePointers.get(event.pointerId);
  if (!active) return;
  state.activePointers.delete(event.pointerId);
  if (state.phase !== "connected" || state.readOnly) return;
  const point = (!cancelled && eventToRemote(event)) || active;
  sendInput({ type: "mouseButton", button: active.button, down: false, x: point.x, y: point.y });
  try {
    els.screen.releasePointerCapture(event.pointerId);
  } catch {
    // ignore
  }
}

function onWheel(event) {
  if (state.phase !== "connected" || state.readOnly) return;
  event.preventDefault();
  const point = eventToRemote(event);
  if (!point) return;
  const factor = event.deltaMode === 1 ? 33 : event.deltaMode === 2 ? 300 : 1;
  state.wheelAccum.x += event.deltaX * factor;
  state.wheelAccum.y += event.deltaY * factor;
  const stepsY = Math.max(-10, Math.min(10, Math.trunc(state.wheelAccum.y / 100)));
  const stepsX = Math.max(-10, Math.min(10, Math.trunc(state.wheelAccum.x / 100)));
  if (stepsY === 0 && stepsX === 0) return;
  state.wheelAccum.y -= stepsY * 100;
  state.wheelAccum.x -= stepsX * 100;
  sendInput({ type: "wheel", dx: stepsX, dy: -stepsY, x: point.x, y: point.y });
}

function onWindowBlur() {
  releaseAllInputs();
}

function onVisibilityChange() {
  const hidden = !!document.hidden;
  if (hidden) releaseAllInputs();
  const rate = state.rate;
  if (state.phase !== "connected" || !rate || rate.background === hidden) return;
  // Hide only throttles capture. A visible but unfocused window can still
  // be watched on a second monitor and should keep its normal cadence.
  rate.background = hidden;
  rate.pendingPing = null;
  rate.good = rate.bad = 0;
  rate.since = Date.now();
  sendPayload(encodeFrameRate(hidden ? 1 : rate.fps));
  if (!hidden) {
    state.frameWindow = { start: performance.now(), frames: 0 };
    ping();
    if (requestFullThrottled()) state.recovery.requested(performance.now());
    fitViewport();
  }
}

function onCompositionStart() {
  state.composing = state.phase === "connected" && !state.readOnly;
}

function onCompositionEnd(event) {
  if (state.accountSession && !state.composing) {
    els.imeInput.value = "";
    return;
  }
  state.composing = false;
  const text = event.data || els.imeInput.value;
  els.imeInput.value = "";
  sendUnicodeText(text);
}

function onImeInput() {
  if (state.composing) return;
  const text = els.imeInput.value;
  if (!text) return;
  els.imeInput.value = "";
  sendUnicodeText(text);
}

function sendClipboardText(text) {
  const payload = encodeClipboard(CLIPBOARD_KIND.SET, text);
  // 两种链路的被控端都按 UTF-8 字节数限制剪贴板。超限帧会导致整条会话关闭。
  if (payload.length > 256 * 1024 + 6) {
    showToast("剪贴板内容超过 256 KiB，请分段发送。");
    return false;
  }
  return sendPayload(payload);
}

function onImePaste(event) {
  if (state.phase !== "connected" || state.readOnly) return;
  const text = event.clipboardData?.getData("text/plain") || "";
  if (!text) return;
  event.preventDefault();
  if (sendClipboardText(text)) {
    showToast("已把本机剪贴板发送到远端，按 Ctrl+V 粘贴");
  }
}

async function sendLocalClipboard() {
  if (state.phase !== "connected") return;
  const generation = state.connectionGeneration;
  if (!navigator.clipboard?.readText) {
    showToast("当前浏览器不支持读取本机剪贴板，请改用 HTTPS 或 localhost");
    return;
  }
  try {
    const text = await navigator.clipboard.readText();
    if (!sessionActive(generation)) return;
    if (!text) {
      showToast("本机剪贴板为空");
      return;
    }
    if (sendClipboardText(text)) {
      showToast(`已发送本机剪贴板到远端（${Array.from(text).length} 字）`);
    }
  } catch {
    if (!sessionActive(generation)) return;
    showToast("浏览器拒绝读取剪贴板，请授予剪贴板权限后重试");
  }
}

async function getRemoteClipboard() {
  if (state.phase !== "connected") return;
  const generation = state.connectionGeneration;
  if (!state.lastRemoteClipboard) {
    showToast("远端剪贴板为空（可先在远端复制内容）");
    return;
  }
  if (!navigator.clipboard?.writeText) {
    showToast("当前浏览器不支持写入本机剪贴板，请改用 HTTPS 或 localhost");
    return;
  }
  try {
    await navigator.clipboard.writeText(state.lastRemoteClipboard);
    if (!sessionActive(generation)) return;
    showToast(`已把远端剪贴板复制到本机（${Array.from(state.lastRemoteClipboard).length} 字）`);
  } catch {
    if (!sessionActive(generation)) return;
    showToast("浏览器拒绝写入剪贴板，请授予剪贴板权限后重试");
  }
}

// ─────────────────────────── 全屏 / 显示器 / UI 事件 ───────────────────────────

function setToolsOpen(open) {
  els.toolsBtn.setAttribute("aria-expanded", String(open));
  els.toolsShade.hidden = !open;
}

async function toggleFullscreen() {
  try {
    if (!document.fullscreenElement) {
      await els.remoteView.requestFullscreen();
    } else {
      await document.exitFullscreen();
    }
  } catch (error) {
    showToast(`无法切换全屏：${error.message}`);
  }
}

function onFullscreenChange() {
  els.fullscreenBtn.textContent = document.fullscreenElement ? "退出全屏" : "全屏";
  requestAnimationFrame(fitViewport);
}

function onDisplayChange() {
  setToolsOpen(false);
  const index = Number(els.displaySelect.value);
  const display = state.displays.find((d) => d.index === index);
  if (!display) return;
  state.currentDisplay = index;
  if (state.phase === "connected") {
    releaseAllInputs();
    applyView(fitted);
    discardJpegs();
    resizeRemote(display.width, display.height);
    sendPayload(encodeSelectDisplay(index));
    state.lastFrameSeq = null;
    state.recovery.expect(performance.now(), 2500);
    showToast(`正在切换到显示器 ${index + 1}（${display.width}×${display.height}）`);
  }
}

// ─────────────────────────── 账号与设备 ───────────────────────────

// Web Storage 只记账号。浏览器密码管理器按来源工作，另核对应用目录，避免本页脚本填入同源其他应用的口令。
const loginScope = new URL("./", location.href).pathname;
const accountKey = "lrc-web-account:" + loginScope;
const credentialName = "LRC " + loginScope;
const managerHint = "请使用浏览器的密码管理器保存或填写密码。";
let fillGeneration = 0;
let filledAccount = "";

function rememberedAccount() {
  try { return localStorage.getItem(accountKey) || ""; } catch { return ""; }
}

function rememberNote(message = "") {
  els.rememberNote.textContent = message || "";
  els.rememberNote.hidden = !message;
}

function passwordManagerAvailable() {
  return globalThis.isSecureContext && typeof globalThis.PasswordCredential === "function"
    && typeof nav.credentials?.store === "function";
}

async function restoreLogin({ initial = false } = {}) {
  const generation = ++fillGeneration;
  filledAccount = "";
  const saved = rememberedAccount();
  els.forgetAccount.hidden = !saved;
  if (!initial) {
    // 登录失败或退出后只恢复账号，不能再自动填写口令。
    els.account.value = saved;
    els.password.value = "";
  } else if (!els.account.value && !els.password.value) {
    // 保留浏览器在网关信息请求完成前已填好的表单。
    els.account.value = saved;
  }
  els.rememberLogin.checked = !!saved && saved === els.account.value;
  rememberNote(els.rememberLogin.checked && !els.password.value ? managerHint : "");
  if (!initial || !els.rememberLogin.checked || els.password.value) return;
  if (!passwordManagerAvailable() || typeof nav.credentials.get !== "function") return;
  try {
    const credential = await nav.credentials.get({ password: true, mediation: "silent" });
    if (generation !== fillGeneration || !state.accountMode || state.phase !== "idle"
        || !els.rememberLogin.checked || els.account.value !== saved || saved !== rememberedAccount()
        || els.password.value || els.password.type !== "password") return;
    if (credential?.id !== saved || credential.name !== credentialName || !credential.password) return;
    els.password.value = credential.password;
    filledAccount = saved;
    rememberNote();
  } catch { /* 用户未授权静默填写，仍可使用浏览器原生表单填充。 */ }
}

function forgetAccount(clearFields) {
  fillGeneration++;
  let removed = true;
  try { localStorage.removeItem(accountKey); } catch { removed = false; }
  if (clearFields) {
    filledAccount = els.account.value = els.password.value = "";
    els.password.type = "password";
    els.togglePassword.textContent = "显示";
  }
  els.forgetAccount.hidden = removed;
  els.rememberLogin.checked = false;
  rememberNote(removed
    ? "已忘记本页账号。如需删除已保存的密码，请在浏览器密码管理器中移除。"
    : "无法清除保存的账号，请在浏览器中清理站点数据和已保存的密码。");
}

async function saveLogin(session) {
  const { account, credential } = session.pendingLogin;
  session.pendingLogin = null;
  let saved = false;
  try {
    localStorage.setItem(accountKey, account);
    saved = true;
  } catch { /* 站点存储与浏览器密码管理器可分别禁用。 */ }
  let stored = false;
  if (credential) {
    try {
      await nav.credentials.store(credential);
      stored = true;
    } catch { /* 密码管理器被禁用或用户拒绝。 */ }
  }
  if (state.accountSession !== session || state.phase !== "devices" || !els.deviceMessage.hidden) return;
  if (saved && stored) return;
  els.deviceMessage.textContent = (saved ? "已记住账号。" : "浏览器未允许本页记住账号。") + managerHint;
  els.deviceMessage.hidden = false;
}

function setLoginMode(account) {
  if (state.phase !== "idle") return;
  fillGeneration++;
  filledAccount = "";
  state.accountMode = account;
  els.accountMode.setAttribute("aria-pressed", String(account));
  els.localMode.setAttribute("aria-pressed", String(!account));
  els.accountLabel.hidden = els.account.hidden = els.accountHint.hidden = !account;
  els.rememberOptions.hidden = !account;
  els.loginForm.autocomplete = account ? "on" : "off";
  els.password.name = account ? "password" : "host-password";
  els.password.autocomplete = account ? "current-password" : "off";
  els.localHints.hidden = account;
  els.loginSubtitle.textContent = account ? "连接同一账号下的其他电脑" : "连接此网关配置的本机被控端";
  els.passwordLabel.textContent = account ? "账号密码" : "被控端密码";
  els.password.placeholder = account ? "输入 LRC 账号密码" : "输入 lrc-host 共享密码";
  els.password.type = "password";
  els.togglePassword.textContent = "显示";
  local.password = "";
  if (account && els.loginForm.hidden) restoreLogin({ initial: true });
  else els.password.value = "";
  setLoginError("");
  setConnecting(false);
}

let browserId;
function browserDeviceId() {
  if (browserId) return browserId;
  const key = "lrc-web-device-id";
  try {
    const saved = localStorage.getItem(key);
    if (/^[0-9a-f]{32}$/.test(saved)) return (browserId = saved);
  } catch { /* 隐私模式可能禁用存储。 */ }
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  browserId = Array.from(bytes, byte => byte.toString(16).padStart(2, "0")).join("");
  try { localStorage.setItem(key, browserId); } catch { /* 本页内复用。 */ }
  return browserId;
}

function exitAccount(message = "") {
  closeSocket();
  resetDesktop();
  if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
  state.accountSession = null;
  state.phase = "idle";
  state.everConnected = false;
  els.signedInAs.textContent = "";
  restoreLogin();
  els.deviceList.replaceChildren();
  els.deviceMessage.textContent = "";
  els.sessionTitle.textContent = els.loginTitle.textContent;
  setStatus("未连接");
  setConnecting(false);
  setLoginError(message);
  hideOverlay();
  showLoginView();
}

function sendAccount(command) {
  if (!state.accountSession) return false;
  if (connection.send(JSON.stringify(command))) return true;
  exitAccount("账号连接已断开，请重新登录。");
  return false;
}

const LOCAL_ICE_DETAIL = "WebRTC 通过浏览器所在电脑的指定网卡直连被控电脑。本机转发加密数据包，画面和输入不经过公网中继。";
const DEVICE_STATUS = {
  available: "可连接", preparing: "准备中", disabled: "未开启被控", busy: "使用中", offline: "离线",
};

function renderDevices() {
  const { devices } = state.accountSession;
  const focused = document.activeElement?.dataset?.deviceId;
  const count = devices.filter(device => device.status === "available").length;
  els.deviceCount.textContent = `${count} 台可连接 · 共 ${devices.length} 台`;
  els.emptyDevices.hidden = devices.length > 0;
  els.refreshBtn.disabled = false;
  els.refreshBtn.textContent = "刷新";
  els.deviceList.replaceChildren();
  for (const device of devices) {
    const row = document.createElement("li");
    row.dataset.status = device.status;
    const info = document.createElement("div");
    info.className = "device-info";
    const name = document.createElement("strong");
    name.textContent = device.name || device.id;
    const status = document.createElement("span");
    status.className = "device-status";
    status.textContent = DEVICE_STATUS[device.status] || "不可用";
    info.append(name, status);
    const button = document.createElement("button");
    button.type = "button";
    button.className = "primary";
    button.dataset.deviceId = device.id;
    button.textContent = "连接";
    button.setAttribute("aria-label", `连接 ${name.textContent}`);
    button.disabled = device.status !== "available";
    button.addEventListener("click", () => connectAccountDevice(device.id));
    row.append(info, button);
    els.deviceList.append(row);
    if (focused === device.id && !button.disabled) button.focus({ preventScroll: true });
  }
}

function showDevices(message = "", error = false) {
  const needsUpdate = state.accountSession.legacyHelper && state.accountSession.path !== "webrtc";
  els.helperUpdate.hidden = !needsUpdate || location.origin !== "https://118.24.79.47" || location.pathname !== "/lrc/";
  resetDesktop();
  if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
  state.accountSession.target = null;
  state.accountSession.path = "";
  state.accountSession.disconnectReason = "";
  state.phase = "devices";
  state.everConnected = false;
  setStatus("未连接");
  hideOverlay();
  els.remoteView.hidden = els.loginView.hidden = true;
  els.devicesView.hidden = false;
  els.deviceMessage.hidden = !message;
  els.deviceMessage.dataset.error = String(error);
  els.deviceMessage.textContent = message;
  renderDevices();
}

function connectAccountDevice(id) {
  if (state.phase !== "devices") return;
  const session = state.accountSession;
  const device = session.devices.find(item => item.id === id);
  if (device?.status !== "available") return;
  resetDesktop();
  session.target = device;
  session.requested = false;
  session.legacyHelper = false;
  session.localIce = false;
  session.directReason = "当前浏览器或网关未启用 WebRTC。";
  state.phase = "connecting";
  els.sessionTitle.textContent = device.name || device.id;
  els.disconnectBtn.textContent = "取消连接";
  showRemoteView();
  setStatus("连接中", "connecting");
  updateStatsUI();
  showOverlay("正在建立连接", `正在连接 ${els.sessionTitle.textContent}…`, { spinner: true });
  startDirect(session);
}

async function startDirect(session, previousAttempt = null) {
  const retry = previousAttempt !== null;
  const rtc = createDirect(rtcStun, {
    onHello(hello, attempt) {
      if (direct === rtc && state.phase === "connecting" && beginDesktop(hello)) {
        sendAccount({ type: "rtcconnected", attempt });
      }
    },
    onBytes(bytes) {
      if (direct !== rtc || session.path !== "webrtc") return;
      try { state.parser.feed(bytes); } catch (error) { handleProtocolError(error); }
    },
    onFailure(attempt, reason, checkTimedOut) {
      // send() 也可能同步失败。等待当前消息处理完，尤其是主动断开时的按键释放。
      queueMicrotask(() => {
        if (direct !== rtc) return;
        if (reason) session.directReason = reason;
        if (!retry && rtcRetry && checkTimedOut && state.phase === "connecting") {
          closeDirect();
          startDirect(session, attempt);
          return;
        }
        fallbackToGateway();
        sendAccount({ type: "rtcfailed", attempt });
      });
    },
  });
  const command = retry ? { type: "rtcretry", attempt: previousAttempt }
    : { type: "connect", target: session.target.id };
  if (rtc) {
    direct = rtc;
    session.directReason = retry ? "首次网络探测超时，重试未收到 WebRTC 应答。"
      : "未收到 WebRTC 应答，请检查被控端的 lrc-webrtc 助手和信令连接。";
    showOverlay(retry ? "正在重试浏览器直连" : "正在尝试浏览器直连", els.sessionTitle.textContent, { spinner: true });
    const offer = await rtc.offer();
    if (direct !== rtc) return;
    if (offer) command.offer = offer;
    else {
      session.directReason = "浏览器未能生成 WebRTC 连接请求。";
      closeDirect();
      showOverlay("正在通过网关连接", els.sessionTitle.textContent, { spinner: true });
    }
  }
  if (retry && !command.offer) {
    fallbackToGateway();
    sendAccount({ type: "rtcfailed", attempt: previousAttempt });
    return;
  }
  session.requested = true;
  if (!sendAccount(command)) return;
  connection.wait(35000, () => disconnectAccountDevice("连接超时，请稍后重试。"));
}

function fallbackToGateway() {
  if (state.accountSession.path === "webrtc") {
    state.accountSession.directReason = "浏览器与被控电脑的 WebRTC 直连已中断。";
  }
  releaseAllInputs();
  resetDesktop();
  state.accountSession.path = "";
  state.everConnected = false;
  state.phase = "connecting";
  updateStatsUI();
  els.disconnectBtn.textContent = "取消连接";
  setStatus("连接中", "connecting");
  showOverlay("正在通过网关连接", els.sessionTitle.textContent, { spinner: true });
  connection.wait(35000, () => disconnectAccountDevice("连接超时，请稍后重试。"));
}

function disconnectAccountDevice(reason = "") {
  if (!state.accountSession?.target || state.phase === "disconnecting") return;
  // ICE 收集时还没有向目录申请会话，可立即回到设备列表。
  if (!state.accountSession.requested) return showDevices(reason, !!reason);
  releaseAllInputs();
  resetDesktop();
  state.accountSession.disconnectReason = reason;
  state.phase = "disconnecting";
  els.disconnectBtn.disabled = true;
  setStatus("断开中", "warn");
  showOverlay("正在断开连接", "断开后将返回设备列表。", { spinner: true });
  if (!sendAccount({ type: "disconnect" })) return;
  // 同一条 WS 上的二进制帧没有设备 ID。等网关确认结束后才能切换电脑。
  connection.wait(15000, () => exitAccount("断开超时，请重新登录。"));
}

function beginDesktop({ version, width, height, rotation, path }) {
  if (version !== PROTO_VERSION_V1 || ![width, height].every(n => Number.isInteger(n) && n > 0 && n <= 16384)) {
    disconnectAccountDevice("远程桌面的版本或尺寸不受支持。");
    return false;
  }
  // 网关或被控端助手已完成账号握手。后续二进制流从 AuthResult 开始。
  state.accountSession.path = path;
  state.serverHello = { version, width, height, rotation };
  state.phase = "handshake";
  state.parser = new FrameParser(handleMessage);
  resizeRemote(width, height);
  return true;
}

function accountMessage(message) {
  const session = state.accountSession;
  switch (message.type) {
    case "pulse":
      // WebRTC media does not pass through the gateway. Use its live
      // network event when the browser coalesces the regular ping timer.
      if (session.path === "webrtc" && state.phase === "connected" &&
          Date.now() - state.rate.lastPing >= 1500) ping();
      break;
    case "devices":
      if (!Array.isArray(message.devices)) throw new Error("设备列表格式错误");
      session.devices = message.devices;
      if (state.phase === "login") {
        showDevices();
        if (session.pendingLogin) saveLogin(session);
      } else if (state.phase === "devices") renderDevices();
      break;
    case "rtcanswer":
      if (state.phase === "connecting" && session.requested && message.attempt) {
        session.legacyHelper = message.legacyHelper === true;
        session.directReason = "已收到 WebRTC 应答，直连未建立。请检查两端 UDP、VPN 分流及被控端状态。";
        direct?.accept(message.attempt, message.answer);
      }
      break;
    case "fallback":
      if (direct && session.requested) fallbackToGateway();
      break;
    case "connected":
      if (state.phase !== "connecting" || !session.requested) return;
      if (!["local_tcp", "direct_udp", "relay_udp"].includes(message.path)) throw new Error("未知网关链路");
      closeDirect();
      beginDesktop(message);
      break;
    case "path":
      if (session.path === "webrtc" && message.path === "webrtc" && message.localIce === true) {
        session.localIce = true;
        els.statsPath.title = LOCAL_ICE_DETAIL;
      }
      if (session.path === "webrtc" || session.path === "local_tcp") return;
      if (state.phase !== "connected" && state.phase !== "handshake") return;
      if (!["direct_udp", "relay_udp"].includes(message.path) || message.path === session.path) return;
      session.path = message.path;
      if (state.phase === "connected") startRateControl();
      break;
    case "ended":
      if (session.target) showDevices(session.disconnectReason || message.message || "连接已断开。", !!session.disconnectReason);
      break;
    case "error":
      if (message.fatal || state.phase === "login") exitAccount(message.message || "登录失败，请重试。");
      else showDevices(message.message || "操作失败，请重试。", true);
      break;
  }
}

function loginAccount(account, password) {
  fillGeneration++;
  filledAccount = "";
  state.phase = "login";
  state.accountSession = { devices: [], target: null, path: "" };
  if (els.rememberLogin.checked) {
    let credential = null;
    try {
      if (passwordManagerAvailable()) credential = new PasswordCredential({ id: account, name: credentialName, password });
    } catch { /* 仍可单独记住账号。 */ }
    state.accountSession.pendingLogin = { account, credential };
  }
  els.signedInAs.textContent = account;
  els.password.value = "";
  els.password.type = "password";
  els.togglePassword.textContent = "显示";
  try {
    connection.open("./ws/account", {
      onOpen() {
        sendAccount({ type: "login", account, password, deviceId: browserDeviceId() });
        password = "";
      },
      onClose() {
        exitAccount("账号连接已断开，请重新登录。");
      },
      onMessage(data) {
        try {
          if (typeof data === "string") accountMessage(JSON.parse(data));
          else if (data instanceof ArrayBuffer && state.parser && state.accountSession.path !== "webrtc") {
            state.parser.feed(new Uint8Array(data));
          }
        } catch {
          if (state.accountSession?.target) disconnectAccountDevice("远程桌面数据异常，请重新连接。");
          else exitAccount("账号网关响应异常，请重新登录。");
        }
      },
    });
    connection.wait(15000, () => exitAccount("登录超时，请重试。"));
  } catch {
    exitAccount("无法连接账号网关。");
  }
}

async function loadInfo() {
  try {
    const response = await fetch("./api/info", { cache: "no-store", signal: AbortSignal.timeout?.(5000) });
    if (!response.ok) return;
    const info = await response.json();
    if (info.title) {
      document.title = info.title;
      els.loginTitle.textContent = info.title;
      els.sessionTitle.textContent = info.title;
    }
    if (info.version) els.versionLabel.textContent = `v${info.version}`;
    if (info.accountEnabled === true && (globalThis.isSecureContext || location.protocol === "https:")) {
      rtcStun = info.rtcStun;
      rtcRetry = info.rtcRetry === true;
      if (typeof rtcStun === "string" && typeof RTCPeerConnection === "function") {
        els.accountHint.textContent = "账号密码将经此网关提交，请仅信任自己的网关。浏览器会优先直连，被控端可见你的网络地址。";
      }
      els.loginModes.hidden = false;
      setLoginMode(true);
    }
  } catch {
    // 信息接口失败不影响登录。
  } finally {
    if (!state.accountMode) setLoginMode(false);
    els.loginForm.hidden = false;
    els.localHints.hidden = state.accountMode;
  }
}

function bindEvents() {
  els.statsPath.addEventListener("click", () => showToast(els.statsPath.title, 5500));
  let savedMode;
  try { savedMode = localStorage.getItem(modeKey); } catch { /* 隐私模式 */ }
  setDeviceMode(savedMode);
  els.deviceMode.addEventListener("change", () => {
    setDeviceMode(els.deviceMode.value);
    try {
      if (els.deviceMode.value === "auto") localStorage.removeItem(modeKey);
      else localStorage.setItem(modeKey, els.deviceMode.value);
    } catch { /* 当前页面仍可切换 */ }
  });
  els.accountMode.addEventListener("click", () => {
    if (!els.loginModes.hidden && !state.accountMode) setLoginMode(true);
  });
  els.localMode.addEventListener("click", () => {
    if (state.accountMode) setLoginMode(false);
  });
  els.account.addEventListener("input", () => {
    fillGeneration++;
    if (filledAccount && filledAccount !== els.account.value) filledAccount = els.password.value = "";
    if (!els.forgetAccount.hidden && els.account.value !== rememberedAccount()) {
      els.rememberLogin.checked = false;
      rememberNote();
    }
  });
  els.password.addEventListener("input", () => {
    fillGeneration++;
    filledAccount = "";
  });
  els.rememberLogin.addEventListener("change", () => {
    fillGeneration++;
    if (!els.rememberLogin.checked && !els.forgetAccount.hidden) return forgetAccount(false);
    rememberNote(els.rememberLogin.checked && (passwordManagerAvailable()
      ? "密码由浏览器保管。登录成功后，如有提示，请选择保存。" : managerHint));
  });
  els.forgetAccount.addEventListener("click", () => forgetAccount(true));
  els.logoutBtn.addEventListener("click", () => {
    if (state.phase === "devices" && sendAccount({ type: "logout" })) exitAccount();
  });
  els.refreshBtn.addEventListener("click", () => {
    if (state.phase === "devices" && sendAccount({ type: "refresh" })) {
      els.refreshBtn.disabled = true;
      els.refreshBtn.textContent = "刷新中…";
      els.deviceMessage.hidden = true;
    }
  });
  els.loginForm.addEventListener("submit", (event) => {
    event.preventDefault();
    if (state.phase !== "idle") return;
    const account = els.account.value.trim();
    if (state.accountMode && !account) {
      setLoginError("请输入 LRC 账号");
      if (!manualKeyboard) els.account.focus();
      return;
    }
    const password = els.password.value;
    if (!password) {
      setLoginError(state.accountMode ? "请输入账号密码" : "请输入被控端密码");
      focusPassword();
      return;
    }
    setLoginError("");
    setConnecting(true);
    if (state.accountMode) loginAccount(account, password);
    else startConnect(password, { isReconnect: false });
  });
  els.togglePassword.addEventListener("click", () => {
    const hidden = els.password.type === "password";
    els.password.type = hidden ? "text" : "password";
    els.togglePassword.textContent = hidden ? "隐藏" : "显示";
    focusPassword();
  });
  els.disconnectBtn.addEventListener("click", disconnectToLogin);
  els.overlayBack.addEventListener("click", disconnectToLogin);
  els.overlayRetry.addEventListener("click", () => {
    if (!local.password) {
      disconnectToLogin();
      return;
    }
    local.reconnectAttempt = 0;
    startConnect(local.password, { isReconnect: true });
  });
  els.fullscreenBtn.hidden = !els.remoteView.requestFullscreen || document.fullscreenEnabled === false;
  els.fullscreenBtn.addEventListener("click", () => {
    setToolsOpen(false);
    return toggleFullscreen();
  });
  els.refreshScreen.addEventListener("click", () => {
    setToolsOpen(false);
    if (requestFullThrottled()) {
      state.recovery.requested(performance.now());
      showToast("已请求完整画面");
    }
    focusDesktop();
  });
  els.toolsBtn.addEventListener("click", () => setToolsOpen(els.toolsShade.hidden));
  els.zoomBtn.addEventListener("click", toggleZoom);
  els.toolsShade.addEventListener("click", () => setToolsOpen(false));
  els.keyboardBtn.addEventListener("click", () => {
    if (!manualKeyboard || state.phase !== "connected" || state.readOnly) return;
    setToolsOpen(false);
    // 必须在用户点击时同步聚焦，系统键盘才能打开。
    els.imeInput.focus({ preventScroll: true });
  });
  els.clipboardSend.addEventListener("click", () => {
    setToolsOpen(false);
    return sendLocalClipboard();
  });
  els.clipboardGet.addEventListener("click", () => {
    setToolsOpen(false);
    return getRemoteClipboard();
  });
  els.displaySelect.addEventListener("change", onDisplayChange);
  // 桌面保留输入法焦点，触屏和头显操作工具栏时退出文字输入并保留物理键盘控制。
  for (const button of [els.disconnectBtn, els.fullscreenBtn, els.zoomBtn, els.clipboardSend, els.clipboardGet]) {
    button.addEventListener("mousedown", (event) => {
      event.preventDefault();
      if (manualKeyboard) focusDesktop();
    });
  }
  const cancelPointer = event => endPointer(event, true);
  for (const [type, handle] of [
    ["pointerdown", onPointerDown], ["pointermove", onPointerMove],
    ["pointerup", event => endPointer(event)], ["pointercancel", cancelPointer],
    ["lostpointercapture", cancelPointer],
  ]) {
    els.screen.addEventListener(type, handle);
    // 手机竖屏时允许手指落在画面外的留白处，跳过从画布和浮层冒泡的事件。
    els.stage.addEventListener(type, event => {
      if (event.target === els.stage && deviceType === "phone" && isTouch(event)) handle(event);
    });
  }
  els.screen.addEventListener("wheel", onWheel, { passive: false });
  els.screen.addEventListener("contextmenu", (event) => event.preventDefault());
  els.screen.addEventListener("paste", onImePaste);
  els.imeInput.addEventListener("compositionstart", onCompositionStart);
  els.imeInput.addEventListener("compositionend", onCompositionEnd);
  els.imeInput.addEventListener("input", onImeInput);
  els.imeInput.addEventListener("paste", onImePaste);
  window.addEventListener("keydown", onKeyDown, { capture: true });
  window.addEventListener("keyup", onKeyUp, { capture: true });
  window.addEventListener("blur", onWindowBlur);
  document.addEventListener("visibilitychange", onVisibilityChange);
  document.addEventListener("fullscreenchange", onFullscreenChange);
  window.addEventListener("resize", syncViewport);
  // 仅跨过工具栏展开断点才重置菜单，避免收起软键盘时顺带关掉菜单。
  window.matchMedia?.("(min-width: 1024px)").addEventListener?.("change", () => setToolsOpen(false));
  window.visualViewport?.addEventListener("resize", syncViewport);
  if (typeof ResizeObserver === "function") {
    new ResizeObserver(() => fitViewport()).observe(els.stage);
  }
  window.addEventListener("beforeunload", closeSocket);
}

// 自动化验收 / 排障用的只读快照。
window.__lrcWeb = {
  snapshot() {
    return {
      detectedDevice, deviceType,
      view: { ...view },
      phase: state.phase,
      target: state.accountSession?.target?.id ?? null,
      path: state.accountSession?.path || (state.rate ? "tcp" : ""),
      targetFps: state.rate?.fps ?? null,
      jpegQueue: { active: state.jpeg.active, pending: state.jpeg.pending.size },
      everConnected: state.everConnected,
      remoteW: state.remoteW,
      remoteH: state.remoteH,
      blockSize: state.blockSize,
      blocksX: state.blocksX,
      blocksY: state.blocksY,
      hostCaps: state.hostCaps,
      displays: state.displays,
      currentDisplay: state.currentDisplay,
      readOnly: state.readOnly,
      stats: { ...state.stats },
      cursor: { x: state.cursor.x, y: state.cursor.y, visible: state.cursor.visible, hasShape: !!state.cursor.shape },
      clipboard: state.lastRemoteClipboard,
      overlayHidden: els.overlay.hidden,
      statusText: els.statusText.textContent,
    };
  },
  connect(password) { startConnect(password, { isReconnect: false }); },
  disconnect() { disconnectToLogin(); },
  sendUnicode(text) { sendUnicodeText(text); },
};

loadInfo();
bindEvents();
updateStatsUI();
fitViewport();
