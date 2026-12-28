// 画布以容器中心为原点，先缩放，再按 CSS 像素平移。
const limitScale = scale => Math.min(5, Math.max(1, scale));

function limitOffset(offset, extent, available) {
  const limit = (extent - available) / 2;
  // 某个方向还装得下整幅画面时，继续居中，避免把已有的留白拖到一侧。
  if (!(limit > 0) || !(available > 0)) return 0;
  return Math.min(limit, Math.max(-limit, offset));
}

export function clampView({ scale = 1, x = 0, y = 0 }, { width, height, stageWidth, stageHeight }) {
  scale = limitScale(scale);
  return {
    scale,
    x: limitOffset(x, width * scale, stageWidth),
    y: limitOffset(y, height * scale, stageHeight),
  };
}

export function pinchView(startView, size, start, current) {
  const view = clampView(startView, size);
  const factor = start.distance > 0 ? current.distance / start.distance : 1;
  const scale = limitScale(view.scale * factor);
  // 用受限后的倍率保持双指中心下的画面点不变，达到上限时仍可平移。
  const ratio = scale / view.scale;
  return clampView({
    scale,
    x: current.x - (start.x - view.x) * ratio,
    y: current.y - (start.y - view.y) * ratio,
  }, size);
}
