package com.example.lrcdesktop.p3c9f2a17.platform

import android.view.KeyEvent
import com.pico.spatial.ui.platform.stub.SpatialLaunchActivity

class LaunchActivity : SpatialLaunchActivity() {
    // 只接管用户显式启用的快捷键。null 表示取消，不能用松手逻辑上传录音。
    internal var pushToTalk: ((Boolean?) -> Unit)? = null
        set(value) {
            cancelHold()
            field = value
        }
    private var pressed: Int? = null

    private fun cancelHold() {
        if (pressed != null) {
            pressed = null
            pushToTalk?.invoke(null)
        }
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus) cancelHold()
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent): Boolean {
        val handler = pushToTalk
        if (handler == null || (keyCode != KeyEvent.KEYCODE_BUTTON_X && keyCode != KeyEvent.KEYCODE_F8)) {
            return super.onKeyDown(keyCode, event)
        }
        if (event.repeatCount == 0 && pressed == null) {
            pressed = keyCode
            handler(true)
        }
        return true
    }

    override fun onKeyUp(keyCode: Int, event: KeyEvent): Boolean {
        if (pressed != keyCode) return super.onKeyUp(keyCode, event)
        pressed = null
        pushToTalk?.invoke(if (event.isCanceled) null else false)
        return true
    }
}
