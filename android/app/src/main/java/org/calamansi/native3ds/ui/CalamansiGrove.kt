package org.calamansi.native3ds.ui

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BlurMaskFilter
import android.graphics.Canvas
import android.graphics.LinearGradient
import android.graphics.Paint
import android.graphics.Path
import android.graphics.RadialGradient
import android.graphics.RectF
import android.graphics.Shader
import android.os.SystemClock
import kotlin.math.PI
import kotlin.math.ceil
import kotlin.math.cos
import kotlin.math.floor
import kotlin.math.hypot
import kotlin.math.min
import kotlin.math.sin
import kotlin.math.sqrt

/**
 * The Calamansi theme's background: a grove seen in three depths. Far away soft leaf shadows, then sprigs with fruit and blossom, and nearest cut slices,
 * whole fruit, blossoms and loose petals. Each depth is a hand-placed tile that repeats and drifts at its own speed, so the field has no seam, over one
 * screen or two. Light by day, dark at night (Android's dark mode). A tap on a loose fruit bursts it into drops; it grows back.
 *
 * Everything is in dp of the field. The pictures are drawn once per density into bitmaps; a frame only places them.
 */
object CalamansiGrove {
    /** The pictures' colours. Quiet on purpose: text sits on them, and ThemesTest holds each at its depth's strength against the quiet text's colour */
    internal class Palette(
        val leaf: Int, val leafShade: Int, val vein: Int, val stem: Int,
        val fruitLit: Int, val fruit: Int, val fruitShade: Int,
        val rind: Int, val zest: Int, val pith: Int, val pulpLit: Int, val pulp: Int,
        val petal: Int, val petalShade: Int, val stamen: Int,
        val far: Int, val skyTop: Int, val skyLow: Int, val sun: Int, val strength: Float,
    ) {
        /** What a frame can put under text (the far shadows and the sky are fainter than these) */
        val inks get() = intArrayOf(leaf, leafShade, vein, stem, fruitLit, fruit, fruitShade, rind, zest, pith, pulpLit, pulp, petal, petalShade, stamen)
    }

    internal val NIGHT = Palette(
        leaf = 0xFF3F7A46.toInt(), leafShade = 0xFF2C5C37.toInt(), vein = 0xFF6FA36A.toInt(), stem = 0xFF4B6B3C.toInt(),
        fruitLit = 0xFF9DBB45.toInt(), fruit = 0xFF6E9A2E.toInt(), fruitShade = 0xFF36611F.toInt(),
        rind = 0xFF3F7326.toInt(), zest = 0xFF8FB53A.toInt(), pith = 0xFFB3B98A.toInt(), pulpLit = 0xFFD3A23C.toInt(), pulp = 0xFFB9791F.toInt(),
        petal = 0xFFA9B89C.toInt(), petalShade = 0xFF7E9873.toInt(), stamen = 0xFFCFA03A.toInt(),
        far = 0xFF1B3324.toInt(), skyTop = 0xFF0E1A12.toInt(), skyLow = 0xFF070D09.toInt(), sun = 0x24FBBF24, strength = 0.28f,
    )
    internal val DAY = Palette(
        leaf = 0xFF6FAE55.toInt(), leafShade = 0xFF529647.toInt(), vein = 0xFFD9EBC0.toInt(), stem = 0xFF8C9A5A.toInt(),
        fruitLit = 0xFFDDF07A.toInt(), fruit = 0xFFA9D043.toInt(), fruitShade = 0xFF6FA436.toInt(),
        rind = 0xFF6FA83A.toInt(), zest = 0xFFC2E05A.toInt(), pith = 0xFFFFFCE6.toInt(), pulpLit = 0xFFFFD96A.toInt(), pulp = 0xFFF5AE35.toInt(),
        petal = 0xFFFFFFFF.toInt(), petalShade = 0xFFC9DDAE.toInt(), stamen = 0xFFEDB12E.toInt(),
        far = 0xFFDFEAC2.toInt(), skyTop = 0xFFFBFBF0.toInt(), skyLow = 0xFFF0F4DC.toInt(), sun = 0x66FFE28A, strength = 0.42f,
    )

    private enum class Kind { FAR_LEAVES, FAR_FRUIT, BOUGH, SPRIG, SLICE, FRUIT, BLOSSOM, PETAL }

    /** size: across, dp. turn: degrees at rest. spin: degrees a second. The rest sway a few degrees */
    private class Item(val kind: Kind, val x: Float, val y: Float, val size: Float, val turn: Float, val spin: Float = 0f)

    /** One depth: its tile (dp), its drift (dp a second), how strongly it shows, and what is on it. pops: its fruit answer a tap */
    private class Depth(val w: Float, val h: Float, val vx: Float, val vy: Float, val share: Float, val pops: Boolean, vararg val items: Item)

    private val DEPTHS = arrayOf(
        Depth(
            900f, 700f, 1.6f, 1.0f, 1f, false,
            Item(Kind.FAR_LEAVES, 170f, 150f, 330f, 20f), Item(Kind.FAR_FRUIT, 470f, 90f, 120f, 0f), Item(Kind.FAR_LEAVES, 690f, 330f, 380f, 200f),
            Item(Kind.FAR_FRUIT, 250f, 480f, 160f, 0f), Item(Kind.FAR_LEAVES, 440f, 600f, 280f, 110f), Item(Kind.FAR_FRUIT, 830f, 620f, 90f, 0f),
        ),
        Depth(
            980f, 760f, 3.2f, 2.0f, 0.86f, false,
            Item(Kind.BOUGH, 210f, 190f, 330f, -14f), Item(Kind.SPRIG, 640f, 120f, 210f, 24f), Item(Kind.BOUGH, 730f, 470f, 290f, 168f),
            Item(Kind.SPRIG, 300f, 560f, 240f, 205f), Item(Kind.SPRIG, 940f, 690f, 170f, -40f),
        ),
        Depth(
            860f, 660f, 5.4f, 3.6f, 1f, true,
            Item(Kind.SLICE, 110f, 120f, 92f, 10f, 2.2f), Item(Kind.FRUIT, 420f, 60f, 54f, -16f), Item(Kind.PETAL, 250f, 60f, 20f, 40f, 9f),
            Item(Kind.BLOSSOM, 640f, 170f, 56f, 0f, -1.6f), Item(Kind.PETAL, 780f, 60f, 16f, 110f, -7f), Item(Kind.SLICE, 330f, 300f, 60f, 80f, -3f),
            Item(Kind.PETAL, 505f, 285f, 18f, 200f, 8f), Item(Kind.FRUIT, 770f, 360f, 66f, 22f), Item(Kind.BLOSSOM, 90f, 420f, 42f, 30f, 2f),
            Item(Kind.PETAL, 215f, 470f, 16f, 300f, -8f), Item(Kind.SLICE, 580f, 520f, 118f, 35f, -1.7f), Item(Kind.FRUIT, 300f, 600f, 44f, 40f),
            Item(Kind.PETAL, 730f, 610f, 20f, 160f, 7f),
        ),
    )

    internal val SHARE = DEPTHS.maxOf { it.share }

    // ---- A frame ----

    /** The theme's field, its part at (ox, oy) of vw x vh, on a canvas already in dp of the field (Backdrop.paint) */
    @JvmStatic
    fun paint(c: Canvas, ctx: Context, ox: Float, oy: Float, fw: Float, fh: Float, vw: Float, vh: Float, d: Float, t: Double) {
        val night = Themes.night(ctx)
        val p = if (night) NIGHT else DAY
        val art = art(night, min(d, 3f))
        sky(c, p, ox, oy, fw, fh, vw, vh)
        val now = SystemClock.uptimeMillis()
        popped.values.removeAll { now - it > AWAY_MS + GROW_MS }
        val moves = android.animation.ValueAnimator.areAnimatorsEnabled()
        for ((n, depth) in DEPTHS.withIndex()) {
            BITMAP.alpha = (255 * depth.share * if (n == 0) 1f else p.strength).toInt()
            place(depth, ox, oy, vw, vh, t) { item, key, x, y ->
                var scale = 1f
                val at = if (depth.pops) popped[key] else null
                if (at != null) {
                    val age = now - at
                    if (moves && age < BURST_MS) burst(c, p, x, y, item.size, age / BURST_MS.toFloat())
                    if (age < AWAY_MS) return@place
                    scale = Motion.OVERSHOOT.getInterpolation(((age - AWAY_MS) / GROW_MS.toFloat()).coerceIn(0f, 1f))
                }
                val b = art.getValue(item.kind)
                val sway = if (item.spin != 0f) ((item.spin * t) % 360.0).toFloat() else (3.0 * sin(t * 0.35 + item.x)).toFloat()
                c.save()
                c.translate(x, y)
                c.rotate(item.turn + sway)
                val s = scale * item.size / b.width
                c.scale(s, s)
                c.drawBitmap(b, -b.width / 2f, -b.height / 2f, BITMAP)
                c.restore()
            }
        }
        BITMAP.alpha = 255
    }

    /** Every item of a depth that shows in the view's part of the field at t, with its place there and a key that stays with it while the tile repeats */
    private inline fun place(depth: Depth, ox: Float, oy: Float, vw: Float, vh: Float, t: Double, each: (Item, Long, Float, Float) -> Unit) {
        val dx = t * depth.vx
        val dy = t * depth.vy
        val reach = 200f   // half the largest picture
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

    private val SKIES = HashMap<Triple<Palette, Float, Float>, List<Shader>>()

    /** The ground, and sun from the upper right */
    private fun sky(c: Canvas, p: Palette, ox: Float, oy: Float, fw: Float, fh: Float, vw: Float, vh: Float) {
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

    /** A tap at (x, y) of the field, which last drew at t: the loose fruit or slice there bursts. True when there was one */
    @JvmStatic
    fun pop(x: Float, y: Float, t: Double): Boolean {
        val now = SystemClock.uptimeMillis()
        for (depth in DEPTHS) if (depth.pops) place(depth, x, y, 0f, 0f, t) { item, key, ix, iy ->
            if ((item.kind == Kind.FRUIT || item.kind == Kind.SLICE) && key !in popped && hypot(x - ix, y - iy) < item.size / 2) {
                popped[key] = now
                return true
            }
        }
        return false
    }

    /** Drops of juice flying out of a fruit, f of the way */
    private fun burst(c: Canvas, p: Palette, x: Float, y: Float, size: Float, f: Float) {
        val e = 1 - (1 - f) * (1 - f)
        for (i in 0 until 10) {
            val a = i * 2 * PI / 10 + 0.3
            val far = size * (0.25f + 0.65f * e) * if (i % 2 == 0) 1f else 0.72f
            FILL.color = if (i % 2 == 0) p.pulpLit else p.zest
            FILL.alpha = (190 * (1 - f)).toInt()
            c.drawCircle(x + (cos(a) * far).toFloat(), y + (sin(a) * far).toFloat() + 14 * f * f, size * 0.055f * (1 - 0.5f * f), FILL)
        }
        FILL.alpha = 255
    }

    // ---- The pictures ----

    private val FILL = Paint(Paint.ANTI_ALIAS_FLAG)
    private val BITMAP = Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG)
    private val ART = HashMap<Pair<Boolean, Float>, Map<Kind, Bitmap>>()

    /** The pictures for a density, each at the largest size it is placed at (both screens of a handheld may differ) */
    private fun art(night: Boolean, d: Float): Map<Kind, Bitmap> = ART.getOrPut(night to d) {
        ART.keys.removeAll { it.first != night }   // dark mode changed: the other set goes
        Kind.entries.associateWith { kind ->
            val dp = DEPTHS.flatMap { it.items.toList() }.filter { it.kind == kind }.maxOf { it.size }
            val q = if (kind.name.startsWith("FAR")) 0.5f else d   // soft ones need no detail
            val px = ceil(dp * q).toInt()
            Bitmap.createBitmap(px, px, Bitmap.Config.ARGB_8888).also {
                val c = Canvas(it)
                c.translate(px / 2f, px / 2f)
                c.scale(px / 2f, px / 2f)   // the picture's half is 1
                draw(c, kind, if (night) NIGHT else DAY)
            }
        }
    }

    private fun draw(c: Canvas, kind: Kind, p: Palette) {
        when (kind) {
            Kind.FAR_LEAVES -> {
                val u = 100f   // a mask blur's radius has a fixed part of half a unit: units this small keep it out of the picture
                val soft = fill(p.far).apply { maskFilter = BlurMaskFilter(0.05f * u, BlurMaskFilter.Blur.NORMAL) }
                for ((x, y, turn, len) in listOf(P(-0.7f, 0.1f, -58f, 0.8f), P(-0.45f, 0.1f, 40f, 0.75f), P(-0.15f, 0.05f, -36f, 0.9f), P(0.05f, 0.05f, 52f, 0.7f), P(0.25f, 0f, -4f, 0.62f))) {
                    c.save()
                    c.translate(x, y)
                    c.rotate(turn)
                    c.scale(1 / u, 1 / u)
                    c.drawPath(leafPath(len * u, len * 0.25f * u), soft)
                    c.restore()
                }
            }
            Kind.FAR_FRUIT -> c.drawCircle(0f, 0f, 1f, fill(p.far).apply {
                shader = RadialGradient(0f, 0f, 1f, intArrayOf(p.far, p.far, p.far and 0xFFFFFF), floatArrayOf(0f, 0.6f, 1f), Shader.TileMode.CLAMP)
            })
            Kind.BOUGH -> bough(c, p)
            Kind.SPRIG -> sprig(c, p)
            Kind.SLICE -> slice(c, p, 0.96f)
            Kind.FRUIT -> {
                leafAt(c, p, 0.04f, -0.5f, -28f, 0.86f)
                leafAt(c, p, -0.04f, -0.5f, 212f, 0.62f)
                at(c, 0f, 0.16f, 0f) { fruit(c, p, 0.74f) }
            }
            Kind.BLOSSOM -> blossom(c, p, 0.95f)
            Kind.PETAL -> at(c, 0f, 0.9f, 0f) { petal(c, p, 1.75f) }
        }
    }

    private data class P(val x: Float, val y: Float, val turn: Float, val len: Float)

    /** A hanging branch: leaves in pairs along a bent stem, three fruit under it, one blossom at its tip */
    private fun bough(c: Canvas, p: Palette) {
        val stem = Path().apply { moveTo(-0.94f, -0.26f); cubicTo(-0.5f, -0.46f, 0.05f, -0.4f, 0.8f, -0.02f) }
        for (q in listOf(P(-0.72f, -0.35f, -64f, 0.42f), P(-0.5f, -0.39f, 118f, 0.4f), P(-0.34f, -0.4f, -44f, 0.5f), P(0f, -0.34f, -72f, 0.46f), P(0.2f, -0.28f, 66f, 0.44f), P(0.42f, -0.2f, -38f, 0.5f), P(0.74f, -0.05f, 12f, 0.24f)))
            leafAt(c, p, q.x, q.y, q.turn, q.len)
        c.drawPath(stem, line(p.stem, 0.034f))
        for (q in listOf(P(-0.62f, 0.2f, 0f, 0.2f), P(-0.16f, 0.12f, 0f, 0.235f), P(0.16f, 0.42f, 0f, 0.185f))) {
            c.drawPath(Path().apply { moveTo(q.x + 0.03f, -0.37f); quadTo(q.x + 0.05f, q.y - 0.34f, q.x, q.y - q.len) }, line(p.stem, 0.02f))
            at(c, q.x, q.y, 0f) { fruit(c, p, q.len) }
        }
        at(c, 0.6f, 0.14f, 20f) { blossom(c, p, 0.2f) }
    }

    /** A flowering tip: five leaves fanned out, two blossoms and a bud, one small fruit */
    private fun sprig(c: Canvas, p: Palette) {
        val stem = Path().apply { moveTo(-0.9f, 0.5f); cubicTo(-0.45f, 0.34f, -0.05f, 0.1f, 0.36f, -0.36f) }
        for (q in listOf(P(-0.62f, 0.4f, -88f, 0.56f), P(-0.4f, 0.3f, 48f, 0.54f), P(-0.14f, 0.13f, -104f, 0.62f), P(0.06f, -0.02f, 28f, 0.66f), P(0.34f, -0.34f, -58f, 0.62f)))
            leafAt(c, p, q.x, q.y, q.turn, q.len)
        c.drawPath(stem, line(p.stem, 0.045f))
        at(c, -0.2f, 0.42f, 0f) { fruit(c, p, 0.24f) }
        at(c, 0.1f, 0.1f, -10f) { blossom(c, p, 0.33f) }
        at(c, 0.44f, -0.16f, 28f) { blossom(c, p, 0.25f) }
        at(c, 0.12f, -0.42f, -20f) { petal(c, p, 0.2f) }
    }

    private inline fun at(c: Canvas, x: Float, y: Float, turn: Float, what: () -> Unit) {
        c.save()
        c.translate(x, y)
        c.rotate(turn)
        what()
        c.restore()
    }

    private fun fill(color: Int) = Paint(Paint.ANTI_ALIAS_FLAG).apply { this.color = color }

    private fun line(color: Int, width: Float) = fill(color).apply {
        style = Paint.Style.STROKE
        strokeWidth = width
        strokeCap = Paint.Cap.ROUND
        strokeJoin = Paint.Join.ROUND
    }

    /** A citrus leaf from its stalk at (0, 0) to its tip at (len, 0) */
    private fun leafPath(len: Float, half: Float) = Path().apply {
        moveTo(0f, 0f)
        cubicTo(len * 0.18f, -half * 1.25f, len * 0.66f, -half * 1.2f, len, 0f)
        cubicTo(len * 0.66f, half * 1.2f, len * 0.18f, half * 1.25f, 0f, 0f)
        close()
    }

    /** A leaf in two tones, folded along its rib, with its side veins */
    private fun leafAt(c: Canvas, p: Palette, x: Float, y: Float, turn: Float, len: Float) = at(c, x, y, turn) {
        val half = len * 0.26f
        val leaf = leafPath(len, half)
        c.drawPath(leaf, fill(p.leafShade))
        c.save()
        c.clipRect(0f, -len, len, 0f)
        c.drawPath(leaf, fill(p.leaf))
        c.restore()
        val rib = line(p.vein, len * 0.022f).apply { alpha = 170 }
        c.drawLine(0f, 0f, len * 0.94f, 0f, rib)
        rib.strokeWidth = len * 0.012f
        rib.alpha = 110
        for (i in 1..5) {
            val from = len * (0.1f + 0.14f * i)
            val reach = half * 0.72f * sin(PI * (0.12 + 0.15 * i)).toFloat()
            c.drawLine(from, 0f, from + reach * 0.8f, -reach, rib)
            c.drawLine(from, 0f, from + reach * 0.8f, reach, rib)
        }
    }

    /** A whole fruit: a slightly flat ball lit from the upper left, its pores, the green star where it hung */
    private fun fruit(c: Canvas, p: Palette, r: Float) {
        val ball = fill(p.fruit)
        ball.shader = RadialGradient(-r * 0.36f, -r * 0.42f, r * 1.6f, intArrayOf(p.fruitLit, p.fruit, p.fruitShade), floatArrayOf(0f, 0.45f, 1f), Shader.TileMode.CLAMP)
        c.drawOval(RectF(-r, -r * 0.94f, r, r * 0.94f), ball)
        val pore = fill(p.fruitShade).apply { alpha = 90 }
        for (i in 1..34) {   // a sunflower's spiral: even, never in rows
            val a = i * 2.39996
            val far = r * 0.84f * sqrt(i / 34f)
            c.drawCircle((cos(a) * far).toFloat(), (sin(a) * far * 0.94).toFloat(), r * 0.026f, pore)
        }
        at(c, -r * 0.42f, -r * 0.44f, -40f) { c.drawOval(RectF(-r * 0.24f, -r * 0.1f, r * 0.24f, r * 0.1f), fill(p.pith).apply { alpha = 120 }) }
        val star = Path()
        for (i in 0 until 10) {
            val a = i * PI / 5 - PI / 2
            val far = r * if (i % 2 == 0) 0.24f else 0.1f
            val x = (cos(a) * far).toFloat()
            val y = -r * 0.8f + (sin(a) * far * 0.55).toFloat()
            if (i == 0) star.moveTo(x, y) else star.lineTo(x, y)
        }
        star.close()
        c.drawPath(star, fill(p.leafShade))
    }

    /** A cut half: rind, zest, pith, nine segments of pulp with their juice sacs, two seeds */
    private fun slice(c: Canvas, p: Palette, r: Float) {
        c.drawCircle(0f, 0f, r, fill(p.rind))
        c.drawCircle(0f, 0f, r * 0.945f, fill(p.zest))
        c.drawCircle(0f, 0f, r * 0.885f, fill(p.pith))
        val n = 9
        val pulp = fill(p.pulp).apply {
            shader = RadialGradient(0f, 0f, r * 0.84f, intArrayOf(p.pulpLit, p.pulpLit, p.pulp), floatArrayOf(0f, 0.35f, 1f), Shader.TileMode.CLAMP)
            style = Paint.Style.FILL_AND_STROKE   // the stroke's round joins are the segments' round corners
            strokeJoin = Paint.Join.ROUND
            strokeWidth = r * 0.075f
        }
        val sac = line(p.pith, r * 0.018f).apply { alpha = 130 }
        val half = PI / n
        for (i in 0 until n) at(c, 0f, 0f, i * 360f / n) {
            val out = r * 0.77f
            val inn = r * 0.2f
            val gap = 0.075 + 0.02 * (i % 2)
            val a = half - gap
            c.drawPath(Path().apply {
                moveTo(inn, 0f)
                lineTo((cos(a) * out).toFloat(), (-sin(a) * out).toFloat())
                arcTo(RectF(-out, -out, out, out), Math.toDegrees(-a).toFloat(), Math.toDegrees(2 * a).toFloat())
                close()
            }, pulp)
            for (j in -1..1) {
                val b = j * a * 0.52
                val from = r * (0.42f + 0.06f * ((i + j + 9) % 3))
                val to = r * (0.66f + 0.05f * ((i * 2 + j + 9) % 3))
                c.drawLine((cos(b) * from).toFloat(), (sin(b) * from).toFloat(), (cos(b) * to).toFloat(), (sin(b) * to).toFloat(), sac)
            }
            if (i == 1 || i == 5) at(c, r * 0.4f, 0f, 90f) { c.drawPath(Path().apply { moveTo(0f, r * 0.1f); cubicTo(-r * 0.09f, r * 0.02f, -r * 0.06f, -r * 0.1f, 0f, -r * 0.1f); cubicTo(r * 0.06f, -r * 0.1f, r * 0.09f, r * 0.02f, 0f, r * 0.1f); close() }, fill(p.pith)) }
        }
        c.drawCircle(0f, 0f, r * 0.075f, fill(p.pith))
    }

    /** One petal, from its foot at (0, 0) up to its tip */
    private fun petal(c: Canvas, p: Palette, len: Float) {
        val shape = Path().apply {
            moveTo(0f, 0f)
            cubicTo(-len * 0.4f, -len * 0.3f, -len * 0.4f, -len * 0.86f, -len * 0.04f, -len)
            quadTo(0f, -len * 0.95f, len * 0.04f, -len)
            cubicTo(len * 0.4f, -len * 0.86f, len * 0.4f, -len * 0.3f, 0f, 0f)
            close()
        }
        c.drawPath(shape, fill(p.petal).apply { shader = LinearGradient(0f, 0f, 0f, -len * 0.8f, p.petalShade, p.petal, Shader.TileMode.CLAMP) })
        c.drawPath(shape, line(p.petalShade, len * 0.03f))
        c.drawLine(0f, -len * 0.2f, 0f, -len * 0.7f, line(p.petalShade, len * 0.025f))
    }

    /** A blossom from above: five petals round a ring of golden stamens */
    private fun blossom(c: Canvas, p: Palette, r: Float) {
        for (i in 0 until 5) at(c, 0f, 0f, i * 72f) { petal(c, p, r) }
        val thread = line(p.stamen, r * 0.03f)
        for (i in 0 until 12) {
            val a = i * PI / 6 + 0.2
            val far = r * if (i % 2 == 0) 0.36f else 0.28f
            val x = (cos(a) * far).toFloat()
            val y = (sin(a) * far).toFloat()
            c.drawLine(0f, 0f, x, y, thread)
            c.drawCircle(x, y, r * 0.045f, fill(p.stamen))
        }
        c.drawCircle(0f, 0f, r * 0.12f, fill(p.zest))
    }
}
