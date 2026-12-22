package org.calamansi.native3ds

import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.BatteryManager
import android.os.PowerManager
import java.io.File

/**
 * The games waiting to be built, in a file, so a queue of hours survives the app being closed or killed: what was
 * finished is gone from it, the rest goes on when the player says so. A game that fails stays in it for the next run.
 */
class BuildQueue(private val file: File) {
    data class Item(val titleId: String, val name: String, val dump: String)

    /** Whether builds follow each other now; false after a start of the app, a stop, or the last game. */
    @Volatile
    var running = false
        private set
    private val failed = mutableSetOf<String>()

    @Synchronized
    fun items(): List<Item> = if (!file.isFile) emptyList() else file.readLines().mapNotNull { line ->
        val f = line.split("\t")
        if (f.size == 3 && LaunchLink.isTitleId(f[0]) && f[2].isNotBlank()) Item(f[0], f[1], f[2]) else null
    }

    @Synchronized
    fun add(more: List<Item>) = write((items() + more).distinctBy { it.titleId })

    @Synchronized
    fun remove(titleId: String) = write(items().filter { it.titleId != titleId })

    @Synchronized
    fun run() {
        failed.clear()
        running = true
    }

    @Synchronized
    fun stop() {
        running = false
    }

    /** A build ended: a good one leaves the queue, a failed one is passed over until the queue is run again. */
    @Synchronized
    fun ended(titleId: String, ok: Boolean) {
        if (ok) remove(titleId) else failed += titleId
    }

    /** The next game to build; null, and no longer running, when there is none left to try. */
    @Synchronized
    fun next(): Item? {
        if (!running) return null
        return items().firstOrNull { it.titleId !in failed }.also { if (it == null) running = false }
    }

    private fun write(items: List<Item>) {
        fun clean(s: String) = s.replace(Regex("[\\t\\r\\n]"), " ")
        // a dump whose path can't be written on one line can't be queued; its own Build button still builds it
        val lines = items.filter { it.dump == clean(it.dump) }.map { "${it.titleId}\t${clean(it.name)}\t${it.dump}" }
        if (lines.isEmpty()) file.delete() else replaceFile(file, lines.joinToString("\n").toByteArray())
    }

    companion object {
        @Volatile private var shared: BuildQueue? = null

        /** The app's one queue: it goes on ([BuildJob.startNextQueued]) while Android makes the launcher's window anew. */
        fun get(context: Context): BuildQueue = shared ?: synchronized(this) {
            shared ?: BuildQueue(File(context.applicationContext.filesDir, "build_queue")).also { shared = it }
        }

        private const val LOW_BATTERY = 15

        /** Why the next build should wait, or null. Hours of compiling are what heats and drains a handheld most. */
        fun waitReason(context: Context): String? {
            val thermal = context.getSystemService(PowerManager::class.java)?.currentThermalStatus ?: 0
            val battery = context.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
            val scale = battery?.getIntExtra(BatteryManager.EXTRA_SCALE, 0) ?: 0
            val percent = if (scale > 0) battery!!.getIntExtra(BatteryManager.EXTRA_LEVEL, 0) * 100 / scale else 100
            return waitReason(thermal, percent, (battery?.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0) ?: 0) != 0)
        }

        fun waitReason(thermal: Int, batteryPercent: Int, charging: Boolean): String? = when {
            thermal >= PowerManager.THERMAL_STATUS_SEVERE -> "the device is hot"
            batteryPercent < LOW_BATTERY && !charging -> "the battery is at $batteryPercent%"
            else -> null
        }
    }
}
