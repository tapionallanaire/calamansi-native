package org.calamansi.native3ds

import android.widget.LinearLayout
import androidx.appcompat.app.AppCompatActivity
import org.calamansi.native3ds.game.CheatSheet
import org.calamansi.native3ds.game.GameActions
import org.calamansi.native3ds.game.GamePage
import org.calamansi.native3ds.settings.SettingsTable
import org.json.JSONObject
import java.io.File

/** What the start screen of before still calls, led to the game's page. It goes with that start screen. */
class GameSheets(private val act: AppCompatActivity) {
    fun showGame(tid: String, name: String, dump: String, buildDir: File) = GamePage.open(act, tid, SettingsTable.AREA_OPTIONS)

    fun showCheats(tid: String, name: String) = CheatSheet.show(act, tid)

    fun clearShaders(buildDir: File, done: () -> Unit) = GameActions.clearShaders(act, buildDir.name, done)
}

/** A game's enhancements, for the in-game panel; [choose] gets the names now on, one on each line. */
internal fun enhancementRows(box: LinearLayout, rows: List<Enhancement>, choose: (String) -> Unit) {
    val (rates, others) = rows.partition { it.rate }
    if (others.isNotEmpty()) {
        box.header("Enhancements")
        for (row in others) {
            box.row(row.label, row.summary, if (row.on) "ON" else "OFF") { choose(Enhancement.choose(rows, row.name, !row.on)) }
        }
    }
    if (rates.isNotEmpty()) {
        box.header("Frame Rate")
        box.row("Original", "The game's own frame rate", if (rates.none { it.on }) "ACTIVE" else null) { choose(Enhancement.chooseOwnRate(rows)) }
        for (row in rates) {
            box.row(row.label, row.summary, if (row.on) "ACTIVE" else null) { choose(Enhancement.choose(rows, row.name, true)) }
        }
    }
}

/** A game's cheats, those that can't run without a switch. */
internal fun cheatRows(box: LinearLayout, cheats: List<JSONObject>, set: (name: String, on: Boolean) -> Unit) {
    box.header("Cheats")
    if (cheats.isEmpty()) box.row("No Cheats Yet", "Add or import them in the launcher, under the game's options")
    for (cheat in cheats) {
        val name = cheat.getString("name")
        val on = cheat.getBoolean("on")
        if (cheat.isNull("unsupported")) {
            box.row(name, cheat.getString("notes"), if (on) "ON" else "OFF") { set(name, !on) }
        } else {
            box.row(name, "Can't run here: ${cheat.getString("unsupported")}", "UNSUPPORTED")
        }
    }
}
