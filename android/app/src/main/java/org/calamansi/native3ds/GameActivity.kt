package org.calamansi.native3ds

import android.app.AlertDialog
import android.app.Presentation
import android.content.Context
import android.graphics.Color
import android.hardware.display.DisplayManager
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.Display
import android.view.Gravity
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.TextView
import android.widget.Toast
import androidx.appcompat.app.AppCompatActivity
import org.json.JSONObject
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

/**
 * Dual-screen native AArch64 + direct 3x Vulkan swapchain game host (zero CPU readback).
 */
class GameActivity : AppCompatActivity() {

    companion object {
        private const val TAG = "CalamansiNative"
    }

    private val running = AtomicBoolean(false)
    private val paused = AtomicBoolean(false)
    private val buttonsMask = AtomicInteger(0)
    @Volatile private var stickX = 0f
    @Volatile private var stickY = 0f
    @Volatile private var cstickX = 0f
    @Volatile private var cstickY = 0f
    @Volatile private var touchPressed = false
    @Volatile private var touchX = 0
    @Volatile private var touchY = 0

    private var resScale = 3
    private var swapScreens = false
    private var gameThread: Thread? = null
    private var hudView: TextView? = null
    private var bottomPresentation: BottomScreenPresentation? = null
    private val uiHandler = Handler(Looper.getMainLooper())
    private var hudTickCount = 0

    private val hudUpdater = object : Runnable {
        override fun run() {
            if (!running.get()) return
            val json = NativeBridge.nativeGetStatsJson()
            try {
                val obj = JSONObject(json)
                val fps = obj.optDouble("fps", 0.0)
                val scale = obj.optInt("res_scale", resScale)
                val aotPct = obj.optDouble("aot_ratio_pct", 0.0)
                val draws = obj.optLong("gpu_draws", 0L)
                val presents = obj.optLong("gpu_direct_presents", 0L)
                val pipes = obj.optInt("pipelines_cached", 0)
                hudView?.text = String.format(
                    "%.1f FPS • %dx Vulkan • AOT %.1f%%",
                    fps, scale, aotPct
                )
                hudTickCount++
                if (hudTickCount % 2 == 0) {
                    Log.i(
                        TAG,
                        String.format(
                            "PERF fps=%.1f scale=%dx aot=%.2f%% draws=%d direct_presents=%d pipes=%d backend=%s",
                            fps, scale, aotPct, draws, presents, pipes,
                            obj.optString("backend_label", "")
                        )
                    )
                }
            } catch (_: Exception) {
            }
            uiHandler.postDelayed(this, 1000L)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        hideSystemBars()

        val buildDir = intent.getStringExtra("build_dir") ?: ""
        val saveRoot = intent.getStringExtra("save_root") ?: ""
        val customDriver = intent.getStringExtra("custom_driver") ?: ""
        val bundledKeys = intent.getStringExtra("bundled_keys") ?: ""
        resScale = intent.getIntExtra("res_scale", 3).coerceIn(1, 4)
        swapScreens = intent.getBooleanExtra("swap_screens", false)

        val startJson = NativeBridge.nativeStartSession(
            buildDir,
            saveRoot,
            customDriver,
            resScale,
            swapScreens,
            bundledKeys,
        )
        val startObj = try { JSONObject(startJson) } catch (_: Exception) { null }
        val err = startObj?.optString("error", "") ?: ""
        if (err.isNotBlank()) {
            Toast.makeText(this, "Launch failed: $err", Toast.LENGTH_LONG).show()
            finish()
            return
        }
        Log.i(TAG, "Started native session: $startJson")

        val root = FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
        }

        val topSurface = SurfaceView(this).apply {
            holder.addCallback(object : SurfaceHolder.Callback {
                override fun surfaceCreated(holder: SurfaceHolder) {}
                override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
                    NativeBridge.nativeSetSurface(0, holder.surface, width, height)
                }
                override fun surfaceDestroyed(holder: SurfaceHolder) {
                    NativeBridge.nativeSetSurface(0, null, 0, 0)
                }
            })
            // Fallback touch forwarding when running on a single-screen device
            setOnTouchListener { v, ev ->
                if (bottomPresentation == null) {
                    handleTouchEvent(v.width, v.height, ev)
                }
                true
            }
        }
        root.addView(topSurface)

        hudView = TextView(this).apply {
            text = "${resScale}x Vulkan • Native AOT"
            setTextColor(Color.parseColor("#E2E8F0"))
            setBackgroundColor(Color.parseColor("#88000000"))
            textSize = 11f
            setPadding(16, 6, 16, 6)
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.START,
            ).apply {
                topMargin = 10
                leftMargin = 12
            }
            setOnClickListener { showPauseMenu() }
        }
        root.addView(hudView)
        setContentView(root)

        attachSecondaryDisplayIfPresent()

        running.set(true)
        gameThread = Thread({
            android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_URGENT_DISPLAY)
            while (running.get()) {
                if (paused.get()) {
                    try { Thread.sleep(16) } catch (_: InterruptedException) {}
                    continue
                }
                val t0 = System.nanoTime()
                NativeBridge.nativeStepFrame(
                    buttonsMask.get(),
                    stickX,
                    stickY,
                    cstickX,
                    cstickY,
                    touchPressed,
                    touchX,
                    touchY,
                )
                // Gentle safety cap in case swapchain isn't attached yet (FIFO paces automatically once attached)
                val dtMs = (System.nanoTime() - t0) / 1_000_000L
                if (dtMs < 14L) {
                    try { Thread.sleep(14L - dtMs) } catch (_: InterruptedException) {}
                }
            }
        }, "CalamansiNativeLoop").apply { start() }

        uiHandler.postDelayed(hudUpdater, 1000L)
    }

    private fun attachSecondaryDisplayIfPresent() {
        val dm = getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager ?: return
        val presDisplays = dm.getDisplays(DisplayManager.DISPLAY_CATEGORY_PRESENTATION)
        val secondary = presDisplays.firstOrNull { it.displayId != Display.DEFAULT_DISPLAY }
            ?: dm.displays.firstOrNull { it.displayId != Display.DEFAULT_DISPLAY }
        if (secondary != null) {
            try {
                bottomPresentation = BottomScreenPresentation(this, secondary).apply { show() }
                Log.i(TAG, "Attached secondary Thor display id=${secondary.displayId}")
            } catch (e: Exception) {
                Log.w(TAG, "Secondary presentation attach failed: ${e.message}")
            }
        }
    }

    private fun handleTouchEvent(viewW: Int, viewH: Int, ev: MotionEvent) {
        when (ev.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_MOVE -> {
                if (viewW > 0 && viewH > 0) {
                    // Map inside 4:3 letterboxed bottom display area
                    val dstAspect = viewW.toFloat() / viewH.toFloat()
                    val srcAspect = 320f / 240f
                    val (rx0, ry0, rw, rh) = if (dstAspect > srcAspect) {
                        val w = viewH * srcAspect
                        arrayOf((viewW - w) * 0.5f, 0f, w, viewH.toFloat())
                    } else {
                        val h = viewW / srcAspect
                        arrayOf(0f, (viewH - h) * 0.5f, viewW.toFloat(), h)
                    }
                    val nx = ((ev.x - rx0) / rw).coerceIn(0f, 1f)
                    val ny = ((ev.y - ry0) / rh).coerceIn(0f, 1f)
                    touchX = (nx * 319f).toInt().coerceIn(0, 319)
                    touchY = (ny * 239f).toInt().coerceIn(0, 239)
                    touchPressed = true
                }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                touchPressed = false
            }
        }
    }

    private inner class BottomScreenPresentation(ctx: Context, display: Display) : Presentation(ctx, display) {
        override fun onCreate(savedInstanceState: Bundle?) {
            super.onCreate(savedInstanceState)
            val sv = SurfaceView(context).apply {
                holder.addCallback(object : SurfaceHolder.Callback {
                    override fun surfaceCreated(holder: SurfaceHolder) {}
                    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
                        NativeBridge.nativeSetSurface(1, holder.surface, width, height)
                    }
                    override fun surfaceDestroyed(holder: SurfaceHolder) {
                        NativeBridge.nativeSetSurface(1, null, 0, 0)
                    }
                })
                setOnTouchListener { v, ev ->
                    handleTouchEvent(v.width, v.height, ev)
                    true
                }
            }
            setContentView(sv)
        }
    }

    private fun mapKeyToBit(keyCode: Int): Int? = when (keyCode) {
        KeyEvent.KEYCODE_BUTTON_B, KeyEvent.KEYCODE_ENTER -> 0        // 3DS A (Nintendo east face)
        KeyEvent.KEYCODE_BUTTON_A -> 1                                // 3DS B (Nintendo south face)
        KeyEvent.KEYCODE_BUTTON_SELECT -> 2
        KeyEvent.KEYCODE_BUTTON_START -> 3
        KeyEvent.KEYCODE_DPAD_RIGHT -> 4
        KeyEvent.KEYCODE_DPAD_LEFT -> 5
        KeyEvent.KEYCODE_DPAD_UP -> 6
        KeyEvent.KEYCODE_DPAD_DOWN -> 7
        KeyEvent.KEYCODE_BUTTON_R1 -> 8
        KeyEvent.KEYCODE_BUTTON_L1 -> 9
        KeyEvent.KEYCODE_BUTTON_Y -> 10                               // 3DS X
        KeyEvent.KEYCODE_BUTTON_X -> 11                               // 3DS Y
        KeyEvent.KEYCODE_BUTTON_L2 -> 14
        KeyEvent.KEYCODE_BUTTON_R2 -> 15
        else -> null
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent?): Boolean {
        if (keyCode == KeyEvent.KEYCODE_BACK || keyCode == KeyEvent.KEYCODE_ESCAPE) {
            showPauseMenu()
            return true
        }
        val bit = mapKeyToBit(keyCode)
        if (bit != null) {
            buttonsMask.set(buttonsMask.get() or (1 shl bit))
            return true
        }
        return super.onKeyDown(keyCode, event)
    }

    override fun onKeyUp(keyCode: Int, event: KeyEvent?): Boolean {
        val bit = mapKeyToBit(keyCode)
        if (bit != null) {
            buttonsMask.set(buttonsMask.get() and (1 shl bit).inv())
            return true
        }
        return super.onKeyUp(keyCode, event)
    }

    override fun onGenericMotionEvent(event: MotionEvent?): Boolean {
        if (event != null && (event.source and InputDevice.SOURCE_JOYSTICK) != 0) {
            val lx = event.getAxisValue(MotionEvent.AXIS_X)
            val ly = event.getAxisValue(MotionEvent.AXIS_Y)
            stickX = if (kotlin.math.abs(lx) > 0.12f) lx else 0f
            stickY = if (kotlin.math.abs(ly) > 0.12f) ly else 0f
            val rx = event.getAxisValue(MotionEvent.AXIS_Z)
            val ry = event.getAxisValue(MotionEvent.AXIS_RZ)
            cstickX = if (kotlin.math.abs(rx) > 0.12f) rx else 0f
            cstickY = if (kotlin.math.abs(ry) > 0.12f) ry else 0f

            val hx = event.getAxisValue(MotionEvent.AXIS_HAT_X)
            val hy = event.getAxisValue(MotionEvent.AXIS_HAT_Y)
            var m = buttonsMask.get() and ((1 shl 4) or (1 shl 5) or (1 shl 6) or (1 shl 7)).inv()
            if (hx > 0.5f) m = m or (1 shl 4)
            if (hx < -0.5f) m = m or (1 shl 5)
            if (hy < -0.5f) m = m or (1 shl 6)
            if (hy > 0.5f) m = m or (1 shl 7)
            buttonsMask.set(m)
            return true
        }
        return super.onGenericMotionEvent(event)
    }

    private fun showPauseMenu() {
        paused.set(true)
        val items = arrayOf(
            "Resume",
            "Resolution: 1x (400×240)",
            "Resolution: 2x (800×480)",
            "Resolution: 3x (1200×720) — Recommended",
            "Resolution: 4x (1600×960)",
            if (swapScreens) "Swap Screens: ON -> OFF" else "Swap Screens: OFF -> ON",
            "Exit to Launcher",
        )
        AlertDialog.Builder(this)
            .setTitle("Calamansi Native (${resScale}x)")
            .setItems(items) { _, which ->
                when (which) {
                    1, 2, 3, 4 -> {
                        resScale = which
                        NativeBridge.nativeSetResScale(resScale)
                        paused.set(false)
                    }
                    5 -> {
                        swapScreens = !swapScreens
                        NativeBridge.nativeSetSwapScreens(swapScreens)
                        paused.set(false)
                    }
                    6 -> finish()
                    else -> paused.set(false)
                }
            }
            .setOnCancelListener { paused.set(false) }
            .show()
    }

    private fun hideSystemBars() {
        @Suppress("DEPRECATION")
        window.decorView.systemUiVisibility = (
            View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                or View.SYSTEM_UI_FLAG_FULLSCREEN
                or View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                or View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                or View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
                or View.SYSTEM_UI_FLAG_LAYOUT_STABLE
        )
    }

    override fun onDestroy() {
        uiHandler.removeCallbacks(hudUpdater)
        running.set(false)
        try { gameThread?.join(1500) } catch (_: InterruptedException) {}
        bottomPresentation?.dismiss()
        bottomPresentation = null
        NativeBridge.nativeStopSession()
        super.onDestroy()
    }
}
