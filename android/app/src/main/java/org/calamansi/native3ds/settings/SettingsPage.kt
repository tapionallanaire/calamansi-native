// The shapes and the look follow Peanuts Native (GPL-3.0-or-later), app/src/main/java/dev/peanuts/ui/SettingsPage.java at 1cce6793b. See THIRD_PARTY_LICENSES.txt
package org.calamansi.native3ds.settings

import android.app.Activity
import android.graphics.Rect
import android.graphics.drawable.GradientDrawable
import android.text.TextUtils
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.Space
import org.calamansi.native3ds.AppUpdater
import org.calamansi.native3ds.BuildConfig
import org.calamansi.native3ds.LauncherBottomPresentation
import org.calamansi.native3ds.R
import org.calamansi.native3ds.ui.Icons
import org.calamansi.native3ds.ui.Motion
import org.calamansi.native3ds.ui.PadFocus
import org.calamansi.native3ds.ui.Rows
import org.calamansi.native3ds.ui.RunningGame
import org.calamansi.native3ds.ui.Seams
import org.calamansi.native3ds.ui.ThemeParts
import org.calamansi.native3ds.ui.Themes
import org.calamansi.native3ds.ui.Ui

/** What Settings says about one of its sections. */
class SettingsSection(
    val name: String,
    val icon: String,
    /** What is in it, in one line. */
    val line: String,
    /** The rows whose values stand for it on its card, the most telling first. */
    val glance: List<String> = emptyList(),
) {
    companion object {
        const val ABOUT = "About"

        val ALL = listOf(
            SettingsSection(SettingsTable.LIBRARY, "library", "Where your games are and the space they take."),
            SettingsSection(SettingsTable.CONSOLE, "handheld", "Who this console belongs to, its language and its files.", listOf("name", "language", "country")),
            SettingsSection(SettingsTable.GRAPHICS, "resolution", "How sharp and how smooth games look.", listOf("scale", "aa", "driver")),
            SettingsSection(SettingsTable.SOUND, "sound", "Volume, microphone and camera.", listOf("audio_volume", "microphone")),
            SettingsSection(SettingsTable.CONTROLS, "controller", "Buttons, sticks, motion and touch.", listOf("button_layout", "motion")),
            SettingsSection(SettingsTable.SCREENS, "screens_android", "Where the two screens go, a TV and 3D.", listOf("layout", "swap")),
            SettingsSection(SettingsTable.EMULATION, "layers", "For games that are not ready for native play.", listOf("route")),
            SettingsSection(SettingsTable.SAVES, "folder_saves", "Your saves on all your devices.", listOf("save_sync")),
            SettingsSection(SettingsTable.APP_SECTION, "settings", "How the app looks, updates and your settings as a file.", listOf("theme", "update_check_at_start")),
            SettingsSection(SettingsTable.HELP, "question", "Answers, logs and facts for finding a fault."),
            SettingsSection(ABOUT, "info", "The version, and whose work is in this app."),
        )

        operator fun get(name: String): SettingsSection? = ALL.firstOrNull { it.name == name }
    }
}

/** How Settings is laid out in a window. */
enum class SettingsShape {
    /** The sections in a list at the left, the rows of one at the right. */
    WIDE,

    /** A phone held upright: the sections as cards two by two, each a page. */
    UPRIGHT,

    /** The sections as tiles, each a page. */
    TABLET;

    companion object {
        fun of(widthDp: Int, smallestDp: Int) = when {
            widthDp < 600 -> UPRIGHT
            smallestDp >= 600 -> TABLET
            else -> WIDE
        }
    }
}

/** Settings: its sections and the rows of each, from [SettingsTable]. */
class SettingsPage(
    act: Activity,
    section: String?,
    private var row: String?,
    /** Opened at a section from elsewhere: Back leaves instead of going to the cards. */
    private val direct: Boolean = SettingsSection[section.orEmpty()] != null,
) : Page(act) {
    companion object {
        private const val SIDE_DP = 196
        private const val NOTE = "For every game. A game's own settings come first."

        /** The section that was open last, while the app runs. */
        private var last = SettingsTable.LIBRARY
    }

    private val shape get() = act.resources.configuration.run { SettingsShape.of(screenWidthDp, smallestScreenWidthDp) }

    /** The open section, null while the cards or tiles show. */
    private var open: String? = section?.takeIf { SettingsSection[it] != null }

    /** A phone was turned on its side at its cards, and no section was chosen since: upright it has them again. */
    private var fromCards = false
    private var docked = false
    private var rows: Rows? = null
    private var changed = false
    private lateinit var pane: LinearLayout
    private lateinit var side: LinearLayout
    private var lastInPane: View? = null

    override val reopen: (Activity) -> Unit = { SettingsPage(it, open.takeUnless { fromCards }, null, direct).show() }

    /** The sections with something to set on this device, and About. */
    private fun sections(): List<SettingsSection> {
        val probe = probe()
        return SettingsSection.ALL.filter { s -> s.name == SettingsSection.ABOUT || SettingsTable.section(s.name).values.any { rows -> rows.any(probe::has) } }
    }

    /** Asks which rows there are, without drawing any. */
    private fun probe() = Rows(act, null, docked, null)

    // ---- the three shapes ----

    override fun build(into: FrameLayout) {
        LauncherBottomPresentation.browsing(true)
        rows?.closed()
        lastInPane = null
        if (shape != SettingsShape.WIDE && fromCards) open = null
        fromCards = shape == SettingsShape.WIDE && (fromCards || open == null)
        when (shape) {
            SettingsShape.WIDE -> wide(into)
            else -> open.let { if (it == null) hub(into, tiles = shape == SettingsShape.TABLET) else alone(into, it) }
        }
    }

    private fun wide(into: FrameLayout) {
        val name = open ?: last.takeIf { l -> sections().any { it.name == l } } ?: sections().first().name
        open = name
        val width = act.resources.configuration.screenWidthDp
        val gap = Ui.dp(act, 18f)
        val gutter = Ui.dp(act, maxOf(20, (width - WIDTH_DP) / 2).toFloat())
        val columns = LinearLayout(act).apply { setPadding(gutter, Ui.dp(act, 8f), gutter, 0) }
        val left = LinearLayout(act).apply { orientation = LinearLayout.VERTICAL }
        left.addView(Ui.header(act, Ui.back(act) { back() }, "Settings", null), Ui.fill())
        side = Ui.listCard(act)
        left.addView(scroller(FromSide().apply { addView(side) }, 0, 6, 0, 16), LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
        columns.addView(left, LinearLayout.LayoutParams(Ui.dp(act, SIDE_DP.toFloat()), MATCH_PARENT))
        pane = FromPane()
        columns.addView(
            scroller(pane, gap, 4, 0, 24),
            LinearLayout.LayoutParams(0, MATCH_PARENT, 1f),
        )
        into.addView(columns, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        val aimed = row != null
        choose(name)
        if (!aimed) side.post { entry(name)?.requestFocus() }
    }

    private fun entry(name: String?): View? = side.findViewWithTag(name)

    /** Wide: another section at the right, with its entry lit. */
    private fun choose(name: String) {
        open = name
        last = name
        val had = side.hasFocus()
        side.removeAllViews()
        for (section in sections()) {
            val now = section.name == name
            val entry = Ui.navItem(act, "", section.name, now) { fromCards = false; choose(section.name) }.apply {
                text = section.name // without the emoji's room
                tag = section.name
                textSize = 14f
                minHeight = Ui.dp(act, 36f)
                setPadding(Ui.dp(act, 10f), 0, Ui.dp(act, 10f), 0)
                compoundDrawablePadding = Ui.dp(act, 10f)
                if (now) {
                    background = ThemeParts.pressable(act, ThemeParts.Part.ROW, Ui.col(act, R.color.pn_primary), Ui.dp(act, 16f).toFloat(), 0, 0) // round as the frame of a pad's focus
                    setTextColor(Ui.col(act, R.color.pn_on_primary))
                }
                contentDescription = if (now) "${section.name}, open" else section.name
                isFocusedByDefault = now // where a pad starts after a touch
            }
            Icons.get(act, section.icon, if (now) Icons.Ink.ON_PRIMARY else Icons.Ink.QUIET)?.let {
                it.setBounds(0, 0, Ui.dp(act, 20f), Ui.dp(act, 20f))
                entry.setCompoundDrawablesRelative(it, null, null, null)
            }
            side.addView(entry, Ui.fill())
        }
        if (had) entry(name)?.requestFocus()
        side.post { entry(name)?.let { it.requestRectangleOnScreen(Rect(0, 0, it.width, it.height)) } } // a touched one can be half under the edge
        rows?.closed()
        lastInPane = null
        pane.removeAllViews()
        (pane.parent as? ScrollView)?.scrollTo(0, 0)
        val section = SettingsSection[name]!!
        val head = Ui.row(act).apply { minimumHeight = Ui.dp(act, 48f) }
        head.addView(Ui.heading(act, name).apply { isAccessibilityHeading = true }, Ui.weight())
        head.addView(searchButton())
        pane.addView(head, Ui.fill())
        fill(pane, section)
        Motion.enterPage(pane, 1)
    }

    /** The sections as cards two by two, or as tiles. */
    private fun hub(into: FrameLayout, tiles: Boolean) {
        val column = column(into)
        column.addView(Ui.header(act, Ui.back(act) { back() }, "Settings", searchButton()))
        val all = sections().filter { it.name != SettingsSection.ABOUT }
        if (!tiles) {
            val card = Ui.card(act)
            val top = Ui.row(act)
            top.addView(Themes.badge(act, 52))
            val words = LinearLayout(act).apply { orientation = LinearLayout.VERTICAL; setPadding(Ui.dp(act, 14f), 0, 0, 0) }
            words.addView(Ui.heading(act, BuildConfig.APP_NAME))
            words.addView(Ui.small(act, "Version ${BuildConfig.VERSION_NAME}"))
            top.addView(words, Ui.weight())
            top.addView(ImageView(act).apply { setImageDrawable(Ui.icon(act, R.drawable.ic_chevron, R.color.pn_text_2)); importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO }, LinearLayout.LayoutParams(Ui.dp(act, 20f), Ui.dp(act, 20f)))
            card.addView(top)
            Ui.focusCard(act, card) { enter(SettingsSection.ABOUT) }
            card.contentDescription = "About ${BuildConfig.APP_NAME}, version ${BuildConfig.VERSION_NAME}"
            Ui.add(column, card, 10)
        }
        val across = if (tiles) (act.resources.configuration.screenWidthDp / 220).coerceIn(3, 5) else 2
        val probe = probe()
        for (group in (if (tiles) all + SettingsSection[SettingsSection.ABOUT]!! else all).chunked(across)) {
            val line = LinearLayout(act)
            for ((i, section) in group.withIndex()) line.addView(
                hubCard(section, tiles, probe),
                LinearLayout.LayoutParams(0, MATCH_PARENT, 1f).apply { if (i > 0) marginStart = Ui.dp(act, 10f) },
            )
            repeat(across - group.size) { line.addView(Space(act), LinearLayout.LayoutParams(0, MATCH_PARENT, 1f).apply { marginStart = Ui.dp(act, 10f) }) }
            Ui.add(column, line, 10)
        }
        column.post { (column.findViewWithTag<View>(last) ?: PadFocus.focusables(column).firstOrNull())?.requestFocus() }
    }

    private fun hubCard(section: SettingsSection, tile: Boolean, probe: Rows): View {
        val card = Ui.card(act)
        card.minimumHeight = Ui.dp(act, if (tile) 148f else 108f)
        val edge = Ui.dp(act, 14f)
        card.setPadding(edge, edge, edge, edge)
        card.tag = section.name
        val icon = ImageView(act).apply { setImageDrawable(Icons.get(act, section.icon, Icons.Ink.NORMAL)); importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO }
        val size = Ui.dp(act, 30f)
        val name = Ui.text(act, section.name, if (tile) 17f else 16f, R.color.pn_text, 700)
        if (tile) {
            card.addView(icon, LinearLayout.LayoutParams(size, size))
            Ui.add(card, name, 10)
        } else {
            val top = Ui.row(act)
            val face = FrameLayout(act).apply { background = ThemeParts.surface(act, ThemeParts.Part.TILE, Ui.col(act, R.color.pn_tint), Ui.dp(act, 11f).toFloat(), 0, 0) }
            face.addView(icon, FrameLayout.LayoutParams(Ui.dp(act, 22f), Ui.dp(act, 22f), Gravity.CENTER))
            top.addView(face, LinearLayout.LayoutParams(Ui.dp(act, 34f), Ui.dp(act, 34f)))
            top.addView(name.apply { setPadding(Ui.dp(act, 10f), 0, 0, 0) }, Ui.weight())
            card.addView(top)
        }
        val says = if (tile) emptyList() else glance(section, probe)
        for (line in says.ifEmpty { listOf(section.line) }) Ui.add(card, Ui.small(act, line).apply { maxLines = if (says.isEmpty()) 4 else 1; ellipsize = TextUtils.TruncateAt.END }, 4)
        card.contentDescription = (listOf(section.name) + says.ifEmpty { listOf(section.line) }).joinToString(". ")
        Ui.focusCard(act, card) { enter(section.name) }
        return card
    }

    /** What is set in a section, in two lines: "Language: English". */
    private fun glance(section: SettingsSection, probe: Rows): List<String> = section.glance.mapNotNull(SettingsTable::find).filter(probe::has).mapNotNull { row ->
        val value = if (row.control is Control.Opens) Seams.action(row.id)?.says?.invoke(act, null) else row.say(SettingsStore.of(act).value(row))
        value?.let { "${row.name}: $it" }
    }.take(2)

    private fun enter(name: String) {
        open = name
        last = name
        draw(keep = false)
    }

    /** One section as a page of its own. */
    private fun alone(into: FrameLayout, name: String) {
        val section = SettingsSection[name]!!
        val column = column(into)
        pane = column
        column.addView(Ui.header(act, Ui.back(act) { back() }, name, searchButton()))
        val aimed = row != null
        fill(column, section)
        if (!aimed) column.post { PadFocus.focusables(column).drop(2).firstOrNull()?.requestFocus() }
    }

    override fun back() {
        if (shape == SettingsShape.WIDE || open == null || direct) return super.back()
        open = null
        draw(keep = false)
    }

    /** L1 and R1 step through the sections. */
    override fun key(code: Int): Boolean {
        val step = PadFocus.tabStep(code)
        if (step == 0 || open == null) return false
        val all = sections()
        val next = all[(all.indexOfFirst { it.name == open } + step).mod(all.size)].name
        fromCards = false
        if (shape == SettingsShape.WIDE) {
            choose(next)
            entry(next)?.requestFocus()
        } else {
            enter(next)
        }
        return true
    }

    // ---- a section's rows ----

    private fun fill(column: LinearLayout, section: SettingsSection) {
        val groups = SettingsTable.section(section.name)
        column.addView(Ui.small(act, when {
            section.name == SettingsTable.EMULATION -> "For games that are not ready for native play. Resolution, layout, sound and controls are shared and are set in their own sections."
            groups.values.any { list -> list.any { it.scope == Scope.BOTH } } -> NOTE
            else -> section.line
        }), Ui.fill())
        if (section.name == SettingsSection.ABOUT) return AboutPage.fill(act, column)
        val rows = Rows(act, null, docked, null, ::changedRow)
        this.rows = rows
        // the switch between the two sets stands over the first rows that have both
        val twoSets = if (Seams.ready("dock_mode")) groups.entries.firstOrNull { (_, list) -> list.any { it.docked && rows.has(it) } }?.key else null
        for ((group, list) in groups) when {
            group == SettingsTable.ADVANCED -> if (list.any(rows::has)) column.card(group, listOf(line(act, "developer", group, "Leave these alone unless a game needs them.") { advanced(null) }))
            group == twoSets -> {
                Ui.add(column, Ui.section(act, group), 14)
                Ui.add(column, Ui.Segmented(act, arrayOf("Handheld", "Docked"), if (docked) 1 else 0) { docked = it == 1; draw() }, 6)
                rows.addGroup(column, null, list)
            }
            else -> {
                rows.addGroup(column, group, list)
                if (group == "Updates") (column.getChildAt(column.childCount - 1) as LinearLayout)
                    .addView(line(act, "search", "Look for an update now", "Version ${BuildConfig.VERSION_NAME} is installed.") { AppUpdater.check(act) }.view, Ui.fill())
            }
        }
        row?.let { id -> column.post { point(column, id) } }
        row = null
    }

    /** Goes to a row that was looked for: with the focus on it, or for a finger with a light that fades. */
    private fun point(column: View, id: String) {
        val view = column.findViewWithTag<View>(id) ?: return
        val room = Ui.dp(act, 48f)
        view.requestRectangleOnScreen(android.graphics.Rect(0, -room, view.width, view.height + room), true)
        if (view.requestFocus()) return
        val light = GradientDrawable().apply { cornerRadius = Ui.dp(act, 12f).toFloat(); setColor((Ui.col(act, R.color.pn_primary) and 0xFFFFFF) or 0x40000000) }
        view.foreground = light
        view.postDelayed({ if (view.foreground === light) view.foreground = null }, 1200)
        explain(SettingsTable[id])
    }

    /** For a finger, which moves no focus: the bottom screen explains the row it was on. */
    private fun explain(row: Row) = Seams.settings.explain(act, row, null, docked) {
        changed = true
        (act as? RunningGame)?.settingChanged(row)
        rows?.refresh()
    }

    private fun changedRow(row: Row) {
        changed = true
        if (pane.isInTouchMode) explain(row)
    }

    private fun advanced(row: String?) {
        var drawn: Rows? = null
        ColumnPage(act, SettingsTable.ADVANCED, "Leave these alone unless a game needs them.", { drawn?.closed(); rows?.refresh() }) { column ->
            drawn = Rows(act, null, docked, null) { changed = true }.also { it.addGroup(column, null, SettingsTable.section(SettingsTable.EMULATION)[SettingsTable.ADVANCED].orEmpty()) }
            if (row != null) column.post { point(column, row) }
        }.show()
    }

    // ---- search ----

    private fun searchButton() = Ui.iconButton(act, R.drawable.ic_search, "Search settings", Ui.Kind.TONAL) { SettingsSearch.open(act, entries()) }

    /** All that can be found: the rows there are, the sections, and what a section has besides rows. */
    private fun entries(): List<SettingsSearch.Entry> {
        val probe = probe()
        val store = SettingsStore.of(act)
        val out = ArrayList<SettingsSearch.Entry>()
        for (section in sections()) {
            out += SettingsSearch.Entry(section.name, section.icon, "Settings", section.line) { go(section.name, null) }
            for ((group, list) in SettingsTable.section(section.name)) for (row in list.filter(probe::has)) {
                val value = if (row.control is Control.Opens) Seams.action(row.id)?.says?.invoke(act, null).orEmpty() else row.say(store.value(row, null, docked))
                val choices = row.options(null).joinToString(" ") { it.name }
                out += SettingsSearch.Entry(row.name, row.icon, if (group == section.name) group else "${section.name}, $group", "${row.help} $value $choices") {
                    if (group == SettingsTable.ADVANCED) { go(section.name, null); advanced(row.id) } else go(section.name, row.id)
                }
            }
        }
        out += SettingsSearch.Entry("Look for an update now", "update", "${SettingsTable.APP_SECTION}, Updates", "new version check") { AppUpdater.check(act) }
        out += SettingsSearch.Entry("Credits", "users", SettingsSection.ABOUT, "authors thanks licence Azahar Citra") { AboutPage.credits(act) }
        out += SettingsSearch.Entry("Licences", "copies", SettingsSection.ABOUT, "open source license GPL") { AboutPage.licences(act) }
        return out
    }

    private fun go(section: String, row: String?) {
        this.row = row
        open = section
        fromCards = false
        last = section
        if (shape == SettingsShape.WIDE && row == null) { choose(section); entry(section)?.requestFocus() } else draw(keep = false)
    }

    override fun closed() {
        rows?.closed()
        LauncherBottomPresentation.browsing(false)
        // the list of games says some of it too: which driver, how saves are doing
        if (changed && !act.isDestroyed) Seams.home.rescan(act)
    }

    // ---- where the focus goes in the wide shape ----

    /** The list of sections: up and down stay in it, right goes to the row that had the focus last. */
    private inner class FromSide : LinearLayout(act) {
        init { orientation = VERTICAL }

        override fun focusSearch(focused: View?, direction: Int): View? = when (direction) {
            View.FOCUS_RIGHT -> lastInPane?.takeIf { it.isAttachedToWindow && it.isShown } ?: PadFocus.focusables(pane).let { all -> all.getOrNull(1) ?: all.firstOrNull() } ?: focused
            View.FOCUS_DOWN -> super.focusSearch(focused, direction)?.takeIf { inside(this, it) } ?: focused
            else -> super.focusSearch(focused, direction)
        }
    }

    /** The rows: left goes to the open section's entry, down stays among them. */
    private inner class FromPane : LinearLayout(act) {
        init { orientation = VERTICAL }

        override fun requestChildFocus(child: View?, focused: View?) {
            super.requestChildFocus(child, focused)
            lastInPane = focused
        }

        override fun focusSearch(focused: View?, direction: Int): View? {
            val next = super.focusSearch(focused, direction)
            return when {
                next != null && inside(this, next) -> next
                direction == View.FOCUS_LEFT -> entry(open)
                direction == View.FOCUS_UP || direction == View.FOCUS_DOWN || direction == View.FOCUS_RIGHT -> focused
                else -> next
            }
        }
    }

    private fun inside(group: View, view: View): Boolean = generateSequence(view.parent) { it.parent }.any { it === group }
}
