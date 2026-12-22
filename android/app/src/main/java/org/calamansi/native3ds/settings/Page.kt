package org.calamansi.native3ds.settings

import android.annotation.SuppressLint
import android.app.Activity
import android.app.Application
import android.app.Dialog
import android.content.Context
import android.content.res.Configuration
import android.os.Bundle
import android.view.KeyEvent
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ScrollView
import androidx.core.graphics.ColorUtils
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import org.calamansi.native3ds.R
import org.calamansi.native3ds.ui.BackdropView
import org.calamansi.native3ds.ui.Icons
import org.calamansi.native3ds.ui.Motion
import org.calamansi.native3ds.ui.PadFocus
import org.calamansi.native3ds.ui.RunningGame
import org.calamansi.native3ds.ui.Themes
import org.calamansi.native3ds.ui.Ui

/**
 * A page of the app in a window of its own over the screen that opened it. That screen stays as it was, with its file
 * pickers and its second screen, and any screen can open a page: the start screen, a game page or a running game.
 * B and Back go back.
 */
abstract class Page(protected val act: Activity) {
    companion object {
        const val WIDTH_DP = 900
    }

    private val look = lookOf(act)
    private val body: FrameLayout
    protected val dialog: Dialog
    private var width = 0
    /** The room of the system's bar at the bottom, which what scrolls goes under, and the scrolling parts with their own room there. */
    private var under = 0
    private val scrolling = ArrayList<Pair<View, Int>>()
    private var again = false
    /** The page comes up now; drawn again after a change it only stands there. */
    private var fresh = true

    /** Draws the page. Called again when the window has another shape, and by [draw]. */
    protected abstract fun build(into: FrameLayout)

    /** B and Back. */
    protected open fun back() = dialog.dismiss()

    /** A key the page has a use for of its own. */
    protected open fun key(code: Int): Boolean = false

    protected open fun closed() {}

    /** Opens the page again after its activity was made anew, for another theme. Null for a page that then just goes. */
    protected open val reopen: ((Activity) -> Unit)? get() = null

    init {
        // the parts and their sheets read the colours from the activity, whatever theme it was made with
        act.theme.applyStyle(R.style.Theme_Calamansi, true)
        Themes.apply(act)
        body = FrameLayout(act)
        dialog = object : Dialog(act, R.style.Theme_Calamansi) {
            private var pressed = false

            @Deprecated("Deprecated in Java")
            @SuppressLint("GestureBackNavigation", "MissingSuperCall")
            override fun onBackPressed() = this@Page.back()

            override fun dispatchKeyEvent(event: KeyEvent): Boolean {
                if (PadFocus.isBack(event.keyCode)) {
                    // only a press that began here: the one that closed a sheet ends here too
                    if (event.action == KeyEvent.ACTION_DOWN && event.repeatCount == 0) pressed = true
                    else if (event.action == KeyEvent.ACTION_UP && pressed) { pressed = false; this@Page.back() }
                    return true
                }
                if (event.action == KeyEvent.ACTION_DOWN && event.repeatCount == 0 && key(event.keyCode)) return true
                return super.dispatchKeyEvent(event)
            }

            override fun onWindowFocusChanged(hasFocus: Boolean) {
                super.onWindowFocusChanged(hasFocus)
                if (!hasFocus) pressed = false
                // back from the Theme page with another look. A game that runs keeps its own until it ends
                else if (act !is RunningGame && !act.isFinishing && lookOf(act) != look) act.recreate()
            }
        }
    }

    fun show() {
        Themes.apply(dialog.context)
        val frame = object : FrameLayout(act) {
            override fun onConfigurationChanged(new: Configuration) {
                super.onConfigurationChanged(new)
                if (width != act.resources.configuration.screenWidthDp) post { if (dialog.isShowing) draw() }
            }
        }
        frame.setBackgroundColor(Ui.col(act, R.color.pn_bg))
        frame.addView(BackdropView(act), FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        frame.addView(body, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        ViewCompat.setOnApplyWindowInsetsListener(frame) { _, insets ->
            val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
            body.setPadding(bars.left, bars.top, bars.right, 0)
            under = bars.bottom
            for ((view, own) in scrolling) view.setPadding(view.paddingLeft, view.paddingTop, view.paddingRight, own + under)
            insets
        }
        dialog.setContentView(frame)
        dialog.window?.apply {
            setLayout(MATCH_PARENT, MATCH_PARENT)
            WindowCompat.setDecorFitsSystemWindows(this, false)
            attributes = attributes.apply { layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES }
            val light = ColorUtils.calculateLuminance(Ui.col(act, R.color.pn_bg)) > 0.5
            WindowCompat.getInsetsController(this, frame).run {
                isAppearanceLightStatusBars = light
                isAppearanceLightNavigationBars = light
                // the screen below hides the bars: so does this one
                if (ViewCompat.getRootWindowInsets(act.window.decorView)?.isVisible(WindowInsetsCompat.Type.statusBars()) == false) {
                    systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
                    hide(WindowInsetsCompat.Type.systemBars())
                }
            }
            PadFocus.watch(this)
        }
        act.application.registerActivityLifecycleCallbacks(life)
        dialog.setOnDismissListener {
            if (!again) act.application.unregisterActivityLifecycleCallbacks(life)
            closed()
        }
        draw()
        dialog.show()
    }

    /** Draws the page anew. [keep]: the focus goes back to the place it had, unless that was only Back. */
    fun draw(keep: Boolean = true) {
        width = act.resources.configuration.screenWidthDp
        val at = body.findFocus()?.let { PadFocus.focusables(body).indexOf(it) } ?: -1
        body.removeAllViews()
        scrolling.clear()
        build(body)
        fresh = false
        if (keep && at > 0) body.post { PadFocus.focusables(body).let { all -> all.getOrNull(at.coerceAtMost(all.lastIndex))?.requestFocus() } }
    }

    /** A column that scrolls, in the middle of [into] and at most [WIDTH_DP] wide. */
    protected fun column(into: FrameLayout, width: Int = act.resources.configuration.screenWidthDp): LinearLayout {
        val side = Ui.dp(act, maxOf(if (width < 360) 16 else 20, (width - WIDTH_DP) / 2).toFloat())
        val column = LinearLayout(act).apply { orientation = LinearLayout.VERTICAL }
        into.addView(scroller(column, side, 8, side, 24), FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        if (fresh) Motion.enterPage(column, 0)
        return column
    }

    /** [column] in a scroll with [left] and [right] pixels beside it, and [top] and [bottom] dp. */
    protected fun scroller(column: View, left: Int, top: Int, right: Int, bottom: Int) = ScrollView(act).apply {
        isFillViewport = true
        isFocusable = false // or the first stop of a controller could be the whole page
        clipToPadding = false
        scrollBarStyle = View.SCROLLBARS_OUTSIDE_OVERLAY
        addView(column, FrameLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        val own = Ui.dp(act, bottom.toFloat())
        setPadding(left, Ui.dp(act, top.toFloat()), right, own + under)
        scrolling += this to own
    }

    private fun lookOf(c: Context): String = listOf("calamansi_ui", "calamansi_custom")
        .joinToString { c.getSharedPreferences(it, Context.MODE_PRIVATE).all.filterKeys { key -> key != "haptics_off" && key != "motion_reduced" }.toSortedMap().toString() }

    /** The activity goes and this window with it; the page comes back on the new one when there is one. */
    private val life = object : Application.ActivityLifecycleCallbacks {
        override fun onActivityDestroyed(activity: Activity) {
            if (activity !== act) return
            again = act.isChangingConfigurations && reopen != null
            dialog.dismiss()
        }

        override fun onActivityResumed(activity: Activity) {
            if (!again || activity.javaClass != act.javaClass) return
            act.application.unregisterActivityLifecycleCallbacks(this)
            activity.window.decorView.post { reopen?.invoke(activity) }
        }

        override fun onActivityCreated(activity: Activity, saved: Bundle?) {}
        override fun onActivityStarted(activity: Activity) {}
        override fun onActivityPaused(activity: Activity) {}
        override fun onActivityStopped(activity: Activity) {}
        override fun onActivitySaveInstanceState(activity: Activity, out: Bundle) {}
    }
}

/** A page that is one column under a header: a title, what the page is for, and what [fill] adds. */
open class ColumnPage(
    act: Activity,
    private val title: String,
    private val line: String? = null,
    private val gone: () -> Unit = {},
    private val fill: ColumnPage.(LinearLayout) -> Unit,
) : Page(act) {
    val activity: Activity get() = act

    override fun build(into: FrameLayout) {
        val column = column(into)
        column.addView(Ui.header(act, Ui.back(act) { back() }, title, null))
        if (line != null) Ui.add(column, Ui.small(act, line), 4)
        fill(column)
        first(column)
    }

    /** A controller starts at the first thing on the page, not at Back. */
    private fun first(column: LinearLayout) {
        column.post { PadFocus.focusables(column).drop(1).firstOrNull()?.requestFocus() }
    }

    override fun closed() = gone()
}

/** Adds a card with [rows] under [title]. */
internal fun LinearLayout.card(title: String?, rows: List<Ui.Setting>) {
    if (rows.isEmpty()) return
    if (title != null) Ui.add(this, Ui.section(context, title), 14)
    val card = Ui.listCard(context)
    for (row in rows) card.addView(row.view, Ui.fill())
    Ui.add(this, card, 6)
}

/** A line of a page that opens or does something. */
internal fun line(act: Activity, icon: String, name: String, says: String?, run: () -> Unit) = Ui.Setting(act, "", name, View.OnClickListener { run() }).value(says).chevron(act)
    .also { Icons.tile(it.tile, icon) }

/** A line that is only read. It takes the focus, so that a controller can move down to it. */
internal fun fact(act: Activity, icon: String, name: String, says: String?) = Ui.Setting(act, "", name, null).value(says)
    .also { Icons.tile(it.tile, icon); it.value.maxLines = Int.MAX_VALUE; it.view.isFocusable = true }
