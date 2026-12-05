#!/usr/bin/env node
/**
 * 假主控端（Node，PC 侧）——用来在没有 Windows lrc-client 的情况下验证
 * 鸿蒙被控端：走 relay 信令 → 打洞/降级 relay → 客户端握手 → 收 VIDEO_FRAME 存 JPEG。
 *
 * 用法：
 *   node tools/fake-controller.mjs --signal 127.0.0.1:7801 --room 1234 --password 1234 \
 *        --out artifacts/host-frame.jpg --frames 3
 *
 * 只实现客户端需要的最小集合：单分片/多分片发送（带定时重发）、收包重组、ACK/NACK 回送。
 */
import { createSocket } from 'node:dgram';
import { writeFileSync, mkdirSync } from 'node:fs';
import { zstdDecompressSync } from 'node:zlib';
import { createHmac, randomBytes } from 'node:crypto';
import { dirname } from 'node:path';

const args = process.argv.slice(2);
function opt(name, def) {
  const i = args.indexOf('--' + name);
  return i >= 0 && i + 1 < args.length ? args[i + 1] : def;
}
const SIGNAL = opt('signal', '127.0.0.1:7801');
const ROOM = Number(opt('room', '1234'));
const PASSWORD = opt('password', '1234');
const OUT = opt('out', 'artifacts/host-frame.jpg');
const WANT_FRAMES = Number(opt('frames', '3'));
const MTU = 1200;

const [sigHost, sigPort] = [SIGNAL.slice(0, SIGNAL.lastIndexOf(':')), Number(SIGNAL.slice(SIGNAL.lastIndexOf(':') + 1))];

const log = (...a) => console.log('[fake-controller]', ...a);
const nowMs = () => Date.now();
const seqLt = (a, b) => (a - b | 0) < 0;

// ---------- 信令 ----------
const REGISTER_OK = 0x81, CONNECT = 0x02, CONNECT_OK = 0x82, ROOM_EMPTY = 0x84,
  KEEPALIVE = 0x03, RELAY_OUT = 0x10, RELAY_IN = 0x90;

function connectMsg(room) {
  const b = Buffer.alloc(5); b[0] = CONNECT; b.writeUInt32LE(room, 1); return b;
}
function decodeSignal(buf) {
  const t = buf[0];
  if (t === CONNECT_OK || t === ROOM_EMPTY) {
    const room = buf.readUInt32LE(1);
    if (t === ROOM_EMPTY) return { type: 'room_empty', room };
    const tag = buf.readUInt32LE(5);
    const ver = buf[9], port = buf.readUInt16LE(10);
    const raw = buf.subarray(12, 28);
    const addr = ver === 4 ? Array.from(raw.subarray(0, 4)).join('.') : raw.toString('hex');
    return { type: 'connect_ok', room, tag, host: { address: addr, port } };
  }
  if (t === REGISTER_OK) return { type: 'register_ok' };
  return { type: 'other', t };
}

// ---------- 可靠 UDP（最小实现）----------
const sock = createSocket('udp4');
let relayMode = false;
let peerAddr = null;      // CONNECT_OK 给的 host 公网地址
const outbox = [];        // 未确认消息 {seq, frags, acked, lastSent, rto}
let nextSeq = 0;
let expectSeq = 0;
const recvMsgs = new Map();
const ready = [];
const nackTimes = new Map();
let srtt = 0;
let connId = (Math.random() * 0xffffffff) >>> 0;

function sendRaw(addr, buf) {
  sock.send(buf, addr.port, addr.address, (err) => { if (err) log('send err', err.message); });
}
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
function sendMessage(payload) {
  const seq = nextSeq++; 
  const msg = { seq, frags: buildFrags(seq, payload), acked: new Array(buildFrags(seq, payload).length).fill(false), lastSent: 0, rto: 300 };
  msg.frags = buildFrags(seq, payload);
  msg.acked = new Array(msg.frags.length).fill(false);
  outbox.push(msg);
  pump();
}
function pump() {
  const now = nowMs();
  for (const m of outbox) {
    if (now - m.lastSent < m.rto) continue;
    m.lastSent = now;
    for (let i = 0; i < m.frags.length; i++) {
      if (!m.acked[i]) sendToPeer(m.frags[i]);
    }
  }
}
function sendAck() {
  let bits = 0;
  for (let i = 0; i < 32; i++) {
    const m = recvMsgs.get((expectSeq + 1 + i) >>> 0);
    if (m && m.got === m.total) bits |= (1 << (31 - i));
  }
  let missing = [];
  const head = recvMsgs.get(expectSeq);
  if (head) {
    for (let i = 0; i < head.maxFrag && missing.length < 64; i++) if (!head.frags[i]) missing.push(i);
  }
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
    if (!m) { m = { total: fcnt, frags: new Array(fcnt).fill(null), got: 0, maxFrag: 0, firstSeen: nowMs(), lastSeen: nowMs() }; recvMsgs.set(seq, m); }
    if (frag + 1 > m.maxFrag) m.maxFrag = frag + 1;
    if (!m.frags[frag]) { m.frags[frag] = Buffer.from(p.subarray(15, 15 + len)); m.got++; m.lastSeen = nowMs(); }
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
      if (seqLt(m.seq, ack)) { outbox.splice(i, 1); continue; }
      if (m.seq !== ack && seqLt(m.seq, (ack + 32) >>> 0)) {
        const idx = (m.seq - ack - 1) & 0x1f;
        if ((bits >>> (31 - idx)) & 1) { outbox.splice(i, 1); }
      }
    }
    if (nackCnt > 0) {
      for (const m of outbox) {
        if (m.seq !== nackSeq) continue;
        for (let i = 0; i < nackCnt; i++) {
          const f = p.readUInt16BE(20 + i * 2);
          if (f < m.frags.length && !m.acked[f]) sendToPeer(m.frags[f]);
        }
      }
    }
  } else if (t === 0x03) {
    const b = Buffer.alloc(9); b[0] = 0x04; b.writeInt32BE(connId | 0, 1); b.writeUInt32BE(p.readUInt32BE(5), 5);
    sendToPeer(b);
  } else if (t === 0x04) {
    // pong
  }
}

// ---------- 消息层（小端）----------
const w = {
  u8: (b, v) => b.writeUInt8(v & 0xff),
};
function clientHello(clientId, nonceC) {
  const b = Buffer.alloc(1 + 2 + 16 + 16);
  b[0] = 0x01; b.writeUInt16LE(1, 1); clientId.copy(b, 3); nonceC.copy(b, 19);
  return b;
}
function authRequest(mac) {
  const b = Buffer.alloc(33); b[0] = 0x03; mac.copy(b, 1); return b;
}
function parseServer(p) {
  if (p[0] !== 0x02) return null;
  return { version: p.readUInt16LE(1), width: p.readUInt32LE(3), height: p.readUInt32LE(7), rotation: p.readUInt16LE(11), nonceS: p.subarray(13, 29) };
}

// ---------- 主流程 ----------
const clientId = randomBytes(16);
const nonceC = randomBytes(16);
let phase = 'signaling';
let framesSeen = 0;
let savedSize = 0;
let losslessOk = 0;
let losslessBad = 0;

sock.on('message', (pkt, rinfo) => {
  // 信令阶段：先看是不是信令
  if (phase === 'signaling' || phase === 'punch') {
    const t = pkt[0];
    if (t === CONNECT_OK || ROOM_EMPTY) {
      const msg = decodeSignal(pkt);
      if (msg.type === 'room_empty') { log('房间为空：被控端没登记'); process.exit(2); }
      log('CONNECT_OK host=' + msg.host.address + ':' + msg.host.port + ' tag=' + msg.tag);
      peerAddr = msg.host;
      phase = 'punch';
      return;
    }
  }
  // 打洞探测包 / relay 信封
  if (pkt.length === 1 && pkt[0] === 0xff) {
    if (phase === 'punch') { log('打洞成功（收到 0xFF）'); relayMode = false; phase = 'handshake'; startHandshake(); }
    return;
  }
  if (relayMode && pkt[0] === RELAY_IN) {
    handlePacket(pkt.subarray(5));
    return;
  }
  if (!relayMode && rinfo.port === peerAddr?.port && rinfo.address === peerAddr?.address) {
    if (pkt[0] === 0xff) { log('打洞成功'); phase = 'handshake'; startHandshake(); return; }
    handlePacket(pkt);
    return;
  }
  if (relayMode) handlePacket(pkt[0] === RELAY_IN ? pkt.subarray(5) : pkt);
});

function drainReady() {
  while (ready.length > 0) {
    const msg = ready.shift();
    onMessage(msg);
  }
}
function onMessage(msg) {
  const t = msg[0];
  if (t === 0x02 && phase === 'handshake') {
    const hello = parseServer(msg);
    log('SERVER_HELLO ' + hello.width + 'x' + hello.height + ' v' + hello.version);
    const data = Buffer.concat([nonceC, hello.nonceS]);
    const mac = createHmac('sha256', Buffer.from(PASSWORD, 'utf8')).update(data).digest();
    sendMessage(authRequest(mac));
    phase = 'auth';
    return;
  }
  if (t === 0x04 && phase === 'auth') {
    const ok = msg[1] !== 0;
    log('AUTH_RESULT ok=' + ok + ' reason=' + msg[2]);
    if (!ok) { log('口令错误'); process.exit(3); }
    phase = 'stream';
    sendMessage(Buffer.from([0x30])); // REQUEST_FULL
    sendMessage(frameRate(15));
    return;
  }
  if (t === 0x10) {
    framesSeen++;
    // VIDEO_FRAME: u32 seq, u8 flags, u32 baseSeq, u16 bs, u16 bx, u16 by, u16 count, entries
    let off = 1 + 4 + 1 + 4 + 2 + 2 + 2 + 2;
    const count = msg.readUInt16LE(1 + 4 + 1 + 4 + 2 + 2 + 2);
    for (let i = 0; i < count; i++) {
      const idx = msg.readUInt32LE(off); off += 4;
      const codec = msg[off]; off += 1;
      const len = msg.readUInt32LE(off); off += 4;
      const data = msg.subarray(off, off + len); off += len;
      if (framesSeen <= 3) log('block idx=' + idx + ' codec=' + codec + ' bytes=' + len);
      if (codec === 1 && framesSeen >= 5) {
        const jpeg = data.subarray(5);
        mkdirSync(dirname(OUT), { recursive: true });
        writeFileSync(OUT, jpeg);
        savedSize = jpeg.length;
        log('已保存首帧 JPEG → ' + OUT + ' (' + jpeg.length + ' 字节)');
      }
      if (codec === 0) {
        // LOSSLESS：校验 [mode][w u16le][h u16le][zstd] 能否正确解出 BGRA
        const mode = data[0];
        const bw = data.readUInt16LE(1);
        const bh = data.readUInt16LE(3);
        try {
          const raw = zstdDecompressSync(data.subarray(5));
          const okLen = raw.length === bw * bh * 4;
          losslessOk += okLen ? 1 : 0;
          losslessBad += okLen ? 0 : 1;
          if (losslessOk === 1) log('LOSSLESS 块校验通过：mode=' + mode + ' ' + bw + 'x' + bh + ' 解出 ' + raw.length + 'B');
        } catch (e) {
          losslessBad += 1;
          if (losslessBad <= 3) log('LOSSLESS 块解压失败：' + e.message);
        }
      }
    }
    if (framesSeen >= WANT_FRAMES) {
      log('收到 ' + framesSeen + ' 帧；LOSSLESS 块校验 ok=' + losslessOk + ' bad=' + losslessBad +
        (savedSize > 0 ? '（JPEG ' + savedSize + ' 字节）' : ''));
      process.exit(losslessBad > 0 ? 5 : 0);
    }
  }
}
function frameRate(fps) {
  const b = Buffer.alloc(3); b[0] = 0x36; b.writeUInt16LE(fps, 1); return b;
}
function startHandshake() {
  sendMessage(clientHello(clientId, nonceC));
}

setInterval(() => { pump(); drainReady(); }, 20);

// 1) CONNECT
sock.bind(0, () => {
  log('本地端口 ' + sock.address().port + '，信令 ' + SIGNAL + ' 房间 ' + ROOM);
  sendRaw({ address: sigHost, port: sigPort }, connectMsg(ROOM));
});

// 2) 2 秒后没打洞成功就降级 relay
setTimeout(() => {
  if (phase === 'punch') {
    log('打洞未成功，降级 relay 转发');
    relayMode = true;
    phase = 'handshake';
    startHandshake();
  }
}, 2200);

setTimeout(() => { log('超时退出（phase=' + phase + ', frames=' + framesSeen + '）'); process.exit(4); }, 40000);
