// From Peanuts Native (GPL-3.0-or-later), app/src/jvmtest/java/dev/peanuts/screens/ScreenRoleJvmTest.java at 1cce6793b, with changes. See THIRD_PARTY_LICENSES.txt
package org.calamansi.native3ds.screens

import org.calamansi.native3ds.screens.ScreenRole.Companion.EXTERNAL
import org.calamansi.native3ds.screens.ScreenRole.Companion.INTERNAL
import org.calamansi.native3ds.screens.ScreenRole.Companion.OVERLAY
import org.calamansi.native3ds.screens.ScreenRole.Companion.UNKNOWN
import org.calamansi.native3ds.screens.ScreenRole.Companion.VIRTUAL
import org.calamansi.native3ds.screens.ScreenRole.Companion.WIFI
import org.calamansi.native3ds.screens.ScreenRole.DEVICE
import org.calamansi.native3ds.screens.ScreenRole.NONE
import org.calamansi.native3ds.screens.ScreenRole.TV
import org.junit.Assert.assertEquals
import org.junit.Test

class ScreenRoleTest {
    private fun check(want: ScreenRole, what: String, type: Int, isPrivate: Boolean, maker: Boolean, inches: Double, emulator: Boolean = false) =
        assertEquals(what, want, ScreenRole.of(type, isPrivate, maker, inches, emulator))

    @Test
    fun eachDisplayHasItsRole() {
        check(DEVICE, "the AYN Thor's second screen", INTERNAL, false, true, 4.5)
        check(DEVICE, "a built-in screen without a maker or size", INTERNAL, false, false, 0.0)
        check(TV, "a 55 inch TV", EXTERNAL, false, true, 55.0)
        check(TV, "a monitor that says no size, with Android's dots per inch for it", EXTERNAL, false, true, 13.8)
        check(TV, "no size at all", EXTERNAL, false, true, 0.0)
        check(TV, "no maker, no size", EXTERNAL, false, false, 0.0)
        check(DEVICE, "the Retroid Pocket 5's clip-on screen", EXTERNAL, false, true, 3.9)
        check(DEVICE, "up to 9 inches", EXTERNAL, false, true, 9.0)
        check(TV, "above 9 inches", EXTERNAL, false, true, 9.2)
        check(TV, "a wireless TV", WIFI, false, false, 6.0)
        check(TV, "a simulated display of the developer options", OVERLAY, false, false, 6.0)
        check(NONE, "another app's virtual display", VIRTUAL, false, false, 0.0)
        check(DEVICE, "the emulator's extra display", VIRTUAL, false, false, 0.0, emulator = true)
        check(NONE, "private comes first", VIRTUAL, true, false, 0.0, emulator = true)
        check(NONE, "a private display on a cable", EXTERNAL, true, true, 55.0)
        check(NONE, "private, even built in", INTERNAL, true, true, 4.0)
    }

    @Test
    fun withoutItsTypeAMakerAndTheSizeDecide() {
        check(NONE, "no maker: a wireless TV or a cast", UNKNOWN, false, false, 6.0)
        check(DEVICE, "the emulator's extra display", UNKNOWN, false, false, 0.0, emulator = true)
        check(DEVICE, "small", UNKNOWN, false, true, 4.5)
        check(TV, "large", UNKNOWN, false, true, 27.0)
    }

    @Test
    fun aCopyOfTheMainDisplayIsLeftAlone() {
        val name = "Built-in Screen"
        val main = 1080 to 1920
        fun copy(type: Int, of: String?, size: Pair<Int, Int>, mainName: String? = name, mainSize: Pair<Int, Int> = main) =
            ScreenRole.copyOfMain(type, of, size, mainName, mainSize)
        assertEquals("the AYN Odin 2's display 4", true, copy(INTERNAL, name, main))
        assertEquals("the same size turned", true, copy(INTERNAL, name, 1920 to 1080))
        assertEquals("the type not readable", true, copy(UNKNOWN, name, main))
        assertEquals("the AYN Thor's second screen has another size", false, copy(INTERNAL, name, 1240 to 1080, mainSize = 1920 to 1080))
        assertEquals("another name", false, copy(INTERNAL, "Built-in Screen 2", main))
        assertEquals("a screen on a cable is never a copy", false, copy(EXTERNAL, name, main))
        assertEquals("no name", false, copy(INTERNAL, null, main, mainName = null))
        assertEquals("no size", false, copy(INTERNAL, name, 0 to 0, mainSize = 0 to 0))
    }

    @Test
    fun sizes() {
        assertEquals(55.07, ScreenRole.inches(1920, 1080, 40f, 40f), 0.05)
        assertEquals(4.46, ScreenRole.inches(1240, 1080, 369f, 369f), 0.05)
        assertEquals("no real dots per inch", 0.0, ScreenRole.inches(1920, 1080, 0f, 0f), 0.0)
        assertEquals(0.0, ScreenRole.inches(1920, 1080, -1f, -1f), 0.0)
        assertEquals(0.0, ScreenRole.inches(0, 1080, 400f, 400f), 0.0)

        assertEquals("a 4K TV", 1920 to 1080, ScreenRole.tvPicture(3840, 2160))
        assertEquals("an ultrawide monitor keeps its shape", 2580 to 1080, ScreenRole.tvPicture(3440, 1440))
        assertEquals("even width", 2160 to 1080, ScreenRole.tvPicture(2161, 1081))
        assertEquals(1920 to 1080, ScreenRole.tvPicture(1920, 1080))
        assertEquals(1280 to 720, ScreenRole.tvPicture(1280, 720))
    }
}
