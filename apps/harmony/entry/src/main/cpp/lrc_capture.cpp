/**
 * 被控端投屏采集：AVScreenCapture 原生 RGBA 原始流。
 *
 * 背景：screenshot() 是逐帧截图；连续调用会被 HarmonyOS 加屏幕隐私白罩（设备整屏泛白），
 * 投屏画面随之发白。AVScreenCapture 是系统投屏/录屏通路，原始流经 onVideoBufferAvailable
 * 回调给出 OH_NativeBuffer（RGBA），拷进本进程缓冲后由 ArkTS 取走编码发送。
 *
 * 线程模型：回调线程 map/copy/unmap；ArkTS 线程 avCaptureLatest() 拷贝最新帧（加锁）。
 */
#include <atomic>
#include <cstdint>
#include <cstring>
#include <mutex>
#include <vector>

#include "napi/native_api.h"
#include "multimedia/player_framework/native_avscreen_capture.h"
#include "multimedia/player_framework/native_avscreen_capture_base.h"
#include "native_buffer/native_buffer.h"
#include "hilog/log.h"

#undef LOG_DOMAIN
#undef LOG_TAG
#define LOG_DOMAIN 0xD002F10
#define LOG_TAG "lrcCapture"
#define CAP_LOGI(...) OH_LOG_INFO(LOG_APP, __VA_ARGS__)
#define CAP_LOGE(...) OH_LOG_ERROR(LOG_APP, __VA_ARGS__)

namespace {
std::mutex g_mutex;
OH_AVScreenCapture *g_capture = nullptr;
std::vector<uint8_t> g_frame;  // 最新 RGBA 帧（紧密排布 width*4）
int32_t g_width = 0;
int32_t g_height = 0;
int32_t g_stride = 0;
std::atomic<bool> g_running{false};
std::atomic<int32_t> g_error{0};
std::atomic<uint32_t> g_frames{0};

void OnError(OH_AVScreenCapture *capture, int32_t errorCode) {
    (void)capture;
    g_error.store(errorCode);
    CAP_LOGE("lrc-capture: onError code=%{public}d", errorCode);
}

void OnVideoBuffer(OH_AVScreenCapture *capture, bool isReady) {
    if (!isReady || !g_running.load()) {
        return;
    }
    int32_t fence = -1;
    int64_t timestamp = 0;
    OH_Rect region{};
    OH_NativeBuffer *buffer = OH_AVScreenCapture_AcquireVideoBuffer(capture, &fence, &timestamp, &region);
    if (buffer == nullptr) {
        return;
    }
    OH_NativeBuffer_Config config{};
    OH_NativeBuffer_GetConfig(buffer, &config);
    const uint32_t n = g_frames.load();
    if (n < 3 || n % 60 == 0) {
        CAP_LOGI("lrc-capture: video buffer %{public}dx%{public}d stride=%{public}d",
                 config.width, config.height, config.stride);
    }
    void *addr = nullptr;
    if (config.width > 0 && config.height > 0 && config.stride > 0 &&
        OH_NativeBuffer_Map(buffer, &addr) == 0 && addr != nullptr) {
        const size_t row = static_cast<size_t>(config.width) * 4;
        const size_t stride = static_cast<size_t>(config.stride);
        std::lock_guard<std::mutex> lock(g_mutex);
        g_frame.resize(row * static_cast<size_t>(config.height));
        for (int32_t y = 0; y < config.height; ++y) {
            std::memcpy(g_frame.data() + static_cast<size_t>(y) * row,
                        static_cast<const uint8_t *>(addr) + static_cast<size_t>(y) * stride, row);
        }
        g_width = config.width;
        g_height = config.height;
        g_stride = config.stride;
        g_frames.fetch_add(1);
        OH_NativeBuffer_Unmap(buffer);
    }
    OH_AVScreenCapture_ReleaseVideoBuffer(capture);
}

napi_value MakeInt(napi_env env, int32_t value) {
    napi_value out = nullptr;
    napi_create_int32(env, value, &out);
    return out;
}

/** avCaptureStart(width, height) -> 0 成功；<0 失败（-1 Create/-2 SetCallback/-3 Init/<rc> Start）。 */
napi_value AvCaptureStart(napi_env env, napi_callback_info info) {
    size_t argc = 3;
    napi_value args[3] = {nullptr, nullptr, nullptr};
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);
    int32_t width = 720;
    int32_t height = 1280;
    int32_t useRecording = 0;
    if (argc >= 2) {
        napi_get_value_int32(env, args[0], &width);
        napi_get_value_int32(env, args[1], &height);
    }
    if (argc >= 3) {
        napi_get_value_int32(env, args[2], &useRecording);
    }
    if (width <= 0 || height <= 0) {
        return MakeInt(env, -10);
    }
    {
        std::lock_guard<std::mutex> lock(g_mutex);
        g_frame.clear();
        g_width = 0;
        g_height = 0;
        g_stride = 0;
    }
    g_error.store(0);
    g_frames.store(0);

    OH_AVScreenCapture *capture = OH_AVScreenCapture_Create();
    if (capture == nullptr) {
        return MakeInt(env, -1);
    }
    OH_AVScreenCaptureCallback callback{};
    callback.onError = OnError;
    callback.onAudioBufferAvailable = nullptr;
    callback.onVideoBufferAvailable = OnVideoBuffer;
    // 必须先 SetCallback 再 Init。
    OH_AVSCREEN_CAPTURE_ErrCode rc = OH_AVScreenCapture_SetCallback(capture, callback);
    if (rc != AV_SCREEN_CAPTURE_ERR_OK) {
        OH_AVScreenCapture_Release(capture);
        return MakeInt(env, -2);
    }
    OH_AVScreenCaptureConfig config{};
    config.captureMode = OH_CAPTURE_HOME_SCREEN;
    config.dataType = OH_ORIGINAL_STREAM;
    config.videoInfo.videoCapInfo.displayId = 0;
    config.videoInfo.videoCapInfo.missionIDs = nullptr;
    config.videoInfo.videoCapInfo.missionIDsLen = 0;
    config.videoInfo.videoCapInfo.videoFrameWidth = width;
    config.videoInfo.videoCapInfo.videoFrameHeight = height;
    config.videoInfo.videoCapInfo.videoSource = OH_VIDEO_SOURCE_SURFACE_RGBA;
    config.videoInfo.videoEncInfo.videoCodec = OH_H264;
    config.videoInfo.videoEncInfo.videoBitrate = 0;
    config.videoInfo.videoEncInfo.videoFrameRate = 0;
    rc = OH_AVScreenCapture_Init(capture, config);
    if (rc != AV_SCREEN_CAPTURE_ERR_OK) {
        OH_AVScreenCapture_Release(capture);
        return MakeInt(env, -3);
    }
    g_running.store(true);
    CAP_LOGI("lrc-capture: start mode=%{public}d size=%{public}dx%{public}d", useRecording, width, height);
    if (useRecording != 0) {
        rc = OH_AVScreenCapture_StartScreenRecording(capture);
    } else {
        rc = OH_AVScreenCapture_StartScreenCapture(capture);
    }
    CAP_LOGI("lrc-capture: start rc=%{public}d", static_cast<int32_t>(rc));
    if (rc != AV_SCREEN_CAPTURE_ERR_OK) {
        g_running.store(false);
        OH_AVScreenCapture_Release(capture);
        return MakeInt(env, -100 - static_cast<int32_t>(rc));
    }
    {
        std::lock_guard<std::mutex> lock(g_mutex);
        g_capture = capture;
    }
    return MakeInt(env, 0);
}

/** avCaptureStop() -> 0。 */
napi_value AvCaptureStop(napi_env env, napi_callback_info info) {
    (void)env;
    (void)info;
    g_running.store(false);
    OH_AVScreenCapture *capture = nullptr;
    {
        std::lock_guard<std::mutex> lock(g_mutex);
        capture = g_capture;
        g_capture = nullptr;
    }
    if (capture != nullptr) {
        OH_AVScreenCapture_StopScreenCapture(capture);
        OH_AVScreenCapture_Release(capture);
    }
    return MakeInt(env, 0);
}

/** avCaptureLatest() -> ArrayBuffer（RGBA，宽高由 avCaptureStatus 给出）或 null。 */
napi_value AvCaptureLatest(napi_env env, napi_callback_info info) {
    (void)info;
    std::vector<uint8_t> copy;
    {
        std::lock_guard<std::mutex> lock(g_mutex);
        if (g_width <= 0 || g_height <= 0 || g_frame.empty()) {
            napi_value nullValue = nullptr;
            napi_get_null(env, &nullValue);
            return nullValue;
        }
        copy = g_frame;
    }
    void *data = nullptr;
    napi_value buffer = nullptr;
    if (napi_create_arraybuffer(env, copy.size(), &data, &buffer) != napi_ok || data == nullptr) {
        napi_value nullValue = nullptr;
        napi_get_null(env, &nullValue);
        return nullValue;
    }
    std::memcpy(data, copy.data(), copy.size());
    return buffer;
}

/** avCaptureStatus() -> Int32Array[running, frames, error, width, height, stride]。 */
napi_value AvCaptureStatus(napi_env env, napi_callback_info info) {
    (void)info;
    int32_t values[6] = {0, 0, 0, 0, 0, 0};
    values[0] = g_running.load() ? 1 : 0;
    values[1] = static_cast<int32_t>(g_frames.load());
    values[2] = g_error.load();
    {
        std::lock_guard<std::mutex> lock(g_mutex);
        values[3] = g_width;
        values[4] = g_height;
        values[5] = g_stride;
    }
    void *data = nullptr;
    napi_value buffer = nullptr;
    napi_value view = nullptr;
    if (napi_create_arraybuffer(env, sizeof(values), &data, &buffer) != napi_ok || data == nullptr) {
        return MakeInt(env, -1);
    }
    std::memcpy(data, values, sizeof(values));
    if (napi_create_typedarray(env, napi_int32_array, 6, buffer, 0, &view) != napi_ok) {
        return MakeInt(env, -1);
    }
    return view;
}
}  // namespace

void RegisterLrcCapture(napi_env env, napi_value exports) {
    napi_property_descriptor desc[] = {
        {"avCaptureStart", nullptr, AvCaptureStart, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"avCaptureStop", nullptr, AvCaptureStop, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"avCaptureLatest", nullptr, AvCaptureLatest, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"avCaptureStatus", nullptr, AvCaptureStatus, nullptr, nullptr, nullptr, napi_default, nullptr},
    };
    napi_define_properties(env, exports, sizeof(desc) / sizeof(desc[0]), desc);
}
