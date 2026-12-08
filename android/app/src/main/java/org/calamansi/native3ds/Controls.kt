package org.calamansi.native3ds

import android.content.SharedPreferences
import android.view.KeyEvent

/**
 * Gamepad key -> 3DS HID bit map, stored in prefs. The default is the AYN Thor in Xbox mode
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
    )

    /** Saved map ("keycode:bit,...") or the Xbox-mode default, plus the fixed keys. */
    fun load(prefs: SharedPreferences): Map<Int, Int> =
        FIXED + (parse(prefs.getString(KEY_MAP, null)) ?: thorDefaults(nintendo = false))

    fun parse(s: String?): Map<Int, Int>? = s?.split(',')?.mapNotNull { pair ->
        val kb = pair.split(':')
        val key = kb.getOrNull(0)?.toIntOrNull() ?: return@mapNotNull null
        val bit = kb.getOrNull(1)?.toIntOrNull() ?: return@mapNotNull null
        key to bit
    }?.toMap()

    fun encode(map: Map<Int, Int>): String = map.entries.joinToString(",") { "${it.key}:${it.value}" }

    /** [map] with [keyCode] bound to [bit]; the key's old binding and the bit's old key are dropped. */
    fun rebound(map: Map<Int, Int>, bit: Int, keyCode: Int): Map<Int, Int> =
        (map - FIXED.keys).filter { (k, b) -> k != keyCode && b != bit } + (keyCode to bit)

    /** "Nintendo", "Xbox", "Custom" or null when never configured. */
    fun layoutName(prefs: SharedPreferences): String? = prefs.getString(KEY_LAYOUT, null)

    /** One-shot: replace the whole map for the detected Thor button mode. */
    fun applyThor(prefs: SharedPreferences, nintendo: Boolean) =
        save(prefs, thorDefaults(nintendo), if (nintendo) "Nintendo" else "Xbox")

    fun rebind(prefs: SharedPreferences, bit: Int, keyCode: Int) =
        save(prefs, rebound(load(prefs), bit, keyCode), "Custom")

    /** Key currently bound to [bit] (first match), for labels and panel navigation. */
    fun keyFor(map: Map<Int, Int>, bit: Int): Int? =
        map.entries.firstOrNull { it.value == bit && it.key !in FIXED }?.key

    fun keyLabel(keyCode: Int?): String =
        keyCode?.let { KeyEvent.keyCodeToString(it).removePrefix("KEYCODE_").removePrefix("BUTTON_") } ?: "Unbound"

    fun isFixed(keyCode: Int) = keyCode in FIXED

    private fun save(prefs: SharedPreferences, map: Map<Int, Int>, layout: String) {
        prefs.edit()
            .putString(KEY_MAP, encode(map))
            .putString(KEY_LAYOUT, layout)
            .apply()
    }
}
