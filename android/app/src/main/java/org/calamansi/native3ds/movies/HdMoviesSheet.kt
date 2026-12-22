package org.calamansi.native3ds.movies

import android.app.Activity
import android.app.AlertDialog
import android.graphics.Typeface
import android.os.Handler
import android.os.Looper
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import org.calamansi.native3ds.CalamansiTheme
import org.calamansi.native3ds.GameSession
import java.io.IOException

/** The HD movies dialog: import from a video, its progress and Stop, remove, and FFmpeg's licence. */
object HdMoviesSheet {
    private const val LICENCE = "licenses/FFMPEG.txt"
    private const val STATUS_MS = 500L

    /** The badge of the game's row in its detail sheet. */
    fun badge(activity: Activity, titleIdHex: String): String = when {
        HdMovies.importing == titleIdHex -> "IMPORTING"
        HdMovies.folders(activity, titleIdHex).installed() -> "ACTIVE"
        else -> "IMPORT"
    }

    fun show(activity: Activity, titleIdHex: String, titleName: String, hasDump: Boolean, onPickVideo: () -> Unit) {
        HdMovies.recover(activity, titleIdHex)
        val folders = HdMovies.folders(activity, titleIdHex)
        val importing = HdMovies.importing
        val container = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            background = CalamansiTheme.roundRect(activity, CalamansiTheme.SURFACE, CalamansiTheme.STROKE, 18, 1)
            val p = CalamansiTheme.dp(activity, 16)
            setPadding(p, p, p, p)
        }
        val dialog = AlertDialog.Builder(activity).setView(ScrollView(activity).apply { addView(container) }).create()
        dialog.window?.setBackgroundDrawableResource(android.R.color.transparent)

        container.addView(label(activity, "HD Movies", CalamansiTheme.TEXT_PRIMARY, 18f).apply { typeface = Typeface.DEFAULT_BOLD })
        container.addView(
            label(
                activity,
                "$titleName\nMakes HD versions of the game's anime movies from your own video of them (a disc rip or a recording). " +
                    "Everything stays on this device. It takes many minutes; keep the app open.",
                CalamansiTheme.TEXT_SECONDARY,
                12f,
            ),
        )
        HdMovies.resultOf(titleIdHex)?.takeIf { importing == null }?.let {
            container.addView(label(activity, it, CalamansiTheme.LIME_BRIGHT, 12.5f))
        }

        if (importing != null) {
            if (importing != titleIdHex) {
                container.addView(label(activity, "An import is running for another game.", CalamansiTheme.TEXT_SECONDARY, 12f))
            }
            val status = label(activity, HdMovies.status(), CalamansiTheme.TEXT_PRIMARY, 13f)
            container.addView(status)
            // a screen that sleeps would let the system stop the app halfway
            container.keepScreenOn = true
            container.addView(
                CalamansiTheme.settingRow(activity, "Stop the import", "Any HD movies already installed stay as they are", "STOP") {
                    HdMovies.cancel()
                    Toast.makeText(activity, "Stopping…", Toast.LENGTH_SHORT).show()
                },
            )
            val main = Handler(Looper.getMainLooper())
            val poll = object : Runnable {
                override fun run() {
                    // an import outlives the activity, whose dialogs still say they are showing
                    if (!dialog.isShowing || activity.isFinishing || activity.isDestroyed) return
                    if (HdMovies.importing == null) {
                        dialog.dismiss()
                        show(activity, titleIdHex, titleName, hasDump, onPickVideo)
                        return
                    }
                    status.text = HdMovies.status()
                    main.postDelayed(this, STATUS_MS)
                }
            }
            dialog.setOnShowListener { main.post(poll) }
            dialog.setOnDismissListener { main.removeCallbacks(poll) }
        } else {
            val why = HdMovies.unavailable() ?: "Pick the game's dump first.".takeIf { !hasDump }
            container.addView(
                CalamansiTheme.settingRow(
                    activity,
                    "Import from your video",
                    why ?: "MP4, MKV, TS, AVI or FLV of any size; needs about 1.2 GB free",
                    if (why == null) "PICK" else "UNAVAILABLE",
                ) {
                    if (why == null) {
                        dialog.dismiss()
                        onPickVideo()
                    } else {
                        Toast.makeText(activity, why, Toast.LENGTH_LONG).show()
                    }
                },
            )
            if (folders.installed()) {
                container.addView(
                    CalamansiTheme.settingRow(activity, "Remove the HD movies", "The game plays its own again", "REMOVE") {
                        if (GameSession.playing(activity)) {
                            Toast.makeText(activity, "Close the running game first.", Toast.LENGTH_LONG).show()
                            return@settingRow
                        }
                        AlertDialog.Builder(activity)
                            .setTitle("Remove the HD movies?")
                            .setPositiveButton("Remove") { _, _ ->
                                val message = try {
                                    folders.remove()
                                    "HD movies removed."
                                } catch (e: IOException) {
                                    e.message
                                }
                                Toast.makeText(activity, message, Toast.LENGTH_SHORT).show()
                                dialog.dismiss()
                            }
                            .setNegativeButton("Cancel", null)
                            .show()
                    },
                )
            }
        }
        container.addView(
            CalamansiTheme.settingRow(activity, "Video decoding by FFmpeg", "LGPL 2.1 or later; tap for the licence and its source") {
                val text = runCatching { activity.assets.open(LICENCE).bufferedReader().use { it.readText() } }
                    .getOrDefault("This build has no FFmpeg.")
                AlertDialog.Builder(activity).setTitle("FFmpeg").setMessage(text).setPositiveButton("Close", null).show()
            },
        )
        container.addView(
            CalamansiTheme.pillButton(activity, "Close", CalamansiTheme.SURFACE_ELEVATED, CalamansiTheme.TEXT_SECONDARY, CalamansiTheme.STROKE) {
                dialog.dismiss()
            },
        )
        dialog.show()
    }

    private fun label(activity: Activity, value: String, color: Int, size: Float) = TextView(activity).apply {
        text = value
        setTextColor(color)
        textSize = size
        setPadding(0, 0, 0, CalamansiTheme.dp(activity, 10))
    }
}
