// SPDX-License-Identifier: GPL-2.0-or-later

package org.calamansi.native3ds.saves

import android.app.AlertDialog
import android.net.Uri
import android.os.Environment
import androidx.activity.ComponentActivity
import androidx.activity.result.ActivityResultCallback
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContract
import androidx.activity.result.contract.ActivityResultContracts
import androidx.lifecycle.Lifecycle
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.game.RowSheet
import org.calamansi.native3ds.game.confirm
import org.calamansi.native3ds.game.tell
import org.calamansi.native3ds.game.working
import org.calamansi.native3ds.ui.Sheet
import java.io.File
import java.lang.ref.WeakReference
import java.text.DateFormat
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * A game's saves: export, bring in and undo. Whatever replaces a save asks first, and keeps the one it replaces. An
 * activity that makes it as it is made itself also gets the answer of a picker that Android closed the app behind.
 */
class SaveSheet(private val activity: ComponentActivity) {
    companion object {
        private var made = WeakReference<SaveSheet>(null)

        /** The one of [activity]. Its pickers keep it alive as long as the activity. */
        fun of(activity: ComponentActivity): SaveSheet = made.get()?.takeIf { it.activity === activity } ?: SaveSheet(activity)
    }

    init {
        made = WeakReference(this)
    }

    /** The game a picker is open for. Kept on storage: Android may close this app while the picker is in front. */
    private val pending by lazy { activity.getSharedPreferences("save_sheet", ComponentActivity.MODE_PRIVATE) }

    private val exportPicker = register(
        "export saves",
        ActivityResultContracts.CreateDocument("application/zip"),
        picked { title, _, uri -> run("Exporting saves") { SaveTransfer.export(activity, title, uri) } },
    )

    // No type filter on what is opened: file managers label ZIPs and save files in many ways.
    private val restorePicker = register(
        "restore saves",
        ActivityResultContracts.OpenDocument(),
        picked { title, name, uri ->
            confirm(activity, "Bring in this backup?", "$name's saves are replaced by the ones in it.", "Bring in") {
                run("Bringing in the saves") { SaveTransfer.restore(activity, title, uri) }
            }
        },
    )
    private val loosePicker = register("save file", ActivityResultContracts.OpenDocument(), picked(::chooseSlot))
    private val folderPicker = register(
        "save folder",
        ActivityResultContracts.OpenDocumentTree(),
        picked { title, name, uri ->
            working(activity, "Looking for saves", stops = false, { SaveTransfer.findEmulatorSave(activity, title, uri) }) { confirmFound(title, name, it, "the folder you chose") }
        },
    )

    /** The same name each time, so that an answer finds its way after the activity was made anew. */
    private fun <I> register(name: String, contract: ActivityResultContract<I, Uri?>, then: ActivityResultCallback<Uri?>): ActivityResultLauncher<I> =
        if (activity.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)) {
            activity.activityResultRegistry.register(name, contract, then)
        } else {
            activity.activityResultRegistry.register(name, activity, contract, then)
        }

    private fun picked(then: (title: String, name: String, uri: Uri) -> Unit) = ActivityResultCallback<Uri?> { uri ->
        val title = pending.getString("title", null)
        val name = pending.getString("name", null)
        pending.edit().clear().apply()
        if (uri != null && title != null && name != null) then(title, name, uri)
    }

    private fun <T> pick(title: String, name: String, picker: ActivityResultLauncher<T>, input: T) {
        pending.edit().putString("title", title).putString("name", name).commit()
        try {
            picker.launch(input)
        } catch (e: android.content.ActivityNotFoundException) {
            tell(activity, "Saves", "This device has no file picker that can do this.")
        }
    }

    fun export(title: String, name: String) {
        val day = SimpleDateFormat("yyyy-MM-dd", Locale.ROOT).format(Date())
        pick(title, name, exportPicker, "${name.replace(Regex("[^\\p{L}\\p{N} ._-]"), "").trim().ifEmpty { title }} saves $day.zip")
    }

    /** The ways to replace a game's save, and back. */
    fun bringIn(title: String, name: String) = sheet("Bring in a save", title, name, exports = false)

    fun show(title: String, name: String) = sheet("Saves", title, name, exports = true)

    private fun sheet(heading: String, title: String, name: String, exports: Boolean) {
        val rows = RowSheet(activity, heading) {
            fun choice(icon: String, label: String, about: String, action: () -> Unit) = row(icon, label, about) { close(); action() }
            if (exports) choice("save_up", "Export saves", "Makes a copy of this game's save as a file.") { export(title, name) }
            choice("save_down", "From a backup", "A ZIP made with Export saves.") { pick(title, name, restorePicker, arrayOf("*/*")) }
            choice("saves", "From one save file", "A loose file (main, .sav, .bin) takes the place of one of this game's.") {
                pick(title, name, loosePicker, arrayOf("*/*"))
            }
            choice("folder_saves", "From another 3DS app", "The save you made with another 3DS app on this device.") { chooseFound(title, name) }
            if (SaveTransfer.vault(activity, title).hasPrevious(GameKey.programId(title))) {
                choice("undo", "Undo", "Goes back to the saves from before the last one you brought in.") {
                    confirm(activity, "Go back to the earlier saves?", "$name's current saves are kept, so you can switch again.", "Go back") {
                        run("Switching saves") { SaveTransfer.undo(activity, title) }
                    }
                }
            }
            note("The save you replace is kept. Save editors find the files under “Calamansi Native saves” in Android's file picker.")
        }
        rows.show()
    }

    private fun chooseFound(title: String, name: String) =
        working(activity, "Looking for saves", stops = false, { SaveTransfer.installedEmulatorSaves(title) }) { found ->
            if (found.isEmpty()) return@working pick(title, name, folderPicker, null)
            val labels = found.mapIndexed { i, one -> label(one, title, if (found.size > 1) i + 1 else 0) }
            Sheet(activity).setTitle("Which save?")
                .setItems((labels + "Choose a folder").toTypedArray()) { _, i ->
                    if (i < found.size) confirmFound(title, name, found[i], labels[i]) else pick(title, name, folderPicker, null)
                }
                .setNegativeButton("Cancel", null).show()
        }

    /** Other apps' names mean less to a player than when the save was made. */
    private fun label(found: AzaharSaves.Found, title: String, number: Int): String {
        val program = GameKey.programId(title)
        val at = File(Environment.getExternalStorageDirectory(), "${found.where}/${AzaharSaves.folderOf(program)}")
        val last = at.walkTopDown().filter { it.isFile }.maxOfOrNull { it.lastModified() } ?: 0L
        return "Save${if (number > 0) " $number" else ""}${if (last > 0) " from ${DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT).format(Date(last))}" else ""}"
    }

    private fun confirmFound(title: String, name: String, found: AzaharSaves.Found, label: String) =
        confirm(activity, "Bring in this save?", "$name's saves are replaced by the ones in ${label.replaceFirstChar(Char::lowercase)}.", "Bring in") {
            run("Bringing in the save") { SaveTransfer.importEmulatorSave(activity, title, found) }
        }

    private fun chooseSlot(title: String, name: String, uri: Uri) =
        working(activity, "Reading the file", stops = false, { SaveTransfer.looseSlots(activity, title, uri) }) { (slots, suggested) ->
            var chosen = slots.indexOf(suggested)
            val dialog = Sheet(activity).setTitle("Replace which of $name's save files?")
                .setSingleChoiceItems(slots.toTypedArray(), chosen) { d, i ->
                    chosen = i
                    (d as AlertDialog).getButton(AlertDialog.BUTTON_POSITIVE).isEnabled = true
                }
                .setPositiveButton("Replace") { _, _ -> run("Bringing in the file") { SaveTransfer.importLoose(activity, title, slots[chosen], uri) } }
                .setNegativeButton("Cancel", null).show()
            dialog.getButton(AlertDialog.BUTTON_POSITIVE).isEnabled = chosen >= 0
        }

    /** Never one that can be stopped: a save is replaced whole or not at all. */
    private fun run(doing: String, job: () -> String) = working(activity, doing, stops = false, { job() }) { tell(activity, "Saves", it) }
}
