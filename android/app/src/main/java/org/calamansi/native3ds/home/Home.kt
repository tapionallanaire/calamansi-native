package org.calamansi.native3ds.home

import android.app.Activity
import android.content.Intent
import android.util.Log
import org.calamansi.native3ds.FrontendFiles
import org.calamansi.native3ds.MainActivity
import org.calamansi.native3ds.ui.HomePages
import org.calamansi.native3ds.ui.RowAction
import org.calamansi.native3ds.ui.Seams
import org.calamansi.native3ds.ui.Toasts
import kotlin.concurrent.thread

/** Home and Setup, as the other parts call them. */
object Home : HomePages {
    override val ready = setOf("game_folders", "home_view", "home_sort")

    override val actions = mapOf(
        "game_folders" to RowAction({ act, _ ->
            GameFolders.list(act).let { if (it.isEmpty()) "No folder yet" else if (it.size == 1) Folders.say(it[0]) else "${it.size} folders" }
        }) { act, _, changed -> Folders.show(act, changed) },
        "rescan" to RowAction { act, _, changed ->
            Library.refresh(act) {
                val n = Library.games.size
                Toasts.makeText(act, if (n == 0) "No games found." else if (n == 1) "1 game found." else "$n games found.", 0).show()
            }
            changed()
        },
        "console_keys" to RowAction({ act, _ -> if (Keys.has(act)) "Added" else "Not added" }) { act, _, changed -> Keys.ask(act, changed) },
        "frontend_files" to RowAction { act, _, _ -> writeFrontendFiles(act) },
    )

    override fun play(act: Activity, tid: String) {
        val game = Library.find(tid) ?: return missing(act)
        if (game.isBuilt || GameStart.emulated(game)) GameStart.play(act, game) else Seams.game.open(act, tid)
    }

    override fun build(act: Activity, tid: String) { Library.find(tid)?.let { GameStart.build(act, it) } ?: missing(act) }

    private fun missing(act: Activity) = Toasts.makeText(act, "This game is not in your game folders.", 1).show()

    override fun rescan(act: Activity) = Library.refresh(act)

    private fun writeFrontendFiles(act: Activity) {
        val built = Library.games.filter { it.isBuilt || GameStart.emulated(it) }.associate { it.tid to it.name }
        if (built.isEmpty()) return Toasts.makeText(act, if (GameStart.emulationWorks) "There is no game to play yet." else "Build a game first.", 1).show()
        Picks.folder(act) { tree ->
            inBackground(act, "${built.size} launch files written. README.txt there says how to use them.", "The launch files were not written") {
                FrontendFiles.export(act.applicationContext, tree, built)
            }
        }
    }

    private fun inBackground(act: Activity, good: String, bad: String, done: () -> Unit = {}, work: () -> Unit) {
        thread {
            val error = runCatching(work).onFailure { Log.w("CalamansiNative", bad, it) }.exceptionOrNull()
            act.runOnUiThread {
                Toasts.makeText(act, if (error == null) good else "$bad: ${error.message}", 1).show()
                done()
            }
        }
    }

    override fun openSetup(act: Activity) {
        if (act is MainActivity) act.showSetup()
        else act.startActivity(Intent(act, MainActivity::class.java).putExtra("action", "setup").addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP))
    }
}
