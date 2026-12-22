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

    external fun nativeGetKeyboardPromptJson(): String
    external fun nativeAnswerKeyboard(text: String, button: Int)
    external fun nativeSetResScale(scale: Int)
    external fun nativeSetSwapScreens(swap: Boolean)
    external fun nativeSetAntiAliasing(mode: Int)

    /** [ScreenSettings.toJson]; before a session starts, what it starts with. */
    external fun nativeSetScreens(json: String)

    /** Shows the last picture again without running the game, for a change while it is paused. */
    external fun nativeRedraw()

    /** The touched pixel of the bottom screen (x, y shl 16), -1 for none, -2 to open or close the one-screen popup. */
    external fun nativeMapTouch(slot: Int, x: Float, y: Float, width: Int, height: Int, dragging: Boolean): Int
    external fun nativeGetStatsJson(): String
    external fun nativeStopSession()
}
