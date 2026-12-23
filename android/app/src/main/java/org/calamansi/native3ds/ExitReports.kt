package org.calamansi.native3ds

import android.app.Activity
import android.app.ActivityManager
import android.app.ApplicationExitInfo
import android.content.Context
import android.os.Build
import android.os.SystemClock
import android.util.Log
import android.widget.Toast
import androidx.annotation.RequiresApi
import org.calamansi.native3ds.emulation.Emulation
import org.calamansi.native3ds.home.GameStart
import org.calamansi.native3ds.home.Library
import org.calamansi.native3ds.settings.Way
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.concurrent.Executors

/**
 * After a game or the launcher crashed, hung or was killed: saves a report with the flight log, logcat and Android's own
 * trace, once. Asked for each time the launcher comes to the front, which is where a dead game leaves the player.
 * How a process ended comes from the records Android keeps from API 30 on; before that a game that never closed is only
 * known to have ended.
 */
object ExitReports {
    private const val TAG = "CalamansiNative"
    private const val RECORDS_READ = 16
    private const val TRACE_BYTES = 256 shl 10

    /** Android writes the record a moment after the launcher is back on screen. */
    private const val RECORD_TRIES = 10
    private const val RECORD_WAIT_MS = 300L

    /** Longer than GameActivity gives a game to close. */
    private const val CLOSING_WAIT_MS = 20_000L

    private val reader = Executors.newSingleThreadExecutor()

    /** The game that failed while it was starting, and where its report is (null: it could not be saved). */
    class FailedStart(val note: GameSession.Note, val report: String?)

    /** What Android's reason for an exit means here; null for one that is no fault (closed, swiped away, updated). */
    fun faultKind(reason: Int): String? = when (reason) {
        ApplicationExitInfo.REASON_CRASH, ApplicationExitInfo.REASON_CRASH_NATIVE -> "crash"
        ApplicationExitInfo.REASON_ANR -> "hang"
        // the system ended it: no crash report exists, so these are the only record
        ApplicationExitInfo.REASON_LOW_MEMORY, ApplicationExitInfo.REASON_SIGNALED,
        ApplicationExitInfo.REASON_EXCESSIVE_RESOURCE_USAGE, ApplicationExitInfo.REASON_FREEZER,
        -> "killed"
        else -> null
    }

    /** [onFailedStart] runs on the UI thread when a game crashed or hung before it got going. */
    fun check(activity: Activity, onFailedStart: (FailedStart) -> Unit) {
        val app = activity.applicationContext
        reader.execute {
            try {
                val ended = takeEnded(app)
                val failed = if (Build.VERSION.SDK_INT >= 30) withRecords(app, ended) else withoutRecords(app, ended)
                if (failed != null) activity.runOnUiThread { if (!activity.isFinishing && !activity.isDestroyed) onFailedStart(failed) }
            } catch (e: Exception) {
                Log.e(TAG, "Looking at how the last run ended", e)
            }
        }
    }

    /**
     * The launcher is often in front before the game's process is gone: a Java crash is still being handled, or the game
     * hangs while it closes and is ended only later. So a game that still runs is waited for a while.
     */
    private fun takeEnded(app: Context): GameSession.Note? {
        val until = SystemClock.elapsedRealtime() + CLOSING_WAIT_MS
        while (GameSession.playing(app) && SystemClock.elapsedRealtime() < until) Thread.sleep(RECORD_WAIT_MS)
        return GameSession.takeEnded(app)
    }

    private fun withoutRecords(app: Context, ended: GameSession.Note?): FailedStart? {
        if (ended != null) report(app, "ended", "${ended.name} ended without closing", flight(app))
        return null
    }

    @RequiresApi(30)
    private fun withRecords(app: Context, ended: GameSession.Note?): FailedStart? {
        var exits = records(app)
        var exit = ended?.let { exitOf(it, exits) }
        for (i in 0 until RECORD_TRIES) {
            if (ended == null || exit != null) break
            Thread.sleep(RECORD_WAIT_MS)
            exits = records(app)
            exit = exitOf(ended, exits)
        }

        val seenFile = File(GameSession.folder(app), "exits_seen")
        val seen = runCatching { seenFile.readText().toLong() }.getOrNull()
        replaceFile(seenFile, (exits.maxOfOrNull { it.timestamp } ?: 0L).coerceAtLeast(seen ?: System.currentTimeMillis()).toString().toByteArray())

        if (ended != null) {
            val kind = if (exit == null) "ended" else faultKind(exit.reason)
            if (kind == null) {
                // the player closed it: its log stays the newest game's, for Save log
                if (!GameSession.playing(app)) GameSession.endedRing(app).renameTo(GameSession.ring(app))
                return null
            }
            val how = exit?.let(::describe) ?: "ended without closing, and Android kept no record of how"
            if ((kind == "crash" || kind == "hang") && GameStart.lastWay(app, ended.titleId) == Way.NATIVE) {
                Emulation.nativeCrashed(app, ended.titleId)
                // its tile says how it runs now
                if (GameStart.emulationWorks) app.mainExecutor.execute { Library.refresh(app) }
            }
            val saved = report(app, kind, "${ended.name} $how", flight(app), exit, exits)
            return if ((kind == "crash" || kind == "hang") && ended.state == GameSession.State.STARTING) FailedStart(ended, saved) else null
        }
        // the launcher's own crash. The game's process is known from its note alone, since it ends itself when a game
        // closes; and a driver that crashes the shader precompile (:shaders) costs the player nothing.
        val fault = exits.firstOrNull {
            seen != null && it.timestamp > seen && ':' !in it.processName && faultKind(it.reason) in listOf("crash", "hang")
        } ?: return null
        report(app, faultKind(fault.reason)!!, "the app (${fault.processName}) ${describe(fault)}", "", fault, exits)
        return null
    }

    private fun flight(app: Context): String {
        val ring = GameSession.endedRing(app)
        return FlightLog.read(ring.path).also { ring.delete() }
    }

    private fun report(
        app: Context, kind: String, reason: String, flight: String,
        exit: ApplicationExitInfo? = null, exits: List<ApplicationExitInfo> = emptyList(),
    ): String? {
        Log.e(TAG, "Last run: $reason")
        return try {
            val body = StringBuilder(LogExport.diagnostics(app, null)).append('\n').append(flight)
            var tombstone: ByteArray? = null
            if (Build.VERSION.SDK_INT >= 30) {
                body.append("\n---- Recent exits, newest first ----\n")
                exits.forEach { body.append("${stamp(it.timestamp)} ${it.processName} ${describe(it)}, ${it.rss shr 10} MB\n") }
                val trace = exit?.let(::trace)
                // a hang's trace is text (every thread's stack); a native crash's is Android's binary tombstone
                if (exit?.reason == ApplicationExitInfo.REASON_CRASH_NATIVE) tombstone = trace
                else if (trace != null) body.append("\n---- Android's trace ----\n").append(String(trace))
            }
            body.append("\n---- logcat ----\n").append(LogExport.logcat())
            val path = LogExport.save(app, kind, reason, body.toString())
            tombstone?.let {
                LogExport.publish(app, path.substringAfterLast('/').removeSuffix(".txt") + ".tombstone.pb", "application/octet-stream", it)
            }
            say(app, "$reason. Report saved to $path")
            path
        } catch (e: Exception) {
            Log.e(TAG, "Saving the report", e)
            say(app, "$reason. Its report could not be saved: ${e.message}")
            null
        }
    }

    private fun say(app: Context, text: String) = app.mainExecutor.execute { Toast.makeText(app, text, Toast.LENGTH_LONG).show() }

    @RequiresApi(30)
    private fun records(app: Context): List<ApplicationExitInfo> =
        app.getSystemService(ActivityManager::class.java).getHistoricalProcessExitReasons(null, 0, RECORDS_READ)

    @RequiresApi(30)
    private fun exitOf(note: GameSession.Note, exits: List<ApplicationExitInfo>): ApplicationExitInfo? =
        exits.firstOrNull { it.pid == note.pid && it.timestamp >= note.startedMs }

    @RequiresApi(30)
    private fun describe(e: ApplicationExitInfo): String {
        val what = when (e.reason) {
            ApplicationExitInfo.REASON_CRASH -> "crashed (Java)"
            ApplicationExitInfo.REASON_CRASH_NATIVE -> "crashed (native)"
            ApplicationExitInfo.REASON_ANR -> "stopped responding"
            ApplicationExitInfo.REASON_LOW_MEMORY -> "was killed for memory"
            ApplicationExitInfo.REASON_SIGNALED -> "was ended by a signal"
            ApplicationExitInfo.REASON_EXCESSIVE_RESOURCE_USAGE -> "was killed for resource use"
            ApplicationExitInfo.REASON_FREEZER -> "was killed while frozen"
            ApplicationExitInfo.REASON_USER_REQUESTED, ApplicationExitInfo.REASON_USER_STOPPED -> "was closed by the user"
            else -> "ended (reason ${e.reason})"
        }
        return "$what at ${stamp(e.timestamp)}, status ${e.status}" + e.description?.let { ", $it" }.orEmpty()
    }

    private fun stamp(ms: Long): String = SimpleDateFormat("yyyy-MM-dd HH:mm:ss", Locale.ROOT).format(Date(ms))

    @RequiresApi(30)
    private fun trace(e: ApplicationExitInfo): ByteArray? = runCatching {
        e.traceInputStream?.use { input ->
            val out = java.io.ByteArrayOutputStream()
            val buffer = ByteArray(8192)
            while (out.size() < TRACE_BYTES) {
                val n = input.read(buffer)
                if (n < 0) break
                out.write(buffer, 0, n)
            }
            out.toByteArray().takeIf { it.isNotEmpty() }
        }
    }.onFailure { Log.w(TAG, "Reading the exit's trace", it) }.getOrNull()
}
