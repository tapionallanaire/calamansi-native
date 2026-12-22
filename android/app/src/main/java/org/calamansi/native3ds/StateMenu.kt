package org.calamansi.native3ds

import android.app.Activity
import android.app.AlertDialog
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.PixelCopy
import android.view.SurfaceView
import android.view.View
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.Toast
import org.calamansi.native3ds.ingame.MenuKeys
import org.calamansi.native3ds.ui.Icons
import org.calamansi.native3ds.ui.PadFocus
import org.calamansi.native3ds.ui.Sheet
import org.calamansi.native3ds.ui.Toasts
import org.calamansi.native3ds.ui.Ui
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

    private var holds = 0
    private val dates = DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT)

    fun quickSave() = ifFree { save(StateFiles.QUICK) }

    fun quickLoad() = ifFree { askQuickLoad(older = false) }

    /** Saved moments: the quick state and the nine slots. */
    fun open() = ifFree(::list)

    /** A second press while one is under way is left out: a double quick save would write over the older state too. */
    private fun ifFree(action: () -> Unit) {
        if (holds == 0) action()
    }

    private fun name(slot: Int) = if (slot == StateFiles.QUICK) "Quick save" else "Slot $slot"

    private fun savedAt(entry: StateFiles.Entry): String = dates.format(Date(entry.state.lastModified()))

    private fun toast(text: String) = Toasts.makeText(act, text, Toast.LENGTH_LONG).show()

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
            toast("There is no quick save yet")
            return
        }
        val showOlder = previous.exists && (older || !quick.exists)
        val shown = if (showOlder) previous else quick
        val other = if (showOlder) quick else previous
        val question = Sheet(act)
            .setTitle("Load the quick save?")
            .setMessage(loses(shown))
            .setPositiveButton("Load") { _, _ -> load(StateFiles.QUICK, previous = showOlder) }
            .setNegativeButton("Cancel", null)
        if (other.exists) {
            question.setNeutralButton(if (showOlder) "The newer one" else "The one before") { _, _ -> askQuickLoad(!showOlder) }
        }
        picture(shown, 220)?.let { question.setView(it) }
        show(question)
    }

    private fun loses(entry: StateFiles.Entry) =
        "Saved ${savedAt(entry)}. Loading it loses what you did since. If you then save in the game, a newer save of the game is replaced; a copy of it is kept."

    private fun askLoadAnyway(slot: Int, previous: Boolean, why: String) = show(
        Sheet(act)
            .setTitle("${name(slot)} was saved with other game files")
            .setMessage(
                "The game, update, DLC or mods changed since this state was saved: $why.\n\n" +
                    "Loading it anyway may crash the game or make it act strangely until you go back to a save of the game. " +
                    "The game's own saves are not changed unless you save.",
            )
            .setPositiveButton("Load anyway") { _, _ -> load(slot, previous, anyway = true) }
            .setNegativeButton("Cancel", null),
    )

    private fun list() {
        val list = LinearLayout(act).apply { orientation = LinearLayout.VERTICAL }
        var dialog: AlertDialog? = null
        for (slot in listOf(StateFiles.QUICK) + StateFiles.NUMBERED) {
            val entry = files.slot(slot)
            val row = Ui.Setting(act, "", name(slot)) {
                dialog?.dismiss()
                when {
                    slot == StateFiles.QUICK && (entry.exists || files.previousQuick().exists) -> askQuickLoad(older = false)
                    entry.exists -> askSlot(slot, entry)
                    else -> save(slot)
                }
            }
            row.value(if (entry.exists) savedAt(entry) else "Empty. Choose it to save here.").chevron(act)
            val shot = picture(entry, 44)
            if (shot != null) {
                row.tile.visibility = View.GONE
                row.view.addView(shot, 0)
            } else {
                Icons.tile(row.tile, if (entry.exists) "history" else "add")
            }
            list.addView(row.view, Ui.fill())
        }
        dialog = show(
            Ui.sheet(act, "Saved moments", list)
                .setMessage("Each is the exact moment you saved, and works only in the way of playing it was made in.")
                .setNegativeButton("Close", null),
            focus = list.getChildAt(0),
        )
    }

    private fun askSlot(slot: Int, entry: StateFiles.Entry) {
        val choices = listOf<Pair<String, () -> Unit>>(
            "Load" to { load(slot) },
            "Save over it" to { askOver(slot, entry) },
            "Delete" to { askDelete(slot, entry) },
        )
        val column = LinearLayout(act).apply { orientation = LinearLayout.VERTICAL }
        picture(entry, 180)?.let { column.addView(it) }
        var dialog: AlertDialog? = null
        for ((words, run) in choices) {
            Ui.add(column, Ui.button(act, words, if (words == "Delete") Ui.Kind.DANGER else Ui.Kind.TONAL) { dialog?.dismiss(); run() }, 8)
        }
        dialog = show(Ui.sheet(act, name(slot), column).setMessage(loses(entry)).setNegativeButton("Cancel", null))
    }

    private fun askOver(slot: Int, entry: StateFiles.Entry) {
        show(
            Sheet(act).setTitle("Save over ${name(slot).lowercase()}?").setMessage("The moment saved ${savedAt(entry)} is replaced.")
                .setPositiveButton("Save") { _, _ -> save(slot) }
                .setNegativeButton("Cancel", null),
        )
    }

    private fun askDelete(slot: Int, entry: StateFiles.Entry) {
        show(
            Sheet(act).setTitle("Delete ${name(slot).lowercase()}?").setMessage("The moment saved ${savedAt(entry)} is removed. This can't be undone.")
                .setPositiveButton("Delete") { _, _ -> toast(if (files.delete(slot)) "${name(slot)} deleted" else "${name(slot)} could not be deleted") }
                .setNegativeButton("Cancel", null),
        )
    }

    private fun picture(entry: StateFiles.Entry, heightDp: Int): ImageView? {
        val shot = BitmapFactory.decodeFile(entry.picture.path) ?: return null
        val height = Ui.dp(act, heightDp.toFloat())
        return ImageView(act).apply {
            setImageBitmap(shot)
            adjustViewBounds = true
            maxHeight = height
            contentDescription = "The game when it was saved"
            layoutParams = LinearLayout.LayoutParams(height * shot.width / shot.height, height).apply {
                rightMargin = Ui.dp(act, 12f)
            }
        }
    }

    /**
     * Shows [question] with the game held behind it. [focus] is what a controller picks at first, Cancel if null:
     * pressing A twice must not lose progress or a state.
     */
    private fun show(question: Sheet, focus: View? = null): AlertDialog {
        hold()
        val dialog = question.setOnKeyListener(MenuKeys.forDialog(act)).create()
        dialog.setOnDismissListener { release() }
        dialog.show()
        dialog.window?.let(PadFocus::watch)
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
