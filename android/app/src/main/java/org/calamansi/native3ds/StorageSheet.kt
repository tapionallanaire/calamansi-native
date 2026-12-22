package org.calamansi.native3ds

import android.app.Activity
import android.app.AlertDialog
import android.os.Environment
import android.os.StatFs
import android.view.ViewGroup
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import java.io.File
import java.util.concurrent.atomic.AtomicBoolean

/**
 * What the app keeps on the device and on the memory card, largest first, and what can be done about each. Saves are
 * not in the list (GameFiles). Every change is asked for, and refused while a game runs or [busy] (a build).
 */
class StorageSheet(
    private val activity: Activity,
    private val names: Map<String, String>,
    private val busy: () -> Boolean,
    private val onChanged: () -> Unit,
) {
    private val files = GameFiles(activity.filesDir, activity.cacheDir)

    /** This app's own folder on a memory card that is in the device and writable. */
    private val card: File? = activity.getExternalFilesDirs(null).drop(1)
        .firstOrNull { it != null && Environment.getExternalStorageState(it) == Environment.MEDIA_MOUNTED }

    private val rows = LinearLayout(activity).apply {
        orientation = LinearLayout.VERTICAL
        val pad = CalamansiTheme.dp(activity, 16)
        setPadding(pad, pad, pad, pad)
    }

    fun show() {
        AlertDialog.Builder(activity).setTitle("Storage").setView(ScrollView(activity).apply { addView(rows) })
            .setPositiveButton("Close", null).show()
        refresh()
    }

    private fun refresh() = background({ files.entries() }) { found ->
        rows.removeAllViews()
        rows.addView(TextView(activity).apply {
            text = listOfNotNull(
                "Free on the device: ${free(activity.filesDir)}",
                card?.let { "Free on the card: ${free(it)}" },
                "Your saves and game dumps are not listed; nothing here touches them.",
            ).joinToString("\n")
            setTextColor(CalamansiTheme.TEXT_SECONDARY)
            textSize = 12f
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT)
                .apply { bottomMargin = CalamansiTheme.dp(activity, 10) }
        })
        for (entry in found) {
            val (what, note) = when (entry.kind) {
                GameFiles.Kind.BUILD -> "Build" to "Made from your dump; needed to play"
                GameFiles.Kind.TEXTURES -> "Textures" to if (entry.onCard) "On the memory card" else "On the device"
                GameFiles.Kind.CONTENT -> "Updates, DLC, mods and HD movies" to "Removed on the game's own page"
                GameFiles.Kind.DOWNLOAD_PLAY -> "Download Play programs" to "Sent by other players' games"
                GameFiles.Kind.LEFTOVERS -> "Leftovers" to "Files an interrupted build, import or download left"
            }
            rows.addView(CalamansiTheme.settingRow(activity, title(what, entry), note, Sizes.text(entry.bytes)) {
                if (entry.kind != GameFiles.Kind.CONTENT) choose(what, entry)
            })
        }
    }

    private fun title(what: String, e: GameFiles.Entry) = e.titleId?.let { "$what: ${names[it] ?: it}" } ?: "$what: ${e.path.name}"

    private fun free(at: File) = Sizes.text(StatFs(at.path).availableBytes)

    private fun choose(what: String, entry: GameFiles.Entry) {
        val dialog = AlertDialog.Builder(activity).setTitle(title(what, entry))
            .setMessage(
                "Deletes ${Sizes.text(entry.bytes)}. " + when (entry.kind) {
                    GameFiles.Kind.BUILD -> "To play again, build the game from your dump. Its saves stay."
                    GameFiles.Kind.TEXTURES -> "To use them again, import or download the pack. The game, its mods and its saves stay."
                    GameFiles.Kind.DOWNLOAD_PLAY -> "A host's game sends them again."
                    GameFiles.Kind.CONTENT, GameFiles.Kind.LEFTOVERS -> "Nothing uses them."
                },
            )
            .setPositiveButton("Delete") { _, _ -> change("Deleted") { files.remove(entry) } }
            .setNegativeButton("Cancel", null)
        if (entry.kind == GameFiles.Kind.TEXTURES && entry.onCard) dialog.setNeutralButton("Move to device") { _, _ -> move(entry, null) }
        else if (entry.kind == GameFiles.Kind.TEXTURES && card != null) dialog.setNeutralButton("Move to card") { _, _ -> move(entry, card) }
        dialog.show()
    }

    private fun move(entry: GameFiles.Entry, to: File?) {
        val cancelled = AtomicBoolean()
        val dialog = AlertDialog.Builder(activity).setTitle("Moving textures").setMessage("Copying…").setCancelable(false)
            .setNegativeButton("Cancel") { _, _ -> cancelled.set(true) }.create()
        val started = change("Moved", after = { dialog.dismiss() }) {
            var shown = -1L
            files.move(entry.titleId!!, to, cancelled::get) { done, total ->
                val percent = if (total > 0) done * 100 / total else 100
                if (percent != shown) {
                    shown = percent
                    activity.runOnUiThread { dialog.setMessage("Copying… $percent%") }
                }
            }
        }
        if (started) dialog.show()
    }

    private fun change(done: String, after: () -> Unit = {}, work: () -> Unit): Boolean {
        if (busy() || GameSession.playing(activity)) {
            Toast.makeText(activity, "Close the game and let the build finish first.", Toast.LENGTH_LONG).show()
            return false
        }
        background({ runCatching(work).exceptionOrNull() }) { error ->
            after()
            Toast.makeText(activity, error?.message ?: done, Toast.LENGTH_LONG).show()
            onChanged()
            refresh()
        }
        return true
    }

    private fun <T> background(work: () -> T, then: (T) -> Unit) {
        Thread({
            val result = work()
            activity.runOnUiThread { if (!activity.isFinishing && !activity.isDestroyed) then(result) }
        }, "storage").start()
    }
}
