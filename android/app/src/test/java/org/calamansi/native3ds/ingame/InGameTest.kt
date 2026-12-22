package org.calamansi.native3ds.ingame

import android.view.Gravity
import android.view.KeyEvent
import org.calamansi.native3ds.Controls
import org.calamansi.native3ds.DeviceStatus
import org.calamansi.native3ds.TouchEditor
import org.calamansi.native3ds.ingame.ButtonRecording.Mode
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File

class InGameTest {
    @get:Rule val folder = TemporaryFolder()

    @Test
    fun aMenuButtonIsATapOrAHoldAndNeverBoth() {
        val did = mutableListOf<String>()
        var waiting: Runnable? = null
        val button = MenuButton({ waiting = it }, { waiting = null }, { did += "tap" }, { did += "hold" })
        button.down()
        button.up()
        assertNull(waiting)
        button.down()
        waiting!!.run()
        button.up()
        assertEquals(listOf("tap", "hold"), did)
        button.down()
        button.drop() // another window took the buttons
        button.up()
        assertEquals(listOf("tap", "hold"), did)
    }

    @Test
    fun theButtonsTheGameKnowsAsAAndBConfirmAndGoBack() {
        val xbox = Controls.thorDefaults(nintendo = false)
        assertEquals(KeyEvent.KEYCODE_DPAD_CENTER, MenuKeys.of(xbox, KeyEvent.KEYCODE_BUTTON_B))
        assertEquals(KeyEvent.KEYCODE_BACK, MenuKeys.of(xbox, KeyEvent.KEYCODE_BUTTON_A))
        assertEquals(KeyEvent.KEYCODE_BUTTON_R1, MenuKeys.of(xbox, KeyEvent.KEYCODE_BUTTON_R1))
        assertEquals(KeyEvent.KEYCODE_DPAD_UP, MenuKeys.of(xbox, KeyEvent.KEYCODE_DPAD_UP))
        assertNull(MenuKeys.of(xbox, KeyEvent.KEYCODE_BUTTON_START))
        // with both taken away there is still a way through a menu
        val none = Controls.cleared(Controls.cleared(xbox, 0), 1)
        assertEquals(KeyEvent.KEYCODE_DPAD_CENTER, MenuKeys.of(none, KeyEvent.KEYCODE_BUTTON_A))
        assertEquals(KeyEvent.KEYCODE_BACK, MenuKeys.of(none, KeyEvent.KEYCODE_BUTTON_B))
    }

    @Test
    fun theTouchEditorsPanelStaysOffTheChosenGroup() {
        assertEquals(Gravity.TOP, TouchEditor.panelSide(Gravity.CENTER, 0.8f))
        assertEquals(Gravity.BOTTOM, TouchEditor.panelSide(Gravity.CENTER, 0.1f))
        assertEquals(Gravity.BOTTOM, TouchEditor.panelSide(Gravity.CENTER, 0.5f))
        // it doesn't jump to and fro around the middle
        assertEquals(Gravity.TOP, TouchEditor.panelSide(Gravity.TOP or Gravity.CENTER_HORIZONTAL, 0.5f))
    }

    @Test
    fun nextLayoutGoesRoundThePickedOnes() {
        val offers = listOf("large_top", "stacked", "top_only")
        assertEquals("top_only", nextLayout(offers, setOf("large_top", "top_only"), "large_top"))
        assertEquals("large_top", nextLayout(offers, setOf("large_top", "top_only"), "top_only"))
        assertEquals("large_top", nextLayout(offers, setOf("large_top", "top_only"), "stacked"))
        assertNull(nextLayout(offers, setOf("stacked"), "stacked"))
        assertNull(nextLayout(offers, emptySet<String>(), "stacked"))
    }

    @Test
    fun playTimeAddsUpAndIsSaidInWords() {
        val dir = folder.newFolder()
        assertNull(PlayTime.of(dir, "A"))
        PlayTime.add(dir, "A", 60_000)
        PlayTime.add(dir, "A", 5_000)
        assertEquals(65_000L, PlayTime.of(dir, "A"))
        assertEquals("Just started", PlayTime.say(59_999))
        assertEquals("42 min", PlayTime.say(42 * 60_000L))
        assertEquals("2 h", PlayTime.say(120 * 60_000L))
        assertEquals("2 h 5 min", PlayTime.say(125 * 60_000L))
    }

    @Test
    fun aRecordingAsksForItselfOnlyWhileTheGameStarts() {
        val data = folder.newFolder()
        val switches = File(data, "env/T.txt").apply { parentFile!!.mkdirs(); writeText("# mine\nCALAMANSI_AA=1\n") }
        val mine = switches.readText()
        val part = File(data, "recordings/T.part")
        val recording = ButtonRecording(data, "T")

        assertTrue(recording.start(Mode.RECORDING) {
            assertEquals(mine + "ZAKURO_RECORD=recordings/T.part\n", switches.readText())
            part.writeText("clock 1\n0 0\n90 1\n")
            true
        })
        assertEquals(mine, switches.readText())
        part.appendText("95 0") // half a line, as the runtime writes one
        assertTrue(recording.finish())
        assertEquals("clock 1\n0 0\n90 1\n", recording.saved.readText())

        assertTrue(recording.start(Mode.PLAYING) { "ZAKURO_REPLAY=recordings/T.replay" in switches.readText() })
        assertEquals(mine, switches.readText())
        assertTrue(recording.playing(90))
        assertFalse(recording.playing(91))

        assertFalse(recording.start(Mode.RECORDING) { false }) // the game did not start
        assertEquals(Mode.OFF, recording.mode)
    }

    @Test
    fun aGameWithoutSwitchesHasNoFileForThemAfterARecording() {
        val data = folder.newFolder()
        ButtonRecording(data, "T").start(Mode.RECORDING) { File(data, "env/T.txt").isFile }
        assertFalse(File(data, "env/T.txt").exists())
    }

    @Test
    fun aGameThatStartedIsNotStartedAgainWhenItsSwitchesCantBeWritten() {
        val data = folder.newFolder()
        File(data, "env").mkdirs()
        File(data, "env/T.txt").writeText("CALAMANSI_AA=1\n")
        val recording = ButtonRecording(data, "T")
        assertTrue(recording.start(Mode.RECORDING) {
            File(data, "env/T.txt.part").mkdirs() // so the file with our line can't be replaced
        })
        assertEquals(Mode.RECORDING, recording.mode)
    }

    @Test
    fun theNumbersKeepTheirOrderAndPlace() {
        val stats = JSONObject().put("fps", 59.8).put("frame_ms", 16.71).put("speed_pct", 100.0)
        assertEquals("60 fps  100 %  31.4°C", Hud.line(setOf("battery_temp", "speed", "fps"), stats, 700, 900, "31.4°C"))
        assertEquals("16.7 ms  app 700 MB", Hud.line(setOf("app_ram", "frame_time", "free_ram"), stats, 700, null, null))
        assertEquals(Gravity.TOP or Gravity.RIGHT, Hud.gravity(2, touchControls = false))
        assertEquals(Gravity.BOTTOM or Gravity.LEFT, Hud.gravity(3, touchControls = false))
        assertEquals(Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL, Hud.gravity(5, touchControls = true))
    }

    @Test
    fun theAppsMemoryIsTheSecondNumber() {
        assertEquals(400L, DeviceStatus.residentMb("900000 102400 5 1 0 7 0", 4096))
        assertNull(DeviceStatus.residentMb("", 4096))
    }
}
