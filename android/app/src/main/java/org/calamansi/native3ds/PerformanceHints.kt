package org.calamansi.native3ds

import android.content.Context
import android.os.Build
import android.os.PerformanceHintManager
import android.util.Log
import androidx.annotation.RequiresApi

/**
 * Tells Android how long each frame's work took against the time it had, so the clocks follow the game
 * (CALAMANSI_PERF_HINTS). Used from the game thread only.
 */
@RequiresApi(Build.VERSION_CODES.S)
class PerformanceHints private constructor(private var session: PerformanceHintManager.Session?) {
    companion object {
        private const val TAG = "CalamansiNative"

        /** A session for [threads], or null where Android, the device or the game's profile has none. */
        fun start(context: Context, threads: IntArray?, frameNs: Long): PerformanceHints? {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S || threads == null || threads.isEmpty()) return null
            return try {
                val session = context.getSystemService(PerformanceHintManager::class.java)
                    ?.createHintSession(threads, frameNs)
                Log.i(TAG, "Performance hints for ${threads.size} threads: ${if (session != null) "on" else "not on this device"}")
                session?.let { PerformanceHints(it) }
            } catch (e: RuntimeException) {
                Log.w(TAG, "Performance hints: ${e.message}")
                null
            }
        }
    }

    fun setFrameTime(ns: Long) = use { it.updateTargetWorkDuration(ns) }

    fun report(workNs: Long) {
        if (workNs > 0) use { it.reportActualWorkDuration(workNs) }
    }

    fun close() {
        use { it.close() }
        session = null
    }

    /** A device that refuses a call gets no more of them. */
    private inline fun use(call: (PerformanceHintManager.Session) -> Unit) {
        val open = session ?: return
        try {
            call(open)
        } catch (e: RuntimeException) {
            Log.w(TAG, "Performance hints stopped: ${e.message}")
            session = null
        }
    }
}
