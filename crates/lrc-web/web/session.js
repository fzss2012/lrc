// 账号模式切换设备时保留 WebSocket，桌面状态和异步任务的标记每次都重新创建。
export function createDesktopState() {
  const now = performance.now();
  return {
    connectionGeneration: Symbol(),
    parser: null,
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
    lastFullRequestAt: -Infinity,
    recovery: createFrameRecovery(),
    blockTokens: new Map(),
    jpeg: { active: 0, pending: new Map() },
    rate: null,
    ackBase: 0,
    frameWindow: { start: now, frames: 0 },
    sample: { at: now, bytes: 0 },
    stats: {
      frames: 0, fullFrames: 0, fullRequests: 0, blocks: 0, jpeg: 0, lossless: 0, raw: 0, decodeErrors: 0,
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
  };
}

// 静止桌面不发增量。只在等待首帧或操作后没有新画面时补帧。
// 持续输入不能推迟检查，也不能在整帧传输期间不断触发重发。
export function createFrameRecovery() {
  let due = null, attempts = 0, nextAllowed = 0;
  return {
    expect(now, delay = 1500) {
      if (due === null) {
        due = Math.max(now + delay, nextAllowed);
        attempts = 0;
      }
    },
    received() {
      due = null;
      attempts = 0;
    },
    requested(now) {
      attempts++;
      due = now + 4000;
      nextAllowed = now + 5000;
    },
    tick(now, request) {
      if (due === null || now < due) return;
      if (attempts >= 2) {
        due = null;
        nextAllowed = now + 10000;
        return "timeout";
      }
      if (request()) this.requested(now);
    },
  };
}

// 本机重连会换 WebSocket，账号登录、选机、断开则在同一条连接上依次进行。
// 每个阶段只等待一个超时，进入桌面后换成心跳和统计。
export function createConnection() {
  let socket = null;
  let deadline, pingTimer, statsTimer;

  function clearTimers() {
    clearTimeout(deadline);
    clearInterval(pingTimer);
    clearInterval(statsTimer);
    deadline = pingTimer = statsTimer = undefined;
  }

  function close() {
    clearTimers();
    const ws = socket;
    socket = null;
    if (!ws) return;
    ws.onopen = ws.onmessage = ws.onclose = ws.onerror = null;
    try { ws.close(); } catch { /* 连接可能已经关闭。 */ }
  }

  function open(path, { onOpen, onMessage, onClose }) {
    close();
    // 与页面资源共用目录，兼容根路径和反向代理挂载的子路径。
    const url = new URL(path, location.href);
    url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
    const ws = new WebSocket(url.href);
    socket = ws;
    ws.binaryType = "arraybuffer";
    ws.onopen = () => {
      ws.onopen = null;
      if (socket === ws) onOpen();
    };
    ws.onmessage = ({ data }) => {
      if (socket === ws) onMessage(data);
    };
    ws.onclose = () => {
      if (socket !== ws) return;
      socket = null;
      clearTimers();
      onClose();
    };
    ws.onerror = () => {}; // onclose 统一处理连接失败。
  }

  return {
    open, close, clearTimers,
    get current() { return socket; },
    get ready() { return socket?.readyState === WebSocket.OPEN; },
    send(data) {
      if (!this.ready) return false;
      try {
        socket.send(data);
        return true;
      } catch {
        return false;
      }
    },
    wait(ms, callback) {
      clearTimers();
      deadline = setTimeout(callback, ms);
    },
    startMonitoring(ping, tickStats) {
      clearTimers();
      pingTimer = setInterval(ping, 1000);
      statsTimer = setInterval(tickStats, 500);
    },
  };
}
