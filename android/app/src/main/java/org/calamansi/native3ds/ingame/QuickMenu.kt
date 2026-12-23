// The rail and its measures are those of Peanuts Native (GPL-3.0-or-later), app/src/main/java/dev/peanuts/ingame/Rail.java at 1cce6793b, written anew. See THIRD_PARTY_LICENSES.txt
package org.calamansi.native3ds.ingame

import android.annotation.SuppressLint
import android.app.Activity
import android.content.Context
import android.content.res.Configuration
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.ViewTreeObserver
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import org.calamansi.native3ds.Enhancement
import org.calamansi.native3ds.InputSettings
import org.calamansi.native3ds.OptionsBridge
import org.calamansi.native3ds.PlayerOptions
import org.calamansi.native3ds.R
import org.calamansi.native3ds.WirelessDialog
import org.calamansi.native3ds.appPrefs
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.nativeAnswer
import org.calamansi.native3ds.settings.Control
import org.calamansi.native3ds.settings.Row
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.SettingsTable
import org.calamansi.native3ds.settings.Way
import org.calamansi.native3ds.settings.objects
import org.calamansi.native3ds.ui.Haptics
import org.calamansi.native3ds.ui.Icons
import org.calamansi.native3ds.ui.Motion
import org.calamansi.native3ds.ui.Rows
import org.calamansi.native3ds.ui.Seams
import org.calamansi.native3ds.ui.Sheet
import org.calamansi.native3ds.ui.Toasts
import org.calamansi.native3ds.ui.Ui
import org.json.JSONObject
import java.io.IOException
import java.util.Locale

/** From the right: the settings that change while the game runs, in tabs on a rail of icons. */
@SuppressLint("ViewConstructor")
class QuickMenu(act: Activity, private val host: GameHost, private val menus: Menus) : Drawer(act, menus, "Quick menu", fromLeft = false) {
    private val tid get() = host.titleId()
    private val store get() = SettingsStore.of(act)
    private val docked get() = store.docked(tid)
    private val upright get() = resources.configuration.orientation == Configuration.ORIENTATION_PORTRAIT

    private var tabs = emptyList<String>()
    var tab = SettingsTable.TAB_SESSION
        private set
    private var rows: Rows? = null

    /** Taking out the row that has the focus hands it to the first tab: that is no choice of the player. */
    private var drawing = false

    /** What the tabs were drawn for; they are drawn again when it is another. */
    private var drawnFor: Any? = null
    private val numbers = LinkedHashMap<String, TextView>()

    private val block = View(act).apply { background = Ui.round(Ui.col(act, R.color.pn_primary), Ui.dp(act, 12f).toFloat(), 0, 0) }
    private val items = LinearLayout(act).apply { orientation = LinearLayout.VERTICAL }
    private val rail = Column(act) { from, direction ->
        when (direction) {
            View.FOCUS_RIGHT -> firstRow()
            View.FOCUS_LEFT -> from
            else -> if (items.indexOfChild(from) + (if (direction == View.FOCUS_DOWN) 1 else -1) in 0 until items.childCount) null else from
        }
    }
    private val back = Ui.back(act) { menus.back() }
    private val title = Ui.heading(act, "")
    private val content = LinearLayout(act).apply { orientation = LinearLayout.VERTICAL }
    private val scroll = ScrollView(act).apply {
        isFocusable = false
        isVerticalFadingEdgeEnabled = true
        setFadingEdgeLength(Ui.dp(act, 24f))
    }
    private val restart = LinearLayout(act).apply { orientation = LinearLayout.VERTICAL }

    private val follow = ViewTreeObserver.OnGlobalFocusChangeListener { _, now ->
        val at = items.indexOfChild(now)
        if (at >= 0 && !drawing && tabs[at] != tab) show(tabs[at])
    }
    private val tick = object : Runnable {
        override fun run() {
            showNumbers()
            postDelayed(this, 500L)
        }
    }

    init {
        sheet.orientation = LinearLayout.HORIZONTAL
        rail.setBackgroundColor(Ui.col(act, R.color.pn_card))
        val stack = FrameLayout(act).apply { setPadding(0, Ui.dp(act, 8f), 0, Ui.dp(act, 8f)) }
        stack.addView(block, FrameLayout.LayoutParams(Ui.dp(act, 48f), 0, Gravity.CENTER_HORIZONTAL))
        stack.addView(items)
        rail.addView(ScrollView(act).apply { isFocusable = false; isVerticalScrollBarEnabled = false; addView(stack) }, FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT))
        sheet.addView(rail, LinearLayout.LayoutParams(Ui.dp(act, RAIL_DP), ViewGroup.LayoutParams.MATCH_PARENT))
        sheet.addView(Ui.divider(act), LinearLayout.LayoutParams(Ui.dp(act, 1f), ViewGroup.LayoutParams.MATCH_PARENT))

        // left of a row is the tab it belongs to, not the header's button above it
        val beside = Column(act) { from, direction -> items.getChildAt(tabs.indexOf(tab)).takeIf { direction == View.FOCUS_LEFT && from !== back } }
        val column = LinearLayout(act).apply { orientation = LinearLayout.VERTICAL }
        val head = Ui.row(act)
        head.setPadding(Ui.dp(act, 12f), Ui.dp(act, 8f), Ui.dp(act, 12f), Ui.dp(act, 4f))
        head.addView(back)
        head.addView(title, Ui.weight().apply { marginStart = Ui.dp(act, 12f) })
        column.addView(head)
        content.setPadding(Ui.dp(act, 12f), 0, Ui.dp(act, 12f), Ui.dp(act, 16f))
        scroll.addView(content)
        column.addView(scroll, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))
        restart.setPadding(Ui.dp(act, 12f), Ui.dp(act, 8f), Ui.dp(act, 12f), Ui.dp(act, 12f))
        restart.addView(Ui.small(act, "Some changes wait for the next start."))
        Ui.add(restart, Ui.button(act, "Restart now", Ui.Kind.PRIMARY) { host.restartGame() }, 6)
        column.addView(restart)
        beside.addView(column)
        sheet.addView(beside, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.MATCH_PARENT, 1f))
    }

    override fun widthOn(width: Int) = (width * 44 / 100).coerceIn(Ui.dp(act, 340f), Ui.dp(act, 460f))

    override fun first(): View? = items.getChildAt(tabs.indexOf(tab))

    private fun firstRow(): View? = content.getFocusables(View.FOCUS_DOWN).firstOrNull() ?: restart.getFocusables(View.FOCUS_DOWN).firstOrNull()

    override fun open(byPad: Boolean) {
        if (isOpen) return
        super.open(byPad)
        viewTreeObserver.addOnGlobalFocusChangeListener(follow)
        post(tick)
    }

    override fun close() {
        if (!isOpen) return
        viewTreeObserver.removeOnGlobalFocusChangeListener(follow)
        removeCallbacks(tick)
        rows?.closed()
        super.close()
    }

    override fun build() {
        drawing = true
        drawnFor = drawnFor()
        tabs = SettingsTable.TABS.filter {
            it == SettingsTable.TAB_SESSION || it == SettingsTable.TAB_CHEATS && store.usable(SettingsTable["cheats"], tid, host.way) || shown(it).isNotEmpty()
        }
        if (tab !in tabs) tab = SettingsTable.TAB_SESSION
        items.removeAllViews()
        val height = Ui.dp(act, if (tabs.size > 6) 46f else 50f)
        for (name in tabs) {
            val item = ImageView(act).apply {
                scaleType = ImageView.ScaleType.CENTER
                contentDescription = name
                isClickable = true
                isFocusable = true
                setOnClickListener { show(name) }
            }
            items.addView(item, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, height))
        }
        block.layoutParams = block.layoutParams.apply { this.height = height }
        block.translationY = (tabs.indexOf(tab) * height).toFloat()
        draw()
    }

    /** The tabs depend on the displays, how the device is held and the picture set in use. */
    private fun drawnFor(): Any = listOf(docked, host.twoDisplays(), upright, usesGyroscope())

    override fun refresh() {
        if (!isOpen) return
        if (drawnFor() != drawnFor) keepingPlace { build() } else rows?.refresh()
        restart.visibility = if (menus.waiting) View.VISIBLE else View.GONE
    }

    /** One tab up or down the rail, and round again. */
    fun step(by: Int) {
        val onRail = items.indexOfChild(findFocus()) >= 0
        val had = findFocus() != null
        show(tabs[(tabs.indexOf(tab) + by + tabs.size) % tabs.size])
        if (had) (if (onRail) first() else firstRow() ?: first())?.requestFocus()
    }

    fun show(name: String) {
        if (name !in tabs || name == tab) return
        tab = name
        Haptics.play(this, Haptics.Word.TICK)
        val to = (tabs.indexOf(name) * items.getChildAt(0).layoutParams.height).toFloat()
        block.animate().cancel()
        if (Motion.on()) block.animate().translationY(to).setDuration(160L).setInterpolator(Motion.OUT) else block.translationY = to
        draw()
        if (Motion.fades()) {
            content.alpha = 0f
            content.animate().alpha(1f).setDuration(100L).setInterpolator(Motion.OUT)
        }
    }

    /** The rows of the tab in use. */
    private fun draw() {
        drawing = true
        for (i in tabs.indices) (items.getChildAt(i) as ImageView).let {
            it.isSelected = tabs[i] == tab
            it.isFocusedByDefault = it.isSelected // where a controller goes on after a touch
            it.setImageDrawable(Icons.get(act, ICONS.getValue(tabs[i]), if (it.isSelected) Icons.Ink.ON_PRIMARY else Icons.Ink.QUIET))
        }
        title.text = tab
        scroll.scrollTo(0, 0)
        content.removeAllViews()
        numbers.clear()
        val made = Rows(act, tid, docked, host.way, ::changed)
        rows = made
        when {
            tab == SettingsTable.TAB_SESSION -> session()
            tab == SettingsTable.TAB_CHEATS -> cheats(made)
            else -> for ((group, list) in shown(tab).groupBy { it.group }) {
                val card = card(group)
                for (row in list) add(card, made, row)
                if (tab == SettingsTable.TAB_PERFORMANCE) fastForward(card)
            }
        }
        restart.visibility = if (menus.waiting) View.VISIBLE else View.GONE
        drawing = false
    }

    private fun card(title: String): LinearLayout {
        Ui.add(content, Ui.section(act, title), if (content.childCount == 0) 4 else 14)
        return Ui.listCard(act).also { Ui.add(content, it, 6) }
    }

    private fun add(card: LinearLayout, made: Rows, row: Row) {
        val view = made.view(row)
        if (docked && row.docked) view.title.text = "${row.name}, docked"
        card.addView(view.view, Ui.fill())
    }

    private fun changed(row: Row) {
        menus.changed(row)
        if (row.id in REDRAWS) keepingPlace { draw() }
    }

    /** Draws rows anew and gives the focus back to the one that had it. */
    private fun keepingPlace(draw: () -> Unit) {
        val had = findFocus()
        val name = had?.tag
        val at = scroll.scrollY
        draw()
        scroll.post { scroll.scrollTo(0, at) }
        if (had != null) ((if (name != null) content.findViewWithTag<View>(name)?.takeIf { it.visibility == View.VISIBLE } else null) ?: first())?.requestFocus()
    }

    // ---- which rows ----

    private fun shown(tab: String): List<Row> = SettingsTable.tab(tab).filter { row ->
        store.usable(row, tid, host.way) && works(row) && (row.control !is Control.Opens || Seams.action(row.id)?.fits?.invoke(act, tid) == true)
    }

    /** Whether the row does something on these displays, held this way. */
    private fun works(row: Row): Boolean = when (row.id) {
        "layout", "popup_size", "popup_place" -> !host.twoDisplays() && !upright
        "portrait_layout" -> !host.twoDisplays() && upright
        "pip_size", "pip_place" -> !host.twoDisplays()
        "bottom_dim" -> host.twoDisplays()
        "gyro_sensitivity", "invert_motion", "centre_motion" -> usesGyroscope()
        else -> true
    }

    private fun usesGyroscope(): Boolean = when (store.number("motion", tid)) {
        InputSettings.MOTION_GYROSCOPE -> true
        InputSettings.MOTION_OFF -> false
        else -> host.way == Way.EMULATION || host.stats()?.optJSONArray("active_switches")?.objects().orEmpty()
            .any { it.optString("key") == "CALAMANSI_DEVICE_MOTION" && it.optString("value") != "0" }
    }

    // ---- Session ----

    private fun session() {
        val card = card("This session")
        card.isFocusable = true // one stop for a controller and for TalkBack
        for (name in listOf(SPEED, RATE, TIME, BATTERY, HEAT, WAY, PICTURE)) {
            val row = Ui.row(act)
            row.setPadding(Ui.dp(act, 12f), Ui.dp(act, 9f), Ui.dp(act, 12f), Ui.dp(act, 9f))
            row.addView(Ui.text(act, name, 14f, R.color.pn_text_2, 500))
            val value = Ui.text(act, "", 14f, R.color.pn_text, 600).apply { gravity = Gravity.END }
            row.addView(value, Ui.weight().apply { marginStart = Ui.dp(act, 12f) })
            card.addView(row, Ui.fill())
            numbers[name] = value
        }
        showNumbers()
        val rooms = SettingsTable["rooms"]
        if (!store.usable(rooms, tid, host.way)) return
        val open: () -> Unit = Seams.action("rooms")?.takeIf { it.fits(act, tid) }?.let { { it.run(act, tid) {} } }
            ?: { WirelessDialog(act, emptyList(), onStart = null).show() }
        setting(card("Local play"), rooms.icon, rooms.name) { open() }.value(rooms.help).chevron(act)
    }

    private fun showNumbers() {
        if (numbers.isEmpty()) return
        val stats = host.stats()
        val perf = stats?.optJSONObject("perf")
        fun put(name: String, value: String?) = numbers[name]?.let { view ->
            view.text = value
            (view.parent as View).visibility = if (value.isNullOrEmpty()) View.GONE else View.VISIBLE
        }
        fun say(format: String, vararg values: Double) = String.format(Locale.getDefault(), format, *values.toTypedArray())
        val rate = stats?.optDouble("fps", 0.0)
        val drawn = perf?.optDouble("shown_fps", 0.0) ?: 0.0
        put(SPEED, if (stats == null) "The game is starting" else say("%.0f %%", stats.optDouble("speed_pct", 0.0)))
        put(RATE, rate?.let { if (drawn > it + 2) say("%.0f, shown at %.0f", it, drawn) else say("%.0f", it) })
        put(TIME, stats?.let { say("%.1f ms", it.optDouble("frame_ms", 0.0)) + (perf?.let { p -> say(", longest %.1f ms", p.optDouble("worst_ms", 0.0)) } ?: "") })
        put(BATTERY, host.device.battery)
        put(HEAT, host.device.temperatures)
        put(WAY, if (host.way == Way.NATIVE) "Natively" else "In emulation")
        put(PICTURE, if (docked) "Docked" else "Handheld")
    }

    /** A press here does what the shortcut does. */
    private fun fastForward(card: LinearLayout) {
        fun says(level: Int) = if (level > 1) "${level}x" else "Off"
        lateinit var row: Ui.Setting
        row = setting(card, "fast_forward", "Fast forward") {
            host.stepFastForward()
            row.value(says(host.fastForward()))
        }
        row.value(says(host.fastForward())).note("Each press changes the speed. Shortcuts can give it a button.")
    }

    private fun setting(card: LinearLayout, icon: String, name: String, run: (() -> Unit)?): Ui.Setting {
        val row = Ui.Setting(act, "", name, run?.let { View.OnClickListener { _ -> it() } })
        Icons.tile(row.tile, icon)
        row.view.tag = name
        card.addView(row.view, Ui.fill())
        return row
    }

    // ---- Cheats ----

    /** The game's own extras and its cheats, which it takes from its next frame on. */
    private fun cheats(made: Rows) {
        // a game that is starting holds the native side until it is up, and this would wait for it
        if (host.stats() == null) return say("The game is still starting. Open this again once it runs.")
        try {
            val all = if (host.way == Way.NATIVE) Enhancement.list(OptionsBridge.nativeLiveEnhancements(null)) else emptyList()
            val later = listOf("native60", "start_skip").map(SettingsTable::get).filter { store.usable(it, tid, host.way) }
            if (all.isNotEmpty() || later.isNotEmpty()) {
                val card = card("Enhancements")
                for (one in all.filter { !it.rate }) {
                    setting(card, "star", one.label, null).value(one.summary).toggle(act, one.on) { _, on ->
                        attempt { choose(Enhancement.choose(Enhancement.list(OptionsBridge.nativeLiveEnhancements(null)), one.name, on)) }
                    }
                }
                val rates = all.filter { it.rate }
                if (rates.isNotEmpty()) {
                    val now = rates.indexOfFirst { it.on } + 1
                    setting(card, "frame", "Frame rate") {
                        Sheet(act).setTitle("Frame rate")
                            .setSingleChoiceItems((listOf("The game's own") + rates.map { it.label }).toTypedArray(), now) { dialog, which ->
                                dialog.dismiss()
                                attempt { choose(if (which == 0) Enhancement.chooseOwnRate(all) else Enhancement.choose(all, rates[which - 1].name, true)) }
                                keepingPlace { draw() }
                            }
                            .setNegativeButton("Cancel", null).show()
                    }.value(rates.getOrNull(now - 1)?.label ?: "The game's own").note(rates.getOrNull(now - 1)?.summary).chevron(act)
                }
                for (row in later) add(card, made, row)
            }
            val cheats = ask(JSONObject().put("do", "list")).getJSONArray("cheats").objects()
            if (cheats.isEmpty()) return say("No cheats yet. Add them on the game's page.")
            val card = card("Cheats")
            for (cheat in cheats) {
                val name = cheat.getString("name")
                val row = setting(card, "terminal", name, null)
                if (!cheat.isNull("unsupported")) {
                    row.value("Can't run here: ${cheat.getString("unsupported")}").view.isFocusable = true // to scroll to it
                    continue
                }
                row.value(cheat.getString("notes")).toggle(act, cheat.getBoolean("on")) { _, on ->
                    attempt { ask(JSONObject().put("do", "set").put("name", name).put("on", on)) }
                }
            }
        } catch (e: IOException) {
            say(e.message ?: e.toString())
        }
    }

    private fun say(text: String) {
        Ui.add(content, Ui.small(act, text), 12)
    }

    private fun ask(request: JSONObject) = nativeAnswer(OptionsBridge.nativeCheats(host.saveRoot, GameKey.programId(tid), request.toString()))

    private fun choose(names: String) {
        nativeAnswer(OptionsBridge.nativeLiveEnhancements(names))
        appPrefs(act).edit().putString(PlayerOptions.enhancementsKey(tid), names).apply()
    }

    /** What could not be done is said, and the switches show what is so. */
    private fun attempt(run: () -> Unit) = try {
        run()
    } catch (e: IOException) {
        Toasts.makeText(act, e.message ?: e.toString(), 1).show()
        post { keepingPlace { draw() } }
        Unit
    }


    /** Sends the focus where [next] says; null is Android's own search. */
    private class Column(context: Context, private val next: (from: View, direction: Int) -> View?) : FrameLayout(context) {
        override fun focusSearch(focused: View?, direction: Int): View? =
            focused?.let { next(it, direction) } ?: super.focusSearch(focused, direction)
    }

    private companion object {
        const val RAIL_DP = 60f
        const val SPEED = "Speed"
        const val RATE = "Frame rate"
        const val TIME = "Frame time"
        const val BATTERY = "Battery"
        const val HEAT = "Temperature"
        const val WAY = "How it runs"
        const val PICTURE = "Picture settings"

        /** Rows after which others come or go, or have another value. */
        val REDRAWS = setOf("motion", "controls_own", "dock_mode", "button_layout", "swap_faces", "reset_controls")
        val ICONS = mapOf(
            SettingsTable.TAB_SESSION to "clock",
            SettingsTable.TAB_PERFORMANCE to "gauge",
            SettingsTable.TAB_PICTURE to "picture",
            SettingsTable.TAB_SCREENS to "layers",
            SettingsTable.TAB_SOUND to "sound",
            SettingsTable.TAB_CHEATS to "terminal",
            SettingsTable.TAB_CONTROLS to "controller",
            SettingsTable.TAB_EMULATION to "console",
        )
    }
}
