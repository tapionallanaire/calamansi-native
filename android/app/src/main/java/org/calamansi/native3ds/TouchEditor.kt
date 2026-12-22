package org.calamansi.native3ds

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.widget.Button
import android.widget.FrameLayout
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import org.calamansi.native3ds.ui.Ui

/**
 * Arranges the on-screen controls for the way the device is held: drag a group to move it, touch one and use the bar to
 * size or hide it. The bar alone does it all too, for a controller. A hidden group stays here, faded. [close] is told
 * when it is done, saved or not.
 */
@SuppressLint("ViewConstructor")
class TouchEditor(context: Context, private val close: () -> Unit) : FrameLayout(context) {
    private val prefs get() = appPrefs(context)
    private val density = resources.displayMetrics.density
    private var upright = false
    private var layout: TouchLayout? = null
    private var selected: TouchPart? = null
    private val views = TouchPart.entries.map { TouchPartView(context, it, null) }
    private val outline = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        strokeWidth = 3 * density
        color = Ui.col(context, R.color.pn_primary)
    }

    private val preset = tool("") { nextPreset() }
    private val choose = tool("") {
        val parts = TouchPart.entries
        selected = parts[(parts.indexOf(selected) + 1) % parts.size]
        show()
    }
    private val hide = tool("") {
        val part = selected
        if (part != null) edit { it.copy(hidden = if (part in it.hidden) it.hidden - part else it.hidden + part) }
    }
    private val opacity = tool("") {
        val steps = TouchLayout.OPACITIES
        edit { it.copy(opacityPercent = steps[(steps.indexOf(it.opacityPercent) + 1) % steps.size]) }
    }
    private val vibrate = tool("") { edit { it.copy(haptics = !it.haptics) } }

    /** The tools that need a group. */
    private val shaping = listOf(
        tool("Left") { nudge(-NUDGE, 0f) },
        tool("Right") { nudge(NUDGE, 0f) },
        tool("Up") { nudge(0f, -NUDGE) },
        tool("Down") { nudge(0f, NUDGE) },
        tool("Smaller") { resize(-0.1f) },
        tool("Bigger") { resize(0.1f) },
        hide,
    )

    /** The tools' panel, at the edge away from the chosen group. */
    private val bars = LinearLayout(context).apply {
        orientation = LinearLayout.VERTICAL
        val pad = Ui.dp(context, 6f)
        setPadding(pad, pad, pad, pad)
        background = Ui.round(Ui.col(context, R.color.pn_card), Ui.dp(context, 20f).toFloat(), Ui.col(context, R.color.pn_card_stroke), Ui.dp(context, 1f))
    }

    init {
        setBackgroundColor(0x99000000.toInt())
        isClickable = true // nothing under it is touched
        isFocusable = false
        for (view in views) {
            view.setOnTouchListener(dragger(view.part))
            addView(view, LayoutParams(0, 0))
        }
        val save = tool("Save", Ui.Kind.PRIMARY) {
            layout?.save(prefs, upright)
            close()
        }
        bars.addView(bar(listOf(preset, opacity, vibrate, tool("Cancel") { close() }, save)))
        bars.addView(bar(listOf(choose) + shaping))
        addView(bars, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT, Gravity.CENTER))
    }

    private fun bar(tools: List<View>): View {
        val row = Ui.row(context)
        val gap = Ui.dp(context, 3f)
        for (tool in tools) row.addView(tool, Ui.wrap().apply { setMargins(gap, gap, gap, gap) })
        return HorizontalScrollView(context).apply {
            isHorizontalScrollBarEnabled = false
            isFocusable = false
            addView(row)
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT)
        }
    }

    private fun tool(label: String, kind: Ui.Kind = Ui.Kind.TONAL, run: () -> Unit): Button = Ui.button(context, label, kind) { run() }

    private fun edit(change: (TouchLayout) -> TouchLayout) {
        layout = layout?.let(change)
        show()
        requestLayout()
    }

    private fun move(part: TouchPart, change: (TouchPlace) -> TouchPlace) = edit {
        it.copy(name = TouchLayout.CUSTOM, places = it.places + (part to change(it.places.getValue(part))))
    }

    private fun nudge(dx: Float, dy: Float) {
        val part = selected ?: return
        move(part) { it.copy(x = (it.x + dx).coerceIn(0f, 1f), y = (it.y + dy).coerceIn(0f, 1f)) }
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
        preset.text = "Layout: ${now.name}"
        choose.text = selected?.label ?: "Choose a group"
        hide.text = if (selected in now.hidden) "Show" else "Hide"
        for (tool in shaping) tool.isEnabled = selected != null
        selected?.let { bars.layoutParams = (bars.layoutParams as LayoutParams).apply { gravity = Gravity.CENTER_HORIZONTAL or panelSide(gravity, now.places.getValue(it).y) } }
        opacity.text = "Strength: ${now.opacityPercent} %"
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
                    if (dx != 0f || dy != 0f) nudge(dx, dy)
                }
            }
            true
        }
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        super.onLayout(changed, left, top, right, bottom)
        val turned = upright != height > width
        if (layout == null || turned) {
            // each way of holding the device has an arrangement of its own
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

    companion object {
        /** Where the panel goes for a group at [y]: it stays where it is until the group is well into its half. */
        fun panelSide(now: Int, y: Float): Int = when {
            y > 0.55f -> Gravity.TOP
            y < 0.45f -> Gravity.BOTTOM
            else -> (now and Gravity.VERTICAL_GRAVITY_MASK).takeIf { it != Gravity.CENTER_VERTICAL } ?: Gravity.BOTTOM
        }


        /** A press of Left, Right, Up or Down, as a share of the display. */
        private const val NUDGE = 0.02f
    }
}
