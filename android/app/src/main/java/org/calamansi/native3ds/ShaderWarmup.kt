package org.calamansi.native3ds

import android.app.Activity
import android.content.Context
import android.content.SharedPreferences
import android.graphics.Typeface
import android.os.SystemClock
import android.view.Gravity
import android.view.ViewGroup
import android.widget.FrameLayout
import android.widget.TextView
import org.json.JSONObject

/**
 * The shader and driver switches the player sets per game for its next start, and the hold of a
 * start while its shaders are made (ctr_runtime::player, ctr_runtime::warmup).
 */
object ShaderWarmup {
    private const val POLL_MS = 50L

    init {
        System.loadLibrary("calamansi_native")
    }

    private external fun nativeHeld(heldMs: Long): IntArray?
    private external fun nativeSetSwitches(json: String)

    private class Choice(val switch: String, val key: String, val title: String, val subtitle: String)

    private val HOLD = Choice(
        "CALAMANSI_WARM_HOLD",
        "warm_hold",
        "Finish Shaders Before Start",
        "Waits up to 30 s for the shaders of earlier play • any button skips • next start",
    )
    private val SYSMEM = Choice(
        "CALAMANSI_TU_SYSMEM",
        "tu_sysmem",
        "Turnip: Render in System Memory",
        "Try it for black blocks with a Turnip driver • can be slower • restart the app after changing",
    )
    private val CHOICES = listOf(HOLD, SYSMEM)

    /** The player's switches for a game, as the native side takes them: the game's own choice, or the one for all games. */
    fun switches(prefs: SharedPreferences, tid: String): String {
        val chosen = CHOICES.mapNotNull { choice ->
            listOf("${choice.key}_$tid", choice.key).firstOrNull(prefs::contains)?.let { choice.switch to if (prefs.getBoolean(it, false)) "1" else "0" }
        }
        return JSONObject(chosen.toMap()).toString()
    }

    /** Hands the game's switches over; before its session starts. */
    fun apply(prefs: SharedPreferences, tid: String) = nativeSetSwitches(switches(prefs, tid))

    /**
     * Adds a row for each switch the game can use, for the game sheet and the side panel. What it
     * returns shows the switches' state again after [SettingsTransfer.resetGame].
     */
    fun addRows(context: Context, prefs: SharedPreferences, tid: String, into: ViewGroup): () -> Unit {
        val refresh = mutableListOf<() -> Unit>()
        val custom = !prefs.getString("custom_driver_path", "").isNullOrBlank()
        for (choice in CHOICES) {
            if (choice === SYSMEM && !custom) continue
            val key = "${choice.key}_$tid"
            fun on() = prefs.getBoolean(key, prefs.getBoolean(choice.key, false))
            fun label() = if (on()) "ON" else "OFF"
            lateinit var badge: TextView
            val row = CalamansiTheme.settingRow(context, choice.title, choice.subtitle, label()) {
                prefs.edit().putBoolean(key, !on()).apply()
                badge.text = label()
            }
            badge = row.getChildAt(row.childCount - 1) as TextView
            into.addView(row)
            refresh += { badge.text = label() }
        }
        return { refresh.forEach { it() } }
    }

    /**
     * On the game thread, after its session started: waits for the shaders of earlier play where the
     * switch is on, saying how many are left, until they are made, 30 s passed or the player presses
     * something.
     */
    fun hold(activity: Activity, running: () -> Boolean, pressed: () -> Boolean) {
        val since = SystemClock.elapsedRealtime()
        val skip = FreshPress()
        var note: TextView? = null
        while (running()) {
            val held = nativeHeld(SystemClock.elapsedRealtime() - since) ?: break
            val (left, queued) = held
            if (left == 0 || skip.poll(pressed())) break
            val text = "Preparing shaders ${queued - left} of $queued\nPress any button to start now"
            activity.runOnUiThread {
                val view = note ?: noteView(activity).also { note = it }
                view.text = text
            }
            try {
                Thread.sleep(POLL_MS)
            } catch (_: InterruptedException) {
                break
            }
        }
        activity.runOnUiThread { note?.let { (it.parent as? ViewGroup)?.removeView(it) } }
    }

    private fun noteView(activity: Activity) = TextView(activity).apply {
        setTextColor(CalamansiTheme.TEXT_PRIMARY)
        textSize = 14f
        typeface = Typeface.DEFAULT_BOLD
        gravity = Gravity.CENTER
        background = CalamansiTheme.roundRect(activity, CalamansiTheme.SURFACE, CalamansiTheme.STROKE, 14, 1)
        val pad = CalamansiTheme.dp(activity, 16)
        setPadding(pad, pad, pad, pad)
        activity.addContentView(
            this,
            FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
                Gravity.CENTER,
            ),
        )
    }
}

/** A press begun since the first poll: the button that launched the game may still be down then. */
internal class FreshPress {
    private var released = false

    fun poll(down: Boolean): Boolean {
        if (!down) released = true
        return down && released
    }
}
