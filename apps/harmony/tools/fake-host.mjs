#!/usr/bin/env node
/**
 * 假被控端（Node，PC 侧）—— 用来在没有 Rust lrc-host 的情况下验证鸿蒙主控端。
 *
 * 与 fake-controller.mjs 互为镜像：它注册房间（host 角色）、等主控端接入、做**服务端握手**，
 * 然后按 lrc 协议推画面。支持：
 *   - 块级差分帧（LOSSLESS mode 1：64×64 块，zstd(BGRA)），用 Node 内置 zstd
 *   - 窗口模式：WINDOW_LIST / SELECT_WINDOW / CAPTURE_RECT
 *   - 远端光标 CURSOR_POS
 *   - PING/PONG、VIDEO_ACK、INPUT_EVENT（打印回来）
 *
 * 用法：
 *   node tools/fake-host.mjs --signal 118.24.79.47:7801 --room 9001 --password 1234 \\
 *        --width 640 --height 360 --fps 10 --windows
 */
import { createSocket } from 'node:dgram';
import { createHmac, randomBytes, timingSafeEqual } from 'node:crypto';
import { zstdCompressSync } from 'node:zlib';

const args = process.argv.slice(2);
function opt(name, def) {
  const i = args.indexOf('--' + name);
  return i >= 0 && i + 1 < args.length ? args[i + 1] : def;
}
const flag = (name) => args.includes('--' + name);

const SIGNAL = opt('signal', '127.0.0.1:7801');
const ROOM = Number(opt('room', '9001'));
const PASSWORD = opt('password', '1234');
const WIDTH = Number(opt('width', '320'));
const HEIGHT = Number(opt('height', '180'));
const FPS = Number(opt('fps', '5'));
const USE_WINDOWS = flag('windows');
const MTU = 1200;
const BLOCK = 64;

const [sigHost, sigPort] = [SIGNAL.slice(0, SIGNAL.lastIndexOf(':')), Number(SIGNAL.slice(SIGNAL.lastIndexOf(':') + 1))];
const log = (...a) => console.log('[fake-host]', ...a);
const nowMs = () => Date.now();
const seqLt = (a, b) => ((a - b) | 0) < 0;

// ---------------- 信令 ----------------
const REGISTER = 0x01, REGISTER_OK = 0x81, PEER_WANTS = 0x83, KEEPALIVE = 0x03;
const RELAY_OUT = 0x10, RELAY_IN = 0x90;
const ROLE_HOST = 1;

function registerMsg(room, role) {
  const b = Buffer.alloc(6); b[0] = REGISTER; b.writeUInt32LE(room, 1); b[5] = role; return b;
}
function keepaliveMsg(room, tag) {
  const b = Buffer.alloc(9); b[0] = KEEPALIVE; b.writeUInt32LE(room, 1); b.writeUInt32LE(tag, 5); return b;
}
function decodeSignal(buf) {
  const t = buf[0];
  if (t === REGISTER_OK) return { type: 'register_ok', room: buf.readUInt32LE(1), tag: buf.readUInt32LE(5) };
  if (t === PEER_WANTS) {
    const room = buf.readUInt32LE(1);
    const ver = buf[5], port = buf.readUInt16LE(6);
    const raw = buf.subarray(8, 24);
    const address = ver === 4 ? Array.from(raw.subarray(0, 4)).join('.') : raw.toString('hex');
    return { type: 'peer_wants', room, client: { address, port } };
  }
  return { type: 'other', t };
}

// ---------------- 可靠 UDP ----------------
const sock = createSocket('udp4');
let relayMode = false;
let peerAddr = null;
const outbox = [];        // 已发送、未完全确认的消息（窗口内）
const backlog = [];       // 窗口外的待发消息
let inflightBytes = 0;
const MAX_INFLIGHT_MSGS = 4;
const MAX_INFLIGHT_BYTES = 96 * 1024;
let nextSeq = 0;
let expectSeq = 0;
const recvMsgs = new Map();
const ready = [];
let connId = (Math.random() * 0xffffffff) >>> 0;

function sendRaw(addr, buf) { sock.send(buf, addr.port, addr.address, () => {}); }
function sendToPeer(inner) {
  if (relayMode) {
    const env = Buffer.alloc(5 + inner.length);
    env[0] = RELAY_OUT; env.writeUInt32LE(0, 1); inner.copy(env, 5);
    sendRaw({ address: sigHost, port: sigPort }, env);
  } else {
    sendRaw(peerAddr, inner);
  }
}
function buildFrags(seq, payload) {
  const fcnt = Math.ceil(payload.length / MTU);
  const frags = [];
  for (let i = 0; i < fcnt; i++) {
    const len = Math.min(MTU, payload.length - i * MTU);
    const b = Buffer.alloc(15 + len);
    b[0] = 0x01; b.writeInt32BE(connId | 0, 1); b.writeUInt32BE(seq >>> 0, 5);
    b.writeUInt16BE(i, 9); b.writeUInt16BE(fcnt, 11); b.writeUInt16BE(len, 13);
    payload.copy(b, 15, i * MTU, i * MTU + len);
    frags.push(b);
  }
  return frags;
}
/** 控制类小消息（WINDOW_LIST/CAPTURE_RECT 等）重复发几次，避免被丢包卡住。 */
function sendControl(payload, times = 3) {
  for (let i = 0; i < times; i++) sendMessage(payload);
}

function sendMessage(payload) {
  const seq = nextSeq++;
  const frags = buildFrags(seq, payload);
  const bytes = frags.reduce((a, f) => a + f.length, 0);
  backlog.push({ seq, frags, bytes, lastSent: 0, rto: 300, retries: 0 });
  pump();
}
function pump() {
  const now = nowMs();
  // 窗口内：按 RTO 重传（指数退避，最多 1s）
  for (const m of outbox) {
    if (now - m.lastSent < m.rto) continue;
    m.lastSent = now;
    m.rto = Math.min(1000, Math.round(m.rto * 1.5));
    m.retries++;
    for (const f of m.frags) sendToPeer(f);
  }
  // 把 backlog 塞进窗口
  while (backlog.length > 0) {
    const front = backlog[0];
    if (outbox.length > 0 && (outbox.length >= MAX_INFLIGHT_MSGS || inflightBytes + front.bytes > MAX_INFLIGHT_BYTES)) break;
    backlog.shift();
    front.lastSent = now;
    inflightBytes += front.bytes;
    outbox.push(front);
    for (const f of front.frags) sendToPeer(f);
  }
}
function sendAck() {
  let bits = 0;
  for (let i = 0; i < 32; i++) {
    const m = recvMsgs.get((expectSeq + 1 + i) >>> 0);
    if (m && m.got === m.total) bits |= (1 << (31 - i));
  }
  const missing = [];
  const head = recvMsgs.get(expectSeq);
  if (head) for (let i = 0; i < head.maxFrag && missing.length < 64; i++) if (!head.frags[i]) missing.push(i);
  const b = Buffer.alloc(20 + missing.length * 2);
  b[0] = 0x02; b.writeInt32BE(connId | 0, 1); b.writeUInt32BE(expectSeq >>> 0, 5);
  b.writeUInt32BE(bits >>> 0, 9); b.writeUInt16BE(recvMsgs.size, 13);
  b.writeUInt32BE(expectSeq >>> 0, 15); b[19] = missing.length;
  for (let i = 0; i < missing.length; i++) b.writeUInt16BE(missing[i], 20 + i * 2);
  sendToPeer(b);
}
function handlePacket(p) {
  const t = p[0];
  if (t === 0x01) {
    const seq = p.readUInt32BE(5), frag = p.readUInt16BE(9), fcnt = p.readUInt16BE(11), len = p.readUInt16BE(13);
    if (seqLt(seq, expectSeq)) { sendAck(); return; }
    let m = recvMsgs.get(seq);
    if (!m) { m = { total: fcnt, frags: new Array(fcnt).fill(null), got: 0, maxFrag: 0 }; recvMsgs.set(seq, m); }
    if (frag + 1 > m.maxFrag) m.maxFrag = frag + 1;
    if (!m.frags[frag]) { m.frags[frag] = Buffer.from(p.subarray(15, 15 + len)); m.got++; }
    while (true) {
      const head = recvMsgs.get(expectSeq);
      if (!head || head.got !== head.total) break;
      recvMsgs.delete(expectSeq);
      ready.push(Buffer.concat(head.frags));
      expectSeq = (expectSeq + 1) >>> 0;
    }
    sendAck();
  } else if (t === 0x02) {
    const ack = p.readUInt32BE(5), bits = p.readUInt32BE(9);
    const nackSeq = p.readUInt32BE(15), nackCnt = p[19];
    for (let i = outbox.length - 1; i >= 0; i--) {
      const m = outbox[i];
      if (seqLt(m.seq, ack)) {
        inflightBytes -= m.bytes;
        outbox.splice(i, 1);
        continue;
      }
      if (m.seq !== ack && seqLt(m.seq, (ack + 32) >>> 0)) {
        const idx = (m.seq - ack - 1) & 0x1f;
        if ((bits >>> (31 - idx)) & 1) {
          inflightBytes -= m.bytes;
          outbox.splice(i, 1);
        }
      }
    }
    // NACK：只补发对端点名缺的碎片（这是大帧能拼完的关键）
    if (nackCnt > 0) {
      for (const m of outbox) {
        if (m.seq !== nackSeq) continue;
        for (let i = 0; i < nackCnt; i++) {
          const f = p.readUInt16BE(20 + i * 2);
          if (f < m.frags.length) sendToPeer(m.frags[f]);
        }
        m.lastSent = nowMs();
        m.rto = 300;
      }
    }
  } else if (t === 0x03) {
    const b = Buffer.alloc(9); b[0] = 0x04; b.writeInt32BE(connId | 0, 1); b.writeUInt32BE(p.readUInt32BE(5), 5);
    sendToPeer(b);
  }
}

// ---------------- 消息层（小端）----------------
const MSG = {
  SERVER_HELLO: 0x02, AUTH_RESULT: 0x04, VIDEO_FRAME: 0x10, CURSOR_POS: 0x12,
  DISPLAY_LIST: 0x32, WINDOW_LIST: 0x33, CAPTURE_RECT: 0x35, PONG: 0x41,
};

let phase = 'signaling';
let tag = 0;
let clientId = Buffer.alloc(16);
let nonceC = Buffer.alloc(16);
let nonceS = randomBytes(16);
let viewW = WIDTH;
let viewH = HEIGHT;

function serverHello() {
  const b = Buffer.alloc(1 + 2 + 4 + 4 + 2 + 16);
  b[0] = MSG.SERVER_HELLO; b.writeUInt16LE(1, 1);
  b.writeUInt32LE(viewW, 3); b.writeUInt32LE(viewH, 7);
  b.writeUInt16LE(0, 11); nonceS.copy(b, 13);
  return b;
}
function authResult(ok, reason) {
  const b = Buffer.alloc(3); b[0] = MSG.AUTH_RESULT; b[1] = ok ? 1 : 0; b[2] = reason; return b;
}
function windowList() {
  const wins = [
    { id: 11, x: 0, y: 0, w: 800, h: 600, flags: 1, title: '记事本 — 无标题' },
    { id: 22, x: 100, y: 80, w: 640, h: 480, flags: 2, title: 'Windows Terminal' },
    { id: 33, x: -200, y: 0, w: 900, h: 700, flags: 8, title: '跨显示器窗口（不可选）' },
  ];
  const parts = [Buffer.from([MSG.WINDOW_LIST, wins.length])];
  for (const w of wins) {
    const title = Buffer.from(w.title, 'utf8');
    const head = Buffer.alloc(4 + 4 + 4 + 4 + 4 + 1 + 2);
    head.writeUInt32LE(w.id, 0); head.writeInt32LE(w.x, 4); head.writeInt32LE(w.y, 8);
    head.writeUInt32LE(w.w, 12); head.writeUInt32LE(w.h, 16); head[20] = w.flags;
    head.writeUInt16LE(title.length, 21);
    parts.push(head, title);
  }
  return Buffer.concat(parts);
}
function captureRect(originX, originY, w, h, reason) {
  const b = Buffer.alloc(1 + 4 + 4 + 4 + 4 + 1);
  b[0] = MSG.CAPTURE_RECT; b.writeInt32LE(originX, 1); b.writeInt32LE(originY, 5);
  b.writeUInt32LE(w, 9); b.writeUInt32LE(h, 13); b[17] = reason;
  return b;
}
function cursorPos(x, y, visible) {
  const b = Buffer.alloc(1 + 2 + 2 + 1);
  b[0] = MSG.CURSOR_POS; b.writeInt16LE(x, 1); b.writeInt16LE(y, 3); b[4] = visible ? 1 : 0;
  return b;
}
function displayList() {
  const b = Buffer.alloc(1 + 1 + (1 + 4 + 4 + 4 + 4 + 1));
  b[0] = MSG.DISPLAY_LIST; b[1] = 1;
  let o = 2;
  b[o] = 0; o += 1;
  b.writeUInt32LE(viewW, o); o += 4;
  b.writeUInt32LE(viewH, o); o += 4;
  b.writeInt32LE(0, o); o += 4;
  b.writeInt32LE(0, o); o += 4;
  b[o] = 1;
  return b;
}

// ---------------- 画面生成 ----------------
// 视口可能随 SELECT_WINDOW 变化，分块数必须按当前视口实时算
function blocksXNow() { return Math.ceil(viewW / BLOCK); }
function blocksYNow() { return Math.ceil(viewH / BLOCK); }
let seq = 0;
let framePhase = 0;

/** 生成一帧：返回 {flags, entries:[{idx,payload}]}；payload = [1][w][h][zstd(BGRA)] */
function buildFrame(full) {
  const entries = [];
  const bx = blocksXNow();
  const by = blocksYNow();
  const total = bx * by;
  for (let i = 0; i < total; i++) {
    const gx = i % bx;
    const gy = Math.floor(i / bx);
    const x = gx * BLOCK, y = gy * BLOCK;
    const bw = Math.min(BLOCK, viewW - x);
    const bh = Math.min(BLOCK, viewH - y);
    if (bw <= 0 || bh <= 0) continue;
    // 只让部分块变化：整帧时全发，增量时按帧序号挑几块
    const moving = ((gx + gy + framePhase) % 4) === 0;
    if (!full && !moving) continue;
    const bgra = Buffer.alloc(bw * bh * 4);
    for (let row = 0; row < bh; row++) {
      for (let col = 0; col < bw; col++) {
        const px = (x + col) + framePhase * 8;
        const py = (y + row) + framePhase * 4;
        const o = (row * bw + col) * 4;
        bgra[o] = (px * 3) & 0xff;         // B
        bgra[o + 1] = (py * 3) & 0xff;     // G
        bgra[o + 2] = (px ^ py) & 0xff;    // R
        bgra[o + 3] = 0xff;
      }
    }
    const compressed = zstdCompressSync(bgra, { params: { 100: 3 } });
    const payload = Buffer.alloc(5 + compressed.length);
    payload[0] = 1; payload.writeUInt16LE(bw, 1); payload.writeUInt16LE(bh, 3);
    compressed.copy(payload, 5);
    entries.push({ idx: i, payload });
  }
  return entries;
}

function videoFrame(entries, full) {
  seq = (seq + 1) >>> 0;
  const head = Buffer.alloc(1 + 4 + 1 + 4 + 2 + 2 + 2 + 2);
  head[0] = MSG.VIDEO_FRAME;
  head.writeUInt32LE(seq, 1);
  head[5] = full ? 1 : 0;
  head.writeUInt32LE(0, 6);
  head.writeUInt16LE(BLOCK, 10);
  head.writeUInt16LE(blocksXNow(), 12);
  head.writeUInt16LE(blocksYNow(), 14);
  head.writeUInt16LE(entries.length, 16);
  const parts = [head];
  for (const e of entries) {
    const eh = Buffer.alloc(4 + 1 + 4);
    eh.writeUInt32LE(e.idx, 0); eh[4] = 0; eh.writeUInt32LE(e.payload.length, 5);
    parts.push(eh, e.payload);
  }
  return Buffer.concat(parts);
}

let needFull = true;
let lastCursorAt = 0;
let cursorX = 100, cursorY = 80;

function onMessage(msg) {
  const t = msg[0];
  if (t === 0x01 || t === 0x05) {
    // CLIENT_HELLO / SESSION_HELLO
    if (msg.length < 35) return;
    const version = msg.readUInt16LE(1);
    clientId = msg.subarray(3, 19);
    nonceC = msg.subarray(19, 35);
    log('收到 ' + (t === 1 ? 'CLIENT_HELLO' : 'SESSION_HELLO') + ' v' + version);
    sendMessage(serverHello());
    phase = 'auth';
    return;
  }
  if (t === 0x03 && phase === 'auth') {
    const mac = msg.subarray(1, 33);
    const expect = createHmac('sha256', Buffer.from(PASSWORD, 'utf8')).update(Buffer.concat([nonceC, nonceS])).digest();
    const ok = mac.length === expect.length && timingSafeEqual(mac, expect);
    sendMessage(authResult(ok, ok ? 0 : 1));
    log('AUTH_REQUEST → ok=' + ok);
    if (!ok) { log('口令错误，退出'); process.exit(3); }
    phase = 'stream';
    needFull = true;
    if (USE_WINDOWS) {
      setTimeout(() => { sendControl(windowList()); log('已下发 WINDOW_LIST（3 个窗口）'); }, 300);
    }
    setTimeout(() => { sendControl(displayList()); }, 400);
    return;
  }
  if (t === 0x30) { needFull = true; return; }                       // REQUEST_FULL
  if (t === 0x34) {                                                   // SELECT_WINDOW
    const id = msg.readUInt32LE(1);
    if (id === 0xffffffff) { sendControl(windowList()); log('刷新窗口列表'); return; }
    let w = 1280, h = 720, reason = 3, title = '整桌面';
    if (id === 11) { w = 800; h = 600; reason = 0; title = '记事本'; }
    else if (id === 22) { w = 640; h = 480; reason = 0; title = 'Windows Terminal'; }
    else if (id === 33) { log('跨显示器窗口不可选，忽略'); return; }
    viewW = w; viewH = h;
    sendControl(captureRect(0, 0, w, h, reason));
    log('SELECT_WINDOW(' + id + ') → CAPTURE_RECT ' + w + 'x' + h + '（' + title + '）');
    needFull = true;
    return;
  }
  if (t === 0x36) { log('FRAME_RATE=' + msg.readUInt16LE(1)); return; }
  if (t === 0x13) { return; }                                        // VIDEO_ACK
  if (t === 0x20) {                                                   // INPUT_EVENT
    const kind = msg[1];
    if (kind === 0) log('输入：移动 (' + msg.readInt32LE(2) + ',' + msg.readInt32LE(6) + ')');
    else if (kind === 1) log('输入：键' + msg[2] + (msg[3] ? ' 按下' : ' 抬起') + ' (' + msg.readInt32LE(4) + ',' + msg.readInt32LE(8) + ')');
    else log('输入：滚轮');
    return;
  }
  if (t === 0x40) { const b = Buffer.alloc(9); b[0] = MSG.PONG; msg.copy(b, 1, 1, 9); sendMessage(b); return; }
}

// ---------------- 主流程 ----------------
sock.on('message', (pkt, rinfo) => {
  if (phase === 'signaling' || phase === 'punch') {
    const t = pkt[0];
    if (t === REGISTER_OK || t === PEER_WANTS) {
      const msg = decodeSignal(pkt);
      if (msg.type === 'register_ok') {
        if (tag !== msg.tag) { tag = msg.tag; log('REGISTER_OK room=' + msg.room + ' tag=' + tag); }
        return;
      }
      if (msg.type === 'peer_wants') {
        log('PEER_WANTS client=' + msg.client.address + ':' + msg.client.port);
        peerAddr = msg.client;
        // 本工具一律走 relay：收到 PEER_WANTS 就切 relay 模式（等对方 2s 打洞失败后发来的包）
        relayMode = true;
        phase = 'handshake';
        return;
      }
    }
  }
  // 打洞探测包：本工具一律走 relay，忽略（否则会误切直连导致握手死锁）
  if (pkt.length === 1 && pkt[0] === 0xff) {
    return;
  }
  if (relayMode && pkt[0] === RELAY_IN) { handlePacket(pkt.subarray(5)); return; }
  if (!relayMode && peerAddr && rinfo.port === peerAddr.port && rinfo.address === peerAddr.address) { handlePacket(pkt); return; }
  if (relayMode) handlePacket(pkt[0] === RELAY_IN ? pkt.subarray(5) : pkt);
});

setInterval(() => { pump(); while (ready.length) onMessage(ready.shift()); }, 20);

// 推流：needFull 时发整帧，之后发增量帧；顺带发光标
setInterval(() => {
  if (phase !== 'stream') return;
  const entries = buildFrame(needFull);
  const full = needFull;
  needFull = false;
  framePhase = (framePhase + 1) % 16;
  if (entries.length === 0 && !full) return;
  sendMessage(videoFrame(entries, full));
  if (full) log('整帧下发 ' + viewW + 'x' + viewH + ' 块=' + blocksXNow() + 'x' + blocksYNow() + ' 脏块=' + entries.length);
  const now = nowMs();
  if (now - lastCursorAt > 500) {
    lastCursorAt = now;
    cursorX = (cursorX + 17) % Math.max(1, viewW);
    cursorY = (cursorY + 9) % Math.max(1, viewH);
    sendControl(cursorPos(cursorX, cursorY, true), 2);
  }
}, Math.max(50, Math.round(1000 / FPS)));

// 注册 + 保活
sock.bind(0, () => {
  log('本地端口 ' + sock.address().port + '，信令 ' + SIGNAL + ' 房间 ' + ROOM);
  sendRaw({ address: sigHost, port: sigPort }, registerMsg(ROOM, ROLE_HOST));
});
setInterval(() => {
  if (phase === 'signaling') {
    sendRaw({ address: sigHost, port: sigPort }, registerMsg(ROOM, ROLE_HOST));
  } else if (tag > 0) {
    // 保活让 relay 记住本端仍在这个房间（tag 必须用 relay 分配的）
    sendRaw({ address: sigHost, port: sigPort }, keepaliveMsg(ROOM, tag));
  }
}, 1000);

// 测试工具：留足时间给人操作 UI
setTimeout(() => { log('10 分钟未完成会话，退出（phase=' + phase + '）'); process.exit(4); }, 600000);
