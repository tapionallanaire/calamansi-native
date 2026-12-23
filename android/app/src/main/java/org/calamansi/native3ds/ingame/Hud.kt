package org.calamansi.native3ds.ingame

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Color
import android.graphics.Typeface
import android.view.Gravity
import android.view.View
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import androidx.core.graphics.ColorUtils
import org.calamansi.native3ds.DeviceStatus
import org.calamansi.native3ds.PerfGraphView
import org.calamansi.native3ds.R
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.ui.ThemeParts
import org.calamansi.native3ds.ui.Ui
import org.json.JSONObject
import java.util.Locale

/** On-screen numbers: a line, more lines or a graph over the game, where the player wants them. */
@SuppressLint("ViewConstructor")
class Hud(context: Context) : LinearLayout(context) {
    private val text = TextView(context).apply {
        setTextColor(Color.WHITE)
        textSize = 12f
        typeface = Typeface.MONOSPACE
        setPadding(Ui.dp(context, 10f), Ui.dp(context, 4f), Ui.dp(context, 10f), Ui.dp(context, 4f))
    }
    private val graph = PerfGraphView(context)
    private var mode = OFF
    private var items = emptySet<Any?>()
    private var place = 0

    init {
        orientation = VERTICAL
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS // it changes each second
        val gap = Ui.dp(context, 8f)
        setPadding(gap, gap, gap, gap)
        addView(text, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT))
        addView(graph, LayoutParams(Ui.dp(context, 180f), Ui.dp(context, 40f)).apply { topMargin = Ui.dp(context, 4f) })
        text.visibility = View.GONE
        configure()
    }

    /** Whether it needs the device's numbers. */
    val readsDevice get() = mode == GRAPH || mode != OFF && items.any { it in DEVICE_ITEMS }

    /** Takes the settings. */
    fun configure() {
        val store = SettingsStore.of(context)
        mode = store.number("hud_mode")
        items = store.value("hud_items") as Set<*>
        place = store.number("hud_place")
        if (store.on("hud_back")) {
            text.background = Ui.round(0xB3000000.toInt(), Ui.dp(context, 8f).toFloat(), 0, 0)
            text.setShadowLayer(0f, 0f, 0f, 0)
        } else {
            text.background = null
            text.setShadowLayer(Ui.dp(context, 2f).toFloat(), 0f, 0f, Color.BLACK)
        }
        graph.visibility = if (mode == GRAPH) View.VISIBLE else View.GONE
        if (mode == OFF) text.visibility = View.GONE
    }

    /** [extra] is a line that shows whatever the player chose, null for none. */
    fun show(stats: JSONObject, device: DeviceStatus, extra: String?) {
        val lines = listOfNotNull(
            if (mode == OFF) null else line(items, stats, device.appMemoryMb, device.freeMemoryMb, device.batteryTemperature).ifEmpty { null },
            if (mode == FULL || mode == GRAPH) more(stats) else null,
            if (mode == GRAPH) stats.optJSONObject("perf")?.let { PerfGraphView.detail(it, device) } else null,
            extra,
        )
        text.typeface = Typeface.MONOSPACE
        text.text = lines.joinToString("\n")
        text.visibility = if (lines.isEmpty()) View.GONE else View.VISIBLE
    }

    /** While there are no numbers yet: the display is black until the game draws. */
    fun starting(on: Boolean, words: String = "Starting the game…") {
        text.text = words
        text.typeface = Ui.face(600)
        text.visibility = if (on) View.VISIBLE else View.GONE
    }

    /** Moves to its place. The touch buttons need the corners, and it goes below the chips where those are at [chipsAt]. */
    fun place(touchControls: Boolean, chipsAt: Int?, chipsHeight: Int) {
        val at = gravity(place, touchControls)
        val top = if (at == chipsAt) chipsHeight else 0
        val now = layoutParams as FrameLayout.LayoutParams
        if (now.gravity == at && now.topMargin == top) return
        gravity = at
        layoutParams = now.apply { gravity = at; topMargin = top }
    }

    companion object {
        private const val FULL = 0
        private const val OFF = 2
        private const val GRAPH = 3
        private val DEVICE_ITEMS = setOf("app_ram", "free_ram", "battery_temp")

        /** The chosen numbers in the table's order. */
        fun line(items: Set<Any?>, stats: JSONObject, appMb: Long?, freeMb: Long?, battery: String?): String {
            fun number(format: String, key: String) = String.format(Locale.ROOT, format, stats.optDouble(key, 0.0))
            return listOfNotNull(
                if ("fps" in items) number("%.0f fps", "fps") else null,
                if ("frame_time" in items) number("%.1f ms", "frame_ms") else null,
                if ("speed" in items) number("%.0f %%", "speed_pct") else null,
                if ("app_ram" in items) appMb?.let { "app $it MB" } else null,
                if ("free_ram" in items) freeMb?.let { "free $it MB" } else null,
                if ("battery_temp" in items) battery else null,
            ).joinToString("  ")
        }

        private fun more(stats: JSONObject): String {
            if (stats.optString("way") == "emulation") return stats.optInt("res_scale", 1).let { if (it == 0) "Resolution of the screen" else "${it}x" }
            val sound = stats.optJSONObject("audio")
            return String.format(
                Locale.ROOT, "%dx  native %.1f %%  sound %.0f ms, %d gaps",
                stats.optInt("res_scale", 1), stats.optDouble("aot_ratio_pct", 0.0), sound?.optDouble("behind_ms", 0.0) ?: 0.0, sound?.optInt("underruns", 0) ?: 0,
            )
        }

        /** Where `hud_place` is. With touch buttons a corner stands for the middle of its edge. */
        fun gravity(place: Int, touchControls: Boolean): Int = (if (place >= 3) Gravity.BOTTOM else Gravity.TOP) or when {
            touchControls || place % 3 == 1 -> Gravity.CENTER_HORIZONTAL
            place % 3 == 0 -> Gravity.LEFT
            else -> Gravity.RIGHT
        }

        /** A small button over the game, in the theme's colours. The controller stays with the game, so it takes no focus. */
        fun pill(context: Context, words: String, run: () -> Unit): TextView = Ui.text(context, words, 14f, R.color.pn_text, 600).apply {
            gravity = Gravity.CENTER
            minHeight = Ui.dp(context, 40f)
            setPadding(Ui.dp(context, 14f), 0, Ui.dp(context, 14f), 0)
            background = ThemeParts.pressable(
                context, ThemeParts.Part.PILL, ColorUtils.setAlphaComponent(Ui.col(context, R.color.pn_card), 0xD9), Ui.dp(context, 999f).toFloat(),
                Ui.col(context, R.color.pn_card_stroke), Ui.dp(context, 1f),
            )
            setOnClickListener { run() }
            isFocusable = false
        }
    }
}
