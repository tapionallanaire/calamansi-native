package org.calamansi.native3ds

import android.view.Surface
import java.nio.ByteBuffer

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
    external fun nativeWirelessStatusJson(): String
    external fun nativeDownloadPlayChildrenJson(): String
    external fun nativeDownloadPlayJoin(offer: Int)
}
