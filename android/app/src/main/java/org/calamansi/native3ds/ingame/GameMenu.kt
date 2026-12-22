// The menu's rows and measures are those of Peanuts Native (GPL-3.0-or-later), app/src/main/java/dev/peanuts/ingame/GameMenu.java at 1cce6793b, written anew. See THIRD_PARTY_LICENSES.txt
package org.calamansi.native3ds.ingame

import android.annotation.SuppressLint
import android.app.Activity
import android.graphics.BitmapFactory
import android.text.TextUtils
import android.view.View
import android.view.ViewGroup
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ScrollView
import org.calamansi.native3ds.LogExport
import org.calamansi.native3ds.R
import org.calamansi.native3ds.content.GameKey
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.SettingsTable
import org.calamansi.native3ds.ui.Icons
import org.calamansi.native3ds.ui.Seams
import org.calamansi.native3ds.ui.Ui
import org.calamansi.native3ds.ui.UiPrefs
import java.io.File

/** From the left: the game with the time of this session, what can be done with it, and Stop, which asks in place. */
@SuppressLint("ViewConstructor")
class GameMenu(act: Activity, private val host: GameHost, private val menus: Menus) : Drawer(act, menus, "Game menu", fromLeft = true) {
    private val time = Ui.small(act, "")
    private val list = LinearLayout(act).apply { orientation = LinearLayout.VERTICAL }
    private val scroll = ScrollView(act).apply {
        isFocusable = false
        isVerticalScrollBarEnabled = false
        isVerticalFadingEdgeEnabled = true
        setFadingEdgeLength(Ui.dp(act, 24f))
        addView(list)
    }
    private val foot = FrameLayout(act)
    private var asking = false
    private var pause: Ui.Setting? = null
    private var record: Ui.Setting? = null

    init {
        val pad = Ui.dp(act, 10f)
        val inside = LinearLayout(act).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(pad, pad, pad, pad)
        }
        inside.addView(header())
        Ui.add(inside, scroll, 8, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))
        inside.addView(Ui.divider(act))
        Ui.add(inside, foot, 6)
        sheet.addView(inside, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
    }

    override fun widthOn(width: Int) = minOf(Ui.dp(act, 300f), maxOf(width * 48 / 100, Ui.dp(act, 260f)))

    override fun first(): View? = if (asking) foot.findViewWithTag(KEEP) else list.getChildAt(0)

    private fun header(): View {
        val row = Ui.row(act)
        val cover = Ui.tile(act, host.titleName, 52)
        val icon = File(UiPrefs.iconsDir(act), "${GameKey.programId(host.titleId())}.png")
        BitmapFactory.decodeFile(icon.path)?.let { Ui.tileIcon(cover, it) }
        row.addView(cover)
        val words = LinearLayout(act).apply { orientation = LinearLayout.VERTICAL }
        words.addView(Ui.text(act, host.titleName, 16f, R.color.pn_text, 700).apply { maxLines = 2; ellipsize = TextUtils.TruncateAt.END })
        Ui.add(words, time, 3)
        row.addView(words, Ui.weight().apply { marginStart = Ui.dp(act, 12f) })
        return row
    }

    override fun build() {
        list.removeAllViews()
        row("play", "Back to the game") { menus.close() }
        // the rows of the table's own group, in its order, for the way the game runs
        val store = SettingsStore.of(act)
        for (row in SettingsTable.rows) {
            if (row.section != SettingsTable.IN_GAME || row.id == "stop" || !store.usable(row, host.titleId(), host.way)) continue
            when (row.id) {
                "pause" -> pause = row(row.icon, row.name) { host.togglePause() }
                "quick_state" -> {
                    row("save_down", "Quick save") { menus.close(); host.quickSave() }
                    row("save_up", "Quick load") { menus.close(); host.quickLoad() }
                }
                "restart" -> {
                    row("settings", "Quick menu", opens = true) { menus.openQuickMenu(fromGameMenu = true) }
                    row("buttons", "Button mapping", opens = true) { ButtonMap(act, host.titleId()).buttons() }
                    row("log", "Save log") { LogExport.saveInBackground(act, host.stats()) }
                    row(row.icon, row.name) { host.restartGame() }
                }
                else -> {
                    val action = Seams.action(row.id)?.takeIf { it.fits(act, host.titleId()) } ?: continue
                    val made = row(row.icon, row.name, opens = true) { action.run(act, host.titleId()) { refresh() } }
                    if (row.id == "record") record = made
                }
            }
        }
        showStop()
        refresh()
        scroll.scrollTo(0, 0)
    }

    override fun refresh() {
        val played = PlayTime.say(host.sessionTime())
        time.text = if (host.sessionTime() < 60_000) played else "Playing for $played"
        pause?.let {
            it.title.text = if (host.paused()) "Resume" else "Pause"
            it.value(if (host.paused()) "Paused" else null)
            Icons.tile(it.tile, if (host.paused()) "play" else "pause")
        }
        record?.value(host.recordingState())
    }

    private fun row(icon: String, title: String, opens: Boolean = false, into: ViewGroup = list, run: () -> Unit): Ui.Setting {
        val row = Ui.Setting(act, "", title) { run() }
        row.view.setPadding(Ui.dp(act, 8f), Ui.dp(act, 3f), Ui.dp(act, 8f), Ui.dp(act, 3f))
        row.view.minimumHeight = Ui.dp(act, 46f)
        row.tile.layoutParams = row.tile.layoutParams.apply { width = Ui.dp(act, 30f); height = width }
        Icons.tile(row.tile, icon)
        if (opens) row.chevron(act)
        into.addView(row.view, Ui.fill())
        return row
    }

    // ---- Stop asks once, where it stands, with the safe answer first ----

    private fun showStop() {
        asking = false
        foot.removeAllViews()
        row("stop", "Stop game", into = foot) { askStop() }
    }

    private fun askStop() {
        val hadFocus = findFocus() != null
        asking = true
        foot.removeAllViews()
        val box = LinearLayout(act).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(Ui.dp(act, 8f), Ui.dp(act, 4f), Ui.dp(act, 8f), Ui.dp(act, 4f))
        }
        box.addView(Ui.text(act, "Stop the game?", 15f, R.color.pn_text, 700).apply { accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE })
        Ui.add(box, Ui.small(act, "Unsaved progress is lost."), 4)
        val keep = Ui.button(act, "Keep playing", Ui.Kind.TONAL) { keepPlaying() }.apply { tag = KEEP }
        val stop = Ui.button(act, "Stop", Ui.Kind.DANGER) { host.leaveGame() }
        Ui.add(box, Ui.pair(act, keep, stop), 8)
        foot.addView(box)
        if (hadFocus) keep.requestFocus()
    }

    /** Takes the question back. False when none was asked. */
    fun keepPlaying(): Boolean {
        if (!asking) return false
        val hadFocus = findFocus() != null
        showStop()
        if (hadFocus) foot.getChildAt(0).requestFocus()
        return true
    }

    private companion object {
        const val KEEP = "keep"
    }
}
