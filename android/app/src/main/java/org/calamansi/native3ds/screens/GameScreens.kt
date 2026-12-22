package org.calamansi.native3ds.screens

import android.app.Activity
import android.app.Application
import android.app.Presentation
import android.content.Context
import android.content.SharedPreferences
import android.graphics.Color
import android.graphics.drawable.ColorDrawable
import android.hardware.display.DisplayManager
import android.os.Build
import android.os.Bundle
import android.util.Log
import android.view.Display
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import org.calamansi.native3ds.BottomDisplayHelper
import org.calamansi.native3ds.FrameGeneration
import org.calamansi.native3ds.NativeBridge
import org.calamansi.native3ds.SurfaceGeneration
import org.calamansi.native3ds.appPrefs
import org.calamansi.native3ds.settings.SettingsStore
import org.calamansi.native3ds.settings.SettingsTable
import org.calamansi.native3ds.ui.GameDisplays
import org.calamansi.native3ds.ui.RowAction
import org.calamansi.native3ds.ui.RunningGame
import org.calamansi.native3ds.ui.Seams
import org.calamansi.native3ds.ui.Sheet

private const val TAG = "CalamansiNative"

/** Native side: crates/ctr-android/src/screens.rs. */
internal object TvBridge {
    init {
        System.loadLibrary("calamansi_native")
    }

    /** [tv]: the slot whose surface is on a TV, -1 for none. [border]: the colour around the screens, 0xRRGGBB. */
    external fun nativeSetDisplays(tv: Int, border: Int)
}

/**
 * The displays of the running game. The game's activity stays on the device, with its buttons, its menus and the touch
 * screen in the player's hands, and the TV gets the top picture in a window of its own. A TV can come and go at any time.
 *
 * The native side draws on two surfaces: slot 0 sets the pace, slot 1 takes what it can. On a device with one screen the
 * TV is slot 1 and the activity's surface, slot 0, shows the touch screen. On one with two screens the second one is
 * slot 1 as ever, and the TV takes slot 0 from the activity, whose screen goes dark.
 */
object GameScreens : GameDisplays {
    private var game: Activity? = null
    private var displays: DisplayManager? = null
    private var prefs: SharedPreferences? = null
    private var started = false
    private var onTv = false
    private var picture: TvPicture? = null
    private var mainSurface: MainSurface? = null

    /** The TV's slot and the border's colour the game was last told. */
    private var told: Pair<Int, Int>? = null

    /** Whether the game uses the device's second screen, as it was set when the game started. */
    internal var usesSecondScreen = true
        private set

    override val ready = setOf(
        "dock_mode", "screen_gap", "custom_layout", "second_opacity", "border_colour", "cutout", "second_screen", "second_shows", "tv_play", "tv_touch",
    )

    override val actions = mapOf(
        "custom_layout" to RowAction { act, tid, changed -> CustomLayoutEditor(act, tid, changed).show() },
    )

    override fun docked() = onTv

    override fun attach(game: Activity) {
        detach()
        this.game = game
        val dm = game.getSystemService(DisplayManager::class.java)
        displays = dm
        val kept = appPrefs(game)
        prefs = kept
        val store = SettingsStore.of(game)
        usesSecondScreen = store.on("second_screen")
        useCutout(game, store.on("cutout"))
        Displays.log(dm, "a game starts")
        place()
        game.registerActivityLifecycleCallbacks(lifecycle)
        dm.registerDisplayListener(listener, null)
        kept.registerOnSharedPreferenceChangeListener(chosen)
    }

    override fun detach() {
        prefs?.unregisterOnSharedPreferenceChangeListener(chosen)
        displays?.unregisterDisplayListener(listener)
        game?.unregisterActivityLifecycleCallbacks(lifecycle)
        started = false
        takeAway()
        onTv = false
        told = null
        mainSurface = null
        game = null
        displays = null
        prefs = null
    }

    /** Puts the picture where it belongs now, and tells the game when the TV came or went. */
    private fun place() {
        val game = game ?: return
        val dm = displays ?: return
        val store = SettingsStore.of(game)
        val own = BottomDisplayHelper.displayOf(game)
        val tv = if (store.on("tv_play")) Displays.tv(dm, own?.displayId ?: Display.DEFAULT_DISPLAY) else null
        val slot = if (BottomDisplayHelper.secondDisplay(game, dm) != null) 0 else 1
        val shown = picture
        if (shown != null && (tv == null || !started || shown.display.displayId != tv.displayId || shown.slot != slot)) takeAway()
        if (tv != null && started && picture == null) show(game, tv, slot)
        // after the surfaces: until the device's own is back, the game has to know that it waits for one.
        // only a change, as each draws both screens anew and displays change often
        val now = (picture?.slot ?: -1) to store.number("border_colour")
        if (told != now) {
            told = now
            TvBridge.nativeSetDisplays(now.first, now.second)
        }
        val before = onTv
        onTv = tv != null || own != null && Displays.role(dm, own) == ScreenRole.TV
        if (started && onTv != before) (game as? RunningGame)?.settingChanged(null)
        if (started && onTv) tell(game)
    }

    private fun show(game: Activity, tv: Display, slot: Int) {
        val made = TvPicture(game, tv, slot)
        made.setOnDismissListener {
            // Android ends it when its display goes or changes
            if (picture === made) {
                picture = null
                made.gone()
                place()
            }
        }
        try {
            made.show()
        } catch (e: RuntimeException) { // it went meanwhile, or takes no window: the game goes on without it
            Log.w(TAG, "The picture could not be shown on display ${tv.displayId}", e)
            return
        }
        if (slot == 0) (mainSurface ?: MainSurface.of(game)?.also { mainSurface = it })?.dark(true)
        picture = made
        Log.i(TAG, "The top picture is on display ${tv.displayId} \"${tv.name}\", slot $slot")
    }

    private fun takeAway() {
        val shown = picture ?: return
        picture = null
        shown.dismiss()
        shown.gone()
    }

    private fun TvPicture.gone() {
        if (slot == 0) mainSurface?.takeBack()
    }

    /** Once: that a TV has picture settings of its own, and where they are. */
    private fun tell(game: Activity) {
        val prefs = prefs ?: return
        val running = game as? RunningGame ?: return
        if (prefs.getBoolean(TOLD, false) || !SettingsStore.of(game).docked(running.titleId())) return
        prefs.edit().putBoolean(TOLD, true).apply()
        game.window.decorView.post {
            if (game.isFinishing || game.isDestroyed) return@post
            Sheet(game).setTitle("Docked settings are in use")
                .setMessage("A game on a TV has picture settings of its own. Console mode chooses between them and the ones for handheld play.")
                .setPositiveButton("Show them") { _, _ -> Seams.inGame.openQuickMenu(game, SettingsTable.TAB_PICTURE) }
                .setNegativeButton("Close", null)
                .show()
        }
    }

    private const val TOLD = "tv_told"

    /** Without it the picture stays clear of the camera hole, also on Android 15, which draws every window behind it. */
    private fun useCutout(game: Activity, use: Boolean) {
        game.window.setBackgroundDrawable(ColorDrawable(Color.BLACK))
        if (use) {
            game.window.attributes = game.window.attributes.apply {
                layoutInDisplayCutoutMode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
                } else {
                    WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
                }
            }
        } else {
            game.findViewById<View>(android.R.id.content).setOnApplyWindowInsetsListener { view, insets ->
                val hole = insets.displayCutout
                view.setPadding(hole?.safeInsetLeft ?: 0, hole?.safeInsetTop ?: 0, hole?.safeInsetRight ?: 0, hole?.safeInsetBottom ?: 0)
                insets
            }
        }
    }

    private val chosen = SharedPreferences.OnSharedPreferenceChangeListener { _, key -> if (key == "tv_play" || key == "border_colour") place() }

    private val listener = object : DisplayManager.DisplayListener {
        override fun onDisplayAdded(displayId: Int) {
            displays?.let { Displays.log(it, "display $displayId came") }
            place()
        }

        override fun onDisplayRemoved(displayId: Int) = place()

        override fun onDisplayChanged(displayId: Int) = place()
    }

    private val lifecycle = object : Application.ActivityLifecycleCallbacks {
        override fun onActivityStarted(activity: Activity) {
            started = true
            place()
        }

        override fun onActivityStopped(activity: Activity) {
            started = false
            takeAway()
        }

        override fun onActivityCreated(activity: Activity, savedInstanceState: Bundle?) {}
        override fun onActivityResumed(activity: Activity) {}
        override fun onActivityPaused(activity: Activity) {}
        override fun onActivitySaveInstanceState(activity: Activity, outState: Bundle) {}
        override fun onActivityDestroyed(activity: Activity) {}
    }
}

/** The activity's own picture, slot 0, for while a TV has it and for after. */
private class MainSurface(private val view: SurfaceView) : SurfaceHolder.Callback {
    private val cover = View(view.context).apply {
        setBackgroundColor(Color.BLACK)
        isClickable = true // a touch on the dark screen is for nobody
        importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    /** 0 while the activity answers for its surface itself: once a TV had the slot, its own number is too old to count. */
    private var generation = 0

    fun dark(on: Boolean) {
        val parent = view.parent as? ViewGroup ?: return
        parent.removeView(cover)
        // right over the picture, so what the game shows over it stays in sight
        if (on) parent.addView(cover, parent.indexOfChild(view) + 1, ViewGroup.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
    }

    fun takeBack() {
        dark(false)
        if (generation == 0) view.holder.addCallback(this)
        generation = SurfaceGeneration.next()
        val size = view.holder.surfaceFrame
        if (view.holder.surface.isValid) NativeBridge.nativeSetSurface(0, generation, view.holder.surface, size.width(), size.height())
    }

    override fun surfaceCreated(holder: SurfaceHolder) {}

    // while the TV has the slot these come with a number older than its own and change nothing
    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) =
        NativeBridge.nativeSetSurface(0, generation, holder.surface, width, height)

    override fun surfaceDestroyed(holder: SurfaceHolder) = NativeBridge.nativeSetSurface(0, generation, null, 0, 0)

    companion object {
        /** The first surface of the activity is the game's. */
        fun of(game: Activity): MainSurface? = find(game.window.decorView)?.let(::MainSurface)

        private fun find(view: View): SurfaceView? = when (view) {
            is SurfaceView -> view
            is ViewGroup -> (0 until view.childCount).firstNotNullOfOrNull { find(view.getChildAt(it)) }
            else -> null
        }
    }
}

/** The window on the TV: the picture and nothing else. The keys stay with the activity. */
private class TvPicture(private val game: Activity, display: Display, val slot: Int) : Presentation(game, display) {
    private val generation = SurfaceGeneration.next()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val window = window ?: return
        window.addFlags(WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        window.setBackgroundDrawable(ColorDrawable(Color.BLACK))
        // a TV's game mode: what it does to the picture otherwise costs a few frames of delay
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) window.setPreferMinimalPostProcessing(true)
        val titleId = (game as? RunningGame)?.titleId().orEmpty()
        val view = SurfaceView(context)
        val (width, height) = Displays.size(display).let { (width, height) -> ScreenRole.tvPicture(width, height) }
        if (width > 0 && height > 0) view.holder.setFixedSize(width, height)
        view.holder.addCallback(object : SurfaceHolder.Callback {
            override fun surfaceCreated(holder: SurfaceHolder) {}

            override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
                FrameGeneration.preferPanel(context, titleId, window, display, holder.surface)
                NativeBridge.nativeSetSurface(slot, generation, holder.surface, width, height)
            }

            override fun surfaceDestroyed(holder: SurfaceHolder) = NativeBridge.nativeSetSurface(slot, generation, null, 0, 0)
        })
        setContentView(view)
    }
}
