package org.calamansi.native3ds

import android.app.Activity
import android.app.AlertDialog
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.Toast
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import kotlin.concurrent.thread

/** Fire Emblem Awakening's extras, each off until the player turns it on: Naga's Tear with Recall Fate, feet, Bonus Box. */
object AwakeningExtras {

    private class Extra(
        val id: String,
        val title: String,
        val summary: String,
        /** What the player has to agree to before it goes on. */
        val warning: String,
    )

    private val EXTRAS = listOf(
        Extra(
            "nagas_tear",
            "Naga's Tear & Recall Fate",
            "Adds Recall Fate to the battle map menu: go back to an earlier turn or action, ten times per battle.",
            "Robin and Chrom find Naga's Tear the next time you reach the world map, and your save remembers it from then on. " +
                "Recall Fate keeps up to 512 MB of the battle in memory.\n\nThis is experimental: back up your save first.",
        ),
        Extra(
            "feet",
            "Feet for Characters",
            "Gives the 3D characters feet that stay on the ground, made from your own copy of the game.",
            "",
        ),
        Extra(
            "bonus_box",
            "Bonus Box Content",
            "Delivers every SpotPass team, item, map and Double Duel challenger to Wireless > Bonus Box.",
            "Your save keeps what the Bonus Box receives: turning this off later does not take it back out. Back up your save first.",
        ),
    )

    private fun states(saveRoot: File, tid: String): Map<String, Boolean> {
        val list = try {
            JSONArray(NativeBridge.nativeGetExtrasJson(saveRoot.absolutePath, tid))
        } catch (_: Exception) {
            JSONArray()
        }
        return (0 until list.length()).associate { list.getJSONObject(it).let { extra -> extra.getString("id") to extra.getBoolean("on") } }
    }

    /** The game sheet's row that opens the extras, null for a game without any. */
    fun row(activity: Activity, tid: String, dumpPath: String, buildDir: File, saveRoot: File): LinearLayout? {
        val on = states(saveRoot, tid)
        if (on.isEmpty()) return null
        lateinit var row: LinearLayout
        row = CalamansiTheme.settingRow(
            activity,
            "Awakening Extras",
            "Recall Fate, feet for characters and Bonus Box content",
            badge(on.values.count { it }),
        ) {
            show(activity, tid, dumpPath, buildDir, saveRoot) { count -> CalamansiTheme.setBadge(row, badge(count)) }
        }
        return row
    }

    private fun badge(count: Int) = if (count == 0) "OFF" else "$count ON"

    private fun show(activity: Activity, tid: String, dumpPath: String, buildDir: File, saveRoot: File, onChanged: (Int) -> Unit) {
        val list = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            background = CalamansiTheme.roundRect(activity, CalamansiTheme.SURFACE, CalamansiTheme.STROKE, 18, 1)
            val pad = CalamansiTheme.dp(activity, 16)
            setPadding(pad, pad, pad, pad)
        }
        val overrides = try {
            JSONObject(NativeBridge.nativeGetBuildManifestJson(buildDir.absolutePath)).optInt("override_count", 0)
        } catch (_: Exception) {
            0
        }
        if (overrides == 0) {
            list.addView(
                CalamansiTheme.settingRow(
                    activity,
                    "Build the game again",
                    "The extras need code this build of the game does not have. They start working after a rebuild.",
                ),
            )
        }
        var busy = false
        val on = states(saveRoot, tid).toMutableMap()
        for (extra in EXTRAS) {
            lateinit var row: LinearLayout
            fun refresh() = CalamansiTheme.setBadge(row, if (on[extra.id] == true) "ON" else "OFF")
            fun change(turnOn: Boolean) {
                if (busy) return
                // the running game reads the files an extra would take away
                if (GameSession.playing(activity)) {
                    Toast.makeText(activity, "Close the game first.", Toast.LENGTH_LONG).show()
                    return
                }
                busy = true
                CalamansiTheme.setBadge(row, "WORKING…")
                thread(name = "awakening-extra") {
                    val error = NativeBridge.nativeSetExtra(saveRoot.absolutePath, dumpPath, tid, extra.id, turnOn)
                    val now = states(saveRoot, tid)
                    activity.runOnUiThread {
                        busy = false
                        on.putAll(now)
                        refresh()
                        onChanged(on.values.count { it })
                        if (error.isNotEmpty()) Toast.makeText(activity, error, Toast.LENGTH_LONG).show()
                    }
                }
            }
            row = CalamansiTheme.settingRow(activity, extra.title, extra.summary, "OFF") {
                val turnOn = on[extra.id] != true
                if (turnOn && extra.warning.isNotEmpty()) {
                    AlertDialog.Builder(activity)
                        .setTitle(extra.title)
                        .setMessage(extra.warning)
                        .setPositiveButton("Turn on") { _, _ -> change(true) }
                        .setNegativeButton("Cancel", null)
                        .show()
                } else {
                    change(turnOn)
                }
            }
            refresh()
            list.addView(row)
        }
        AlertDialog.Builder(activity).setView(ScrollView(activity).apply { addView(list) }).create().apply {
            window?.setBackgroundDrawableResource(android.R.color.transparent)
        }.show()
    }
}
