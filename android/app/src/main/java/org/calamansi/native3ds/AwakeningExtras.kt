package org.calamansi.native3ds

import android.app.Activity
import android.widget.LinearLayout
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.game.RowSheet
import org.calamansi.native3ds.game.confirm
import org.calamansi.native3ds.game.toast
import org.calamansi.native3ds.game.working
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.IOException

/** Fire Emblem Awakening's extras, each off until the player turns it on: Naga's Tear with Recall Fate, feet, Bonus Box. */
object AwakeningExtras {
    private const val AWAKENING = "00040000000A0500"

    fun has(tid: String) = GameKey.programId(tid) == AWAKENING

    /** What the row that opens them says; null while none is on. */
    fun says(saveRoot: File, tid: String): String? = states(saveRoot, tid).values.count { it }.let { if (it == 0) null else "$it on" }

    private class Extra(
        val id: String,
        val icon: String,
        val title: String,
        val summary: String,
        /** What the player has to agree to before it goes on. */
        val warning: String,
    )

    private val EXTRAS = listOf(
        Extra(
            "nagas_tear",
            "history",
            "Naga's Tear and Recall Fate",
            "Adds Recall Fate to the battle map menu: go back to an earlier turn or action, ten times per battle.",
            "Robin and Chrom find Naga's Tear the next time you reach the world map, and your save remembers it from then on. " +
                "Recall Fate keeps up to 512 MB of the battle in memory.\n\nThis is experimental: back up your save first.",
        ),
        Extra(
            "feet",
            "user",
            "Feet for characters",
            "Gives the 3D characters feet that stay on the ground, made from your own copy of the game.",
            "",
        ),
        Extra(
            "bonus_box",
            "dlc",
            "Bonus Box content",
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

    /** The row on today's game sheet; null for a game without any. */
    fun row(activity: Activity, tid: String, dumpPath: String, buildDir: File, saveRoot: File): LinearLayout? {
        if (states(saveRoot, tid).isEmpty()) return null
        fun badge() = says(saveRoot, tid) ?: "OFF"
        lateinit var row: LinearLayout
        row = CalamansiTheme.settingRow(activity, "Extras", "Recall Fate, feet for characters and Bonus Box content", badge()) {
            show(activity, tid, dumpPath, buildDir, saveRoot) { CalamansiTheme.setBadge(row, badge()) }
        }
        return row
    }

    fun show(activity: Activity, tid: String, dumpPath: String, buildDir: File, saveRoot: File, changed: () -> Unit) {
        val overrides = try {
            JSONObject(NativeBridge.nativeGetBuildManifestJson(buildDir.absolutePath)).optInt("override_count", 0)
        } catch (_: Exception) {
            0
        }
        RowSheet(activity, "Extras") {
            fun change(extra: Extra, on: Boolean) = working(activity, extra.title, stops = false, {
                val error = NativeBridge.nativeSetExtra(saveRoot.absolutePath, dumpPath, tid, extra.id, on)
                if (error.isNotEmpty()) throw IOException(error)
            }) {
                draw()
                changed()
            }
            if (overrides == 0) warn("Build the game again: this build does not have the code the extras need. They work after that.")
            val on = states(saveRoot, tid)
            for (extra in EXTRAS) {
                switch(extra.icon, extra.title, extra.summary, on[extra.id] == true) { turnOn ->
                    // back to how it is until it is done; the sheet is drawn again then
                    draw()
                    when {
                        // the running game reads the files an extra would take away
                        GameSession.playing(activity) -> toast(activity, "Close the game first.")
                        turnOn && extra.warning.isNotEmpty() -> confirm(activity, extra.title, extra.warning, "Turn on") { change(extra, true) }
                        else -> change(extra, turnOn)
                    }
                }
            }
        }.show()
    }
}
