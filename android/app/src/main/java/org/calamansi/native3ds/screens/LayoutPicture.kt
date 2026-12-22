package org.calamansi.native3ds.screens

import android.content.Context
import android.graphics.Canvas
import android.graphics.ColorFilter
import android.graphics.Paint
import android.graphics.PixelFormat
import android.graphics.drawable.Drawable
import android.view.View
import android.view.ViewGroup
import android.widget.ArrayAdapter
import android.widget.ListAdapter
import android.widget.TextView
import org.calamansi.native3ds.R
import org.calamansi.native3ds.ui.Ui

/** A small drawing of a layout: the display, with the top screen in one colour and the bottom one in another. */
class LayoutPicture(context: Context, layout: String, private val upright: Boolean) : Drawable() {
    /** A screen in the console's pixels; [opens]: it is there only when the player opens it. */
    private class Part(val bottom: Boolean, val x: Float, val y: Float, val width: Float, val opens: Boolean = false) {
        val height = if (bottom) width * 0.75f else width * 0.6f
    }

    private val parts: List<Part> = when (layout) {
        "large_top" -> listOf(Part(false, 0f, 0f, 400f), Part(true, 400f, 120f, 160f))
        "large_both" -> listOf(Part(false, 0f, 0f, 400f), Part(false, 400f, 0f, 160f), Part(true, 400f, 120f, 160f))
        "side_by_side" -> listOf(Part(false, 0f, 0f, 400f), Part(true, 400f, 0f, 320f))
        "stacked" -> listOf(Part(false, 0f, 0f, 400f), Part(true, 40f, 240f, 320f))
        "picture_in_picture" -> listOf(Part(false, 0f, 0f, 400f), Part(true, 280f, 150f, 120f))
        "one_screen" -> listOf(Part(false, 0f, 0f, 400f), Part(true, 80f, 60f, 240f, opens = true))
        "top_only" -> listOf(Part(false, 0f, 0f, 400f))
        "bottom_only" -> listOf(Part(true, 0f, 0f, 320f))
        else -> listOf(Part(false, 60f, 0f, 320f), Part(true, 0f, 130f, 190f))
    }
    private val top = Ui.col(context, R.color.pn_accent)
    private val bottom = Ui.col(context, R.color.pn_leaf)
    private val frame = Ui.col(context, R.color.pn_text_2)
    private val line = Ui.dp(context, 1.5f).toFloat()
    private val long = Ui.dp(context, 64f)
    private val short = Ui.dp(context, 36f)
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)

    override fun getIntrinsicWidth() = if (upright) short else long
    override fun getIntrinsicHeight() = if (upright) long else short

    override fun draw(canvas: Canvas) {
        val room = 2 * line
        val across = parts.maxOf { it.x + it.width }
        val high = parts.maxOf { it.y + it.height }
        val scale = minOf((bounds.width() - 2 * room) / across, (bounds.height() - 2 * room) / high)
        val left = bounds.exactCenterX() - across * scale / 2
        val from = if (upright) bounds.top + room else bounds.exactCenterY() - high * scale / 2 // upright the screens are at the top
        for (part in parts) {
            paint.color = if (part.bottom) bottom else top
            paint.style = if (part.opens) Paint.Style.STROKE else Paint.Style.FILL
            paint.strokeWidth = line
            val x = left + part.x * scale
            val y = from + part.y * scale
            if (part.opens) paint.color = frame
            val gap = line / 3 // two screens of a like colour stay two
            canvas.drawRect(x + gap, y + gap, x + part.width * scale - gap, y + part.height * scale - gap, paint)
        }
        paint.color = frame
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = line
        canvas.drawRect(bounds.left + line / 2, bounds.top + line / 2, bounds.right - line / 2, bounds.bottom - line / 2, paint)
    }

    override fun setAlpha(alpha: Int) {}
    override fun setColorFilter(filter: ColorFilter?) {}

    @Deprecated("Android asks for it up to version 28")
    override fun getOpacity() = PixelFormat.TRANSLUCENT

    companion object {
        /** The names of a choice of layouts with their pictures beside them, for a sheet's list. A null layout has none. */
        fun list(context: Context, choices: List<Pair<Any?, String>>, upright: Boolean): ListAdapter =
            object : ArrayAdapter<String>(context, android.R.layout.select_dialog_singlechoice, choices.map { it.second }) {
                override fun getView(position: Int, old: View?, parent: ViewGroup): View = super.getView(position, old, parent).also { view ->
                    val name = view as TextView
                    val picture = (choices[position].first as? String)?.let { LayoutPicture(context, it, upright) }
                    picture?.setBounds(0, 0, picture.intrinsicWidth, picture.intrinsicHeight)
                    // the mark of the choice is at the start
                    name.setCompoundDrawablesRelative(name.compoundDrawablesRelative[0], null, picture, null)
                }
            }
    }
}
