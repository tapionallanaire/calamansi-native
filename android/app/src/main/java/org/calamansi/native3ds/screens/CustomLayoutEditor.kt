package org.calamansi.native3ds.screens

import android.annotation.SuppressLint
import android.app.Activity
import android.app.Dialog
import android.content.Context
import android.content.res.Configuration
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.RectF
import android.hardware.display.DisplayManager
import android.util.TypedValue
import android.view.Display
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.TextView
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import kotlin.math.hypot
import kotlin.math.roundToInt
import org.calamansi.native3ds.BottomDisplayHelper
import org.calamansi.native3ds.R
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.SettingsTable
import org.calamansi.native3ds.ui.PadFocus
import org.calamansi.native3ds.ui.RunningGame
import org.calamansi.native3ds.ui.Sheet
import org.calamansi.native3ds.ui.Themes
import org.calamansi.native3ds.ui.Ui

/**
 * Places the two screens by hand: a picture of the display with both on it, to drag, or to move with the D-pad after
 * pressing A on it. It has a tab for each way the game shows that has the Custom layout; the TV's places are the Docked ones.
 */
internal class CustomLayoutEditor(private val act: Activity, private val tid: String?, private val changed: () -> Unit) {
    private class Tab(val name: String, val docked: Boolean, val upright: Boolean, val size: Pair<Int, Int>)

    private val store = SettingsStore.of(act)
    private val row = SettingsTable["custom_layout"]
    private val tabs = tabs()
    private var tab = tabs.firstOrNull { it.docked == inUse() && (it.docked || it.upright == heldUpright()) } ?: tabs.first()
    private val layouts = listOf(false, true).associateWithTo(HashMap()) { docked -> CustomLayout.read(store.value(row, tid, docked) as String) }
    private val touched = HashSet<Boolean>()

    // the dialog's style brings the colours of the first theme, the player's go over them
    private val dialog = Dialog(act, R.style.Theme_Calamansi).also { Themes.apply(it.context) }
    private val board = Board(dialog.context)
    private val says: TextView = Ui.small(dialog.context, "")

    private fun inUse() = act is RunningGame && tid != null && store.docked(tid)

    private fun heldUpright() = act.resources.configuration.orientation == Configuration.ORIENTATION_PORTRAIT

    private fun tabs(): List<Tab> {
        val dm = act.getSystemService(DisplayManager::class.java)
        val own = BottomDisplayHelper.displayOf(act)
        val device = own?.let(Displays::size)?.takeIf { it.first > 0 && it.second > 0 } ?: (16 to 9)
        val long = maxOf(device.first, device.second)
        val short = minOf(device.first, device.second)
        val tv = Displays.tv(dm, own?.displayId ?: Display.DEFAULT_DISPLAY)?.let(Displays::size)?.takeIf { it.first > 0 && it.second > 0 } ?: (16 to 9)
        fun custom(id: String, docked: Boolean) = store.value(id, tid, docked) == "custom"
        return listOfNotNull(
            Tab("Sideways", docked = false, upright = false, long to short).takeIf { custom("layout", false) },
            Tab("Upright", docked = false, upright = true, short to long).takeIf { custom("portrait_layout", false) },
            Tab("On a TV", docked = true, upright = false, tv).takeIf { custom("layout", true) },
        ).ifEmpty { listOf(Tab("Sideways", docked = false, upright = false, long to short)) }
    }

    fun show() {
        val context = dialog.context
        val page = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(Ui.col(context, R.color.pn_bg))
        }
        page.addView(Ui.header(context, Ui.back(context) { dialog.cancel() }, "Custom layout", null), Ui.fill())
        if (tabs.size > 1) {
            page.addView(Sheet.tabs(context, tabs.map { it.name }.toTypedArray(), tabs.indexOf(tab)) { at ->
                tab = tabs[at]
                board.follow()
            }, Ui.fill())
        }
        page.addView(board, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f).apply { topMargin = Ui.dp(context, 12f) })
        Ui.add(page, says, 8)
        val buttons = Ui.row(context)
        fun button(name: String, kind: Ui.Kind, run: () -> Unit) {
            val end = LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply { marginEnd = Ui.dp(context, 8f) }
            buttons.addView(Ui.button(context, name, kind) { run() }, end)
        }
        button("Save", Ui.Kind.PRIMARY, ::save)
        button("Other screen", Ui.Kind.TONAL, board::other)
        button("Smaller", Ui.Kind.TONAL) { board.grow(-SIZE_STEP) }
        button("Larger", Ui.Kind.TONAL) { board.grow(SIZE_STEP) }
        button("Start over", Ui.Kind.TONAL) { board.edit(if (tab.upright) CustomLayout.START.upright else CustomLayout.START.sideways) }
        button("Cancel", Ui.Kind.QUIET) { dialog.cancel() }
        page.addView(HorizontalScrollView(context).apply {
            isHorizontalScrollBarEnabled = false
            isFocusable = false
            addView(buttons)
        }, Ui.fill().apply { topMargin = Ui.dp(context, 8f) })
        ViewCompat.setOnApplyWindowInsetsListener(page) { view, insets ->
            val edge = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
            val gutter = Ui.dp(context, 16f)
            view.setPadding(edge.left + gutter, edge.top + gutter / 2, edge.right + gutter, edge.bottom + gutter / 2)
            insets
        }
        dialog.setContentView(page)
        dialog.setOnKeyListener { _, code, event -> key(code, event) }
        dialog.show()
        dialog.window?.let { window ->
            PadFocus.watch(window)
            WindowCompat.getInsetsController(window, window.decorView).run {
                isAppearanceLightStatusBars = Themes.light(context, Themes.current(context))
                isAppearanceLightNavigationBars = isAppearanceLightStatusBars
            }
        }
        board.follow()
        board.requestFocus()
    }

    private fun save() {
        for (docked in touched) store.set(row, tid, docked, layouts.getValue(docked).encode())
        dialog.dismiss()
        if (touched.isNotEmpty()) changed()
    }

    /** What a controller does here besides moving the focus. True when the key is used up. */
    private fun key(code: Int, event: KeyEvent): Boolean {
        val pressed = event.action == KeyEvent.ACTION_DOWN
        val step = if (event.repeatCount > 4) 3 * MOVE_STEP else MOVE_STEP
        when {
            code == KeyEvent.KEYCODE_BUTTON_L1 || code == KeyEvent.KEYCODE_BUTTON_R1 -> if (pressed) board.grow(PadFocus.tabStep(code) * SIZE_STEP)
            code == KeyEvent.KEYCODE_BUTTON_Y -> if (pressed && event.repeatCount == 0) board.other()
            board.moving && code == KeyEvent.KEYCODE_DPAD_LEFT -> if (pressed) board.move(-step, 0)
            board.moving && code == KeyEvent.KEYCODE_DPAD_RIGHT -> if (pressed) board.move(step, 0)
            board.moving && code == KeyEvent.KEYCODE_DPAD_UP -> if (pressed) board.move(0, -step)
            board.moving && code == KeyEvent.KEYCODE_DPAD_DOWN -> if (pressed) board.move(0, step)
            PadFocus.isBack(code) || board.moving && code == KeyEvent.KEYCODE_BACK -> if (!pressed) {
                if (board.moving) board.moving = false else dialog.cancel()
            }
            else -> return false
        }
        return true
    }

    /** The display with the two screens on it. */
    @SuppressLint("ViewConstructor")
    private inner class Board(context: Context) : View(context) {
        private var chosen = 0
        private val display = RectF()
        private val place = RectF()
        private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
        private val colours = listOf(R.color.pn_accent, R.color.pn_leaf).map { Ui.col(context, it) }
        private val edge = Ui.dp(context, 2f).toFloat()
        private val reach = Ui.dp(context, 28f).toFloat()

        /** The D-pad moves the chosen screen, not the focus. */
        var moving = false
            set(value) {
                field = value
                tell()
            }

        init {
            isFocusable = true
            isFocusedByDefault = true // opened by touch, the first press of a controller comes here, not to Back
            accessibilityLiveRegion = ACCESSIBILITY_LIVE_REGION_POLITE
            setOnClickListener { moving = !moving }
            setOnFocusChangeListener { _, has -> if (!has) moving = false }
            for ((name, by) in listOf("Move left" to (-5 to 0), "Move right" to (5 to 0), "Move up" to (0 to -5), "Move down" to (0 to 5))) {
                ViewCompat.addAccessibilityAction(this, name) { _, _ ->
                    move(by.first * MOVE_STEP, by.second * MOVE_STEP)
                    true
                }
            }
        }

        private fun boxes(): List<Box> = layouts.getValue(tab.docked).let { if (tab.upright) it.upright else it.sideways }

        /** How high a screen is for its width, both in shares of this display. */
        private fun shape(screen: Int): Double {
            val wide = if (screen == 0) (store.value("top_width", tid, tab.docked) as Number).toDouble() else 320.0
            return 240 / wide * tab.size.first / tab.size.second
        }

        /** Another tab: its display and its places, as they really show. */
        fun follow() {
            moving = false
            arrange()
            tell()
        }

        fun edit(boxes: List<Box>) {
            val now = layouts.getValue(tab.docked)
            layouts[tab.docked] = if (tab.upright) now.copy(upright = boxes) else now.copy(sideways = boxes)
            touched += tab.docked
            tell()
        }

        private fun shown(screen: Int): Box = boxes()[screen].fitted(shape(screen))

        private fun change(to: Box) = edit(boxes().mapIndexed { i, box -> if (i == chosen) to else box })

        fun move(right: Int, down: Int) = change(shown(chosen).moved(right, down))

        fun grow(by: Int) = shown(chosen).let { change(it.sized(it.width + by, shape(chosen))) }

        fun other() {
            chosen = 1 - chosen
            tell()
        }

        private fun tell() {
            val box = shown(chosen)
            val name = NAMES[chosen]
            contentDescription = "$name, ${box.width / 100} percent wide, ${box.x / 100} percent from the left, ${box.y / 100} percent from the top"
            says.text = if (moving) "D-pad: move the ${name.lowercase()}. L1 and R1: size. Y: other screen. A: done."
            else "Drag a screen, or its corner for the size. With a controller, press A here to move it. L1 and R1: size. Y: other screen."
            invalidate()
        }

        override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) = arrange()

        private fun arrange() {
            val room = 2 * edge
            val scale = minOf((width - 2 * room) / tab.size.first, (height - 2 * room) / tab.size.second).coerceAtLeast(0f)
            val (wide, high) = tab.size.first * scale to tab.size.second * scale
            display.set((width - wide) / 2, (height - high) / 2, (width + wide) / 2, (height + high) / 2)
            invalidate()
        }

        private fun at(box: Box): RectF = place.apply {
            left = display.left + box.x * display.width() / Box.FULL
            top = display.top + box.y * display.height() / Box.FULL
            right = left + box.width * display.width() / Box.FULL
            bottom = top + box.height * display.height() / Box.FULL
        }

        override fun onDraw(canvas: Canvas) {
            paint.style = Paint.Style.FILL
            paint.color = Color.BLACK
            canvas.drawRect(display, paint)
            for (screen in 0..1) {
                val box = at(shown(screen))
                paint.style = Paint.Style.FILL
                paint.color = SCREEN
                canvas.drawRect(box, paint)
                paint.style = Paint.Style.STROKE
                paint.strokeWidth = if (screen == chosen) 2 * edge else edge
                paint.color = colours[screen]
                box.inset(paint.strokeWidth / 2, paint.strokeWidth / 2)
                canvas.drawRect(box, paint)
                paint.style = Paint.Style.FILL
                if (screen == chosen) canvas.drawCircle(box.right, box.bottom, 4 * edge, paint)
                paint.color = Color.WHITE
                paint.textAlign = Paint.Align.CENTER
                paint.textSize = minOf(TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_SP, 15f, resources.displayMetrics), box.width() / 7)
                canvas.drawText(NAMES[screen], box.centerX(), box.centerY() - (paint.ascent() + paint.descent()) / 2, paint)
            }
            paint.style = Paint.Style.STROKE
            paint.strokeWidth = edge
            paint.color = Ui.col(context, R.color.pn_card_stroke)
            canvas.drawRect(display, paint)
        }

        private var grabbed: Box? = null
        private var resizing = false
        private var fromX = 0f
        private var fromY = 0f

        @SuppressLint("ClickableViewAccessibility") // the buttons and the accessibility actions do the same
        override fun onTouchEvent(event: MotionEvent): Boolean {
            when (event.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    val corner = at(shown(chosen)).let { hypot(event.x - it.right, event.y - it.bottom) < reach }
                    // the chosen one first, then the one on top
                    val hit = if (corner) chosen else listOf(chosen, 1, 0).firstOrNull { at(shown(it)).contains(event.x, event.y) } ?: return false
                    chosen = hit
                    resizing = corner
                    grabbed = shown(hit)
                    fromX = event.x
                    fromY = event.y
                    parent.requestDisallowInterceptTouchEvent(true)
                    tell()
                }
                MotionEvent.ACTION_MOVE -> {
                    val start = grabbed ?: return false
                    val right = ((event.x - fromX) * Box.FULL / display.width()).roundToInt()
                    val down = ((event.y - fromY) * Box.FULL / display.height()).roundToInt()
                    change(if (resizing) start.sized(start.width + right, shape(chosen)) else start.moved(right, down))
                }
                // with a second finger down the first index may be the other one: the screen would jump to it
                MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP, MotionEvent.ACTION_CANCEL -> grabbed = null
            }
            return true
        }
    }

    private companion object {
        /** In ten-thousandths of the display. */
        const val MOVE_STEP = 100
        const val SIZE_STEP = 250
        const val SCREEN = 0xFF26313A.toInt()
        val NAMES = listOf("Top screen", "Bottom screen")
    }
}
