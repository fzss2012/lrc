// lrc Web 端远程桌面浏览器客户端。
// 通过网关的 /ws 直接说 lrc v1 块模式协议：握手鉴权 → 收 VideoFrame → 解码绘制 → 输入回传。

import {
  MSG, FEATURE, CODEC, CODEC_BITS, FRAME_FLAG, MOUSE_BUTTON, CLIPBOARD_KIND, PROTO_VERSION_V1,
  encodeClientHello, encodeAuthRequest, encodeClientCaps, encodeInput, encodeVideoAck,
  encodeRequestFull, encodeSelectDisplay, encodeFrameRate, encodeClipboard, encodePing, encodePong,
  decodeServerHello, decodeAuthResult, decodeCaps, decodeVideoFrame, decodeCursorShape,
  decodeCursorPos, decodeDisplayList, decodeCaptureRect, decodeClipboard, decodePong, decodeVideoAu,
  FrameParser, randomBytes, hmacSha256, bgraToRgba, bgraToRgbaWithAlpha,
} from "./lrc.js";
import { decompress as zstdDecompress } from "./zstd.js";
import { scancodeForCode } from "./keymap.js";

const $ = (id) => document.getElementById(id);
const els = {
  loginView: $("loginView"),
  remoteView: $("remoteView"),
  loginForm: $("loginForm"),
  loginTitle: $("loginTitle"),
  password: $("password"),
  togglePassword: $("togglePassword"),
  connectBtn: $("connectBtn"),
  loginError: $("loginError"),
  versionLabel: $("versionLabel"),
  sessionTitle: $("sessionTitle"),
  statusPill: $("statusPill"),
  statusText: $("statusText"),
  displaySelect: $("displaySelect"),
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
  statsRtt: $("statsRtt"),
  statsMode: $("statsMode"),
  statsBytes: $("statsBytes"),
  statsCodec: $("statsCodec"),
  statsResolution: $("statsResolution"),
};

const screenCtx = els.screen.getContext("2d");
const cursorCtx = els.cursorLayer.getContext("2d");
const textEncoder = new TextEncoder();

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

const state = {
  ws: null,
  parser: null,
  phase: "idle", // idle | connecting | handshake | connected | reconnecting | error
  password: "",
  everConnected: false,
  intentionalClose: false,
  reconnectAttempt: 0,
  reconnectTimer: null,
  handshakeTimer: null,
  pingTimer: null,
  statsTimer: null,
  clientId: null,
  nonceC: null,
  serverHello: null,
  hostCaps: null,
  readOnly: false,
  displays: [],
  currentDisplay: 0,
  remoteW: 0,
  remoteH: 0,
  blockSize: 64,
  blocksX: 0,
  blocksY: 0,
  lastFrameSeq: null,
  lastFullRequestAt: 0,
  tokenCounter: 0,
  blockTokens: new Map(),
  ackBase: 0,
  frameWindow: { start: 0, frames: 0 },
  sample: { at: 0, bytes: 0 },
  stats: {
    frames: 0, fullFrames: 0, blocks: 0, jpeg: 0, lossless: 0, raw: 0, decodeErrors: 0,
    fps: 0, bytesPerSec: 0, totalBytes: 0, rtt: null, unicodeSent: 0, keysSent: 0,
  },
  cursor: { shape: null, shapeCanvas: null, x: 0, y: 0, visible: false, drawn: null },
  pressedKeys: new Map(),
  activePointers: new Map(),
  lastPointer: null,
  moveFrame: 0,
  wheelAccum: { x: 0, y: 0 },
  composing: false,
  lastRemoteClipboard: "",
  toastTimer: null,
  connectionGeneration: 0,
};

// ─────────────────────────── 工具函数 ───────────────────────────

function wsOpen() {
  return state.ws !== null && state.ws.readyState === WebSocket.OPEN;
}

function sendPayload(payload) {
  if (!wsOpen()) return false;
  try {
    state.ws.send(frameMessage(payload));
    return true;
  } catch {
    return false;
  }
}

function frameMessage(payload) {
  const out = new Uint8Array(4 + payload.length);
  new DataView(out.buffer).setUint32(0, payload.length, true);
  out.set(payload, 4);
  return out;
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
  els.connectBtn.disabled = connecting;
  els.connectBtn.textContent = connecting ? "连接中…" : "连接远程桌面";
}

function showLoginView() {
  els.loginView.hidden = false;
  els.remoteView.hidden = true;
}

function showRemoteView() {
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

function clearTimers() {
  for (const key of ["handshakeTimer", "reconnectTimer", "pingTimer", "statsTimer"]) {
    const handle = state[key];
    if (handle) {
      clearTimeout(handle);
      clearInterval(handle);
      state[key] = null;
    }
  }
}

function closeSocket() {
  state.blockTokens.clear();
  const ws = state.ws;
  state.ws = null;
  if (!ws) return;
  try {
    ws.onopen = null;
    ws.onmessage = null;
    ws.onclose = null;
    ws.onerror = null;
    ws.close();
  } catch {
    // ignore
  }
}

// ─────────────────────────── 画面尺寸 / 视口适配 ───────────────────────────

function clearScreen() {
  state.blockTokens.clear();
  if (state.remoteW <= 0 || state.remoteH <= 0) return;
  screenCtx.fillStyle = "#000";
  screenCtx.fillRect(0, 0, state.remoteW, state.remoteH);
}

function resizeRemote(width, height) {
  if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0) return;
  if (width > 16384 || height > 16384) return;
  if (state.remoteW === width && state.remoteH === height) return;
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
  const availW = Math.max(1, stage.clientWidth - 16);
  const availH = Math.max(1, stage.clientHeight - 16);
  const width = state.remoteW > 0 ? state.remoteW : 16;
  const height = state.remoteH > 0 ? state.remoteH : 9;
  const scale = Math.min(availW / width, availH / height);
  const cssW = Math.max(1, Math.floor(width * scale));
  const cssH = Math.max(1, Math.floor(height * scale));
  els.viewport.style.width = `${cssW}px`;
  els.viewport.style.height = `${cssH}px`;
}

function updateStatsUI() {
  const stats = state.stats;
  els.statsFps.textContent = `${stats.fps.toFixed(0)} FPS`;
  els.statsRtt.textContent = stats.rtt === null ? "RTT —" : `RTT ${Math.round(stats.rtt)} ms`;
  els.statsMode.textContent = state.readOnly ? "块模式 · 仅观看" : "块模式";
  els.statsBytes.textContent = `${formatBytes(stats.totalBytes)} · ${formatRate(stats.bytesPerSec)}`;
  els.statsCodec.textContent = `JPEG ${stats.jpeg} · 无损 ${stats.lossless} · RAW ${stats.raw}${stats.decodeErrors ? ` · 错误 ${stats.decodeErrors}` : ""}`;
  els.statsResolution.textContent = state.remoteW > 0 ? `${state.remoteW}×${state.remoteH}` : "—";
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
  if (state.phase !== "connected") return;
  const now = performance.now();
  if (now - state.lastFullRequestAt < 800) return;
  state.lastFullRequestAt = now;
  sendPayload(encodeRequestFull());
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

async function decodeJpegBlock(data, x, y, idx) {
  const token = ++state.tokenCounter;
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
    if (state.lastFrameSeq !== null && frame.seq !== ((state.lastFrameSeq + 1) >>> 0)) {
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
    state.blockTokens.clear();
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
      state.blockTokens.delete(entry.idx);
      state.stats.blocks++;
      if (entry.codec === CODEC.LOSSLESS) {
        decodeLosslessBlock(entry.data, x, y);
      } else if (entry.codec === CODEC.JPEG) {
        decodeJpegBlock(entry.data, x, y, entry.idx);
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
  const ws = state.ws;
  const key = textEncoder.encode(state.password);
  const message = new Uint8Array(32);
  message.set(state.nonceC, 0);
  message.set(hello.nonceS, 16);
  hmacSha256(key, message).then((mac) => {
    if (state.ws !== ws || state.phase !== "handshake") return;
    sendPayload(encodeAuthRequest(mac));
  }).catch((error) => {
    if (state.ws === ws) failAuth(`握手计算失败：${error.message}`);
  });
}

function handleAuthResult(payload) {
  const result = decodeAuthResult(payload);
  if (!result.ok) {
    failAuth(AUTH_REASONS[result.reason] || `认证失败（reason=${result.reason}）`);
    return;
  }
  if (state.handshakeTimer) {
    clearTimeout(state.handshakeTimer);
    state.handshakeTimer = null;
  }
  // 两端 host 均从成功的 AuthResult（含本条）开始累计发送的 payload。
  state.ackBase = state.parser.payloadBytes - payload.length;
  state.everConnected = true;
  state.reconnectAttempt = 0;
  state.phase = "connected";
  hideOverlay();
  setStatus("已连接", "ok");
  sendPayload(encodeClientCaps(CLIENT_CAPS));
  sendPayload(encodeFrameRate(60));
  startTimers();
  updateStatsUI();
  focusKeyboard();
}

function handleHostCaps(payload) {
  const caps = decodeCaps(payload);
  state.hostCaps = caps;
  state.readOnly = (caps.features & FEATURE.VIEW_ONLY) !== 0;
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
    state.blockTokens.clear();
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
  if (navigator.clipboard?.writeText) {
    navigator.clipboard.writeText(clip.text).then(() => {
      showToast(`远端剪贴板已同步到本机（${chars} 字）`);
    }).catch(() => {
      showToast("远端剪贴板已更新，可点击「取回剪贴板」");
    });
  } else {
    showToast("远端剪贴板已更新，可点击「取回剪贴板」");
  }
}

function handleMessage(payload) {
  if (payload.length === 0) return;
  const type = payload[0];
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
      state.stats.rtt = Math.max(0, Date.now() - decodePong(payload).ts);
      updateStatsUI();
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
  closeSocket();
  clearTimers();
  state.phase = "error";
  state.intentionalClose = true;
  setStatus("已结束", "warn");
  showOverlay("对方已结束会话", "被控端结束了本次远程桌面会话。", { spinner: false, retry: false, back: true });
}

function handleProtocolError(error) {
  console.error("协议错误", error);
  if (state.everConnected) {
    scheduleReconnect("协议错误：" + (error?.message || error));
  } else {
    showLoginError("握手失败：" + (error?.message || error));
  }
}

// ─────────────────────────── 连接生命周期 ───────────────────────────

function failAuth(message) {
  closeSocket();
  clearTimers();
  state.phase = "idle";
  state.everConnected = false;
  state.reconnectAttempt = 0;
  state.readOnly = false;
  state.password = "";
  setConnecting(false);
  setStatus("未连接", "idle");
  hideOverlay();
  showLoginView();
  setLoginError(message);
  focusPassword();
}

function handleHandshakeFailure(message) {
  if (state.handshakeTimer) {
    clearTimeout(state.handshakeTimer);
    state.handshakeTimer = null;
  }
  if (state.everConnected) {
    closeSocket();
    scheduleReconnect(message);
  } else {
    failAuth(message);
  }
}

function showLoginError(message) {
  closeSocket();
  clearTimers();
  state.phase = "idle";
  state.everConnected = false;
  state.reconnectAttempt = 0;
  state.readOnly = false;
  setConnecting(false);
  setStatus("未连接", "idle");
  hideOverlay();
  showLoginView();
  setLoginError(message);
  els.password.value = state.password;
  focusPassword();
}

function scheduleReconnect(reason) {
  closeSocket();
  clearTimers();
  if (state.reconnectAttempt >= RECONNECT_DELAYS.length) {
    state.phase = "error";
    setStatus("连接断开", "error");
    showOverlay("无法重新连接", reason || "重试次数已用完，请检查被控端后重试。", { spinner: false, retry: true, back: true });
    return;
  }
  const delay = RECONNECT_DELAYS[state.reconnectAttempt];
  state.reconnectAttempt += 1;
  state.phase = "reconnecting";
  setStatus("重连中", "warn");
  showOverlay("连接已断开", reason ? `${reason}；正在重新连接（第 ${state.reconnectAttempt}/${RECONNECT_DELAYS.length} 次）…` : `正在重新连接（第 ${state.reconnectAttempt}/${RECONNECT_DELAYS.length} 次）…`, { spinner: true });
  state.reconnectTimer = setTimeout(() => {
    state.reconnectTimer = null;
    startConnect(state.password, { isReconnect: true });
  }, delay);
}

function startConnect(password, { isReconnect = false } = {}) {
  releaseAllInputs();
  closeSocket();
  clearTimers();
  if (!isReconnect) {
    state.everConnected = false;
    state.reconnectAttempt = 0;
  }
  state.password = password;
  state.intentionalClose = false;
  state.phase = "connecting";
  state.connectionGeneration += 1;
  state.clientId = randomBytes(16);
  state.nonceC = randomBytes(16);
  state.parser = new FrameParser(handleMessage);
  state.serverHello = null;
  state.hostCaps = null;
  state.readOnly = false;
  state.displays = [];
  state.currentDisplay = 0;
  state.remoteW = 0;
  state.remoteH = 0;
  state.lastFrameSeq = null;
  state.lastFullRequestAt = 0;
  state.ackBase = 0;
  state.frameWindow = { start: performance.now(), frames: 0 };
  state.sample = { at: performance.now(), bytes: 0 };
  state.stats = {
    frames: 0, fullFrames: 0, blocks: 0, jpeg: 0, lossless: 0, raw: 0, decodeErrors: 0,
    fps: 0, bytesPerSec: 0, totalBytes: 0, rtt: null, unicodeSent: 0, keysSent: 0,
  };
  state.cursor = { shape: null, shapeCanvas: null, x: 0, y: 0, visible: false, drawn: null };
  state.pressedKeys.clear();
  state.activePointers.clear();
  state.lastPointer = null;
  state.wheelAccum = { x: 0, y: 0 };
  state.composing = false;
  state.lastRemoteClipboard = "";
  els.imeInput.value = "";
  els.displaySelect.hidden = true;
  els.displaySelect.innerHTML = "";
  cursorCtx.clearRect(0, 0, els.cursorLayer.width, els.cursorLayer.height);
  setLoginError("");
  showRemoteView();
  showOverlay("正在连接", isReconnect ? "正在重新连接被控端…" : "正在与被控端握手…", { spinner: true });
  setStatus(isReconnect ? "重连中" : "连接中", isReconnect ? "warn" : "connecting");
  updateStatsUI();
  const scheme = location.protocol === "https:" ? "wss:" : "ws:";
  let ws;
  try {
    ws = new WebSocket(`${scheme}//${location.host}/ws`);
  } catch (error) {
    showLoginError(`无法创建 WebSocket：${error.message}`);
    return;
  }
  ws.binaryType = "arraybuffer";
  state.ws = ws;
  ws.onopen = () => {
    if (state.ws !== ws) return;
    state.phase = "handshake";
    sendPayload(encodeClientHello({ clientId: state.clientId, nonceC: state.nonceC, version: PROTO_VERSION_V1 }));
    state.handshakeTimer = setTimeout(() => {
      if (state.ws === ws) handleHandshakeFailure("握手超时：被控端没有在 10 秒内完成认证");
    }, HANDSHAKE_TIMEOUT_MS);
  };
  ws.onmessage = (event) => {
    if (state.ws !== ws) return;
    if (event.data instanceof ArrayBuffer) {
      const chunk = new Uint8Array(event.data);
      try {
        state.parser.feed(chunk);
      } catch (error) {
        handleProtocolError(error);
      }
    }
  };
  ws.onclose = () => {
    if (state.ws !== ws) return;
    handleSocketClosed();
  };
  ws.onerror = () => {};
}

function handleSocketClosed() {
  state.ws = null;
  if (state.handshakeTimer) {
    clearTimeout(state.handshakeTimer);
    state.handshakeTimer = null;
  }
  if (state.intentionalClose || state.phase === "idle" || state.phase === "error") return;
  if (state.everConnected) {
    scheduleReconnect("连接被中断");
  } else {
    showLoginError("无法连接被控端或网关，请确认 lrc-host 与 lrc-web 正在运行");
  }
}

function startTimers() {
  if (state.pingTimer) clearInterval(state.pingTimer);
  if (state.statsTimer) clearInterval(state.statsTimer);
  state.pingTimer = setInterval(() => {
    if (state.phase === "connected") sendPayload(encodePing(Date.now()));
  }, 1000);
  state.statsTimer = setInterval(tickStats, 500);
}

function tickStats() {
  if (state.phase !== "connected" || !state.parser) return;
  const now = performance.now();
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
  state.intentionalClose = true;
  releaseAllInputs();
  closeSocket();
  clearTimers();
  state.phase = "idle";
  state.everConnected = false;
  state.reconnectAttempt = 0;
  state.password = "";
  state.readOnly = false;
  state.pressedKeys.clear();
  state.activePointers.clear();
  state.stats.fps = 0;
  setConnecting(false);
  setStatus("未连接", "idle");
  hideOverlay();
  showLoginView();
  setLoginError("");
  els.password.value = "";
  focusPassword();
}

// ─────────────────────────── 键盘 / 鼠标 / 触摸输入 ───────────────────────────

function focusKeyboard() {
  if (state.phase !== "connected") return;
  try {
    els.imeInput.focus({ preventScroll: true });
  } catch {
    els.imeInput.focus();
  }
}

function focusPassword() {
  requestAnimationFrame(() => {
    try {
      els.password.focus();
      els.password.select();
    } catch {
      // ignore
    }
  });
}

function sendKey(scancode, extended, down) {
  if (state.phase !== "connected" || state.readOnly) return;
  if (down) state.stats.keysSent++;
  sendPayload(encodeInput({ type: "key", scancode, extended, down }));
}

function releaseAllInputs() {
  if (wsOpen()) {
    for (const [code, mapped] of state.pressedKeys) {
      sendPayload(encodeInput({ type: "key", scancode: mapped.scancode, extended: mapped.extended, down: false }));
      void code;
    }
    for (const [, pointer] of state.activePointers) {
      sendPayload(encodeInput({ type: "mouseButton", button: pointer.button, down: false, x: pointer.x, y: pointer.y }));
    }
  }
  state.pressedKeys.clear();
  state.activePointers.clear();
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
      if (state.connectionGeneration !== generation || state.phase !== "connected" || state.readOnly) break;
      if (ch === "\n" || ch === "\r") {
        sendKey(0x1c, false, true);
        await sleep(20);
        sendKey(0x1c, false, false);
        await sleep(20);
        continue;
      }
      if (ch === "\t") {
        sendKey(0x0f, false, true);
        await sleep(20);
        sendKey(0x0f, false, false);
        await sleep(20);
        continue;
      }
      const codepoint = ch.codePointAt(0);
      if (codepoint === undefined || codepoint < 0x20 || codepoint === 0x7f) continue;
      state.stats.unicodeSent++;
      sendPayload(encodeInput({ type: "keyUnicode", codepoint, down: true }));
      await sleep(30);
      sendPayload(encodeInput({ type: "keyUnicode", codepoint, down: false }));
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
  if (!keyboardCaptured()) return;
  if (event.isComposing || state.composing || event.keyCode === 229) return;
  const mapped = scancodeForCode(event.code);
  if (!mapped) return;
  event.preventDefault();
  const already = state.pressedKeys.has(event.code);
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
  state.moveFrame = requestAnimationFrame(() => {
    state.moveFrame = 0;
    if (state.phase !== "connected" || state.readOnly) return;
    const pointer = state.lastPointer;
    if (!pointer) return;
    sendPayload(encodeInput({ type: "mouseMove", x: pointer.x, y: pointer.y }));
  });
}

function onPointerDown(event) {
  if (state.phase !== "connected" || state.readOnly) return;
  event.preventDefault();
  focusKeyboard();
  const point = eventToRemote(event);
  if (!point) return;
  try {
    els.screen.setPointerCapture(event.pointerId);
  } catch {
    // ignore
  }
  const button = pointerButton(event.button);
  state.activePointers.set(event.pointerId, { button, ...point });
  sendPayload(encodeInput({ type: "mouseMove", x: point.x, y: point.y }));
  sendPayload(encodeInput({ type: "mouseButton", button, down: true, x: point.x, y: point.y }));
}

function onPointerMove(event) {
  if (state.phase !== "connected" || state.readOnly) return;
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
  const active = state.activePointers.get(event.pointerId);
  if (!active) return;
  state.activePointers.delete(event.pointerId);
  if (state.phase !== "connected" || state.readOnly) return;
  const point = eventToRemote(event) || { x: active.x, y: active.y };
  void cancelled;
  sendPayload(encodeInput({ type: "mouseButton", button: active.button, down: false, x: point.x, y: point.y }));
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
  sendPayload(encodeInput({ type: "wheel", dx: stepsX, dy: -stepsY, x: point.x, y: point.y }));
}

function onWindowBlur() {
  releaseAllInputs();
}

function onVisibilityChange() {
  if (document.hidden) releaseAllInputs();
}

function onCompositionStart() {
  state.composing = true;
}

function onCompositionEnd(event) {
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

function onImePaste(event) {
  const text = event.clipboardData?.getData("text/plain") || "";
  if (!text) return;
  event.preventDefault();
  if (sendPayload(encodeClipboard(CLIPBOARD_KIND.SET, text))) {
    showToast("已把本机剪贴板发送到远端，按 Ctrl+V 粘贴");
  }
}

async function sendLocalClipboard() {
  if (state.phase !== "connected") return;
  if (!navigator.clipboard?.readText) {
    showToast("当前浏览器不支持读取本机剪贴板，请改用 HTTPS 或 localhost");
    return;
  }
  try {
    const text = await navigator.clipboard.readText();
    if (!text) {
      showToast("本机剪贴板为空");
      return;
    }
    if (sendPayload(encodeClipboard(CLIPBOARD_KIND.SET, text))) {
      showToast(`已发送本机剪贴板到远端（${Array.from(text).length} 字）`);
    }
  } catch {
    showToast("浏览器拒绝读取剪贴板，请授予剪贴板权限后重试");
  }
}

async function getRemoteClipboard() {
  if (state.phase !== "connected") return;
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
    showToast(`已把远端剪贴板复制到本机（${Array.from(state.lastRemoteClipboard).length} 字）`);
  } catch {
    showToast("浏览器拒绝写入剪贴板，请授予剪贴板权限后重试");
  }
}

// ─────────────────────────── 全屏 / 显示器 / UI 事件 ───────────────────────────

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
  const index = Number(els.displaySelect.value);
  const display = state.displays.find((d) => d.index === index);
  if (!display) return;
  state.currentDisplay = index;
  if (state.phase === "connected") {
    state.blockTokens.clear();
    resizeRemote(display.width, display.height);
    sendPayload(encodeSelectDisplay(index));
    state.lastFrameSeq = null;
    showToast(`正在切换到显示器 ${index + 1}（${display.width}×${display.height}）`);
  }
}

async function loadInfo() {
  try {
    const response = await fetch("/api/info", { cache: "no-store" });
    if (!response.ok) return;
    const info = await response.json();
    if (info.title) {
      document.title = info.title;
      els.loginTitle.textContent = info.title;
      els.sessionTitle.textContent = info.title;
    }
    if (info.version) els.versionLabel.textContent = `v${info.version}`;
  } catch {
    // 信息接口失败不影响登录。
  }
}

function bindEvents() {
  els.loginForm.addEventListener("submit", (event) => {
    event.preventDefault();
    const password = els.password.value;
    if (!password) {
      setLoginError("请输入被控端密码");
      focusPassword();
      return;
    }
    setLoginError("");
    setConnecting(true);
    startConnect(password, { isReconnect: false });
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
    if (!state.password) {
      disconnectToLogin();
      return;
    }
    state.reconnectAttempt = 0;
    startConnect(state.password, { isReconnect: true });
  });
  els.fullscreenBtn.addEventListener("click", toggleFullscreen);
  els.clipboardSend.addEventListener("click", sendLocalClipboard);
  els.clipboardGet.addEventListener("click", getRemoteClipboard);
  els.displaySelect.addEventListener("change", onDisplayChange);
  // 工具栏按钮不抢走隐藏输入框的焦点，点击后仍能继续用键盘控制远端。
  for (const button of [els.disconnectBtn, els.fullscreenBtn, els.clipboardSend, els.clipboardGet]) {
    button.addEventListener("mousedown", (event) => event.preventDefault());
  }
  els.screen.addEventListener("pointerdown", onPointerDown);
  els.screen.addEventListener("pointermove", onPointerMove);
  els.screen.addEventListener("pointerup", (event) => endPointer(event, false));
  els.screen.addEventListener("pointercancel", (event) => endPointer(event, true));
  els.screen.addEventListener("lostpointercapture", (event) => endPointer(event, true));
  els.screen.addEventListener("wheel", onWheel, { passive: false });
  els.screen.addEventListener("contextmenu", (event) => event.preventDefault());
  els.viewport.addEventListener("pointerdown", () => {
    if (state.phase === "connected") focusKeyboard();
  });
  els.imeInput.addEventListener("compositionstart", onCompositionStart);
  els.imeInput.addEventListener("compositionend", onCompositionEnd);
  els.imeInput.addEventListener("input", onImeInput);
  els.imeInput.addEventListener("paste", onImePaste);
  window.addEventListener("keydown", onKeyDown, { capture: true });
  window.addEventListener("keyup", onKeyUp, { capture: true });
  window.addEventListener("blur", onWindowBlur);
  document.addEventListener("visibilitychange", onVisibilityChange);
  document.addEventListener("fullscreenchange", onFullscreenChange);
  window.addEventListener("resize", fitViewport);
  if (typeof ResizeObserver === "function") {
    new ResizeObserver(() => fitViewport()).observe(els.stage);
  }
  window.addEventListener("beforeunload", () => {
    state.intentionalClose = true;
    closeSocket();
  });
}

// 自动化验收 / 排障用的只读快照。
window.__lrcWeb = {
  snapshot() {
    return {
      phase: state.phase,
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
