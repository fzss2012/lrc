package com.example.lrcdesktop.p3c9f2a17.platform

import android.app.Application
import com.pico.spatial.ui.foundation.dsl.launch
import com.example.lrcdesktop.p3c9f2a17.mainApp

class SpatialApplication : Application() {
    override fun onCreate() {
        super.onCreate()
        launch(::mainApp)
    }
}
