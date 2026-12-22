package org.calamansi.native3ds.home

import android.app.Activity
import android.app.AlertDialog
import android.os.Environment
import org.calamansi.native3ds.ui.Icons
import org.calamansi.native3ds.ui.Sheet
import org.calamansi.native3ds.ui.Toasts
import org.calamansi.native3ds.ui.Ui
import java.io.File

/** The sheets for the game folders and for the games the app can play. */
object Folders {
    fun show(act: Activity, changed: () -> Unit) {
        val folders = GameFolders.list(act)
        val box = Sheet.Body(act)
        box.text(if (folders.isEmpty()) "The app looks in no folder yet. Add the one your games are in." else "The app looks for games in these folders and in the folders inside them.")
        var sheet: AlertDialog? = null
        fun again() {
            sheet?.dismiss()
            Library.refresh(act, changed)
            show(act, changed)
        }
        for (folder in folders) {
            val row = Ui.Setting(act, "", folder.name) { remove(act, folder, ::again) }
            Icons.tile(row.tile, "folder_games")
            box.group(row.value(if (folder.isDirectory) say(folder) else "${say(folder)}\nNot there now").view)
        }
        sheet = Sheet(act).setTitle("Game folders").setView(box)
            .setPositiveButton("Done", null)
            .setNeutralButton("Supported games") { _, _ -> showSupported(act) }
            .setNegativeButton("Add a folder") { _, _ -> add(act, ::again) }
            .show()
    }

    fun add(act: Activity, done: () -> Unit) = Picks.folder(act) { uri ->
        val folder = Picks.path(act, uri)
        if (folder == null) Toasts.makeText(act, "That folder can't be used. Choose one on this device or its card.", 1).show()
        else {
            GameFolders.add(act, folder)
            done()
        }
    }

    fun remove(act: Activity, folder: File, done: () -> Unit) {
        Sheet(act).setTitle(folder.name).setMessage("${say(folder)}\n\nThe app stops looking here. The files stay, and so do games you built.")
            .setPositiveButton("Remove from the list") { _, _ ->
                GameFolders.remove(act, folder, File(act.filesDir, "builds"))
                done()
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    /** A folder as a player knows it. */
    @Suppress("DEPRECATION")
    fun say(folder: File): String {
        val own = Environment.getExternalStorageDirectory().path
        return when {
            folder.path.startsWith(own) -> "This device" + folder.path.removePrefix(own).replace("/", " > ")
            folder.path.startsWith("/storage/") -> "Card" + folder.path.removePrefix("/storage/").substringAfter('/', "").split('/').filter { it.isNotEmpty() }.joinToString("") { " > $it" }
            else -> folder.path
        }
    }

    /** Every game that can be built for native play; choosing one asks for its file. */
    fun showSupported(act: Activity) {
        val titles = Library.supported
        val yours = Library.games.mapTo(HashSet()) { it.tid }
        val names = titles.map { if (it.tid in yours) "${it.name}  (yours)" else it.name }
        Sheet(act).setTitle("${titles.size} supported games")
            .setItems(names.toTypedArray<CharSequence>()) { _, i ->
                val title = titles[i]
                val game = Library.find(title.tid)
                if (game != null) GameStart.open(act, game)
                else GameStart.chooseFile(act, title.tid) { Library.find(title.tid)?.let { GameStart.open(act, it) } }
            }
            .setNegativeButton("Close", null)
            .show()
    }
}
