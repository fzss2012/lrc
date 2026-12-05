/*
 * 主控端原生渲染：XComponent + NativeWindow 直写 Surface。
 *
 * 为什么需要：ArkTS 路径每帧要把 1920×1080×4 = 8.3MB 的像素经 PixelMap.writeBufferToPixels
 * 上传一次再 Canvas.drawImage 缩放，真机上这笔拷贝/上传很贵。这里改成：
 *   解码得到的 RGBA 帧缓冲 → mmap 到 Surface buffer → 最近邻等比缩放 + 黑边 → Flush
 * 省掉整帧上传，CPU 与功耗都更低（注意：它不是当前帧率的主因，主因在链路交付）。
 *
 * 只在 ArkTS 侧显式启用（Want 参数 lrc.native 1）时才走这条路径，默认仍用 Canvas，
 * 避免未验证的渲染路径影响已验证行为。
 */
#include <cstdint>
#include <cstring>
#include <sys/mman.h>

#include "ace/xcomponent/native_interface_xcomponent.h"
#include "napi/native_api.h"
#include "native_buffer/native_buffer.h"
#include "native_window/buffer_handle.h"
#include "native_window/external_window.h"

namespace {

OHNativeWindow* g_window = nullptr;
uint64_t g_surfaceW = 0;
uint64_t g_surfaceH = 0;
bool g_ready = false;

void UpdateSurfaceSize(OH_NativeXComponent* component, void* window) {
    uint64_t w = 0;
    uint64_t h = 0;
    if (OH_NativeXComponent_GetXComponentSize(component, window, &w, &h) == 0) {
        g_surfaceW = w;
        g_surfaceH = h;
    }
}

void OnSurfaceCreated(OH_NativeXComponent* component, void* window) {
    g_window = static_cast<OHNativeWindow*>(window);
    UpdateSurfaceSize(component, window);
    if (g_window != nullptr) {
        OH_NativeWindow_NativeWindowHandleOpt(g_window, SET_FORMAT, NATIVEBUFFER_PIXEL_FMT_RGBA_8888);
        OH_NativeWindow_NativeWindowHandleOpt(g_window, SET_USAGE,
            NATIVEBUFFER_USAGE_CPU_WRITE | NATIVEBUFFER_USAGE_HW_TEXTURE | NATIVEBUFFER_USAGE_HW_RENDER);
        if (g_surfaceW > 0 && g_surfaceH > 0) {
            OH_NativeWindow_NativeWindowHandleOpt(g_window, SET_BUFFER_GEOMETRY,
                static_cast<int32_t>(g_surfaceW), static_cast<int32_t>(g_surfaceH));
        }
    }
    g_ready = true;
}

void OnSurfaceChanged(OH_NativeXComponent* component, void* window) {
    if (window != nullptr) {
        g_window = static_cast<OHNativeWindow*>(window);
    }
    UpdateSurfaceSize(component, window);
    if (g_window != nullptr && g_surfaceW > 0 && g_surfaceH > 0) {
        OH_NativeWindow_NativeWindowHandleOpt(g_window, SET_BUFFER_GEOMETRY,
            static_cast<int32_t>(g_surfaceW), static_cast<int32_t>(g_surfaceH));
    }
}

void OnSurfaceDestroyed(OH_NativeXComponent* component, void* window) {
    g_window = nullptr;
    g_ready = false;
}

OH_NativeXComponent_Callback g_callback = {
    .OnSurfaceCreated = OnSurfaceCreated,
    .OnSurfaceChanged = OnSurfaceChanged,
    .OnSurfaceDestroyed = OnSurfaceDestroyed,
    .DispatchTouchEvent = nullptr,
};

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

/** 最近邻等比缩放 + 上下/左右黑边（letterbox）。 */
void BlitLetterbox(const uint8_t* src, int32_t srcW, int32_t srcH, uint8_t* dst,
                   int32_t dstW, int32_t dstH, int32_t rowPitch) {
    // 先整屏刷黑（黑边）
    for (int32_t y = 0; y < dstH; ++y) {
        ::memset(dst + static_cast<size_t>(y) * static_cast<size_t>(rowPitch), 0,
                 static_cast<size_t>(dstW) * 4);
    }
    const double scaleX = static_cast<double>(dstW) / static_cast<double>(srcW);
    const double scaleY = static_cast<double>(dstH) / static_cast<double>(srcH);
    const double scale = (scaleX < scaleY) ? scaleX : scaleY;
    const int32_t outW = static_cast<int32_t>(static_cast<double>(srcW) * scale);
    const int32_t outH = static_cast<int32_t>(static_cast<double>(srcH) * scale);
    const int32_t offX = (dstW - outW) / 2;
    const int32_t offY = (dstH - outH) / 2;
    if (outW <= 0 || outH <= 0) {
        return;
    }
    for (int32_t y = 0; y < outH; ++y) {
        const int32_t sy = static_cast<int32_t>(static_cast<int64_t>(y) * srcH / outH);
        const uint8_t* srow = src + (static_cast<size_t>(sy) * static_cast<size_t>(srcW)) * 4;
        uint8_t* drow = dst + (static_cast<size_t>(offY + y) * static_cast<size_t>(rowPitch) +
                               static_cast<size_t>(offX)) * 4;
        for (int32_t x = 0; x < outW; ++x) {
            const int32_t sx = static_cast<int32_t>(static_cast<int64_t>(x) * srcW / outW);
            const uint8_t* s = srow + static_cast<size_t>(sx) * 4;
            drow[x * 4 + 0] = s[0];
            drow[x * 4 + 1] = s[1];
            drow[x * 4 + 2] = s[2];
            drow[x * 4 + 3] = 0xFF;
        }
    }
}

}  // namespace

napi_value SurfaceReady(napi_env env, napi_callback_info info) {
    napi_value out;
    napi_get_boolean(env, g_ready && g_window != nullptr, &out);
    return out;
}

napi_value SurfaceSize(napi_env env, napi_callback_info info) {
    napi_value arr;
    napi_create_array(env, &arr);
    napi_value w;
    napi_value h;
    napi_create_uint32(env, static_cast<uint32_t>(g_surfaceW), &w);
    napi_create_uint32(env, static_cast<uint32_t>(g_surfaceH), &h);
    napi_set_element(env, arr, 0, w);
    napi_set_element(env, arr, 1, h);
    return arr;
}

/**
 * presentFrame(rgba: ArrayBuffer, srcW: number, srcH: number): number
 * 返回 0 = 成功；-1 = Surface 未就绪；-2 = 取 buffer 失败；-3 = mmap 失败。
 */
napi_value PresentFrame(napi_env env, napi_callback_info info) {
    size_t argc = 3;
    napi_value args[3] = {nullptr};
    if (napi_get_cb_info(env, info, &argc, args, nullptr, nullptr) != napi_ok || argc < 3) {
        napi_value out;
        napi_create_int32(env, -1, &out);
        return out;
    }
    uint8_t* src = nullptr;
    size_t srcLen = 0;
    int32_t srcW = 0;
    int32_t srcH = 0;
    if (!GetBytes(env, args[0], &src, &srcLen) || !GetInt(env, args[1], &srcW) || !GetInt(env, args[2], &srcH) ||
        srcW <= 0 || srcH <= 0 || srcLen < static_cast<size_t>(srcW) * static_cast<size_t>(srcH) * 4) {
        napi_value out;
        napi_create_int32(env, -1, &out);
        return out;
    }
    int32_t rc = 0;
    do {
        if (!g_ready || g_window == nullptr || g_surfaceW == 0 || g_surfaceH == 0) {
            rc = -1;
            break;
        }
        OHNativeWindowBuffer* buffer = nullptr;
        int fenceFd = -1;
        if (OH_NativeWindow_NativeWindowRequestBuffer(g_window, &buffer, &fenceFd) != 0 || buffer == nullptr) {
            rc = -2;
            break;
        }
        BufferHandle* handle = OH_NativeWindow_GetBufferHandleFromNative(buffer);
        if (handle == nullptr || handle->fd < 0) {
            rc = -2;
            break;
        }
        void* mapped = ::mmap(nullptr, static_cast<size_t>(handle->size), PROT_READ | PROT_WRITE, MAP_SHARED,
                              handle->fd, 0);
        if (mapped == MAP_FAILED) {
            rc = -3;
            break;
        }
        // stride 单位在不同版本可能是"字节"或"像素"，按数值判断
        int32_t rowPitch = handle->stride;
        if (rowPitch < static_cast<int32_t>(g_surfaceW) * 4) {
            rowPitch = rowPitch * 4;
        }
        const int32_t dstW = static_cast<int32_t>(g_surfaceW);
        const int32_t dstH = static_cast<int32_t>(g_surfaceH);
        // 安全校验：buffer 必须能容纳整帧，否则直接跳过（宁可不画也不能越界写崩进程）
        if (dstW <= 0 || dstH <= 0 || rowPitch < dstW * 4 ||
            handle->size < static_cast<int32_t>(rowPitch) * dstH) {
            ::munmap(mapped, static_cast<size_t>(handle->size));
            rc = -4;
            break;
        }
        BlitLetterbox(src, srcW, srcH, static_cast<uint8_t*>(mapped), dstW, dstH, rowPitch);
        ::munmap(mapped, static_cast<size_t>(handle->size));
        Region::Rect rect = {0, 0, static_cast<uint32_t>(dstW), static_cast<uint32_t>(dstH)};
        Region region;
        region.rects = &rect;
        region.rectNumber = 1;
        OH_NativeWindow_NativeWindowFlushBuffer(g_window, buffer, fenceFd, region);
    } while (false);
    napi_value out;
    napi_create_int32(env, rc, &out);
    return out;
}

/**
 * 由模块 Init 调用：
 *   1) 若 exports 上带 XComponent 对象，注册 Surface 生命周期回调
 *   2) 导出 presentFrame / surfaceReady / surfaceSize
 */
void RegisterLrcSurface(napi_env env, napi_value exports) {
    napi_value exportInstance = nullptr;
    if (napi_get_named_property(env, exports, OH_NATIVE_XCOMPONENT_OBJ, &exportInstance) == napi_ok &&
        exportInstance != nullptr) {
        OH_NativeXComponent* component = nullptr;
        if (napi_unwrap(env, exportInstance, reinterpret_cast<void**>(&component)) == napi_ok &&
            component != nullptr) {
            OH_NativeXComponent_RegisterCallback(component, &g_callback);
        }
    }
    napi_property_descriptor desc[] = {
        {"presentFrame", nullptr, PresentFrame, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"surfaceReady", nullptr, SurfaceReady, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"surfaceSize", nullptr, SurfaceSize, nullptr, nullptr, nullptr, napi_default, nullptr},
    };
    napi_define_properties(env, exports, sizeof(desc) / sizeof(desc[0]), desc);
}
