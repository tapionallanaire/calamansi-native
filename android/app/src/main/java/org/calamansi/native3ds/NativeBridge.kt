package org.calamansi.native3ds

import android.view.Surface
import java.nio.ByteBuffer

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
    external fun nativeSetHalfResBottom(on: Boolean)
    external fun nativeSetSwapScreens(swap: Boolean)
    external fun nativeSetAntiAliasing(mode: Int)
    external fun nativeSetSound(volumePercent: Int, lowLatency: Boolean)
    external fun nativeSaveState(slot: Int): String
    external fun nativeLoadState(slot: Int, previous: Boolean, anyway: Boolean): String

    /** [ScreenSettings.toJson]; before a session starts, what it starts with. */
    external fun nativeSetScreens(json: String)

    /** The touched pixel of the bottom screen (x, y shl 16), -1 for none, -2 to open or close the one-screen popup. */
    external fun nativeMapTouch(slot: Int, x: Float, y: Float, width: Int, height: Int, dragging: Boolean): Int

    external fun nativeSetPokemonOptions(native60: Int, startSkip: Boolean)

    /** Puts away a touch screen the game brought over the top one by itself; false when none is there. */
    external fun nativeDismissTouchScreen(): Boolean
    external fun nativeOneScreenCredit(): String
    external fun nativeGetStatsJson(): String
    external fun nativeStopSession()

    external fun nativeSetFrameGeneration(multiplier: Int, flowPercent: Int, dir: String)
    external fun nativeImportLossless(library: String, dir: String): String
    external fun nativeFrameGenerationReady(dir: String): Boolean

    external fun nativeCapturesWanted(): Int
    external fun nativeAllowCaptures(captures: Int)
    external fun nativeCameraPicture(
        y: ByteBuffer,
        u: ByteBuffer,
        v: ByteBuffer,
        yStride: Int,
        uvStride: Int,
        uvStep: Int,
        width: Int,
        height: Int,
        turn: Int,
    )

    external fun nativeWirelessPlayer(nickname: String, consoleId: Long, files: String, folders: String)
    external fun nativeWirelessHost(name: String, port: Int, password: String): String
    external fun nativeWirelessJoin(address: String, password: String): String
    external fun nativeWirelessLeave()

    /** The seat in the room as text for the app's other process, which takes it over; see [WirelessRoom]. */
    external fun nativeWirelessHandOver(): String
    external fun nativeWirelessTakeOver(seat: String): String
    external fun nativeWirelessStatusJson(): String
    external fun nativeDownloadPlayChildrenJson(): String
    external fun nativeDownloadPlayJoin(offer: Int)

    external fun nativeGetExtrasJson(saveRoot: String, titleId: String): String
    external fun nativeSetExtra(saveRoot: String, dumpPath: String, titleId: String, extra: String, on: Boolean): String
}
