# HarmonyOS 原生层：块解码/编码（zstd / 调色板 / 左预测）
cmake_minimum_required(VERSION 3.5.0)
project(lrc)

set(NATIVERENDER_ROOT_PATH ${CMAKE_CURRENT_SOURCE_DIR})

if(DEFINED PACKAGE_FIND_FILE)
    include(${PACKAGE_FIND_FILE})
endif()

include_directories(${NATIVERENDER_ROOT_PATH}
                    ${NATIVERENDER_ROOT_PATH}/include)

set(ZSTD_LIB ${NATIVERENDER_ROOT_PATH}/third_party/zstd-1.5.6/lib)
file(GLOB ZSTD_SOURCES CONFIGURE_DEPENDS
     ${ZSTD_LIB}/common/*.c
     ${ZSTD_LIB}/decompress/*.c
     ${ZSTD_LIB}/compress/*.c)

add_library(entry SHARED
    napi_init.cpp
    lrc_frame.cpp
    lrc_surface.cpp
    lrc_capture.cpp
    ${ZSTD_SOURCES})

target_include_directories(entry PRIVATE ${ZSTD_LIB})
target_compile_definitions(entry PRIVATE ZSTD_DISABLE_ASM ZSTD_LEGACY_SUPPORT=0)
target_link_libraries(entry PUBLIC libace_napi.z.so libace_ndk.z.so libnative_window.so libnative_buffer.so libnative_avscreen_capture.so libhilog_ndk.z.so)
