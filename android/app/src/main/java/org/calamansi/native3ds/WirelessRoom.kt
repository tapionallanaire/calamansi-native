package org.calamansi.native3ds

import android.app.Activity
import android.content.Context
import android.os.SystemClock
import android.util.Log
import android.widget.Toast
import java.io.File
import java.util.concurrent.Executors

/**
 * The player's seat in a wireless room as it goes from the launcher to a game and back: each game is a process of its
 * own, and the runtime's room belongs to one process (wireless.rs, hand_over). A room opened in the launcher stays open
 * there; one opened in a game closes with it, and the launcher opens it again.
 */
object WirelessRoom {
    const val EXTRA = "wireless_room"

    /** Joining and opening rooms wait on the network, one at a time. */
    val worker = Executors.newSingleThreadExecutor { Thread(it, "wireless") }

    /** The seat a game has now. */
    private var lent: String? = null

    private fun returned(context: Context) = File(GameSession.folder(context), "room")

    /** For the game that is about to start, in [EXTRA]; empty when the player is in no room. */
    fun lend(): String = NativeBridge.nativeWirelessHandOver().also { lent = it.ifEmpty { null } }

    /** In the game's process, as it closes. */
    fun giveBack(context: Context) {
        try {
            replaceFile(returned(context), NativeBridge.nativeWirelessHandOver().toByteArray())
        } catch (e: java.io.IOException) {
            Log.w("CalamansiNative", "The wireless room is not noted", e)
        }
    }

    /** The launcher is in front again: once the game has closed, back to the room it was in; a crash leaves the one it had. */
    fun takeBack(activity: Activity) {
        val app = activity.applicationContext
        val file = returned(app)
        if (GameSession.open(app) != null || lent == null && !GameSession.playing(app) && !file.exists()) return
        worker.execute {
            val until = SystemClock.elapsedRealtime() + 20_000 // GameActivity ends a game that hangs after 15 s
            while (GameSession.playing(app) && SystemClock.elapsedRealtime() < until) Thread.sleep(100)
            if (GameSession.playing(app)) return@execute
            val seat = runCatching { file.readText() }.getOrNull() ?: lent ?: return@execute
            file.delete()
            if (seat.isEmpty() && lent == null) return@execute // a room opened meanwhile stays
            lent = null
            val problem = NativeBridge.nativeWirelessTakeOver(seat)
            if (problem.isNotEmpty()) activity.runOnUiThread { Toast.makeText(app, "You left the wireless room: $problem", Toast.LENGTH_LONG).show() }
        }
    }
}
