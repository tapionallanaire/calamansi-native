package org.calamansi.native3ds

import android.app.AlertDialog
import android.net.Uri
import android.text.InputFilter
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import java.io.File
import java.io.IOException
import java.time.Month
import java.time.format.TextStyle
import java.util.Locale

/**
 * The launcher's sheet for the console's settings and the settings file, with the file pickers it needs. Made with its
 * activity, as pickers have to be registered before it starts.
 */
class ConsoleSheets(
    act: AppCompatActivity,
    /** The dumps in the library, to look for Mii assets in. */
    private val dumps: () -> List<String>,
    private val onImported: () -> Unit,
) : OptionsSheet(act) {
    /** The console's own files are every game's, ROM hacks included (options.rs console_dir). */
    private fun consoleDir() = File(act.filesDir, "data")

    private val consoleFilePicker = act.registerForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        if (uris.isNotEmpty()) importConsoleFiles(uris)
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

    private fun monthName(month: Int): String = Month.of(month).getDisplayName(TextStyle.FULL, Locale.ENGLISH)
}
