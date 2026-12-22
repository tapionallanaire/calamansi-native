// From Peanuts Native (GPL-3.0-or-later), app/src/main/java/dev/peanuts/screens/Screens.java at 1cce6793b, with changes. See THIRD_PARTY_LICENSES.txt
package org.calamansi.native3ds.screens

import android.hardware.display.DisplayManager
import android.os.Build
import android.util.DisplayMetrics
import android.util.Log
import android.view.Display
import java.util.Locale

/** The displays Android lists, and which of them is what. */
object Displays {
    private const val TAG = "CalamansiNative"

    /** The presentation displays first: the AYN Thor lists its second screen only there, an emulator's is only in the plain list. */
    fun all(dm: DisplayManager): Collection<Display> =
        (dm.getDisplays(DisplayManager.DISPLAY_CATEGORY_PRESENTATION) + dm.displays).associateBy { it.displayId }.values

    /** The first screen of the device besides the main one and [own]. */
    fun second(dm: DisplayManager, own: Int): Display? =
        all(dm).firstOrNull { it.displayId != own && it.displayId != Display.DEFAULT_DISPLAY && it.isValid && role(dm, it) == ScreenRole.DEVICE }

    /** The first TV or monitor besides [own]. */
    fun tv(dm: DisplayManager, own: Int): Display? = all(dm).firstOrNull { it.displayId != own && it.isValid && role(dm, it) == ScreenRole.TV }

    /** The main display is always the device's own. */
    fun role(dm: DisplayManager, display: Display): ScreenRole {
        if (display.displayId == Display.DEFAULT_DISPLAY) return ScreenRole.DEVICE
        val type = type(display)
        val main = dm.getDisplay(Display.DEFAULT_DISPLAY)
        if (main != null && ScreenRole.copyOfMain(type, display.name, size(display), main.name, size(main))) return ScreenRole.NONE
        return ScreenRole.of(type, display.flags and Display.FLAG_PRIVATE != 0, maker(display), inches(display), emulator(display))
    }

    /** In pixels, as the display is turned. */
    fun size(display: Display): Pair<Int, Int> = metrics(display).run { widthPixels to heightPixels }

    @Suppress("DEPRECATION") // its replacement, WindowMetrics, needs a window on the display
    private fun metrics(display: Display) = DisplayMetrics().also(display::getRealMetrics)

    private fun inches(display: Display): Double = metrics(display).run { ScreenRole.inches(widthPixels, heightPixels, xdpi, ydpi) }

    private val getType by lazy { runCatching { Display::class.java.getMethod("getType") }.getOrNull() }

    /** `Display.getType`, which Android lets apps call but keeps out of its documentation. */
    private fun type(display: Display): Int =
        (runCatching { getType?.invoke(display) }.getOrNull() as? Int)?.takeIf { it in ScreenRole.INTERNAL..ScreenRole.VIRTUAL } ?: ScreenRole.UNKNOWN

    private fun maker(display: Display): Boolean = Build.VERSION.SDK_INT >= Build.VERSION_CODES.S &&
        runCatching { display.deviceProductInfo }.getOrNull() != null // it throws on some devices

    private fun emulator(display: Display): Boolean = display.name.orEmpty().startsWith("Emulator") &&
        (Build.HARDWARE == "ranchu" || Build.HARDWARE == "goldfish" || "generic" in Build.FINGERPRINT)

    /** Every display in the log: a report of a TV that is not used needs what Android says of it. */
    fun log(dm: DisplayManager, why: String) {
        val lines = all(dm).joinToString("") { display ->
            val (width, height) = size(display)
            String.format(
                Locale.ROOT, "\n  display %d \"%s\" type %d, %dx%d at %.0f Hz, %.1f in, maker %b: %s",
                display.displayId, display.name, type(display), width, height, display.refreshRate, inches(display), maker(display), role(dm, display).words,
            )
        }
        Log.i(TAG, "displays ($why):$lines")
    }
}
