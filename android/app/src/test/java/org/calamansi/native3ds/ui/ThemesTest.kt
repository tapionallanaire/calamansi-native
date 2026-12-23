package org.calamansi.native3ds.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import kotlin.math.cos
import kotlin.math.hypot
import kotlin.math.max
import kotlin.math.min
import kotlin.math.pow
import kotlin.math.sin

/**
 * The themes' colours and pictures, read from the resources: every theme sets every colour and stays readable, Custom's grounds and accents fit
 * together, the marks and widget looks are there. From Peanuts Native's tests/test_themes.py at 1cce6793b (GPL-3.0-or-later), for our themes.
 */
class ThemesTest {
    private val main = File("src/main")
    private val res = File(main, "res")
    private fun java(name: String) = File(main, "java/org/calamansi/native3ds/ui/$name.java").readText()

    private val roles = listOf("bg", "card", "card_stroke", "tint", "primary", "primary_deep", "on_primary", "text", "text_2", "accent", "leaf", "on_leaf", "danger", "danger_tint", "warn_tint")
    private fun attr(role: String) = "pn" + role.split('_').joinToString("") { it.replaceFirstChar(Char::uppercase) }
    private val attrs = roles.map(::attr).toSet()
    private val xml = File(res, "values/calamansi_themes.xml").readText()

    /** Every style named <prefix>.<name>: its items */
    private fun styles(prefix: String): Map<String, Map<String, String>> =
        Regex("""<style name="$prefix\.(\w+)" parent="">(.*?)</style>""", RegexOption.DOT_MATCHES_ALL).findAll(xml).associate { m ->
            m.groupValues[1] to Regex("""<item name="(pn\w+)">([^<]+)</item>""").findAll(m.groupValues[2]).associate { it.groupValues[1] to it.groupValues[2] }
        }

    private fun calamansi(night: Boolean): Map<String, String> =
        Regex("""<color name="pn_calamansi_(\w+)">(#\w+)</color>""").findAll(File(res, "values${if (night) "-night" else ""}/calamansi_colors.xml").readText())
            .associate { attr(it.groupValues[1]) to it.groupValues[2] }

    private fun rgb(hex: String) = hex.removePrefix("#").takeLast(6).chunked(2).map { it.toInt(16).toDouble() }
    private fun rgb(argb: Int) = listOf(argb shr 16 and 255, argb shr 8 and 255, argb and 255).map { it.toDouble() }
    private fun mix(under: List<Double>, over: List<Double>, a: Double) = under.zip(over) { u, o -> u * (1 - a) + o * a }

    private fun lum(c: List<Double>): Double {
        val (r, g, b) = c.map { val v = it / 255; if (v <= 0.03928) v / 12.92 else ((v + 0.055) / 1.055).pow(2.4) }
        return 0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    private fun contrast(a: List<Double>, b: List<Double>): Double {
        val (x, y) = lum(a) to lum(b)
        return (max(x, y) + 0.05) / (min(x, y) + 0.05)
    }

    /** Text 4.5 : 1 on the ground and on cards, the button's text on the button, the focus and the ready and danger marks 3 : 1 */
    private fun readable(name: String, c: Map<String, String>) {
        for ((a, b, least) in listOf(
            Triple("text", "bg", 4.5), Triple("text_2", "bg", 4.5), Triple("text", "card", 4.5), Triple("text_2", "card", 4.5), Triple("on_primary", "primary", 4.5),
            Triple("text", "tint", 4.5), Triple("accent", "bg", 3.0), Triple("accent", "card", 3.0), Triple("leaf", "card", 3.0), Triple("on_leaf", "leaf", 3.0), Triple("danger", "card", 3.0),
        )) {
            val is_ = contrast(rgb(c.getValue(attr(a))), rgb(c.getValue(attr(b))))
            assertTrue("$name: $a on $b is ${"%.2f".format(is_)}, needs $least", is_ >= least - 0.005)
        }
    }

    @Test
    fun everyColourIsAThemeColourListDayAndNight() {
        for (folder in listOf("color", "color-night")) for (r in roles)
            assertTrue("$folder/pn_$r", "?attr/${attr(r)}\"" in File(res, "$folder/pn_$r.xml").readText())
    }

    @Test
    fun everyThemeSetsEveryColourAndHasAMark() {
        val all = styles("CalamansiColors")
        assertEquals((Themes.ALL.toList() - Themes.CUSTOM).map(Themes::style).toSet(), all.keys)
        for ((name, items) in all) assertEquals(name, attrs, items.keys)
        for (k in Themes.ALL) assertTrue(k, File(res, "drawable/pn_icon_$k.xml").isFile)
        for (night in listOf(false, true)) assertEquals(attrs, calamansi(night).keys)
        assertEquals("the default, first on the Theme page", Themes.CALAMANSI, Themes.ALL[0])
        assertEquals("an unknown key reads as the default", Themes.CALAMANSI, Themes.known("nothing"))
    }

    @Test
    fun everyThemeIsReadable() {
        for ((name, items) in styles("CalamansiColors")) if (name != "Calamansi") readable(name, items)
        readable("Pomelo by day", calamansi(false))
        readable("Pomelo at night", calamansi(true))
    }

    /**
     * The grove lies under Home's titles: on its sky and on the brightest (at night) or darkest (by day) spot of every picture the quiet text keeps 4.5 : 1
     * and the accent, in large words and marks, 3 : 1. tools/pomelo_art.py measured the pictures; the hashes say these are the ones it measured
     */
    @Test
    fun theGroveLeavesTextReadable() {
        val lines = File("src/test/resources/pomelo_art.tsv").readLines().filter { !it.startsWith("#") }.map { it.split('\t') }
        assertEquals(File(res, "drawable-nodpi").list()!!.filter { it.startsWith("pomelo_") }.toSet(), lines.map { it[0] }.toSet())
        for ((name, _, _, sha) in lines) {
            val bytes = File(res, "drawable-nodpi/$name").readBytes()
            assertEquals("$name: run tools/pomelo_art.py", sha, java.security.MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) })
        }
        for (night in listOf(false, true)) {
            val sky = if (night) CalamansiGrove.NIGHT else CalamansiGrove.DAY
            val pictures = lines.filter { ("_night" in it[0]) == night }.map { it[0] to it[if (night) 2 else 1].toDouble() }
            assertTrue(pictures.size > 10)
            for ((what, under) in pictures + listOf("sky" to lum(rgb(sky.skyTop)), "low sky" to lum(rgb(sky.skyLow)))) for ((role, least) in listOf("text_2" to 4.5, "accent" to 3.0)) {
                val over = lum(rgb(calamansi(night).getValue(attr(role))))
                val is_ = (max(over, under) + 0.05) / (min(over, under) + 0.05)
                assertTrue("night=$night $role on $what: ${"%.2f".format(is_)}", is_ >= least)
            }
        }
    }

    @Test
    fun customsGroundsAndAccentsFitTogether() {
        val grounds = styles("CalamansiGround")
        val accents = styles("CalamansiAccent")
        for (g in grounds.values) for (a in accents.values) {
            assertTrue((g.keys intersect a.keys).isEmpty())
            assertEquals(attrs, g.keys + a.keys)
        }
        for ((g, gi) in grounds) for ((a, ai) in accents) if ((g == "Light") == a.endsWith("Light")) readable("Custom $g $a", gi + ai)
    }

    @Test
    fun customsListsAreItsStyles() {
        val source = java("CustomTheme")
        fun strings(name: String) = Regex("""\b$name = \{([^}]*)}""").find(source)!!.groupValues[1].split(',').map { it.trim().trim('"').replaceFirstChar(Char::uppercase) }
        fun colours(name: String) = Regex("""\b$name = \{([^}]*)}""").find(source)!!.groupValues[1].split(',').map { "#" + it.trim().removePrefix("0x") }
        val grounds = styles("CalamansiGround")
        val accents = styles("CalamansiAccent")
        assertEquals(grounds.keys, strings("GROUNDS").toSet())
        assertEquals(strings("GROUNDS").map { grounds.getValue(it)["pnBg"] }, colours("GROUND_BG"))
        assertEquals(strings("GROUNDS").map { grounds.getValue(it)["pnText2"] }, colours("GROUND_QUIET"))
        assertEquals(accents.keys, strings("ACCENTS").flatMap { listOf(it + "Dark", it + "Light") }.toSet())
        assertEquals(strings("ACCENTS").map { accents.getValue(it + "Dark")["pnPrimary"] }, colours("ACCENT_COLOURS"))
    }

    @Test
    fun gameArtDimsTowardItsOwnGround() {
        val style = styles("CalamansiColors").getValue("GameArt")
        assertTrue("GROUND = 0x${style["pnBg"]!!.drop(1)}" in java("GameArt"))
        assertTrue("QUIET = 0x${style["pnText2"]!!.drop(1)}" in java("GameArt"))
    }

    @Test
    fun aStartRingKeepsTheCoversCorners() {
        assertEquals(20f, ThemeRing.cornerAt(16f, 4f))
        assertEquals(0f, ThemeRing.cornerAt(3f, -8f))
        for (round in listOf("drawCircle", "addCircle", "setOval", "addOval")) assertTrue(round, round !in java("ThemeRing"))
    }

    @Test
    fun widgetLooksFindTheirDrawables() {
        val parts = File(res, "values/calamansi_parts.xml").readText()
        for (m in Regex("""@(drawable|color|anim)/([a-z0-9_]+)""").findAll(parts)) assertTrue(m.value, File(res, "${m.groupValues[1]}/${m.groupValues[2]}.xml").isFile)
        for (m in Regex("""return "(CalamansiParts\.\w+)";""").findAll(java("ThemeParts"))) assertTrue(m.value, "<style name=\"${m.groupValues[1]}\"" in parts)
        for (f in File(res, "drawable").listFiles { f -> f.name.startsWith("pn_parts_") }!!)
            for (m in Regex("class=\"([^\"]+)\"").findAll(f.readText())) Class.forName(m.groupValues[1], false, javaClass.classLoader)
    }

    /**
     * Lens's field (Backdrop.lens: its ground and five pools of light moving over two minutes) under a glass panel's tint (Glass.READ of the card's colour):
     * text and quiet text 4.5 : 1 and the focus 3 : 1 at every point, on a Thor's two screens, a phone held upright and a tablet
     */
    @Test
    fun quietTextIsReadableOnLensGlass() {
        val back = java("Backdrop")
        fun hex(from: String, to: String) = Regex("0x([0-9A-F]{8})").findAll(back.substringAfter(from).substringBefore(to)).map { it.groupValues[1].toLong(16).toInt() }.toList()
        val pools = Regex("""\{(0\.\d+f(?:, *-?[\d.]+f){6})}""").findAll(back.substringAfter("POOLS = {").substringBefore("};"))
            .map { m -> m.groupValues[1].split(',').map { it.trim().removeSuffix("f").toDouble() } }.toList()
        val cols = hex("POOL_COLOURS = {", "};")
        val ground = hex("\"lens-ground\"", ";").map { rgb(it) }
        val lines = hex("LENS_LINES = {", "};")
        assertEquals(listOf(5, 5, 3, 3), listOf(pools.size, cols.size, ground.size, lines.size))
        val line = lines.maxBy { (it ushr 24) * rgb(it).sum() }
        val lens = styles("CalamansiColors").getValue("Glass").mapValues { rgb(it.value) }

        fun field(x: Double, y: Double, fw: Double, fh: Double, t: Int): List<Double> {
            val dx = fw * 0.35
            val k = ((x * dx + y * fh) / (dx * dx + fh * fh)).coerceIn(0.0, 1.0)
            var out = if (k <= 0.55) mix(ground[0], ground[1], k / 0.55) else mix(ground[1], ground[2], (k - 0.55) / 0.45)
            for ((n, p) in pools.withIndex()) {
                val a = t * p[5] + p[6]
                val d = hypot(x - fw * (p[0] + p[3] * sin(a)), y - fh * (p[1] + p[4] * cos(a * 1.31 + n))) / (max(fw, fh) * p[2])
                if (d >= 1) continue
                val full = (cols[n] ushr 24) / 255.0
                out = mix(out, rgb(cols[n]), if (d < 0.45) full * (1 - 0.6 * d / 0.45) else full * 0.4 * (1 - (d - 0.45) / 0.55))
            }
            return mix(out, rgb(line), (line ushr 24) / 255.0 * 0.6)   // the brightest line of light, as if one ran under every word
        }
        for ((fw, fh) in listOf(731.0 to 822.0, 412.0 to 915.0, 1280.0 to 800.0)) for (t in 0 until 120 step 10) for (yi in 0..24) for (xi in 0..24) {
            val panel = mix(field(fw * xi / 24, fh * yi / 24, fw, fh, t), lens.getValue("pnCard"), Glass.READ.toDouble())
            assertTrue(contrast(lens.getValue("pnText2"), panel) >= 4.5)
            assertTrue(contrast(lens.getValue("pnText"), panel) >= 4.5)
            assertTrue(contrast(lens.getValue("pnAccent"), panel) >= 3)
        }
    }

    /** Their name, their mark and their art stay out of the app, but for the one line that thanks them in the credits; the first line of a file from there says where it came from */
    @Test
    fun nothingOfTheirsShows() {
        val theirs = Regex("peanut|seedds|nextendo", RegexOption.IGNORE_CASE)
        val bad = main.walkTopDown().filter { it.extension in setOf("java", "kt", "xml") }.flatMap { f ->
            f.readLines().filter { theirs.containsMatchIn(it) && "From Peanuts Native (GPL-3.0-or-later)" !in it && !it.trimStart().startsWith("//") && !it.trimStart().startsWith("*") && !it.trimStart().startsWith("/**") }
                .map { "${f.name}: ${it.trim()}" }
        }.toList()
        assertEquals(listOf("AboutPage.kt"), bad.map { it.substringBefore(':') })
        assertTrue(bad.single().startsWith("AboutPage.kt: Credit("))
    }
}
