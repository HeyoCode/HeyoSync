plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.heyosync.tv"
    compileSdk = 34

    defaultConfig {
        applicationId = "com.heyosync.tv"
        // 向下兼容 Android 5.0+ (API 21)，覆盖国内大量在役 Android 5.x/6.x 老款智能电视与盒子
        minSdk = 21
        targetSdk = 34
        versionCode = 10
        versionName = "0.1.9"

        // 严格锁定双 ARM ABI，严禁打入 x86/x86_64 导致 APK 膨胀突破 14MB 红线
        ndk {
            abiFilters += listOf("armeabi-v7a", "arm64-v8a")
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            // 研发与局域网自测阶段使用 debug 签名便于 ADB 无阻安装，正式发版替换正式签名配置
            signingConfig = signingConfigs.getByName("debug")
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro"
            )
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    packaging {
        resources {
            excludes += listOf(
                "META-INF/LICENSE*",
                "META-INF/NOTICE*",
                "META-INF/*.kotlin_module",
                "kotlin/**/*.kotlin_builtins"
            )
        }
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.13.1")

    // Jetpack Media3：4K MKV 原画直推 + 点播 fMP4 HLS + 多音轨与内/外挂 .srt/.ass/.vtt 字幕渲染
    implementation("androidx.media3:media3-exoplayer:1.4.1")
    implementation("androidx.media3:media3-exoplayer-hls:1.4.1")
    implementation("androidx.media3:media3-ui:1.4.1")

    // 若已运行 scripts/build-tv-ffmpeg-audio.ps1 编译出 LGPL 裁剪音频扩展 AAR，自动打入包内
    implementation(fileTree(mapOf("dir" to "libs", "include" to listOf("*.aar", "*.jar"))))
}
