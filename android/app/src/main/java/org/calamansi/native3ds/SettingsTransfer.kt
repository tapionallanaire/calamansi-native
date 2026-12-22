package org.calamansi.native3ds

import android.content.SharedPreferences
import org.json.JSONException
import org.json.JSONObject

/**
 * The player's settings, global and per game, as one JSON file. A file to import is not trusted: only the settings
 * listed here with a valid value are taken, and one bad entry refuses the whole file. Drivers, dump paths, Miis and
 * Save Sync belong to one device and are never part of it.
 */
object SettingsTransfer {
    const val MAX_BYTES = 1 shl 20
    private const val FORMAT = "calamansi-native-settings"
    private const val VERSION = 1

    private fun ints(range: IntRange): (Any?) -> Boolean = { it is Int && it in range }
    private val flag: (Any?) -> Boolean = { it is Boolean }
    private fun text(check: (String) -> Boolean): (Any?) -> Boolean = { it is String && check(it) }

    private val GLOBAL: Map<String, (Any?) -> Boolean> = mapOf(
        "hud_mode" to ints(0..2),
        "controls_map" to text { map ->
            map.isNotEmpty() && map.split(',').all { it.matches(Regex("[0-9]{1,4}:([0-9]|1[0-5])")) }
        },
        "controls_layout" to text { it in setOf("Nintendo", "Xbox", "Custom") },
        PlayerOptions.NAME to text { it.isNotBlank() && it.length <= PlayerOptions.MAX_NAME_LENGTH && it.none(Char::isISOControl) },
        PlayerOptions.BIRTH_MONTH to ints(1..12),
        PlayerOptions.BIRTH_DAY to ints(1..31),
        PlayerOptions.COUNTRY to { id -> id == PlayerOptions.AUTOMATIC_COUNTRY || (PlayerOptions.AMERICAS + PlayerOptions.EUROPE_AND_AUSTRALIA).any { it.first == id } },
        PlayerOptions.LANGUAGE to ints(PlayerOptions.LANGUAGES.indices),
        PlayerOptions.SOUND to ints(PlayerOptions.SOUND_OUTPUTS.indices),
    )

    /** Each followed by a title ID. */
    private val PER_GAME: Map<String, (Any?) -> Boolean> = mapOf(
        "scale_" to ints(1..4),
        "aa_" to ints(0..4),
        "swap_" to flag,
        PlayerOptions.new3dsKey("") to flag,
        PlayerOptions.languageKey("") to ints(PlayerOptions.LANGUAGES.indices),
        PlayerOptions.regionKey("") to ints(PlayerOptions.REGIONS.indices),
        PlayerOptions.enhancementsKey("") to text { names -> names.isEmpty() || names.lines().let { it.size <= 32 && it.all { name -> name.length in 1..120 } } },
    )
    private val TITLE_ID = Regex("[0-9A-F]{16}")

    /** How a setting's value is checked, or null for a key that is not a setting to share. */
    private fun ruleFor(key: String): ((Any?) -> Boolean)? = GLOBAL[key]
        ?: PER_GAME.entries.firstOrNull { (prefix, _) -> key.startsWith(prefix) && key.removePrefix(prefix).matches(TITLE_ID) }?.value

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
        val settings = try {
            val root = JSONObject(json)
            require(root.optString("format") == FORMAT) { "This is not a Calamansi Native settings file." }
            require(root.optInt("version") == VERSION) { "This settings file is from another version of the app." }
            val entries = root.getJSONObject("settings")
            entries.keys().asSequence().associateWith { entries.get(it) }
        } catch (e: JSONException) {
            throw IllegalArgumentException("This is not a Calamansi Native settings file.", e)
        }
        validate(settings)
        val edit = prefs.edit()
        for ((key, value) in settings) {
            when (value) {
                is Int -> edit.putInt(key, value)
                is Boolean -> edit.putBoolean(key, value)
                is String -> edit.putString(key, value)
            }
        }
        check(edit.commit()) { "The settings could not be saved." }
        return settings.size
    }
}
