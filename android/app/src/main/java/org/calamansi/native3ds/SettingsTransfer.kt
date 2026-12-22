package org.calamansi.native3ds

import android.content.SharedPreferences
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.settings.OldKeys
import org.calamansi.native3ds.settings.Place
import org.calamansi.native3ds.settings.Row
import org.calamansi.native3ds.settings.Scope
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.SettingsTable
import org.calamansi.native3ds.settings.Use
import org.calamansi.native3ds.settings.Way
import org.calamansi.native3ds.ui.Seams
import org.json.JSONException
import org.json.JSONObject

/**
 * The player's settings, global and per game, as one JSON file. A file to import is not trusted: only the settings
 * listed here with a valid value are taken, and one bad entry refuses the whole file. Drivers, dump paths, Miis,
 * Save Sync and who this console is to others belong to one device and are never part of it.
 */
object SettingsTransfer {
    const val MAX_BYTES = 1 shl 20
    private const val FORMAT = "calamansi-native-settings"
    /** 1: before the settings for all games and for Docked; read as [OldKeys] reads what the app itself kept then. */
    private const val VERSION = 2

    private fun ints(range: IntRange): (Any?) -> Boolean = { it is Int && it in range }
    private val flag: (Any?) -> Boolean = { it is Boolean }
    private fun oneOf(values: IntArray): (Any?) -> Boolean = { it is Int && it in values }
    private fun text(check: (String) -> Boolean): (Any?) -> Boolean = { it is String && check(it) }

    /** Text whose reader falls back to a default for what it does not know, so only its size is held to anything. */
    private val lenient = text { it.length <= 4096 && it.none(Char::isISOControl) }
    private val controlsMap = text { map ->
        map.isNotEmpty() && map.split(',').all { pair ->
            val target = pair.substringAfter(':', "").toIntOrNull()
            pair.matches(Regex("[0-9]{1,4}:[0-9]{1,2}")) && (target in 0..15 || target?.let(AppAction::of) != null)
        }
    }
    private val controlsLayout = text { it in setOf("Nintendo", "Xbox", "Custom") }

    /** Settings that are not one value of a row, or that files of earlier versions have with other values. */
    private val GLOBAL: Map<String, (Any?) -> Boolean> = mapOf(
        "hud_mode" to ints(0..3),
        "device_bar" to ints(0..1),
        "fast_forward_mode" to ints(0..1),
        "audio_volume" to ints(0..100),
        "audio_muted" to flag,
        "audio_low_latency" to flag,
        "microphone" to flag,
        "controls_map" to controlsMap,
        "controls_layout" to controlsLayout,
        InputSettings.KEY to lenient,
        ControlsTab.KEY_PAUSE_BUTTON to flag,
        TouchLayout.KEY_MODE to ints(TouchLayout.MODE_AUTO..TouchLayout.MODE_OFF),
        "touch_opacity" to ints(TouchLayout.OPACITIES.min()..TouchLayout.OPACITIES.max()),
        "touch_haptics" to flag,
        "touch_preset_upright" to lenient,
        "touch_preset_sideways" to lenient,
        "touch_places_upright" to lenient,
        "touch_places_sideways" to lenient,
        "touch_hidden_upright" to lenient,
        "touch_hidden_sideways" to lenient,
        AppUpdater.AT_START to flag,
        PlayerOptions.NAME to text { it.isNotBlank() && it.length <= PlayerOptions.MAX_NAME_LENGTH && it.none(Char::isISOControl) },
        PlayerOptions.BIRTH_MONTH to ints(1..12),
        PlayerOptions.BIRTH_DAY to ints(1..31),
        PlayerOptions.COUNTRY to { id -> id == PlayerOptions.AUTOMATIC_COUNTRY || (PlayerOptions.AMERICAS + PlayerOptions.EUROPE_AND_AUSTRALIA).any { it.first == id } },
        PlayerOptions.LANGUAGE to ints(PlayerOptions.LANGUAGES.indices),
        PlayerOptions.SOUND to ints(PlayerOptions.SOUND_OUTPUTS.indices),
    )

    /** Each followed by a game's key: its title ID, and for a ROM hack its own name after it. */
    private val PER_GAME: Map<String, (Any?) -> Boolean> = mapOf(
        "aa_" to ints(0..4),
        "swap_" to flag,
        ScreenSettings.prefKey("") to lenient,
        "speed_limit_" to oneOf(PaceControls.SPEEDS),
        "frame_cap_" to oneOf(PaceControls.FRAME_CAPS),
        "interpolate_" to ints(0..1),
        "fg_" to oneOf(FrameGeneration.MULTIPLIERS),
        "fg_flow_" to oneOf(FrameGeneration.FLOWS),
        "warm_hold_" to flag,
        "tu_sysmem_" to flag,
        "native60_" to ints(0..1),
        "start_skip_" to flag,
        "controls_own_" to flag,
        "controls_map_" to controlsMap,
        "controls_layout_" to controlsLayout,
        InputSettings.KEY + "_" to lenient,
        PlayerOptions.new3dsKey("") to flag,
        PlayerOptions.languageKey("") to ints(PlayerOptions.LANGUAGES.indices),
        PlayerOptions.regionKey("") to ints(PlayerOptions.REGIONS.indices),
        PlayerOptions.enhancementsKey("") to text { names -> names.isEmpty() || names.lines().let { it.size <= 32 && it.all { name -> name.length in 1..120 } } },
    )

    /** How a setting's value is checked, or null for a key that is not a setting to share. */
    private fun ruleFor(key: String): ((Any?) -> Boolean)? = GLOBAL[key]
        ?: PER_GAME.entries.firstOrNull { (prefix, _) -> gameOf(key, prefix) != null }?.value
        ?: tableRule(key)
        ?: tableRule(key.removePrefix(SettingsStore.DOCKED), docked = true).takeIf { key.startsWith(SettingsStore.DOCKED) }

    /** The game a key that starts with [prefix] is for, null when none is. */
    private fun gameOf(key: String, prefix: String): String? = key.removePrefix(prefix)
        .takeIf { key.startsWith(prefix) && GameKey.isKey(it) && it == GameKey.normalize(it) }

    /** Any other key a shared row of [SettingsTable] is kept under. */
    private fun tableRule(key: String, docked: Boolean = false): ((Any?) -> Boolean)? {
        if (key == SettingsStore.SCREENS || docked && gameOf(key, ScreenSettings.prefKey("")) != null) return lenient
        val row = SettingsTable.rows.firstOrNull { row ->
            val place = row.place as? Place.Pref
            place != null && row.shared && (row.docked || !docked) &&
                (row.scope != Scope.GAME && key == place.app || row.scope != Scope.APP && gameOf(key, place.key + "_") != null)
        } ?: return null
        return { value -> takes(row, value) }
    }

    /** A choice only emulation has is none in an app without it. */
    private fun takes(row: Row, value: Any?): Boolean {
        val read = row.read(value) ?: return false
        val option = row.options.firstOrNull { Row.same(it.value, read) }
        return Row.same(row.write(read), value) &&
            (option == null || Way.NATIVE in option.ways || row.native == Use.No || Seams.emulation.features().isNotEmpty())
    }

    /** The settings of [stored] that a game's profile and the console decide without: all of its own but the controls. */
    fun resettable(stored: Set<String>, tid: String): List<String> =
        stored.filter { it.endsWith("_$tid") && !it.startsWith("controls_") && ruleFor(it) != null }

    /** Gives the game back to its profile and the console. */
    fun resetGame(prefs: SharedPreferences, tid: String) =
        prefs.edit().apply { resettable(prefs.all.keys, tid).forEach(::remove) }.apply()

    /** What of the stored preferences goes in the file. */
    fun shared(stored: Map<String, *>): Map<String, Any?> = stored.filter { (key, value) -> ruleFor(key)?.invoke(value) == true }.toSortedMap()

    /** Throws for the first entry that is no setting or has no valid value. */
    fun validate(settings: Map<String, Any?>) {
        for ((key, value) in settings) {
            val valid = requireNotNull(ruleFor(key)) { "Unknown setting $key." }
            require(valid(value)) { "$key has no valid value." }
        }
        // the two are checked apart above; a day the month has not would be refused at every launch
        val month = settings[PlayerOptions.BIRTH_MONTH] as Int?
        val day = settings[PlayerOptions.BIRTH_DAY] as Int?
        require((month == null) == (day == null)) { "A birthday has a month and a day." }
        require(month == null || day == null || day <= PlayerOptions.daysIn(month)) { "There is no $month/$day." }
    }

    fun export(prefs: SharedPreferences): String = JSONObject()
        .put("format", FORMAT)
        .put("version", VERSION)
        .put("settings", JSONObject(shared(prefs.all)))
        .toString(2)

    /** Returns how many settings the file had. Nothing changes unless all of it is valid. */
    fun import(prefs: SharedPreferences, json: String): Int {
        val version: Int
        val settings = try {
            val root = JSONObject(json)
            require(root.optString("format") == FORMAT) { "This is not a Calamansi Native settings file." }
            version = root.optInt("version")
            require(version in 1..VERSION) { "This settings file is from another version of the app." }
            val entries = root.getJSONObject("settings")
            entries.keys().asSequence().associateWith { entries.get(it) }
        } catch (e: JSONException) {
            throw IllegalArgumentException("This is not a Calamansi Native settings file.", e)
        }
        validate(settings)
        val edit = prefs.edit()
        var kept: Map<String, Any?> = settings
        if (version == 1) {
            // its anti-aliasing said all there was to say about the upscaler
            for (key in settings.keys) if (key.startsWith("aa_")) edit.remove("upscaler_" + key.removePrefix("aa_"))
            kept = settings + OldKeys.changes(settings)
        }
        for ((key, value) in kept) {
            when (value) {
                null -> edit.remove(key)
                is Int -> edit.putInt(key, value)
                is Long -> edit.putLong(key, value)
                is Boolean -> edit.putBoolean(key, value)
                is String -> edit.putString(key, value)
            }
        }
        check(edit.commit()) { "The settings could not be saved." }
        return settings.size
    }
}
