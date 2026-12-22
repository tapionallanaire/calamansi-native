package org.calamansi.native3ds

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.RectF
import android.graphics.Typeface
import android.hardware.input.InputManager
import android.view.HapticFeedbackConstants
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.min

/**
 * The 3DS's buttons and sticks on the screen, for playing without a controller. Touches beside a group go through
 * to the game's touch screen. [actions] are the app's own actions that have something to do them.
 */
@SuppressLint("ViewConstructor")
class TouchControls(
    context: Context,
    private val input: GameInput,
    private val actions: Set<AppAction>,
    private val onVisible: (Boolean) -> Unit,
) : ViewGroup(context), InputManager.InputDeviceListener {
    private val prefs get() = appPrefs(context)
    private val inputManager = context.getSystemService(Context.INPUT_SERVICE) as InputManager
    private val parts = shownParts(actions).map { TouchPartView(context, it, input) }
    private var layout = TouchLayout.load(prefs, upright = false)

    /** The editor is open and draws the groups itself. */
    var editing = false
        set(value) {
            field = value
            refresh()
        }

    init {
        parts.forEach(::addView)
    }

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        inputManager.registerInputDeviceListener(this, null)
        refresh()
    }

    override fun onDetachedFromWindow() {
        inputManager.unregisterInputDeviceListener(this)
        super.onDetachedFromWindow()
    }

    override fun onInputDeviceAdded(deviceId: Int) = refresh()
    override fun onInputDeviceRemoved(deviceId: Int) = refresh()
    override fun onInputDeviceChanged(deviceId: Int) = refresh()

    /** Reads the settings again and shows or hides the controls. */
    fun refresh() {
        val shown = !editing && when (prefs.getInt(TouchLayout.KEY_MODE, TouchLayout.MODE_AUTO)) {
            TouchLayout.MODE_ON -> true
            TouchLayout.MODE_OFF -> false
            else -> !controllerConnected()
        }
        if (!shown) release()
        visibility = if (shown) VISIBLE else GONE
        onVisible(shown)
        requestLayout()
    }

    fun release() = parts.forEach(TouchPartView::release)

    override fun onMeasure(widthSpec: Int, heightSpec: Int) =
        setMeasuredDimension(MeasureSpec.getSize(widthSpec), MeasureSpec.getSize(heightSpec))

    override fun onLayout(changed: Boolean, l: Int, t: Int, r: Int, b: Int) {
        layout = TouchLayout.load(prefs, upright = height > width)
        val density = resources.displayMetrics.density
        for (view in parts) {
            view.visibility = if (view.part in layout.hidden) GONE else VISIBLE
            view.alpha = layout.opacityPercent / 100f
            view.haptics = layout.haptics
            view.place(TouchLayout.frame(view.part, layout.places.getValue(view.part), width, height, density))
        }
    }

    companion object {
        fun shownParts(actions: Set<AppAction>): List<TouchPart> =
            TouchPart.entries.filter { it != TouchPart.FAST_FORWARD || AppAction.FAST_FORWARD in actions }

        private fun controllerConnected(): Boolean = InputDevice.getDeviceIds().any { id ->
            val device = InputDevice.getDevice(id)
            device != null && !device.isVirtual &&
                (device.supportsSource(InputDevice.SOURCE_GAMEPAD) || device.supportsSource(InputDevice.SOURCE_JOYSTICK)) &&
                device.hasKeys(KeyEvent.KEYCODE_BUTTON_A)[0]
        }
    }
}

/**
 * One group, drawn and pressed. Several fingers may press in one group; every event works out all of them again and
 * sends what changed. With no [input] (in the editor) it only draws.
 */
@SuppressLint("ViewConstructor")
class TouchPartView(context: Context, val part: TouchPart, private val input: GameInput?) : View(context) {
    /** A press vibrates. */
    var haptics = false

    /** The buttons and actions held, and where the stick's knob is (x right, y down, -1..1). */
    private var held: Set<Int> = emptySet()
    private var stickPointer = -1

    /** Let go of under a finger: nothing presses until a finger comes down anew. */
    private var letGo = false
    private var knobX = 0f
    private var knobY = 0f

    private val fill = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = androidx.core.graphics.ColorUtils.setAlphaComponent(CalamansiTheme.SURFACE, 0x99) }
    private val pressed = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = CalamansiTheme.LIME }
    private val ring = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        strokeWidth = CalamansiTheme.dpF(context, 1.5f)
        color = CalamansiTheme.LIME_DEEP
    }
    private val label = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        textAlign = Paint.Align.CENTER
        typeface = Typeface.DEFAULT_BOLD
    }
    private val box = RectF()

    init {
        contentDescription = part.name.replace('_', ' ').lowercase()
    }

    fun place(frame: IntArray) {
        val (x, y, w, h) = frame
        measure(
            MeasureSpec.makeMeasureSpec(w, MeasureSpec.EXACTLY),
            MeasureSpec.makeMeasureSpec(h, MeasureSpec.EXACTLY),
        )
        layout(x, y, x + w, y + h)
    }

    private val isStick get() = part == TouchPart.CIRCLE_PAD || part == TouchPart.C_STICK

    override fun onDraw(canvas: Canvas) {
        val w = width.toFloat()
        val h = height.toFloat()
        when (part) {
            TouchPart.CIRCLE_PAD, TouchPart.C_STICK -> {
                val r = min(w, h) / 2f - ring.strokeWidth
                round(canvas, w / 2f, h / 2f, r, "", false)
                val name = if (part == TouchPart.C_STICK) "C" else ""
                round(canvas, w / 2f + knobX * r / 2f, h / 2f + knobY * r / 2f, r / 2f, name, stickPointer >= 0)
            }
            TouchPart.DPAD -> for ((target, dx, dy, name) in DPAD) cell(canvas, target, dx, dy, name, square = true)
            TouchPart.FACE -> for ((target, dx, dy, name) in FACE) cell(canvas, target, dx, dy, name, square = false)
            else -> {
                val row = ROWS.getValue(part)
                val each = w / row.size
                val gap = if (row.size > 1) h * 0.1f else 0f
                row.forEachIndexed { i, (target, name) ->
                    pill(canvas, i * each + gap, 0f, (i + 1) * each - gap, h, h / 2f, name, target in held)
                }
            }
        }
    }

    private fun cell(canvas: Canvas, target: Int, dx: Int, dy: Int, name: String, square: Boolean) {
        val step = min(width, height) / 3f
        val x = width / 2f + dx * step
        val y = height / 2f + dy * step
        val half = step * 0.47f
        if (square) pill(canvas, x - half, y - half, x + half, y + half, half * 0.4f, name, target in held)
        else round(canvas, x, y, half, name, target in held)
    }

    private fun pill(c: Canvas, l: Float, t: Float, r: Float, b: Float, radius: Float, name: String, down: Boolean) {
        val inset = ring.strokeWidth
        box.set(l + inset, t + inset, r - inset, b - inset)
        c.drawRoundRect(box, radius, radius, if (down) pressed else fill)
        c.drawRoundRect(box, radius, radius, ring)
        write(c, name, (l + r) / 2f, (t + b) / 2f, (b - t) * 0.4f, down)
    }

    private fun round(c: Canvas, x: Float, y: Float, radius: Float, name: String, down: Boolean) {
        c.drawCircle(x, y, radius, if (down) pressed else fill)
        c.drawCircle(x, y, radius, ring)
        write(c, name, x, y, radius * 0.85f, down)
    }

    private fun write(c: Canvas, name: String, x: Float, y: Float, size: Float, down: Boolean) {
        label.textSize = size
        label.color = if (down) CalamansiTheme.ON_LIME else CalamansiTheme.TEXT_PRIMARY
        c.drawText(name, x, y - (label.descent() + label.ascent()) / 2f, label)
    }

    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(ev: MotionEvent): Boolean {
        if (input == null) return false
        if (isStick) {
            moveStick(ev)
            return true
        }
        val action = ev.actionMasked
        if (action == MotionEvent.ACTION_DOWN) letGo = false
        if (letGo) return true
        val lifting = action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_POINTER_UP
        val now = HashSet<Int>()
        if (action != MotionEvent.ACTION_CANCEL) {
            for (i in 0 until ev.pointerCount) {
                if (!(lifting && i == ev.actionIndex)) now += targetsAt(ev.getX(i), ev.getY(i))
            }
        }
        hold(now)
        return true
    }

    private fun hold(now: Set<Int>) {
        val before = held
        if (now == before) return
        held = now
        if (haptics && (now - before).isNotEmpty()) performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY)
        for (target in before - now) input?.touchButton(target, false)
        for (target in now - before) input?.touchButton(target, true)
        invalidate()
    }

    /** What a finger there presses. The D-pad has eight equal directions, so its corners press two. */
    private fun targetsAt(x: Float, y: Float): Set<Int> {
        val dx = x - width / 2f
        val dy = y - height / 2f
        return when (part) {
            TouchPart.DPAD -> {
                val dead = min(width, height) / 10f
                val out = HashSet<Int>()
                if (abs(dx) > dead && abs(dx) > abs(dy) * DIAGONAL) out += if (dx > 0) 4 else 5
                if (abs(dy) > dead && abs(dy) > abs(dx) * DIAGONAL) out += if (dy > 0) 7 else 6
                out
            }
            TouchPart.FACE -> setOf(
                if (abs(dx) > abs(dy)) (if (dx > 0) 0 else 11) else (if (dy > 0) 1 else 10),
            )
            else -> {
                val row = ROWS.getValue(part)
                setOf(row[(x / width * row.size).toInt().coerceIn(0, row.lastIndex)].first)
            }
        }
    }

    private fun moveStick(ev: MotionEvent) {
        val action = ev.actionMasked
        if (action == MotionEvent.ACTION_DOWN) {
            stickPointer = ev.getPointerId(0)
            if (haptics) performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY)
        }
        val index = if (stickPointer < 0) -1 else ev.findPointerIndex(stickPointer)
        val ended = action == MotionEvent.ACTION_CANCEL || action == MotionEvent.ACTION_UP ||
            (action == MotionEvent.ACTION_POINTER_UP && ev.actionIndex == index)
        if (ended || index < 0) {
            letGoOfStick()
            return
        }
        val r = min(width, height) / 2f
        val x = (ev.getX(index) - width / 2f) / r
        val y = (ev.getY(index) - height / 2f) / r
        val length = hypot(x, y).coerceAtLeast(1f)
        knobX = x / length
        knobY = y / length
        input?.touchStick(if (part == TouchPart.CIRCLE_PAD) 0 else 1, floatArrayOf(knobX, -knobY))
        invalidate()
    }

    private fun letGoOfStick() {
        stickPointer = -1
        knobX = 0f
        knobY = 0f
        input?.touchStick(if (part == TouchPart.CIRCLE_PAD) 0 else 1, null)
        invalidate()
    }

    /** Lets go of everything, as when the controls hide under a finger. */
    fun release() {
        letGo = true
        if (stickPointer >= 0) letGoOfStick()
        hold(emptySet())
    }

    private data class Cell(val target: Int, val dx: Int, val dy: Int, val name: String)

    private companion object {
        /** tan 22.5° */
        const val DIAGONAL = 0.414f
        val DPAD = listOf(Cell(4, 1, 0, "▶"), Cell(5, -1, 0, "◀"), Cell(6, 0, -1, "▲"), Cell(7, 0, 1, "▼"))
        val FACE = listOf(Cell(0, 1, 0, "A"), Cell(1, 0, 1, "B"), Cell(10, 0, -1, "X"), Cell(11, -1, 0, "Y"))
        val ROWS = mapOf(
            TouchPart.L to listOf(9 to "L"),
            TouchPart.ZL to listOf(14 to "ZL"),
            TouchPart.R to listOf(8 to "R"),
            TouchPart.ZR to listOf(15 to "ZR"),
            TouchPart.START_SELECT to listOf(2 to "Select", 3 to "Start"),
            TouchPart.APP to listOf(
                AppAction.PANEL.target to "☰",
                AppAction.SWAP_SCREENS.target to "⇅",
                AppAction.PAUSE.target to "❚❚",
            ),
            TouchPart.FAST_FORWARD to listOf(AppAction.FAST_FORWARD.target to "»"),
        )
    }
}
