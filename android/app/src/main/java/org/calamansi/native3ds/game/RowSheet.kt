package org.calamansi.native3ds.game

import android.app.Activity
import android.app.AlertDialog
import android.graphics.Typeface
import android.text.InputFilter
import android.text.InputType
import android.util.Log
import android.view.View
import android.view.inputmethod.EditorInfo
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.TextView
import org.calamansi.native3ds.R
import org.calamansi.native3ds.ui.Icons
import org.calamansi.native3ds.ui.PadFocus
import org.calamansi.native3ds.ui.Sheet
import org.calamansi.native3ds.ui.Toasts
import org.calamansi.native3ds.ui.Ui
import java.util.concurrent.CancellationException
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

/** A sheet made of rows. [draw] fills it again in its place when something on it changed, and the focus stays where it was. */
internal class RowSheet(private val act: Activity, private val title: String, private val fill: RowSheet.() -> Unit) {
    private val body = Sheet.Body(act)
    private var card: LinearLayout? = null
    private var dialog: AlertDialog? = null

    /** The sheet is gone. */
    var closed: () -> Unit = {}
    val showing: Boolean get() = dialog?.isShowing == true

    fun show(): RowSheet {
        fill()
        dialog = Sheet(act).setTitle(title).setView(body).setPositiveButton("Close", null).setOnDismissListener { closed() }.show()
        return this
    }

    fun close() { dialog?.dismiss() }

    fun keepsScreenOn(on: Boolean) { body.keepScreenOn = on }

    fun draw() {
        if (!showing) return
        val at = body.findFocus()?.tag
        body.removeAllViews()
        card = null
        fill()
        // the row may be gone; a pad still needs a place to go on from
        if (at != null) (body.findViewWithTag<View>(at) ?: PadFocus.first(PadFocus.focusables(body)))?.requestFocus()
    }

    fun section(label: String) {
        card = null
        body.add(Ui.section(act, label), if (body.childCount == 0) 0 else 16)
    }

    fun note(text: CharSequence): TextView = put(Ui.small(act, text), 8)

    /** Something the player should not miss. */
    fun warn(text: CharSequence) {
        val box = Ui.inner(act, R.color.pn_warn_tint)
        box.addView(Ui.body(act, text))
        put(box, 8)
    }

    fun <V : View> put(view: V, gap: Int): V {
        card = null
        return body.add(view, if (body.childCount == 0) 0 else gap)
    }

    /** A row; without [run] it only tells something. */
    fun row(icon: String, name: String, value: CharSequence?, note: CharSequence? = null, tag: String? = null, run: (() -> Unit)? = null): Ui.Setting {
        val row = Ui.Setting(act, "", name, run?.let { View.OnClickListener { _ -> it() } }).value(value).note(note).tag(act, tag, false)
        if (run != null) row.chevron(act) else row.onlyTells()
        return add(icon, name, row)
    }

    fun switch(icon: String, name: String, value: CharSequence?, on: Boolean, set: (Boolean) -> Unit): Ui.Setting =
        add(icon, name, Ui.Setting(act, "", name, null).value(value).toggle(act, on) { _, now -> set(now) })

    private fun add(icon: String, name: String, row: Ui.Setting): Ui.Setting {
        Icons.tile(row.tile, icon)
        row.view.tag = name
        val into = card ?: Ui.listCard(act).also {
            body.add(it, if (body.childCount == 0) 0 else 6)
            card = it
        }
        into.addView(row.view, Ui.fill())
        return row
    }
}

/** A row that does nothing when pressed: a screen reader must not offer it, and a controller still stops at it to scroll the page. */
internal fun Ui.Setting.onlyTells() {
    view.isClickable = false
    view.isFocusable = true
}

/** What a job says while it runs. From any thread. */
internal class Working(private val act: Activity) {
    private val stop = AtomicBoolean()
    internal lateinit var words: TextView
    internal lateinit var bar: ProgressBar

    /** Also when its screen is gone: nobody could stop it any more, and it would hold up what the next screen asks for. */
    val cancelled: Boolean get() = stop.get() || act.isDestroyed

    /** For a job that only looks something up: once stopped, what it found must not open. */
    fun <T> unlessStopped(found: T): T = if (cancelled) throw CancellationException() else found

    fun cancel() = stop.set(true)

    fun say(text: String) = act.runOnUiThread { words.text = text }

    fun progress(percent: Int, text: String) = act.runOnUiThread {
        words.text = text
        bar.isIndeterminate = false
        bar.progress = percent.coerceIn(0, 100)
    }
}

private val worker = Executors.newSingleThreadExecutor { Thread(it, "game page work") }

/**
 * Runs [job] off the main thread behind a sheet with what it says, then [done] on the main thread, or says why it
 * failed. A job the player stopped fails in silence, and one that is through by then is done.
 */
internal fun <T> working(act: Activity, title: String, stops: Boolean = true, job: (Working) -> T, done: (T) -> Unit) {
    val state = Working(act)
    state.words = Ui.body(act, "One moment…")
    state.bar = Ui.progress(act).apply { max = 100; isIndeterminate = true }
    val body = Sheet.Body(act)
    body.group(state.words)
    body.add(state.bar, 12)
    // a screen that sleeps would let Android stop the app halfway
    body.keepScreenOn = true
    val sheet = Sheet(act).setTitle(title).setView(body).setCancelable(false)
    if (stops) sheet.setNegativeButton("Cancel") { _, _ -> state.cancel() }
    val dialog = sheet.show()
    worker.execute {
        val result = runCatching { job(state) }
        act.runOnUiThread {
            if (act.isFinishing || act.isDestroyed) return@runOnUiThread
            if (dialog.isShowing) dialog.dismiss()
            result.onSuccess(done).onFailure {
                Log.w("CalamansiNative", title, it)
                if (!state.cancelled) tell(act, "That didn't work", it.message ?: it.toString())
            }
        }
    }
}

internal fun tell(act: Activity, title: String, message: CharSequence) {
    Sheet(act).setTitle(title).setMessage(message).setPositiveButton("OK", null).show()
}

internal fun toast(act: Activity, text: CharSequence) = Toasts.makeText(act, text, 1).show()

/** Asks before something that can be done again. For what is lost for good use `Ui.confirmDanger`. */
internal fun confirm(act: Activity, title: String, message: CharSequence, yes: String, run: () -> Unit) {
    Sheet(act).setTitle(title).setMessage(message).setPositiveButton(yes) { _, _ -> run() }.setNegativeButton("Cancel", null).show()
}

/** One field of [ask]. */
internal class Field(val label: String, val value: String = "", val hint: String = "", val secret: Boolean = false, val most: Int = 64, val code: Boolean = false)

/** Asks for text. [answer] gives what is wrong with it, and then the sheet stays open with what was typed; null when it was taken. */
internal fun ask(act: Activity, title: String, message: String?, yes: String, fields: List<Field>, answer: (List<String>) -> String?) {
    val body = Sheet.Body(act)
    if (message != null) body.text(message)
    val inputs = fields.map { field ->
        if (fields.size > 1) body.group(Sheet.heading(act, field.label))
        body.under(EditText(act).apply {
            setText(field.value)
            hint = field.hint
            contentDescription = field.label
            filters = arrayOf(InputFilter.LengthFilter(field.most))
            imeOptions = EditorInfo.IME_FLAG_NO_EXTRACT_UI // sideways the keyboard would cover the sheet
            inputType = InputType.TYPE_CLASS_TEXT or when {
                field.secret -> InputType.TYPE_TEXT_VARIATION_PASSWORD
                field.code -> InputType.TYPE_TEXT_FLAG_MULTI_LINE or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
                else -> InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            }
            if (field.secret) typeface = Typeface.DEFAULT // the hint too was in a password's letters
            if (field.code) {
                typeface = Typeface.MONOSPACE
                minLines = 4
            }
        })
    }
    val dialog = Sheet(act).setTitle(title).setView(body).setPositiveButton(yes, null).setNegativeButton("Cancel", null).show()
    dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
        val problem = answer(inputs.map { it.text.toString().trim() })
        if (problem == null) dialog.dismiss() else toast(act, problem)
    }
}
