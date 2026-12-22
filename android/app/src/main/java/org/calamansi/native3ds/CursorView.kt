package org.calamansi.native3ds

import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.view.View
import org.calamansi.native3ds.ui.Ui

/** The right stick's cursor over the bottom screen, on whichever display shows it. Takes no touches. */
class CursorView(context: Context) : View(context) {
    private val inner = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = Ui.col(context, R.color.pn_accent) }
    private val outer = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = 0xB0000000.toInt() }
    private var centerX = -1f
    private var centerY = -1f

    /** Moves the cursor to a point of the bottom screen, drawn at [place]: slot, left, top, width, height. Any thread. */
    fun moveTo(place: FloatArray, x: Int, y: Int) {
        val toX = place[1] + (x + 0.5f) / 320f * place[3]
        val toY = place[2] + (y + 0.5f) / 240f * place[4]
        if (toX == centerX && toY == centerY) return
        centerX = toX
        centerY = toY
        postInvalidate()
    }

    fun hide() {
        if (centerX < 0f) return
        centerX = -1f
        postInvalidate()
    }

    override fun onDraw(canvas: Canvas) {
        if (centerX < 0f) return
        val radius = Ui.dp(context, 5f).toFloat()
        canvas.drawCircle(centerX, centerY, radius * 1.4f, outer)
        canvas.drawCircle(centerX, centerY, radius, inner)
    }
}
