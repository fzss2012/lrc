/*
 * HarmonyOS 原生块解码：把 lrc 的块编码（D:\lrc\crates\lrc-codec）解到 RGBA8888 帧缓冲。
 *
 * 块载荷布局（与 Kotlin 端 ScreenBuffer.kt 逐字节对齐）：
 *   LOSSLESS(0): [mode u8][w u16le][h u16le][zstd payload]
 *                mode 0 = zstd + 行内左预测；mode 1 = 纯 zstd
 *                mode 2 = 调色板 8bit 索引；mode 3 = 调色板 4bit packed
 *                调色板解压后：[colors u16le][palette colors*4 BGRA][indices]
 *   JPEG(1):     [0 u8][w u16le][h u16le][jpeg bytes]   （JPEG 在 ArkTS 侧用 image 模块解码）
 *   RAW(2):      [w*h*4 BGRA]                          （无 5 字节头）
 *
 * 直连/中继的「小端消息层」与这里的字节序无关：块内多字节字段是**小端**。
 */
#include <cstdint>
#include <cstring>
#include <vector>

#include "napi/native_api.h"
#include "zstd.h"

namespace {

constexpr int kErrArgs = -1;
constexpr int kErrZstd = -2;
constexpr int kErrSize = -3;
constexpr int kErrCodec = -4;
constexpr int kErrMode = -5;

/** 解码暂存区，按需增长；单线程事件循环内复用，避免每块 malloc。 */
uint8_t* g_scratch = nullptr;
size_t g_scratch_cap = 0;

/**
 * 压缩上下文复用：`ZSTD_compress()` 每次都新建/销毁 CCtx（内含 MB 级工作区），
 * 被控端每帧要压 200 块，这笔开销占编码 CPU 的大头。
 * 这里只保留一个 CCtx，用 `ZSTD_compressCCtx()` 复用（单线程事件循环，无需加锁）。
 */
ZSTD_CCtx* g_cctx = nullptr;

ZSTD_CCtx* GetCompressCtx() {
    if (g_cctx == nullptr) {
        g_cctx = ZSTD_createCCtx();
    }
    return g_cctx;
}

bool EnsureScratch(size_t need) {
    if (need <= g_scratch_cap) {
        return true;
    }
    auto* p = static_cast<uint8_t*>(::realloc(g_scratch, need));
    if (p == nullptr) {
        return false;
    }
    g_scratch = p;
    g_scratch_cap = need;
    return true;
}

bool GetBytes(napi_env env, napi_value value, uint8_t** out, size_t* len) {
    bool isArrayBuffer = false;
    if (napi_is_arraybuffer(env, value, &isArrayBuffer) == napi_ok && isArrayBuffer) {
        void* data = nullptr;
        size_t length = 0;
        if (napi_get_arraybuffer_info(env, value, &data, &length) != napi_ok) {
            return false;
        }
        *out = static_cast<uint8_t*>(data);
        *len = length;
        return true;
    }
    napi_typedarray_type type;
    size_t length = 0;
    void* data = nullptr;
    napi_value arrayBuffer = nullptr;
    size_t byteOffset = 0;
    if (napi_get_typedarray_info(env, value, &type, &length, &data, &arrayBuffer, &byteOffset) != napi_ok) {
        return false;
    }
    *out = static_cast<uint8_t*>(data);
    *len = length;
    return true;
}

bool GetInt(napi_env env, napi_value value, int32_t* out) {
    return napi_get_value_int32(env, value, out) == napi_ok;
}

/** 行内左预测还原：每个像素的 4 个字节分别累加左邻。 */
void UndoPredict(uint8_t* buf, size_t rowBytes, int32_t rows) {
    for (int32_t row = 0; row < rows; ++row) {
        uint8_t* p = buf + static_cast<size_t>(row) * rowBytes;
        for (size_t i = 4; i < rowBytes; ++i) {
            p[i] = static_cast<uint8_t>(p[i] + p[i - 1]);
        }
    }
}

/** BGRA 源块 → 目标 RGBA 帧缓冲的 (x,y) 位置。 */
void BlitBgra(const uint8_t* src, uint8_t* dst, int32_t dstW, int32_t dstH,
              int32_t x, int32_t y, int32_t w, int32_t h) {
    for (int32_t row = 0; row < h; ++row) {
        int32_t dy = y + row;
        if (dy < 0 || dy >= dstH) {
            continue;
        }
        const uint8_t* s = src + static_cast<size_t>(row) * static_cast<size_t>(w) * 4;
        uint8_t* d = dst + (static_cast<size_t>(dy) * static_cast<size_t>(dstW) + static_cast<size_t>(x)) * 4;
        for (int32_t col = 0; col < w; ++col) {
            d[0] = s[2];  // R
            d[1] = s[1];  // G
            d[2] = s[0];  // B
            d[3] = s[3];  // A
            s += 4;
            d += 4;
        }
    }
}

/** 调色板展开（mode 2 = 8bit 索引，mode 3 = 4bit packed，低半字节在前）。 */
bool DecodePalette(const uint8_t* buf, size_t len, int32_t mode, uint8_t* dst, int32_t dstW, int32_t dstH,
                   int32_t x, int32_t y, int32_t w, int32_t h) {
    if (len < 2) {
        return false;
    }
    int32_t colors = static_cast<int32_t>(buf[0]) | (static_cast<int32_t>(buf[1]) << 8);
    if (colors <= 0 || colors > 256) {
        return false;
    }
    size_t p = 2;
    if (len < p + static_cast<size_t>(colors) * 4) {
        return false;
    }
    // palette 存 BGRA，展开时写 RGBA
    uint32_t palette[256];
    for (int32_t i = 0; i < colors; ++i) {
        uint8_t b = buf[p + 0];
        uint8_t g = buf[p + 1];
        uint8_t r = buf[p + 2];
        uint8_t a = buf[p + 3];
        palette[i] = (static_cast<uint32_t>(r)) | (static_cast<uint32_t>(g) << 8) |
                     (static_cast<uint32_t>(b) << 16) | (static_cast<uint32_t>(a) << 24);
        p += 4;
    }
    auto store = [&](int32_t row, int32_t col, uint32_t rgba) {
        int32_t dy = y + row;
        int32_t dx = x + col;
        if (dy < 0 || dy >= dstH || dx < 0 || dx >= dstW) {
            return;
        }
        uint8_t* d = dst + (static_cast<size_t>(dy) * static_cast<size_t>(dstW) + static_cast<size_t>(dx)) * 4;
        d[0] = static_cast<uint8_t>(rgba & 0xFF);
        d[1] = static_cast<uint8_t>((rgba >> 8) & 0xFF);
        d[2] = static_cast<uint8_t>((rgba >> 16) & 0xFF);
        d[3] = static_cast<uint8_t>((rgba >> 24) & 0xFF);
    };
    if (mode == 2) {
        if (len < p + static_cast<size_t>(w) * static_cast<size_t>(h)) {
            return false;
        }
        for (int32_t row = 0; row < h; ++row) {
            const uint8_t* s = buf + p + static_cast<size_t>(row) * static_cast<size_t>(w);
            for (int32_t col = 0; col < w; ++col) {
                store(row, col, palette[s[col]]);
            }
        }
        return true;
    }
    size_t rowBytes = static_cast<size_t>((w + 1) / 2);
    if (len < p + rowBytes * static_cast<size_t>(h)) {
        return false;
    }
    for (int32_t row = 0; row < h; ++row) {
        const uint8_t* s = buf + p + static_cast<size_t>(row) * rowBytes;
        int32_t col = 0;
        while (col < w) {
            uint8_t byte = s[col / 2];
            store(row, col, palette[byte & 0x0F]);
            if (col + 1 < w) {
                store(row, col + 1, palette[(byte >> 4) & 0x0F]);
            }
            col += 2;
        }
    }
    return true;
}

napi_value DecodeLossless(napi_env env, napi_callback_info info) {
    size_t argc = 8;
    napi_value args[8] = {nullptr};
    if (napi_get_cb_info(env, info, &argc, args, nullptr, nullptr) != napi_ok || argc < 8) {
        napi_value r;
        napi_create_int32(env, kErrArgs, &r);
        return r;
    }
    uint8_t* src = nullptr;
    size_t srcLen = 0;
    uint8_t* dst = nullptr;
    size_t dstLen = 0;
    int32_t dstW = 0, dstH = 0, x = 0, y = 0, w = 0, h = 0;
    if (!GetBytes(env, args[0], &src, &srcLen) || !GetBytes(env, args[1], &dst, &dstLen) ||
        !GetInt(env, args[2], &dstW) || !GetInt(env, args[3], &dstH) || !GetInt(env, args[4], &x) ||
        !GetInt(env, args[5], &y) || !GetInt(env, args[6], &w) || !GetInt(env, args[7], &h)) {
        napi_value r;
        napi_create_int32(env, kErrArgs, &r);
        return r;
    }
    int32_t rc = 0;
    do {
        if (srcLen < 5 || w <= 0 || h <= 0 || x < 0 || y < 0 || x + w > dstW || y + h > dstH ||
            dstLen < static_cast<size_t>(dstW) * static_cast<size_t>(dstH) * 4) {
            rc = kErrArgs;
            break;
        }
        int32_t mode = src[0];
        int32_t bw = static_cast<int32_t>(src[1]) | (static_cast<int32_t>(src[2]) << 8);
        int32_t bh = static_cast<int32_t>(src[3]) | (static_cast<int32_t>(src[4]) << 8);
        if (bw != w || bh != h) {
            rc = kErrSize;
            break;
        }
        const uint8_t* payload = src + 5;
        size_t payloadLen = srcLen - 5;
        if (mode == 0 || mode == 1) {
            size_t rawLen = static_cast<size_t>(w) * static_cast<size_t>(h) * 4;
            if (!EnsureScratch(rawLen)) {
                rc = kErrZstd;
                break;
            }
            size_t n = ZSTD_decompress(g_scratch, rawLen, payload, payloadLen);
            if (ZSTD_isError(n) || n != rawLen) {
                rc = kErrZstd;
                break;
            }
            if (mode == 0) {
                UndoPredict(g_scratch, static_cast<size_t>(w) * 4, h);
            }
            BlitBgra(g_scratch, dst, dstW, dstH, x, y, w, h);
        } else if (mode == 2 || mode == 3) {
            size_t cap = 2 + 256 * 4 + static_cast<size_t>(w) * static_cast<size_t>(h);
            if (!EnsureScratch(cap)) {
                rc = kErrZstd;
                break;
            }
            size_t n = ZSTD_decompress(g_scratch, cap, payload, payloadLen);
            if (ZSTD_isError(n)) {
                rc = kErrZstd;
                break;
            }
            if (!DecodePalette(g_scratch, n, mode, dst, dstW, dstH, x, y, w, h)) {
                rc = kErrMode;
            }
        } else {
            rc = kErrCodec;
        }
    } while (false);
    napi_value out;
    napi_create_int32(env, rc, &out);
    return out;
}

napi_value BlitRaw(napi_env env, napi_callback_info info) {
    size_t argc = 8;
    napi_value args[8] = {nullptr};
    if (napi_get_cb_info(env, info, &argc, args, nullptr, nullptr) != napi_ok || argc < 8) {
        napi_value r;
        napi_create_int32(env, kErrArgs, &r);
        return r;
    }
    uint8_t* src = nullptr;
    size_t srcLen = 0;
    uint8_t* dst = nullptr;
    size_t dstLen = 0;
    int32_t dstW = 0, dstH = 0, x = 0, y = 0, w = 0, h = 0;
    if (!GetBytes(env, args[0], &src, &srcLen) || !GetBytes(env, args[1], &dst, &dstLen) ||
        !GetInt(env, args[2], &dstW) || !GetInt(env, args[3], &dstH) || !GetInt(env, args[4], &x) ||
        !GetInt(env, args[5], &y) || !GetInt(env, args[6], &w) || !GetInt(env, args[7], &h)) {
        napi_value r;
        napi_create_int32(env, kErrArgs, &r);
        return r;
    }
    int32_t rc = 0;
    if (srcLen < static_cast<size_t>(w) * static_cast<size_t>(h) * 4 || w <= 0 || h <= 0 || x < 0 || y < 0 ||
        x + w > dstW || y + h > dstH) {
        rc = kErrArgs;
    } else {
        BlitBgra(src, dst, dstW, dstH, x, y, w, h);
    }
    napi_value out;
    napi_create_int32(env, rc, &out);
    return rc == 0 ? out : out;
}

napi_value BlitRgba(napi_env env, napi_callback_info info) {
    size_t argc = 9;
    napi_value args[9] = {nullptr};
    if (napi_get_cb_info(env, info, &argc, args, nullptr, nullptr) != napi_ok || argc < 9) {
        napi_value r;
        napi_create_int32(env, kErrArgs, &r);
        return r;
    }
    uint8_t* src = nullptr;
    size_t srcLen = 0;
    uint8_t* dst = nullptr;
    size_t dstLen = 0;
    int32_t srcStride = 0, dstW = 0, dstH = 0, x = 0, y = 0, w = 0, h = 0;
    if (!GetBytes(env, args[0], &src, &srcLen) || !GetInt(env, args[1], &srcStride) ||
        !GetBytes(env, args[2], &dst, &dstLen) || !GetInt(env, args[3], &dstW) || !GetInt(env, args[4], &dstH) ||
        !GetInt(env, args[5], &x) || !GetInt(env, args[6], &y) || !GetInt(env, args[7], &w) || !GetInt(env, args[8], &h)) {
        napi_value r;
        napi_create_int32(env, kErrArgs, &r);
        return r;
    }
    int32_t rc = 0;
    if (w <= 0 || h <= 0 || x < 0 || y < 0 || x + w > dstW || y + h > dstH ||
        srcStride < w * 4 || srcLen < static_cast<size_t>(srcStride) * static_cast<size_t>(h) ||
        dstLen < static_cast<size_t>(dstW) * static_cast<size_t>(dstH) * 4) {
        rc = kErrArgs;
    } else {
        for (int32_t row = 0; row < h; ++row) {
            const uint8_t* s = src + static_cast<size_t>(row) * static_cast<size_t>(srcStride);
            uint8_t* d = dst + (static_cast<size_t>(y + row) * static_cast<size_t>(dstW) + static_cast<size_t>(x)) * 4;
            ::memcpy(d, s, static_cast<size_t>(w) * 4);
        }
    }
    napi_value out;
    napi_create_int32(env, rc, &out);
    return out;
}

/**
 * 压缩一段原始像素（被控端块级差分用）：返回压缩后的字节，失败返回空数组。
 * 参数：src(ArrayBuffer) / level(number, 1..19)
 */
napi_value CompressBlock(napi_env env, napi_callback_info info) {
    size_t argc = 2;
    napi_value args[2] = {nullptr};
    if (napi_get_cb_info(env, info, &argc, args, nullptr, nullptr) != napi_ok || argc < 2) {
        napi_value empty;
        napi_create_arraybuffer(env, 0, nullptr, &empty);
        return empty;
    }
    uint8_t* src = nullptr;
    size_t srcLen = 0;
    int32_t level = 3;
    if (!GetBytes(env, args[0], &src, &srcLen) || !GetInt(env, args[1], &level)) {
        napi_value empty;
        napi_create_arraybuffer(env, 0, nullptr, &empty);
        return empty;
    }
    if (srcLen == 0 || srcLen > 64u * 1024u * 1024u) {
        napi_value empty;
        napi_create_arraybuffer(env, 0, nullptr, &empty);
        return empty;
    }
    if (level < 1) {
        level = 1;
    }
    if (level > 19) {
        level = 19;
    }
    size_t bound = ZSTD_compressBound(srcLen);
    void* out = nullptr;
    napi_value arrayBuffer = nullptr;
    if (napi_create_arraybuffer(env, bound, &out, &arrayBuffer) != napi_ok || out == nullptr) {
        napi_value empty;
        napi_create_arraybuffer(env, 0, nullptr, &empty);
        return empty;
    }
    ZSTD_CCtx* cctx = GetCompressCtx();
    if (cctx == nullptr) {
        napi_value empty;
        napi_create_arraybuffer(env, 0, nullptr, &empty);
        return empty;
    }
    size_t written = ZSTD_compressCCtx(cctx, out, bound, src, srcLen, level);
    if (ZSTD_isError(written)) {
        napi_value empty;
        napi_create_arraybuffer(env, 0, nullptr, &empty);
        return empty;
    }
    // 用 typed array 视图把"实际长度"交给 ArkTS，避免再拷一次
    napi_value view = nullptr;
    if (napi_create_typedarray(env, napi_uint8_array, written, arrayBuffer, 0, &view) != napi_ok) {
        napi_value empty;
        napi_create_arraybuffer(env, 0, nullptr, &empty);
        return empty;
    }
    return view;
}

/** FNV-1a 32 位，块哈希用（只要同块同值、变块大概率变值即可）。 */
inline uint32_t Fnv1a(const uint8_t* data, size_t len, uint32_t seed) {
    uint32_t h = seed;
    for (size_t i = 0; i < len; ++i) {
        h ^= data[i];
        h *= 16777619u;
    }
    return h;
}

/**
 * 一次算出所有块的哈希：tileHashes(rgba, stride, width, height, blockSize) → Uint32Array(blocksX*blocksY)
 * ArkTS 侧只需比较哈希数组，避免每帧在 JS 里逐字节比 3MB。
 */
napi_value TileHashes(napi_env env, napi_callback_info info) {
    size_t argc = 5;
    napi_value args[5] = {nullptr};
    if (napi_get_cb_info(env, info, &argc, args, nullptr, nullptr) != napi_ok || argc < 5) {
        napi_value empty;
        napi_create_arraybuffer(env, 0, nullptr, &empty);
        return empty;
    }
    uint8_t* src = nullptr;
    size_t srcLen = 0;
    int32_t stride = 0, width = 0, height = 0, blockSize = 0;
    if (!GetBytes(env, args[0], &src, &srcLen) || !GetInt(env, args[1], &stride) || !GetInt(env, args[2], &width) ||
        !GetInt(env, args[3], &height) || !GetInt(env, args[4], &blockSize)) {
        napi_value empty;
        napi_create_arraybuffer(env, 0, nullptr, &empty);
        return empty;
    }
    if (width <= 0 || height <= 0 || blockSize <= 0 || stride < width ||
        srcLen < static_cast<size_t>(stride) * static_cast<size_t>(height) * 4) {
        napi_value empty;
        napi_create_arraybuffer(env, 0, nullptr, &empty);
        return empty;
    }
    int32_t bx = (width + blockSize - 1) / blockSize;
    int32_t by = (height + blockSize - 1) / blockSize;
    size_t count = static_cast<size_t>(bx) * static_cast<size_t>(by);
    void* out = nullptr;
    napi_value arrayBuffer = nullptr;
    if (napi_create_arraybuffer(env, count * sizeof(uint32_t), &out, &arrayBuffer) != napi_ok || out == nullptr) {
        napi_value empty;
        napi_create_arraybuffer(env, 0, nullptr, &empty);
        return empty;
    }
    auto* hashes = static_cast<uint32_t*>(out);
    for (int32_t gy = 0; gy < by; ++gy) {
        for (int32_t gx = 0; gx < bx; ++gx) {
            int32_t x = gx * blockSize;
            int32_t y = gy * blockSize;
            int32_t bw = (x + blockSize <= width) ? blockSize : (width - x);
            int32_t bh = (y + blockSize <= height) ? blockSize : (height - y);
            uint32_t h = 2166136261u;
            size_t rowBytes = static_cast<size_t>(bw) * 4;
            for (int32_t row = 0; row < bh; ++row) {
                const uint8_t* p = src + (static_cast<size_t>(y + row) * static_cast<size_t>(stride) +
                                          static_cast<size_t>(x)) * 4;
                h = Fnv1a(p, rowBytes, h);
            }
            hashes[static_cast<size_t>(gy) * static_cast<size_t>(bx) + static_cast<size_t>(gx)] = h;
        }
    }
    napi_value view = nullptr;
    if (napi_create_typedarray(env, napi_uint32_array, count, arrayBuffer, 0, &view) != napi_ok) {
        napi_value empty;
        napi_create_arraybuffer(env, 0, nullptr, &empty);
        return empty;
    }
    return view;
}

/**
 * 批量块编码：encodeTiles(rgba, stride, rects: Int32Array[4n], level) → Uint8Array[]
 * 每块输出 [1][w u16le][h u16le][zstd(BGRA)]（LOSSLESS mode 1），省掉 ArkTS 的换序与逐块 NAPI 调用。
 */
napi_value EncodeTiles(napi_env env, napi_callback_info info) {
    size_t argc = 4;
    napi_value args[4] = {nullptr};
    napi_value result = nullptr;
    napi_create_array(env, &result);
    if (napi_get_cb_info(env, info, &argc, args, nullptr, nullptr) != napi_ok || argc < 4) {
        return result;
    }
    uint8_t* src = nullptr;
    size_t srcLen = 0;
    int32_t stride = 0;
    int32_t level = 3;
    if (!GetBytes(env, args[0], &src, &srcLen) || !GetInt(env, args[1], &stride) ||
        !GetInt(env, args[3], &level)) {
        return result;
    }
    // rects: Int32Array
    napi_typedarray_type type;
    size_t rectCount = 0;
    void* rectData = nullptr;
    napi_value rectAb = nullptr;
    size_t rectOff = 0;
    if (napi_get_typedarray_info(env, args[2], &type, &rectCount, &rectData, &rectAb, &rectOff) != napi_ok ||
        rectData == nullptr) {
        return result;
    }
    if (level < 1) {
        level = 1;
    }
    if (level > 19) {
        level = 19;
    }
    const auto* rects = static_cast<const int32_t*>(rectData);
    size_t tiles = rectCount / 4;
    uint32_t idx = 0;
    for (size_t t = 0; t < tiles; ++t) {
        int32_t x = rects[t * 4 + 0];
        int32_t y = rects[t * 4 + 1];
        int32_t bw = rects[t * 4 + 2];
        int32_t bh = rects[t * 4 + 3];
        if (bw <= 0 || bh <= 0 || x < 0 || y < 0) {
            continue;
        }
        size_t rawLen = static_cast<size_t>(bw) * static_cast<size_t>(bh) * 4;
        if (srcLen < (static_cast<size_t>(y + bh - 1) * static_cast<size_t>(stride) +
                      static_cast<size_t>(x + bw - 1) + 1) * 4) {
            continue;
        }
        if (!EnsureScratch(rawLen)) {
            break;
        }
        // RGBA → BGRA 换序
        for (int32_t row = 0; row < bh; ++row) {
            const uint8_t* s = src + (static_cast<size_t>(y + row) * static_cast<size_t>(stride) +
                                      static_cast<size_t>(x)) * 4;
            uint8_t* d = g_scratch + static_cast<size_t>(row) * static_cast<size_t>(bw) * 4;
            for (int32_t col = 0; col < bw; ++col) {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = s[3];
                s += 4;
                d += 4;
            }
        }
        size_t bound = ZSTD_compressBound(rawLen);
        void* out = nullptr;
        napi_value ab = nullptr;
        if (napi_create_arraybuffer(env, 5 + bound, &out, &ab) != napi_ok || out == nullptr) {
            break;
        }
        auto* payload = static_cast<uint8_t*>(out);
        ZSTD_CCtx* cctx = GetCompressCtx();
        if (cctx == nullptr) {
            break;
        }
        size_t written = ZSTD_compressCCtx(cctx, payload + 5, bound, g_scratch, rawLen, level);
        if (ZSTD_isError(written)) {
            continue;
        }
        payload[0] = 1;  // mode 1 = 纯 zstd
        payload[1] = static_cast<uint8_t>(bw & 0xFF);
        payload[2] = static_cast<uint8_t>((bw >> 8) & 0xFF);
        payload[3] = static_cast<uint8_t>(bh & 0xFF);
        payload[4] = static_cast<uint8_t>((bh >> 8) & 0xFF);
        napi_value view = nullptr;
        if (napi_create_typedarray(env, napi_uint8_array, 5 + written, ab, 0, &view) == napi_ok) {
            napi_set_element(env, result, idx, view);
            idx += 1;
        }
    }
    return result;
}

napi_value ZstdVersion(napi_env env, napi_callback_info info) {
    napi_value out;
    napi_create_string_utf8(env, ZSTD_versionString(), NAPI_AUTO_LENGTH, &out);
    return out;
}

}  // namespace

void RegisterLrcSurface(napi_env env, napi_value exports);
void RegisterLrcCapture(napi_env env, napi_value exports);

EXTERN_C_START
static napi_value Init(napi_env env, napi_value exports) {
    // XComponent(SURFACE) 场景：exports 上会带 __NATIVE_XCOMPONENT_OBJ__，交给渲染模块注册回调
    RegisterLrcSurface(env, exports);
    RegisterLrcCapture(env, exports);
    napi_property_descriptor desc[] = {
        {"decodeLossless", nullptr, DecodeLossless, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"blitRaw", nullptr, BlitRaw, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"blitRgba", nullptr, BlitRgba, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"zstdVersion", nullptr, ZstdVersion, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"compressBlock", nullptr, CompressBlock, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"tileHashes", nullptr, TileHashes, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"encodeTiles", nullptr, EncodeTiles, nullptr, nullptr, nullptr, napi_default, nullptr},
    };
    napi_define_properties(env, exports, sizeof(desc) / sizeof(desc[0]), desc);
    return exports;
}
EXTERN_C_END

static napi_module lrcModule = {
    .nm_version = 1,
    .nm_flags = 0,
    .nm_filename = nullptr,
    .nm_register_func = Init,
    .nm_modname = "entry",
    .nm_priv = (static_cast<void*>(nullptr)),
    .reserved = {0},
};

extern "C" __attribute__((constructor)) void RegisterLrcModule(void) {
    napi_module_register(&lrcModule);
}
