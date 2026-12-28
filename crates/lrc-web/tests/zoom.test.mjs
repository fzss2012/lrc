import assert from "node:assert/strict";
import { test } from "node:test";
import { clampView, pinchView } from "../web/zoom.js";

const fit = { scale: 1, x: 0, y: 0 };
const portrait = { width: 390, height: 219, stageWidth: 390, stageHeight: 761 };
const landscape = { width: 602, height: 339, stageWidth: 844, stageHeight: 339 };

test("竖屏按各轴独立限制平移，未铺满高度时保持垂直居中", () => {
  assert.deepEqual(clampView({ scale: 2, x: -900, y: 100 }, portrait), { scale: 2, x: -195, y: 0 });
  assert.deepEqual(clampView({ scale: 4, x: 900, y: -100 }, portrait), { scale: 4, x: 585, y: -57.5 });
  assert.deepEqual(clampView({ scale: 0.6, x: -32, y: 50 }, portrait), fit);
});

test("捏合时同时移动双指中点，锚点仍映射到原画布位置", () => {
  const origin = { scale: 2, x: 100, y: -40 };
  const start = { x: 130, y: -20, distance: 80 };
  const current = { x: 70, y: 30, distance: 120 };
  const result = pinchView(origin, landscape, start, current);
  assert.equal(result.scale, 3);
  for (const key of ["x", "y"]) {
    assert.equal((current[key] - result[key]) / result.scale, (start[key] - origin[key]) / origin.scale);
  }
  assert.deepEqual(pinchView(result, landscape, current, start), origin);
});

test("缩放夹在适应窗口和五倍之间，达到上限后继续平移", () => {
  const start = { x: 60, y: -16, distance: 100 };
  const stretched = { ...start, distance: 800 };
  const zoomed = pinchView(fit, landscape, start, stretched);
  assert.deepEqual(zoomed, { scale: 5, x: -240, y: 64 });
  assert.deepEqual(pinchView(zoomed, landscape, stretched, { x: 20, y: -20, distance: 850 }),
    { scale: 5, x: -280, y: 60 });
  assert.deepEqual(pinchView(zoomed, landscape, stretched, start), fit);
});

test("等间距双指平移和旋转屏幕后都不会拖出画布边界", () => {
  const view = { scale: 2, x: 120, y: 90 };
  const start = { x: 20, y: 10, distance: 80 };
  const current = { x: 160, y: 140, distance: 80 };
  assert.deepEqual(pinchView(view, landscape, start, current), { scale: 2, x: 180, y: 169.5 });
  assert.deepEqual(clampView(view, portrait), { scale: 2, x: 120, y: 0 });
});

test("双指重合时不除以零，松开前距离归零时复原", () => {
  const view = { scale: 2, x: 60, y: 10 };
  const same = { x: 20, y: 10, distance: 0 };
  const spread = { ...same, distance: 40 };
  assert.deepEqual(pinchView(view, landscape, same, spread), view);
  assert.deepEqual(pinchView(view, landscape, spread, same), fit);
});
