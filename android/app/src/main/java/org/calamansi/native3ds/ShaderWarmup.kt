package org.calamansi.native3ds

import android.app.Activity
import android.content.SharedPreferences
import android.os.SystemClock
import android.view.Gravity
import android.view.ViewGroup
import android.widget.FrameLayout
import android.widget.TextView
import org.calamansi.native3ds.ui.ThemeParts
import org.calamansi.native3ds.ui.Ui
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

    /** The switches that are a game's to choose, and where each is kept. */
    private val CHOICES = mapOf("CALAMANSI_WARM_HOLD" to "warm_hold", "CALAMANSI_TU_SYSMEM" to "tu_sysmem")

    /** The player's switches for a game, as the native side takes them: the game's own choice, or the one for all games. */
    fun switches(prefs: SharedPreferences, tid: String): String {
        val chosen = CHOICES.mapNotNull { (switch, key) ->
            listOf("${key}_$tid", key).firstOrNull(prefs::contains)?.let { switch to if (prefs.getBoolean(it, false)) "1" else "0" }
        }
        return JSONObject(chosen.toMap()).toString()
    }

    /** Hands the game's switches over; before its session starts. */
    fun apply(prefs: SharedPreferences, tid: String) = nativeSetSwitches(switches(prefs, tid))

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

    private fun noteView(activity: Activity) = Ui.text(activity, "", 14f, R.color.pn_text, 600).apply {
        gravity = Gravity.CENTER
        background = ThemeParts.surface(
            activity, ThemeParts.Part.CARD, Ui.col(activity, R.color.pn_card), Ui.dp(activity, 16f).toFloat(), Ui.col(activity, R.color.pn_card_stroke), Ui.dp(activity, 1f),
        )
        val pad = Ui.dp(activity, 16f)
        setPadding(pad, pad, pad, pad)
        activity.addContentView(this, FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER))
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
