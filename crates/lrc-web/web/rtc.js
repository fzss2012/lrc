// 每个连接尝试只创建一个有序可靠通道。只配置 STUN，无法直连时交还账号网关。
const CHUNK = 16 * 1024;
const HIGH_WATER = 256 * 1024;
const MAX_PENDING = 1024 * 1024;
const GATHER_MS = 1200;
const CHECK_MS = 4500;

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
  let attempt, deadline, finishGathering, lossTimer, remoteSdp;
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

  // Only summarize candidate types. Do not put SDP, addresses or ICE credentials in the UI.
  function failureReason() {
    if (welcomed) return "";
    if (pc.connectionState === "connected" && channel.readyState === "open") return "WebRTC 数据通道已打开，被控端未完成桌面认证。";
    if (["connected", "completed"].includes(pc.iceConnectionState)) {
      return "两端网络探测已互通，WebRTC 数据通道未能打开。";
    }
    if (!stun || !remoteSdp) return "";
    const mapped = sdp => /^a=candidate:.*\btyp\s+srflx\b/im.test(sdp || "");
    if (!mapped(pc.localDescription?.sdp)) return "已收到 WebRTC 应答，浏览器未取得 STUN 公网候选。请检查浏览器的 UDP 和 VPN 分流。";
    if (!mapped(remoteSdp)) return "已收到 WebRTC 应答，被控端未取得 STUN 公网候选。请检查被控端的 UDP 出口。";
    return "双方均取得 STUN 公网候选，ICE 未能连通。请检查两端 NAT、防火墙和 VPN 分流。";
  }

  function fail(retry = false) {
    if (closed) return;
    const reason = failureReason();
    close();
    onFailure(attempt, reason, retry === true);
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
      // Mobile networks may need a STUN retransmission. Complete immediately
      // when gathering finishes, keeping the short LAN-only deadline.
      deadline = setTimeout(finishGathering, stun ? 2400 : GATHER_MS);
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
    deadline = setTimeout(() => {
      // A connected ICE path may still be authenticating the managed desktop.
      // Never launch a competing attempt once connectivity has been established.
      if (["connected", "completed"].includes(pc.iceConnectionState) || pc.connectionState === "connected") {
        deadline = setTimeout(fail, 1700);
      } else {
        fail(!!remoteSdp);
      }
    }, CHECK_MS);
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
      remoteSdp = answer;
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
