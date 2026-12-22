package org.calamansi.native3ds.ui

import android.app.Activity
import android.content.Context
import android.content.Intent
import androidx.activity.ComponentActivity
import org.calamansi.native3ds.BottomDisplayHelper
import org.calamansi.native3ds.Controls
import org.calamansi.native3ds.FrameGeneration
import org.calamansi.native3ds.LogExport
import org.calamansi.native3ds.PlayerOptions
import org.calamansi.native3ds.appPrefs
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.home.Home
import org.calamansi.native3ds.game.GamePage
import org.calamansi.native3ds.ingame.InGame
import org.calamansi.native3ds.settings.Row
import org.calamansi.native3ds.settings.SettingsPart
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.SettingsTable
import org.calamansi.native3ds.settings.Way

/**
 * Where the seven parts of the interface meet. Each part has one line in [Seams] and one interface here. A part that is
 * not built yet is stood in for by today's screens. To plug a part in:
 *
 * 1. write its interface in a file of the part's own, as an object;
 * 2. put that object on the part's line in [Seams], in place of the stand-in;
 * 3. name in [Part.ready] the rows of the table that wait for the part (`Use.Needs`) and now do something: they show;
 * 4. give in [Part.actions] what the part's page, file and button rows do: they go before today's.
 *
 * The others call the interface and never a class of the part. All calls are on the main thread unless said otherwise.
 */
interface Part {
    /** Ids of rows marked `Use.Needs(<this part>)` that work now. */
    val ready: Set<String> get() = emptySet()

    /** By [Row.id], what the rows with `Control.Opens` do. */
    val actions: Map<String, RowAction> get() = emptyMap()
}

/** What a page, file or button row does. */
class RowAction(
    /** What the row says it has now ("Turnip 26.1", "3 of 5 on"), null for nothing. Quick: the page is drawn with it. */
    val says: (act: Activity, tid: String?) -> String? = { _, _ -> null },
    /** Whether it can be done from this screen for this game. The row is hidden where it can't. */
    val fits: (act: Activity, tid: String?) -> Boolean = { _, _ -> true },
    /** Does it. [changed] is called when the row has something else to say. A row's `asks` was asked before. */
    val run: (act: Activity, tid: String?, changed: () -> Unit) -> Unit,
)

// ---- part 2: the pages of Settings and the bottom screen -----------------------------------------------------------

interface SettingsPages : Part {
    /** Settings, at a section ([SettingsTable.SECTIONS] or "About") and with the focus on a row, when they are given. */
    fun open(act: Activity, section: String? = null, row: String? = null)

    fun openDriver(act: Activity)

    fun openAbout(act: Activity)

    /**
     * A row has the focus: the bottom screen explains it, when the device has one. [tid] and [docked] say which value the
     * page shows; Off and On there go through [SettingsStore] and then [changed]. Null when no row has it any more.
     */
    fun explain(act: Activity, row: Row?, tid: String?, docked: Boolean, changed: () -> Unit)
}

// ---- part 3: Home and Setup ----------------------------------------------------------------------------------------

/** The start screen's list of games and what is done with one. */
interface HomePages : Part {
    /** Starts a built game, with the settings [SettingsStore] has for it; one without a build leads to its game page. */
    fun play(act: Activity, tid: String)

    fun build(act: Activity, tid: String)

    /** Looks for games again and draws the list anew. */
    fun rescan(act: Activity)

    /** Setup, from its first step. */
    fun openSetup(act: Activity)
}

// ---- part 4: the game page -----------------------------------------------------------------------------------------

interface GamePages : Part {
    /** A game's page, at an area ([SettingsTable.AREAS]) when one is given. */
    fun open(act: Activity, tid: String, area: String? = null)
}

// ---- part 5: in a game ---------------------------------------------------------------------------------------------

/** The game's activity, as the parts that don't own it see it. */
interface RunningGame {
    fun titleId(): String

    /**
     * Uses what [SettingsStore] now has: for [row], or for everything with null. Every change made while a game runs ends
     * here, from any menu, and so does a TV that came or went.
     */
    fun settingChanged(row: Row?)

    fun openPanel()
    fun togglePause()
    fun restartGame()
    fun stopGame()
    fun centreMotion()
    fun editTouchButtons()
}

interface InGameMenus : Part {
    fun openGameMenu(game: Activity)

    /** The quick menu, at a tab ([SettingsTable.TABS]) when one is given. */
    fun openQuickMenu(game: Activity, tab: String? = null)

    /** The page that gives buttons their jobs: for all games with a null [tid]. Null while there is only the one in the game's own menu. */
    val openButtonMap: ((act: Activity, tid: String?) -> Unit)?

    /** How long the game was played on this device in milliseconds, null while nobody counts. */
    fun playTime(context: Context, tid: String): Long?
}

// ---- part 6: screens and Docked ------------------------------------------------------------------------------------

/**
 * The displays a game is on. In the game's process; the activity attaches it when it is made and detaches it when it
 * goes. After a display came or went it calls [RunningGame.settingChanged] with null if [docked] answers otherwise.
 */
interface GameDisplays : Part {
    fun attach(game: Activity)

    /** Whether the game is on a TV or monitor. Only the display's say: `SettingsStore.docked` also asks Console mode. */
    fun docked(): Boolean

    fun detach()
}

// ---- part 7: emulation ---------------------------------------------------------------------------------------------

/** How a game will run, and the reason as the game page says it, in one line. */
class Route(val way: Way, val why: String)

interface RouteChooser {
    /** Quick enough for a list of games: it is asked for each tile. */
    fun routeFor(tid: String): Route
}

interface EmulationPart : Part, RouteChooser {
    /**
     * The settings the backend reads, by the names in [Row.emulation]. Empty while it can't start a game: no row that
     * only emulation has is shown then. Asked for each row, so keep the answer.
     */
    fun features(): Set<String>
}

// ---- who is who ----------------------------------------------------------------------------------------------------

object Seams {
    // Part 2
    val settings: SettingsPages = SettingsPart

    // Part 3
    val home: HomePages = Home

    // Part 4
    val game: GamePages = GamePage

    // Part 5
    val inGame: InGameMenus = InGame

    // Part 6
    val displays: GameDisplays = Today.Displays

    // Part 7
    val emulation: EmulationPart = Today.Emulation

    private val parts: List<Part> get() = listOf(settings, home, game, inGame, displays, emulation)

    /** Whether the part a row waits for says that it works. */
    fun ready(id: String): Boolean = parts.any { id in it.ready }

    /** What a page, file or button row does, null while nothing does it. */
    fun action(id: String): RowAction? = parts.firstNotNullOfOrNull { it.actions[id] } ?: Today.actions[id]
}

/**
 * Today's start screen, for the stand-ins: what needs its file pickers and its list of games. Part 3 takes this away
 * once the rows' actions no longer lead to the old sheets.
 */
interface Launcher {
    fun rescan()
    fun play(tid: String)
    fun build(tid: String)
    fun showGame(tid: String)
    fun showConsole()
    fun showGameOptions(tid: String)
    fun showCheats(tid: String)
    fun pickDump(tid: String)
    fun pickDriver()
    fun showSaveSync()
    fun showStorage()
    fun showWireless()
    fun showCredits()
    fun writeFrontendFiles()
    fun showContent(tid: String)
    fun showTextures(tid: String)
    fun showMovies(tid: String)
    fun hasMovies(tid: String): Boolean
    fun showSaves(tid: String)
    fun precompile(tid: String)
    fun clearShaders(tid: String)
    fun removeBuild(tid: String)
    fun isBuilt(tid: String): Boolean
    fun pin(tid: String)
}

/** The stand-ins: today's screens behind the interfaces above. */
internal object Today {
    object Settings : SettingsPages {
        override fun open(act: Activity, section: String?, row: String?) = launcher(act) { showConsole() }
        override fun openDriver(act: Activity) = launcher(act) { pickDriver() }
        override fun openAbout(act: Activity) = launcher(act) { showCredits() }
        override fun explain(act: Activity, row: Row?, tid: String?, docked: Boolean, changed: () -> Unit) {}
    }

    object Home : HomePages {
        override fun play(act: Activity, tid: String) = launcher(act) { play(tid) }
        override fun build(act: Activity, tid: String) = launcher(act) { build(tid) }
        override fun rescan(act: Activity) = launcher(act) { rescan() }
        override fun openSetup(act: Activity) {}
    }

    object Game : GamePages {
        override fun open(act: Activity, tid: String, area: String?) = launcher(act) { showGame(tid) }
    }

    object InGame : InGameMenus {
        override fun openGameMenu(game: Activity) { (game as? RunningGame)?.openPanel() }
        override fun openQuickMenu(game: Activity, tab: String?) = openGameMenu(game)
        override val openButtonMap: ((Activity, String?) -> Unit)? = null
        override fun playTime(context: Context, tid: String): Long? = null
    }

    object Displays : GameDisplays {
        override fun attach(game: Activity) {}
        override fun docked() = false
        override fun detach() {}
    }

    object Emulation : EmulationPart {
        override fun routeFor(tid: String) = Route(Way.NATIVE, "Runs natively.")
        override fun features(): Set<String> = emptySet()
    }

    private inline fun launcher(act: Activity, run: Launcher.() -> Unit) { (act as? Launcher)?.run() }

    private fun forLauncher(says: (Activity, String?) -> String? = { _, _ -> null }, run: Launcher.() -> Unit) =
        RowAction(says, { act, _ -> act is Launcher }) { act, _, _ -> launcher(act, run) }

    private fun forTitle(fits: Launcher.(String) -> Boolean = { true }, run: Launcher.(String) -> Unit) =
        RowAction(fits = { act, tid -> act is Launcher && tid != null && act.fits(tid) }) { act, tid, _ -> if (tid != null) launcher(act) { run(tid) } }

    private fun inGame(run: RunningGame.() -> Unit) = RowAction(fits = { act, _ -> act is RunningGame }) { act, _, _ -> (act as? RunningGame)?.run() }

    private fun anywhere(run: (Activity) -> Unit) = RowAction { act, _, _ -> run(act) }

    /** Fire Emblem Awakening, the one game with extras of its own (AwakeningExtras). */
    private const val AWAKENING = "00040000000A0500"

    /** What a row of the table opens today, and what part 1 does itself. */
    val actions: Map<String, RowAction> = mapOf(
        "rescan" to forLauncher { rescan() },
        "dump" to forTitle { pickDump(it) },
        "frontend_files" to forLauncher { writeFrontendFiles() },
        "storage" to forLauncher { showStorage() },
        "mii_files" to forLauncher { showConsole() },
        "mii" to forLauncher { showConsole() },
        "settings_file" to forLauncher { showConsole() },
        "driver" to forLauncher({ act, _ ->
            appPrefs(act).getString("custom_driver_path", "").orEmpty().substringAfterLast('/').ifEmpty { "The device's own" }
        }) { pickDriver() },
        "save_sync" to forLauncher { showSaveSync() },
        "rooms" to forLauncher { showWireless() },
        "download_play" to forLauncher { showWireless() },
        "content" to forTitle { showContent(it) },
        "mods" to forTitle { showContent(it) },
        "your_mods" to forTitle { showContent(it) },
        "texture_packs" to forTitle { showTextures(it) },
        "movies" to forTitle({ hasMovies(it) }) { showMovies(it) },
        "extras" to forTitle({ GameKey.programId(it) == AWAKENING }) { showGame(it) },
        "enhancements" to forTitle { showGameOptions(it) },
        "cheats" to RowAction(fits = { act, tid -> act is RunningGame || act is Launcher && tid != null }) { act, tid, _ ->
            if (act is RunningGame) act.openPanel() else if (tid != null) launcher(act) { showCheats(tid) }
        },
        "export_saves" to forTitle { showSaves(it) },
        "import_save" to forTitle { showSaves(it) },
        "precompile" to forTitle({ isBuilt(it) }) { precompile(it) },
        "clear_shaders" to forTitle({ isBuilt(it) }) { clearShaders(it) },
        "build" to forTitle { build(it) },
        "remove_build" to forTitle({ isBuilt(it) }) { removeBuild(it) },
        "home_screen" to forTitle({ isBuilt(it) }) { pin(it) },
        "screens_off" to anywhere { BottomDisplayHelper.ScreensOffOverlay.show(it) },
        "save_log" to anywhere { LogExport.saveInBackground(it, null) },
        "theme" to RowAction({ act, _ -> Themes.name(Themes.current(act)) }) { act, _, _ -> act.startActivity(Intent(act, ThemePage::class.java)) },
        "console_number" to RowAction { act, _, changed ->
            PlayerOptions.renumber(appPrefs(act))
            Toasts.makeText(act, "This console has a new number.", 1).show()
            changed()
        },
        "swap_faces" to RowAction { act, tid, changed -> Controls.swapFaceButtons(appPrefs(act), tid.orEmpty()); changed() },
        "reset_controls" to RowAction { act, tid, changed -> Controls.reset(appPrefs(act), tid.orEmpty()); changed() },
        "button_map" to RowAction(fits = { act, _ -> act is RunningGame || Seams.inGame.openButtonMap != null }) { act, tid, _ ->
            Seams.inGame.openButtonMap?.invoke(act, tid) ?: (act as? RunningGame)?.openPanel()
        },
        "shortcuts" to inGame { openPanel() },
        "touch_layout" to inGame { editTouchButtons() },
        "centre_motion" to inGame { centreMotion() },
        "fg_files" to RowAction(fits = { act, _ -> act is ComponentActivity }) { act, _, changed ->
            FrameGeneration.pick(act as ComponentActivity, changed)
        },
        "pause" to inGame { togglePause() },
        "quick_state" to inGame { openPanel() },
        "moments" to inGame { openPanel() },
        "record" to inGame { openPanel() },
        "restart" to inGame { restartGame() },
        "stop" to inGame { stopGame() },
    )
}
