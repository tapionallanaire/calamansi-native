package org.calamansi.native3ds

import android.app.AlertDialog
import android.graphics.Typeface
import android.net.Uri
import android.view.View
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import androidx.appcompat.app.AppCompatActivity
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.util.concurrent.Executors

/** What [ConsoleSheets] and [GameSheets] are both made with. Goes with the last of them. */
abstract class OptionsSheet(protected val act: AppCompatActivity) {
    protected companion object {
        val PICK_ANY = arrayOf("*/*")
    }

    protected val prefs get() = appPrefs(act)
    private val io = Executors.newSingleThreadExecutor()

    /** Redraws the sheet a picker was opened from. */
    protected var redrawAfterPick: () -> Unit = {}

    protected fun put(key: String, value: Int) = prefs.edit().putInt(key, value).apply()

    protected fun toast(text: String) = Toast.makeText(act, text, Toast.LENGTH_LONG).show()

    /** What [run] gives, or null with its problem shown. */
    protected fun <T : Any> attempt(run: () -> T): T? = try {
        run()
    } catch (e: Exception) {
        toast(e.message ?: e.toString())
        null
    }

    /** Runs [task] off the main thread, then [done] and a picker's redraw on it; a problem is shown. */
    protected fun <T> work(task: () -> T, done: (T) -> Unit) = io.execute {
        val result = runCatching(task)
        act.runOnUiThread {
            if (act.isDestroyed) return@runOnUiThread
            result.onSuccess(done).onFailure { toast(it.message ?: it.toString()) }
            redrawAfterPick()
            redrawAfterPick = {}
        }
    }

    protected fun readText(uri: Uri, max: Int): String {
        val out = ByteArrayOutputStream()
        val input = act.contentResolver.openInputStream(uri) ?: throw IOException("The file can't be opened.")
        input.use {
            val buffer = ByteArray(64 * 1024)
            while (true) {
                val n = it.read(buffer)
                if (n < 0) break
                out.write(buffer, 0, n)
                if (out.size() > max) throw IOException("The file is too big.")
            }
        }
        return out.toString("UTF-8")
    }

    protected fun field(hint: String, text: String) = EditText(act).apply {
        this.hint = hint
        setText(text)
        setTextColor(CalamansiTheme.TEXT_PRIMARY)
        setHintTextColor(CalamansiTheme.TEXT_MUTED)
    }

    protected fun choose(title: String, names: List<String>, now: Int, pick: (Int) -> Unit) {
        AlertDialog.Builder(act).setTitle(title)
            .setSingleChoiceItems(names.toTypedArray(), now) { dialog, which ->
                dialog.dismiss()
                pick(which)
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    /** A sheet like the launcher's others, which [fill] draws again whenever something on it changed. */
    protected fun sheet(title: String, subtitle: String, fill: (LinearLayout, redraw: () -> Unit) -> Unit) {
        val box = LinearLayout(act).apply {
            orientation = LinearLayout.VERTICAL
            background = CalamansiTheme.roundRect(act, CalamansiTheme.SURFACE, CalamansiTheme.STROKE, 18, 1)
            val px = CalamansiTheme.dp(act, 16)
            val py = CalamansiTheme.dp(act, 14)
            setPadding(px, py, px, py)
        }
        val dialog = AlertDialog.Builder(act).setView(ScrollView(act).apply { addView(box) }).create()
        dialog.window?.setBackgroundDrawableResource(android.R.color.transparent)
        fun draw() {
            val focused = box.focusedChild?.let(box::indexOfChild) ?: -1
            box.removeAllViews()
            box.addView(TextView(act).apply {
                text = title
                setTextColor(CalamansiTheme.TEXT_PRIMARY)
                textSize = 18f
                typeface = Typeface.DEFAULT_BOLD
            })
            box.addView(TextView(act).apply {
                text = subtitle
                setTextColor(CalamansiTheme.TEXT_SECONDARY)
                textSize = 11.5f
                setPadding(0, CalamansiTheme.dp(act, 2), 0, CalamansiTheme.dp(act, 8))
            })
            fill(box, ::draw)
            box.getChildAt(focused)?.requestFocus()
        }
        draw()
        dialog.show()
    }
}

/** A JSON array's objects, none when it is null. */
internal fun JSONArray?.objects(): List<JSONObject> = if (this == null) emptyList() else (0 until length()).map(::getJSONObject)

internal fun LinearLayout.header(label: String) = addView(TextView(context).apply {
    text = label.uppercase()
    setTextColor(CalamansiTheme.LIME)
    textSize = 11f
    typeface = Typeface.DEFAULT_BOLD
    letterSpacing = 0.08f
    setPadding(0, CalamansiTheme.dp(context, 6), 0, CalamansiTheme.dp(context, 8))
})

internal fun LinearLayout.row(title: String, subtitle: String, badge: String? = null, onClick: (() -> Unit)? = null): View =
    CalamansiTheme.settingRow(context, title, subtitle, badge, onClick).also(::addView)
