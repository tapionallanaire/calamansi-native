package org.calamansi.native3ds.settings

import org.calamansi.native3ds.AppUpdater
import org.calamansi.native3ds.BottomPage
import org.calamansi.native3ds.playTime
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class SettingsPagesTest {
    @Test fun everySectionOfTheTableHasItsPage() {
        assertEquals(SettingsTable.SECTIONS + SettingsSection.ABOUT, SettingsSection.ALL.map { it.name })
        for (section in SettingsSection.ALL) for (id in section.glance) assertEquals("$id is another section's", section.name, SettingsTable[id].section)
    }

    @Test fun theShapeFollowsTheWindow() {
        assertEquals(SettingsShape.UPRIGHT, SettingsShape.of(widthDp = 411, smallestDp = 411))
        assertEquals(SettingsShape.WIDE, SettingsShape.of(widthDp = 914, smallestDp = 411))
        assertEquals(SettingsShape.TABLET, SettingsShape.of(widthDp = 1280, smallestDp = 800))
        assertEquals("a narrow window on a tablet", SettingsShape.UPRIGHT, SettingsShape.of(widthDp = 480, smallestDp = 800))
    }

    @Test fun searchPutsTitlesFirst() {
        fun entry(title: String, text: String = "", where: String = "") = SettingsSearch.Entry(title, "", where, text) {}
        val all = listOf(
            entry("Volume", "How loud the screen is"), entry("Bottom screen"), entry("Screen gap"), entry("Widescreen"), entry("Language", where = "Console"),
        )
        fun found(query: String) = SettingsSearch.find(all, query).map { it.title }
        assertEquals(listOf("Screen gap", "Bottom screen", "Widescreen", "Volume"), found("screen"))
        assertEquals("all words count, in any order", listOf("Bottom screen"), found("SCREEN bot"))
        assertEquals("where it is counts too", listOf("Language"), found("console"))
        assertEquals(emptyList<String>(), found("nothing"))
        assertEquals(emptyList<String>(), found("  - "))
    }

    @Test fun theBottomScreenFollowsTheTop() {
        assertEquals(BottomPage.LOGO, BottomPage.of(explains = false, settings = false, game = null, building = null))
        assertEquals(BottomPage.GAME, BottomPage.of(explains = false, settings = false, game = "A", building = null))
        assertEquals("another game is built", BottomPage.GAME, BottomPage.of(explains = false, settings = false, game = "A", building = "B"))
        assertEquals(BottomPage.BUILD, BottomPage.of(explains = false, settings = false, game = "A", building = "A"))
        assertEquals(BottomPage.LOGO, BottomPage.of(explains = false, settings = true, game = "A", building = "A"))
        assertEquals(BottomPage.EXPLAIN, BottomPage.of(explains = true, settings = true, game = "A", building = "A"))
        assertEquals("a row on a game's page", BottomPage.EXPLAIN, BottomPage.of(explains = true, settings = false, game = "A", building = null))
        assertEquals("3 h 12 min", playTime((3 * 60 + 12) * 60_000L))
    }

    @Test fun testVersionsAreLookedThroughForTheHighest() {
        fun release(tag: String, draft: Boolean = false) = JSONObject().put("tag_name", tag).put("draft", draft).put("prerelease", true)
        assertEquals("v0.10.0", AppUpdater.highest(listOf(release("v0.9.1"), release("v0.10.0"), release("v0.11.0", draft = true), release("nightly")))?.getString("tag_name"))
        assertNull(AppUpdater.highest(emptyList()))
        assertEquals("v0.3.0", AppUpdater.highest(listOf(release("v0.3.0-rc2"), release("v0.3.0"), release("v0.3.0-beta9")))?.getString("tag_name"))
    }

    @Test fun aTestVersionIsFollowedByTheNextAndByTheFinishedOne() {
        assertTrue(AppUpdater.newer("v0.3.0-rc2", "0.3.0-rc1"))
        assertTrue(AppUpdater.newer("v0.3.0-rc1", "0.3.0-beta12"))
        assertTrue(AppUpdater.newer("v0.3.0", "0.3.0-rc2"))
        assertFalse(AppUpdater.newer("v0.3.0-rc2", "0.3.0"))
        assertFalse(AppUpdater.newer("v0.3.0-rc2", "0.3.0-rc2"))
        assertFalse("another word is no test version", AppUpdater.newer("v0.2.0-beta1", "0.2.0-pokemon-native"))
    }

    @Test fun onlyAKeysFileIsTakenAsOne() {
        assertTrue(AppFiles.hasKeys("# mine\nslot0x2CKeyX=" + "0".repeat(32) + "\r\n"))
        assertFalse(AppFiles.hasKeys("slot0x2CKeyX=1234"))
        assertFalse(AppFiles.hasKeys("<html>"))
    }

    @Test fun aLongLicenceIsCutWithoutLosingAnything() {
        val text = (1..100).joinToString("\n\n") { "Part $it\nof the text" }
        val parts = AboutPage.parts(text)
        assertTrue(parts.size > 1)
        assertEquals(text, parts.joinToString("\n\n"))
    }
}
