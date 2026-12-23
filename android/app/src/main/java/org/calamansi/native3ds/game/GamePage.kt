// The layout follows Peanuts Native (GPL-3.0-or-later), app/src/main/java/dev/peanuts/ui/GamePage.java at 1cce6793b, written anew. See THIRD_PARTY_LICENSES.txt
package org.calamansi.native3ds.game

import android.app.Activity
import android.app.Application
import android.app.Dialog
import android.content.Context
import android.content.res.Configuration
import android.os.Bundle
import android.os.SystemClock
import android.text.TextUtils
import android.view.Gravity
import android.view.KeyEvent
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.ScrollView
import android.widget.Space
import android.widget.TextView
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import org.calamansi.native3ds.BuildJob
import org.calamansi.native3ds.BuildQueue
import org.calamansi.native3ds.KeyPresses
import org.calamansi.native3ds.R
import org.calamansi.native3ds.SettingsTransfer
import org.calamansi.native3ds.Sizes
import org.calamansi.native3ds.SmdhIconExtractor
import org.calamansi.native3ds.appPrefs
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.content.RomHacks
import org.calamansi.native3ds.emulation.Emulation
import org.calamansi.native3ds.emulation.Reason
import org.calamansi.native3ds.home.GameStart
import org.calamansi.native3ds.home.Library
import org.calamansi.native3ds.settings.Control
import org.calamansi.native3ds.settings.Row
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.SettingsTable
import org.calamansi.native3ds.settings.Way
import org.calamansi.native3ds.ui.BackdropView
import org.calamansi.native3ds.ui.Feel
import org.calamansi.native3ds.ui.GamePages
import org.calamansi.native3ds.ui.Icons
import org.calamansi.native3ds.ui.Motion
import org.calamansi.native3ds.ui.PadFocus
import org.calamansi.native3ds.ui.PageScroll
import org.calamansi.native3ds.ui.Route
import org.calamansi.native3ds.ui.RowAction
import org.calamansi.native3ds.ui.Rows
import org.calamansi.native3ds.ui.Seams
import org.calamansi.native3ds.ui.ThemeParts
import org.calamansi.native3ds.ui.Themes
import org.calamansi.native3ds.ui.Ui
import java.lang.ref.WeakReference
import java.util.concurrent.Executors

/** Part 4: all there is to one game, on one page over the start screen. */
object GamePage : GamePages {
    private var shown = WeakReference<GamePageWindow>(null)

    override val actions: Map<String, RowAction> = GameActions.all

    override fun open(act: Activity, tid: String, area: String?) {
        if (act.isFinishing || act.isDestroyed) return
        val now = shown.get()?.takeIf { it.isShowing }
        if (now != null && now.tid == tid && now.act === act) return now.goTo(area)
        now?.dismiss()
        shown = WeakReference(GamePageWindow(act, tid, area).also { it.show() })
    }
}

/**
 * The page is a window of its own over the activity it was opened from, so what an action opens (Android's file picker,
 * a sheet) belongs to that activity and comes back to this page.
 */
internal class GamePageWindow(val act: Activity, val tid: String, private var area: String?) : Dialog(act, R.style.Theme_Calamansi) {
    private val io = Executors.newSingleThreadExecutor { Thread(it, "game page") }
    private val root = object : FrameLayout(act) {
        override fun onConfigurationChanged(new: Configuration?) {
            super.onConfigurationChanged(new)
            draw()
        }
    }
    private val backdrop = BackdropView(act)
    private val keys = KeyPresses()

    private var facts = GameFacts.of(act, tid)
    private var holds: GameHolds? = GameActions.holds(tid)
    private var route: Route = Seams.emulation.routeFor(tid)
    private var building = buildState()

    /** The page of a group, one step further in than its area. */
    private var inside: String? = null
    private var docked = SettingsStore.of(act).docked(tid)
    private var rows: Rows? = null
    private var pane: ScrollView? = null
    private var insets = WindowInsetsCompat.CONSUMED
    private var watch: BuildCard? = null

    private val wide: Boolean get() = act.resources.configuration.screenWidthDp >= WIDE_DP

    private val life = object : Application.ActivityLifecycleCallbacks {
        override fun onActivityResumed(a: Activity) { if (a === act) backdrop.setRunning(true) }
        override fun onActivityPaused(a: Activity) { if (a === act) backdrop.setRunning(false) }
        override fun onActivityDestroyed(a: Activity) { if (a === act && isShowing) dismiss() }
        override fun onActivityCreated(a: Activity, saved: Bundle?) {}
        override fun onActivityStarted(a: Activity) {}
        override fun onActivityStopped(a: Activity) {}
        override fun onActivitySaveInstanceState(a: Activity, out: Bundle) {}
    }

    /** Once a second while the page is up: the build that runs, and one that ended. */
    private val tick = object : Runnable {
        override fun run() {
            val now = buildState()
            if (now != building) {
                building = now
                reload()
                draw()
            } else {
                watch?.update()
            }
            root.postDelayed(this, 1000)
        }
    }

    private enum class Building { NO, WAITS, RUNS, FAILED }

    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        Themes.apply(context)
        setTitle(facts.name)
        root.addView(backdrop, FrameLayout.LayoutParams(FILL, FILL))
        setContentView(root)
        window?.run {
            setLayout(FILL, FILL)
            WindowCompat.setDecorFitsSystemWindows(this, false)
            // also beside the camera when held sideways, as the start screen is
            attributes = attributes.apply { layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES }
            PadFocus.watch(this)
        }
        ViewCompat.setOnApplyWindowInsetsListener(root) { _, now ->
            insets = now
            pad()
            now
        }
        draw(enter = true)
    }

    override fun onStart() {
        super.onStart()
        act.registerActivityLifecycleCallbacks(life)
        backdrop.setRunning(true)
        root.postDelayed(tick, 1000)
    }

    override fun onStop() {
        super.onStop()
        act.unregisterActivityLifecycleCallbacks(life)
        backdrop.setRunning(false)
        root.removeCallbacks(tick)
        rows?.closed()
        if (!act.isDestroyed) Seams.home.rescan(act) // the game may have another mark, name or place in the list now
        io.shutdown()
    }

    /** Back from a sheet, a picker or the game: what it changed shows. */
    override fun onWindowFocusChanged(has: Boolean) {
        super.onWindowFocusChanged(has)
        if (has) reload() else keys.clear()
    }

    private fun buildState(): Building {
        val now = BuildJob.current
        return when {
            now?.tid == tid -> if (now.failed) Building.FAILED else Building.RUNS
            BuildQueue.get(act).run { running && items().any { it.titleId == tid } } -> Building.WAITS
            else -> Building.NO
        }
    }

    /** Reads what the page shows again, and draws it anew when it is not the same. */
    private fun reload() {
        if (io.isShutdown) return
        // a ROM hack can be removed from its own page
        if (GameKey.isHack(tid) && tid !in RomHacks.installed(act)) return dismiss()
        io.execute {
            val now = GameFacts.of(act, tid)
            root.post {
                val way = Seams.emulation.routeFor(tid)
                val same = now == facts && way.way == route.way && way.why == route.why
                facts = now
                route = way
                if (same) rows?.refresh() else draw()
            }
            val more = runCatching { GameHolds.of(act, now) }.getOrNull() ?: return@execute
            root.post {
                GameActions.holds(tid, more)
                if (more != holds) {
                    holds = more
                    draw()
                }
            }
        }
    }

    // ---- where the page is ----

    fun goTo(to: String?) {
        area = to
        inside = null
        draw(enter = true)
    }

    private fun back() {
        val from = area
        when {
            inside != null -> { inside = null; draw(enter = true, focus = ADVANCED_ROW) }
            from != null -> { area = null; draw(enter = true, focus = from) }
            else -> dismiss()
        }
    }

    @Deprecated("Deprecated in Java")
    override fun onBackPressed() = back()

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        val code = event.keyCode
        val step = PadFocus.tabStep(code)
        if (!PadFocus.isBack(code) && step == 0 && code != KeyEvent.KEYCODE_BUTTON_Y) return super.dispatchKeyEvent(event)
        if (!keys.accepts(event.action, code, event.repeatCount)) return true
        when {
            // on release, so what comes up next does not get the rest of the press
            event.action == KeyEvent.ACTION_UP && PadFocus.isBack(code) -> back()
            event.action == KeyEvent.ACTION_UP && step == 0 -> primary()
            event.action == KeyEvent.ACTION_DOWN && step != 0 && event.repeatCount == 0 -> stepArea(step)
        }
        return true
    }

    private fun stepArea(by: Int) {
        val shown = GameAreas.shown(tid, builds(), probe()::has)
        val now = area
        val next = if (now == null) (if (by > 0) shown.first() else shown.last()).name else GameAreas.step(shown, now, by)
        if (next != now || inside != null) goTo(next)
    }

    /** For which rows there are, without drawing any. */
    private fun probe() = Rows(act, tid, docked, route.way)

    // ---- the big button ----

    /** Without a profile there is nothing to build; while emulation is not here the area is shown as ever. */
    private fun builds() = !GameStart.emulationWorks || Emulation.canPlayNatively(tid)

    private fun main() = GameAreas.main(route.way, building == Building.RUNS || building == Building.WAITS, facts.built, facts.outdated.isNotEmpty(), facts.dump.isNotEmpty(), facts.locked)

    private fun primary() {
        when (main()) {
            GameAreas.Main.PLAY -> Seams.home.play(act, tid)
            GameAreas.Main.PICK -> DumpSheet.show(act, tid) { reload() }
            GameAreas.Main.BUILD, GameAreas.Main.REBUILD -> {
                Seams.home.build(act, tid)
                building = buildState()
                goTo(SettingsTable.AREA_BUILD)
            }
            GameAreas.Main.WATCH -> goTo(SettingsTable.AREA_BUILD)
        }
    }

    private fun primaryButton(): View {
        val main = main()
        val icon = when (main) {
            GameAreas.Main.PLAY -> R.drawable.ic_play
            GameAreas.Main.PICK -> R.drawable.ic_search
            else -> R.drawable.ic_build
        }
        val click = View.OnClickListener { primary() }
        return Ui.action(act, icon, main.label, Ui.Kind.PRIMARY, if (main == GameAreas.Main.PLAY) Feel.launch(click) else click).apply {
            minimumHeight = dp(48)
            tag = PLAY
        }
    }

    /** What else can be done with the game as it is: the other way to play it, or the way back to native play. */
    private fun secondButton(): View? {
        if (!GameStart.emulationWorks || facts.locked) return null
        val reason = Emulation.look(tid).reason
        val ready = facts.dump.isNotEmpty() && building == Building.NO
        return when {
            reason == Reason.CRASHED -> Ui.button(act, "Try native again", Ui.Kind.TONAL) { Emulation.tryNativeAgain(act, tid); reload() }
            route.way == Way.EMULATION && ready && (reason == Reason.OUTDATED || reason == Reason.MOD || reason == Reason.NOT_BUILT) ->
                Ui.button(act, if (reason == Reason.NOT_BUILT) "Build for native play" else "Build again", Ui.Kind.TONAL) {
                    Seams.home.build(act, tid)
                    building = buildState()
                    goTo(SettingsTable.AREA_BUILD)
                }
            route.way == Way.NATIVE && ready && main() != GameAreas.Main.PLAY ->
                Ui.button(act, "Play now with emulation", Ui.Kind.TONAL) { Library.find(tid)?.let { GameStart.play(act, it, way = Way.EMULATION) } }
            else -> null
        }
    }

    // ---- drawing ----

    private fun draw(enter: Boolean = false, focus: String? = null) {
        val at = focus ?: root.findFocus()?.tag as? String
        // each time: Android's dark mode can change while the page shows
        root.setBackgroundColor(Ui.col(act, R.color.pn_bg))
        window?.let { WindowCompat.getInsetsController(it, root) }?.run {
            val light = Themes.light(act, Themes.current(act))
            isAppearanceLightStatusBars = light
            isAppearanceLightNavigationBars = light
        }
        val scrolled = if (enter) 0 else pane?.scrollY ?: 0
        rows?.closed()
        rows = null
        watch = null
        while (root.childCount > 1) root.removeViewAt(1)

        val column = LinearLayout(act).apply { orientation = LinearLayout.VERTICAL }
        if (enter) ViewCompat.setAccessibilityPaneTitle(column, inside ?: area ?: facts.name)
        val scroll = PageScroll(act).apply {
            addView(column, FrameLayout.LayoutParams(FILL, WRAP))
        }
        pane = scroll
        val now = area
        if (wide) {
            val panel = PageScroll(act).apply {
                isVerticalScrollBarEnabled = false
                addView(panel(), FrameLayout.LayoutParams(FILL, WRAP))
            }
            val sides = Sides(act, panel, scroll)
            sides.addView(panel, LinearLayout.LayoutParams(dp(PANEL_DP), FILL))
            sides.addView(scroll, LinearLayout.LayoutParams(0, FILL, 1f).apply { marginStart = dp(GAP_DP) })
            root.addView(sides, FrameLayout.LayoutParams(FILL, FILL))
        } else {
            root.addView(scroll, FrameLayout.LayoutParams(FILL, FILL))
            if (now == null) game(column) else column.addView(Ui.header(act, Ui.back(act) { back() }, inside ?: now, facts.name, null))
        }
        if (now == null) tiles(column) else areaPage(column, now)
        pad()

        val target = at?.let { root.findViewWithTag<View>(it) } ?: first(column)
        // where a controller starts when it is picked up after a finger; Android would take the first view, Back
        target?.isFocusedByDefault = true
        // a finger needs no focus, and asking for it then would only make the keyboard's frame flash
        if (!root.isInTouchMode) target?.post { target.requestFocus() }
        if (scrolled > 0) scroll.post { scroll.scrollTo(0, scrolled) }
        if (enter) Motion.enterPage(column, 0)
    }

    /** Where the focus starts: on the first tile, or on an area's first row and not on Back over it. */
    private fun first(column: ViewGroup): View? {
        if (area == null) return column.findViewWithTag(GameAreas.shown(tid, builds(), probe()::has).first().name)
        val all = PadFocus.focusables(column)
        if (!wide && all.size > 1) all.removeAt(0)
        return PadFocus.first(all)
    }

    /** The bars and the camera, and a page that stays readable on a very wide display. */
    private fun pad() {
        val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
        val gutter = dp(if (act.resources.configuration.screenWidthDp < 360) 16 else 20)
        val width = act.resources.displayMetrics.widthPixels
        val side = maxOf(gutter, (width - bars.left - bars.right - dp(MAX_DP)) / 2)
        val top = bars.top + dp(8)
        val bottom = bars.bottom + dp(20)
        val page = root.getChildAt(1) ?: return
        if (page is Sides) {
            page.setPadding(side + bars.left, 0, side + bars.right, 0)
            page.panel.setPadding(0, top, 0, bottom)
            page.pane.setPadding(0, top, 0, bottom)
        } else {
            page.setPadding(side + bars.left, top, side + bars.right, bottom)
        }
    }

    private fun cover(size: Int): TextView = Ui.tile(act, facts.name, size).also { tile ->
        val kept = SmdhIconExtractor.getCached(act, tid)
        if (kept != null) return@also Ui.tileIcon(tile, kept)
        val dump = facts.dump
        if (dump.isNotEmpty() && !io.isShutdown) io.execute {
            val picture = SmdhIconExtractor.extractOrLoad(act, tid, dump) ?: return@execute
            tile.post { Ui.tileIcon(tile, picture) }
        }
    }

    private fun name(size: Float) = Ui.text(act, facts.name, size, R.color.pn_text, 800).apply {
        maxLines = 3
        ellipsize = TextUtils.TruncateAt.END
        ViewCompat.setAccessibilityHeading(this, true)
    }

    /** The version and who made the game. */
    private fun origin(): TextView? =
        listOfNotNull(holds?.update?.let { "Update $it" }, holds?.publisher).joinToString(" · ").ifEmpty { null }?.let { Ui.small(act, it).apply { maxLines = 2; ellipsize = TextUtils.TruncateAt.END } }

    private fun way(): View = LinearLayout(act).apply {
        orientation = LinearLayout.VERTICAL
        Ui.add(this, Ui.statusChip(act, if (facts.locked) "Encrypted" else if (route.way == Way.EMULATION) "Runs in emulation" else "Native play"), 0, Ui.wrap())
        val line = GameAreas.line(main(), route.way, route.why, facts.locked)
        // the chip has said it already
        if (line != "Runs natively.") Ui.add(this, Ui.small(act, line), 4)
        holds?.problem?.let { Ui.add(this, Ui.status(act, it, R.color.pn_danger), 4) }
        if (holds?.rebuild == true && holds?.problem == null && route.way == Way.NATIVE) Ui.add(this, Ui.status(act, "Its update or mods changed. It is built again before it starts.", R.color.pn_accent), 4)
    }

    /** The game at the left of a wide page. */
    private fun panel() = LinearLayout(act).apply {
        orientation = LinearLayout.VERTICAL
        addView(Ui.back(act) { back() })
        addView(cover(COVER_DP), LinearLayout.LayoutParams(dp(COVER_DP), dp(COVER_DP)).apply { topMargin = dp(10) })
        Ui.add(this, name(18f), 10)
        origin()?.let { Ui.add(this, it, 4) }
        Ui.add(this, Ui.small(act, Words.played(facts)), 4)
        Ui.add(this, way(), 10)
        addView(View(act), LinearLayout.LayoutParams(1, 0, 1f))
        Ui.add(this, primaryButton(), 12)
        secondButton()?.let { Ui.add(this, it, 8) }
    }

    /** The game on top of an upright page. */
    private fun game(column: LinearLayout) {
        column.addView(Ui.back(act) { back() })
        val top = Ui.row(act)
        top.addView(cover(104), LinearLayout.LayoutParams(dp(104), dp(104)))
        top.addView(
            LinearLayout(act).apply {
                orientation = LinearLayout.VERTICAL
                addView(name(20f))
                origin()?.let { Ui.add(this, it, 4) }
                Ui.add(this, Ui.small(act, Words.played(facts)), 4)
            },
            Ui.weight().apply { marginStart = dp(16) },
        )
        Ui.add(column, top, 12)
        Ui.add(column, way(), 12)
        Ui.add(column, primaryButton(), 14)
        secondButton()?.let { Ui.add(column, it, 8) }
        Ui.add(column, View(act), 10, LinearLayout.LayoutParams(1, 1))
    }

    // ---- the tiles ----

    private fun tiles(column: LinearLayout) {
        val probe = probe()
        val shown = GameAreas.shown(tid, builds(), probe::has)
        val room = act.resources.configuration.screenWidthDp.coerceAtMost(MAX_DP) - if (wide) PANEL_DP + GAP_DP + 40 else 40
        val across = if (room >= 700) 3 else 2
        if (wide) column.addView(View(act), LinearLayout.LayoutParams(1, dp(4)))
        for ((at, line) in shown.chunked(across).withIndex()) {
            val row = LinearLayout(act)
            for (i in 0 until across) {
                val area = line.getOrNull(i)
                // the empty place is as high as the row: with a height of its own the row took that and the last tile was gone
                row.addView(if (area == null) Space(act) else tile(area, probe), LinearLayout.LayoutParams(0, FILL, 1f).apply { if (i > 0) marginStart = dp(8) })
            }
            Ui.add(column, row, if (at == 0) 0 else 8)
        }
    }

    private fun tile(area: GameAreas.Area, probe: Rows): View {
        val line = tileLine(area, probe)
        val icon = Ui.text(act, "", 17f, R.color.pn_text, 400).apply {
            gravity = Gravity.CENTER
            background = ThemeParts.surface(act, ThemeParts.Part.TILE, Ui.col(act, R.color.pn_tint), dp(11).toFloat(), 0, 0)
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }
        Icons.tile(icon, area.icon)
        val words = LinearLayout(act).apply {
            orientation = LinearLayout.VERTICAL
            addView(Ui.text(act, area.name, 15f, R.color.pn_text, 600).apply { isSingleLine = true; ellipsize = TextUtils.TruncateAt.END })
            addView(Ui.small(act, line).apply { maxLines = if (wide) 1 else 2; ellipsize = TextUtils.TruncateAt.END })
        }
        return LinearLayout(act).apply {
            orientation = if (wide) LinearLayout.HORIZONTAL else LinearLayout.VERTICAL
            gravity = if (wide) Gravity.CENTER_VERTICAL else Gravity.TOP
            minimumHeight = dp(if (wide) 60 else 104)
            setPadding(dp(if (wide) 10 else 12), dp(if (wide) 8 else 12), dp(if (wide) 10 else 12), dp(if (wide) 8 else 12))
            background = ThemeParts.pressable(act, ThemeParts.Part.CARD, Ui.col(act, R.color.pn_card), dp(16).toFloat(), Ui.col(act, R.color.pn_card_stroke), dp(1))
            addView(icon, LinearLayout.LayoutParams(dp(36), dp(36)))
            addView(words, if (wide) Ui.weight().apply { marginStart = dp(10) } else Ui.fill().apply { topMargin = dp(8) })
            isFocusable = true
            tag = area.name
            contentDescription = "${area.name}. $line"
            setOnClickListener(Feel.row { goTo(area.name) })
        }
    }

    private fun tileLine(area: GameAreas.Area, probe: Rows): String {
        val store = SettingsStore.of(act)
        fun says(id: String) = SettingsTable[id].takeIf(probe::has)?.let { it.say(store.value(it, tid, docked)) }
        val held = holds
        val words = when (area.name) {
            SettingsTable.AREA_GRAPHICS -> listOfNotNull(says("scale"), says("aa").takeIf { it != "Off" })
            SettingsTable.AREA_SCREENS -> listOfNotNull(says("layout"))
            SettingsTable.AREA_LOCAL -> listOfNotNull(says("nickname")?.let { "Your name: $it" })
            SettingsTable.AREA_MODS -> listOfNotNull(
                held?.update?.let { "Update $it" },
                held?.dlc?.takeIf { it > 0 }?.let { "$it DLC" },
                held?.mods?.takeIf { it > 0 }?.let { "${held.modsOn} of $it mods on" },
                held?.textures?.let { "HD textures" },
            )
            SettingsTable.AREA_SAVES -> listOfNotNull(held?.moments?.takeIf { it > 0 }?.let { if (it == 1) "1 saved moment" else "$it saved moments" })
            SettingsTable.AREA_BUILD -> listOf(
                when (building) {
                    Building.RUNS -> "Building, ${BuildJob.current?.pct ?: 0} %"
                    Building.WAITS -> "Waits for its turn"
                    Building.FAILED -> "The last build failed"
                    Building.NO -> if (facts.outdated.isNotEmpty()) "Out of date" else if (facts.built) "Built" else "Not built yet"
                },
            )
            SettingsTable.AREA_FILES -> listOfNotNull(held?.bytes?.takeIf { it > 0 }?.let { "Takes ${Sizes.text(it)}" })
            else -> {
                val changed = GameAreas.groups(area.name, tid).values.flatten().count { it.control !is Control.Opens && probe.has(it) && store.isSet(it, tid, docked) }
                if (changed > 0) listOf("$changed only for this game") else emptyList()
            }
        }
        return words.joinToString(", ").ifEmpty { area.about }
    }

    // ---- an area ----

    private fun areaPage(column: LinearLayout, now: String) {
        if (wide) column.addView(Ui.header(act, null, inside ?: now, null))
        // a build can be removed too while the game is played with emulation
        val rows = Rows(act, tid, docked, if (now == SettingsTable.AREA_BUILD) Way.NATIVE else route.way, ::changed)
        this.rows = rows
        val groups = GameAreas.groups(now, tid)
        inside?.let { return rows.addGroup(column, null, groups[it].orEmpty()) }
        val hasDocked = (now == SettingsTable.AREA_GRAPHICS || now == SettingsTable.AREA_SCREENS) && rows.has(SettingsTable["dock_mode"])
        if (hasDocked) {
            Ui.add(column, Ui.Segmented(act, arrayOf("Handheld", "Docked"), if (docked) 1 else 0) { docked = it == 1; draw(focus = DOCKED) }.apply { getChildAt(if (docked) 1 else 0).tag = DOCKED }, 8)
            Ui.add(column, Ui.small(act, if (docked) "What this game uses on a TV or monitor." else "What this game uses on the device's own screen."), 6)
        }
        if (now == SettingsTable.AREA_BUILD) BuildCard().also { watch = it }.add(column)
        for ((name, list) in groups) {
            if (name == SettingsTable.ADVANCED) continue
            rows.addGroup(column, name.takeIf { groups.size > 1 }, list)
        }
        if (groups[SettingsTable.ADVANCED].orEmpty().any(rows::has)) {
            own(column, null, "terminal", SettingsTable.ADVANCED, "Settings that rarely need a change", ADVANCED_ROW) { inside = SettingsTable.ADVANCED; draw(enter = true) }
        }
        when (now) {
            SettingsTable.AREA_SAVES -> if ((holds?.moments ?: 0) > 0) {
                val moments = SettingsTable["moments"]
                own(column, moments.name, moments.icon, moments.name, moments.help, moments.id) { MomentsSheet.show(act, tid) { reload() } }
            }
            SettingsTable.AREA_FILES -> holds?.sizes?.takeIf { it.isNotEmpty() }?.let { sizes ->
                own(column, "Space this game takes", "storage", Sizes.text(sizes.sumOf { it.second }), Words.sizes(sizes), "space", null)
            }
            SettingsTable.AREA_HELP -> {
                own(column, "This game", "undo", "Use the tested defaults again", "Every setting you changed only for this game goes back. Its saves and buttons stay.", "reset", ::askReset)
                own(column, "About", "history", "Played", Words.played(facts), "played", null)
                own(column, null, "cartridge", "Game ID", listOf(GameKey.programId(tid), facts.product).filter { it.isNotEmpty() }.joinToString(" · "), "id", null)
            }
        }
    }

    /** A row that is not in the table of settings: what this page shows or does itself. */
    private fun own(column: LinearLayout, title: String?, icon: String, name: String, value: String, tag: String, run: (() -> Unit)?) {
        if (title != null && title != name) Ui.add(column, Ui.section(act, title), 14)
        val row = Ui.Setting(act, "", name, run?.let { View.OnClickListener { _ -> it() } }).value(value)
        if (run != null) row.chevron(act) else row.onlyTells()
        Icons.tile(row.tile, icon)
        row.view.tag = tag
        Ui.add(column, Ui.listCard(act).apply { addView(row.view, Ui.fill()) }, if (title != null && title == name) 14 else 6)
    }

    private fun changed(row: Row) {
        // how the game runs may follow from it, and with that which rows there are
        val way = Seams.emulation.routeFor(tid)
        if (way.way != route.way || way.why != route.why || row.control is Control.Opens) reload()
        // a finger moves no focus, which is what has the bottom screen explain a row
        if (root.isInTouchMode) Seams.settings.explain(act, row, tid, docked) { rows?.refresh() }
    }

    private fun askReset() = confirm(
        act,
        "Use the tested defaults again?",
        "What you set only for ${facts.name} is forgotten. It then follows your settings for all games and what was tested for it. Its saves and its buttons stay.",
        "Reset",
    ) {
        SettingsTransfer.resetGame(appPrefs(act), tid)
        toast(act, "${facts.name} uses the tested defaults.")
        reload()
        draw()
    }

    /** The build on top of its area: how far it is, why it failed, or what one takes. */
    private inner class BuildCard {
        private val words = Ui.body(act, "")
        private val bar: ProgressBar = Ui.progress(act).apply { max = 100 }

        fun add(column: LinearLayout) {
            val card = Ui.card(act)
            card.addView(words)
            when (building) {
                Building.RUNS -> {
                    Ui.add(card, bar, 12)
                    Ui.add(card, Ui.button(act, "Stop the build", Ui.Kind.TONAL) { GameActions.stopBuild(act) }.apply { tag = "stop_build" }, 12)
                }
                Building.WAITS -> Ui.add(card, Ui.button(act, "Don't build it", Ui.Kind.TONAL) { BuildQueue.get(act).remove(tid) }.apply { tag = "stop_build" }, 12)
                Building.FAILED -> Ui.add(card, Ui.button(act, "OK", Ui.Kind.TONAL) { BuildJob.dismiss() }.apply { tag = "stop_build" }, 12)
                Building.NO -> {}
            }
            Ui.add(column, card, 8)
            update()
        }

        fun update() {
            val job = BuildJob.current?.takeIf { it.tid == tid }
            words.text = when (building) {
                Building.RUNS, Building.FAILED -> job?.status(SystemClock.elapsedRealtime()) ?: ""
                Building.WAITS -> "Waits until ${BuildJob.current?.name ?: "the device is ready"}${if (BuildJob.current != null) " is done" else ""}."
                Building.NO -> idle()
            }
            if (job != null) Motion.progress(bar, job.pct, false)
        }

        private fun idle(): String {
            val free = act.filesDir.usableSpace
            val took = facts.buildSeconds.takeIf { it > 0 }?.let { " It took ${Words.duration(it.toLong())}." }.orEmpty()
            val size = holds?.sizes?.firstOrNull { it.first == "Build" }?.let { " It takes ${Sizes.text(it.second)}." }.orEmpty()
            val needs = "A build needs about ${Sizes.text(BuildJob.WORK_BYTES)} free while it runs. ${Sizes.text(free)} are free."
            return when {
                facts.outdated.isNotEmpty() -> "The build is out of date. ${facts.outdated} $needs"
                facts.built -> "Built for this device.$took$size"
                facts.dump.isEmpty() -> "The game's file was not found. Choose it under Files first."
                else -> "Not built yet. The first build takes some minutes, and you can use the app meanwhile. $needs"
            }
        }
    }

    private fun dp(v: Int) = Ui.dp(act, v.toFloat())

    /** The game at the left and its page at the right. Left and right go between them, up and down stay in one. */
    private class Sides(context: Context, val panel: ViewGroup, val pane: ViewGroup) : LinearLayout(context) {
        private var last: View? = null

        override fun focusSearch(focused: View, direction: Int): View? {
            val from = if (inside(panel, focused)) panel else pane
            if (from === pane) last = focused
            val next = super.focusSearch(focused, direction)
            return when {
                direction == View.FOCUS_RIGHT && from === panel -> last?.takeIf { it.isAttachedToWindow && it.isShown } ?: PadFocus.first(PadFocus.focusables(pane)) ?: next
                direction == View.FOCUS_LEFT && from === pane && (next == null || !inside(pane, next)) -> panel.findViewWithTag(PLAY) ?: next
                (direction == View.FOCUS_UP || direction == View.FOCUS_DOWN) && next != null && !inside(from, next) -> focused
                else -> next
            }
        }

        private fun inside(of: ViewGroup, view: View): Boolean = generateSequence(view.parent) { it.parent }.any { it === of }
    }

    private companion object {
        const val FILL = ViewGroup.LayoutParams.MATCH_PARENT
        const val WRAP = ViewGroup.LayoutParams.WRAP_CONTENT
        const val WIDE_DP = 600
        const val PANEL_DP = 210
        const val GAP_DP = 18
        const val COVER_DP = 140
        const val MAX_DP = 1040
        const val PLAY = "play the game"
        const val DOCKED = "handheld or docked"
        const val ADVANCED_ROW = "advanced settings"
    }
}
