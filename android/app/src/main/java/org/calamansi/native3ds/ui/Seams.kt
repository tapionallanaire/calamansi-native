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
import org.calamansi.native3ds.emulation.Emulation
import org.calamansi.native3ds.game.GamePage
import org.calamansi.native3ds.home.Home
import org.calamansi.native3ds.ingame.InGame
import org.calamansi.native3ds.screens.GameScreens
import org.calamansi.native3ds.settings.Row
import org.calamansi.native3ds.settings.SettingsPart
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.SettingsTable
import org.calamansi.native3ds.settings.Way

/**
 * Where the seven parts of the interface meet. Each part is an object with one line in [Seams] and one interface here.
 * It names in [Part.ready] the rows of the table that wait for it (`Use.Needs`) and now do something, which then show, and
 * gives in [Part.actions] what its page, file and button rows do.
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
    val displays: GameDisplays = GameScreens

    // Part 7
    val emulation: EmulationPart = Emulation

    private val parts: List<Part> get() = listOf(settings, home, game, inGame, displays, emulation)

    /** Whether the part a row waits for says that it works. */
    fun ready(id: String): Boolean = parts.any { id in it.ready }

    /** What a page, file or button row does, null while nothing does it. */
    fun action(id: String): RowAction? = parts.firstNotNullOfOrNull { it.actions[id] } ?: small[id]

    private fun inGame(run: RunningGame.() -> Unit) = RowAction(fits = { act, _ -> act is RunningGame }) { act, _, _ -> (act as? RunningGame)?.run() }

    /** The rows that need no page of a part. */
    private val small: Map<String, RowAction> = mapOf(
        "screens_off" to RowAction { act, _, _ -> BottomDisplayHelper.ScreensOffOverlay.show(act) },
        "save_log" to RowAction { act, _, _ -> LogExport.saveInBackground(act, null) },
        "theme" to RowAction({ act, _ -> Themes.name(Themes.current(act)) }) { act, _, _ -> act.startActivity(Intent(act, ThemePage::class.java)) },
        "console_number" to RowAction { act, _, changed ->
            PlayerOptions.renumber(appPrefs(act))
            Toasts.makeText(act, "This console has a new number.", 1).show()
            changed()
        },
        "swap_faces" to RowAction { act, tid, changed -> Controls.swapFaceButtons(appPrefs(act), tid.orEmpty()); changed(); Toasts.makeText(act, "The buttons are swapped.", 0).show() },
        "reset_controls" to RowAction { act, tid, changed -> Controls.reset(appPrefs(act), tid.orEmpty()); changed() },
        "fg_files" to RowAction({ act, _ -> if (FrameGeneration.ready(act)) "Added" else "Not added" }, { act, _ -> act is ComponentActivity }) { act, _, changed ->
            FrameGeneration.pick(act, changed)
        },
        "centre_motion" to inGame { centreMotion() },
        "pause" to inGame { togglePause() },
        "restart" to inGame { restartGame() },
        "stop" to inGame { stopGame() },
    )
}
