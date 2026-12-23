package org.calamansi.native3ds

import android.app.Activity
import android.app.AlertDialog
import android.util.Log
import org.calamansi.native3ds.ui.Sheet
import java.util.concurrent.atomic.AtomicInteger

/** Tells one SurfaceView's surfaces from another's, so a late callback of a replaced view can't touch its successor. */
object SurfaceGeneration {
    private val last = AtomicInteger()
    fun next(): Int = last.incrementAndGet()
}

/**
 * When the bottom screen is made again after its surface failed (a lost Vulkan surface is often passing): 5 tries,
 * 1 to 16 s apart. [reset] starts over, once the game is on screen again or a display changed. UI thread only.
 */
class SecondScreenRetry {
    private var failures = 0

    /** Milliseconds until the next try, or -1 when there is none left. */
    fun failed(): Long {
        failures++
        return if (givenUp()) -1 else FIRST_DELAY_MS shl (failures - 1)
    }

    fun givenUp(): Boolean = failures > TRIES

    fun reset() {
        failures = 0
    }

    private companion object {
        const val TRIES = 5
        const val FIRST_DELAY_MS = 1000L
    }
}

/** One log line whenever what keeps the game from running changes: a screen that stays black leaves a trace of why. */
class RunStateLog(private val tag: String) {
    private val state = linkedMapOf("resumed" to false, "focused" to false, "paused" to false, "surface" to false, "game" to false)

    @Synchronized
    fun set(what: String, on: Boolean) {
        if (state.put(what, on) == on) return
        val running = state.all { (key, value) -> value == (key != "paused") }
        val line = "RUN_STATE ${state.entries.joinToString(" ")} -> ${if (running) "running" else "not running"}"
        Log.i(tag, line)
        FlightLog.note(line)
    }
}

/** Why the game stopped, until the player has read it. [onEmulate] is null where the game can't be played that way instead. */
fun gameStoppedDialog(
    activity: Activity,
    message: String,
    canRebuild: Boolean,
    onRestart: () -> Unit,
    onRebuild: () -> Unit,
    onEmulate: (() -> Unit)?,
    onLeave: () -> Unit,
): AlertDialog = Sheet(activity)
    .setTitle("Game stopped")
    .setMessage(message)
    .setCancelable(false)
    .setPositiveButton("Return to library") { _, _ -> onLeave() }
    .setNegativeButton(if (canRebuild) "Build again" else "Restart") { _, _ -> if (canRebuild) onRebuild() else onRestart() }
    .also { sheet -> if (onEmulate != null) sheet.setNeutralButton("Play with emulation") { _, _ -> onEmulate() } }
    .show()
