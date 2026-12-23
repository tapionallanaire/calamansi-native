package org.calamansi.native3ds.game

import android.app.Activity
import androidx.activity.ComponentActivity
import org.calamansi.native3ds.AwakeningExtras
import org.calamansi.native3ds.BuildJob
import org.calamansi.native3ds.FrontendFiles
import org.calamansi.native3ds.GameFiles
import org.calamansi.native3ds.GameSession
import org.calamansi.native3ds.NativeBridge
import org.calamansi.native3ds.PlayerOptions
import org.calamansi.native3ds.ShaderPrecompile
import org.calamansi.native3ds.Sizes
import org.calamansi.native3ds.WirelessDialog
import org.calamansi.native3ds.appPrefs
import org.calamansi.native3ds.content.ContentSheet
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.home.GameStart
import org.calamansi.native3ds.home.Library
import org.calamansi.native3ds.home.LibraryBridge
import org.calamansi.native3ds.home.Picks
import org.calamansi.native3ds.movies.HdMovies
import org.calamansi.native3ds.movies.HdMoviesSheet
import org.calamansi.native3ds.saves.SaveSheet
import org.calamansi.native3ds.settings.Way
import org.calamansi.native3ds.textures.TexturePackSheet
import org.calamansi.native3ds.ui.RowAction
import org.calamansi.native3ds.ui.RunningGame
import org.calamansi.native3ds.ui.Seams
import java.io.File

/** What the rows of the table do that are about one game. */
internal object GameActions {
    /** What the page read of each game last, so that it shows at once the next time. */
    private val holds = HashMap<String, GameHolds>()

    fun holds(tid: String): GameHolds? = holds[tid]
    fun holds(tid: String, now: GameHolds) { holds[tid] = now }

    /** A row about a game that is on the start screen and not in play. */
    private fun forGame(
        says: (Activity, String) -> String? = { _, _ -> null },
        fits: (Activity, String) -> Boolean = { _, _ -> true },
        run: (ComponentActivity, String, () -> Unit) -> Unit,
    ) = RowAction(
        { act, tid -> tid?.let { says(act, it) } },
        { act, tid -> act is ComponentActivity && act !is RunningGame && tid != null && fits(act, tid) },
    ) { act, tid, changed -> if (act is ComponentActivity && tid != null) run(act, tid, changed) }

    private fun building(tid: String) = BuildJob.current?.let { it.tid == tid && !it.failed } == true

    private fun content(part: ContentSheet.Part, says: (GameHolds) -> String?) = forGame({ _, tid -> holds(tid)?.let(says) }) { act, tid, changed ->
        ContentSheet.show(
            act, GameFacts.content(act, GameFacts.of(act, tid)), { building(tid) }, { Picks.path(act, it)?.path },
            { picked -> Picks.file(act) { picked(it) } },
            { Seams.home.rescan(act); changed() },
            part,
        )
    }

    val all: Map<String, RowAction> = mapOf(
        "dump" to forGame({ act, tid -> File(GameFacts.dump(act, tid)).name.ifEmpty { "Not found" } }) { act, tid, changed -> DumpSheet.show(act, tid, changed) },
        "content" to content(ContentSheet.Part.CONTENT) { held ->
            listOfNotNull(held.update?.let { "Update $it" }, held.dlc.takeIf { it > 0 }?.let { "$it DLC" }).joinToString(", ").ifEmpty { null }
        },
        "mods" to content(ContentSheet.Part.MODS, ::mods),
        "your_mods" to content(ContentSheet.Part.MODS, ::mods),
        "texture_packs" to forGame({ _, tid -> holds(tid)?.textures }) { act, tid, changed ->
            val name = GameFacts.name(act, tid)
            val done = { Seams.home.rescan(act); changed() }
            TexturePackSheet.show(act, tid, name, onImportLocalRequested = { merge ->
                Picks.file(act, "application/zip", "application/x-7z-compressed", "application/octet-stream", "*/*") { uri ->
                    TexturePackSheet.installUriWithProgress(act, uri, Picks.path(act, uri)?.path, tid, merge, onChanged = done)
                }
            }, onChanged = done)
        },
        "movies" to forGame(HdMoviesSheet::badge, { _, tid -> HdMovies.supports(tid) }) { act, tid, changed -> movies(act, tid, changed) },
        "extras" to forGame({ act, tid -> AwakeningExtras.says(GameKey.dataDir(act, tid), tid) }, { _, tid -> AwakeningExtras.has(tid) }) { act, tid, changed ->
            AwakeningExtras.show(act, tid, GameFacts.dump(act, tid), GameFacts.buildDir(act, tid), GameKey.dataDir(act, tid), changed)
        },
        "enhancements" to forGame(
            { act, tid ->
                when (val names = appPrefs(act).getString(PlayerOptions.enhancementsKey(tid), null)) {
                    null -> "Tested choice"
                    "" -> "All off"
                    else -> names.lines().size.let { if (it == 1) names else "$it on" }
                }
            },
            { act, tid -> GameFacts.dump(act, tid).isNotEmpty() },
        ) { act, tid, changed -> EnhancementsSheet.show(act, tid, changed) },
        "cheats" to RowAction(fits = { _, tid -> tid != null }) { act, tid, _ -> if (tid != null) CheatSheet.show(act, tid) },
        "export_saves" to forGame { act, tid, _ -> SaveSheet.of(act).export(tid, GameFacts.name(act, tid)) },
        "import_save" to forGame { act, tid, _ -> SaveSheet.of(act).bringIn(tid, GameFacts.name(act, tid)) },
        "precompile" to forGame(fits = GameFacts::built) { act, tid, _ -> ShaderPrecompile.show(act, ShaderPrecompile.game(act, tid, GameFacts.name(act, tid))) },
        "clear_shaders" to forGame(
            { act, tid ->
                val native = GameFacts.buildDir(act, tid).listFiles { file -> file.name.startsWith("vk_pipeline_cache.") }.orEmpty().sumOf { it.length() }
                Sizes.text(native + LibraryBridge.shaderCache(act, tid))
            },
            { act, tid -> GameFacts.built(act, tid) || LibraryBridge.shaderCache(act, tid) > 0 },
        ) { act, tid, changed -> clearShaders(act, tid, changed) },
        "build" to forGame(
            { act, tid -> GameFacts.of(act, tid).let { if (building(tid)) "Building now" else if (it.outdated.isNotEmpty()) "Out of date" else if (it.built) "Built" else null } },
            { _, tid -> !building(tid) },
        ) { act, tid, changed -> build(act, tid, changed) },
        "remove_build" to forGame(fits = { act, tid -> !building(tid) && GameFacts.buildDir(act, tid).isDirectory }) { act, tid, changed -> askRemoveBuild(act, tid, changed) },
        "home_screen" to forGame(fits = { act, tid -> GameFacts.built(act, tid) || Seams.emulation.routeFor(tid).way == Way.EMULATION }) { act, tid, _ ->
            toast(act, FrontendFiles.pin(act, tid, GameFacts.name(act, tid)))
        },
        "rooms" to RowAction { act, _, _ -> localPlay(act) },
        // starts a program, so not while a game runs
        "download_play" to RowAction(fits = { act, _ -> act !is RunningGame }) { act, _, _ -> localPlay(act) },
    )

    private fun localPlay(act: Activity) {
        if (act is RunningGame) return WirelessDialog(act, emptyList(), onStart = null).show()
        val folders = Library.games.filter { it.hasDump }.mapNotNull { File(it.dumpPath).parentFile }.distinct()
        WirelessDialog(
            act, folders,
            onStart = { tid, name, dir -> GameStart.play(act, tid, name, dir) },
            onPrepare = { tid, name, path -> GameStart.build(act, tid, name, path) },
        ).show()
    }

    private fun mods(held: GameHolds) = if (held.mods == 0) null else "${held.modsOn} of ${held.mods} on"

    private fun movies(act: ComponentActivity, tid: String, changed: () -> Unit) {
        val dump = GameFacts.dump(act, tid)
        HdMoviesSheet.show(act, tid, GameFacts.name(act, tid), dump.isNotEmpty()) {
            Picks.file(act, "video/*", "application/octet-stream") { video ->
                if (!HdMovies.start(act, tid, dump, video) { if (!act.isDestroyed) changed() }) toast(act, "Another import of HD movies is running.")
                movies(act, tid, changed)
            }
        }
    }

    private fun build(act: Activity, tid: String, changed: () -> Unit) {
        val facts = GameFacts.of(act, tid)
        val start = { Seams.home.build(act, tid); changed() }
        when {
            facts.dump.isEmpty() -> DumpSheet.show(act, tid, changed)
            facts.built && facts.outdated.isEmpty() ->
                confirm(act, "Build it again?", "The build of ${facts.name} is up to date. A new one helps only when something is wrong with it.", "Build again", start)
            else -> start()
        }
    }

    fun stopBuild(act: Activity) {
        confirm(act, "Stop the build?", "What is done so far is lost, and so are the other games' turns until you start them again.", "Stop") {
            GameStart.stop(act)
        }
    }

    private fun askRemoveBuild(act: Activity, tid: String, changed: () -> Unit) {
        val name = GameFacts.name(act, tid)
        confirm(act, "Remove the build of $name?", "Its saves, textures and your game file stay. To play it natively again, build it again.", "Remove") {
            if (BuildJob.current?.failed == false || GameSession.playing(act)) return@confirm toast(act, "Close the game and let the build finish first.")
            working(act, "Removing the build", stops = false, { GameFiles(act.filesDir, act.cacheDir).removeBuild(tid) }) {
                toast(act, "Removed the build of $name.")
                Seams.home.rescan(act)
                changed()
            }
        }
    }

    fun clearShaders(act: Activity, tid: String, changed: () -> Unit) {
        if (GameSession.playing(act)) return toast(act, "Close the game first.")
        // shaders still being made would be written again
        ShaderPrecompile.stopThen {
            val native = !GameFacts.built(act, tid) || NativeBridge.nativeClearShaderCache(GameFacts.buildDir(act, tid).absolutePath) >= 0
            val cleared = LibraryBridge.shaderCache(act, tid, delete = true) == 0L && native
            toast(act, if (cleared) "The shader cache is cleared." else "The shader cache could not be removed.")
            changed()
        }
    }
}
