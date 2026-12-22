package org.calamansi.native3ds.settings

import org.calamansi.native3ds.PlayerOptions
import java.util.Locale
import kotlin.math.abs
import kotlin.math.roundToInt

/** The two ways a game runs. */
enum class Way { NATIVE, EMULATION }

/** Who a value is for: all games, one game, or all games with a value of its own for each that wants one. */
enum class Scope { APP, GAME, BOTH }

/** When a change counts. [tag] is what the row says at its side while a game runs. */
enum class Applies(val tag: String? = null) {
    LIVE,
    /** It does its work when pressed. */
    AT_ONCE,
    NEXT_START("Next start"),
    /** The app itself has to start again. */
    NEXT_APP_START("Next app start"),
    LATER,
}

/** Whether native play can use a row. */
sealed interface Use {
    data object Now : Use
    data object No : Use

    /** From when part [part] of the work says so in its [org.calamansi.native3ds.ui.Part.ready]. Hidden until then. */
    data class Needs(val part: Int) : Use
}

/**
 * One choice of a list. [ways] are the ways of playing that can use it; the others leave it out. A choice that can't be
 * [picked] only names a state the player got to in another way.
 */
class Option(val value: Any, val name: String, val ways: Set<Way> = setOf(Way.NATIVE, Way.EMULATION), val picked: Boolean = true)

sealed interface Control {
    /** The value is a Boolean. */
    data object Toggle : Control

    /** The value is one [Option.value]. [picture]: shown as drawings of the choices. */
    class Choice(val picture: Boolean = false, val options: () -> List<Option>) : Control {
        constructor(options: List<Option>, picture: Boolean = false) : this(picture, { options })
    }

    /** The value is a Set of [Option.value]. */
    class Several(val options: List<Option>) : Control

    /** The value is an Int. Emulation may go further than native play. */
    class Slider(val range: IntRange, val step: Int, val emulation: IntRange = range, val say: (Int) -> String = { "$it %" }) : Control

    /** A number that is typed. The value is an Int. */
    class Number(val range: IntRange) : Control

    /** The value is a String of at most [most] letters. */
    class Text(val most: Int, val hint: String = "", val secret: Boolean = false) : Control

    /** A month and a day. The value is the Int month * 100 + day. */
    data object Birthday : Control

    /** A date and time. The value is a Long, seconds since 1970 as the console's clock shows them. */
    data object Moment : Control

    /** A page, a file or a button: `Seams.action(row.id)` does the work. [asks] is what a button asks first. */
    class Opens(val asks: String? = null) : Control
}

/** Where a row's value is kept. Without another file named it is in `calamansi_native_prefs`. */
sealed interface Place {
    data object Nowhere : Place

    /**
     * [app] for all games and `<key>_<title ID>` for one; with `tv_` in front for Docked. [number]: an on/off kept as
     * 0 or 1, as the runtime's switches have it.
     */
    class Pref(val key: String, val app: String = key, val number: Boolean = false) : Place

    /** One field of the JSON in `screens`, `screens_<title ID>`, `tv_screens` and `tv_screens_<title ID>`. [percent]: kept as a part of 1. */
    class Screens(val field: String, val percent: Boolean = false) : Place

    /** `<key>`, or `<key>_<title ID>` while the game has controls of its own (`Controls.ownScope`). */
    class Controls(val key: String) : Place

    /** One field of `controls_sticks`, kept as [Controls] is. No [field]: each choice of a [Control.Several] is a field. */
    class Sticks(val field: String? = null) : Place

    /** The month and the day, each with its own key. */
    class MonthDay(val month: String, val day: String) : Place

    /** The value of [key]; [old] still answers while it holds a value of its own from before the two were one. */
    class Merged(val key: String, val old: String) : Place

    /** In `calamansi_ui`, the toolkit's file: the text under [key], or for a [Control.Several] an "off" switch for each choice. */
    class Ui(val key: String? = null) : Place
}

/** One setting, as [SettingsTable] lists it. */
class Row(
    val id: String,
    val name: String,
    /** What it does, in one sentence. */
    val help: String,
    /** The section of Settings and the group in it. */
    val section: String,
    val group: String,
    /** The area of the game page that shows it. */
    val area: String?,
    /** The tab of the quick menu that shows it during a game. */
    val tab: String?,
    /** Its picture: `pi_<icon>` in the drawables. */
    val icon: String,
    val scope: Scope,
    val control: Control,
    val default: Any,
    val place: Place,
    val applies: Applies,
    /** Has a second value for Docked. */
    val docked: Boolean,
    /** What Docked has without a value of its own. Null: the same as Handheld. */
    val dockedDefault: Any?,
    val native: Use,
    /** False for a row whose value for all games only emulation can use. */
    val nativeAppWide: Boolean,
    /**
     * The settings the backend must read before the row is of use in emulation, by the names `nativeEmulationFeatures`
     * gives. Empty: the app does it itself. Null: emulation never can.
     */
    val emulation: Set<String>?,
    /** Other keys this row stands for: of the backend's own settings, or old ones of ours. */
    val covers: Set<String>,
    /** The switch of docs/env_switches.tsv a game's profile sets its tested default with. */
    val switch: String?,
    /** Goes in the settings file. False for what belongs to this one device. */
    val shared: Boolean,
    /** Shown only while one of these rows has one of these values; an empty set is any but its default. */
    val onlyWith: Map<String, Set<Any>>,
    /** The file of titles/<title ID>/overrides without which a game has nothing for this row to change. */
    val override: String?,
) {
    val options: List<Option>
        get() = when (control) {
            is Control.Choice -> control.options()
            is Control.Several -> control.options
            else -> emptyList()
        }

    /** The choices a game that runs [way] can use; those of both ways without one. */
    fun options(way: Way?): List<Option> = options.filter { way == null || way in it.ways }

    fun takes(value: Any?): Boolean = when (control) {
        Control.Toggle -> value is Boolean
        is Control.Choice -> options.any { same(it.value, value) }
        is Control.Several -> value is Set<*> && value.all { one -> options.any { it.value == one } }
        is Control.Slider -> value is Int && (value in control.range || value in control.emulation)
        is Control.Number -> value is Int && value in control.range
        is Control.Text -> value is String && value.length <= control.most && value.none(Char::isISOControl)
        Control.Birthday -> value is Int && value / 100 in 1..12 && value % 100 in 1..PlayerOptions.daysIn(value / 100)
        Control.Moment -> value is Long
        is Control.Opens -> value is String
    }

    /** What is kept, as a value of this row; null for nothing or something it does not take. */
    fun read(kept: Any?): Any? {
        val value = when {
            kept == null -> null
            control === Control.Toggle -> if (kept is Number) kept.toInt() != 0 else kept
            control is Control.Choice -> options.firstOrNull { same(it.value, kept) }?.value
            control is Control.Several && kept is String -> kept.split(',').filter(String::isNotEmpty).toSet()
            control === Control.Moment && kept is Number -> kept.toLong()
            kept is Number -> if ((place as? Place.Screens)?.percent == true) (kept.toDouble() * 100).roundToInt() else kept.toInt()
            else -> kept
        }
        return value.takeIf(::takes)
    }

    /** [value] as it is kept. */
    fun write(value: Any): Any = when {
        control === Control.Toggle && (place as? Place.Pref)?.number == true -> if (value as Boolean) 1 else 0
        value is Set<*> -> value.joinToString(",")
        (place as? Place.Screens)?.percent == true -> (value as Int) / 100.0
        else -> value
    }

    /** [value] in words. */
    fun say(value: Any): String = when (control) {
        Control.Toggle -> if (value == true) "On" else "Off"
        is Control.Choice -> options.firstOrNull { same(it.value, value) }?.name ?: value.toString()
        is Control.Several -> options.filter { it.value in (value as Set<*>) }.joinToString(", ") { it.name }.ifEmpty { "None" }
        is Control.Slider -> control.say(value as Int)
        is Control.Text -> if (control.secret && value != "") "Set" else value.toString()
        Control.Birthday -> java.time.MonthDay.of(value as Int / 100, value % 100)
            .format(java.time.format.DateTimeFormatter.ofPattern("d MMMM", Locale.ENGLISH))
        Control.Moment -> java.time.LocalDateTime.ofEpochSecond(value as Long, 0, java.time.ZoneOffset.UTC)
            .format(java.time.format.DateTimeFormatter.ofPattern("d MMMM yyyy, HH:mm", Locale.ENGLISH))
        else -> value.toString()
    }

    companion object {
        /** Whole numbers come back from JSON as an Int, and a Float never is what was typed. */
        fun same(a: Any?, b: Any?): Boolean =
            if (a is Number && b is Number) abs(a.toDouble() - b.toDouble()) < 0.001 else a == b
    }
}
