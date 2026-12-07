package org.calamansi.native3ds

import android.animation.ValueAnimator
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Path
import android.graphics.RectF
import android.os.SystemClock
import android.view.Choreographer
import android.view.View
import kotlin.math.PI
import kotlin.math.cos
import kotlin.math.floor
import kotlin.math.hypot
import kotlin.math.sin

/**
 * Original Calamansi Native drifting background: soft diagonal grid of illustrated
 * halved calamansi citrus & twin leaves drifting gently behind the launcher.
 * Tapping any citrus bursts citrus droplets outward and regrows it 5s later.
 * Zero per-frame allocations; pauses automatically when not visible or in game.
 */
class CalamansiBackgroundView(context: Context) : View(context), Choreographer.FrameCallback {

    companion object {
        private const val TILE_DP = 54f
        private const val STEP_X_DP = 104f
        private const val STEP_Y_DP = 96f
        private const val SPEED_X_DP = 9.5f
        private const val SPEED_Y_DP = 6.2f
        private const val HIT_DP = 32f
        private const val POP_MS = 280L
        private const val RESPAWN_MS = 5000L
        private const val GROW_MS = 400L
        private const val SHARDS = 8
        private const val MIN_FRAME_NS = 16_000_000L
    }

    private val density = resources.displayMetrics.density
    private val baseAlpha = 42
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG).apply {
        alpha = baseAlpha
    }
    private val dropletPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        color = CalamansiTheme.LIME
    }

    private var sprite: Bitmap? = null
    private var wanted = false
    private var attached = false
    private var posted = false
    private var lastNs = 0L
    private var phaseSec = 0.0
    private val popped = HashMap<Long, Long>()
    var onPop: (() -> Unit)? = null

    init {
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    fun setRunning(on: Boolean) {
        wanted = on
        updateChoreographer()
    }

    private fun isAnimating(): Boolean = wanted && attached && ValueAnimator.areAnimatorsEnabled()

    private fun updateChoreographer() {
        val run = isAnimating()
        if (run && !posted) {
            lastNs = 0L
            posted = true
            Choreographer.getInstance().postFrameCallback(this)
        } else if (!run && posted) {
            posted = false
            Choreographer.getInstance().removeFrameCallback(this)
        }
    }

    override fun doFrame(frameTimeNanos: Long) {
        posted = false
        if (!isAnimating()) return
        if (lastNs == 0L) lastNs = frameTimeNanos
        val dt = frameTimeNanos - lastNs
        if (dt >= MIN_FRAME_NS) {
            phaseSec += dt.coerceAtMost(100_000_000L) / 1e9
            lastNs = frameTimeNanos
            invalidate()
        }
        posted = true
        Choreographer.getInstance().postFrameCallback(this)
    }

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        attached = true
        updateChoreographer()
    }

    override fun onDetachedFromWindow() {
        attached = false
        updateChoreographer()
        super.onDetachedFromWindow()
    }

    private fun cellKey(col: Int, row: Int): Long = (col.toLong() shl 32) xor (row.toLong() and 0xffffffffL)

    fun popAt(x: Float, y: Float): Boolean {
        val sx = STEP_X_DP * density
        val sy = STEP_Y_DP * density
        val ox = (phaseSec * SPEED_X_DP * density).toFloat()
        val oy = (phaseSec * SPEED_Y_DP * density).toFloat()
        val hitR = HIT_DP * density

        val rApprox = floor(((y - oy) / sy).toDouble()).toInt()
        for (row in (rApprox - 1)..(rApprox + 1)) {
            val rowShift = if ((row and 1) != 0) sx * 0.5f else 0f
            val cApprox = floor(((x - ox - rowShift) / sx).toDouble()).toInt()
            for (col in (cApprox - 1)..(cApprox + 1)) {
                val cx = col * sx + rowShift + ox
                val cy = row * sy + oy
                if (hypot((x - cx).toDouble(), (y - cy).toDouble()) <= hitR) {
                    val key = cellKey(col, row)
                    val now = SystemClock.uptimeMillis()
                    val prev = popped[key]
                    if (prev != null && now - prev < RESPAWN_MS + GROW_MS) return false
                    popped[key] = now
                    invalidate()
                    if (!isAnimating()) postInvalidateDelayed(RESPAWN_MS + GROW_MS)
                    onPop?.invoke()
                    return true
                }
            }
        }
        return false
    }

    private fun calamansiBitmap(): Bitmap {
        sprite?.let { return it }
        val px = (TILE_DP * density).toInt().coerceAtLeast(32)
        val bmp = Bitmap.createBitmap(px, px, Bitmap.Config.ARGB_8888)
        val c = Canvas(bmp)
        val cx = px * 0.50f
        val cy = px * 0.54f
        val r = px * 0.34f

        val p = Paint(Paint.ANTI_ALIAS_FLAG)
        // Outer deep calamansi peel ring
        p.color = 0xFF2E7D32.toInt()
        c.drawCircle(cx, cy, r, p)
        // Bright lime pith ring
        p.color = 0xFFBEF264.toInt()
        c.drawCircle(cx, cy, r * 0.87f, p)
        // Ripe golden-orange calamansi pulp
        p.color = 0xFFF59E0B.toInt()
        c.drawCircle(cx, cy, r * 0.78f, p)
        // 7 translucent citrus segments
        p.color = 0xFFFDE68A.toInt()
        p.strokeWidth = px * 0.028f
        p.style = Paint.Style.STROKE
        for (i in 0 until 7) {
            val a = i * (2.0 * PI / 7.0) - PI / 2.0
            c.drawLine(cx, cy, cx + (cos(a) * r * 0.77f).toFloat(), cy + (sin(a) * r * 0.77f).toFloat(), p)
        }
        p.style = Paint.Style.FILL
        c.drawCircle(cx, cy, r * 0.13f, p)

        // Small crisp twin leaf at the top stem
        p.color = 0xFF4ADE80.toInt()
        val leaf = Path().apply {
            moveTo(cx, cy - r * 0.96f)
            quadTo(cx + r * 0.52f, cy - r * 1.46f, cx + r * 0.84f, cy - r * 0.92f)
            quadTo(cx + r * 0.36f, cy - r * 0.78f, cx, cy - r * 0.96f)
            close()
        }
        c.drawPath(leaf, p)

        val leaf2 = Path().apply {
            moveTo(cx, cy - r * 0.96f)
            quadTo(cx - r * 0.36f, cy - r * 1.38f, cx - r * 0.62f, cy - r * 0.96f)
            quadTo(cx - r * 0.25f, cy - r * 0.84f, cx, cy - r * 0.96f)
            close()
        }
        p.color = 0xFF22C55E.toInt()
        c.drawPath(leaf2, p)

        // Subtle highlight arc
        p.color = 0x55FFFFFF
        p.style = Paint.Style.STROKE
        p.strokeWidth = px * 0.03f
        c.drawArc(RectF(cx - r * 0.68f, cy - r * 0.68f, cx + r * 0.68f, cy + r * 0.68f), 205f, 55f, false, p)

        sprite = bmp
        return bmp
    }

    override fun onDraw(canvas: Canvas) {
        val w = width
        val h = height
        if (w <= 0 || h <= 0) return

        val bmp = calamansiBitmap()
        val half = bmp.width * 0.5f
        val sx = STEP_X_DP * density
        val sy = STEP_Y_DP * density
        val ox = (phaseSec * SPEED_X_DP * density).toFloat()
        val oy = (phaseSec * SPEED_Y_DP * density).toFloat()

        val rowMin = floor(((-half - oy) / sy).toDouble()).toInt() - 1
        val rowMax = floor((((h + half) - oy) / sy).toDouble()).toInt() + 1
        val now = SystemClock.uptimeMillis()

        // Evict expired pops cleanly
        if (popped.isNotEmpty()) {
            val it = popped.entries.iterator()
            while (it.hasNext()) {
                if (now - it.next().value > RESPAWN_MS + GROW_MS + 1000L) it.remove()
            }
        }

        for (row in rowMin..rowMax) {
            val rowShift = if ((row and 1) != 0) sx * 0.5f else 0f
            val colMin = floor(((-half - ox - rowShift) / sx).toDouble()).toInt() - 1
            val colMax = floor((((w + half) - ox - rowShift) / sx).toDouble()).toInt() + 1
            val cy = row * sy + oy
            for (col in colMin..colMax) {
                val cx = col * sx + rowShift + ox
                val at = popped[cellKey(col, row)]
                drawCell(canvas, bmp, cx, cy, half, at, now, ((col + row) and 1) != 0)
            }
        }
    }

    private fun drawCell(
        canvas: Canvas,
        bmp: Bitmap,
        cx: Float,
        cy: Float,
        half: Float,
        poppedAt: Long?,
        now: Long,
        odd: Boolean,
    ) {
        var scale = 1f
        var alpha = 1f
        var burst = -1f

        if (poppedAt != null) {
            val age = now - poppedAt
            val anim = ValueAnimator.areAnimatorsEnabled()
            if (age < POP_MS && anim) {
                val t = age / POP_MS.toFloat()
                val e = 1f - (1f - t) * (1f - t)
                scale = 1f + 0.42f * e
                alpha = 1f - t
                burst = e
            } else if (age < RESPAWN_MS || (!anim && age < RESPAWN_MS + GROW_MS)) {
                return
            } else {
                val t = ((age - RESPAWN_MS) / GROW_MS.toFloat()).coerceIn(0f, 1f)
                val o = t - 1f
                scale = (1f + 2.1f * o * o * o + 1.15f * o * o).coerceAtLeast(0f)
                alpha = (t * 2f).coerceAtMost(1f)
            }
        }

        canvas.save()
        canvas.translate(cx, cy)
        if (burst >= 0f) {
            val reach = HIT_DP * density * 1.25f * burst
            val r = 3.0f * density * (1f - burst * 0.55f)
            dropletPaint.alpha = ((baseAlpha * 3).coerceAtMost(230) * (1f - burst)).toInt()
            for (s in 0 until SHARDS) {
                val a = s * (2.0 * PI / SHARDS) + 0.35
                canvas.drawCircle((cos(a) * reach).toFloat(), (sin(a) * reach).toFloat(), r, dropletPaint)
            }
        }
        paint.alpha = Math.round(baseAlpha * alpha)
        canvas.rotate(if (odd) 18f else -14f)
        canvas.scale(scale, scale)
        canvas.drawBitmap(bmp, -half, -half, paint)
        canvas.restore()
        paint.alpha = baseAlpha
    }
}
