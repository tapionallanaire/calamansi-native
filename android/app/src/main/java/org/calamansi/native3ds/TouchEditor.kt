package org.calamansi.native3ds

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.view.Gravity
import android.view.MotionEvent
import android.view.ViewGroup
import android.widget.FrameLayout
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.TextView

/**
 * Arranges the on-screen controls for the way the phone is held: drag a group to move it, touch one and use the
 * bar to size or hide it. A hidden group stays here, faded. [close] is told when it is done, saved or not.
 */
@SuppressLint("ViewConstructor")
class TouchEditor(context: Context, actions: Set<AppAction>, private val close: () -> Unit) : FrameLayout(context) {
    private val prefs = context.getSharedPreferences("calamansi_native_prefs", Context.MODE_PRIVATE)
    private val density = resources.displayMetrics.density
    private var upright = false
    private var layout: TouchLayout? = null
    private var selected: TouchPart? = null
    private val views = TouchControls.shownParts(actions).map { TouchPartView(context, it, null) }
    private val outline = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        strokeWidth = 3 * density
        color = CalamansiTheme.CITRUS_GOLD
    }

    private val preset = tool("") { nextPreset() }
    private val hide = tool("") {
        val part = selected
        if (part != null) edit { it.copy(hidden = if (part in it.hidden) it.hidden - part else it.hidden + part) }
    }
    private val opacity = tool("") {
        val steps = TouchLayout.OPACITIES
        edit { it.copy(opacityPercent = steps[(steps.indexOf(it.opacityPercent) + 1) % steps.size]) }
    }
    private val vibrate = tool("") { edit { it.copy(haptics = !it.haptics) } }

    init {
        setBackgroundColor(0x99000000.toInt())
        isClickable = true // nothing under it is touched
        for (view in views) {
            view.setOnTouchListener(dragger(view.part))
            addView(view, LayoutParams(0, 0))
        }
        val bar = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            val pad = CalamansiTheme.dp(context, 6)
            setPadding(pad, pad, pad, pad)
            background = CalamansiTheme.roundRect(context, CalamansiTheme.PANEL_TABS, CalamansiTheme.STROKE, 14, 1)
        }
        val tools = listOf(
            preset,
            tool("Smaller") { resize(-0.1f) },
            tool("Bigger") { resize(0.1f) },
            hide,
            opacity,
            vibrate,
            tool("Cancel") { close() },
            tool("Save") {
                layout?.save(prefs, upright)
                close()
            },
        )
        val gap = CalamansiTheme.dp(context, 6)
        for (tool in tools) {
            bar.addView(
                tool,
                LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT)
                    .apply { rightMargin = gap },
            )
        }
        addView(
            HorizontalScrollView(context).apply { addView(bar) },
            LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT, Gravity.CENTER),
        )
    }

    private fun tool(label: String, onClick: () -> Unit): TextView =
        CalamansiTheme.pillButton(context, label, CalamansiTheme.SURFACE_ELEVATED, CalamansiTheme.TEXT_PRIMARY, CalamansiTheme.STROKE, 10, onClick)

    private fun edit(change: (TouchLayout) -> TouchLayout) {
        layout = layout?.let(change)
        show()
        requestLayout()
    }

    private fun move(part: TouchPart, change: (TouchPlace) -> TouchPlace) = edit {
        it.copy(name = TouchLayout.CUSTOM, places = it.places + (part to change(it.places.getValue(part))))
    }

    private fun resize(by: Float) {
        val part = selected ?: return
        move(part) { it.copy(scale = (it.scale + by).coerceIn(TouchLayout.MIN_SCALE, TouchLayout.MAX_SCALE)) }
    }

    private fun nextPreset() = edit {
        val presets = TouchLayout.presets(upright)
        val names = presets.keys.toList()
        val name = names[(names.indexOf(it.name) + 1) % names.size]
        it.copy(name = name, places = presets.getValue(name))
    }

    private fun show() {
        val now = layout ?: return
        preset.text = "Preset: ${now.name}"
        hide.text = if (selected in now.hidden) "Show" else "Hide"
        hide.alpha = if (selected == null) 0.5f else 1f
        opacity.text = "Opacity: ${now.opacityPercent}%"
        vibrate.text = if (now.haptics) "Vibration: on" else "Vibration: off"
        for (view in views) view.alpha = now.opacityPercent / 100f * if (view.part in now.hidden) 0.3f else 1f
        invalidate()
    }

    @SuppressLint("ClickableViewAccessibility")
    private fun dragger(part: TouchPart): OnTouchListener {
        var grabX = 0f
        var grabY = 0f
        return OnTouchListener { _, ev ->
            when (ev.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    selected = part
                    grabX = ev.rawX
                    grabY = ev.rawY
                    show()
                }
                MotionEvent.ACTION_MOVE -> {
                    val dx = (ev.rawX - grabX) / width
                    val dy = (ev.rawY - grabY) / TouchLayout.area(width, height).second
                    grabX = ev.rawX
                    grabY = ev.rawY
                    if (dx != 0f || dy != 0f) {
                        move(part) { it.copy(x = (it.x + dx).coerceIn(0f, 1f), y = (it.y + dy).coerceIn(0f, 1f)) }
                    }
                }
            }
            true
        }
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        super.onLayout(changed, left, top, right, bottom)
        val turned = upright != height > width
        if (layout == null || turned) {
            // each way of holding the phone has an arrangement of its own
            upright = height > width
            layout = TouchLayout.load(prefs, upright)
            post { show() }
        }
        val now = layout ?: return
        for (view in views) {
            view.place(TouchLayout.frame(view.part, now.places.getValue(view.part), width, height, density))
        }
    }

    override fun dispatchDraw(canvas: Canvas) {
        super.dispatchDraw(canvas)
        val view = views.firstOrNull { it.part == selected } ?: return
        val inset = outline.strokeWidth / 2
        canvas.drawRoundRect(
            view.left + inset, view.top + inset, view.right - inset, view.bottom - inset, 12 * density, 12 * density, outline,
        )
    }
}
