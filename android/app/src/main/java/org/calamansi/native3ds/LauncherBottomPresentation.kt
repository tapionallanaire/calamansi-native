// The pages follow Peanuts Native (GPL-3.0-or-later), app/src/main/java/dev/peanuts/ui/BottomPanel.java at 1cce6793b. See THIRD_PARTY_LICENSES.txt
package org.calamansi.native3ds

import android.app.Presentation
import android.content.Context
import android.content.SharedPreferences
import android.graphics.Bitmap
import android.os.Bundle
import android.os.SystemClock
import android.text.TextUtils
import android.view.Display
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.ScrollView
import android.widget.TextView
import org.calamansi.native3ds.settings.Control
import org.calamansi.native3ds.settings.Row
import org.calamansi.native3ds.settings.Scope
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.Way
import org.calamansi.native3ds.ui.BackdropView
import org.calamansi.native3ds.ui.Haptics
import org.calamansi.native3ds.ui.Icons
import org.calamansi.native3ds.ui.Motion
import org.calamansi.native3ds.ui.Seams
import org.calamansi.native3ds.ui.Themes
import org.calamansi.native3ds.ui.Ui

/** What the bottom screen shows while no game runs. */
enum class BottomPage {
    /** The app's mark, dimmed and moving a little, so that it doesn't burn in. */
    LOGO,

    /** The game with the focus. */
    GAME,

    /** The setting with the focus. */
    EXPLAIN,

    /** The game with the focus is being built. */
    BUILD;

    companion object {
        /** [settings]: Settings is open. [game] has the focus on the start screen, [building] is the build that runs or failed. */
        fun of(explains: Boolean, settings: Boolean, game: String?, building: String?): BottomPage = when {
            explains -> EXPLAIN
            settings || game == null -> LOGO
            building == game -> BUILD
            else -> GAME
        }
    }
}

/**
 * The bottom screen while the player is outside a game. It never takes the focus (FLAG_NOT_FOCUSABLE), so a controller
 * stays with the top screen, and it is as bright as the system's other screen.
 */
class LauncherBottomPresentation(
    outer: Context,
    display: Display,
    private val host: Host,
) : Presentation(outer, display, R.style.Theme_Calamansi) {

    data class Snapshot(
        val tid: String,
        val name: String,
        /** Play starts it: it is built, or it runs in emulation. */
        val plays: Boolean,
        val outdated: Boolean,
        val hasDump: Boolean,
        /** There is a way to play it, now or after a build. */
        val playable: Boolean,
        /** It has a file emulation can start. */
        val emulates: Boolean,
        val encrypted: Boolean,
        val icon: Bitmap?,
        val activeBuildName: String?,
        val activeBuildTid: String?,
        val activeBuildPct: Int,
        val activeBuildMsg: String,
        val activeBuildFailed: Boolean,
    )

    interface Host {
        fun onBottomPlay(tid: String)
        fun onBottomEmulate(tid: String)
        fun onBottomBuild(tid: String)
        fun onBottomCancelBuild()
        fun onBottomDetails(tid: String)
        fun onBottomScreensOff()
    }

    /** A row of the settings table with the focus, and which of its values the page shows. */
    private class Explained(val row: Row, val tid: String?, val docked: Boolean, val changed: () -> Unit)

    companion object {
        private const val REST_MS = 250L
        private const val WAIT_MS = 90L
        private const val MOVE_MS = 60_000L

        /** The one on screen. Main thread only, as all of this. */
        private var shown: LauncherBottomPresentation? = null
        private var explained: Explained? = null
        private var settings = false

        /** Settings opened or closed. */
        fun browsing(on: Boolean) {
            settings = on
            if (!on) explained = null
            shown?.show(now = true)
        }

        /** [row] has the focus, or nothing has with null. */
        fun explain(row: Row?, tid: String?, docked: Boolean, changed: () -> Unit) {
            explained = row?.let { Explained(it, tid, docked, changed) }
            shown?.show(now = false)
        }
    }

    private var brightnessFollower: BottomDisplayHelper.BrightnessFollower? = null
    private lateinit var backdrop: BackdropView
    private lateinit var stage: FrameLayout
    private var latest: Snapshot? = null

    /** What the page on screen was drawn for: the same again only brings its values up to date. */
    private var drawn: Any? = null
    private var update: () -> Unit = {}
    private var changedAt = 0L

    /** A setting was changed on the other screen: the page that explains it says so. Held here, as the files hold it weakly. */
    private val kept = SharedPreferences.OnSharedPreferenceChangeListener { _, _ -> if (drawn is List<*>) update() }
    private var files = emptyList<SharedPreferences>()

    private val draw = Runnable { render() }
    private val move = object : Runnable {
        private var step = 0
        override fun run() {
            step = (step + 1) % 8
            val far = Ui.dp(context, 14f)
            stage.getChildAt(0)?.takeIf { drawn == BottomPage.LOGO }?.apply {
                translationX = far * listOf(0, 1, 1, 1, 0, -1, -1, -1)[step].toFloat()
                translationY = far * listOf(-1, -1, 0, 1, 1, 1, 0, -1)[step].toFloat()
            }
            stage.postDelayed(this, MOVE_MS)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        Themes.apply(context) // a second display's context starts from the display's theme, not from the activity's
        window?.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON or WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE)
        brightnessFollower = BottomDisplayHelper.BrightnessFollower(context, window)
        val root = FrameLayout(context)
        root.setBackgroundColor(Ui.col(context, R.color.pn_bg))
        backdrop = BackdropView(context).apply { stopWhenIdle() }
        root.addView(backdrop, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        stage = FrameLayout(context)
        root.addView(stage, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        setContentView(root)
        render()
    }

    override fun onStart() {
        super.onStart()
        shown = this
        backdrop.setRunning(true)
        brightnessFollower?.attach()
        stage.postDelayed(move, MOVE_MS)
        files = listOf(appPrefs(context), context.getSharedPreferences("calamansi_ui", Context.MODE_PRIVATE)).onEach { it.registerOnSharedPreferenceChangeListener(kept) }
        render()
    }

    override fun onStop() {
        if (shown === this) shown = null
        files.forEach { it.unregisterOnSharedPreferenceChangeListener(kept) }
        files = emptyList()
        stage.removeCallbacks(move)
        stage.removeCallbacks(draw)
        backdrop.setRunning(false)
        brightnessFollower?.detach()
        super.onStop()
    }

    /** A tap beside the cards plays with the background, as on the top screen. */
    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (event.actionMasked == MotionEvent.ACTION_UP) backdrop.popAt(event.x, event.y)
        return true
    }

    /** The game to show, or the app's mark when null. */
    fun update(snapshot: Snapshot?) {
        latest = snapshot
        if (::stage.isInitialized) render()
    }

    fun updateLiveBuildProgress(pct: Int, message: String) {
        latest = latest?.copy(activeBuildPct = pct.coerceIn(0, 100), activeBuildMsg = message) ?: return
        if (::stage.isInitialized) update()
    }

    /** Waits a moment while the focus runs down a list, so that not every row it passes is drawn. */
    private fun show(now: Boolean) {
        stage.removeCallbacks(draw)
        val at = SystemClock.uptimeMillis()
        if (now || at - changedAt > REST_MS) render() else stage.postDelayed(draw, WAIT_MS)
        changedAt = at
    }

    // ---- the pages ----

    private val wide get() = context.resources.configuration.run { screenWidthDp >= 600 && screenWidthDp >= screenHeightDp * 1.25f }

    private fun render() {
        val game = latest
        val row = explained
        val page = BottomPage.of(row != null, settings, game?.tid, game?.activeBuildTid)
        val key: Any = when (page) {
            BottomPage.LOGO -> page
            BottomPage.GAME, BottomPage.BUILD -> Triple(page, game!!.tid, listOf(game.plays, game.hasDump, game.playable))
            BottomPage.EXPLAIN -> listOf(row!!.row.id, row.tid, row.docked)
        }
        if (key == drawn) return update()
        val another = (drawn as? Triple<*, *, *>)?.second != (key as? Triple<*, *, *>)?.second || key !is Triple<*, *, *>
        drawn = key
        update = {}
        val view = when (page) {
            BottomPage.LOGO -> logo()
            BottomPage.GAME -> page(game(game!!))
            BottomPage.BUILD -> page(build(game!!))
            BottomPage.EXPLAIN -> page(explain(row!!))
        }
        stage.removeAllViews()
        stage.addView(view, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        update()
        if (another && Motion.on()) {
            val rest = view.alpha
            view.alpha = 0f
            view.animate().alpha(rest).setDuration(Motion.ENTER.toLong()).setInterpolator(Motion.OUT)
        }
    }

    /** A card in the middle, not too wide, that scrolls on a small screen. */
    private fun page(card: View): View {
        val side = Ui.dp(context, if (wide) 24f else 16f)
        val most = Ui.dp(context, if (wide) 880f else 560f)
        val room = maxOf(side, (context.resources.displayMetrics.widthPixels - most) / 2)
        val frame = FrameLayout(context).apply {
            setPadding(room, side, room, side)
            addView(card, FrameLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT, Gravity.CENTER))
        }
        return ScrollView(context).apply {
            isFillViewport = true
            isVerticalScrollBarEnabled = false
            addView(frame, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        }
    }

    private fun logo(): View = LinearLayout(context).apply {
        orientation = LinearLayout.VERTICAL
        gravity = Gravity.CENTER
        alpha = 0.6f
        addView(Themes.badge(context, if (wide) 128 else 96))
        Ui.add(this, Ui.title(context, BuildConfig.APP_NAME), 16, Ui.wrap())
    }

    /** The game's picture and name, with what else [info] has beside or under it. */
    private fun head(card: LinearLayout, game: Snapshot): LinearLayout {
        val top = Ui.row(context)
        val tile = Ui.tile(context, game.name, if (wide) 160 else 88)
        game.icon?.let { Ui.tileIcon(tile, it) }
        top.addView(tile)
        val info = LinearLayout(context).apply { orientation = LinearLayout.VERTICAL; setPadding(Ui.dp(context, 16f), 0, 0, 0) }
        info.addView(Ui.text(context, game.name, if (wide) 26f else 22f, R.color.pn_text, 800).apply { maxLines = 3; ellipsize = TextUtils.TruncateAt.END })
        top.addView(info, Ui.weight())
        card.addView(top)
        return info
    }

    private fun game(first: Snapshot): View {
        val card = Ui.card(context)
        val info = head(card, first)
        val state = Ui.add(info, Ui.status(context, "", R.color.pn_text), 8)
        val played = Ui.add(info, Ui.small(context, ""), 4)
        val other = Ui.add(info, Ui.small(context, ""), 4)
        val details = Ui.button(context, "Details", Ui.Kind.TONAL) { host.onBottomDetails(first.tid) }
        val main = when {
            first.plays -> Ui.button(context, "Play", Ui.Kind.PRIMARY) { host.onBottomPlay(first.tid) }
            !first.playable -> null
            else -> Ui.button(context, if (first.hasDump) "Build for native play" else "Choose the game file", Ui.Kind.PRIMARY) { host.onBottomBuild(first.tid) }
        }
        Ui.add(card, if (main == null) details else Ui.pair(context, main, details), 16)
        if (main != null && !first.plays && first.emulates) {
            Ui.add(card, Ui.button(context, "Play now with emulation", Ui.Kind.TONAL) { host.onBottomEmulate(first.tid) }, 8)
        }
        update = {
            latest?.let { now ->
                Ui.status(state, when {
                    now.plays -> "Ready to play"
                    now.encrypted -> "The game file is encrypted"
                    !now.playable -> "Not supported yet"
                    now.outdated -> "Needs to be built again"
                    now.hasDump -> "Not built yet"
                    else -> "The game file is missing"
                }, if (now.plays) R.color.pn_accent else R.color.pn_text_2)
                val ms = Seams.inGame.playTime(context, now.tid)
                line(played, ms?.let { "Played for ${playTime(it)}" })
                line(other, now.activeBuildName?.let { if (now.activeBuildFailed) "Building $it failed" else "Building $it, ${now.activeBuildPct} %" })
            }
        }
        return card
    }

    private fun line(view: TextView, text: String?) {
        view.text = text
        view.visibility = if (text == null) View.GONE else View.VISIBLE
    }

    private fun build(first: Snapshot): View {
        val card = Ui.card(context)
        val info = head(card, first)
        val state = Ui.add(info, Ui.status(context, "", R.color.pn_text), 8)
        val says = Ui.add(info, Ui.small(context, ""), 4)
        val bar: ProgressBar = Ui.add(card, Ui.progress(context), 16)
        val cancel = Ui.button(context, "Cancel", Ui.Kind.TONAL) { host.onBottomCancelBuild() }
        Ui.add(card, Ui.pair(context, cancel, Ui.button(context, "Screens off", Ui.Kind.TONAL) { host.onBottomScreensOff() }), 16)
        update = {
            latest?.let { now ->
                val failed = now.activeBuildFailed
                Ui.status(state, if (failed) "The build failed" else "Building, ${now.activeBuildPct} %", if (failed) R.color.pn_danger else R.color.pn_accent)
                says.text = now.activeBuildMsg
                bar.progress = now.activeBuildPct
                bar.visibility = if (failed) View.GONE else View.VISIBLE
                cancel.text = if (failed) "Close" else "Cancel"
            }
        }
        return card
    }

    private fun explain(what: Explained): View {
        val row = what.row
        fun store() = SettingsStore.of(context)
        val card = Ui.card(context)
        val top = Ui.row(context)
        val icon = ImageView(context).apply {
            setImageDrawable(Icons.get(context, row.icon, Icons.Ink.NORMAL))
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }
        top.addView(icon, LinearLayout.LayoutParams(Ui.dp(context, 32f), Ui.dp(context, 32f)))
        val words = LinearLayout(context).apply { orientation = LinearLayout.VERTICAL; setPadding(Ui.dp(context, 14f), 0, 0, 0) }
        words.addView(Ui.heading(context, row.name))
        words.addView(Ui.small(context, listOf(row.section, row.group).distinct().joinToString(", ")))
        top.addView(words, Ui.weight())
        card.addView(top)
        Ui.add(card, Ui.body(context, row.help), 12)
        if (row.control is Control.Opens) return card
        fun value() = store().value(row, what.tid, what.docked)
        val showValue: () -> Unit
        if (row.control == Control.Toggle) {
            val pick = Ui.Segmented(context, arrayOf("Off", "On"), if (value() == true) 1 else 0) { at ->
                Haptics.play(card, Haptics.Word.CLICK)
                store().set(row, what.tid, what.docked, at == 1)
                (explained ?: what).changed()
                update()
            }
            Ui.add(card, pick, 14)
            showValue = { pick.select(if (value() == true) 1 else 0) }
        } else {
            val box = Ui.inner(context, R.color.pn_tint)
            box.addView(Ui.small(context, "Now"))
            val now = Ui.add(box, Ui.text(context, "", 16f, R.color.pn_text, 700), 2)
            Ui.add(card, box, 14)
            val names = row.options(Way.NATIVE.takeIf { !store().emulation(row) }).filter { it.picked }.map { it.name }
            // a long list, as the countries, says nothing here
            if (names.size in 2..12) Ui.add(card, Ui.small(context, "You can choose ${names.joinToString(", ")}."), 10)
            showValue = { now.text = row.say(value()) }
        }
        val notes = Ui.add(card, Ui.small(context, ""), 10)
        update = {
            showValue()
            line(notes, listOfNotNull(
                "Only for this game.".takeIf { what.tid != null && row.scope == Scope.BOTH && store().isSet(row, what.tid, what.docked) },
                row.applies.tag?.let { "Used from the ${it.lowercase()}." },
            ).joinToString(" ").ifEmpty { null })
        }
        return card
    }
}

/** "3 h 12 min", or "less than a minute". */
internal fun playTime(ms: Long): String {
    val minutes = ms / 60_000
    return when {
        minutes < 1 -> "less than a minute"
        minutes < 60 -> "$minutes min"
        else -> "${minutes / 60} h ${minutes % 60} min"
    }
}
