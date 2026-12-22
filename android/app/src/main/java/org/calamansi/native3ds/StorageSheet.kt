package org.calamansi.native3ds

import android.app.Activity
import android.os.Environment
import android.os.StatFs
import android.widget.LinearLayout
import org.calamansi.native3ds.settings.ColumnPage
import org.calamansi.native3ds.settings.card
import org.calamansi.native3ds.settings.fact
import org.calamansi.native3ds.settings.line
import org.calamansi.native3ds.settings.say
import org.calamansi.native3ds.ui.Sheet
import org.calamansi.native3ds.ui.Ui
import java.io.File
import java.util.concurrent.atomic.AtomicBoolean

/**
 * What the app keeps on the device and on the memory card, largest first, and what can be done about each. Saves are
 * not in the list (GameFiles). Every change is asked for, and refused while a game runs or [busy] (a build).
 */
class StorageSheet(
    private val activity: Activity,
    /** What a game or ROM hack is called. */
    private val name: (String) -> String,
    private val busy: () -> Boolean,
    private val onChanged: () -> Unit,
) {
    constructor(activity: Activity, names: Map<String, String>, busy: () -> Boolean, onChanged: () -> Unit) :
        this(activity, { names[it] ?: it }, busy, onChanged)

    private val files = GameFiles(activity.filesDir, activity.cacheDir)
    private var found: List<GameFiles.Entry>? = null

    /** This app's own folder on a memory card that is in the device and writable. */
    private val card: File? = activity.getExternalFilesDirs(null).drop(1)
        .firstOrNull { it != null && Environment.getExternalStorageState(it) == Environment.MEDIA_MOUNTED }

    private val page = ColumnPage(activity, "Storage", "Your saves and game files are not listed. Nothing here touches them.") { fill(it) }

    fun show() {
        page.show()
        refresh()
    }

    private fun refresh() = background({ files.entries().sortedByDescending { it.bytes } }) {
        found = it
        page.draw()
    }

    private fun fill(column: LinearLayout) {
        val found = found
        if (found == null) {
            Ui.add(column, Ui.body(activity, "Adding up..."), 14)
            return
        }
        column.card("Free space", listOfNotNull(
            fact(activity, "phone", "This device", free(activity.filesDir)),
            card?.let { fact(activity, "storage", "Memory card", free(it)) },
        ))
        for ((title, kind, icon) in listOf(
            Triple("Builds", GameFiles.Kind.BUILD, "build"),
            Triple("Texture packs", GameFiles.Kind.TEXTURES, "picture"),
            Triple("Updates, DLC, mods and HD movies", GameFiles.Kind.CONTENT, "dlc"),
            Triple("Download Play", GameFiles.Kind.DOWNLOAD_PLAY, "download"),
            Triple("Leftovers", GameFiles.Kind.LEFTOVERS, "trash"),
        )) column.card(title, found.filter { it.kind == kind }.map { entry ->
            val size = Sizes.text(entry.bytes)
            when (kind) {
                GameFiles.Kind.CONTENT -> fact(activity, icon, title(entry), "$size. Remove it on the game's own page.")
                GameFiles.Kind.TEXTURES -> line(activity, icon, title(entry), "$size, on ${if (entry.onCard) "the memory card" else "this device"}") { choose(entry) }
                else -> line(activity, icon, title(entry), size) { choose(entry) }
            }
        })
        if (found.isEmpty()) Ui.add(column, Ui.body(activity, "There is nothing to clear."), 14)
    }

    private fun title(e: GameFiles.Entry) = e.titleId?.let(name) ?: e.path.name

    private fun free(at: File) = "${Sizes.text(StatFs(at.path).availableBytes)} free"

    private fun choose(entry: GameFiles.Entry) {
        val what = "Deletes ${Sizes.text(entry.bytes)}. " + when (entry.kind) {
            GameFiles.Kind.BUILD -> "To play it natively again, build the game again. Its saves stay."
            GameFiles.Kind.TEXTURES -> "To use them again, import or download the pack. The game, its mods and its saves stay."
            GameFiles.Kind.DOWNLOAD_PLAY -> "A host's game sends it again."
            GameFiles.Kind.CONTENT, GameFiles.Kind.LEFTOVERS -> "Nothing uses it."
        }
        val delete = { change("Deleted.") { files.remove(entry) } }
        val to = if (entry.onCard) null else card
        if (entry.kind != GameFiles.Kind.TEXTURES || !entry.onCard && to == null) {
            return Ui.confirmDanger(activity, "Delete ${title(entry)}?", what, "Delete") { delete() }
        }
        Sheet(activity).setTitle(title(entry)).setMessage(what)
            .setPositiveButton("Delete") { _, _ -> delete() }
            .setNeutralButton(if (to == null) "Move to device" else "Move to card") { _, _ -> move(entry, to) }
            .setNegativeButton("Cancel", null).show()
    }

    private fun move(entry: GameFiles.Entry, to: File?) {
        val cancelled = AtomicBoolean()
        val dialog = Sheet(activity).setTitle("Moving textures").setMessage("Copying...").setCancelable(false)
            .setNegativeButton("Cancel") { _, _ -> cancelled.set(true) }.create()
        val started = change("Moved.", after = { dialog.dismiss() }) {
            var shown = -1L
            files.move(entry.titleId!!, to, cancelled::get) { done, total ->
                val percent = if (total > 0) done * 100 / total else 100
                if (percent != shown) {
                    shown = percent
                    activity.runOnUiThread { Sheet.message(dialog, "Copying... $percent%") }
                }
            }
        }
        if (started) dialog.show()
    }

    private fun change(done: String, after: () -> Unit = {}, work: () -> Unit): Boolean {
        if (busy() || GameSession.playing(activity)) {
            say(activity, "Close the game and let the build finish first.")
            return false
        }
        background({ runCatching(work).exceptionOrNull() }) { error ->
            after()
            say(activity, error?.message ?: done)
            onChanged()
            refresh()
        }
        return true
    }

    private fun <T> background(work: () -> T, then: (T) -> Unit) = org.calamansi.native3ds.settings.background(activity, work, then)
}
