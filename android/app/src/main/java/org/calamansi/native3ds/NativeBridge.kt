package org.calamansi.native3ds

import android.view.Surface

interface BuildProgressCallback {
    /** secondsLeft is -1 while there is nothing to tell it by. */
    fun onProgress(pct: Int, message: String, secondsLeft: Int)
}

object NativeBridge {
    init {
        System.loadLibrary("calamansi_native")
    }

    external fun nativeGetSupportedTitlesJson(): String
    external fun nativeGetEnvSwitchesJson(): String
    external fun nativeJudgeDeviceJson(): String
    external fun nativeInspectDumpJson(dumpPath: String): String
    /** The build's manifest, {"outdated": why} for one that has to be built again, "" for none. */
    external fun nativeGetBuildManifestJson(buildDir: String): String
    external fun nativeCancelBuild()

    external fun nativeBuildTitle(
        dumpPath: String,
        buildDir: String,
        titleId: String,
        saveRoot: String,
        llvmDir: String,
        sysrootDir: String,
        jobs: Int,
        progressCb: BuildProgressCallback?,
    ): String

    external fun nativeStartSession(
        buildDir: String,
        saveRoot: String,
        customDriverPath: String,
        resScale: Int,
        swapScreens: Boolean,
    ): String

    /** Gives (or with null takes away) the top (0) or bottom (1) screen's surface; [generation] is its view's, see [SurfaceGeneration]. */
    external fun nativeSetSurface(slot: Int, generation: Int, surface: Surface?, width: Int, height: Int)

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
    ): Int

    // nativeStepFrame and nativeIdle: 0, -1 once the game ended (nativeTakeEndedMessage says why), or the
    // generation of a bottom surface that failed for good. Both on the game thread only.
    external fun nativeIdle(): Int
    external fun nativeTakeEndedMessage(): String
    external fun nativeClearShaderCache(buildDir: String): Long

    external fun nativePaceFrame(): Long
    external fun nativeHintThreads(): IntArray?
    external fun nativeSetPace(speedPercent: Int, frameCap: Int, interpolate: Boolean)
    external fun nativePictureTimes(count: Int): IntArray?
    external fun nativeSaveCaches()

    external fun nativeGetKeyboardPromptJson(): String
    external fun nativeAnswerKeyboard(text: String, button: Int)
    external fun nativeSetResScale(scale: Int)
    external fun nativeSetHalfResBottom(on: Boolean)
    external fun nativeSetSwapScreens(swap: Boolean)
    external fun nativeSetAntiAliasing(mode: Int)
    external fun nativeSetSound(volumePercent: Int, lowLatency: Boolean)
    external fun nativeSaveState(slot: Int): String
    external fun nativeLoadState(slot: Int, previous: Boolean, anyway: Boolean): String
    external fun nativeGetStatsJson(): String
    external fun nativeStopSession()
}
