// SPDX-License-Identifier: GPL-2.0-or-later

package org.calamansi.native3ds.saves

import android.app.AlertDialog
import android.graphics.Typeface
import android.net.Uri
import android.util.Log
import android.view.Gravity
import android.view.ViewGroup
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import androidx.activity.ComponentActivity
import androidx.activity.result.ActivityResultCallback
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import org.calamansi.native3ds.CalamansiTheme
import org.calamansi.native3ds.content.GameKey
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.concurrent.Executors

/**
 * The "Saves" sheet on a game's page: export, restore, import and undo. Whatever replaces a save asks first, and keeps
 * the one it replaces. Create it with the activity (it registers the file pickers).
 */
class SaveSheet(private val activity: ComponentActivity) {
    private val io = Executors.newSingleThreadExecutor()

    /** The game a picker is open for. Kept on storage: Android may close this app while the picker is in front. */
    private val pending by lazy { activity.getSharedPreferences("save_sheet", ComponentActivity.MODE_PRIVATE) }

    private val exportPicker = activity.registerForActivityResult(
        ActivityResultContracts.CreateDocument("application/zip"),
        picked { title, _, uri -> run("Exporting saves…") { SaveTransfer.export(activity, title, uri) } },
    )

    // No type filter on what is opened: file managers label ZIPs and save files in many ways.
    private val restorePicker = activity.registerForActivityResult(
        ActivityResultContracts.OpenDocument(),
        picked { title, name, uri ->
            confirm("Restore saves?", "$name's saves are replaced by the ones in this backup.", "Restore") {
                run("Restoring saves…") { SaveTransfer.restore(activity, title, uri) }
            }
        },
    )
    private val loosePicker = activity.registerForActivityResult(
        ActivityResultContracts.OpenDocument(),
        picked(::chooseSlot),
    )
    private val folderPicker = activity.registerForActivityResult(
        ActivityResultContracts.OpenDocumentTree(),
        picked { title, name, uri ->
            work("Looking for saves…", { SaveTransfer.findEmulatorSave(activity, title, uri) }) { confirmEmulator(title, name, it) }
        },
    )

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
            say("Saves", "This device has no file picker that can do this.")
        }
    }

    fun show(title: String, name: String) {
        val px = CalamansiTheme.dp(activity, 16)
        val box = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            background = CalamansiTheme.roundRect(activity, CalamansiTheme.SURFACE, CalamansiTheme.STROKE, 18, 1)
            setPadding(px, px, px, px)
        }
        val dialog = AlertDialog.Builder(activity).setView(ScrollView(activity).apply { addView(box) }).create()
        dialog.window?.setBackgroundDrawableResource(android.R.color.transparent)
        box.addView(TextView(activity).apply {
            text = "Saves"
            setTextColor(CalamansiTheme.TEXT_PRIMARY)
            textSize = 18f
            typeface = Typeface.DEFAULT_BOLD
        })
        box.addView(TextView(activity).apply {
            text = "$name • Save editors find these files under \"Calamansi Native saves\" in the file picker"
            setTextColor(CalamansiTheme.TEXT_SECONDARY)
            textSize = 11.5f
            setPadding(0, CalamansiTheme.dp(activity, 2), 0, CalamansiTheme.dp(activity, 12))
        })
        fun row(label: String, about: String, badge: String, action: () -> Unit) = box.addView(
            CalamansiTheme.settingRow(activity, label, about, badge) {
                dialog.dismiss()
                action()
            },
        )
        row("Export", "Copy this game's saves to a ZIP", "ZIP") {
            val day = SimpleDateFormat("yyyy-MM-dd", Locale.ROOT).format(Date())
            pick(title, name, exportPicker, "${name.replace(Regex("[^\\p{L}\\p{N} ._-]"), "").trim().ifEmpty { title }} saves $day.zip")
        }
        row("Restore", "Replace the saves with an exported ZIP", "ZIP") { pick(title, name, restorePicker, arrayOf("*/*")) }
        row("Import one save file", "Put a loose file (main, .sav, .bin) in place of one of this game's", "FILE") {
            pick(title, name, loosePicker, arrayOf("*/*"))
        }
        row("Import from Azahar or Citra", "Bring in the save from another 3DS emulator", "FOLDER") { chooseEmulator(title, name) }
        if (SaveTransfer.vault(activity, title).hasPrevious(GameKey.programId(title))) {
            row("Undo the last restore or import", "Switch back to the saves from before it", "UNDO") {
                confirm("Go back to the earlier saves?", "$name's current saves are kept, so you can switch again.", "Go back") {
                    run("Switching saves…") { SaveTransfer.undo(activity, title) }
                }
            }
        }
        box.addView(CalamansiTheme.pillButton(
            activity, "Close", CalamansiTheme.SURFACE_ELEVATED, CalamansiTheme.TEXT_SECONDARY, CalamansiTheme.STROKE, 12,
        ) { dialog.dismiss() }.apply {
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT)
                .apply { gravity = Gravity.END }
        })
        dialog.show()
    }

    private fun chooseEmulator(title: String, name: String) =
        work("Looking for saves…", { SaveTransfer.installedEmulatorSaves(title) }) { found ->
            if (found.isEmpty()) return@work pick(title, name, folderPicker, null)
            AlertDialog.Builder(activity).setTitle("Import from")
                .setItems((found.map { it.where } + "Choose a folder…").toTypedArray()) { _, i ->
                    if (i < found.size) confirmEmulator(title, name, found[i]) else pick(title, name, folderPicker, null)
                }
                .setNegativeButton(android.R.string.cancel, null).show()
        }

    private fun confirmEmulator(title: String, name: String, found: AzaharSaves.Found) =
        confirm("Import this save?", "$name's saves are replaced by the ones in ${found.where}.", "Import") {
            run("Importing saves…") { SaveTransfer.importEmulatorSave(activity, title, found) }
        }

    private fun chooseSlot(title: String, name: String, uri: Uri) =
        work("Reading the file…", { SaveTransfer.looseSlots(activity, title, uri) }) { (slots, suggested) ->
            var chosen = slots.indexOf(suggested)
            val dialog = AlertDialog.Builder(activity).setTitle("Replace which of $name's save files?")
                .setSingleChoiceItems(slots.toTypedArray(), chosen) { d, i ->
                    chosen = i
                    (d as AlertDialog).getButton(AlertDialog.BUTTON_POSITIVE).isEnabled = true
                }
                .setPositiveButton("Replace") { _, _ -> run("Importing the file…") { SaveTransfer.importLoose(activity, title, slots[chosen], uri) } }
                .setNegativeButton(android.R.string.cancel, null).show()
            dialog.getButton(AlertDialog.BUTTON_POSITIVE).isEnabled = chosen >= 0
        }

    private fun confirm(title: String, message: String, yes: String, action: () -> Unit) {
        AlertDialog.Builder(activity).setTitle(title).setMessage(message)
            .setPositiveButton(yes) { _, _ -> action() }.setNegativeButton(android.R.string.cancel, null).show()
    }

    private fun run(doing: String, job: () -> String) = work(doing, job) { say("Saves", it) }

    /** Runs [job] off the main thread behind a dialog, then [then] with what it made, or shows why it failed. */
    private fun <T> work(doing: String, job: () -> T, then: (T) -> Unit) {
        val busy = AlertDialog.Builder(activity).setMessage(doing).setCancelable(false).show()
        io.execute {
            val result = runCatching(job)
            activity.runOnUiThread {
                if (activity.isDestroyed || activity.isFinishing) return@runOnUiThread
                busy.dismiss()
                result.onSuccess(then).onFailure {
                    Log.w("SaveSheet", doing, it)
                    say("That didn't work", "${it.message ?: it}")
                }
            }
        }
    }

    private fun say(title: String, message: String) {
        AlertDialog.Builder(activity).setTitle(title).setMessage(message).setPositiveButton(android.R.string.ok, null).show()
    }
}
