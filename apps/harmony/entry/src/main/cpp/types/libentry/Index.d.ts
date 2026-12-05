/** 原生块解码（entry 模块）。返回 0 成功，负值为错误码。 */
export const decodeLossless: (src: ArrayBuffer, dst: ArrayBuffer, dstW: number, dstH: number,
                              x: number, y: number, w: number, h: number) => number;
/** BGRA 原始块直接拷入帧缓冲（dst 为 RGBA8888）。 */
export const blitRaw: (src: ArrayBuffer, dst: ArrayBuffer, dstW: number, dstH: number,
                       x: number, y: number, w: number, h: number) => number;
/** 已解码的 RGBA 块（如 JPEG）拷入帧缓冲；srcStride 为源行字节数。 */
export const blitRgba: (src: ArrayBuffer, srcStride: number, dst: ArrayBuffer, dstW: number, dstH: number,
                        x: number, y: number, w: number, h: number) => number;
/** zstd 压缩一段原始像素（被控端块编码用）；失败返回长度 0 的视图。 */
export const compressBlock: (src: ArrayBuffer, level: number) => Uint8Array;
/** 一次算出所有 64×64 块的哈希（FNV-1a），用于脏块判定。 */
export const tileHashes: (rgba: ArrayBuffer, stride: number, width: number, height: number,
                          blockSize: number) => Uint32Array;
/** 批量块编码：rects 为 [x,y,bw,bh]×n，返回每块的 [1][w][h][zstd(BGRA)] 载荷。 */
export const encodeTiles: (rgba: ArrayBuffer, stride: number, rects: Int32Array,
                           level: number) => Array<Uint8Array>;
export const zstdVersion: () => string;/** 原生 Surface 渲染（XComponent）：把 RGBA 帧按 letterbox 画到 Surface。0=成功，负=错误码。 */
export const presentFrame: (rgba: ArrayBuffer, srcW: number, srcH: number) => number;
export const surfaceReady: () => boolean;
export const surfaceSize: () => number[];
/** 投屏采集：AVScreenCapture 原始 RGBA 流（替代连续 screenshot）。0=成功，<0 失败。 */
export const avCaptureStart: (width: number, height: number, useRecording: number) => number;
export const avCaptureStop: () => number;
/** 最新一帧 RGBA（宽高见 avCaptureStatus）或 null（还没有新帧）。 */
export const avCaptureLatest: () => ArrayBuffer | null;
/** [running, frames, error, width, height, stride] */
export const avCaptureStatus: () => Int32Array;
