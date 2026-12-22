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

    /** False when the game does not take the text: its keyboard is still open. */
    external fun nativeAnswerKeyboard(text: String, button: Int): Boolean

    /** 0 while no software keyboard is open, else a number of its own for each one. */
    external fun nativeKeyboardSerial(): Int

    /** An accelerometer (m/s²) or gyroscope (rad/s) reading as Android gives it. */
    external fun nativeMotionSample(gyroscope: Boolean, x: Float, y: Float, z: Float, timestampNs: Long)
    external fun nativeMotionSettings(
        forced: Boolean,
        rotation: Int,
        sensitivity: Float,
        invertX: Boolean,
        invertY: Boolean,
        invertZ: Boolean,
    )
    external fun nativeMotionReset()

    /** While true the game gets the frame's tilt instead of the sensors. */
    external fun nativeMotionSuspend(suspended: Boolean)

    /** Where the bottom screen is drawn: display slot, left, top, width, height; null while it does not show. */
    external fun nativeBottomPlace(): FloatArray?
    external fun nativeSetResScale(scale: Int)
    external fun nativeSetSwapScreens(swap: Boolean)
    external fun nativeSetAntiAliasing(mode: Int)
    external fun nativeGetStatsJson(): String
    external fun nativeStopSession()
}
