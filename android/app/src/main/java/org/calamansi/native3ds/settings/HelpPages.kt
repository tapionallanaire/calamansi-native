package org.calamansi.native3ds.settings

import android.app.Activity
import org.calamansi.native3ds.DebugReceiver
import org.calamansi.native3ds.NativeBridge
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.textures.TexturePackManager
import org.calamansi.native3ds.ui.RunningGame
import org.calamansi.native3ds.ui.Ui
import org.calamansi.native3ds.ui.UiPrefs
import org.json.JSONObject
import java.io.File

/** Help > Questions and answers. */
internal object QuestionsPage {
    private class Question(val icon: String, val asks: String, val answer: String)

    private val ALL = listOf(
        "Playing" to listOf(
            Question("library", "Which files can I play?", "Game files of your own cartridges and downloads, as .3ds, .cci, .cxi or .cia. If a file is encrypted, add your console's keys under Console."),
            Question("build", "What does building a game do?", "It turns the game into a program made for this device, so it runs natively. It is done once for each game and can take some minutes. Your game file stays as it is."),
            Question("undo", "Why does a game ask to be built again?", "The app, the game's update or its mods changed, and the finished program no longer fits. Your saves stay."),
            Question("quality", "How do I make a game look sharper?", "Raise Resolution under Graphics. If the game slows down, go back one step."),
            Question("gauge", "A game is slow or stutters", "Set Resolution to 1x or 2x and turn off frame generation. The first minutes stutter most, while new effects are made. A cooler device also runs faster."),
            Question("picture", "The picture is wrong or a game stops", "Go back to the device's own graphics driver first, then turn off the game's mods and texture packs. If it still happens, use Save log."),
        ),
        "Saves" to listOf(
            Question("folder_saves", "Where are my saves?", "Inside the app. Save folder under Library opens them. Taking a build away never touches them, but uninstalling the app does. Export them first, or use Save Sync."),
            Question("save_up", "Can I bring a save from elsewhere?", "Yes. Open the game's page and import it there. The save it replaces is kept as a backup."),
            Question("sync", "How do I play on two devices?", "Set up Save Sync under Saves on both. The save is fetched before a game starts and sent after it ends."),
        ),
        "The app" to listOf(
            Question("settings", "Why does one game not follow a setting?", "It has its own value for it. Open the game's page to change it there or to go back to the one for every game."),
            Question("controller", "Can I use the app without touch?", "Yes. The D-pad moves, A opens, B goes back, and L1 and R1 change the section."),
            Question("log", "How do I report a fault?", "Use Save log under Help right after it happened and send the file. Paths, addresses and device names are taken out of it, and nothing is sent by the app."),
        ),
    )

    fun open(act: Activity) = ColumnPage(act, "Questions and answers") { column ->
        for ((title, questions) in ALL) column.card(title, questions.map { fact(act, it.icon, it.asks, it.answer) })
    }.show()
}

/** Help > Active switches: what the last game was started with, for finding a fault. */
internal object SwitchesPage {
    /** The game that runs, or the one that was played last. */
    fun game(act: Activity): String? = (act as? RunningGame)?.titleId() ?: UiPrefs.latestGame(act)

    fun open(act: Activity) {
        val key = game(act) ?: return say(act, "Play a game first.")
        ColumnPage(act, "Active switches", "For finding faults. There is nothing to set here.") { column ->
            val driver = DriverPage.chosen(act)
            val tested = runCatching { TestedDefaults.of(key) }.getOrDefault(emptyMap())
            val byHand = File(act.filesDir, "data/env/${GameKey.programId(key)}.txt").let { if (it.isFile) DebugReceiver.parseEnv(it.readText()) else emptyMap() }
            val known = runCatching {
                val list = JSONObject(NativeBridge.nativeGetEnvSwitchesJson()).getJSONArray("switches")
                (0 until list.length()).map(list::getJSONObject).associate { it.getString("name") to it.optString("meaning") }
            }.getOrDefault(emptyMap())
            column.card("Last game", listOf(
                fact(act, "game", gameName(act, key), "Title ID ${GameKey.programId(key)}"),
                fact(act, "folder_saves", "Save folder", File(GameKey.dataDir(act, key), "user/savedata/${GameKey.programId(key)}").path),
                fact(act, "driver", "Graphics driver", driver),
                fact(act, "picture", "Texture pack", TexturePackManager.inspect(act, key)?.let { it.packName + if (it.enabled) "" else " (off)" } ?: "None"),
                fact(act, "sync", "Save Sync", SettingsPart.sync(act)),
            ))
            val (changes, switches) = tested.toSortedMap().entries.partition { it.key.startsWith("override:") }
            column.card("Tested defaults", switches.filter { it.key !in byHand }.map { (name, value) -> fact(act, "check", "$name = $value", known[name]) })
            column.card("Set by hand for this game", byHand.map { (name, value) -> fact(act, "developer", "$name = $value", known[name]) })
            column.card("Code changes for this game", changes.map { fact(act, "mods", it.key.removePrefix("override:"), null) })
            Ui.add(column, Ui.small(act, "What you set in Settings or on the game's page goes before a tested default."), 12)
        }.show()
    }
}
