/**
 * 主控端输入坐标映射。
 *
 * 主控端发来的 x/y 使用 SERVER_HELLO 的帧空间（采集可能按 maxLongSide 缩放，
 * 例如 1316×2832 手机 → 1280×2755 块）。无障碍手势注入用的是物理屏幕坐标，
 * 所以被控端必须把帧空间坐标等比映射回物理屏幕。
 */
import { InputEvent } from './Proto';

/** 帧空间坐标 → 物理屏幕坐标（逐轴等比缩放并夹紧到屏幕内）。 */
export function mapInputToScreen(
  event: InputEvent,
  frameW: number,
  frameH: number,
  screenW: number,
  screenH: number,
): InputEvent {
  if (frameW <= 0 || frameH <= 0 || screenW <= 0 || screenH <= 0) {
    return event;
  }
  const mapX = (x: number): number =>
    Math.max(0, Math.min(screenW - 1, Math.round((x * screenW) / frameW)));
  const mapY = (y: number): number =>
    Math.max(0, Math.min(screenH - 1, Math.round((y * screenH) / frameH)));
  if (event.kind === InputEvent.KIND_MOUSE_MOVE) {
    return InputEvent.mouseMove(mapX(event.x), mapY(event.y));
  }
  if (event.kind === InputEvent.KIND_MOUSE_BUTTON) {
    return InputEvent.mouseButton(event.button, event.down, mapX(event.x), mapY(event.y));
  }
  return InputEvent.wheel(event.dx, event.dy, mapX(event.x), mapY(event.y));
}
