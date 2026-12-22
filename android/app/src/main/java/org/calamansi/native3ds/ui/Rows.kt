package org.calamansi.native3ds.ui

import android.app.Activity
import android.app.AlertDialog
import android.app.DatePickerDialog
import android.app.TimePickerDialog
import android.content.DialogInterface
import android.text.InputFilter
import android.text.InputType
import android.util.TypedValue
import android.view.View
import android.view.ViewGroup
import android.view.inputmethod.EditorInfo
import android.widget.EditText
import android.widget.LinearLayout
import org.calamansi.native3ds.PlayerOptions
import org.calamansi.native3ds.emulation.Emulation
import org.calamansi.native3ds.screens.LayoutPicture
import org.calamansi.native3ds.settings.Applies
import org.calamansi.native3ds.settings.Control
import org.calamansi.native3ds.settings.Origin
import org.calamansi.native3ds.settings.Place
import org.calamansi.native3ds.settings.Row
import org.calamansi.native3ds.settings.Scope
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.SettingsTable
import org.calamansi.native3ds.settings.Way
import java.time.LocalDateTime
import java.time.Month
import java.time.ZoneOffset
import java.time.format.TextStyle
import java.util.Locale
import kotlin.math.abs

/**
 * Draws rows of `SettingsTable` and changes their values. A page makes one of these, adds its groups and is done:
 *
 * ```
 * val rows = Rows(this, tid = null, docked = false, way = null)
 * for ((group, list) in SettingsTable.section(SettingsTable.GRAPHICS)) rows.addGroup(column, group, list)
 * ```
 *
 * It leaves out what can't be used, shows and hides the rows that depend on another one, sends a change to the running
 * game and has the bottom screen explain the row with the focus. A page that closes calls [closed].
 */
class Rows(
    private val act: Activity,
    /** The game the values are for; null for all games. */
    private val tid: String?,
    /** Which of the two sets the rows with a Docked value show. */
    private val docked: Boolean,
    /** How the game runs; null in Settings, which has the rows of both. */
    private val way: Way?,
    /** After a value changed or an action did something. The rows show it already. */
    private val changed: (Row) -> Unit = {},
) {
    private class Drawn(val row: Row, val view: Ui.Setting)

    private val drawn = ArrayList<Drawn>()
    private val store get() = SettingsStore.of(act)
    /** While the switches are set to what is stored, not by the player. */
    private var refreshing = false

    /** Whether the page has this row now. Search asks it too, so a hidden row is not found. */
    fun has(row: Row): Boolean = usable(row) && store.wanted(row, tid, docked)

    private fun usable(row: Row): Boolean = store.usable(row, tid, way) &&
        (row.id != "game_route" || tid != null && Emulation.canPlayNatively(tid)) && // else there is only one way
        (row.control !is Control.Opens || Seams.action(row.id)?.fits?.invoke(act, tid) == true)

    /** Adds a card with the rows under [title], or nothing when none of them is of use. */
    fun addGroup(column: LinearLayout, title: String?, rows: List<Row>) {
        val usable = rows.filter(::usable)
        if (usable.isEmpty()) return
        fun space(top: Int) = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT)
            .apply { topMargin = Ui.dp(act, top.toFloat()) }
        if (title != null) column.addView(Ui.section(act, title), space(14))
        val card = Ui.listCard(act)
        for (row in usable) card.addView(view(row).view, space(0))
        column.addView(card, space(6))
    }

    /** One row, for a page that has its own place for it. */
    fun view(row: Row): Ui.Setting {
        val view = Ui.Setting(act, "", row.name, if (flips(row)) null else View.OnClickListener { edit(row) })
        Icons.tile(view.tile, row.icon)
        if (flips(row)) view.toggle(act, false) { _, on -> if (!refreshing) set(row, on) } else view.chevron(act)
        view.view.tag = row.id
        val before = view.view.onFocusChangeListener
        view.view.setOnFocusChangeListener { v, gained ->
            before?.onFocusChange(v, gained)
            if (gained) explain(row)
        }
        val one = Drawn(row, view)
        drawn += one
        refreshing = true
        show(one)
        refreshing = false
        return view
    }

    /** Moves the focus to a row, as a search result does. */
    fun focus(id: String) {
        val view = drawn.firstOrNull { it.row.id == id }?.view?.view ?: return
        view.post { view.requestFocus() }
    }

    /** Shows what is stored, for a page that comes back to the front. */
    fun refresh() {
        refreshing = true
        drawn.forEach(::show)
        refreshing = false
    }

    /** The page goes: the bottom screen explains nothing any more. */
    fun closed() = Seams.settings.explain(act, null, tid, docked) {}

    private fun explain(row: Row) = Seams.settings.explain(act, row, tid, docked) { applied(row) }

    // ---- a row's words ----

    private fun show(one: Drawn) {
        val row = one.row
        val view = one.view
        view.view.visibility = if (store.wanted(row, tid, docked)) View.VISIBLE else View.GONE
        if (row.control is Control.Opens) {
            val says = Seams.action(row.id)?.says?.invoke(act, tid)
            view.value(says ?: row.help).note(if (says != null) row.help else null)
        } else {
            val value = store.value(row, tid, docked)
            if (flips(row)) {
                view.toggle.isChecked = value == true
                view.value(row.help)
            } else {
                view.value(row.say(value)).note(row.help)
            }
        }
        view.badge(row.applies.tag.takeIf { act is RunningGame && row.applies != Applies.AT_ONCE })
        view.tag(act, tag(row), false)
    }

    private fun tag(row: Row): String? = when {
        way == null && !store.emulation(row) && row.emulation != null && row.emulation.isNotEmpty() && Seams.emulation.features().isNotEmpty() -> "Native only"
        way == null && !store.native(row, tid) -> "Emulation only".takeIf { row.section != SettingsTable.EMULATION } // that section says it once, at its top
        row.control is Control.Opens || row.scope != Scope.BOTH || tid == null || !store.isSet(row, tid, docked) -> null
        else -> "Only this game"
    }

    // ---- changing a value ----

    /** A switch, where there is nothing above to go back to. In a game too: there a change should be one press. */
    private fun flips(row: Row) = row.control == Control.Toggle && (!inherits(row) || act is RunningGame)

    private fun inherits(row: Row) = tid != null && row.scope == Scope.BOTH || docked && row.docked

    /** Opens what changes the row, or does what it is for. */
    fun edit(row: Row) {
        when (val control = row.control) {
            Control.Toggle -> choose(row, listOf(true to "On", false to "Off"))
            is Control.Choice -> {
                val now = store.value(row, tid, docked)
                // Settings has the choices of both ways, once emulation can use its own
                choose(row, row.options(way ?: Way.NATIVE.takeIf { !store.emulation(row) })
                    .filter { it.picked || Row.same(it.value, now) }.map { it.value to it.name })
            }
            is Control.Several -> several(row, control)
            is Control.Slider -> slide(row, control)
            is Control.Number -> type(row, store.value(row, tid, docked).toString(), "${control.range.first} to ${control.range.last}", 9, InputType.TYPE_CLASS_NUMBER) {
                it.toIntOrNull()
            }
            is Control.Text -> type(
                row, if (control.secret) "" else store.value(row, tid, docked) as String, control.hint, control.most,
                InputType.TYPE_CLASS_TEXT or if (control.secret) InputType.TYPE_TEXT_VARIATION_PASSWORD else InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS,
            ) { text -> text.trim().ifEmpty { row.default } }
            Control.Birthday -> birthday(row)
            Control.Moment -> moment(row)
            is Control.Opens -> {
                val action = Seams.action(row.id) ?: return
                val run = Runnable { action.run(act, tid) { applied(row) } }
                if (control.asks == null) run.run() else Ui.confirmDanger(act, "${row.name}?", control.asks, "Yes", run)
            }
        }
    }

    private fun set(row: Row, value: Any?) {
        store.set(row, tid, docked, value)
        applied(row)
    }

    /** The row has another value now, wherever it was changed. */
    private fun applied(row: Row) {
        if (row.place is Place.Ui) {
            Haptics.refresh(act)
            Motion.refresh(act)
        }
        (act as? RunningGame)?.settingChanged(row)
        refresh()
        changed(row)
    }

    /** The first choice of a list for one game or for Docked: no value of its own, and what that comes to. */
    private fun above(row: Row): String {
        val origin = store.inheritedOrigin(row, tid, docked)
        val from = when {
            origin == Origin.TESTED -> "Tested default"
            docked && row.docked && !(tid != null && store.isSet(row, null, true)) -> if (row.dockedDefault == null) "Same as Handheld" else "Usual for Docked"
            else -> "Same as Settings"
        }
        return "$from (${row.say(store.inherited(row, tid, docked))})"
    }

    private fun choose(row: Row, choices: List<Pair<Any, String>>) {
        val all = (if (inherits(row)) listOf(null to above(row)) else emptyList()) + choices
        val own = !inherits(row) || store.isSet(row, tid, docked)
        val now = store.value(row, tid, docked)
        val at = if (own) all.indexOfFirst { it.first != null && Row.same(it.first, now) } else 0
        val pick = DialogInterface.OnClickListener { dialog, which ->
            dialog.dismiss()
            // a state the player got to in another way is no choice to make: it is there to see
            if (row.options.none { !it.picked && Row.same(it.value, all[which].first) }) set(row, all[which].first)
        }
        val sheet = Sheet(act).setTitle(row.name)
        if ((row.control as? Control.Choice)?.picture == true) sheet.setSingleChoiceItems(LayoutPicture.list(sheet.context, all, row.id == "portrait_layout"), at, pick)
        else sheet.setSingleChoiceItems(all.map { it.second }.toTypedArray(), at, pick)
        sheet
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun several(row: Row, control: Control.Several) {
        val on = (store.value(row, tid, docked) as Set<*>).filterNotNull().toMutableSet()
        backTo(row, Sheet(act).setTitle(row.name))
            .setMultiChoiceItems(control.options.map { it.name }.toTypedArray(), control.options.map { it.value in on }.toBooleanArray()) { _, which, checked ->
                control.options[which].value.let { if (checked) on += it else on -= it }
                set(row, on.toSet())
            }
            .setPositiveButton("Done", null)
            .show()
    }

    private fun slide(row: Row, control: Control.Slider) {
        val range = if (way != Way.NATIVE && store.emulation(row)) control.emulation else control.range
        val steps = range.step(control.step).toList()
        val now = store.value(row, tid, docked) as Int
        val slider = Sheet.slider(act, row.name, steps.map(control.say).toTypedArray(), steps.indices.minBy { abs(steps[it] - now) }, null, null) { set(row, steps[it]) }
        backTo(row, Sheet(act).setTitle(row.name).setMessage(row.help).setView(slider)).setPositiveButton("Done", null).show()
    }

    private fun backTo(row: Row, sheet: Sheet): Sheet =
        if (inherits(row)) sheet.setNeutralButton(above(row)) { _, _ -> set(row, null) } else sheet

    private fun type(row: Row, now: String, hint: String, most: Int, kind: Int, read: (String) -> Any?) {
        val field = EditText(act).apply {
            setText(now)
            setSelection(text.length)
            this.hint = hint
            inputType = kind
            imeOptions = EditorInfo.IME_ACTION_DONE or EditorInfo.IME_FLAG_NO_EXTRACT_UI // sideways the keyboard would cover the sheet
            isSingleLine = true
            filters = arrayOf(InputFilter.LengthFilter(most))
            contentDescription = row.name
        }
        backTo(row, Sheet(act).setTitle(row.name).setMessage(row.help).setView(field))
            .setNegativeButton("Cancel", null)
            .setPositiveButton("Save") { _, _ ->
                val value = read(field.text.toString())
                if (row.takes(value)) set(row, value) else Toasts.makeText(act, "That can't be used here. $hint", 1).show()
            }
            .show()
    }

    private fun birthday(row: Row) {
        val now = store.value(row, tid, docked) as Int
        val names = Month.entries.map { it.getDisplayName(TextStyle.FULL, Locale.ENGLISH) }
        Sheet(act).setTitle(row.name).setSingleChoiceItems(names.toTypedArray(), now / 100 - 1) { months, month ->
            months.dismiss()
            val days = (1..PlayerOptions.daysIn(month + 1)).map(Int::toString).toTypedArray()
            Sheet(act).setTitle(names[month]).setSingleChoiceItems(days, (now % 100 - 1).coerceAtMost(days.lastIndex)) { dialog, day ->
                dialog.dismiss()
                set(row, (month + 1) * 100 + day + 1)
            }.setNegativeButton("Cancel", null).show()
        }.setNegativeButton("Cancel", null).show()
    }

    private fun moment(row: Row) {
        val now = LocalDateTime.ofEpochSecond(store.value(row, tid, docked) as Long, 0, ZoneOffset.UTC)
        val look = TypedValue().also { act.theme.resolveAttribute(android.R.attr.alertDialogTheme, it, true) }.resourceId
        fun show(picker: AlertDialog) {
            picker.show()
            picker.window?.let(PadFocus::watch)
        }
        show(DatePickerDialog(act, look, { _, year, month, day ->
            show(TimePickerDialog(act, look, { _, hour, minute ->
                set(row, LocalDateTime.of(year, month + 1, day, hour, minute).toEpochSecond(ZoneOffset.UTC))
            }, now.hour, now.minute, true))
        }, now.year, now.monthValue - 1, now.dayOfMonth))
    }
}
