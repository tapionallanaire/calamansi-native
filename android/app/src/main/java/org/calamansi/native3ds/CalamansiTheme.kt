package org.calamansi.native3ds

import android.animation.ValueAnimator
import android.content.Context
import android.content.res.ColorStateList
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.LayerDrawable
import android.graphics.drawable.RippleDrawable
import android.graphics.drawable.StateListDrawable
import android.view.Gravity
import android.view.HapticFeedbackConstants
import android.view.View
import android.view.ViewGroup
import android.view.animation.DecelerateInterpolator
import android.view.animation.OvershootInterpolator
import android.widget.LinearLayout
import android.widget.TextView
import androidx.core.graphics.ColorUtils
import org.calamansi.native3ds.ui.Themes

/**
 * The launcher's older building blocks, in the chosen theme's colours: every name below reads one of the theme's colours (ui.Themes, R.color.pn_*),
 * so a screen that is not yet built from ui.PUi goes with the ones that are. In the Calamansi theme at night they are close to the values they always were.
 * Screens read them while they are built; a theme picked on the Theme page shows here once the screen is made again.
 */
object CalamansiTheme {
    /** The theme's colour, or the Calamansi theme's at night where no app runs (unit tests) */
    private fun theme(res: Int, night: Long): Int = Themes.app?.getColor(res) ?: night.toInt()

    /** A status colour no theme names: its shade for dark grounds or for light ones; in Monochrome the text's grey */
    private fun hue(onDark: Long, onLight: Long): Int = when {
        Themes.app?.let { Themes.current(it) } == Themes.MONO -> TEXT_PRIMARY
        dark -> onDark.toInt()
        else -> onLight.toInt()
    }

    private val dark get() = ColorUtils.calculateLuminance(BG) < 0.5
    private fun soft(color: Int) = ColorUtils.blendARGB(SURFACE, color, 0.18f)
    private fun ink(on: Int) = if (ColorUtils.calculateLuminance(on) > 0.3) 0xFF0F1A08.toInt() else 0xFFFFFFFF.toInt()

    val BG get() = theme(R.color.pn_bg, 0xFF0A120D)
    val SURFACE get() = theme(R.color.pn_card, 0xFF121E17)
    val SURFACE_ELEVATED get() = theme(R.color.pn_tint, 0xFF1D3024)
    val SURFACE_PRESSED get() = ColorUtils.blendARGB(SURFACE_ELEVATED, TEXT_PRIMARY, 0.08f)
    val STROKE get() = theme(R.color.pn_card_stroke, 0xFF263B2F)
    val STROKE_SOFT get() = ColorUtils.blendARGB(SURFACE, STROKE, 0.6f)

    /** The accent: focus, picked chips, links */
    val LIME get() = theme(R.color.pn_accent, 0xFFA3E635)
    val LIME_BRIGHT get() = LIME
    val LIME_DEEP get() = theme(R.color.pn_primary_deep, 0xFFFBBF24)
    val ON_LIME get() = ink(LIME)

    /** Ready, Play */
    val EMERALD get() = theme(R.color.pn_leaf, 0xFF10B981)
    val EMERALD_SOFT get() = soft(EMERALD)
    val ON_EMERALD get() = theme(R.color.pn_on_leaf, 0xFF032319)

    /** Build, waiting */
    val CITRUS_GOLD get() = hue(0xFFFBBF24, 0xFF8A5A00)
    val CITRUS_GOLD_SOFT get() = soft(CITRUS_GOLD)
    val ON_GOLD get() = ink(CITRUS_GOLD)

    /** Screens, sync */
    val SKY get() = hue(0xFF38BDF8, 0xFF0B6A97)
    val SKY_SOFT get() = soft(SKY)

    val CORAL get() = theme(R.color.pn_danger, 0xFFFF8A65)
    val ON_CORAL get() = ink(CORAL)
    val CORAL_SOFT get() = theme(R.color.pn_danger_tint, 0xFF341812)

    val TEXT_PRIMARY get() = theme(R.color.pn_text, 0xFFF3F7F0)
    val TEXT_SECONDARY get() = theme(R.color.pn_text_2, 0xFFBACDC1)
    val TEXT_MUTED get() = ColorUtils.blendARGB(BG, TEXT_SECONDARY, 0.8f)

    /** The in-game panel, and the small pills over the game */
    val PANEL_BG get() = ColorUtils.setAlphaComponent(SURFACE, 0xF2)
    val PANEL_TABS get() = SURFACE_ELEVATED
    val OVERLAY get() = ColorUtils.setAlphaComponent(BG, 0xC4)

    fun dp(ctx: Context, v: Int): Int = Math.round(v * ctx.resources.displayMetrics.density)
    fun dpF(ctx: Context, v: Float): Float = v * ctx.resources.displayMetrics.density

    fun roundRect(
        ctx: Context,
        fillColor: Int,
        strokeColor: Int? = null,
        radiusDp: Int = 14,
        strokeDp: Int = 1,
    ): GradientDrawable = GradientDrawable().apply {
        shape = GradientDrawable.RECTANGLE
        cornerRadius = dpF(ctx, radiusDp.toFloat())
        setColor(fillColor)
        if (strokeColor != null) {
            setStroke(dp(ctx, strokeDp).coerceAtLeast(1), strokeColor)
        }
    }

    fun focusableSurface(
        ctx: Context,
        fillColor: Int,
        strokeColor: Int = STROKE,
        focusStrokeColor: Int = LIME,
        radiusDp: Int = 16,
    ): Drawable {
        val normal = roundRect(ctx, fillColor, strokeColor, radiusDp, 1)
        val focused = roundRect(ctx, SURFACE_ELEVATED, focusStrokeColor, radiusDp, 3)
        val states = StateListDrawable().apply {
            addState(intArrayOf(android.R.attr.state_focused), focused)
            addState(intArrayOf(android.R.attr.state_selected), focused)
            addState(intArrayOf(), normal)
        }
        val mask = roundRect(ctx, Color.WHITE, null, radiusDp)
        return RippleDrawable(ColorStateList.valueOf(ColorUtils.setAlphaComponent(LIME, 0x33)), states, mask)
    }

    fun pillButton(
        ctx: Context,
        label: String,
        fillColor: Int,
        textColor: Int,
        strokeColor: Int? = null,
        radiusDp: Int = 12,
        onClick: () -> Unit,
    ): TextView {
        return TextView(ctx).apply {
            text = label
            setTextColor(textColor)
            textSize = 13f
            typeface = Typeface.DEFAULT_BOLD
            gravity = Gravity.CENTER
            isClickable = true
            isFocusable = true
            setPadding(dp(ctx, 16), dp(ctx, 10), dp(ctx, 16), dp(ctx, 10))
            val normal = roundRect(ctx, fillColor, strokeColor, radiusDp, 1)
            val focused = roundRect(ctx, fillColor, LIME_BRIGHT, radiusDp, 3)
            val states = StateListDrawable().apply {
                addState(intArrayOf(android.R.attr.state_focused), focused)
                addState(intArrayOf(), normal)
            }
            background = RippleDrawable(
                ColorStateList.valueOf(0x38FFFFFF),
                states,
                roundRect(ctx, Color.WHITE, null, radiusDp),
            )
            attachFocusMotion(this, 1.04f)
            setOnClickListener {
                tick(it)
                onClick()
            }
        }
    }

    fun filterChip(
        ctx: Context,
        label: String,
        selected: Boolean,
        onClick: () -> Unit,
    ): TextView {
        val fill = if (selected) LIME else SURFACE_ELEVATED
        val fg = if (selected) ON_LIME else TEXT_PRIMARY
        val stroke = if (selected) LIME_BRIGHT else STROKE
        return TextView(ctx).apply {
            text = label
            setTextColor(fg)
            textSize = 12.5f
            typeface = if (selected) Typeface.DEFAULT_BOLD else Typeface.DEFAULT
            gravity = Gravity.CENTER
            isClickable = true
            isFocusable = true
            setPadding(dp(ctx, 14), dp(ctx, 7), dp(ctx, 14), dp(ctx, 7))
            val normal = roundRect(ctx, fill, stroke, 20, 1)
            val focused = roundRect(ctx, fill, LIME_BRIGHT, 20, 2)
            val states = StateListDrawable().apply {
                addState(intArrayOf(android.R.attr.state_focused), focused)
                addState(intArrayOf(), normal)
            }
            background = RippleDrawable(
                ColorStateList.valueOf(ColorUtils.setAlphaComponent(LIME, 0x33)),
                states,
                roundRect(ctx, Color.WHITE, null, 20),
            )
            attachFocusMotion(this, 1.05f)
            setOnClickListener {
                tick(it)
                onClick()
            }
        }
    }

    fun badge(
        ctx: Context,
        label: String,
        fillColor: Int,
        textColor: Int,
        strokeColor: Int? = null,
    ): TextView = TextView(ctx).apply {
        text = label
        setTextColor(textColor)
        textSize = 10.5f
        typeface = Typeface.DEFAULT_BOLD
        letterSpacing = 0.04f
        background = roundRect(ctx, fillColor, strokeColor, 99, 1)
        setPadding(dp(ctx, 9), dp(ctx, 3), dp(ctx, 9), dp(ctx, 3))
    }

    fun attachFocusMotion(v: View, scaleUp: Float = 1.035f) {
        v.setOnFocusChangeListener { view, hasFocus ->
            if (hasFocus) {
                tick(view)
                view.elevation = dpF(view.context, 8f)
            } else {
                view.elevation = 0f
            }
            if (ValueAnimator.areAnimatorsEnabled()) {
                view.animate()
                    .scaleX(if (hasFocus) scaleUp else 1f)
                    .scaleY(if (hasFocus) scaleUp else 1f)
                    .setDuration(if (hasFocus) 140L else 110L)
                    .setInterpolator(if (hasFocus) OvershootInterpolator(1.6f) else DecelerateInterpolator())
                    .start()
            } else {
                view.scaleX = if (hasFocus) scaleUp else 1f
                view.scaleY = if (hasFocus) scaleUp else 1f
            }
        }
    }

    fun tick(v: View?) {
        v?.performHapticFeedback(
            HapticFeedbackConstants.CLOCK_TICK,
            HapticFeedbackConstants.FLAG_IGNORE_GLOBAL_SETTING,
        )
    }

    fun confirmHaptic(v: View?) {
        v?.performHapticFeedback(
            HapticFeedbackConstants.CONTEXT_CLICK,
            HapticFeedbackConstants.FLAG_IGNORE_GLOBAL_SETTING,
        )
    }

    fun settingRow(
        ctx: Context,
        title: String,
        subtitle: String,
        badgeText: String? = null,
        onClick: (() -> Unit)? = null,
    ): LinearLayout {
        val row = LinearLayout(ctx).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(ctx, 14), dp(ctx, 12), dp(ctx, 14), dp(ctx, 12))
            background = focusableSurface(ctx, SURFACE_ELEVATED, STROKE_SOFT, LIME, 12)
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { bottomMargin = dp(ctx, 8) }
        }
        val textCol = LinearLayout(ctx).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        textCol.addView(TextView(ctx).apply {
            text = title
            setTextColor(TEXT_PRIMARY)
            textSize = 14f
            typeface = Typeface.DEFAULT_BOLD
        })
        if (subtitle.isNotBlank()) {
            textCol.addView(TextView(ctx).apply {
                text = subtitle
                setTextColor(TEXT_SECONDARY)
                textSize = 12f
                setPadding(0, dp(ctx, 2), 0, 0)
            })
        }
        row.addView(textCol)
        if (!badgeText.isNullOrBlank()) {
            row.addView(badge(ctx, badgeText, SURFACE_PRESSED, LIME_BRIGHT, STROKE).apply {
                layoutParams = LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                ).apply { leftMargin = dp(ctx, 10) }
            })
        }
        if (onClick != null) {
            row.isClickable = true
            row.isFocusable = true
            attachFocusMotion(row, 1.02f)
            row.setOnClickListener {
                tick(it)
                onClick()
            }
        }
        return row
    }

    /** Changes the badge of a [settingRow] made with one. */
    fun setBadge(row: LinearLayout, text: String) {
        (row.getChildAt(row.childCount - 1) as TextView).text = text
    }

    fun makeHorizontalProgressDrawable(ctx: Context): Drawable {
        val track = roundRect(ctx, SURFACE_PRESSED, null, 6)
        val fill = android.graphics.drawable.ClipDrawable(
            GradientDrawable(
                GradientDrawable.Orientation.LEFT_RIGHT,
                intArrayOf(LIME_DEEP, LIME, CITRUS_GOLD),
            ).apply { cornerRadius = dpF(ctx, 6f) },
            Gravity.START,
            android.graphics.drawable.ClipDrawable.HORIZONTAL,
        )
        return LayerDrawable(arrayOf(track, fill)).apply {
            setId(0, android.R.id.background)
            setId(1, android.R.id.progress)
        }
    }
}
