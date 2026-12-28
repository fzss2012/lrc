// 按浏览器 CSS 像素判断手势，远程画面分辨率和缩放由调用方处理。
const DRAG_DISTANCE = 7;
const HOLD_MS = 500;
const WHEEL_STEP = 36;
const PINCH_DISTANCE = 8;

function measure(a, b) {
  return {
    clientX: (a.clientX + b.clientX) / 2,
    clientY: (a.clientY + b.clientY) / 2,
    distance: Math.hypot(a.clientX - b.clientX, a.clientY - b.clientY),
  };
}

export function createTouchInput({ move, button, wheel, beginPinch }) {
  const fingers = new Map();
  let start = null, timer, dragging = false;
  let pair = null, frame = null;

  function click(point, key) {
    move(point);
    button(point, key, true);
    button(point, key, false);
  }

  function finishSingle(last, tap) {
    clearTimeout(timer);
    if (dragging) button(last, "left", false);
    else if (tap && start) click(start, "left");
    start = null;
    dragging = false;
  }

  function clearPair() {
    if (frame !== null) cancelAnimationFrame(frame);
    frame = null;
    pair = null;
  }

  function applyPair() {
    frame = null;
    const current = measure(...fingers.values());
    const { origin, zoom } = pair;
    if (pair.mode === "pending") {
      const spread = Math.abs(current.distance - origin.distance);
      const travel = Math.hypot(current.clientX - origin.clientX, current.clientY - origin.clientY);
      // 判定后锁定到抬指，避免捏合时误发滚轮或缩回原比例时突然滚动。
      if (spread >= PINCH_DISTANCE && spread > travel) pair.mode = "view";
      else if (travel >= WHEEL_STEP) pair.mode = "wheel";
      else return;
    }
    if (pair.mode === "view") {
      zoom.update(current);
      return;
    }
    const dx = Math.trunc((pair.x - current.clientX) / WHEEL_STEP) || 0;
    const dy = Math.trunc((current.clientY - pair.y) / WHEEL_STEP) || 0;
    if (!dx && !dy) return;
    pair.x -= dx * WHEEL_STEP;
    pair.y += dy * WHEEL_STEP;
    wheel(origin, dx, dy);
  }

  // 留白和只读画面上的触点可以参与本地缩放，不能触发远程点击。
  function down({ pointerId, clientX, clientY }, localOnly = false) {
    if (fingers.has(pointerId)) return;
    const point = { clientX, clientY, localOnly };
    fingers.set(pointerId, point);
    if (fingers.size === 1) {
      if (localOnly) return;
      start = point;
      timer = setTimeout(() => {
        start = null; // 长按已消费本次点击，抬起时不再发左键。
        click(point, "right");
      }, HOLD_MS);
    } else if (fingers.size === 2) {
      const first = fingers.values().next().value;
      finishSingle(first, false);
      const origin = measure(first, point);
      const zoom = beginPinch?.(origin);
      const local = localOnly || first.localOnly;
      if (local && !zoom) return;
      const mode = !zoom ? "wheel" : (local || zoom.active ? "view" : "pending");
      pair = { origin, zoom, mode, x: origin.clientX, y: origin.clientY };
    } else {
      clearPair();
    }
  }

  function update({ pointerId, clientX, clientY }) {
    const last = fingers.get(pointerId);
    if (!last || (last.clientX === clientX && last.clientY === clientY)) return;
    const point = { clientX, clientY, localOnly: last.localOnly };
    fingers.set(pointerId, point);
    if (pair) {
      // 浏览器逐指派发移动事件。合并同一帧的两个触点再区分平移和捏合。
      if (!pair.zoom) applyPair();
      else if (frame === null) frame = requestAnimationFrame(applyPair);
    } else if (start) {
      if (!dragging) {
        if (Math.hypot(clientX - start.clientX, clientY - start.clientY) <= DRAG_DISTANCE) return;
        clearTimeout(timer);
        dragging = true;
        move(start);
        button(start, "left", true);
      }
      move(point);
    }
  }

  function end(event, cancelled) {
    if (!fingers.has(event.pointerId)) return;
    // 取消或丢失捕获时事件的坐标可能是 (0,0)，用最后一次有效位置释放。
    if (!cancelled) {
      update(event);
      if (frame !== null) {
        cancelAnimationFrame(frame);
        applyPair();
      }
    }
    finishSingle(fingers.get(event.pointerId), !cancelled);
    fingers.delete(event.pointerId);
    clearPair(); // 多指手势结束后，剩余手指不能变成单击。
  }

  function reset() {
    finishSingle(fingers.values().next().value, false);
    fingers.clear();
    clearPair();
  }

  return { down, move: update, up: e => end(e, false), cancel: e => end(e, true), reset };
}
