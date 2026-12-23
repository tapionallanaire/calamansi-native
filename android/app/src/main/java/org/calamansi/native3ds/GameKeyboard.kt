package org.calamansi.native3ds

import android.app.Activity
import android.app.AlertDialog
import android.graphics.Typeface
import android.text.InputFilter
import android.text.InputType
import android.view.View
import android.view.WindowManager
import android.view.inputmethod.EditorInfo
import android.widget.EditText
import org.calamansi.native3ds.ui.Sheet
import org.calamansi.native3ds.ui.Ui
import org.json.JSONObject

/** The 3DS software keyboard: the game's own buttons, which it is told of, and its rules for the text. */
class GameKeyboard(private val act: Activity) {
    private var dialog: AlertDialog? = null

    /** Follows the game: [serial] is `nativeKeyboardSerial`, 0 when none is open any more (answered or cancelled). */
    fun follow(serial: Int) {
        dismiss()
        if (serial == 0 || act.isFinishing || act.isDestroyed) return
        val prompt = NativeBridge.nativeGetKeyboardPromptJson()
        if (prompt.isNotBlank()) show(JSONObject(prompt))
    }

    fun dismiss() {
        dialog?.dismiss()
        dialog = null
    }

    internal fun show(prompt: JSONObject) {
        val hint = prompt.optString("hint", "")
        val maxLength = prompt.optInt("max_length", 0)
        val labels = prompt.optJSONArray("buttons")?.let { a -> List(a.length()) { a.optString(it) } }
            .orEmpty().ifEmpty { listOf("OK") }
        val last = labels.lastIndex

        val edit = EditText(act).apply {
            // the last three are of a game in emulation only
            if (prompt.optBoolean("multiline")) inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE else setSingleLine()
            if (prompt.optBoolean("password")) {
                inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
                typeface = Typeface.DEFAULT // a password's is another
            }
            imeOptions = EditorInfo.IME_ACTION_DONE or EditorInfo.IME_FLAG_NO_EXTRACT_UI
            setText(prompt.optString("text", ""))
            if (maxLength > 0) filters = arrayOf(InputFilter.LengthFilter(maxLength))
            setSelection(length())
            nextFocusDownId = android.R.id.button1 // the button that confirms, not the one under the text's start
        }
        // over the field, where the keyboard leaves it to be read
        val refusal = Ui.status(act, "", R.color.pn_danger).apply { visibility = View.GONE; accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE }
        fun refuse(why: String) {
            Ui.status(refusal, why, R.color.pn_danger)
            refusal.visibility = View.VISIBLE
        }
        // left to right as on the console, where the last button confirms: a dialog has a place for each of the three
        val places = listOf(AlertDialog.BUTTON_NEGATIVE, AlertDialog.BUTTON_NEUTRAL)
            .take(last) + AlertDialog.BUTTON_POSITIVE
        val sheet = Sheet(act).setTitle(hint.ifBlank { "Enter text" }).setView(Sheet.Body(act).apply { group(refusal); under(edit) }).setCancelable(false)
        for ((button, place) in places.withIndex()) {
            val label = labels[button].ifBlank { "OK" }
            when (place) {
                AlertDialog.BUTTON_NEGATIVE -> sheet.setNegativeButton(label, null)
                AlertDialog.BUTTON_NEUTRAL -> sheet.setNeutralButton(label, null)
                else -> sheet.setPositiveButton(label, null)
            }
        }
        lateinit var shown: AlertDialog
        fun answer(button: Int) {
            if (NativeBridge.nativeAnswerKeyboard(edit.text.toString(), button)) {
                shown.dismiss()
            } else {
                refuse(if (edit.text.isBlank()) "The game needs some text here" else "The game does not take this text")
                edit.requestFocus()
            }
        }
        edit.setOnEditorActionListener { _, action, _ ->
            (action == EditorInfo.IME_ACTION_DONE).also { if (it) answer(last) }
        }
        shown = sheet.show()
        shown.window?.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_STATE_ALWAYS_VISIBLE)
        // set after show(), so that a refused text leaves the dialog open
        for ((button, place) in places.withIndex()) {
            shown.getButton(place)?.setOnClickListener { answer(button) }
        }
        edit.requestFocus()
        if (!prompt.isNull("error")) prompt.optString("error").ifEmpty { null }?.let(::refuse) // the game's word on the text before
        dialog = shown
    }
}
