package org.calamansi.native3ds.ingame

import android.content.Context
import org.calamansi.native3ds.replaceFile
import java.io.File

/**
 * How long each game was played on this device: a file per game with the milliseconds. Only the game's process writes
 * them, the launcher reads them.
 */
object PlayTime {
    fun dir(context: Context) = File(context.filesDir, "playtime")

    /** Null for a game that was never counted. */
    fun of(dir: File, tid: String): Long? = try {
        File(dir, tid).readText().trim().toLongOrNull()?.takeIf { it >= 0 }
    } catch (_: java.io.IOException) {
        null
    }

    @Synchronized
    fun add(dir: File, tid: String, ms: Long) {
        if (ms > 0 && tid.isNotBlank()) replaceFile(File(dir, tid), ((of(dir, tid) ?: 0L) + ms).toString().toByteArray())
    }

    /** "Just started", "42 min", "2 h 5 min". */
    fun say(ms: Long): String {
        val minutes = ms / 60_000
        return when {
            minutes < 1 -> "Just started"
            minutes < 60 -> "$minutes min"
            minutes % 60 == 0L -> "${minutes / 60} h"
            else -> "${minutes / 60} h ${minutes % 60} min"
        }
    }
}
