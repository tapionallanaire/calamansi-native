package org.calamansi.native3ds.ui

import android.app.Activity
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.LinearGradient
import android.graphics.Paint
import android.graphics.Shader
import android.graphics.drawable.Drawable
import android.os.Bundle
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.widget.FrameLayout
import android.widget.GridLayout
import android.widget.ImageView
import android.widget.LinearLayout
import org.calamansi.native3ds.R
import org.calamansi.native3ds.settings.SettingsTable

/**
 * Debug builds only: every interface part on one page, to look at a theme and to copy from when a screen is built. Extras: theme (a Themes key),
 * glass (true or false), page (settings, parts, icons, rows: every row of the settings table that shows in Settings, docked with docked=true, start, sheet, danger, note, themes: the Theme page, custom: its Custom page), scroll (dp)
 */
class GalleryActivity : Activity() {
    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        val theme = intent.getStringExtra("theme") ?: Themes.current(this)
        val glass = intent.getStringExtra("glass")?.let { it == "true" } ?: UiPrefs.glassPanels(this)
        if (theme != Themes.current(this) || glass != UiPrefs.glassPanels(this)) {   // as the Theme page does: this page again, in the new look
            UiPrefs.glassPanels(this, glass)
            Themes.choose(this, theme)
            startActivity(Intent(this, GalleryActivity::class.java).putExtras(intent))
            return finish()
        }
        val frame = FrameLayout(this)
        frame.setBackgroundColor(Ui.col(this, R.color.pn_bg))
        frame.addView(BackdropView(this), FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        setContentView(frame)
        PadFocus.watch(window)   // the focus frame for a pad and a keyboard
        val page = intent.getStringExtra("page") ?: "settings"
        if (page == "themes" || page == "custom") {
            startActivity(Intent(this, ThemePage::class.java).putExtra("mode", page))
            return finish()
        }
        if (page.startsWith("start")) {   // "start-mark": a game whose cover is not there yet
            frame.addView(StartView(this).apply { bind("Citrus Grove", if (page == "start") cover(0) else null); status("Building shaders, 64 of 120"); setAnimating(true) }, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
            return
        }
        val content = Ui.page(this, frame, if (page == "settings") 1000 else 900)
        when (page) { "parts" -> parts(content); "icons" -> icons(content); "rows" -> rows(content); else -> settings(content) }
        val scroll = intent.getStringExtra("scroll")?.toFloat() ?: 0f
        (content.parent as View).post { (content.parent as View).scrollTo(0, Ui.dp(this, scroll)) }
        when (page) {
            "sheet" -> frame.post { resolutionSheet() }
            "danger" -> frame.post { Ui.confirmDanger(this, "Delete the build?", "The game goes back to emulation until you build it again. Its saves stay.", "Delete") {} }
            "note" -> frame.post { Toasts.makeText(this, "Resolution set to 3x", 1).show() }
        }
    }

    private fun rows(content: LinearLayout) {
        val rows = Rows(this, tid = null, docked = intent.getStringExtra("docked") == "true", way = null)
        for (section in SettingsTable.SECTIONS) {
            content.addView(Ui.heading(this, section))
            for ((group, list) in SettingsTable.section(section)) rows.addGroup(content, group, list)
        }
        intent.getStringExtra("row")?.let { id -> rows.focus(id); if (intent.getStringExtra("edit") == "true") content.post { rows.edit(SettingsTable[id]) } }
    }

    private fun settings(content: LinearLayout) {
        content.addView(Ui.header(this, Ui.back(this) { finish() }, "Settings", "Citrus Grove", Themes.badge(this, 40)))
        val columns = LinearLayout(this)
        val rail = Ui.listCard(this)
        for ((i, s) in listOf("display" to "Display", "frame_gen" to "Frame generation", "sound" to "Sound", "controller" to "Controls", "tv" to "Dock mode", "picture" to "Theme").withIndex()) {
            val item = Ui.navItem(this, "", s.second, i == 0) {}
            Icons.get(this, s.first, if (i == 0) Icons.Ink.NORMAL else Icons.Ink.QUIET)?.let { item.setCompoundDrawablesRelativeWithIntrinsicBounds(it, null, null, null) }
            rail.addView(item, Ui.fill())
        }
        val pane = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        columns.addView(rail, LinearLayout.LayoutParams(Ui.dp(this, 210f), LinearLayout.LayoutParams.WRAP_CONTENT))
        columns.addView(pane, Ui.weight().apply { marginStart = Ui.dp(this@GalleryActivity, 14f) })
        Ui.add(content, columns, 14)

        pane.addView(Ui.section(this, "Picture"))
        val card = Ui.listCard(this)
        card.addView(setting("resolution", "Resolution").value("3x, 1200 × 720 on the top screen").tag(this, "Recommended", false).chevron(this).view)
        card.addView(setting("clarity", "Anti-aliasing").value("FXAA").tag(this, "Changed", true).chevron(this).view)
        card.addView(setting("frame_gen", "Frame generation").toggle(this, true, null).says("Draws a frame between each two", "Every frame comes from the game").badge("Experimental").view)
        card.addView(setting("upscale", "Upscaler").value("SGSR 2").status("Needs Vulkan 1.3").note("Used when the resolution is below the screen's").chevron(this).view)
        card.addView(setting("quality", "Sharpness").value("40 %").sub().chevron(this).view)
        card.addView(setting("scene", "Stereo 3D").toggle(this, false, null).view)
        Ui.add(pane, card, 6)

        pane.addView(Ui.section(this, "Dock mode"))
        val dock = Ui.card(this)
        dock.addView(Ui.heading(this, "When a TV is connected"))
        Ui.add(dock, Ui.Segmented(this, arrayOf("Both screens", "Top screen", "Ask"), 0) {}, 10)
        Ui.add(dock, Ui.small(this, "The handheld keeps the other screen."), 8)
        Ui.add(pane, dock, 6)
    }

    private fun parts(content: LinearLayout) {
        content.addView(Ui.header(this, Ui.back(this) { finish() }, "Interface parts", Themes.name(Themes.current(this)), Ui.more(this, "More") {}))
        Ui.add(content, Ui.tabs(this, arrayOf("All games", "Native", "Emulated", "Recent"), 1) {}, 8)
        val shelf = Ui.row(this)
        for ((i, n) in listOf("Citrus Grove", "Tidepool", "Night Kart", "Old Harbor").withIndex()) {
            val game = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; isFocusable = true; isClickable = true; Ui.dp(this@GalleryActivity, 7f).let { setPadding(it, it, it, it) } }   // room for the focus frame round the name
            game.addView(Ui.tile(this, n, 84).also { if (i != 2) Ui.tileIcon(it, cover(i)) })
            Ui.add(game, Ui.small(this, n), 6)
            shelf.addView(game, Ui.wrap().apply { marginEnd = Ui.dp(this@GalleryActivity, 2f) })
            if (i == 0) game.isFocusedByDefault = true   // where a pad starts
        }
        Ui.add(content, shelf, 14)

        val card = Ui.card(this)
        card.addView(Ui.title(this, "Citrus Grove"))
        Ui.add(card, Ui.body(this, "Runs natively. Built on this device in 14 minutes."), 4)
        val chips = Ui.row(this)
        for (c in listOf<View>(Ui.chip(this, "RPG"), Ui.statusChip(this, "Ready"), Ui.statusChip(this, "Update ready"), Ui.tag(this, "Recommended", false), Ui.tag(this, "Experimental", true),
            Ui.warnChip(this, "Known problems", "Known problems", "The map flickers in the harbour.")))
            chips.addView(c, Ui.wrap().apply { marginEnd = Ui.dp(this@GalleryActivity, 8f) })
        Ui.add(card, chips, 10)
        val actions = Ui.row(this)
        for (b in listOf<View>(Ui.action(this, R.drawable.ic_play, "Play", Ui.Kind.PRIMARY) {}, Ui.button(this, "Options", Ui.Kind.TONAL) {}, Ui.button(this, "Saves", Ui.Kind.SOFT) {}, Ui.button(this, "Delete", Ui.Kind.DANGER) {}, Ui.button(this, "Skip", Ui.Kind.QUIET) {}))
            actions.addView(b, Ui.wrap().apply { marginEnd = Ui.dp(this@GalleryActivity, 8f) })
        Ui.add(card, actions, 12)
        Ui.add(content, card, 14)

        val busy = Ui.card(this)
        busy.addView(Ui.status(this, "Building, 62 %", R.color.pn_accent))
        Ui.add(busy, Ui.progress(this).apply { max = 100; progress = 62 }, 8)
        Ui.add(busy, Ui.status(this, "The build failed", R.color.pn_danger), 10)
        Ui.add(busy, Ui.details(this, "ninja: 1 of 312 steps failed"), 6)
        val inner = Ui.inner(this, R.color.pn_warn_tint)
        inner.addView(Ui.body(this, "The battery is at 18 %. Plug the charger in before you build."))
        Ui.add(busy, inner, 10)
        val shot = intent.getStringExtra("slider")
        Ui.add(busy, Sheet.slider(this, "Volume", Array(11) { "${it * 10} %" }, shot?.toInt() ?: 7, "Quiet", "Loud") {}, 12)
        Ui.add(content, busy, 14)
    }

    /** The app's mark in every theme, and every icon by its name (Icons.get) */
    private fun icons(content: LinearLayout) {
        fun grid(columns: Int, cells: List<View>) = GridLayout(this).also { g ->
            g.columnCount = columns
            for (v in cells) g.addView(v, GridLayout.LayoutParams().apply { setMargins(0, 0, Ui.dp(this@GalleryActivity, 10f), Ui.dp(this@GalleryActivity, 10f)) })
        }
        fun image(d: Drawable?, dp: Int, name: String) = ImageView(this).apply {
            setImageDrawable(d); contentDescription = name; layoutParams = LinearLayout.LayoutParams(Ui.dp(this@GalleryActivity, dp.toFloat()), Ui.dp(this@GalleryActivity, dp.toFloat()))
        }
        fun cell(d: Drawable?, dp: Int, name: String) = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; gravity = Gravity.CENTER; addView(image(d, dp, name)); addView(Ui.small(context, name).apply { textSize = 9f; maxLines = 1 }) }
        val card = Ui.card(this)
        card.addView(grid(6, Themes.ALL.map { cell(Themes.mark(this, it), 96, Themes.name(it)) }))
        card.addView(grid(12, R.drawable::class.java.fields.map { it.name }.filter { it.startsWith("pi_") }.sorted().map { cell(Icons.get(this, it.drop(3), Icons.Ink.NORMAL), 28, it.drop(3).take(11)) }))
        content.addView(card)
    }

    private fun resolutionSheet() {
        val box = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        box.addView(Ui.small(this, "Higher is sharper and uses more of the GPU."))
        Ui.add(box, Ui.Segmented(this, arrayOf("1x", "2x", "3x", "4x"), 2) {}, 12)
        Ui.add(box, Sheet.slider(this, "Sharpness", Array(11) { "${it * 10} %" }, 4, "Soft", "Sharp") {}, 14)
        Ui.add(box, setting("window", "Window").toggle(this, true, null).value("Keeps the game's own shape").view, 8)
        Ui.sheet(this, "Resolution", box).setPositiveButton("Done", null).setNegativeButton("Cancel", null).show()
    }

    private fun setting(icon: String, title: String) = Ui.Setting(this, "", title) {}.also { Icons.tile(it.tile, icon) }

    /** A made-up cover */
    private fun cover(i: Int): Bitmap = Bitmap.createBitmap(192, 192, Bitmap.Config.ARGB_8888).also { b ->
        val (from, to) = listOf(0xFFFFB347 to 0xFF2E7D4F, 0xFF3AB7D8 to 0xFF14305A, 0xFF7A4BD6 to 0xFFE0457B, 0xFFE8D9A8 to 0xFF5A6B4A)[i]
        val p = Paint(Paint.ANTI_ALIAS_FLAG)
        p.shader = LinearGradient(0f, 0f, 60f, 192f, from.toInt(), to.toInt(), Shader.TileMode.CLAMP)
        Canvas(b).apply { drawPaint(p); p.shader = null; p.color = 0x55FFFFFF; drawCircle(130f, 66f, 34f, p); p.color = 0x66000000; drawOval(-40f, 130f, 150f, 260f, p); drawOval(80f, 145f, 260f, 270f, p) }
    }
}
