package org.calamansi.native3ds

import android.view.Surface

interface BuildProgressCallback {
    fun onProgress(pct: Int, message: String)
}

object NativeBridge {
    init {
        System.loadLibrary("calamansi_native")
    }

    external fun nativeGetSupportedTitlesJson(): String
    external fun nativeGetEnvSwitchesJson(): String
    external fun nativeJudgeDeviceJson(): String
    external fun nativeInspectDumpJson(dumpPath: String): String
    external fun nativeGetBuildManifestJson(buildDir: String): String
    external fun nativeCancelBuild()

    external fun nativeBuildTitle(
        dumpPath: String,
        buildDir: String,
        titlesDir: String,
        llvmDir: String,
        jobs: Int,
        progressCb: BuildProgressCallback?,
    ): String

    external fun nativeStartSession(
        buildDir: String,
        saveRoot: String,
        customDriverPath: String,
        resScale: Int,
        swapScreens: Boolean,
        primarySurface: Surface?,
        primaryW: Int,
        primaryH: Int,
    ): String

    external fun nativeSetSurface(slot: Int, surface: Surface?, width: Int, height: Int)

    external fun nativeStepFrame(
        buttonsMask: Int,
        stickX: Float,
        stickY: Float,
        cstickX: Float,
        cstickY: Float,
        touchPressed: Boolean,
        touchX: Int,
        touchY: Int,
        tiltX: Float,
        tiltY: Float,
    )

    external fun nativePaceFrame(): Long
    external fun nativeHintThreads(): IntArray?
    external fun nativeSetPace(speedPercent: Int, frameCap: Int, interpolate: Boolean)
    external fun nativePictureTimes(count: Int): IntArray?
    external fun nativeSaveCaches()

    external fun nativeGetKeyboardPromptJson(): String
    external fun nativeAnswerKeyboard(text: String, button: Int)
    external fun nativeSetResScale(scale: Int)
    external fun nativeSetSwapScreens(swap: Boolean)
    external fun nativeSetAntiAliasing(mode: Int)
    external fun nativeGetStatsJson(): String
    external fun nativeStopSession()
}
