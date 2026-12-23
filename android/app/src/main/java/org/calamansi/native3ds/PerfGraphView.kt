package org.calamansi.native3ds

import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.view.View
import org.calamansi.native3ds.ui.Ui
import org.json.JSONObject
import java.util.Locale

/**
 * The times between the game's last 90 pictures as bars, where a hitch stands out that an average hides. The line in
 * the middle is the time a picture should take, 16.7 ms or 33.3 ms in a 30 fps game. Does nothing while hidden.
 */
class PerfGraphView(context: Context) : View(context) {
    companion object {
        private const val BARS = 90

        /** The time a picture should take, from the times they took: a game at 30 fps gets twice as long. */
        fun targetUs(times: IntArray): Float = if (times.isNotEmpty() && times.average() > 25_000) 33_333f else 16_667f

        /** The last lines of the on-screen numbers, from the runtime's `perf` numbers. */
        fun detail(perf: JSONObject, device: DeviceStatus): String =
            (numbers(perf) + listOf(device.battery, device.temperatures).filter { it.isNotEmpty() }.joinToString("  ")).filter { it.isNotEmpty() }.joinToString("\n")

        internal fun numbers(perf: JSONObject): List<String> {
            val percentiles = perf.optJSONArray("frame_ms")
            // emulation doesn't have all of them
            fun number(format: String, key: String) = if (perf.has(key)) String.format(Locale.ROOT, format, perf.optDouble(key, 0.0)) else null
            return listOf(
                listOfNotNull(
                    number("%.0f %%", "speed_pct"), number("game %.0f", "game_fps"), number("different %.0f", "distinct_fps"), number("shown %.0f", "shown_fps"),
                ).joinToString("  "),
                listOfNotNull(
                    number("longest %.1f ms", "worst_ms"),
                    String.format(Locale.ROOT, "p95 %.1f  p99 %.1f", percentiles?.optDouble(1, 0.0) ?: 0.0, percentiles?.optDouble(2, 0.0) ?: 0.0),
                    number("%.0f shaders", "compiles"),
                ).joinToString("  "),
            )
        }
    }

    private val bar = Paint()
    private val line = Paint().apply { color = Ui.col(context, R.color.pn_text_2) }
    private val good = Ui.col(context, R.color.pn_leaf)
    private val late = Ui.col(context, R.color.pn_primary)
    private val missed = Ui.col(context, R.color.pn_danger)
    private var times = IntArray(0)
    private val tick = object : Runnable {
        override fun run() {
            times = NativeBridge.nativePictureTimes(BARS) ?: IntArray(0)
            invalidate()
            postDelayed(this, 100L)
        }
    }

    init {
        background = Ui.round(0xB3000000.toInt(), Ui.dp(context, 8f).toFloat(), 0, 0)
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    override fun onVisibilityAggregated(isVisible: Boolean) {
        super.onVisibilityAggregated(isVisible)
        removeCallbacks(tick)
        if (isVisible) post(tick)
    }

    override fun onDetachedFromWindow() {
        removeCallbacks(tick)
        super.onDetachedFromWindow()
    }

    override fun onDraw(canvas: Canvas) {
        val target = targetUs(times)
        val inset = Ui.dp(context, 4f).toFloat()
        val step = (width - 2 * inset) / BARS
        val full = height - 2 * inset
        val bottom = height - inset
        for (i in times.indices) {
            val us = times[i]
            bar.color = when {
                us > target * 1.5f -> missed
                us > target + 4_000 -> late
                else -> good
            }
            val x = inset + (BARS - times.size + i) * step
            canvas.drawRect(x, bottom - (us / (target * 2)).coerceAtMost(1f) * full, x + step * 0.8f, bottom, bar)
        }
        canvas.drawLine(inset, bottom - full / 2, width - inset, bottom - full / 2, line)
    }
}
