package org.calamansi.native3ds

import android.view.KeyEvent
import android.view.MotionEvent
import kotlin.math.hypot

/**
 * What the controller and the on-screen controls hold, and what the game gets of it each frame.
 *
 * A key and an axis with the same key code are one control, so a trigger that reports both presses once. A release
 * undoes what its own press did, whatever was rebound or cleared since. The UI thread feeds it, the game thread
 * takes frames with [step]; [onAction] runs on the thread that fed the press.
 */
class GameInput(private val onAction: (AppAction, Boolean) -> Unit) {

    /** One frame's input; the same object is filled again by every [step]. */
    class Frame {
        var buttons = 0
        var stickX = 0f
        var stickY = 0f
        var cstickX = 0f
        var cstickY = 0f

        /** The right stick tilts the console, by [tiltX] and [tiltY]. */
        var stickMotion = false
        var tiltX = 0f
        var tiltY = 0f

        /** The right stick's cursor shows, at [cursorX], [cursorY] on the bottom screen; [tap]: and touches it. */
        var cursor = false
        var cursorX = 0
        var cursorY = 0
        var tap = false
    }

    private var map: Map<Int, Int> = emptyMap()
    private var combo = 0
    private var settings = InputSettings()

    /** Key codes held, as keys and as axes, each with the target its press had. */
    private val keys = HashMap<Int, Int>()
    private val axes = HashMap<Int, Int>()

    /** Held when everything was released ([releaseAll]): these count again only after they were seen let go. */
    private val staleKeys = HashSet<Int>()
    private val staleAxes = HashSet<Int>()

    /** Frames each 3DS button still shows at least, and the buttons due one frame up first (a fast second tap). */
    private val latch = IntArray(BUTTON_COUNT)
    private var gap = 0

    /** Physical left and right stick, then the on-screen ones while a finger is on them. */
    private val sticks = arrayOf(floatArrayOf(0f, 0f), floatArrayOf(0f, 0f))
    private val touchSticks = arrayOfNulls<FloatArray>(2)

    private var cursorX = 160f
    private var cursorY = 120f
    private val frame = Frame()

    @Synchronized
    fun configure(map: Map<Int, Int>, settings: InputSettings) {
        this.map = map
        this.settings = settings
        combo = Controls.combo(map).fold(0) { bits, bit -> bits or (1 shl bit) }
    }

    /** False when the key does nothing. A held key's repeats are taken and ignored. */
    fun keyDown(code: Int, repeat: Int): Boolean {
        val action = synchronized(this) {
            val target = map[code] ?: return false
            if (repeat > 0) return true
            staleKeys.remove(code)
            if (code in staleAxes) null else press(keys, code, target)
        }
        action?.let { onAction(it, true) }
        return true
    }

    /** True when the key's press did something. Also to be told of releases while a menu is open. */
    fun keyUp(code: Int): Boolean {
        val (known, action) = synchronized(this) {
            val stale = staleKeys.remove(code)
            val held = code in keys
            (held || stale) to release(keys, code)
        }
        action?.let { onAction(it, false) }
        return known
    }

    /** A joystick event's axes; [live] is false while a menu takes them, and only releases count. */
    fun axes(values: PadAxes, live: Boolean) {
        val actions = synchronized(this) {
            if (live) {
                sticks[0][0] = values.leftX
                sticks[0][1] = values.leftY
                sticks[1][0] = values.rightX
                sticks[1][1] = values.rightY
            }
            AXIS_KEYS.mapNotNull { code -> axis(code, values, live) }
        }
        for ((action, down) in actions) onAction(action, down)
    }

    private fun axis(code: Int, values: PadAxes, live: Boolean): Pair<AppAction, Boolean>? {
        if (values.holds(code, code in axes || code in staleAxes)) {
            if (code in axes || code in staleAxes) return null
            if (!live) {
                staleAxes += code // the menu's press, not the game's once it closes
                return null
            }
            val target = map[code]
            if (target == null || code in staleKeys) return null
            return press(axes, code, target)?.let { it to true }
        }
        staleAxes.remove(code)
        return release(axes, code)?.let { it to false }
    }

    /** An on-screen control for a 3DS button bit or an [AppAction.target]. */
    fun touchButton(target: Int, down: Boolean) {
        val code = TOUCH_CODES + target
        val action = synchronized(this) { if (down) press(keys, code, target) else release(keys, code) }
        action?.let { onAction(it, down) }
    }

    /** An on-screen stick (0 Circle Pad, 1 C-stick), y up; null when let go. */
    @Synchronized
    fun touchStick(stick: Int, position: FloatArray?) {
        touchSticks[stick] = position
    }

    /** Lets go of everything, as when the game pauses, loses focus or a menu opens. */
    fun releaseAll() {
        val actions = synchronized(this) {
            val held = (keys.values + axes.values).toSet().mapNotNull(AppAction::of)
            staleKeys += keys.keys.filter { it < TOUCH_CODES }
            staleAxes += axes.keys
            keys.clear()
            axes.clear()
            latch.fill(0)
            gap = 0
            sticks.forEach { it.fill(0f) }
            touchSticks.fill(null)
            held
        }
        for (action in actions) onAction(action, false)
    }

    /**
     * The window has the input again. The D-pad may have been let go of unseen, and as it jumps straight to its next
     * press, that one would be taken for the old. (A trigger is seen on its way there.)
     */
    @Synchronized
    fun focusBack() {
        staleAxes.removeAll { it != KeyEvent.KEYCODE_BUTTON_L2 && it != KeyEvent.KEYCODE_BUTTON_R2 }
    }

    /** Forgets short presses no frame took, as those made while the game was paused. */
    @Synchronized
    fun dropTaps() {
        latch.fill(0)
        gap = 0
    }

    /** The 3DS buttons a target presses. */
    private fun bits(target: Int): Int = when (target) {
        in 0 until BUTTON_COUNT -> 1 shl target
        AppAction.COMBO.target -> combo
        else -> 0
    }

    private fun holds(target: Int) = keys.containsValue(target) || axes.containsValue(target)

    /** The action to start, if the press started one. */
    private fun press(into: HashMap<Int, Int>, code: Int, target: Int): AppAction? {
        val other = if (into === keys) axes else keys
        val before = other[code]
        if (before != null) {
            into[code] = before
            return null
        }
        val first = !holds(target)
        into[code] = target
        if (!first) return null
        val pressed = bits(target)
        for (bit in 0 until BUTTON_COUNT) {
            if (pressed and (1 shl bit) == 0) continue
            if (latch[bit] > 0) gap = gap or (1 shl bit)
            latch[bit] = LATCH_FRAMES
        }
        return AppAction.of(target)
    }

    private fun release(from: HashMap<Int, Int>, code: Int): AppAction? {
        val target = from.remove(code) ?: return null
        return if (holds(target)) null else AppAction.of(target)
    }

    @Synchronized
    fun step(): Frame {
        val f = frame
        var buttons = 0
        for (target in keys.values) buttons = buttons or bits(target)
        for (target in axes.values) buttons = buttons or bits(target)
        for (bit in 0 until BUTTON_COUNT) {
            val flag = 1 shl bit
            if (gap and flag != 0) {
                buttons = buttons and flag.inv()
            } else if (latch[bit] > 0) {
                latch[bit]--
                buttons = buttons or flag
            }
        }
        gap = 0

        val (lx, ly) = touchSticks[0] ?: pastDeadZone(sticks[0][0], sticks[0][1], settings.deadZone)
        val (rx, ry) = touchSticks[1] ?: pastDeadZone(sticks[1][0], sticks[1][1], settings.deadZone)
        f.stickX = lx
        f.stickY = ly
        if (settings.leftStickDpad) {
            val pad = buttons
            buttons = buttons and (RIGHT or LEFT or UP or DOWN).inv()
            if (lx > 0.5f) buttons = buttons or RIGHT
            if (lx < -0.5f) buttons = buttons or LEFT
            if (ly > 0.5f) buttons = buttons or UP
            if (ly < -0.5f) buttons = buttons or DOWN
            fun way(plus: Int, minus: Int) = (if (pad and plus != 0) 1f else 0f) - (if (pad and minus != 0) 1f else 0f)
            val x = way(RIGHT, LEFT)
            val y = way(UP, DOWN)
            val length = if (x != 0f && y != 0f) DIAGONAL else 1f
            f.stickX = x * length
            f.stickY = y * length
        }

        f.cstickX = rx
        f.cstickY = ry
        f.tap = false
        f.tiltX = 0f
        f.tiltY = 0f
        f.cursor = settings.rightStickCursor
        f.stickMotion = when (settings.stickMotion) {
            InputSettings.STICK_MOTION_ALWAYS -> true
            InputSettings.STICK_MOTION_HELD -> holds(AppAction.MOTION_GATE.target)
            else -> false
        }
        if (f.stickMotion) {
            f.tiltX = rx * settings.stickMotionSensitivity * if (settings.reverseTiltX) -1f else 1f
            f.tiltY = -ry * settings.stickMotionSensitivity * if (settings.reverseTiltY) -1f else 1f
        } else if (settings.rightStickCursor) {
            cursorX = (cursorX + rx * settings.cursorSpeed * CURSOR_STEP).coerceIn(0f, 319f)
            cursorY = (cursorY - ry * settings.cursorSpeed * CURSOR_STEP).coerceIn(0f, 239f)
        }
        if (f.cursor) {
            f.tap = buttons and ZR != 0
            buttons = buttons and ZR.inv()
        }
        if (f.cursor || f.stickMotion) {
            f.cstickX = 0f
            f.cstickY = 0f
        }
        f.cursorX = cursorX.toInt()
        f.cursorY = cursorY.toInt()
        f.buttons = buttons
        return f
    }

    companion object {
        private const val BUTTON_COUNT = 16
        private const val RIGHT = 1 shl 4
        private const val LEFT = 1 shl 5
        private const val UP = 1 shl 6
        private const val DOWN = 1 shl 7
        private const val ZR = 1 shl 15

        /** How far the stick is out each way when the D-pad pushes it into a corner. */
        private const val DIAGONAL = 0.7071f

        /** A game that reads the buttons every second or third frame still sees a tap. */
        private const val LATCH_FRAMES = 3

        /** Bottom-screen pixels a frame at full stick and speed 1. */
        private const val CURSOR_STEP = 4f

        /** The on-screen controls' codes, above every key code of Android's. */
        private const val TOUCH_CODES = 1 shl 16

        /** The controls that can report as an axis, by the key code they count as. */
        private val AXIS_KEYS = listOf(
            KeyEvent.KEYCODE_BUTTON_L2,
            KeyEvent.KEYCODE_BUTTON_R2,
            KeyEvent.KEYCODE_DPAD_RIGHT,
            KeyEvent.KEYCODE_DPAD_LEFT,
            KeyEvent.KEYCODE_DPAD_UP,
            KeyEvent.KEYCODE_DPAD_DOWN,
        )

        /** The stick with a round dead zone, the rest of its travel stretched back to 0..1. */
        fun pastDeadZone(x: Float, y: Float, deadZone: Float): FloatArray {
            val length = hypot(x, y)
            if (!length.isFinite() || length <= deadZone) return floatArrayOf(0f, 0f)
            val scale = ((length - deadZone) / (1f - deadZone)).coerceAtMost(1f) / length
            return floatArrayOf(x * scale, y * scale)
        }
    }
}

/** A joystick event's values, y up. */
class PadAxes(
    val leftX: Float = 0f,
    val leftY: Float = 0f,
    val rightX: Float = 0f,
    val rightY: Float = 0f,
    val hatX: Float = 0f,
    val hatY: Float = 0f,
    val leftTrigger: Float = 0f,
    val rightTrigger: Float = 0f,
) {
    constructor(ev: MotionEvent) : this(
        ev.getAxisValue(MotionEvent.AXIS_X),
        -ev.getAxisValue(MotionEvent.AXIS_Y),
        ev.getAxisValue(MotionEvent.AXIS_Z),
        -ev.getAxisValue(MotionEvent.AXIS_RZ),
        ev.getAxisValue(MotionEvent.AXIS_HAT_X),
        -ev.getAxisValue(MotionEvent.AXIS_HAT_Y),
        maxOf(ev.getAxisValue(MotionEvent.AXIS_LTRIGGER), ev.getAxisValue(MotionEvent.AXIS_BRAKE)),
        maxOf(ev.getAxisValue(MotionEvent.AXIS_RTRIGGER), ev.getAxisValue(MotionEvent.AXIS_GAS)),
    )

    /** Whether the control with this key code is pressed; one that [was] stays so until the trigger is well back. */
    fun holds(code: Int, was: Boolean): Boolean {
        val pull = if (was) 0.35f else 0.5f
        return when (code) {
            KeyEvent.KEYCODE_BUTTON_L2 -> leftTrigger > pull
            KeyEvent.KEYCODE_BUTTON_R2 -> rightTrigger > pull
            KeyEvent.KEYCODE_DPAD_RIGHT -> hatX > 0.5f
            KeyEvent.KEYCODE_DPAD_LEFT -> hatX < -0.5f
            KeyEvent.KEYCODE_DPAD_UP -> hatY > 0.5f
            KeyEvent.KEYCODE_DPAD_DOWN -> hatY < -0.5f
            else -> false
        }
    }

    /** The trigger pulled, by its key code, for binding one that sends no key. */
    fun trigger(): Int? = intArrayOf(KeyEvent.KEYCODE_BUTTON_L2, KeyEvent.KEYCODE_BUTTON_R2).firstOrNull { holds(it, false) }
}

/**
 * The keys pressed in a window, to drop what belongs to a press made before it: the repeats and the release of a
 * button still held when the window came up.
 */
class KeyPresses {
    private val down = HashSet<Int>()

    /** Whether the window should act on the event. */
    fun accepts(action: Int, code: Int, repeat: Int): Boolean = when (action) {
        KeyEvent.ACTION_DOWN -> if (repeat == 0) { down += code; true } else code in down
        KeyEvent.ACTION_UP -> down.remove(code)
        else -> true
    }

    fun clear() = down.clear()
}
