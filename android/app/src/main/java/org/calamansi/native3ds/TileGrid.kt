package org.calamansi.native3ds

import android.content.Context
import android.view.ViewGroup
import org.calamansi.native3ds.ui.Ui

/** Children in columns of one width. A row is as high as its highest child. */
class TileGrid(context: Context, private val columns: Int, gapDp: Int) : ViewGroup(context) {
    private val gap = Ui.dp(context, gapDp.toFloat())

    init {
        // a focused cover grows a little past its cell
        clipChildren = false
        clipToPadding = false
    }

    private fun width(all: Int) = (all - (columns - 1) * gap) / columns

    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        val all = MeasureSpec.getSize(widthMeasureSpec)
        val cell = MeasureSpec.makeMeasureSpec(width(all), MeasureSpec.EXACTLY)
        var height = 0
        for (row in rows()) {
            for (v in row) v.measure(cell, MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED))
            height += row.maxOf { it.measuredHeight } + gap
        }
        setMeasuredDimension(all, (height - gap).coerceAtLeast(0))
    }

    override fun onLayout(changed: Boolean, l: Int, t: Int, r: Int, b: Int) {
        val step = width(r - l) + gap
        var top = 0
        for (row in rows()) {
            row.forEachIndexed { i, v ->
                val left = if (layoutDirection == LAYOUT_DIRECTION_RTL) r - l - i * step - v.measuredWidth else i * step
                v.layout(left, top, left + v.measuredWidth, top + v.measuredHeight)
            }
            top += row.maxOf { it.measuredHeight } + gap
        }
    }

    private fun rows() = (0 until childCount).map(::getChildAt).chunked(columns)

    override fun generateDefaultLayoutParams(): LayoutParams = LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT)
}
