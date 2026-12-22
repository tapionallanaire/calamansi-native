package org.calamansi.native3ds

import android.app.AlertDialog
import android.content.Context
import android.graphics.Typeface
import android.net.Uri
import android.text.InputFilter
import android.text.InputType
import android.view.View
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import org.calamansi.native3ds.content.GameKey
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.time.Month
import java.time.format.TextStyle
import java.util.Locale
import java.util.concurrent.Executors

/**
 * The launcher's sheets for the console's settings, one game's options and its cheats, with the file pickers they
 * need. Made with its activity, as pickers have to be registered before it starts.
 */
class OptionsSheets(
    private val act: AppCompatActivity,
    /** The dumps in the library, to look for Mii assets in. */
    private val dumps: () -> List<String>,
    private val onImported: () -> Unit,
) {
    private companion object {
        const val MAX_CHEAT_BYTES = 16 shl 20
        val PICK_ANY = arrayOf("*/*")
    }

    private val prefs get() = appPrefs(act)
    /** The console's own files are every game's, ROM hacks included (options.rs console_dir). */
    private fun consoleDir() = File(act.filesDir, "data")
    private val io = Executors.newSingleThreadExecutor()

    /** Redraws the sheet a picker was opened from, and the title the cheats picked are for. */
    private var redrawAfterPick: () -> Unit = {}
    private var cheatsFor = ""

    private val consoleFilePicker = act.registerForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        if (uris.isNotEmpty()) importConsoleFiles(uris)
    }
    private val cheatFilePicker = act.registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null) work({
            cheatRequest(cheatsFor, JSONObject().put("do", "import").put("text", readText(uri, MAX_CHEAT_BYTES))).getString("said")
        }) { toast(it) }
    }
    private val settingsImporter = act.registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null) work({ SettingsTransfer.import(prefs, readText(uri, SettingsTransfer.MAX_BYTES)) }) {
            toast("$it settings imported.")
            onImported()
        }
    }
    private val settingsExporter = act.registerForActivityResult(ActivityResultContracts.CreateDocument("application/json")) { uri ->
        if (uri != null) work({
            val out = act.contentResolver.openOutputStream(uri, "wt") ?: throw IOException("The file can't be written.")
            out.use { it.write(SettingsTransfer.export(prefs).toByteArray()) }
        }) { toast("Settings exported.") }
    }

    fun showConsole() = sheet("Console Settings", "As a 3DS keeps them in System Settings: the same for every game, read as it starts") { box, redraw ->
        val month = PlayerOptions.birthMonth(prefs)
        box.header("Owner")
        box.row("User Name", "Games may keep the name in saves already made", PlayerOptions.name(prefs)) { askName(redraw) }
        box.row("Birthday", "Some games celebrate it", "${monthName(month)} ${PlayerOptions.birthDay(prefs)}") { askBirthday(redraw) }

        box.header("System")
        box.row("Language", "Games only have the languages of their release", PlayerOptions.LANGUAGES[language()]) {
            choose("Language", PlayerOptions.LANGUAGES, language()) { put(PlayerOptions.LANGUAGE, it); redraw() }
        }
        val countries = listOf(PlayerOptions.AUTOMATIC_COUNTRY to "Automatic") +
            (PlayerOptions.AMERICAS + PlayerOptions.EUROPE_AND_AUSTRALIA)
                .map { (id, code) -> id to PlayerOptions.displayCountry(code) }.sortedBy { it.second }
        val country = PlayerOptions.country(prefs)
        box.row("Country", "Used by games of its region; the others get their region's own", PlayerOptions.countryName(country)) {
            choose("Country", countries.map { it.second }, countries.indexOfFirst { it.first == country }) {
                put(PlayerOptions.COUNTRY, countries[it].first)
                redraw()
            }
        }
        val sound = PlayerOptions.sound(prefs).coerceIn(PlayerOptions.SOUND_OUTPUTS.indices)
        box.row("Sound Output", "What games are told the console plays", PlayerOptions.SOUND_OUTPUTS[sound]) {
            choose("Sound Output", PlayerOptions.SOUND_OUTPUTS, sound) { put(PlayerOptions.SOUND, it); redraw() }
        }

        box.header("Miis & System Files")
        val files = attempt { nativeAnswer(OptionsBridge.nativeConsoleFiles(consoleDir().path, "")) }
        val miis = files?.getJSONArray("miis").objects().map { it.getString("id") to it.getString("name") }
        val resource = files?.getBoolean("mii_resource") == true
        val font = files?.getBoolean("shared_font") == true
        box.row(
            "Import Files",
            "Miis (.cfsd, .ffsd), CFL_Res.dat or the shared font, from your own console or a game with Mii assets",
            listOfNotNull("${miis.size} MIIS", "FACES".takeIf { resource }, "FONT".takeIf { font }).joinToString(" • "),
        ) {
            redrawAfterPick = redraw
            consoleFilePicker.launch(PICK_ANY)
        }
        if (!resource) {
            box.row("Find Mii Assets in My Games", "Some games carry a copy, as Animal Crossing: New Leaf does") { findMiiAssets(redraw) }
        }
        if (miis.isNotEmpty()) {
            val names = listOf("The console's own") + miis.map { it.second }
            val mine = miis.indexOfFirst { it.first == PlayerOptions.mii(prefs) } + 1
            box.row("Play as Mii", "The one games get as the owner's", names[mine]) {
                choose("Play as Mii", names, mine) {
                    prefs.edit().putString(PlayerOptions.MII, if (it == 0) "" else miis[it - 1].first).apply()
                    redraw()
                }
            }
            box.row("Remove a Mii", "Saves that already have it keep it") {
                choose("Remove a Mii", miis.map { it.second }, -1) {
                    attempt { nativeAnswer(OptionsBridge.nativeConsoleFiles(consoleDir().path, miis[it].first)) }
                    redraw()
                }
            }
        }

        box.header("Settings File")
        box.row("Export Settings", "Global and per-game settings as JSON, without drivers, files or Save Sync") {
            settingsExporter.launch("calamansi-native-settings.json")
        }
        box.row("Import Settings", "Nothing changes unless the whole file is valid") {
            redrawAfterPick = redraw
            settingsImporter.launch(PICK_ANY)
        }
    }

    /** [new3dsDefault] is the console model of the game's profile. */
    fun showGame(tid: String, name: String, dump: String, buildDir: File, new3dsDefault: Boolean) {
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
            val new3ds = PlayerOptions.gameNew3ds(prefs, tid)
            box.row(
                "New 3DS Mode",
                "Faster CPU, more memory, C-stick and ZL/ZR. Turn off for hacks that need an older console",
                if (new3ds ?: new3dsDefault) "ON" else "OFF",
            ) {
                prefs.edit().putBoolean(PlayerOptions.new3dsKey(tid), !(new3ds ?: new3dsDefault)).apply()
                redraw()
            }
            optional(box, "Language", "Same as console", PlayerOptions.LANGUAGES, PlayerOptions.languageKey(tid), PlayerOptions.gameLanguage(prefs, tid), redraw)
            optional(box, "Region", "Automatic (the game's)", PlayerOptions.REGIONS, PlayerOptions.regionKey(tid), PlayerOptions.gameRegion(prefs, tid), redraw)

            box.header("Storage")
            val caches = buildDir.listFiles { file -> file.name.startsWith("vk_pipeline_cache.") }.orEmpty()
            box.row("Clear Shader Cache", "Pipelines compile again at the next start, with some stutter", "${caches.sumOf { it.length() } / 1024} KB") {
                if (GameSession.playing(act)) return@row toast("Close the game first. Its side panel can clear the cache too.")
                // a precompile still running would write it again
                ShaderPrecompile.stopThen {
                    val cleared = NativeBridge.nativeClearShaderCache(buildDir.absolutePath) >= 0
                    toast(if (cleared) "Shader cache cleared." else "The shader cache could not be removed.")
                    redraw()
                }
            }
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

    private fun showCheats(tid: String, name: String) = sheet("Cheats", name) { box, redraw ->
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

    private fun askName(redraw: () -> Unit) {
        val input = field(PlayerOptions.DEFAULT_NAME, PlayerOptions.name(prefs)).apply {
            isSingleLine = true
            filters = arrayOf(InputFilter.LengthFilter(PlayerOptions.MAX_NAME_LENGTH))
        }
        AlertDialog.Builder(act).setTitle("User Name").setView(input)
            .setPositiveButton("Save") { _, _ ->
                val name = input.text.toString().trim().ifEmpty { PlayerOptions.DEFAULT_NAME }
                prefs.edit().putString(PlayerOptions.NAME, name).apply()
                redraw()
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun askBirthday(redraw: () -> Unit) =
        choose("Month", (1..12).map(::monthName), PlayerOptions.birthMonth(prefs) - 1) { index ->
            val month = index + 1
            val days = (1..PlayerOptions.daysIn(month)).map(Int::toString)
            choose(monthName(month), days, (PlayerOptions.birthDay(prefs) - 1).coerceAtMost(days.lastIndex)) { day ->
                prefs.edit().putInt(PlayerOptions.BIRTH_MONTH, month).putInt(PlayerOptions.BIRTH_DAY, day + 1).apply()
                redraw()
            }
        }

    private fun importConsoleFiles(uris: List<Uri>) = work({
        uris.joinToString("\n") { uri ->
            try {
                importConsoleFile(uri)
            } catch (e: IOException) {
                "${uri.lastPathSegment?.substringAfterLast('/')}: ${e.message}"
            }
        }
    }) { said -> AlertDialog.Builder(act).setMessage(said).setPositiveButton("OK", null).show() }

    private fun importConsoleFile(uri: Uri): String {
        val file = act.contentResolver.openFileDescriptor(uri, "r") ?: throw IOException("The file can't be opened.")
        return nativeAnswer(OptionsBridge.nativeImportConsoleFile(file.detachFd(), consoleDir().path)).getString("said")
    }

    private fun findMiiAssets(redraw: () -> Unit) {
        toast("Looking through your games...")
        redrawAfterPick = redraw
        val games = dumps()
        work({
            // a dump that is a font or has nothing is passed over, one that can't be read too
            games.any { dump ->
                try {
                    importConsoleFile(Uri.fromFile(File(dump)))
                    true
                } catch (_: IOException) {
                    false
                }
            }
        }) { found -> toast(if (found) "Mii assets imported." else "None of your games has Mii assets.") }
    }

    private fun language() = PlayerOptions.language(prefs).coerceIn(PlayerOptions.LANGUAGES.indices)

    private fun put(key: String, value: Int) = prefs.edit().putInt(key, value).apply()

    private fun monthName(month: Int): String = Month.of(month).getDisplayName(TextStyle.FULL, Locale.ENGLISH)

    private fun toast(text: String) = Toast.makeText(act, text, Toast.LENGTH_LONG).show()

    /** What [run] gives, or null with its problem shown. */
    private fun <T : Any> attempt(run: () -> T): T? = try {
        run()
    } catch (e: Exception) {
        toast(e.message ?: e.toString())
        null
    }

    /** Runs [task] off the main thread, then [done] and a picker's redraw on it; a problem is shown. */
    private fun <T> work(task: () -> T, done: (T) -> Unit) = io.execute {
        val result = runCatching(task)
        act.runOnUiThread {
            if (act.isDestroyed) return@runOnUiThread
            result.onSuccess(done).onFailure { toast(it.message ?: it.toString()) }
            redrawAfterPick()
            redrawAfterPick = {}
        }
    }

    private fun readText(uri: Uri, max: Int): String {
        val out = ByteArrayOutputStream()
        val input = act.contentResolver.openInputStream(uri) ?: throw IOException("The file can't be opened.")
        input.use {
            val buffer = ByteArray(64 * 1024)
            while (true) {
                val n = it.read(buffer)
                if (n < 0) break
                out.write(buffer, 0, n)
                if (out.size() > max) throw IOException("The file is too big.")
            }
        }
        return out.toString("UTF-8")
    }

    private fun field(hint: String, text: String) = EditText(act).apply {
        this.hint = hint
        setText(text)
        setTextColor(CalamansiTheme.TEXT_PRIMARY)
        setHintTextColor(CalamansiTheme.TEXT_MUTED)
    }

    private fun choose(title: String, names: List<String>, now: Int, pick: (Int) -> Unit) {
        AlertDialog.Builder(act).setTitle(title)
            .setSingleChoiceItems(names.toTypedArray(), now) { dialog, which ->
                dialog.dismiss()
                pick(which)
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    /** A sheet like the launcher's others, which [fill] draws again whenever something on it changed. */
    private fun sheet(title: String, subtitle: String, fill: (LinearLayout, redraw: () -> Unit) -> Unit) {
        val box = LinearLayout(act).apply {
            orientation = LinearLayout.VERTICAL
            background = CalamansiTheme.roundRect(act, CalamansiTheme.SURFACE, CalamansiTheme.STROKE, 18, 1)
            val px = CalamansiTheme.dp(act, 16)
            val py = CalamansiTheme.dp(act, 14)
            setPadding(px, py, px, py)
        }
        val dialog = AlertDialog.Builder(act).setView(ScrollView(act).apply { addView(box) }).create()
        dialog.window?.setBackgroundDrawableResource(android.R.color.transparent)
        fun draw() {
            val focused = box.focusedChild?.let(box::indexOfChild) ?: -1
            box.removeAllViews()
            box.addView(TextView(act).apply {
                text = title
                setTextColor(CalamansiTheme.TEXT_PRIMARY)
                textSize = 18f
                typeface = Typeface.DEFAULT_BOLD
            })
            box.addView(TextView(act).apply {
                text = subtitle
                setTextColor(CalamansiTheme.TEXT_SECONDARY)
                textSize = 11.5f
                setPadding(0, CalamansiTheme.dp(act, 2), 0, CalamansiTheme.dp(act, 8))
            })
            fill(box, ::draw)
            box.getChildAt(focused)?.requestFocus()
        }
        draw()
        dialog.show()
    }
}

/** A JSON array's objects, none when it is null. */
internal fun JSONArray?.objects(): List<JSONObject> = if (this == null) emptyList() else (0 until length()).map(::getJSONObject)

internal fun LinearLayout.header(label: String) = addView(TextView(context).apply {
    text = label.uppercase()
    setTextColor(CalamansiTheme.LIME)
    textSize = 11f
    typeface = Typeface.DEFAULT_BOLD
    letterSpacing = 0.08f
    setPadding(0, CalamansiTheme.dp(context, 6), 0, CalamansiTheme.dp(context, 8))
})

internal fun LinearLayout.row(title: String, subtitle: String, badge: String? = null, onClick: (() -> Unit)? = null): View =
    CalamansiTheme.settingRow(context, title, subtitle, badge, onClick).also(::addView)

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
