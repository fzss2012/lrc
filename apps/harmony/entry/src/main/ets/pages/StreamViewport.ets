import { InputEvent } from '../net/Proto';

/** Canvas、光标与触摸共用同一个等比矩形。画布是 vp，远端是像素。 */
export class StreamViewport {
  width: number;
  height: number;
  sourceWidth: number;
  sourceHeight: number;
  scale: number;
  left: number;
  top: number;

  constructor(width: number, height: number, sourceWidth: number, sourceHeight: number) {
    this.width = width;
    this.height = height;
    this.sourceWidth = sourceWidth;
    this.sourceHeight = sourceHeight;
    this.scale = width > 0 && height > 0 && sourceWidth > 0 && sourceHeight > 0
      ? Math.min(width / sourceWidth, height / sourceHeight) : 0;
    this.left = (width - sourceWidth * this.scale) / 2;
    this.top = (height - sourceHeight * this.scale) / 2;
  }

  contains(x: number, y: number): boolean {
    return this.scale > 0 && x >= this.left && y >= this.top &&
      x < this.width - this.left && y < this.height - this.top;
  }

  localX(x: number): number {
    return this.left + x * this.scale;
  }

  localY(y: number): number {
    return this.top + y * this.scale;
  }

  /** 拖动越界后仍在边界抬起。按下则须先用 contains 排除黑边。 */
  remoteX(x: number): number {
    return Math.max(0, Math.min(this.sourceWidth - 1, Math.floor((x - this.left) / this.scale)));
  }

  remoteY(y: number): number {
    return Math.max(0, Math.min(this.sourceHeight - 1, Math.floor((y - this.top) / this.scale)));
  }
}

/** 仅追踪起始手指。重排、取消、抬起缺坐标时在最后位置补发一次释放。 */
export class StreamPointer {
  private id: number = -1;
  private x: number = 0;
  private y: number = 0;

  activeId(): number {
    return this.id;
  }

  down(view: StreamViewport, id: number, x: number, y: number): InputEvent[] {
    if (this.id !== -1 || !view.contains(x, y)) {
      return [];
    }
    this.id = id;
    this.x = view.remoteX(x);
    this.y = view.remoteY(y);
    return [InputEvent.mouseMove(this.x, this.y), InputEvent.mouseButton(0, true, this.x, this.y)];
  }

  move(view: StreamViewport, id: number, x: number, y: number): InputEvent[] {
    if (this.id === -1 || id !== this.id || view.scale <= 0) {
      return [];
    }
    this.x = view.remoteX(x);
    this.y = view.remoteY(y);
    return [InputEvent.mouseMove(this.x, this.y)];
  }

  release(): InputEvent[] {
    if (this.id === -1) {
      return [];
    }
    this.id = -1;
    return [InputEvent.mouseButton(0, false, this.x, this.y)];
  }
}
