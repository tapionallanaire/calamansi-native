package org.calamansi.native3ds.home

import android.app.Activity
import android.app.ActivityOptions
import android.content.DialogInterface
import android.content.Intent
import android.os.SystemClock
import android.util.Log
import android.view.Display
import org.calamansi.native3ds.BuildJob
import org.calamansi.native3ds.BuildQueue
import org.calamansi.native3ds.GameActivity
import org.calamansi.native3ds.GameSession
import org.calamansi.native3ds.GameWarmup
import org.calamansi.native3ds.GpuDriverDownloader
import org.calamansi.native3ds.ShaderPrecompile
import org.calamansi.native3ds.WirelessRoom
import org.calamansi.native3ds.appPrefs
import org.calamansi.native3ds.content.ContentSheet
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.movies.HdMovies
import org.calamansi.native3ds.settings.Way
import org.calamansi.native3ds.sync.CalamansiNativeSaveSync
import org.calamansi.native3ds.ui.Seams
import org.calamansi.native3ds.ui.Sheet
import org.calamansi.native3ds.ui.Toasts
import org.calamansi.native3ds.ui.Ui
import java.io.File

/** Starts games and their builds, from any screen of the app. Main thread. */
object GameStart {
    private const val TAG = "CalamansiNative"

    val emulationWorks: Boolean get() = Seams.emulation.features().isNotEmpty()

    /** Whether the game is started in emulation: it can be, and that is how it runs. */
    fun emulated(game: Game): Boolean = emulationWorks && Seams.emulation.routeFor(game.tid).way == Way.EMULATION

    /** Whether there is a way to play the game, now or after a build. */
    fun playable(game: Game): Boolean = game.profile || emulationWorks

    /** What A does on a game: plays it, or asks how to make it ready. */
    fun open(act: Activity, game: Game) {
        val build = BuildJob.current
        when {
            build != null && !build.failed && build.tid == game.tid -> askStop(act)
            BuildQueue.get(act).let { it.running && it.items().any { i -> i.titleId == game.tid } } -> askUnqueue(act, game)
            game.isBuilt || emulated(game) -> play(act, game)
            !playable(game) -> Sheet(act).setTitle("Not supported yet")
                .setMessage("${game.name} can't be played in this version of the app.").setPositiveButton("OK", null).show()
            else -> askBuild(act, game)
        }
    }

    private fun askBuild(act: Activity, game: Game) {
        val why = when {
            game.outdated.isNotEmpty() -> "${game.name} was built by another version of the app. Build it again to play. Your saves stay."
            !game.hasDump -> "Choose your copy of ${game.name} first."
            else -> "${game.name} is built once, on this device, before you play it. This can take a while, and you can keep using the app."
        }
        val sheet = Sheet(act).setTitle(game.name).setMessage(why).setNegativeButton("Cancel", null)
        if (game.hasDump) sheet.setPositiveButton("Build for native play") { _, _ -> build(act, game) }
        else sheet.setPositiveButton("Choose the file") { _, _ -> chooseFile(act, game.tid) { } }
        if (emulationWorks && game.hasDump) sheet.setNeutralButton("Play now with emulation") { _, _ -> play(act, game, way = Way.EMULATION) }
        sheet.show().getButton(DialogInterface.BUTTON_POSITIVE)?.isFocusedByDefault = true   // a pad would start on the words
    }

    // ---- builds ----

    fun build(act: Activity, game: Game) {
        if (!game.profile) return open(act, game)
        if (!game.hasDump) return chooseFile(act, game.tid) { Library.find(game.tid)?.let { build(act, it) } }
        build(act, game.tid, game.name, game.dumpPath)
    }

    fun build(act: Activity, tid: String, name: String, dump: String) {
        val queue = BuildQueue.get(act)
        if (!BuildJob.start(act, tid, name, dump, Library.buildDir(act, tid))) {
            queue.add(listOf(BuildQueue.Item(tid, name, dump)))
            if (!queue.running) queue.run()
            Toasts.makeText(act, "$name is built after ${BuildJob.current?.name}.", 0).show()
        }
        BuildJob.listener?.onQueueChanged()
    }

    /** The games Build all would build. */
    fun toBuild(): List<BuildQueue.Item> =
        Library.games.filter { it.profile && it.hasDump && !it.isBuilt }.map { BuildQueue.Item(it.tid, it.name, it.dumpPath) }

    /** Build all, or a queue that was stopped or left when the app closed. */
    fun askBuildAll(act: Activity) {
        val queue = BuildQueue.get(act)
        val waiting = queue.items()
        val all = (waiting + toBuild()).distinctBy { it.titleId }
        if (all.isEmpty()) return
        val sheet = Sheet(act).setTitle(if (all.size == 1) "Build ${all[0].name}?" else "Build ${all.size} games, one after another?")
            .setMessage(
                all.joinToString("\n") { it.name } + "\n\nThis can take hours. Keep the device charging and the app open. " +
                    "It waits while the device is hot, the battery is low or you play. If the app is closed, Build all goes on where it stopped.",
            )
            .setPositiveButton("Start") { _, _ ->
                queue.add(all)
                queue.run()
                BuildJob.startNextQueued(act)
                BuildJob.listener?.onQueueChanged()
            }
            .setNegativeButton("Cancel", null)
        if (waiting.isNotEmpty()) sheet.setNeutralButton("Clear the list") { _, _ ->
            waiting.forEach { queue.remove(it.titleId) }
            BuildJob.listener?.onQueueChanged()
        }
        sheet.show()
    }

    fun askStop(act: Activity) {
        val build = BuildJob.current?.takeIf { !it.failed } ?: return
        val waiting = BuildQueue.get(act).let { q -> if (q.running) q.items().count { it.titleId != build.tid } else 0 }
        val rest = if (waiting == 0) "" else " The ${if (waiting == 1) "game" else "$waiting games"} after it wait until you press Build all."
        Ui.confirmDanger(act, "Stop building ${build.name}?", "You can build it again later.$rest", "Stop") {
            if (BuildJob.current === build) stop(act)   // not the next game's, when this one ended while the question was open
        }
    }

    fun stop(act: Activity) {
        BuildQueue.get(act).stop()
        BuildJob.stop()
        BuildJob.listener?.onQueueChanged()
    }

    private fun askUnqueue(act: Activity, game: Game) {
        Sheet(act).setTitle(game.name).setMessage("Waits until ${BuildJob.current?.name ?: "the next build"} is done.")
            .setPositiveButton("Keep waiting", null)
            .setNegativeButton("Don't build it") { _, _ ->
                BuildQueue.get(act).remove(game.tid)
                BuildJob.listener?.onQueueChanged()
            }.show()
    }

    // ---- a game's file ----

    /** Which of the copies found is used, or another file. */
    fun askDump(act: Activity, tid: String, changed: () -> Unit) {
        val game = Library.find(tid)
        val copies = (listOfNotNull(game?.dumpPath?.takeIf { it.isNotEmpty() }) + game?.dumps.orEmpty()).distinctBy { GameFolders.real(File(it)) }
        if (copies.isEmpty()) return chooseFile(act, tid, changed)
        // the folder too where two have the same name
        val names = copies.map { File(it) }.map { f -> if (copies.count { File(it).name == f.name } > 1) "${f.name}\n${f.parent}" else f.name }
        Sheet(act).setTitle("Dump to use")
            .setSingleChoiceItems(names.toTypedArray<CharSequence>(), 0) { d, i ->
                d.dismiss()
                if (i > 0) use(act, tid, copies[i], changed)
            }
            .setPositiveButton("Choose another file") { _, _ -> chooseFile(act, tid, changed) }
            .setNegativeButton("Cancel", null)
            .show()
    }

    fun chooseFile(act: Activity, tid: String, changed: () -> Unit) = Picks.file(act) { uri ->
        val file = Picks.path(act, uri)
        when {
            file == null || !file.canRead() -> Toasts.makeText(act, "That file can't be used from where it is. Choose one on this device or its card.", 1).show()
            !GameFolders.isGameFile(file.name) -> Toasts.makeText(act, "That is not a 3DS game. Choose a .3ds, .cci, .cxi or .cia file.", 1).show()
            // an update or DLC is no game, and neither is a .cia that can't be read
            GameFolders.found(file) == null -> Toasts.makeText(act, "That file holds no game. Updates and DLC are added on the game's page.", 1).show()
            else -> {
                val says = GameFolders.found(file)?.titleId
                val other = Library.supported.firstOrNull { it.tid == says && it.tid != GameKey.programId(tid) }
                if (other != null) Toasts.makeText(act, "That file is ${other.name}.", 1).show() else use(act, tid, file.path, changed)
            }
        }
    }

    private fun use(act: Activity, tid: String, path: String, changed: () -> Unit) {
        appPrefs(act).edit().putString("dump_$tid", path).apply()
        Library.refresh(act) { if (!act.isDestroyed) changed() }
    }

    // ---- play ----

    private var said = false

    /** [scale] and [swap] only for a start that is to go another way than the settings say. */
    fun play(act: Activity, game: Game, noPrompt: Boolean = false, scale: Int? = null, swap: Boolean? = null, way: Way = if (emulated(game)) Way.EMULATION else Way.NATIVE) =
        play(act, game.tid, game.name, Library.buildDir(act, game.tid), noPrompt, scale, swap, way, game.dumpPath)

    fun play(
        act: Activity, tid: String, name: String, buildDir: File, noPrompt: Boolean = false, scale: Int? = null, swap: Boolean? = null,
        way: Way = Way.NATIVE, dump: String = "",
    ) {
        val start = { start(act, tid, name, buildDir, noPrompt, scale, swap, way, dump) }
        if (way == Way.EMULATION) return start()
        ContentSheet.beforeLaunch(act, tid, name, buildDir, rebuild = { Library.find(tid)?.let { build(act, it) } }, start = start)
    }

    private fun start(act: Activity, tid: String, name: String, buildDir: File, noPrompt: Boolean, scale: Int?, swap: Boolean?, way: Way, dump: String) {
        fun go(room: String = "") {
            HdMovies.recover(act, tid)
            // written now, not later: the game's process reads the same file
            appPrefs(act).edit().putLong("last_played_$tid", System.currentTimeMillis()).commit()
            val intent = Intent(act, GameActivity::class.java).apply {
                putExtra("title_id", tid)
                putExtra("title_name", name)
                putExtra("build_dir", buildDir.absolutePath)
                putExtra("save_root", GameKey.dataDir(act, tid).absolutePath)
                putExtra("custom_driver", GpuDriverDownloader.libraryFor(act, appPrefs(act).getString("custom_driver_path", "").orEmpty()))
                if (scale != null) putExtra("res_scale", scale)
                if (swap != null) putExtra("swap_screens", swap)
                putExtra("save_sync_status", CalamansiNativeSaveSync.get(act).statusBadgeText())
                putExtra("keep_launcher", BuildJob.current?.failed == false || HdMovies.importing != null || room.isNotEmpty())
                if (room.isNotEmpty()) putExtra(WirelessRoom.EXTRA, room)
                putExtra("no_prompt", noPrompt)
                if (way == Way.EMULATION) putExtra("way", way.name).putExtra("dump_path", dump)
            }
            if (way == Way.EMULATION && !said) {
                said = true
                Toasts.makeText(act, "Playing with emulation", 0).show()
            }
            // the game belongs on the main screen, also when the app was opened on the second one
            val main = ActivityOptions.makeBasic().setLaunchDisplayId(Display.DEFAULT_DISPLAY).toBundle()
            try {
                act.startActivity(intent, main)
            } catch (e: SecurityException) {
                Log.w(TAG, "Can't choose the game's screen", e)
                act.startActivity(intent)
            }
        }
        // a running game keeps its saves: it is asked first, and starts this one through MainActivity (GameActivity)
        if (GameSession.open(act) != null) return go()
        afterGameClosed(act) {
            GameWarmup.start(act)
            CalamansiNativeSaveSync.beforeLaunch(act) {
                // a precompile still running holds the game's shader cache
                ShaderPrecompile.stopThen { go(WirelessRoom.lend()) }
            }
        }
    }

    /** Runs [then] once a game that is closing has written its saves and its process is gone; at once when none is. */
    fun afterGameClosed(act: Activity, then: () -> Unit) {
        if (!GameSession.playing(act)) return then()
        Thread({
            val until = SystemClock.elapsedRealtime() + 20_000 // GameActivity ends a game that hangs after 15 s
            while (GameSession.playing(act) && SystemClock.elapsedRealtime() < until) Thread.sleep(100)
            Thread.sleep(200) // Android notices the end of the process a moment after its lock is free
            act.runOnUiThread {
                if (act.isFinishing || act.isDestroyed) return@runOnUiThread
                if (GameSession.playing(act)) Toasts.makeText(act, "The last game is still closing. Try again in a moment.", 1).show()
                else then()
            }
        }, "wait for game").start()
    }
}
