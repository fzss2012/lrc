// 每个连接尝试只创建一个有序可靠通道。只配置 STUN，无法直连时交还账号网关。
const CHUNK = 16 * 1024;
const HIGH_WATER = 256 * 1024;
const MAX_PENDING = 1024 * 1024;
const GATHER_MS = 1200;
const CONNECT_MS = 4500;

export function createDirect(stun, { onHello, onBytes, onFailure }) {
  if (typeof RTCPeerConnection !== "function" || typeof stun !== "string") return null;
  if (stun && !/^stun:[^\s]+$/i.test(stun)) return null;
  let pc, channel;
  try {
    pc = new RTCPeerConnection({ iceServers: stun ? [{ urls: stun }] : [] });
    channel = pc.createDataChannel("lrc-v1", { ordered: true });
    channel.binaryType = "arraybuffer";
    channel.bufferedAmountLowThreshold = HIGH_WATER / 2;
  } catch {
    pc?.close();
    return null;
  }

  let closed = false, welcomed = false;
  let attempt, deadline, finishGathering, lossTimer;
  let pendingBytes = 0;
  const pending = [];

  function close() {
    if (closed) return;
    closed = true;
    finishGathering?.();
    clearTimeout(deadline);
    clearTimeout(lossTimer);
    pc.onconnectionstatechange = pc.oniceconnectionstatechange = null;
    channel.onclose = channel.onerror = channel.onmessage = channel.onbufferedamountlow = null;
    pending.length = 0;
    channel.close();
    pc.close();
  }

  function fail() {
    if (closed) return;
    close();
    onFailure(attempt);
  }

  function offer() {
    // 非 trickle 信令。即使 STUN 暂时不可用，已收集的局域网候选仍可用于连接。
    return new Promise(resolve => {
      finishGathering = () => {
        finishGathering = pc.onicegatheringstatechange = null;
        clearTimeout(deadline);
        const sdp = !closed && pc.localDescription?.sdp;
        resolve(sdp && sdp.length <= 12 * 1024 ? sdp : undefined);
      };
      deadline = setTimeout(finishGathering, GATHER_MS);
      pc.onicegatheringstatechange = () => {
        if (pc.iceGatheringState === "complete") finishGathering?.();
      };
      Promise.resolve().then(() => pc.createOffer()).then(description => {
        if (finishGathering) return pc.setLocalDescription(description);
      }).then(() => {
        if (pc.iceGatheringState === "complete") finishGathering?.();
      }).catch(() => finishGathering?.());
    });
  }

  async function accept(id, answer) {
    if (closed || attempt) return;
    attempt = id;
    deadline = setTimeout(fail, CONNECT_MS);
    pc.onconnectionstatechange = pc.oniceconnectionstatechange = () => {
      if (pc.connectionState === "failed" || pc.iceConnectionState === "failed") fail();
      if (!welcomed || closed) return;
      // 短暂切网先让 ICE 恢复，持续失联则及时请求网关切换链路。
      if (pc.connectionState === "disconnected" || pc.iceConnectionState === "disconnected") {
        lossTimer ??= setTimeout(fail, 3000);
      } else {
        clearTimeout(lossTimer);
        lossTimer = undefined;
      }
    };
    channel.onerror = channel.onclose = fail;
    channel.onmessage = ({ data }) => {
      if (closed) return;
      try {
        if (!welcomed) {
          if (typeof data !== "string") return fail();
          const hello = JSON.parse(data);
          if (hello.type !== "connected" || hello.path !== "webrtc") return fail();
          welcomed = true;
          clearTimeout(deadline);
          onHello(hello, attempt);
        } else if (data instanceof ArrayBuffer) {
          onBytes(new Uint8Array(data));
        } else {
          fail();
        }
      } catch {
        fail();
      }
    };
    // 即使远端改过配置，也不把经过 TURN 的会话标成浏览器直连。
    if (typeof answer !== "string" || !answer || /^a=candidate:.*\btyp\s+relay\b/im.test(answer)) return fail();
    try {
      await pc.setRemoteDescription({ type: "answer", sdp: answer });
    } catch {
      fail();
    }
  }

  function drain() {
    if (closed) return;
    try {
      while (pending.length && channel.bufferedAmount < HIGH_WATER) {
        const data = pending[0];
        const chunk = data.subarray(0, CHUNK);
        channel.send(chunk);
        pendingBytes -= chunk.length;
        if (chunk.length === data.length) pending.shift();
        else pending[0] = data.subarray(CHUNK);
      }
    } catch {
      fail();
    }
  }
  channel.onbufferedamountlow = drain;

  function send(data) {
    if (closed || !welcomed) return false;
    if (channel.readyState !== "open" || pendingBytes + data.length > MAX_PENDING) {
      fail();
      return false;
    }
    pending.push(data);
    pendingBytes += data.length;
    drain();
    return !closed;
  }

  return { offer, accept, send, close };
}
