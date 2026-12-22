package org.calamansi.native3ds

import android.app.AlertDialog
import android.graphics.Typeface
import android.text.InputType
import android.widget.LinearLayout
import android.widget.ScrollView
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.settings.SettingsStore
import org.json.JSONObject
import java.io.File

/**
 * The launcher's sheets for one game's options and its cheats, with the file picker they need. Made with its activity,
 * as pickers have to be registered before it starts.
 */
class GameSheets(act: AppCompatActivity) : OptionsSheet(act) {
    private companion object {
        const val MAX_CHEAT_BYTES = 16 shl 20
    }

    /** The title the cheats picked are for. */
    private var cheatsFor = ""

    private val cheatFilePicker = act.registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null) work({
            cheatRequest(cheatsFor, JSONObject().put("do", "import").put("text", readText(uri, MAX_CHEAT_BYTES))).getString("said")
        }) { toast(it) }
    }

    fun showGame(tid: String, name: String, dump: String, buildDir: File) {
        var enhancements: List<Enhancement> = emptyList()
        var asked = dump.isEmpty()
        sheet("Game Options", "$name • Used from its next start") { box, redraw ->
            if (!asked) {
                asked = true
                val names = prefs.getString(PlayerOptions.enhancementsKey(tid), null)
                // read off the main thread, as the dump is opened for its build
                work({ Enhancement.list(OptionsBridge.nativeEnhancementsInDump(dump, GameKey.dataDir(act, tid).path, names)) }) {
                    enhancements = it
                    redraw()
                }
            }
            enhancementRows(box, enhancements) { names ->
                prefs.edit().putString(PlayerOptions.enhancementsKey(tid), names).apply()
                val on = names.lines()
                enhancements = enhancements.map { it.copy(on = it.name in on) }
                redraw()
            }
            box.header("Cheats")
            box.row("Cheats", "Action Replay and Gateway codes: turn on, add, import") { showCheats(tid, name) }

            box.header("Console for This Game")
            val new3ds = SettingsStore.of(act).on("new3ds", tid)
            box.row(
                "New 3DS Mode",
                "Faster CPU, more memory, C-stick and ZL/ZR. Turn off for hacks that need an older console",
                if (new3ds) "ON" else "OFF",
            ) {
                prefs.edit().putBoolean(PlayerOptions.new3dsKey(tid), !new3ds).apply()
                redraw()
            }
            optional(box, "Language", "Same as console", PlayerOptions.LANGUAGES, PlayerOptions.languageKey(tid), PlayerOptions.gameLanguage(prefs, tid), redraw)
            optional(box, "Region", "Automatic (the game's)", PlayerOptions.REGIONS, PlayerOptions.regionKey(tid), PlayerOptions.gameRegion(prefs, tid), redraw)

            box.header("Storage")
            val caches = buildDir.listFiles { file -> file.name.startsWith("vk_pipeline_cache.") }.orEmpty()
            box.row("Clear Shader Cache", "Pipelines compile again at the next start, with some stutter", "${caches.sumOf { it.length() } / 1024} KB") {
                clearShaders(buildDir, redraw)
            }
        }
    }

    fun clearShaders(buildDir: File, done: () -> Unit) {
        if (GameSession.playing(act)) return toast("Close the game first. Its side panel can clear the cache too.")
        // a precompile still running would write it again
        ShaderPrecompile.stopThen {
            val cleared = NativeBridge.nativeClearShaderCache(buildDir.absolutePath) >= 0
            toast(if (cleared) "Shader cache cleared." else "The shader cache could not be removed.")
            done()
        }
    }

    private fun optional(box: LinearLayout, title: String, none: String, names: List<String>, key: String, now: Int?, redraw: () -> Unit) {
        val choices = listOf(none) + names
        val index = (now ?: -1) + 1
        box.row(title, "Some saves only work with the one they were made in", choices.getOrElse(index) { none }) {
            choose(title, choices, index) {
                if (it == 0) prefs.edit().remove(key).apply() else put(key, it - 1)
                redraw()
            }
        }
    }

    fun showCheats(tid: String, name: String) = sheet("Cheats", name) { box, redraw ->
        val cheats = attempt { cheatRequest(tid, JSONObject().put("do", "list")) }?.getJSONArray("cheats").objects()
        cheatRows(box, cheats) { cheat, on ->
            attempt { cheatRequest(tid, JSONObject().put("do", "set").put("name", cheat).put("on", on)) }
            redraw()
        }
        box.header("Your Cheats")
        box.row("Add a Cheat", "One line like 00000000 00000000 each") { askCheat(tid, redraw) }
        box.row("Import a File", "Citra's or Luma's cheat file for this game, or a JSON cheat database for many") {
            cheatsFor = tid
            redrawAfterPick = redraw
            cheatFilePicker.launch(PICK_ANY)
        }
        val mine = cheats.filter { it.getBoolean("mine") }.map { it.getString("name") }
        if (mine.isNotEmpty()) {
            box.row("Remove a Cheat", "One you added or imported from a cheat file") {
                choose("Remove a Cheat", mine, -1) {
                    attempt { cheatRequest(tid, JSONObject().put("do", "remove").put("name", mine[it])) }
                    redraw()
                }
            }
        }
    }

    private fun cheatRequest(tid: String, request: JSONObject): JSONObject =
        nativeAnswer(OptionsBridge.nativeCheats(GameKey.dataDir(act, tid).path, GameKey.programId(tid), request.toString()))

    private fun askCheat(tid: String, redraw: () -> Unit) {
        val name = field("Name", "")
        val code = field("00100000 00000063", "").apply {
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            typeface = Typeface.MONOSPACE
            minLines = 4
        }
        val fields = LinearLayout(act).apply {
            orientation = LinearLayout.VERTICAL
            addView(name)
            addView(code)
        }
        val dialog = AlertDialog.Builder(act).setTitle("Add a Cheat").setView(ScrollView(act).apply { addView(fields) })
            .setPositiveButton("Add", null)
            .setNegativeButton("Cancel", null)
            .show()
        // stays open with what was typed when the code is refused
        dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
            val request = JSONObject().put("do", "add").put("name", name.text.toString()).put("code", code.text.toString())
            if (attempt { cheatRequest(tid, request) } != null) {
                dialog.dismiss()
                redraw()
            }
        }
    }
}

/** A game's enhancements, for the launcher's sheet and the in-game panel; [choose] gets the names now on, one on each line. */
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
