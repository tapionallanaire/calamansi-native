package org.calamansi.native3ds.home

import android.app.Activity
import android.content.Intent
import android.util.Log
import org.calamansi.native3ds.BuildJob
import org.calamansi.native3ds.FrontendFiles
import org.calamansi.native3ds.GameFiles
import org.calamansi.native3ds.GameSession
import org.calamansi.native3ds.MainActivity
import org.calamansi.native3ds.ui.HomePages
import org.calamansi.native3ds.ui.RowAction
import org.calamansi.native3ds.ui.Seams
import org.calamansi.native3ds.ui.Toasts
import org.calamansi.native3ds.ui.Ui
import java.io.File
import kotlin.concurrent.thread

/** Home and Setup, as the other parts call them. */
object Home : HomePages {
    override val ready = setOf("game_folders", "home_view", "home_sort")

    override val actions = mapOf(
        "game_folders" to RowAction({ act, _ ->
            GameFolders.list(act).let { if (it.isEmpty()) "No folder yet" else if (it.size == 1) Folders.say(it[0]) else "${it.size} folders" }
        }) { act, _, changed -> Folders.show(act, changed) },
        "rescan" to RowAction { act, _, changed ->
            rescan(act)
            changed()
        },
        "console_keys" to RowAction({ act, _ -> if (Keys.has(act)) "Added" else "Not added" }) { act, _, changed -> Keys.ask(act, changed) },
        "dump" to RowAction({ _, tid -> tid?.let(Library::find)?.dumpPath?.let { File(it).name } }, { _, tid -> tid != null }) { act, tid, changed ->
            if (tid != null) GameStart.askDump(act, tid, changed)
        },
        "build" to RowAction(fits = { _, tid -> tid?.let(Library::find)?.profile == true }) { act, tid, _ -> if (tid != null) build(act, tid) },
        "remove_build" to RowAction(fits = { _, tid -> tid?.let(Library::find)?.isBuilt == true }) { act, tid, changed ->
            if (tid != null) removeBuild(act, tid, changed)
        },
        "home_screen" to RowAction(fits = { _, tid -> tid?.let(Library::find)?.isBuilt == true }) { act, tid, _ ->
            tid?.let(Library::find)?.let { Toasts.makeText(act, FrontendFiles.pin(act, it.tid, it.name), 1).show() }
        },
        "frontend_files" to RowAction { act, _, _ -> writeFrontendFiles(act) },
    )

    override fun play(act: Activity, tid: String) {
        val game = Library.find(tid) ?: return
        if (game.isBuilt || GameStart.emulated(game)) GameStart.play(act, game) else Seams.game.open(act, tid)
    }

    override fun build(act: Activity, tid: String) { Library.find(tid)?.let { GameStart.build(act, it) } }

    override fun rescan(act: Activity) = Library.refresh(act) {
        val n = Library.games.size
        Toasts.makeText(act, if (n == 0) "No games found." else if (n == 1) "1 game found." else "$n games found.", 0).show()
    }

    fun removeBuild(act: Activity, tid: String, changed: () -> Unit) {
        val game = Library.find(tid) ?: return
        fun busy() = (BuildJob.current?.failed == false || GameSession.playing(act)).also {
            if (it) Toasts.makeText(act, "Close the game and let the build finish first.", 1).show()
        }
        if (busy()) return
        Ui.confirmDanger(act, "Remove the build of ${game.name}?", "Its saves, textures and your file stay. To play it natively again, build it again.", "Remove") {
            if (busy()) return@confirmDanger   // the next build in the queue may have started meanwhile
            inBackground(act, "Removed the build of ${game.name}.", "The build could not be removed", { Library.refresh(act, changed) }) {
                GameFiles(act.filesDir, act.cacheDir).removeBuild(tid)
            }
        }
    }

    private fun writeFrontendFiles(act: Activity) {
        val built = Library.games.filter { it.isBuilt }.associate { it.tid to it.name }
        if (built.isEmpty()) return Toasts.makeText(act, "Build a game first.", 1).show()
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
