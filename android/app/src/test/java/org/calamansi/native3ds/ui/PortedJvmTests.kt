package org.calamansi.native3ds.ui

import org.junit.Test

/** Runs Peanuts Native's own JVM tests of the parts we took: each is a main that throws where it fails */
class PortedJvmTests {
    @Test fun spring() = SpringJvmTest.main(emptyArray())
    @Test fun ambient() = AmbientJvmTest.main(emptyArray())
    @Test fun uiTones() = UiTonesJvmTest.main(emptyArray())
    @Test fun presses() = PressesJvmTest.main(emptyArray())
}
