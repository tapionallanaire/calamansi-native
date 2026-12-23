package org.calamansi.native3ds.ingame

import android.app.Activity
import android.app.Dialog
import android.content.Context
import android.content.DialogInterface
import android.view.KeyEvent
import androidx.activity.ComponentActivity
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import org.calamansi.native3ds.Controls
import org.calamansi.native3ds.DeviceStatus
import org.calamansi.native3ds.KeyPresses
import org.calamansi.native3ds.TouchEditor
import org.calamansi.native3ds.appPrefs
import org.calamansi.native3ds.emulation.EmulatedGame
import org.calamansi.native3ds.settings.Way
import org.calamansi.native3ds.ui.InGameMenus
import org.calamansi.native3ds.ui.RowAction
import org.calamansi.native3ds.ui.RunningGame
import org.json.JSONObject

/** What the menus need of the screen a game runs on, native or in emulation. All on the main thread. */
interface GameHost : RunningGame {
    val titleName: String
    val way: Way
    val menus: Menus
    val device: DeviceStatus

    /** The folder with the game's saves, states and cheats. */
    val saveRoot: String

    /** The runtime's numbers (`nativeGetStatsJson`), null while the game is starting. */
    fun stats(): JSONObject?
    fun paused(): Boolean

    /** How long the game ran since it was opened, in milliseconds, without its pauses. */
    fun sessionTime(): Long

    /** Whether the 3DS bottom screen has a display of its own. */
    fun twoDisplays(): Boolean

    /** 1 while fast forward is off. */
    fun fastForward(): Int
    fun stepFastForward()

    fun quickSave()
    fun quickLoad()
    fun openMoments()
    fun openRecording()

    /** What [openRecording]'s row says, null for nothing. */
    fun recordingState(): String?

    /** Ends the game; the player was asked. */
    fun leaveGame()

    /** A menu opened: the game sees no button until it closed. */
    fun releaseInputs()
}

/** The layout after [now], of those the display [offers] and the player [picked]. Null when there is no other. */
fun nextLayout(offers: List<Any>, picked: Set<*>, now: Any): Any? {
    val round = offers.filter { it in picked }
    return round.getOrNull((round.indexOf(now) + 1) % maxOf(round.size, 1))?.takeIf { it != now }
}

/** Part 5 for the others (ui/Seams.kt). */
object InGame : InGameMenus {
    override val ready = setOf("hud_items", "hud_place", "hud_back", "combo_buttons", "layout_cycle")

    override val actions = mapOf(
        "button_map" to RowAction { act, tid, changed -> ButtonMap(act, tid.orEmpty(), changed).buttons() },
        "shortcuts" to RowAction { act, tid, changed -> ButtonMap(act, tid.orEmpty(), changed).shortcuts() },
        "combo_buttons" to RowAction({ act, tid -> ButtonMap.comboName(act, tid.orEmpty()) }) { act, tid, changed ->
            ButtonMap(act, tid.orEmpty(), changed).combo()
        },
        "touch_layout" to RowAction { act, _, _ -> if (act is RunningGame) act.editTouchButtons() else editTouchButtons(act) },
        "quick_state" to inGame { openMoments() },
        "moments" to inGame { openMoments() },
        "amiibo" to RowAction(fits = { act, _ -> act is GameHost && act is ComponentActivity }) { act, _, _ -> EmulatedGame.pickAmiibo(act as ComponentActivity) },
        "record" to RowAction({ act, _ -> (act as? GameHost)?.recordingState() }, { act, _ -> act is GameHost }) { act, _, _ -> (act as? GameHost)?.openRecording() },
    )

    override fun openGameMenu(game: Activity) { (game as? GameHost)?.menus?.openGameMenu() }
    override fun openQuickMenu(game: Activity, tab: String?) { (game as? GameHost)?.menus?.openQuickMenu(tab) }
    override fun playTime(context: Context, tid: String): Long? = PlayTime.of(PlayTime.dir(context), tid)

    private fun inGame(run: GameHost.() -> Unit) = RowAction(fits = { act, _ -> act is GameHost }) { act, _, _ -> (act as? GameHost)?.run() }

    /** The touch buttons' editor from Settings, over the whole display. */
    private fun editTouchButtons(act: Activity) {
        val dialog = Dialog(act, android.R.style.Theme_Black_NoTitleBar_Fullscreen)
        dialog.setContentView(TouchEditor(act, dialog::dismiss))
        dialog.window?.let {
            // without the bars, as in a game, or the lowest buttons stand under them
            WindowCompat.setDecorFitsSystemWindows(it, false)
            WindowCompat.getInsetsController(it, it.decorView).run {
                systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
                hide(WindowInsetsCompat.Type.systemBars())
            }
        }
        dialog.setOnKeyListener { _, code, _ -> KeyEvent.isGamepadButton(code) && code != KeyEvent.KEYCODE_BUTTON_A && code != KeyEvent.KEYCODE_BUTTON_B }
        dialog.show()
    }
}

/** The controller in the menus and dialogs over a game, where the buttons the game knows as A and B confirm and go back. */
object MenuKeys {
    /**
     * The key a press stands for: D-pad centre for the 3DS's A, Back for its B, button X for its X. Without a key for A
     * or B the ones named so do it. Null for a button the menus have no use for.
     */
    fun of(map: Map<Int, Int>, code: Int): Int? {
        if (!isPadButton(code) || code == KeyEvent.KEYCODE_BUTTON_L1 || code == KeyEvent.KEYCODE_BUTTON_R1) return code
        return when (map[code]) {
            0 -> KeyEvent.KEYCODE_DPAD_CENTER
            1 -> KeyEvent.KEYCODE_BACK
            10 -> KeyEvent.KEYCODE_BUTTON_X
            else -> when {
                code == KeyEvent.KEYCODE_BUTTON_A && Controls.keyFor(map, 0) == null -> KeyEvent.KEYCODE_DPAD_CENTER
                code == KeyEvent.KEYCODE_BUTTON_B && Controls.keyFor(map, 1) == null -> KeyEvent.KEYCODE_BACK
                else -> null
            }
        }
    }

    private fun isPadButton(code: Int) =
        code in KeyEvent.KEYCODE_BUTTON_A..KeyEvent.KEYCODE_BUTTON_MODE || code in KeyEvent.KEYCODE_BUTTON_1..KeyEvent.KEYCODE_BUTTON_16

    /**
     * For a dialog of an activity. Over a game the keys are those of [of]; elsewhere they stay Android's. A press made
     * before the dialog came up does nothing in it. [onX] is what the button X does.
     */
    fun forDialog(act: Activity, onX: (() -> Unit)? = null): DialogInterface.OnKeyListener {
        val game = act as? GameHost
        val map = if (game != null) Controls.load(appPrefs(act), game.titleId()) else emptyMap()
        val presses = KeyPresses()
        var passing = false
        return DialogInterface.OnKeyListener { dialog, code, event ->
            if (passing) return@OnKeyListener false
            val key = if (game != null) of(map, code) else code
            when {
                !presses.accepts(event.action, code, event.repeatCount) -> true
                key == null -> true
                key == KeyEvent.KEYCODE_BUTTON_X && onX != null -> {
                    if (event.action == KeyEvent.ACTION_DOWN && event.repeatCount == 0) onX()
                    true
                }
                key == code -> false
                key == KeyEvent.KEYCODE_BACK -> {
                    if (event.action == KeyEvent.ACTION_UP) @Suppress("DEPRECATION") (dialog as Dialog).onBackPressed()
                    true
                }
                else -> {
                    passing = true
                    (dialog as Dialog).dispatchKeyEvent(KeyEvent(event.downTime, event.eventTime, event.action, key, event.repeatCount))
                    passing = false
                    true
                }
            }
        }
    }
}
