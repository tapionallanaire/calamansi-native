package org.calamansi.native3ds

import android.content.SharedPreferences
import android.view.KeyEvent
import org.json.JSONObject

/** Fast forward's speed as a multiple of the normal one, 1 while it is off. */
class FastForward {
    var max = 3
        private set
    var hold = false
        private set
    var level = 1
        private set

    /** A new top speed or way of working starts from the normal speed. */
    fun configure(max: Int, hold: Boolean) {
        this.max = max.coerceIn(2, 3)
        this.hold = hold
        level = 1
    }

    /** Toggle: one speed up, and from the top one back to normal. Hold: the top speed until [release]. */
    fun press() {
        level = if (hold) max else level % max + 1
    }

    fun release() {
        if (hold) level = 1
    }
}

/**
 * How fast the game runs and what it shows: the speed limit, frame cap, fast forward and frame interpolation.
 * A choice of the player goes first, then the game's profile (`env CALAMANSI_...` in game.tsv), then the default.
 * The game loop hands changes to the runtime ([applyChanges]), so the UI thread never waits for a frame.
 */
class PaceControls(private val prefs: SharedPreferences, private val titleId: String) {
    companion object {
        /** SidePanel's key capture for the fast forward button, beside the 3DS bits. */
        const val CAPTURE_KEY = -2
        val SPEEDS = intArrayOf(100, 125, 150, 200, 0, 50, 75)
        val FRAME_CAPS = intArrayOf(60, 30, 20)
        private const val CONSOLE_FRAME_NS = 16_713_680L

        fun speedLabel(speed: Int) = if (speed == 0) "NO LIMIT" else "$speed%"

        /** The time one frame has at [speed] percent; without a limit, aim for four times the normal speed. */
        fun frameNs(speed: Int): Long = CONSOLE_FRAME_NS * 100 / (if (speed == 0) 400 else speed)

        /** The value after [current] in [values], or the first one when it is none of them. */
        fun next(values: IntArray, current: Int): Int = values[(values.indexOf(current) + 1) % values.size]
    }

    @Volatile private var profile: Map<String, Int> = emptyMap()
    private val fastForward = FastForward()
    @Volatile private var changed = true

    var speedLimit: Int
        get() = value("speed_limit_$titleId", "CALAMANSI_SPEED_LIMIT", 100)
        set(v) = save("speed_limit_$titleId", v)
    var frameCap: Int
        get() = value("frame_cap_$titleId", "CALAMANSI_FRAME_CAP", 60)
        set(v) = save("frame_cap_$titleId", v)
    var interpolate: Boolean
        get() = value("interpolate_$titleId", "CALAMANSI_INTERPOLATE", 0) == 1
        set(v) = save("interpolate_$titleId", if (v) 1 else 0)
    var fastForwardMax: Int
        get() = fastForward.max
        set(v) = save("fast_forward_max", v)
    var fastForwardHold: Boolean
        get() = fastForward.hold
        set(v) = save("fast_forward_mode", if (v) 1 else 0)
    var deviceBar: Boolean
        get() = value("device_bar", "CALAMANSI_DEVICE_BAR", 0) == 1
        set(v) = save("device_bar", if (v) 1 else 0)

    val fastForwardLevel: Int get() = fastForward.level

    /** The key that fast forwards, none by default: ZL and ZR keep both triggers. */
    var fastForwardKey: Int?
        get() = prefs.getInt("fast_forward_key", KeyEvent.KEYCODE_UNKNOWN).takeIf { it != KeyEvent.KEYCODE_UNKNOWN }
        private set(v) = prefs.edit().putInt("fast_forward_key", v ?: KeyEvent.KEYCODE_UNKNOWN).apply()

    init {
        configure()
    }

    /** Takes the game's profile values from the started session's stats. */
    fun loadProfile(stats: JSONObject?) {
        val switches = stats?.optJSONArray("active_switches") ?: return
        profile = (0 until switches.length()).mapNotNull { switches.optJSONObject(it) }
            .mapNotNull { s -> s.optString("value").toIntOrNull()?.let { s.optString("key") to it } }
            .toMap()
        configure()
    }

    /** Binds [keyCode], or clears the binding when it is that key already. */
    fun bindKey(keyCode: Int) {
        fastForwardKey = keyCode.takeIf { it != fastForwardKey }
    }

    fun press() {
        fastForward.press()
        changed = true
    }

    fun release() {
        fastForward.release()
        changed = true
    }

    /** On the game thread, before a frame. Gives the new time per frame when the speed may have changed. */
    fun applyChanges(): Long? {
        if (!changed) return null
        changed = false
        val speed = if (fastForward.level > 1) fastForward.level * 100 else speedLimit
        NativeBridge.nativeSetPace(speed, frameCap, interpolate)
        return frameNs(speed)
    }

    private fun value(pref: String, switch: String, default: Int): Int =
        if (prefs.contains(pref)) prefs.getInt(pref, default) else profile[switch] ?: default

    private fun save(pref: String, value: Int) {
        prefs.edit().putInt(pref, value).apply()
        configure()
    }

    private fun configure() {
        val max = value("fast_forward_max", "CALAMANSI_FAST_FORWARD", 3)
        val hold = value("fast_forward_mode", "CALAMANSI_FAST_FORWARD_MODE", 0) == 1
        if (max != fastForward.max || hold != fastForward.hold) fastForward.configure(max, hold)
        changed = true
    }
}
