package com.example.lrcdesktop.p3c9f2a17

import com.example.lrcdesktop.p3c9f2a17.content.HomePage
import com.example.lrcdesktop.p3c9f2a17.platform.WindowShape
import com.pico.spatial.ui.design.PicoTheme
import com.pico.spatial.ui.foundation.dsl.Form
import com.pico.spatial.ui.foundation.dsl.SpatialAppScope
import com.pico.spatial.ui.foundation.dsl.WindowContainer
import com.pico.spatial.ui.foundation.dsl.WindowContainerSize
import com.pico.spatial.ui.platform.LengthUnit

/**
 * 窗口容器尺寸跟随远端画面比例：手机竖屏时面板变竖屏，桌面时保持横屏。
 *
 * 用 WindowContainerSize（米）而不是 manifest 的 1080x640dp：1080dp 面板约占 0.9m 宽，
 * 这里以长边 0.9m 归一化，短边 = 长边 × aspect。
 */
fun mainApp(scope: SpatialAppScope) =
    with(scope) {
        val aspect = WindowShape.aspect.floatValue
        val longSide = 0.9f
        val widthM = if (aspect >= 1f) longSide else longSide * aspect
        val heightM = if (aspect >= 1f) longSide / aspect else longSide
        WindowContainer(
            id = "YourPlanarWindowContainer",
            form = Form.Planar,
            defaultSize = WindowContainerSize(widthM, heightM, 0f, LengthUnit.Meters),
        ) {
            PicoTheme {
                HomePage()
            }
        }
    }
