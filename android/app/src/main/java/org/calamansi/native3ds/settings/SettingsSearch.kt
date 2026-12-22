package org.calamansi.native3ds.settings

import android.app.Activity
import android.text.Editable
import android.text.InputType
import android.text.TextWatcher
import android.view.KeyEvent
import android.view.View
import android.view.WindowManager
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.widget.EditText
import org.calamansi.native3ds.ui.Icons
import org.calamansi.native3ds.ui.PadFocus
import org.calamansi.native3ds.ui.Sheet
import org.calamansi.native3ds.ui.Ui
import java.util.Locale

/**
 * One search over all of Settings: what a row is called, what it does, what it is set to and where it is. Titles that
 * start with the words come first, then titles that have them, then the rest.
 */
object SettingsSearch {
    /** Something that can be found. [go] opens it. */
    class Entry(val title: String, val icon: String, val where: String, val text: String, val go: () -> Unit)

    /** What the player typed, as words to look for. */
    fun words(query: String): List<String> = query.lowercase(Locale.ROOT).split(Regex("[^\\p{L}\\p{N}]+")).filter(String::isNotEmpty)

    /** The entries that have every word somewhere, the best first; within one rank as they are listed. */
    fun find(entries: List<Entry>, query: String): List<Entry> {
        val words = words(query)
        if (words.isEmpty()) return emptyList()
        return entries.mapNotNull { entry ->
            val title = words(entry.title).joinToString(" ", " ")
            val all = title + words("${entry.where} ${entry.text}").joinToString(" ", " ")
            val rank = when {
                title.startsWith(" " + words.joinToString(" ")) -> 0
                words.all { " $it" in title } -> 1
                words.all { it in title } -> 2
                words.all { it in all } -> 3
                else -> return@mapNotNull null
            }
            rank to entry
        }.sortedBy { it.first }.map { it.second }
    }

    fun open(act: Activity, entries: List<Entry>) {
        val box = Sheet.Body(act)
        val field = EditText(act).apply {
            hint = "Search settings"
            contentDescription = "Search settings"
            isSingleLine = true
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            imeOptions = EditorInfo.IME_ACTION_SEARCH or EditorInfo.IME_FLAG_NO_EXTRACT_UI // sideways the keyboard would cover the results
        }
        box.group(field)
        val results = box.group(Sheet.Body(act))
        val sheet = Sheet(act).setTitle("Search settings").setView(box).create() // no button: sideways the keyboard leaves room for that or for a result

        fun show(query: String) {
            results.removeAllViews()
            if (words(query).isEmpty()) {
                results.note("Type a name, or a word of what a setting does.")
                return
            }
            val found = find(entries, query)
            if (found.isEmpty()) {
                results.note("Nothing matches. Try another word.")
                return
            }
            val card = results.under(Ui.listCard(act))
            for (entry in found) {
                val row = Ui.Setting(act, "", entry.title) { sheet.dismiss(); entry.go() }.value(entry.where).chevron(act)
                Icons.tile(row.tile, entry.icon)
                card.addView(row.view, Ui.fill())
            }
        }
        field.setOnEditorActionListener { view, id, event ->
            val enter = event?.keyCode == KeyEvent.KEYCODE_ENTER && event.action == KeyEvent.ACTION_DOWN
            if (id != EditorInfo.IME_ACTION_SEARCH && !enter) return@setOnEditorActionListener false
            act.getSystemService(InputMethodManager::class.java)?.hideSoftInputFromWindow(view.windowToken, 0)
            results.getFocusables(View.FOCUS_DOWN).firstOrNull()?.requestFocus()
            true
        }
        field.addTextChangedListener(object : TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) {}
            override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) {}
            override fun afterTextChanged(s: Editable) = show(s.toString())
        })
        show("")
        @Suppress("DEPRECATION") // ADJUST_RESIZE: the results stay above the keyboard, also before Android 11
        sheet.window?.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_STATE_VISIBLE or WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE)
        sheet.show()
        sheet.window?.let(PadFocus::watch)
        field.requestFocus()
    }
}
