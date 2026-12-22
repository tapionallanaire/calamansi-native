package org.calamansi.native3ds

import android.app.Activity
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.KeyEvent
import android.view.PixelCopy
import android.view.SurfaceView
import android.view.View
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.Toast
import androidx.appcompat.app.AlertDialog
import com.google.android.material.dialog.MaterialAlertDialogBuilder
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.text.DateFormat
import java.util.Date

/**
 * Save states in a running game: the quick state (and the one it last replaced) and nine slots with their
 * picture and date. The game waits while a question is open, and the states are saved and loaded on its thread.
 */
class StateMenu(
    private val act: Activity,
    private val screen: SurfaceView,
    private val files: StateFiles,
    private val host: Host,
) {
    interface Host {
        /** Hold the game still for a question or a save, apart from the player's own pause. Letting go drops held inputs. */
        fun holdGame(held: Boolean)

        /** Run [job] on the game thread between two frames, paused or not. */
        fun onGameThread(job: () -> Unit)

        /** A state is about to replace the game. On the game thread. */
        fun beforeLoad()

        /** A state replaced the game: run on even if it was paused. */
        fun stateLoaded()
    }

    private val prefs = act.getSharedPreferences("calamansi_native_prefs", android.content.Context.MODE_PRIVATE)
    private var holds = 0
    private val dates = DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT)

    /** The rows of the side panel. [close] puts the panel away first, so a question has the screen to itself. */
    fun rows(close: () -> Unit): List<View> {
        fun row(title: String, subtitle: String, onClick: () -> Unit) =
            CalamansiTheme.settingRow(act, title, subtitle) {
                close()
                onClick()
            }
        val quick = files.slot(StateFiles.QUICK)
        return listOf(
            row("Quick Save", if (quick.exists) "Last saved ${savedAt(quick)}" else "No quick save yet") { quickSave() },
            row("Quick Load", "Go back to the quick save, or the one before it") { quickLoad() },
            row("Save to Slot", "Nine slots, asked before one is overwritten") { ifFree { slots(saving = true) } },
            row("Load from Slot", "Load or delete a saved slot") { ifFree { slots(saving = false) } },
        )
    }

    fun quickSave() = ifFree { save(StateFiles.QUICK) }

    fun quickLoad() = ifFree { askQuickLoad(older = false) }

    /** A second press while one is under way is left out: a double quick save would write over the older state too. */
    private fun ifFree(action: () -> Unit) {
        if (holds == 0) action()
    }

    private fun name(slot: Int) = if (slot == StateFiles.QUICK) "Quick state" else "Slot $slot"

    private fun savedAt(entry: StateFiles.Entry): String = dates.format(Date(entry.state.lastModified()))

    private fun toast(text: String) = Toast.makeText(act, text, Toast.LENGTH_LONG).show()

    /** Copies the game screen, then saves on the game thread. The save takes the picture along. */
    private fun save(slot: Int) {
        hold()
        if (screen.width <= 0 || screen.height <= 0) {
            write(slot, null)
            return
        }
        val shot = Bitmap.createBitmap(
            PICTURE_WIDTH,
            (PICTURE_WIDTH * screen.height / screen.width).coerceAtLeast(1),
            Bitmap.Config.ARGB_8888,
        )
        try {
            PixelCopy.request(screen, shot, { result ->
                write(slot, shot.takeIf { result == PixelCopy.SUCCESS })
            }, Handler(Looper.getMainLooper()))
        } catch (e: IllegalArgumentException) { // no surface to copy right now
            Log.w(TAG, "No picture for the saved state", e)
            write(slot, null)
        }
    }

    private fun write(slot: Int, shot: Bitmap?) = host.onGameThread {
        writePicture(files.newPicture(slot), shot)
        val error = JSONObject(NativeBridge.nativeSaveState(slot)).optString("error")
        act.runOnUiThread {
            release()
            toast(error.ifEmpty { "${name(slot)} saved" })
        }
    }

    private fun writePicture(file: File, shot: Bitmap?) {
        file.delete() // one left by a save that failed is not this one's
        if (shot == null) return
        try {
            file.parentFile?.mkdirs()
            file.outputStream().use { shot.compress(Bitmap.CompressFormat.JPEG, 80, it) }
        } catch (e: IOException) {
            Log.w(TAG, "No picture for the saved state", e)
            file.delete()
        }
    }

    /** [previous]: the quick state the last quick save wrote over. [anyway]: though the game's files changed. */
    private fun load(slot: Int, previous: Boolean = false, anyway: Boolean = false) {
        hold()
        host.onGameThread {
            host.beforeLoad()
            val result = JSONObject(NativeBridge.nativeLoadState(slot, previous, anyway))
            val error = result.optString("error")
            val changed = result.optString("files_changed")
            act.runOnUiThread {
                when {
                    act.isFinishing || act.isDestroyed -> {}
                    changed.isNotEmpty() -> askLoadAnyway(slot, previous, changed)
                    error.isNotEmpty() -> toast(error)
                    else -> {
                        host.stateLoaded()
                        toast("${name(slot)} loaded")
                    }
                }
                release()
            }
        }
    }

    private fun askQuickLoad(older: Boolean) {
        val quick = files.slot(StateFiles.QUICK)
        val previous = files.previousQuick()
        if (!quick.exists && !previous.exists) {
            toast("No quick save yet")
            return
        }
        val showOlder = previous.exists && (older || !quick.exists)
        val shown = if (showOlder) previous else quick
        val other = if (showOlder) quick else previous
        val question = MaterialAlertDialogBuilder(act)
            .setTitle("Load quick state?")
            .setMessage(loses(shown))
            .setPositiveButton("Load") { _, _ -> load(StateFiles.QUICK, previous = showOlder) }
            .setNegativeButton("Cancel", null)
        if (other.exists) {
            question.setNeutralButton("Use the one from ${savedAt(other)}") { _, _ -> askQuickLoad(!showOlder) }
        }
        picture(shown, 220)?.let { question.setView(it) }
        show(question)
    }

    private fun loses(entry: StateFiles.Entry) =
        "Saved ${savedAt(entry)}. Progress since then is lost, and saving in the game afterwards replaces a newer in-game save (a copy is kept in its backups)."

    private fun askLoadAnyway(slot: Int, previous: Boolean, why: String) = show(
        MaterialAlertDialogBuilder(act)
            .setTitle("${name(slot)} was saved with other game files")
            .setMessage(
                "The game, update, DLC or mods changed since this state was saved: $why.\n\n" +
                    "Loading it anyway may crash the game or make it act strangely until you load an in-game save. " +
                    "Your in-game saves are not changed unless you save.",
            )
            .setPositiveButton("Load anyway") { _, _ -> load(slot, previous, anyway = true) }
            .setNegativeButton("Cancel", null),
    )

    private fun slots(saving: Boolean) {
        val shown = StateFiles.NUMBERED.filter { saving || files.slot(it).exists }
        if (shown.isEmpty()) {
            toast("No saved slots yet")
            return
        }
        val list = LinearLayout(act).apply {
            orientation = LinearLayout.VERTICAL
            val p = CalamansiTheme.dp(act, 16)
            setPadding(p, p, p, p)
        }
        var dialog: AlertDialog? = null
        for (slot in shown) {
            val entry = files.slot(slot)
            val row = CalamansiTheme.settingRow(act, "Slot $slot", if (entry.exists) savedAt(entry) else "Empty") {
                dialog?.dismiss()
                if (entry.exists) askSlot(slot, entry, saving) else save(slot)
            }
            picture(entry, 54)?.let { row.addView(it, 0) }
            list.addView(row)
        }
        dialog = show(
            MaterialAlertDialogBuilder(act)
                .setTitle(if (saving) "Save to slot" else "Load from slot")
                .setView(ScrollView(act).apply { addView(list) })
                .setNegativeButton("Cancel", null),
            focus = list.getChildAt(0),
        )
    }

    private fun askSlot(slot: Int, entry: StateFiles.Entry, saving: Boolean) {
        val question = MaterialAlertDialogBuilder(act)
            .setTitle(if (saving) "Overwrite slot $slot?" else "Load slot $slot?")
            .setMessage(if (saving) "It holds the state saved ${savedAt(entry)}." else loses(entry))
            .setPositiveButton(if (saving) "Overwrite" else "Load") { _, _ -> if (saving) save(slot) else load(slot) }
            .setNeutralButton("Delete") { _, _ -> askDelete(slot, entry) }
            .setNegativeButton("Cancel", null)
        picture(entry, 220)?.let { question.setView(it) }
        show(question)
    }

    private fun askDelete(slot: Int, entry: StateFiles.Entry) {
        val question = MaterialAlertDialogBuilder(act)
            .setTitle("Delete slot $slot?")
            .setMessage("The state saved ${savedAt(entry)} is removed. This cannot be undone.")
            .setPositiveButton("Delete") { _, _ ->
                toast(if (files.delete(slot)) "Slot $slot deleted" else "Could not delete slot $slot")
            }
            .setNegativeButton("Cancel", null)
        show(question)
    }

    private fun picture(entry: StateFiles.Entry, heightDp: Int): ImageView? {
        val shot = BitmapFactory.decodeFile(entry.picture.path) ?: return null
        val height = CalamansiTheme.dp(act, heightDp)
        return ImageView(act).apply {
            setImageBitmap(shot)
            adjustViewBounds = true
            maxHeight = height
            contentDescription = "The game when it was saved"
            layoutParams = LinearLayout.LayoutParams(height * shot.width / shot.height, height).apply {
                rightMargin = CalamansiTheme.dp(act, 12)
            }
        }
    }

    /**
     * Shows [question] with the game held behind it. The mapped 3DS A and B confirm and cancel, as in the
     * side panel. Only a fresh press counts: the release of the key that opened it must not.
     * [focus] is what A picks at first, Cancel if null: pressing A twice must not lose progress or a state.
     */
    private fun show(question: MaterialAlertDialogBuilder, focus: View? = null): AlertDialog {
        hold()
        val dialog = question.create()
        dialog.setOnDismissListener { release() }
        dialog.setOnKeyListener { _, code, event ->
            val bit = Controls.load(prefs, files.titleId)[code]
            if (Controls.isFixed(code) || (bit != 0 && bit != 1)) return@setOnKeyListener false
            if (event.action == KeyEvent.ACTION_DOWN && event.repeatCount == 0) {
                if (bit == 1) dialog.cancel() else dialog.currentFocus?.performClick()
            }
            true
        }
        dialog.show()
        // from touch: in touch mode a plain requestFocus leaves nothing focused, and A would do nothing
        (focus ?: dialog.getButton(AlertDialog.BUTTON_NEGATIVE)).requestFocusFromTouch()
        return dialog
    }

    /** Questions, saves and loads each hold the game; one a button leads to does so before the last lets go. */
    private fun hold() {
        if (holds++ == 0) host.holdGame(true)
    }

    private fun release() {
        if (--holds == 0) host.holdGame(false)
    }

    private companion object {
        const val TAG = "CalamansiNative"
        const val PICTURE_WIDTH = 320
    }
}
