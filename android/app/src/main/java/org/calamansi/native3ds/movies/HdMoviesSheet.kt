package org.calamansi.native3ds.movies

import android.app.Activity
import android.os.Handler
import android.os.Looper
import android.widget.TextView
import org.calamansi.native3ds.GameSession
import org.calamansi.native3ds.game.RowSheet
import org.calamansi.native3ds.game.confirm
import org.calamansi.native3ds.game.tell
import org.calamansi.native3ds.game.toast
import java.io.IOException

/** A game's HD movies: import from a video, its progress and Stop, remove, and FFmpeg's licence. */
object HdMoviesSheet {
    private const val LICENCE = "licenses/FFMPEG.txt"
    private const val STATUS_MS = 500L

    /** What the row that opens this says. */
    fun badge(activity: Activity, titleIdHex: String): String? = when {
        HdMovies.importing == titleIdHex -> "Importing"
        HdMovies.folders(activity, titleIdHex).installed() -> "Installed"
        else -> null
    }

    fun show(activity: Activity, titleIdHex: String, titleName: String, hasDump: Boolean, onPickVideo: () -> Unit) {
        HdMovies.recover(activity, titleIdHex)
        val folders = HdMovies.folders(activity, titleIdHex)
        val main = Handler(Looper.getMainLooper())
        /** Which import the sheet was drawn with. */
        var drawn: String? = null
        var status: TextView? = null
        val sheet = RowSheet(activity, "HD movies") {
            val importing = HdMovies.importing
            drawn = importing
            status = null
            note(
                "Makes HD versions of the movies in $titleName from your own video of them, such as a disc rip or a recording. " +
                    "Everything stays on this device. It takes many minutes; keep the app open.",
            )
            HdMovies.resultOf(titleIdHex)?.takeIf { importing == null }?.let(::warn)
            if (importing != null) {
                if (importing != titleIdHex) warn("An import is running for another game.")
                status = note(HdMovies.status())
                row("stop", "Stop the import", "HD movies you already have stay as they are.") {
                    HdMovies.cancel()
                    toast(activity, "Stopping…")
                }
            } else {
                val why = HdMovies.unavailable() ?: "Choose the game's file first, under Files.".takeIf { !hasDump }
                row("add", "Import from your video", why ?: "MP4, MKV, TS, AVI or FLV of any size. Needs about 1.2 GB free.", run = if (why != null) null else ({ close(); onPickVideo() }))
                if (folders.installed()) {
                    row("trash", "Remove the HD movies", "The game plays its own again.") {
                        if (GameSession.playing(activity)) return@row toast(activity, "Close the running game first.")
                        confirm(activity, "Remove the HD movies?", "You can import them again from your video.", "Remove") {
                            val said = try {
                                folders.remove()
                                "HD movies removed."
                            } catch (e: IOException) {
                                e.message.orEmpty()
                            }
                            toast(activity, said)
                            draw()
                        }
                    }
                }
            }
            section("About")
            row("info", "Video decoding by FFmpeg", "LGPL 2.1 or later. Select for the licence and its source.") {
                val text = runCatching { activity.assets.open(LICENCE).bufferedReader().use { it.readText() } }.getOrDefault("This build has no FFmpeg.")
                tell(activity, "FFmpeg", text)
            }
        }
        val poll = object : Runnable {
            override fun run() {
                // an import outlives the activity, whose dialogs still say they are showing
                if (!sheet.showing || activity.isFinishing || activity.isDestroyed) return
                if (HdMovies.importing != drawn) sheet.draw() else if (drawn != null) status?.text = HdMovies.status()
                // a screen that sleeps would let Android stop the app halfway
                sheet.keepsScreenOn(drawn != null)
                main.postDelayed(this, STATUS_MS)
            }
        }
        sheet.closed = { main.removeCallbacks(poll) }
        sheet.show()
        main.post(poll)
    }
}
