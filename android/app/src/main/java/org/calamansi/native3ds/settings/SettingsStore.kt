package org.calamansi.native3ds.settings

import android.content.Context
import android.content.SharedPreferences
import org.calamansi.native3ds.Controls
import org.calamansi.native3ds.InputSettings
import org.calamansi.native3ds.NativeBridge
import org.calamansi.native3ds.PlayerOptions
import org.calamansi.native3ds.ScreenSettings
import org.calamansi.native3ds.appPrefs
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.content.RomHacks
import org.calamansi.native3ds.ui.Seams
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject

/** Where a value comes from. */
enum class Origin {
    /** The game's own. */
    OWN,
    /** Set for all games. */
    APP_WIDE,
    /** The game's profile. */
    TESTED,
    DEFAULT,
}

/**
 * Reads and writes the values of [SettingsTable]'s rows. The first of these that has one is the value: the game's own,
 * the one for all games, the tested default of the game's profile, the table's default. With Docked in use the game's
 * docked one and the docked one for all games come before them.
 *
 * `tid` is a game's key (`GameKey`: a title ID, or a ROM hack's), null for the settings of all games. `docked` is which
 * of the two sets a row with [Row.docked] is asked for; the others have one set and don't look at it.
 *
 * Ask [of] again for each use and don't keep it: the launcher and the game write the same file (see [appPrefs]).
 */
class SettingsStore(
    private val prefs: SharedPreferences,
    private val ui: SharedPreferences,
    /** The tested defaults of a game, by switch. */
    private val tested: (tid: String) -> Map<String, String>,
) {
    companion object {
        const val DOCKED = "tv_"
        const val SCREENS = "screens"

        fun of(context: Context) = SettingsStore(
            appPrefs(context),
            context.getSharedPreferences("calamansi_ui", Context.MODE_PRIVATE),
        ) { tid ->
            TestedDefaults.of(tid).let { if (RomHacks.old3ds(context, tid)) it + ("CALAMANSI_NEW_3DS" to "0") else it }
        }

        private const val AA = "aa"
        private const val UPSCALER = "upscaler"
        private val FXAA = 1..2
        private val SHARP_PIXELS = 1..2
    }

    /** A place on the way down: whose value, in which set. */
    private class Level(val tid: String?, val docked: Boolean)

    private fun levels(row: Row, tid: String?, docked: Boolean): List<Level> {
        val whose = listOfNotNull(tid.takeIf { row.scope != Scope.APP }).map<String, String?> { it } + if (row.scope == Scope.GAME) emptyList() else listOf(null)
        val handheld = whose.map { Level(it, false) }
        if (!docked || !row.docked) return handheld
        return whose.map { Level(it, true) } + if (row.dockedDefault == null) handheld else emptyList()
    }

    private class Found(val value: Any, val origin: Origin, val rank: Int)

    private fun look(row: Row, tid: String?, docked: Boolean, skip: Int = 0): Found {
        val levels = levels(row, tid, docked)
        for (i in skip until levels.size) {
            kept(row, levels[i])?.let { return Found(it, if (levels[i].tid != null) Origin.OWN else Origin.APP_WIDE, i) }
        }
        if (docked && row.docked && row.dockedDefault != null) return Found(row.dockedDefault, Origin.DEFAULT, levels.size + 1)
        if (tid != null && row.switch != null) {
            tested(tid)[row.switch]?.let { row.read(it.toIntOrNull() ?: it) }?.let { return Found(it, Origin.TESTED, levels.size) }
        }
        return Found(row.default, Origin.DEFAULT, levels.size + 1)
    }

    /** The value in use. */
    fun value(row: Row, tid: String? = null, docked: Boolean = false): Any {
        val found = look(row, tid, docked)
        return if (beaten(row, found, tid, docked)) row.default else found.value
    }

    fun value(id: String, tid: String? = null, docked: Boolean = false): Any = value(SettingsTable[id], tid, docked)
    fun on(id: String, tid: String? = null, docked: Boolean = false): Boolean = value(id, tid, docked) == true
    fun number(id: String, tid: String? = null, docked: Boolean = false): Int = value(id, tid, docked) as Int

    fun origin(row: Row, tid: String?, docked: Boolean): Origin = look(row, tid, docked).origin

    /** Whether there is a value at exactly this level, which `set(..., null)` would take away. */
    fun isSet(row: Row, tid: String?, docked: Boolean): Boolean = levels(row, tid, docked).firstOrNull()
        ?.let { it.tid == tid.takeIf { _ -> row.scope != Scope.APP } && kept(row, it) != null } == true

    /** What the value would be without one at this level: what "Same as Settings" and "Same as Handheld" stand for. */
    fun inherited(row: Row, tid: String?, docked: Boolean): Any = look(row, tid, docked, skip = 1).value

    fun inheritedOrigin(row: Row, tid: String?, docked: Boolean): Origin = look(row, tid, docked, skip = 1).origin

    /** Sets the value for one game, or with a null [tid] for all; a null [value] goes back to the level above. */
    fun set(row: Row, tid: String?, docked: Boolean, value: Any?) {
        require(value == null || row.takes(value)) { "${row.id} does not take $value" }
        val whose = tid.takeIf { row.scope != Scope.APP }
        require(whose != null || row.scope != Scope.GAME) { "${row.id} is a game's own" }
        put(row, Level(whose, docked && row.docked), value)
        // the renderer has one mode for both until part 6 splits it: choosing one turns the other off
        val other = when {
            row.id == UPSCALER && value in SHARP_PIXELS -> AA
            row.id == AA && value in FXAA -> UPSCALER
            else -> return
        }
        if (value(other, tid, docked) in 1..2) put(SettingsTable[other], Level(whose, docked), 0)
    }

    /** FXAA and the Sharp and Pixels upscalers can't both draw; the one set closer to the game does. */
    private fun beaten(row: Row, found: Found, tid: String?, docked: Boolean): Boolean {
        val other = when {
            row.id == AA && found.value in FXAA -> look(SettingsTable[UPSCALER], tid, docked).takeIf { it.value in SHARP_PIXELS }
            row.id == UPSCALER && found.value in SHARP_PIXELS -> look(SettingsTable[AA], tid, docked).takeIf { it.value in FXAA }
            else -> null
        } ?: return false
        return if (row.id == AA) other.rank <= found.rank else other.rank < found.rank
    }

    // ---- where a value is kept ----

    private fun kept(row: Row, level: Level): Any? = row.read(
        when (val place = row.place) {
            Place.Nowhere -> null
            is Place.Pref -> raw(key(place, level))
            is Place.Screens -> screensAt(level)?.opt(place.field)
            is Place.Controls -> controls(level)?.let { raw(it(place.key)) }
            is Place.Sticks -> controls(level)?.let { key -> raw(key(InputSettings.KEY)) as? String }?.let { sticks(it, row, place) }
            is Place.MonthDay -> if (raw(place.month) == null) null else PlayerOptions.birthMonth(prefs) * 100 + PlayerOptions.birthDay(prefs)
            is Place.Merged -> (raw(place.old) as? String)?.ifBlank { null } ?: raw(place.key)
            is Place.Ui -> if (place.key != null) ui.getString(place.key, null) else row.options.map { it.value }.filter { !ui.getBoolean(it as String, false) }.toSet()
        },
    )

    private fun put(row: Row, level: Level, value: Any?) {
        val edit = prefs.edit()
        when (val place = row.place) {
            Place.Nowhere -> error("${row.id} keeps no value")
            is Place.Pref -> when {
                place.key == "controls_own" -> return Controls.setOwnScope(prefs, level.tid!!, value == true)
                else -> edit.keep(key(place, level), value?.let(row::write))
            }
            is Place.Screens -> {
                val json = screensAt(level) ?: JSONObject()
                if (value == null) json.remove(place.field) else json.put(place.field, row.write(value))
                edit.keep(screensKey(level), json.toString().takeIf { json.length() > 0 })
            }
            is Place.Controls, is Place.Sticks -> return putControls(row, level.tid.orEmpty(), value)
            is Place.MonthDay -> {
                edit.keep(place.month, (value as Int?)?.div(100))
                edit.keep(place.day, value?.rem(100))
            }
            is Place.Merged -> edit.remove(place.old).keep(place.key, value)
            is Place.Ui -> {
                val file = ui.edit()
                if (place.key != null) file.keep(place.key, value)
                else for (option in row.options) file.putBoolean(option.value as String, value != null && option.value !in value as Set<*>)
                return file.apply()
            }
        }
        edit.apply()
    }

    /** A game has all of its controls or none, so a change to one gives it all, starting as the shared ones. */
    private fun putControls(row: Row, tid: String, value: Any?) {
        if (tid.isNotEmpty() && !Controls.ownScope(prefs, tid)) {
            if (value == null) return
            Controls.setOwnScope(prefs, tid, true)
        }
        val wanted = value ?: if (tid.isEmpty()) row.default else value(row)
        val place = row.place
        if (place is Place.Sticks) {
            val key = Controls.scopedKey(prefs, tid, InputSettings.KEY)
            val fields = InputSettings.parse(prefs.getString(key, null)).encode().split(';').associate { it.substringBefore('=') to it.substringAfter('=') }.toMutableMap()
            fun text(v: Any) = when (v) { true -> "1"; false -> "0"; else -> v.toString() }
            if (place.field != null) fields[place.field] = text(wanted) else for (option in row.options) fields[option.value as String] = text(option.value in wanted as Set<*>)
            prefs.edit().putString(key, InputSettings.parse(fields.entries.joinToString(";") { "${it.key}=${it.value}" }).encode()).apply()
        } else if (row.id == "button_layout" && wanted != "Custom") {
            Controls.applyThor(prefs, tid, nintendo = wanted == "Nintendo")
        }
    }

    private fun sticks(saved: String, row: Row, place: Place.Sticks): Any? {
        val fields = InputSettings.parse(saved).encode().split(';').associate { it.substringBefore('=') to it.substringAfter('=') }
        if (place.field == null) return row.options.map { it.value }.filter { fields[it] == "1" }.toSet()
        val number = fields[place.field]?.toFloatOrNull() ?: return null
        if (row.control === Control.Toggle) return number == 1f
        // an odd one from a settings file shows as the choice next to it
        return row.options.minByOrNull { kotlin.math.abs((it.value as Number).toFloat() - number) }?.value
    }

    private fun key(place: Place.Pref, level: Level) =
        (if (level.docked) DOCKED else "") + (level.tid?.let { "${place.key}_$it" } ?: place.app)

    private fun screensKey(level: Level) = (if (level.docked) DOCKED else "") + SCREENS + level.tid?.let { "_$it" }.orEmpty()

    private fun screensAt(level: Level): JSONObject? = (raw(screensKey(level)) as? String)?.let {
        try {
            JSONObject(it)
        } catch (_: JSONException) {
            null
        }
    }

    /** The key a controls pref has at this level, null while the game goes by the shared ones. */
    private fun controls(level: Level): ((String) -> String)? = when {
        level.tid == null -> { base -> base }
        Controls.ownScope(prefs, level.tid) -> { base -> "${base}_${level.tid}" }
        else -> null
    }

    private fun raw(key: String): Any? = if (prefs.contains(key)) prefs.all[key] else null

    private fun SharedPreferences.Editor.keep(key: String, value: Any?): SharedPreferences.Editor = when (value) {
        null -> remove(key)
        is Int -> putInt(key, value)
        is Long -> putLong(key, value)
        is Boolean -> putBoolean(key, value)
        else -> putString(key, value.toString())
    }

    // ---- what a page shows ----

    /**
     * Whether a row is of use: the way of playing can use it and the game has what it changes. [way] is how the game
     * runs; null in Settings, where one of the two is enough.
     */
    fun usable(row: Row, tid: String?, way: Way?): Boolean = when (way) {
        Way.NATIVE -> native(row, tid)
        Way.EMULATION -> emulation(row)
        null -> native(row, tid) || emulation(row)
    } && (row.scope != Scope.GAME || tid != null) && (row.override == null || tid != null && "override:${row.override}" in tested(tid))

    /** Whether the row it belongs to has the value it is for. */
    fun wanted(row: Row, tid: String?, docked: Boolean): Boolean = row.onlyWith.isEmpty() || row.onlyWith.any { (id, values) ->
        val other = SettingsTable[id]
        val now = value(other, tid, docked)
        if (values.isEmpty()) !Row.same(now, other.default) else values.any { Row.same(it, now) }
    }

    /** Whether a page has this row now. */
    fun shows(row: Row, tid: String?, docked: Boolean, way: Way?): Boolean = usable(row, tid, way) && wanted(row, tid, docked)

    fun native(row: Row, tid: String?): Boolean = (tid != null || row.nativeAppWide) && when (val use = row.native) {
        Use.Now -> true
        Use.No -> false
        is Use.Needs -> Seams.ready(row.id)
    }

    fun emulation(row: Row): Boolean = Seams.emulation.features().let { row.emulation != null && it.isNotEmpty() && it.containsAll(row.emulation) }

    // ---- values as the game takes them ----

    /** Which set of picture settings a game uses now. */
    fun docked(tid: String): Boolean = when (number("dock_mode", tid)) {
        1 -> false
        2 -> true
        else -> Seams.displays.docked()
    }

    /** `nativeSetResScale`: native play goes to 4x, and has no Match the screen. */
    fun nativeScale(tid: String, docked: Boolean = false): Int = number("scale", tid, docked).let { if (it in 1..4) it else 4 }

    /** `nativeSetAntiAliasing`: 0 to 2 for FXAA, 3 for the Sharp upscaler and 4 for Pixels. */
    fun pictureMode(tid: String, docked: Boolean = false): Int = when (val upscaler = number(UPSCALER, tid, docked)) {
        1, 2 -> upscaler + 2
        else -> number(AA, tid, docked).takeIf { it in FXAA } ?: 0
    }

    fun setPictureMode(tid: String, docked: Boolean, mode: Int) {
        set(SettingsTable[UPSCALER], tid, docked, if (mode in 3..4) mode - 2 else 0)
        set(SettingsTable[AA], tid, docked, if (mode in FXAA) mode else 0)
    }

    /** Every row kept in `screens`, for `nativeSetScreens`. */
    fun screens(tid: String, docked: Boolean = false): ScreenSettings = ScreenSettings.from(
        SettingsTable.rows.filter { it.place is Place.Screens }.associate { (it.place as Place.Screens).field to it.write(value(it, tid, docked)) },
    )

    /** Keeps what [changed] has other than the game has now. */
    fun setScreens(tid: String, docked: Boolean, changed: ScreenSettings) {
        for (option in ScreenSettings.ALL) {
            val row = SettingsTable.rows.first { (it.place as? Place.Screens)?.field == option.key }
            val value = row.read(changed[option]) ?: continue
            if (value != value(row, tid, docked)) set(row, tid, docked, value)
        }
    }
}

/** The tested defaults of the games' profiles, by the switch each sets; `override:<file>` for each of a game's own code changes. */
object TestedDefaults {
    private val all: Map<String, Map<String, String>> by lazy { read(NativeBridge.nativeGetSupportedTitlesJson()) }

    fun of(tid: String): Map<String, String> = all[GameKey.programId(tid)].orEmpty()

    fun read(titles: String): Map<String, Map<String, String>> {
        val list = JSONArray(titles)
        return (0 until list.length()).map(list::getJSONObject).associate { title ->
            val out = HashMap<String, String>()
            title.optJSONArray("env_overrides")?.let { env ->
                for (i in 0 until env.length()) env.getJSONArray(i).let { out[it.getString(0)] = it.getString(1) }
            }
            out["CALAMANSI_RES_SCALE"] = title.optInt("default_res_scale", 2).toString()
            // 3 and 4 are the Sharp and Pixels upscalers, which no profile has as its default
            out["CALAMANSI_AA"] = title.optInt("default_anti_aliasing", 0).toString()
            out["CALAMANSI_SWAP_SCREENS"] = if (title.optBoolean("default_swap_screen")) "1" else "0"
            out["CALAMANSI_TEXTURE_PACKS"] = if (title.optBoolean("default_texture_packs", true)) "1" else "0"
            if (!title.isNull("new_3ds")) out["CALAMANSI_NEW_3DS"] = if (title.optBoolean("new_3ds")) "1" else "0"
            title.optJSONArray("overrides")?.let { files -> for (i in 0 until files.length()) out["override:${files.getString(i)}"] = "1" }
            title.getString("title_id_hex").uppercase(java.util.Locale.ROOT) to out
        }
    }
}
