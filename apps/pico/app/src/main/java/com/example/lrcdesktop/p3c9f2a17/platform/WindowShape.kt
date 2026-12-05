package com.example.lrcdesktop.p3c9f2a17.platform

import androidx.compose.runtime.mutableFloatStateOf

/**
 * 远端画面宽高比（width/height），驱动 Spatial 窗口容器按手机/桌面比例变化。
 * 手机竖屏约 0.465，桌面约 1.78。
 */
object WindowShape {
    val aspect = mutableFloatStateOf(16f / 9f)
}
