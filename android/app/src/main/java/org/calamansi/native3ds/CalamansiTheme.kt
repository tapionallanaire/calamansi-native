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

/**
 * Calamansi Grove design system: warm deep forest-charcoal surfaces,
 * vibrant calamansi lime focus rings, ripe citrus gold build actions,
 * and emerald play actions with tactile handheld focus feedback.
 */
object CalamansiTheme {
    const val BG = 0xFF0A120D.toInt()
    const val SURFACE = 0xFF121E17.toInt()
    const val SURFACE_ELEVATED = 0xFF18271E.toInt()
    const val SURFACE_PRESSED = 0xFF213529.toInt()
    const val STROKE = 0xFF263B2F.toInt()
    const val STROKE_SOFT = 0xFF1D2E24.toInt()

    const val LIME = 0xFFA3E635.toInt()
    const val LIME_BRIGHT = 0xFFBEF264.toInt()
    const val LIME_DEEP = 0xFF65A30D.toInt()
    const val ON_LIME = 0xFF0F1A08.toInt()

    const val EMERALD = 0xFF10B981.toInt()
    const val EMERALD_SOFT = 0xFF0D3326.toInt()
    const val ON_EMERALD = 0xFF032319.toInt()

    const val CITRUS_GOLD = 0xFFFBBF24.toInt()
    const val CITRUS_GOLD_SOFT = 0xFF332609.toInt()
    const val ON_GOLD = 0xFF1F1402.toInt()

    const val SKY = 0xFF38BDF8.toInt()
    const val SKY_SOFT = 0xFF0C2A3B.toInt()

    const val CORAL = 0xFFFF7043.toInt()
    const val CORAL_SOFT = 0xFF341812.toInt()

    const val TEXT_PRIMARY = 0xFFF3F7F0.toInt()
    const val TEXT_SECONDARY = 0xFF9AB3A4.toInt()
    const val TEXT_MUTED = 0xFF688072.toInt()

    const val PANEL_BG = 0xF2101A14.toInt()
    const val PANEL_TABS = 0xFF17251D.toInt()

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
        return RippleDrawable(ColorStateList.valueOf(0x33A3E635), states, mask)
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
                ColorStateList.valueOf(0x33A3E635),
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
