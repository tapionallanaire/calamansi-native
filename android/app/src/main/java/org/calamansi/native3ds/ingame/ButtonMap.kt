package org.calamansi.native3ds.ingame

import android.app.Activity
import android.app.AlertDialog
import android.content.Context
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import android.view.Window
import android.widget.LinearLayout
import org.calamansi.native3ds.AppAction
import org.calamansi.native3ds.Controls
import org.calamansi.native3ds.PadAxes
import org.calamansi.native3ds.appPrefs
import org.calamansi.native3ds.settings.SettingsTable
import org.calamansi.native3ds.ui.Icons
import org.calamansi.native3ds.ui.PadFocus
import org.calamansi.native3ds.ui.RunningGame
import org.calamansi.native3ds.ui.Sheet
import org.calamansi.native3ds.ui.Ui

/**
 * Which button does what, for the game [tid] or with "" for all games: the 3DS's buttons, the shortcuts, and the buttons
 * that one shortcut presses together. Works in the launcher and over a game. [changed] is told of every change.
 */
class ButtonMap(private val act: Activity, private val tid: String, private val changed: () -> Unit = {}) {
    private val prefs get() = appPrefs(act)
    private val map get() = Controls.load(prefs, tid)

    /** A trigger bound by how far it is pulled: the key it may send as well is the same press. */
    private var pulled: Int? = null

    fun buttons() = list("Button mapping", Controls.BUTTONS.map { (name, bit) -> "3DS $name" to bit }, "buttons") { column, redraw ->
        Ui.add(column, Ui.button(act, "Detect", Ui.Kind.TONAL) { detect(redraw) }, 0)
        Ui.add(column, Ui.small(act, "One press tells which way your controller names its buttons, and sets them all."), 4)
    }

    fun shortcuts() = list("Shortcuts", AppAction.entries.map { it.label to it.target }, "shortcut") { column, redraw ->
        Ui.add(column, Ui.small(act, "Menu opens the game menu. Hold it for the quick menu."), 0)
        val row = Ui.Setting(act, "", "Buttons to press at once", null)
        Icons.tile(row.tile, "addons")
        row.value(comboName(act, tid) ?: "None chosen").chevron(act)
        row.view.setOnClickListener { combo { row.value(comboName(act, tid) ?: "None chosen"); redraw() } }
        Ui.add(column, row.view, 4)
    }

    /** The buttons of [AppAction.COMBO]. */
    fun combo(done: () -> Unit = {}) {
        val on = Controls.combo(map).toMutableSet()
        Sheet(act).setTitle("Several buttons at once")
            .setMultiChoiceItems(COMBO.map { it.first }.toTypedArray(), COMBO.map { it.second in on }.toBooleanArray()) { _, which, checked ->
                COMBO[which].second.let { if (checked) on += it else on -= it }
                Controls.setCombo(prefs, tid, on)
                applied()
                done()
            }
            .setNeutralButton("Choose the shortcut") { _, _ -> listen(AppAction.COMBO.label, AppAction.COMBO.target, done) }
            .setPositiveButton("Done", null)
            .setOnKeyListener(MenuKeys.forDialog(act))
            .show()
    }

    private fun applied() {
        (act as? RunningGame)?.settingChanged(SettingsTable["button_map"])
        changed()
    }

    /** A sheet with a row for each target, which says the button it has now. */
    private fun list(title: String, targets: List<Pair<String, Int>>, icon: String, top: (LinearLayout, redraw: () -> Unit) -> Unit) {
        val column = LinearLayout(act).apply { orientation = LinearLayout.VERTICAL }
        val rows = ArrayList<Pair<Ui.Setting, Int>>()
        fun redraw() {
            val now = map
            for ((row, target) in rows) row.value(Controls.keyLabel(Controls.keyFor(now, target)))
        }
        top(column, ::redraw)
        val card = Ui.listCard(act)
        for ((name, target) in targets) {
            val row = Ui.Setting(act, "", name) { listen(name, target, ::redraw) }
            Icons.tile(row.tile, icon)
            row.view.tag = target
            row.view.setOnLongClickListener { take(target, ::redraw); true }
            rows += row to target
            card.addView(row.view, Ui.fill())
        }
        Ui.add(column, card, 10)
        redraw()
        val own = Controls.ownScope(prefs, tid)
        lateinit var dialog: AlertDialog
        val keys = MenuKeys.forDialog(act) { (dialog.currentFocus?.tag as? Int)?.let { take(it, ::redraw) } }
        dialog = Ui.sheet(act, title, column)
            .setMessage("${if (own) "For this game only." else "For all games."} Choose a row and press the new button. X or a long press takes the button away.")
            .setPositiveButton("Done", null)
            .setOnKeyListener { d, code, event ->
                if (code == pulled) {
                    if (event.action == KeyEvent.ACTION_UP) pulled = null
                    true
                } else {
                    keys.onKey(d, code, event)
                }
            }
            .create()
        dialog.show()
        focusRow(dialog, rows.first().first.view)
    }

    private fun focusRow(dialog: AlertDialog, row: View) {
        dialog.window?.let(PadFocus::watch)
        if ((act as? GameHost)?.menus?.byPad ?: !act.window.decorView.isInTouchMode) row.requestFocusFromTouch()
    }

    private fun take(target: Int, done: () -> Unit) {
        Controls.clear(prefs, tid, target)
        applied()
        done()
    }

    /** Waits for the button that [target] gets. */
    private fun listen(name: String, target: Int, done: () -> Unit) {
        fun bind(key: Int) {
            Controls.rebind(prefs, tid, target, key)
            applied()
            done()
        }
        capture("Press a button for $name", "The next button you press gets this job.", takes = { !Controls.isFixed(it) }, onTrigger = { pulled = it; bind(it) }, ::bind) {
            setNeutralButton("Take the button away") { _, _ -> take(target, done) }
        }
    }

    /** The right face button sends BUTTON_A in Nintendo's order and BUTTON_B in Xbox's. */
    private fun detect(done: () -> Unit) = capture(
        "Press the right one of the four buttons", "It is the one a 3DS calls A.",
        takes = { it == KeyEvent.KEYCODE_BUTTON_A || it == KeyEvent.KEYCODE_BUTTON_B }, onTrigger = null,
        { Controls.applyThor(prefs, tid, nintendo = it == KeyEvent.KEYCODE_BUTTON_A); applied(); done() },
    ) {}

    /**
     * A question that a button answers. Only a fresh press counts, not the one that opened this. [onTrigger] is for
     * triggers that report how far they are pulled and send no key.
     */
    private fun capture(title: String, message: String, takes: (Int) -> Boolean, onTrigger: ((Int) -> Unit)?, onKey: (Int) -> Unit, more: Sheet.() -> Unit) {
        val dialog = Sheet(act).setTitle(title).setMessage(message).setNegativeButton("Cancel", null).apply(more)
            .setOnKeyListener { d, code, event ->
                if (code == KeyEvent.KEYCODE_BACK || code == KeyEvent.KEYCODE_ESCAPE) return@setOnKeyListener false
                if (event.action == KeyEvent.ACTION_DOWN && event.repeatCount == 0 && takes(code)) {
                    d.dismiss()
                    onKey(code)
                }
                true
            }
            .create()
        val window = dialog.window
        if (onTrigger != null && window != null) window.callback = Triggers(window.callback) { dialog.dismiss(); onTrigger(it) }
        dialog.show()
    }

    /** Hands on what a window gets, and tells of a trigger that is pulled after it was seen at rest. */
    private class Triggers(private val window: Window.Callback, private val pulled: (Int) -> Unit) : Window.Callback by window {
        private var rested = false

        override fun dispatchGenericMotionEvent(event: MotionEvent): Boolean {
            val trigger = PadAxes(event).trigger()
            if (trigger == null) rested = true else if (rested) { rested = false; pulled(trigger) }
            return window.dispatchGenericMotionEvent(event)
        }
    }

    companion object {
        /** The D-pad can be part of a combo; it can't be given another job. */
        private val COMBO = Controls.BUTTONS + listOf("D-pad up" to 6, "D-pad down" to 7, "D-pad left" to 5, "D-pad right" to 4)

        /** "L + R", null when no button is chosen. */
        fun comboName(context: Context, tid: String): String? {
            val on = Controls.combo(Controls.load(appPrefs(context), tid))
            return COMBO.filter { it.second in on }.joinToString(" + ") { it.first }.ifEmpty { null }
        }
    }
}
