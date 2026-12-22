package org.calamansi.native3ds.settings

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.DocumentsContract
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContracts
import org.calamansi.native3ds.BuildConfig
import org.calamansi.native3ds.OptionsBridge
import org.calamansi.native3ds.PlayerOptions
import org.calamansi.native3ds.SettingsTransfer
import org.calamansi.native3ds.appPrefs
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.content.RomHacks
import org.calamansi.native3ds.home.Picks
import org.calamansi.native3ds.nativeAnswer
import org.calamansi.native3ds.sync.CalamansiNativeSaveSync
import org.calamansi.native3ds.ui.RowAction
import org.calamansi.native3ds.ui.RunningGame
import org.calamansi.native3ds.ui.Seams
import org.calamansi.native3ds.ui.Sheet
import org.calamansi.native3ds.ui.Toasts
import org.calamansi.native3ds.ui.Ui
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import kotlin.concurrent.thread

private val ANY = arrayOf("*/*")

internal fun JSONArray?.objects(): List<JSONObject> = if (this == null) emptyList() else (0 until length()).map(::getJSONObject)

internal fun say(act: Activity, text: String) = Toasts.makeText(act, text, Toast.LENGTH_LONG).show()

/** Does [work] away from the screen and [then] on it, if it is still there. What went wrong is said. */
internal fun <T> background(act: Activity, work: () -> T, then: (T) -> Unit) {
    thread(name = "settings") {
        val result = runCatching(work)
        act.runOnUiThread {
            if (!act.isFinishing && !act.isDestroyed) result.onSuccess(then).onFailure { say(act, it.message ?: it.toString()) }
        }
    }
}

/** What a game or ROM hack is called. */
internal fun gameName(context: Context, key: String): String =
    if (GameKey.isHack(key)) RomHacks.name(context, key) else CalamansiNativeSaveSync.lookupTitleName(key) ?: key

internal fun notInGame(act: Activity) = act !is RunningGame

/** The files of the console, of the settings and of the saves, which rows of Settings add, make or show. */
internal object AppFiles {
    val actions: Map<String, RowAction> = mapOf(
        "save_folder" to RowAction { act, _, _ -> saveFolder(act) },
        "mii_files" to RowAction({ act, _ -> miiFiles(act) }, { act, _ -> act is ComponentActivity && notInGame(act) }) { act, _, changed -> addMiiFiles(act, changed) },
        "mii" to RowAction({ act, _ -> mine(act) }, { act, _ -> notInGame(act) }) { act, _, changed -> mii(act, changed) },
        "settings_file" to RowAction(fits = { act, _ -> act is ComponentActivity && notInGame(act) }) { act, _, changed -> settingsFile(act, changed) },
    )

    // ---- saves ----

    /** SavesProvider's one root, under the name file managers show. */
    private const val PLACE = BuildConfig.APP_NAME + " saves"

    private fun saveFolder(act: Activity) {
        Sheet(act).setTitle("Save folder")
            .setMessage("Your saves are inside the app, where no other app changes them by accident. File managers and save editors reach them as \"${PLACE}\" in their list of places.")
            .setPositiveButton("Open") { _, _ ->
                val root = DocumentsContract.buildRootUri("${act.packageName}.saves", "saves")
                try {
                    act.startActivity(Intent(Intent.ACTION_VIEW).setDataAndType(root, DocumentsContract.Root.MIME_TYPE_ITEM))
                } catch (e: RuntimeException) { // none that opens places, or one that is not let in
                    say(act, "No file manager here opens it directly. Open yours and look for \"${PLACE}\".")
                }
            }
            .setNegativeButton("Close", null).show()
    }

    // ---- Miis and the font ----

    /** The console's own files are every game's, ROM hacks included (options.rs console_dir). */
    private fun console(act: Activity) = File(act.filesDir, "data").path

    private fun consoleFiles(act: Activity, remove: String = ""): JSONObject? =
        runCatching { nativeAnswer(OptionsBridge.nativeConsoleFiles(console(act), remove)) }.getOrNull()

    private fun miis(files: JSONObject?): List<Pair<String, String>> = files?.optJSONArray("miis").objects().map { it.getString("id") to it.getString("name") }

    private fun miiFiles(act: Activity): String {
        val files = consoleFiles(act)
        val count = miis(files).size
        val has = listOfNotNull(
            when (count) { 0 -> null; 1 -> "1 Mii"; else -> "$count Miis" },
            "Mii parts".takeIf { files?.optBoolean("mii_resource") == true },
            "font".takeIf { files?.optBoolean("shared_font") == true },
        )
        return if (has.isEmpty()) "None yet" else has.joinToString(", ")
    }

    private fun addMiiFiles(act: Activity, changed: () -> Unit) {
        Sheet(act).setTitle("Mii and font files")
            .setItems(arrayOf<CharSequence>("From files (.cfsd, .ffsd, CFL_Res.dat or a font)", "Look in my games")) { _, which ->
                if (which == 1) return@setItems fromGames(act, changed)
                Picks.pick(act, ActivityResultContracts.OpenMultipleDocuments(), ANY) { uris ->
                    if (uris.isNotEmpty()) background(act, {
                        uris.joinToString("\n") { uri ->
                            try { add(act, uri) } catch (e: IOException) { "${uri.lastPathSegment?.substringAfterLast('/')}: ${e.message}" }
                        }
                    }) { said ->
                        Sheet(act).setMessage(said).setPositiveButton("OK", null).show()
                        changed()
                    }
                }
            }
            .setNegativeButton("Cancel", null).show()
    }

    private fun add(act: Activity, uri: Uri): String {
        val file = act.contentResolver.openFileDescriptor(uri, "r") ?: throw IOException("The file can't be opened.")
        return nativeAnswer(OptionsBridge.nativeImportConsoleFile(file.detachFd(), console(act))).getString("said")
    }

    private fun fromGames(act: Activity, changed: () -> Unit) {
        say(act, "Looking through your games...")
        background(act, {
            dumps(act).any { dump ->
                // one that has nothing is passed over, one that can't be read too
                try { add(act, Uri.fromFile(File(dump))); true } catch (_: IOException) { false }
            }
        }) { found -> say(act, if (found) "Mii parts added." else "None of your games has Mii parts."); changed() }
    }

    /** The game files the app knows of: the ones it found or was given, and what its builds were made from. */
    private fun dumps(act: Activity): List<String> {
        val found = appPrefs(act).all.filterKeys { it.startsWith("dump_") }.values.filterIsInstance<String>()
        val built = File(act.filesDir, "builds").listFiles().orEmpty().mapNotNull { dir ->
            runCatching { JSONObject(File(dir, "manifest.json").readText()).optString("dump_path") }.getOrNull()
        }
        return (found + built).distinct().filter { it.isNotEmpty() && File(it).isFile }
    }

    private const val OWN = "The console's own"

    private fun mine(act: Activity): String {
        val chosen = PlayerOptions.mii(appPrefs(act))
        return miis(consoleFiles(act)).firstOrNull { it.first == chosen }?.second ?: OWN
    }

    private fun mii(act: Activity, changed: () -> Unit) {
        val prefs = appPrefs(act)
        val miis = miis(consoleFiles(act))
        val sheet = Sheet(act).setTitle("Your Mii").setNegativeButton("Cancel", null)
        if (miis.isEmpty()) {
            sheet.setMessage("There is no Mii here yet. Add one from a file of your own console first.")
            if (act is ComponentActivity) sheet.setPositiveButton("Add files") { _, _ -> addMiiFiles(act, changed) }
            sheet.show()
            return
        }
        val names = listOf(OWN) + miis.map { it.second }
        sheet.setSingleChoiceItems(names.toTypedArray<CharSequence>(), miis.indexOfFirst { it.first == PlayerOptions.mii(prefs) } + 1) { dialog, which ->
            prefs.edit().putString(PlayerOptions.MII, if (which == 0) "" else miis[which - 1].first).apply()
            dialog.dismiss()
            changed()
        }
        sheet.setNeutralButton("Remove one") { _, _ ->
            Sheet(act).setTitle("Remove a Mii").setItems(miis.map { it.second }.toTypedArray<CharSequence>()) { _, which ->
                val (id, name) = miis[which]
                Ui.confirmDanger(act, "Remove $name?", "Saves that already have this Mii keep it.", "Remove") {
                    if (consoleFiles(act, id) == null) say(act, "$name could not be removed.")
                    else if (PlayerOptions.mii(prefs) == id) prefs.edit().putString(PlayerOptions.MII, "").apply()
                    changed()
                }
            }.setNegativeButton("Cancel", null).show()
        }
        sheet.show()
    }

    // ---- the settings file ----

    private fun settingsFile(act: Activity, changed: () -> Unit) {
        Sheet(act).setTitle("Export and import settings")
            .setMessage("The file has the settings for all games and of each game. Drivers, Miis, game files and Save Sync belong to one device and are not in it.")
            .setPositiveButton("Export") { _, _ ->
                Picks.pick(act, ActivityResultContracts.CreateDocument("application/json"), "calamansi-native-settings.json") { uri ->
                    if (uri != null) background(act, {
                        val out = act.contentResolver.openOutputStream(uri, "wt") ?: throw IOException("The file can't be written.")
                        out.use { it.write(SettingsTransfer.export(appPrefs(act)).toByteArray()) }
                    }) { say(act, "Settings exported.") }
                }
            }
            .setNeutralButton("Import") { _, _ ->
                Picks.pick(act, ActivityResultContracts.OpenDocument(), ANY) { uri ->
                    // nothing changes unless the whole file is valid
                    if (uri != null) background(act, { SettingsTransfer.import(appPrefs(act), read(act, uri, SettingsTransfer.MAX_BYTES)) }) {
                        say(act, if (it == 1) "1 setting imported." else "$it settings imported.")
                        Seams.home.rescan(act)
                        changed()
                    }
                }
            }
            .setNegativeButton("Close", null).show()
    }

    private fun read(act: Activity, uri: Uri, most: Int): String {
        val input = act.contentResolver.openInputStream(uri) ?: throw IOException("The file can't be opened.")
        val out = ByteArrayOutputStream()
        input.use {
            val buffer = ByteArray(1 shl 16)
            while (true) {
                val n = it.read(buffer)
                if (n < 0) break
                out.write(buffer, 0, n)
                if (out.size() > most) throw IOException("The file is too big.")
            }
        }
        return out.toString("UTF-8")
    }
}
