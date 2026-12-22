package org.calamansi.native3ds

import org.junit.Assert.assertEquals
import org.junit.Test

class InputSettingsTest {
    @Test
    fun settingsSurviveSavingAndBadValuesFallBack() {
        val all = InputSettings(
            0.3f, true, true, 2f, InputSettings.MOTION_OFF, 1.5f, true, true, true,
            InputSettings.STICK_MOTION_ALWAYS, 0.5f, true, true,
        )
        assertEquals(all, InputSettings.parse(all.encode()))
        assertEquals(InputSettings(), InputSettings.parse(null))
        assertEquals(
            InputSettings(deadZone = 0.9f),
            InputSettings.parse("dead_zone=7;cursor_speed=NaN;motion=9;gyro_sensitivity;stick_motion=x"),
        )
    }
}
