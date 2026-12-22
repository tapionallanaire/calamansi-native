package org.calamansi.native3ds

import android.content.SharedPreferences
import org.json.JSONArray
import org.json.JSONObject
import java.util.Locale

/**
 * The console's own settings, the same for every game, and the choices a game has over its profile.
 * Every key here is also a row of [SettingsTransfer].
 */
object PlayerOptions {
    const val NAME = "console_name"
    const val BIRTH_MONTH = "console_birth_month"
    const val BIRTH_DAY = "console_birth_day"
    const val COUNTRY = "console_country"
    const val LANGUAGE = "console_language"
    const val SOUND = "console_sound"
    const val MII = "console_mii"

    const val DEFAULT_NAME = "Cal"
    const val MAX_NAME_LENGTH = 10
    const val AUTOMATIC_COUNTRY = 0
    private const val ENGLISH = 1
    private const val STEREO = 1

    /** By the 3DS's language number. */
    val LANGUAGES = listOf(
        "Japanese", "English", "French", "German", "Italian", "Spanish", "Chinese (Simplified)",
        "Korean", "Dutch", "Portuguese", "Russian", "Chinese (Traditional)",
    )
    /** By the 3DS's sound output number. */
    val SOUND_OUTPUTS = listOf("Mono", "Stereo", "Surround")
    /** By the 3DS's region number. */
    val REGIONS = listOf("Japan", "USA", "Europe", "Australia", "China", "Korea", "Taiwan")
    private val DAYS = intArrayOf(31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31)

    fun daysIn(month: Int): Int = DAYS[month - 1]

    /** The 3DS's country numbers run on from the first of each region: number to ISO code. */
    val AMERICAS: List<Pair<Int, String>> = countries(
        8,
        "AIAGARAWBSBBBZBOBRVGCAKYCLCOCRDMDOECSVGFGDGPGTGYHTHNJMMQMXMSANNIPAPYPEKNLCVCSRTTTCUSUYVIVE",
    )
    val EUROPE_AND_AUSTRALIA: List<Pair<Int, String>> = countries(
        64,
        "ALAUATBEBABWBGHRCYCZDKEEFIFRDEGRHUISIEITLVLSLILTLUMKMTMEMZNANLNZNOPLPTRORURSSKSIZAESSZSECHTRGBZMZWAZMRMLNETDSDERDJSOADGIGGIMJEMC",
    )

    private fun countries(first: Int, codes: String) = codes.chunked(2).mapIndexed { i, code -> first + i to code }

    fun countryName(id: Int): String =
        (AMERICAS + EUROPE_AND_AUSTRALIA).firstOrNull { it.first == id }?.let { displayCountry(it.second) } ?: "Automatic"

    fun displayCountry(code: String): String = Locale("", code).getDisplayCountry(Locale.ENGLISH)

    fun enhancementsKey(tid: String) = "enhancements_$tid"
    fun new3dsKey(tid: String) = "new3ds_$tid"
    fun languageKey(tid: String) = "language_$tid"
    fun regionKey(tid: String) = "region_$tid"

    fun name(prefs: SharedPreferences): String = prefs.getString(NAME, DEFAULT_NAME) ?: DEFAULT_NAME
    fun birthMonth(prefs: SharedPreferences): Int = prefs.getInt(BIRTH_MONTH, 1).coerceIn(1, 12)
    fun birthDay(prefs: SharedPreferences): Int = prefs.getInt(BIRTH_DAY, 1).coerceIn(1, daysIn(birthMonth(prefs)))
    fun country(prefs: SharedPreferences): Int = prefs.getInt(COUNTRY, AUTOMATIC_COUNTRY)
    fun language(prefs: SharedPreferences): Int = prefs.getInt(LANGUAGE, ENGLISH)
    fun sound(prefs: SharedPreferences): Int = prefs.getInt(SOUND, STEREO)
    fun mii(prefs: SharedPreferences): String = prefs.getString(MII, "") ?: ""

    /** The game's own choices, or null where it has none. */
    fun gameLanguage(prefs: SharedPreferences, tid: String): Int? = prefs.optInt(languageKey(tid))
    fun gameRegion(prefs: SharedPreferences, tid: String): Int? = prefs.optInt(regionKey(tid))
    fun gameNew3ds(prefs: SharedPreferences, tid: String): Boolean? =
        new3dsKey(tid).let { if (prefs.contains(it)) prefs.getBoolean(it, true) else null }

    private fun SharedPreferences.optInt(key: String): Int? = if (contains(key)) getInt(key, 0) else null

    /** Gives the game back to its profile and the console. */
    fun resetGame(edit: SharedPreferences.Editor, tid: String): SharedPreferences.Editor =
        edit.remove(enhancementsKey(tid)).remove(new3dsKey(tid)).remove(languageKey(tid)).remove(regionKey(tid))

    /** For [OptionsBridge.nativeSetLaunchOptions] (options.rs PlayerOptions). */
    fun launchJson(prefs: SharedPreferences, tid: String): String = JSONObject()
        .put("username", name(prefs))
        .put("birth_month", birthMonth(prefs))
        .put("birth_day", birthDay(prefs))
        .put("country", country(prefs))
        .put("language", gameLanguage(prefs, tid) ?: language(prefs))
        .put("sound_output", sound(prefs))
        .put("mii", mii(prefs))
        .put("region", gameRegion(prefs, tid) ?: JSONObject.NULL)
        .put("new_3ds", gameNew3ds(prefs, tid) ?: JSONObject.NULL)
        .put(
            "enhancements",
            prefs.getString(enhancementsKey(tid), null)?.let { names -> JSONArray(names.lines().filter { it.isNotEmpty() }) }
                ?: JSONObject.NULL,
        )
        .toString()
}
