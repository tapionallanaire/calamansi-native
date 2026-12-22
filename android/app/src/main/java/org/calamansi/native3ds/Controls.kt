package org.calamansi.native3ds

import android.content.SharedPreferences
import android.view.KeyEvent

/** What a button can do in the app instead of on the console. [target] sits past the 3DS's button bits. */
enum class AppAction(val target: Int, val label: String) {
    /** The game menu, or held the quick menu. */
    MENU(32, "Menu"),
    PAUSE(33, "Pause"),
    SWAP_SCREENS(34, "Swap screens"),
    QUICK_SAVE(35, "Quick save"),
    QUICK_LOAD(36, "Quick load"),
    FAST_FORWARD(37, "Fast forward"),
    FAST_FORWARD_DOWN(38, "Fast forward slower"),
    /** Held, the right stick tilts the console ([InputSettings.stickMotion]). */
    MOTION_GATE(39, "Tilt with right stick"),
    NEXT_LAYOUT(40, "Next layout"),
    CLOSE_GAME(41, "Stop game"),
    /** Presses the buttons of [Controls.combo] together, for the game. */
    COMBO(42, "Several buttons at once"),
    SWAP_STICK(43, "Swap left stick and D-pad"),
    ;

    companion object {
        fun of(target: Int): AppAction? = entries.firstOrNull { it.target == target }
    }
}

/**
 * Gamepad key -> 3DS HID bit (or [AppAction.target]) map, stored in prefs, for all games or for one ([ownScope]). The default is the AYN Thor in Xbox mode
 * (the right face button sends KEYCODE_BUTTON_B); [applyThor] swaps the face buttons for Nintendo mode.
 * The D-pad and keyboard confirm stay fixed.
 */
object Controls {
    /** Remappable 3DS buttons: label to HID bit. */
    val BUTTONS = listOf(
        "A" to 0, "B" to 1, "X" to 10, "Y" to 11,
        "L" to 9, "R" to 8, "ZL" to 14, "ZR" to 15,
        "Start" to 3, "Select" to 2,
    )

    private val FIXED = mapOf(
        KeyEvent.KEYCODE_ENTER to 0,
        KeyEvent.KEYCODE_DPAD_CENTER to 0,
        KeyEvent.KEYCODE_DPAD_RIGHT to 4,
        KeyEvent.KEYCODE_DPAD_LEFT to 5,
        KeyEvent.KEYCODE_DPAD_UP to 6,
        KeyEvent.KEYCODE_DPAD_DOWN to 7,
    )

    private const val KEY_MAP = "controls_map"
    private const val KEY_LAYOUT = "controls_layout"

    /**
     * What [AppAction.COMBO] presses is kept in the map as well: the pair (COMBO_KEYS + bit, bit) for each button. No
     * device has a key with such a code, and a version from before combos leaves the pairs alone.
     */
    private const val COMBO_KEYS = 9000

    fun thorDefaults(nintendo: Boolean): Map<Int, Int> = mapOf(
        (if (nintendo) KeyEvent.KEYCODE_BUTTON_A else KeyEvent.KEYCODE_BUTTON_B) to 0,
        (if (nintendo) KeyEvent.KEYCODE_BUTTON_B else KeyEvent.KEYCODE_BUTTON_A) to 1,
        (if (nintendo) KeyEvent.KEYCODE_BUTTON_X else KeyEvent.KEYCODE_BUTTON_Y) to 10,
        (if (nintendo) KeyEvent.KEYCODE_BUTTON_Y else KeyEvent.KEYCODE_BUTTON_X) to 11,
        KeyEvent.KEYCODE_BUTTON_L1 to 9,
        KeyEvent.KEYCODE_BUTTON_R1 to 8,
        KeyEvent.KEYCODE_BUTTON_L2 to 14,
        KeyEvent.KEYCODE_BUTTON_R2 to 15,
        KeyEvent.KEYCODE_BUTTON_START to 3,
        KeyEvent.KEYCODE_BUTTON_SELECT to 2,
        KeyEvent.KEYCODE_BUTTON_THUMBL to AppAction.MOTION_GATE.target,
    )

    /** Whether the game has controls of its own, instead of those all games share. */
    fun ownScope(prefs: SharedPreferences, titleId: String): Boolean =
        titleId.isNotBlank() && prefs.getBoolean("controls_own_$titleId", false)

    /** The pref that holds [base] for the game: its own while it has [ownScope], else the shared one. */
    fun scopedKey(prefs: SharedPreferences, titleId: String, base: String): String =
        if (ownScope(prefs, titleId)) "${base}_$titleId" else base

    /**
     * Gives the game controls of its own, or puts it back on the shared ones. Its own start as the shared ones and
     * are kept while it is back on those.
     */
    fun setOwnScope(prefs: SharedPreferences, titleId: String, own: Boolean) {
        val edit = prefs.edit().putBoolean("controls_own_$titleId", own)
        val bases = listOf(KEY_MAP, KEY_LAYOUT, InputSettings.KEY)
        if (own && bases.none { prefs.contains("${it}_$titleId") }) {
            for (base in bases) edit.putString("${base}_$titleId", prefs.getString(base, null))
        }
        edit.apply()
    }

    /** Saved map ("keycode:bit,...") or the Xbox-mode default, plus the fixed keys. */
    fun load(prefs: SharedPreferences, titleId: String = ""): Map<Int, Int> =
        FIXED + (parse(prefs.getString(scopedKey(prefs, titleId, KEY_MAP), null)) ?: thorDefaults(nintendo = false))

    fun parse(s: String?): Map<Int, Int>? = s?.split(',')?.mapNotNull { pair ->
        val kb = pair.split(':')
        val key = kb.getOrNull(0)?.toIntOrNull() ?: return@mapNotNull null
        val bit = kb.getOrNull(1)?.toIntOrNull() ?: return@mapNotNull null
        key to bit
    }?.toMap()

    fun encode(map: Map<Int, Int>): String = map.entries.joinToString(",") { "${it.key}:${it.value}" }

    /** [map] with [keyCode] bound to [bit]; the key's old binding and the bit's old key are dropped. */
    fun rebound(map: Map<Int, Int>, bit: Int, keyCode: Int): Map<Int, Int> =
        cleared(map, bit).filterKeys { it != keyCode } + (keyCode to bit)

    /** [map] with nothing bound to [target]. */
    fun cleared(map: Map<Int, Int>, target: Int): Map<Int, Int> =
        (map - FIXED.keys).filter { (key, bit) -> key >= COMBO_KEYS || bit != target }

    /** The buttons [AppAction.COMBO] presses, as HID bits. */
    fun combo(map: Map<Int, Int>): Set<Int> = map.filterKeys { it >= COMBO_KEYS }.values.filter { it in 0..15 }.toSet()

    fun withCombo(map: Map<Int, Int>, bits: Set<Int>): Map<Int, Int> =
        (map - FIXED.keys).filterKeys { it < COMBO_KEYS } + bits.associateBy { COMBO_KEYS + it }

    /** The buttons of [layout], with the shortcuts and the combo of [map] where they don't get in its way. */
    fun relaid(map: Map<Int, Int>, layout: Map<Int, Int>): Map<Int, Int> {
        val buttons = layout.filterValues { it < 16 }
        return map.filter { (key, target) -> key !in FIXED && key !in buttons && (key >= COMBO_KEYS || target >= 32) } + buttons
    }

    /** [map] with A and B, and X and Y, the other way round. */
    fun faceSwapped(map: Map<Int, Int>): Map<Int, Int> {
        val other = mapOf(0 to 1, 1 to 0, 10 to 11, 11 to 10)
        return (map - FIXED.keys).mapValues { (key, target) -> if (key >= COMBO_KEYS) target else other[target] ?: target }
    }

    /** "Nintendo", "Xbox", "Custom" or null when never configured. */
    fun layoutName(prefs: SharedPreferences, titleId: String = ""): String? =
        prefs.getString(scopedKey(prefs, titleId, KEY_LAYOUT), null)

    /** One-shot: every button for the detected Thor button mode. */
    fun applyThor(prefs: SharedPreferences, titleId: String, nintendo: Boolean) =
        save(prefs, titleId, relaid(load(prefs, titleId), thorDefaults(nintendo)), if (nintendo) "Nintendo" else "Xbox")

    fun rebind(prefs: SharedPreferences, titleId: String, target: Int, keyCode: Int) =
        save(prefs, titleId, rebound(load(prefs, titleId), target, keyCode), "Custom")

    fun clear(prefs: SharedPreferences, titleId: String, target: Int) =
        save(prefs, titleId, cleared(load(prefs, titleId), target), "Custom")

    /** Keeps the layout's name: no button changes. */
    fun setCombo(prefs: SharedPreferences, titleId: String, bits: Set<Int>) =
        save(prefs, titleId, withCombo(load(prefs, titleId), bits), layoutName(prefs, titleId))

    fun swapFaceButtons(prefs: SharedPreferences, titleId: String) =
        save(prefs, titleId, faceSwapped(load(prefs, titleId)), "Custom")

    /** Every button and stick setting back to the default. */
    fun reset(prefs: SharedPreferences, titleId: String) {
        val edit = prefs.edit()
        for (base in listOf(KEY_MAP, KEY_LAYOUT, InputSettings.KEY)) edit.remove(scopedKey(prefs, titleId, base))
        edit.apply()
    }

    /** Key currently bound to [bit] (first match), for labels and panel navigation. */
    fun keyFor(map: Map<Int, Int>, bit: Int): Int? =
        map.entries.firstOrNull { it.value == bit && it.key !in FIXED && it.key < COMBO_KEYS }?.key

    /** What the menus call the button of the device. */
    fun keyLabel(keyCode: Int?): String = when (keyCode) {
        null -> "Nothing"
        KeyEvent.KEYCODE_BUTTON_THUMBL -> "Left stick press"
        KeyEvent.KEYCODE_BUTTON_THUMBR -> "Right stick press"
        else -> KeyEvent.keyCodeToString(keyCode).removePrefix("KEYCODE_").removePrefix("BUTTON_")
            .replace('_', ' ').lowercase().replaceFirstChar(Char::uppercase)
    }

    fun isFixed(keyCode: Int) = keyCode in FIXED

    private fun save(prefs: SharedPreferences, titleId: String, map: Map<Int, Int>, layout: String?) {
        prefs.edit()
            .putString(scopedKey(prefs, titleId, KEY_MAP), encode(map))
            .putString(scopedKey(prefs, titleId, KEY_LAYOUT), layout)
            .apply()
    }
}
