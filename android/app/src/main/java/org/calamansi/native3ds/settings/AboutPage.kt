package org.calamansi.native3ds.settings

import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.widget.LinearLayout
import org.calamansi.native3ds.AppUpdater
import org.calamansi.native3ds.BuildConfig
import org.calamansi.native3ds.ui.Themes
import org.calamansi.native3ds.ui.Ui

/** Settings > About: the version, the people whose work is in the app, and the licences. */
object AboutPage {
    private class Credit(val icon: String, val name: String, val says: String, val link: String)

    private val CREDITS = listOf(
        "Nintendo 3DS" to listOf(
            Credit("layers", "Azahar", "The 3DS emulator that parts of this app are built on. Copyright Citra Emulator Project, Azahar Emulator Project and contributors. GPL-2.0-or-later, some files GPL-3.0-or-later.", "https://github.com/rfandango/azahar-rf"),
            Credit("layers", "Citra", "The emulator that Azahar grew from. Copyright Citra Emulator Project and contributors. GPL-2.0-or-later.", "https://github.com/rfandango/azahar-rf"),
        ),
        "Native play" to listOf(
            Credit("cpu", "Zakuro and 3dsrecomp", "Turn games into native programs and draw them. By fearkov.", "https://github.com/fearkov/zakuro"),
            Credit("cpu", "Pocket Native, 3comp and Zakuroishi", "More of native play. By whovian64, fearkov and Sekyleky.", "https://github.com/whovian64/pocket-native"),
            Credit("frame_gen", "lsfg-vk", "How frame generation uses your own Lossless Scaling. MIT License.", "https://github.com/PancakeTAS/lsfg-vk"),
        ),
        "Interface and features" to listOf(
            Credit("picture", "Peanuts Native", "Themes and parts of the interface. Copyright 2026 igawa6, davdxpx and Peanuts Native contributors. GPL-3.0-or-later.", "https://github.com/igawa6/peanuts-native"),
            Credit("touch_controls", "PokeDaisy", "The one-screen layout for Pokemon. Based on PokeDaisy by Lidor Itzhari - https://pokedaisy.com. GPL-3.0 only.", "https://pokedaisy.com"),
            Credit("play", "FFmpeg", "Reads your videos for HD movies. LGPL-2.1-or-later.", "https://ffmpeg.org"),
            Credit("sync", "Syncthing", "Carries your saves between your devices. MPL-2.0.", "https://syncthing.net"),
            Credit("star", "Material Icons", "Some of the icons. Copyright Google LLC. Apache License 2.0.", "https://github.com/google/material-design-icons"),
        ),
    )

    /** The section's page, below its title. */
    internal fun fill(act: Activity, column: LinearLayout) {
        val card = Ui.card(act)
        val top = Ui.row(act)
        top.addView(Themes.badge(act, 68))
        val words = LinearLayout(act).apply { orientation = LinearLayout.VERTICAL; setPadding(Ui.dp(act, 14f), 0, 0, 0) }
        words.addView(Ui.heading(act, BuildConfig.APP_NAME))
        words.addView(Ui.small(act, "Version ${BuildConfig.VERSION_NAME}"))
        words.addView(Ui.small(act, "Plays your own Nintendo 3DS games on this device."))
        top.addView(words, Ui.weight())
        card.addView(top)
        Ui.add(column, card, 10)
        column.card(null, listOf(
            line(act, "update", "Look for an update now", null) { AppUpdater.check(act) },
            line(act, "users", "Credits", "Whose work is in this app.") { credits(act) },
            line(act, "copies", "Licences", "The full texts.") { licences(act) },
        ))
        Ui.add(column, Ui.small(act, "Free software under the GNU General Public License, version 3 or later. It comes without any warranty. Not made or approved by Nintendo. No game, key or file of a console is included."), 12)
    }

    fun open(act: Activity) = SettingsPage(act, SettingsSection.ABOUT, null).show()

    fun credits(act: Activity) = ColumnPage(act, "Credits", "Thank you to everyone whose work is in this app.") { column ->
        for ((title, list) in CREDITS) column.card(title, list.map { credit ->
            line(act, credit.icon, credit.name, credit.says) { web(act, credit.link) }.also { it.value.maxLines = Int.MAX_VALUE }
        })
    }.show()

    fun licences(act: Activity) = ColumnPage(act, "Licences") { column ->
        val files = act.assets.list("licenses").orEmpty().sorted()
        column.card(null, listOf(
            "THIRD_PARTY_LICENSES.txt" to "Third-party work", "FFMPEG.txt" to "FFmpeg", "LIBRASHADER.txt" to "librashader", "RUST-CRATES.txt" to "Libraries",
        ).filter { it.first in files }.map { (file, name) -> line(act, "copies", name, null) { text(act, name, "licenses/$file") } })
        if (files.isEmpty()) Ui.add(column, Ui.body(act, "This build has no licence texts in it."), 12)
    }.show()

    /** A long text, one stop for each part of it, so that a controller can read through it. */
    private fun text(act: Activity, name: String, asset: String) = ColumnPage(act, name) { column ->
        background(act, { parts(act.assets.open(asset).bufferedReader().use { it.readText() }) }) { parts ->
            for (part in parts) Ui.add(column, Ui.small(act, part).apply { isFocusable = true }, 8)
        }
    }.show()

    /** [text] cut at empty lines into parts that each fit on a screen. */
    fun parts(text: String): List<String> {
        val out = ArrayList<StringBuilder>()
        for (block in text.replace("\r", "").split(Regex("\n{2,}")).flatMap { it.lines().chunked(12) }.map { it.joinToString("\n") }.filter(String::isNotBlank)) {
            if (out.isEmpty() || out.last().length + block.length > 900) out += StringBuilder(block) else out.last().append("\n\n").append(block)
        }
        return out.map(StringBuilder::toString)
    }

    private fun web(act: Activity, link: String) {
        try {
            act.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(link)))
        } catch (_: RuntimeException) { // no browser
            say(act, link)
        }
    }
}
