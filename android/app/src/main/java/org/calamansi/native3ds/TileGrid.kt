package org.calamansi.native3ds

import android.content.Context
import android.view.View
import android.view.ViewGroup

/**
 * Responsive square cover grid inspired by handheld console launchers:
 * automatically chooses columns to fit landscape handhelds (4-5 cols on AYN Thor)
 * and portrait phones (2-3 cols), keeping uniform row heights and supporting
 * full-width SPAN banners (e.g. live AOT build progress card).
 */
class TileGrid(
    context: Context,
    minTileDp: Int = 152,
    gapDp: Int = 12,
) : ViewGroup(context) {

    companion object {
        const val SPAN = "span"
    }

    private val minTile = CalamansiTheme.dp(context, minTileDp)
    private val gap = CalamansiTheme.dp(context, gapDp)
    private var lefts = IntArray(0)
    private var tops = IntArray(0)

    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        val w = MeasureSpec.getSize(widthMeasureSpec)
        val cols = ((w + gap) / (minTile + gap)).coerceAtLeast(1)
        val tile = (w - (cols - 1) * gap) / cols
        val n = childCount
        if (lefts.size != n) {
            lefts = IntArray(n)
            tops = IntArray(n)
        }

        var y = 0
        var col = 0
        var rowStart = 0
        var rowH = 0

        for (i in 0 until n) {
            val v = getChildAt(i)
            if (v.visibility == GONE) continue
            val isSpan = SPAN == v.tag
            if (isSpan || col == cols) {
                if (col > 0) {
                    fixRow(rowStart, i, tile, rowH)
                    y += rowH + gap
                }
                col = 0
                rowH = 0
                rowStart = i
            }
            if (isSpan) {
                v.measure(
                    MeasureSpec.makeMeasureSpec(w, MeasureSpec.EXACTLY),
                    MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED),
                )
                lefts[i] = 0
                tops[i] = y
                y += v.measuredHeight + gap
                rowStart = i + 1
                continue
            }
            v.measure(
                MeasureSpec.makeMeasureSpec(tile, MeasureSpec.EXACTLY),
                MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED),
            )
            // Slightly taller than square so icon + 2-line title + status pill breathe cleanly
            val preferredH = (tile * 1.12f).toInt()
            rowH = maxOf(rowH, preferredH, v.measuredHeight)
            lefts[i] = col * (tile + gap)
            tops[i] = y
            col++
        }
        if (col > 0) {
            fixRow(rowStart, n, tile, rowH)
            y += rowH + gap
        }
        setMeasuredDimension(w, (y - gap).coerceAtLeast(0))
    }

    private fun fixRow(from: Int, to: Int, tile: Int, rowH: Int) {
        for (i in from until to) {
            val v = getChildAt(i)
            if (v.visibility == GONE || SPAN == v.tag) continue
            v.measure(
                MeasureSpec.makeMeasureSpec(tile, MeasureSpec.EXACTLY),
                MeasureSpec.makeMeasureSpec(rowH, MeasureSpec.EXACTLY),
            )
        }
    }

    override fun onLayout(changed: Boolean, l: Int, t: Int, r: Int, b: Int) {
        for (i in 0 until childCount) {
            val v = getChildAt(i)
            if (v.visibility == GONE) continue
            v.layout(lefts[i], tops[i], lefts[i] + v.measuredWidth, tops[i] + v.measuredHeight)
        }
    }

    override fun generateDefaultLayoutParams(): LayoutParams =
        LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT)
}
