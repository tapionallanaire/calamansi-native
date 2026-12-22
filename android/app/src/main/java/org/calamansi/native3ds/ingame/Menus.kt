// The two menus and their measures are those of Peanuts Native (GPL-3.0-or-later), app/src/main/java/dev/peanuts/app/InGamePanel.java and app/src/main/java/dev/peanuts/ingame at 1cce6793b, written anew. See THIRD_PARTY_LICENSES.txt
package org.calamansi.native3ds.ingame

import android.annotation.SuppressLint
import android.app.Activity
import android.os.Handler
import android.os.Looper
import android.view.Gravity
import android.view.InputDevice
import android.view.KeyEvent
import android.view.View
import android.view.WindowInsets
import android.widget.FrameLayout
import android.widget.LinearLayout
import org.calamansi.native3ds.AppAction
import org.calamansi.native3ds.Controls
import org.calamansi.native3ds.R
import org.calamansi.native3ds.appPrefs
import org.calamansi.native3ds.settings.Applies
import org.calamansi.native3ds.settings.Row
import org.calamansi.native3ds.ui.Motion
import org.calamansi.native3ds.ui.PadFocus
import org.calamansi.native3ds.ui.Ui

/**
 * The game menu and the quick menu over a running game, one at a time. The game's screen lays this over everything and
 * hands it each key first ([key]).
 */
@SuppressLint("ViewConstructor")
class Menus(private val act: Activity, private val host: GameHost) : FrameLayout(act) {
    private var gameMenu: GameMenu? = null
    private var quickMenu: QuickMenu? = null

    /** The last input was a button and not a finger: a menu that opens now shows where the focus is. */
    var byPad = false

    /** The quick menu was opened from the game menu: a step back leads there. */
    private var fromGameMenu = false
    private val handler = Handler(Looper.getMainLooper())

    /** Pressed, it opens the game menu; held, the quick menu. */
    val button = MenuButton(
        later = { run -> handler.postDelayed(run, this, MenuButton.HOLD_MS) },
        never = { handler.removeCallbacksAndMessages(this) },
        tap = { openGameMenu() },
        hold = { openQuickMenu() },
    )

    /** Settings changed that wait for the next start. */
    var waiting = false
        private set

    private val shown: Drawer? get() = listOfNotNull(gameMenu, quickMenu).firstOrNull { it.isOpen }
    val isOpen: Boolean get() = shown != null

    init {
        PadFocus.watch(act.window)
    }

    fun openGameMenu() {
        host.releaseInputs()
        quickMenu?.close()
        val menu = gameMenu ?: GameMenu(act, host, this).also { gameMenu = it; addView(it) }
        menu.open(byPad)
    }

    fun openQuickMenu(tab: String? = null, fromGameMenu: Boolean = false) {
        host.releaseInputs()
        this.fromGameMenu = fromGameMenu
        gameMenu?.close()
        val menu = quickMenu ?: QuickMenu(act, host, this).also { quickMenu = it; addView(it) }
        menu.open(byPad)
        if (tab != null) menu.show(tab)
    }

    fun close() {
        gameMenu?.close()
        quickMenu?.close()
    }

    /** One step back: from the quick menu to the game menu that led to it, else to the game. */
    fun back() {
        when {
            gameMenu?.isOpen == true && gameMenu?.keepPlaying() == true -> {}
            quickMenu?.isOpen == true && fromGameMenu -> openGameMenu()
            else -> close()
        }
    }

    /** A setting changed in a menu or in a dialog of one. */
    fun changed(row: Row) {
        if (row.applies == Applies.NEXT_START) waiting = true
        shown?.refresh()
    }

    /** What the menus show changed: the pause, a display, the way the device is held. */
    fun refresh() {
        shown?.refresh()
    }

    /** The colours or the size of the words changed: the menus are made anew, and an open one stays open. */
    fun restyle() {
        val game = gameMenu?.isOpen == true
        val quick = quickMenu?.takeIf { it.isOpen }?.tab
        close()
        removeAllViews()
        gameMenu = null
        quickMenu = null
        if (game) openGameMenu() else if (quick != null) openQuickMenu(quick, fromGameMenu)
    }

    /** The game starts again, with every setting. */
    fun restarted() {
        waiting = false
        close()
    }

    /**
     * Takes a key before the game does. True when it was for the menus: all of them while one is open, else Back and
     * Home, which open one.
     */
    fun key(event: KeyEvent): Boolean {
        val code = event.keyCode
        val map = Controls.load(appPrefs(act), host.titleId())
        val down = event.action == KeyEvent.ACTION_DOWN
        val fresh = down && event.repeatCount == 0
        if (fresh) byPad = event.device?.isVirtual == false || event.source and InputDevice.SOURCE_GAMEPAD == InputDevice.SOURCE_GAMEPAD
        if (!isOpen) {
            if (!opens(code, map)) return false
            if (fresh) button.down() else if (event.action == KeyEvent.ACTION_UP) button.up()
            return true
        }
        if (map[code] == AppAction.MENU.target || code == KeyEvent.KEYCODE_BUTTON_MODE && code !in map) {
            if (fresh) close()
            return true
        }
        when (MenuKeys.of(map, code)) {
            KeyEvent.KEYCODE_BACK, KeyEvent.KEYCODE_ESCAPE, KeyEvent.KEYCODE_HOME -> if (fresh) back()
            KeyEvent.KEYCODE_BUTTON_L1 -> if (fresh) quickMenu?.takeIf { it.isOpen }?.step(-1)
            KeyEvent.KEYCODE_BUTTON_R1 -> if (fresh) quickMenu?.takeIf { it.isOpen }?.step(1)
            KeyEvent.KEYCODE_DPAD_CENTER, KeyEvent.KEYCODE_ENTER -> if (fresh) {
                val on = shown?.findFocus()
                if (on != null && !on.isInTouchMode) on.performClick() else shown?.focusFirst()
            }
            KeyEvent.KEYCODE_BUTTON_X, null -> {}
            else -> return act.window.superDispatchKeyEvent(event) // the D-pad moves the focus as in every app
        }
        return true
    }

    /** Android keeps Home for itself on most devices; the controller's own is free unless the player gave it a job. */
    private fun opens(code: Int, map: Map<Int, Int>) = code == KeyEvent.KEYCODE_BACK || code == KeyEvent.KEYCODE_ESCAPE ||
        code == KeyEvent.KEYCODE_HOME || code == KeyEvent.KEYCODE_BUTTON_MODE && code !in map
}

/** One button with two jobs: let go before [HOLD_MS] it is a tap, else a hold, which does not wait for the release. */
class MenuButton(
    private val later: (Runnable) -> Unit,
    private val never: () -> Unit,
    private val tap: () -> Unit,
    private val hold: () -> Unit,
) {
    private var pressed = false

    fun down() {
        if (pressed) return
        pressed = true
        later { if (pressed) { pressed = false; hold() } }
    }

    fun up() {
        if (!pressed) return
        drop()
        tap()
    }

    /** The press counts for nothing: another window took the buttons. */
    fun drop() {
        pressed = false
        never()
    }

    companion object {
        const val HOLD_MS = 500L
    }
}

/** A sheet that slides in from one side over the game, which stays in sight beside it. A touch there closes it. */
@SuppressLint("ViewConstructor")
abstract class Drawer(protected val act: Activity, private val menus: Menus, name: String, private val fromLeft: Boolean) : FrameLayout(act) {
    private val scrim = View(act).apply {
        setBackgroundColor(0x66000000)
        contentDescription = "Back to the game"
        isFocusable = false
        setOnClickListener { menus.close() }
    }
    protected val sheet = LinearLayout(act).apply {
        orientation = LinearLayout.VERTICAL
        setBackgroundColor(Ui.col(act, R.color.pn_bg))
        elevation = Ui.dp(act, 16f).toFloat()
        isClickable = true // a touch beside a row is not one on the scrim
        isFocusable = false
        accessibilityPaneTitle = name // TalkBack says it when the sheet comes
    }
    var isOpen = false
        private set

    init {
        addView(scrim, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT))
        addView(sheet, LayoutParams(0, LayoutParams.MATCH_PARENT, if (fromLeft) Gravity.LEFT else Gravity.RIGHT))
        visibility = GONE
    }

    /** The sheet's width on a display that is [width] pixels wide. */
    protected abstract fun widthOn(width: Int): Int

    protected abstract fun build()

    /** Shows what changed since. */
    abstract fun refresh()

    /** What a controller starts on. */
    protected abstract fun first(): View?

    fun focusFirst() {
        first()?.requestFocusFromTouch()
    }

    open fun open(byPad: Boolean) {
        if (isOpen) return
        isOpen = true
        build()
        visibility = VISIBLE
        bringToFront()
        requestApplyInsets()
        val out = sheetWidth().let { if (fromLeft) -it else it }.toFloat()
        slide(from = if (Motion.on()) out else 0f, to = 0f, fade = 1f, OPEN_MS) {}
        // also where Android would keep the focus of the last time, which may be on Stop
        if (byPad || !isInTouchMode) post { if (isOpen) focusFirst() }
    }

    open fun close() {
        if (!isOpen) return
        isOpen = false
        clearFocus()
        val out = sheetWidth().let { if (fromLeft) -it else it }.toFloat()
        slide(from = sheet.translationX, to = if (Motion.on()) out else 0f, fade = 0f, CLOSE_MS) { if (!isOpen) visibility = GONE }
    }

    /** Reduced motion keeps the fade; without animations both ends are there at once. */
    private fun slide(from: Float, to: Float, fade: Float, ms: Long, done: () -> Unit) {
        val ease = if (fade > 0f) Motion.OUT else Motion.IN
        for (view in listOf(sheet, scrim)) view.animate().cancel()
        sheet.translationX = from
        if (fade > 0f) scrim.alpha = 0f
        sheet.alpha = if (Motion.on() || fade == 0f) 1f else 0f
        if (!Motion.fades()) {
            sheet.translationX = to
            sheet.alpha = 1f
            scrim.alpha = fade
            return done()
        }
        scrim.animate().alpha(fade).setDuration(ms).setInterpolator(ease)
        sheet.animate().translationX(to).alpha(if (Motion.on()) 1f else fade).setDuration(ms).setInterpolator(ease).withEndAction(done)
    }

    private fun sheetWidth() = widthOn(if (menus.width > 0) menus.width else act.resources.displayMetrics.widthPixels)

    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        val width = MeasureSpec.getSize(widthMeasureSpec)
        sheet.layoutParams.width = widthOn(width).coerceAtMost(width) + if (fromLeft) sheet.paddingLeft else sheet.paddingRight
        super.onMeasure(widthMeasureSpec, heightMeasureSpec)
    }

    /** The camera hole on this side and at the top is not for words. */
    override fun onApplyWindowInsets(insets: WindowInsets): WindowInsets {
        val hole = insets.displayCutout
        sheet.setPadding(
            if (fromLeft) hole?.safeInsetLeft ?: 0 else 0, hole?.safeInsetTop ?: 0,
            if (fromLeft) 0 else hole?.safeInsetRight ?: 0, hole?.safeInsetBottom ?: 0,
        )
        return super.onApplyWindowInsets(insets)
    }

    private companion object {
        const val OPEN_MS = 240L
        const val CLOSE_MS = 180L
    }
}
