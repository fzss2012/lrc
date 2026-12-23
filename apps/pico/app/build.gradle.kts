plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.android)
    alias(libs.plugins.compose.compiler)
}

android {
    namespace = "com.example.lrcdesktop.p3c9f2a17"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.example.lrcdesktop.p3c9f2a17"
        // PICO 开发者平台的公开应用 ID。留空时直接使用 Android 系统语音服务。
        val picoAppId = providers.gradleProperty("PICO_APP_ID")
            .orElse(providers.environmentVariable("PICO_APP_ID")).orNull.orEmpty().trim()
        // PPS 用 Bundle.getString 读取 ID，避免 aapt2 把纯数字识别为 Int。
        manifestPlaceholders["picoAppId"] =
            if (picoAppId.toIntOrNull() != null) "\\$picoAppId" else picoAppId
        minSdk = 35
        targetSdk = 35
        versionCode = 2
        versionName = "0.2.0-rc.1"

        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        ndk {
            abiFilters.add("arm64-v8a")
            abiFilters.add("x86_64")
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro"
            )
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_11
        targetCompatibility = JavaVersion.VERSION_11
    }
    kotlinOptions {
        jvmTarget = "11"
        // 让接口默认方法编译成真正的 JVM default 方法：否则匿名对象实现（如 LrcSession.Listener）
        // 在调用新增的默认回调时会抛 AbstractMethodError（真机踩坑，2026-12-05）。
        freeCompilerArgs = listOf("-Xjvm-default=all")
    }
    buildFeatures {
        compose = true
    }
    testOptions {
        unitTests {
            // 纯 JVM 单测里 android.graphics.Bitmap 等返回默认值（null/0），便于测试视口逻辑
            isReturnDefaultValues = true
        }
    }
}

// conformance 测试读仓库根下的 spec/vectors（三端共用同一组向量）。
// rootProject = apps/pico，再上两级是仓库根。
tasks.withType<Test>().configureEach {
    val specDir = rootProject.projectDir.parentFile.parentFile.resolve("spec/vectors")
    inputs.dir(specDir)
    systemProperty("lrc.spec.dir", specDir.absolutePath)
}

dependencies {
    implementation(libs.androidx.core.ktx)
    implementation(platform(libs.spatial.bom))
    implementation(libs.spatial.core)
    implementation(libs.spatial.ui.platform)
    implementation(libs.spatial.ui.foundation)
    implementation(libs.spatial.ui.design)
    implementation(libs.spatial.ui.sense)
    implementation(libs.spatial.ui.tracking)
    implementation(libs.androidx.ui.tooling)
    implementation(libs.androidx.annotation)
    implementation(libs.androidx.appcompat)
    implementation("com.pico.pps:platform-service-speech:1.0.0")
    implementation(files("libs/zstd-jni-1.5.6-8.aar"))
    testImplementation(libs.junit)
    androidTestImplementation(libs.androidx.junit)
    androidTestImplementation(libs.androidx.espresso.core)
    debugImplementation(libs.androidx.ui.tooling.preview)
}

configurations.all {
    resolutionStrategy {
        exclude("androidx.compose.ui", "ui")
        exclude("androidx.compose.ui", "ui-graphics")
        exclude("androidx.compose.ui", "ui-text")
        exclude("androidx.compose.foundation", "foundation")
    }
}
