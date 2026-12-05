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
export const zstdVersion: () => string;
