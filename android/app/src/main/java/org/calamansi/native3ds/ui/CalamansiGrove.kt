package org.calamansi.native3ds.ui

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.ImageDecoder
import android.graphics.LinearGradient
import android.graphics.Paint
import android.graphics.RadialGradient
import android.graphics.RectF
import android.graphics.Shader
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import org.calamansi.native3ds.R
import kotlin.math.PI
import kotlin.math.ceil
import kotlin.math.cos
import kotlin.math.floor
import kotlin.math.hypot
import kotlin.math.min
import kotlin.math.sin

/**
 * The Pomelo theme's background: a pomelo grove seen in three depths. Far away fruit and flowering tips out of focus, then boughs with fruit and blossom,
 * and nearest cut and whole pomelos, segments, blossoms, leaves and loose petals. Each depth is a hand-placed tile that repeats and drifts at its own
 * speed, so the field has no seam, over one screen or two. In the sun by day, moonlit at night (Android's dark mode). A tap on a loose fruit bursts it into
 * drops of juice; it grows back.
 *
 * Everything is in dp of the field. The pictures are rendered by tools/pomelo_art.py, which also keeps them quiet enough for text (ThemesTest). They are
 * read once per density, off the main thread: the first frame shows the sky, then they fade in. A frame only places them.
 */
object CalamansiGrove {
    /** The sky behind the pictures, and how strongly they stand before it */
    internal class Light(val skyTop: Int, val skyLow: Int, val sun: Int, val strength: Float)

    internal val NIGHT = Light(skyTop = 0xFF0F1D14.toInt(), skyLow = 0xFF070D09.toInt(), sun = 0x26F2B8A0, strength = 1f)
    internal val DAY = Light(skyTop = 0xFFFBFBF0.toInt(), skyLow = 0xFFEFF4DC.toInt(), sun = 0x66FFE6A8, strength = 0.9f)

    private enum class Kind(val night: Int, val day: Int, val pops: Boolean = false) {
        FAR_WHOLE(R.drawable.pomelo_far_whole_night, R.drawable.pomelo_far_whole_day), FAR_SLICE(R.drawable.pomelo_far_slice_night, R.drawable.pomelo_far_slice_day),
        FAR_LEAVES(R.drawable.pomelo_far_leaves_night, R.drawable.pomelo_far_leaves_day),
        BOUGH(R.drawable.pomelo_bough_night, R.drawable.pomelo_bough_day), SPRIG(R.drawable.pomelo_sprig_night, R.drawable.pomelo_sprig_day),
        HALF(R.drawable.pomelo_half_night, R.drawable.pomelo_half_day, true), SLICE(R.drawable.pomelo_slice_night, R.drawable.pomelo_slice_day, true),
        WHOLE(R.drawable.pomelo_whole_night, R.drawable.pomelo_whole_day, true), SEGMENT(R.drawable.pomelo_segment_night, R.drawable.pomelo_segment_day, true),
        BLOSSOM(R.drawable.pomelo_blossom_night, R.drawable.pomelo_blossom_day), LEAF(R.drawable.pomelo_leaf_night, R.drawable.pomelo_leaf_day),
        PETAL(R.drawable.pomelo_petal_night, R.drawable.pomelo_petal_day), DROP(R.drawable.pomelo_drop_night, R.drawable.pomelo_drop_day),
    }

    /** size: across, dp. turn: degrees at rest. spin: degrees a second. The rest sway a few degrees */
    private class Item(val kind: Kind, val x: Float, val y: Float, val size: Float, val turn: Float, val spin: Float = 0f)

    /** One depth: its tile (dp), its drift (dp a second), how strongly it shows, and what is on it. pops: its fruit answer a tap */
    private class Depth(val w: Float, val h: Float, val vx: Float, val vy: Float, val share: Float, val pops: Boolean, vararg val items: Item)

    private val DEPTHS = arrayOf(
        Depth(
            900f, 700f, 1.6f, 1.0f, 1f, false,
            Item(Kind.FAR_LEAVES, 150f, 130f, 330f, 0f), Item(Kind.FAR_WHOLE, 470f, 110f, 210f, 8f), Item(Kind.FAR_LEAVES, 720f, 320f, 360f, 170f),
            Item(Kind.FAR_SLICE, 250f, 450f, 250f, -10f), Item(Kind.FAR_LEAVES, 500f, 600f, 280f, 80f), Item(Kind.FAR_WHOLE, 830f, 620f, 170f, -12f),
        ),
        Depth(
            980f, 760f, 3.2f, 2.0f, 0.8f, false,
            Item(Kind.BOUGH, 200f, 190f, 370f, 0f), Item(Kind.SPRIG, 640f, 120f, 240f, 14f), Item(Kind.BOUGH, 740f, 480f, 330f, -8f),
            Item(Kind.SPRIG, 300f, 570f, 270f, 175f), Item(Kind.SPRIG, 940f, 710f, 200f, -60f),
        ),
        Depth(
            920f, 700f, 5.4f, 3.6f, 1f, true,
            Item(Kind.SLICE, 110f, 120f, 150f, 10f, 1.6f), Item(Kind.WHOLE, 450f, 80f, 136f, -8f), Item(Kind.PETAL, 285f, 60f, 28f, 40f, 9f),
            Item(Kind.BLOSSOM, 690f, 170f, 96f, 0f, -1.4f), Item(Kind.PETAL, 830f, 70f, 22f, 110f, -7f), Item(Kind.SEGMENT, 330f, 300f, 84f, -24f),
            Item(Kind.LEAF, 540f, 300f, 112f, 32f), Item(Kind.HALF, 800f, 400f, 226f, 6f), Item(Kind.BLOSSOM, 90f, 430f, 70f, 30f, 1.8f),
            Item(Kind.PETAL, 215f, 480f, 20f, 300f, -8f), Item(Kind.SLICE, 585f, 545f, 112f, 35f, -2f), Item(Kind.WHOLE, 300f, 610f, 120f, 14f),
            Item(Kind.PETAL, 745f, 620f, 26f, 160f, 7f), Item(Kind.LEAF, 40f, 620f, 90f, 200f),
        ),
    )

    // ---- A frame ----

    /** The theme's field, its part at (ox, oy) of vw x vh, on a canvas already in dp of the field (Backdrop.paint) */
    @JvmStatic
    fun paint(c: Canvas, ctx: Context, ox: Float, oy: Float, fw: Float, fh: Float, vw: Float, vh: Float, d: Float, t: Double) {
        val night = Themes.night(ctx)
        val light = if (night) NIGHT else DAY
        sky(c, light, ox, oy, fw, fh, vw, vh)
        val art = art(ctx, night, min(d, 4f)) ?: return
        val now = SystemClock.uptimeMillis()
        popped.values.removeAll { now - it > AWAY_MS + GROW_MS }
        val moves = android.animation.ValueAnimator.areAnimatorsEnabled() && !Backdrop.reduced(ctx)
        val there = if (moves) ((now - art.since) / FADE_MS.toFloat()).coerceIn(0f, 1f) else 1f
        if (there < 1f) redraw()
        for (depth in DEPTHS) {
            val strength = 255 * depth.share * light.strength * there
            BITMAP.alpha = strength.toInt()
            place(depth, ox, oy, vw, vh, t) { item, key, x, y ->
                var scale = 1f
                val at = if (depth.pops) popped[key] else null
                if (at != null) {
                    val age = now - at
                    if (moves && age < BURST_MS) {
                        burst(c, art, x, y, item.size, age / BURST_MS.toFloat())
                        BITMAP.alpha = strength.toInt()
                    }
                    if (age < AWAY_MS) return@place
                    scale = Motion.OVERSHOOT.getInterpolation(((age - AWAY_MS) / GROW_MS.toFloat()).coerceIn(0f, 1f))
                }
                val sway = if (item.spin != 0f) ((item.spin * t) % 360.0).toFloat() else (3.0 * sin(t * 0.35 + item.x)).toFloat()
                put(c, art, item.kind, x, y, item.turn + sway, scale * item.size)
            }
        }
        BITMAP.alpha = 255
    }

    /** A picture with its middle at (x, y), size across */
    private fun put(c: Canvas, art: Art, kind: Kind, x: Float, y: Float, turn: Float, size: Float) {
        c.save()
        c.translate(x, y)
        c.rotate(turn)
        AT.set(-size / 2, -size / 2, size / 2, size / 2)
        c.drawBitmap(art.of.getValue(kind), null, AT, BITMAP)
        c.restore()
    }

    /** Every item of a depth that shows in the view's part of the field at t, with its place there and a key that stays with it while the tile repeats */
    private inline fun place(depth: Depth, ox: Float, oy: Float, vw: Float, vh: Float, t: Double, each: (Item, Long, Float, Float) -> Unit) {
        val dx = t * depth.vx
        val dy = t * depth.vy
        val reach = 200f   // more than half the largest picture
        for (row in floor((oy - reach - dy) / depth.h).toLong()..floor((oy + vh + reach - dy) / depth.h).toLong()) {
            for (col in floor((ox - reach - dx) / depth.w).toLong()..floor((ox + vw + reach - dx) / depth.w).toLong()) {
                for ((i, item) in depth.items.withIndex()) {
                    val x = (col * depth.w + item.x + dx).toFloat()
                    val y = (row * depth.h + item.y + dy).toFloat()
                    val r = item.size / 2
                    if (x + r < ox || x - r > ox + vw || y + r < oy || y - r > oy + vh) continue
                    each(item, (row * 1_000_003L + col) * 64 + i, x, y)
                }
            }
        }
    }

    private val SKIES = HashMap<Triple<Light, Float, Float>, List<Shader>>()

    /** The ground, and sun from the upper right */
    private fun sky(c: Canvas, p: Light, ox: Float, oy: Float, fw: Float, fh: Float, vw: Float, vh: Float) {
        if (SKIES.size > 16) SKIES.clear()   // the Theme page's previews each have a size
        for (light in SKIES.getOrPut(Triple(p, fw, fh)) {
            listOf(
                LinearGradient(0f, 0f, 0f, fh, p.skyTop, p.skyLow, Shader.TileMode.CLAMP),
                RadialGradient(fw * 0.84f, -fw * 0.04f, fw * 0.62f, p.sun, p.sun and 0xFFFFFF, Shader.TileMode.CLAMP),
            )
        }) {
            FILL.shader = light
            c.drawRect(ox, oy, ox + vw, oy + vh, FILL)
        }
        FILL.shader = null
    }

    // ---- A tap ----

    private const val BURST_MS = 420L
    const val AWAY_MS = 4500L
    const val GROW_MS = 520L

    /** The fruit that burst, by their key, with when (uptime, ms) */
    private val popped = HashMap<Long, Long>()

    /** A tap at (x, y) of the field, which last drew at t: the loose fruit there bursts. True when there was one */
    @JvmStatic
    fun pop(x: Float, y: Float, t: Double): Boolean {
        val now = SystemClock.uptimeMillis()
        for (depth in DEPTHS) if (depth.pops) place(depth, x, y, 0f, 0f, t) { item, key, ix, iy ->
            if (item.kind.pops && key !in popped && hypot(x - ix, y - iy) < item.size / 2) {
                popped[key] = now
                return true
            }
        }
        return false
    }

    /** Drops of juice flying out of a fruit, f of the way */
    private fun burst(c: Canvas, art: Art, x: Float, y: Float, size: Float, f: Float) {
        val e = 1 - (1 - f) * (1 - f)
        for (i in 0 until 12) {
            val a = i * 2 * PI / 12 + 0.3
            val far = size * (0.18f + 0.52f * e) * if (i % 2 == 0) 1f else 0.68f
            BITMAP.alpha = (255 * min(1f, 2 * (1 - f))).toInt()
            put(c, art, Kind.DROP, x + (cos(a) * far).toFloat(), y + (sin(a) * far).toFloat() + 14 * f * f, i * 40f, min(18f, size * if (i % 3 == 0) 0.13f else 0.08f) * (1 - 0.4f * f))
        }
    }

    // ---- The pictures ----

    private const val FADE_MS = 360L
    private val FILL = Paint(Paint.ANTI_ALIAS_FLAG)
    private val BITMAP = Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG)
    private val AT = RectF()
    private val MAIN by lazy { Handler(Looper.getMainLooper()) }

    /** One light's pictures for one density, there since (uptime, ms) */
    private class Art(val of: Map<Kind, Bitmap>, val since: Long)

    /** Main thread only. A key without pictures: they are being read, or could not be */
    private val ART = HashMap<Pair<Boolean, Float>, Art?>()

    private fun art(ctx: Context, night: Boolean, d: Float): Art? {
        val key = night to d
        if (key !in ART) {
            ART.keys.removeAll { it.first != night }   // dark mode changed: the other set goes
            ART[key] = null
            val app = ctx.applicationContext
            Thread({
                try {
                    val of = Kind.entries.associateWith { read(app, it, night, d).apply { prepareToDraw() } }
                    MAIN.post {
                        if (key in ART) ART[key] = Art(of, SystemClock.uptimeMillis())
                        Backdrop.redraw()
                    }
                } catch (e: Exception) {
                    Log.w("CalamansiThemes", "the theme's pictures: $e")
                } catch (e: OutOfMemoryError) {
                    Log.w("CalamansiThemes", "the theme's pictures: $e")
                }
            }, "calamansi-grove").start()
        }
        return ART[key]
    }

    /** A picture at the largest size it is placed at (its own size at most), in plain memory: a hardware bitmap came up as a black square now and then */
    private fun read(app: Context, kind: Kind, night: Boolean, d: Float): Bitmap =
        ImageDecoder.decodeBitmap(ImageDecoder.createSource(app.resources, if (night) kind.night else kind.day)) { decoder, info, _ ->
            val dp = DEPTHS.flatMap { it.items.toList() }.filter { it.kind == kind }.maxOfOrNull { it.size } ?: 18f
            val px = min(ceil(dp * d).toInt(), info.size.width)
            decoder.setTargetSize(px, px)
            decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
        }

    private var asked = false

    /** Another frame for every view that shows the field, while the pictures fade in (a still one, a preview, asks for none itself) */
    private fun redraw() {
        if (asked) return
        asked = true
        MAIN.post {
            asked = false
            Backdrop.redraw()
        }
    }
}
