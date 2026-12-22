package org.calamansi.native3ds

import android.app.Activity
import android.app.Dialog
import android.app.Presentation
import android.content.Context
import android.database.ContentObserver
import android.graphics.Color
import android.hardware.display.DisplayManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.util.Log
import android.view.Display
import android.view.Gravity
import android.view.KeyEvent
import android.view.View
import android.view.Window
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.TextView

/**
 * Peanuts-Native-style second-display helpers for dual-screen handhelds (AYN Thor Screen-2):
 *  - Excludes phantom secondary displays that share the primary display's name (Odin 2's fake HDMI bridge).
 *  - Syncs Screen-2 brightness with Android's system brightness using config_screenBrightnessSettingMaximum.
 *  - Provides an OLED-safe "Screens Off" blackout across both displays while long on-device builds run.
 */
object BottomDisplayHelper {
    private const val TAG = "CalamansiNative"

    /**
     * Asks for the display mode nearest 60 Hz at the current resolution while a game shows, so every
     * 59.83 Hz 3DS frame gets one refresh. The Thor's 120 Hz mode really runs at 117.86 Hz: two refreshes
     * (16.97 ms) are slower than a 3DS frame (16.71 ms), and frames landed one or three refreshes apart.
     * An app's mode request outranks the system's minimum refresh rate setting.
     */
    fun preferSixtyHz(window: Window, display: Display?) {
        val cur = display?.mode ?: return
        val mode = display.supportedModes
            .filter { it.physicalWidth == cur.physicalWidth && it.physicalHeight == cur.physicalHeight }
            .minByOrNull { kotlin.math.abs(it.refreshRate - 60f) } ?: return
        window.attributes = window.attributes.apply { preferredDisplayModeId = mode.modeId }
    }

    /** Tells SurfaceFlinger a game surface shows 3DS frames, so it keeps that panel in its 60 Hz mode. */
    fun voteThreeDsFrameRate(surface: android.view.Surface) {
        if (android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.R && surface.isValid) {
            surface.setFrameRate(59.8312f, android.view.Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE)
        }
    }

    fun allDisplays(dm: DisplayManager): Collection<Display> {
        val map = LinkedHashMap<Int, Display>()
        for (d in dm.getDisplays(DisplayManager.DISPLAY_CATEGORY_PRESENTATION)) map[d.displayId] = d
        for (d in dm.displays) map[d.displayId] = d
        return map.values
    }

    /** The display [activity] is on. */
    @Suppress("DEPRECATION") // Activity.getDisplay came with Android 11
    fun displayOf(activity: Activity): Display? =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) activity.display else activity.windowManager.defaultDisplay

    /**
     * Returns the first valid secondary display that is not the activity's own display and does not share
     * the primary display's name (matching Peanuts Native's Companion.secondDisplay).
     */
    fun secondDisplay(activity: Activity, dm: DisplayManager): Display? {
        val mine = displayOf(activity)
        val ownId = mine?.displayId ?: Display.DEFAULT_DISPLAY
        val ownName = mine?.name
        for (d in allDisplays(dm)) {
            if (d.displayId == ownId || d.displayId == Display.DEFAULT_DISPLAY || !d.isValid) continue
            if (ownName != null && ownName == d.name) {
                Log.i(TAG, "Ignoring display ${d.displayId} \"${d.name}\" (matches primary display name)")
                continue
            }
            return d
        }
        return null
    }

    /**
     * Keeps a Presentation window's brightness locked to Android's system brightness setting
     * (never pinning Screen-2 at 100% when the primary panel dims), with optional OLED dim override.
     */
    class BrightnessFollower(
        private val context: Context,
        private val window: Window?,
    ) {
        private val ui = Handler(Looper.getMainLooper())
        private var observer: ContentObserver? = null
        @Volatile var dimmed: Boolean = false
            private set

        fun attach() {
            applyCurrent()
            if (observer != null) return
            val obs = object : ContentObserver(ui) {
                override fun onChange(selfChange: Boolean) {
                    applyCurrent()
                }
            }
            observer = obs
            try {
                val cr = context.contentResolver
                cr.registerContentObserver(Settings.System.getUriFor(Settings.System.SCREEN_BRIGHTNESS), false, obs)
                cr.registerContentObserver(Settings.System.getUriFor(Settings.System.SCREEN_BRIGHTNESS_MODE), false, obs)
            } catch (e: RuntimeException) {
                Log.w(TAG, "BrightnessFollower: cannot watch system brightness: ${e.message}")
            }
        }

        fun setDimmed(dim: Boolean) {
            dimmed = dim
            applyCurrent()
        }

        fun detach() {
            observer?.let {
                try {
                    context.contentResolver.unregisterContentObserver(it)
                } catch (_: RuntimeException) {
                }
            }
            observer = null
        }

        fun applyCurrent() {
            val w = window ?: return
            val target = if (dimmed) WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_OFF else systemBrightness()
            val lp = w.attributes
            if (lp.screenBrightness != target) {
                lp.screenBrightness = target
                w.attributes = lp
            }
        }

        private fun systemBrightness(): Float {
            return try {
                val cr = context.contentResolver
                val mode = Settings.System.getInt(cr, Settings.System.SCREEN_BRIGHTNESS_MODE, 0)
                if (mode == Settings.System.SCREEN_BRIGHTNESS_MODE_AUTOMATIC) {
                    return WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_NONE
                }
                val raw = Settings.System.getInt(cr, Settings.System.SCREEN_BRIGHTNESS, -1)
                if (raw < 0) return WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_NONE
                (raw / brightnessMax().toFloat()).coerceIn(0.01f, 1f)
            } catch (_: RuntimeException) {
                WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_NONE
            }
        }

        private fun brightnessMax(): Int {
            return try {
                val res = android.content.res.Resources.getSystem()
                val id = res.getIdentifier("config_screenBrightnessSettingMaximum", "integer", "android")
                if (id != 0) res.getInteger(id).coerceAtLeast(1) else 255
            } catch (_: RuntimeException) {
                255
            }
        }
    }

    /**
     * Peanuts-Native-style OLED blackout overlay during long on-device builds: covers every display
     * with pure black at BRIGHTNESS_OVERRIDE_OFF while keeping the CPU awake. Tap or press any button to wake.
     */
    object ScreensOffOverlay {
        private val shown = mutableListOf<Dialog>()

        fun isOn(): Boolean = shown.isNotEmpty()

        fun show(activity: Activity) {
            if (isOn() || activity.isFinishing || activity.isDestroyed) return
            val own = Dialog(activity, android.R.style.Theme_Black_NoTitleBar_Fullscreen)
            cover(own, hint = true)
            shown.add(own)

            val dm = activity.getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager ?: return
            val ownId = activity.display?.displayId ?: Display.DEFAULT_DISPLAY
            for (d in allDisplays(dm)) {
                if (d.displayId == ownId || !d.isValid) continue
                try {
                    val p = Presentation(activity, d, android.R.style.Theme_Black_NoTitleBar_Fullscreen)
                    cover(p, hint = false)
                    shown.add(p)
                } catch (e: RuntimeException) {
                    Log.w(TAG, "ScreensOffOverlay: display ${d.displayId}: ${e.message}")
                }
            }
        }

        fun hide() {
            if (shown.isEmpty()) return
            val copy = shown.toList()
            shown.clear()
            for (d in copy) {
                try {
                    d.dismiss()
                } catch (_: RuntimeException) {
                }
            }
        }

        private fun cover(dialog: Dialog, hint: Boolean) {
            val root = FrameLayout(dialog.context).apply {
                setBackgroundColor(Color.BLACK)
                isFocusable = true
                setOnClickListener { hide() }
                setOnKeyListener { _, _, ev ->
                    if (ev.action == KeyEvent.ACTION_UP) hide()
                    true
                }
            }
            if (hint) {
                val tv = TextView(dialog.context).apply {
                    text = "Build continues in background. Tap either screen or press any button to wake."
                    setTextColor(0xFF8A8A8A.toInt())
                    textSize = 15f
                    gravity = Gravity.CENTER
                    setPadding(32, 32, 32, 32)
                }
                root.addView(tv, FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT))
                Handler(Looper.getMainLooper()).postDelayed(
                    {
                        tv.animate().alpha(0f).setDuration(600L).withEndAction { tv.visibility = View.GONE }.start()
                    },
                    3000L,
                )
            }
            dialog.setContentView(root)
            dialog.setCancelable(true)
            dialog.setOnCancelListener { hide() }
            dialog.window?.let { w ->
                val lp = w.attributes
                lp.screenBrightness = WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_OFF
                lp.buttonBrightness = WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_OFF
                w.attributes = lp
                w.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON or WindowManager.LayoutParams.FLAG_FULLSCREEN)
                w.setLayout(WindowManager.LayoutParams.MATCH_PARENT, WindowManager.LayoutParams.MATCH_PARENT)
                @Suppress("DEPRECATION")
                w.decorView.systemUiVisibility = (
                    View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                        or View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                        or View.SYSTEM_UI_FLAG_FULLSCREEN
                        or View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
                        or View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                        or View.SYSTEM_UI_FLAG_LOW_PROFILE
                    )
            }
            try {
                dialog.show()
                root.requestFocus()
            } catch (e: RuntimeException) {
                Log.w(TAG, "ScreensOffOverlay show failed: ${e.message}")
            }
        }
    }
}
