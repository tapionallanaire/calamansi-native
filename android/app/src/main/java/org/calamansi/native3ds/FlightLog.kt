package org.calamansi.native3ds

import android.app.Activity
import android.app.Application
import android.content.ComponentCallbacks2
import android.content.Context
import android.content.res.Configuration
import android.hardware.display.DisplayManager
import android.os.Bundle
import android.os.PowerManager
import android.util.Log

/**
 * The running game's log of its last minutes (flight.rs): the runtime's own lines, a performance line each second, memory
 * and battery every 5 seconds and the app's events. It outlives any end of the game's process; LogExport saves it.
 */
object FlightLog {
    init {
        System.loadLibrary("calamansi_native")
    }

    private external fun nativeStart(path: String, header: String)
    private external fun nativeStop()
    private external fun nativeNote(text: String)
    private external fun nativeRead(path: String): String

    /** After GameSession.begin, before the runtime starts. */
    fun start(context: Context, header: String) = nativeStart(GameSession.ring(context).path, header)

    fun stop() = nativeStop()

    fun note(text: String) = nativeNote(text)

    /** One for logcat too, where the lines of a performance run are read. */
    private fun event(text: String) {
        Log.i("CalamansiNative", text)
        note(text)
    }

    fun read(path: String): String = nativeRead(path)

    /** Notes what happens to the game's activity and the device until it is destroyed, then lets go of every listener. */
    fun watch(activity: Activity) {
        val power = activity.getSystemService(PowerManager::class.java)
        val thermal = PowerManager.OnThermalStatusChangedListener { event("THERMAL status $it") }
        power?.addThermalStatusListener(activity.mainExecutor, thermal)

        val displays = activity.getSystemService(DisplayManager::class.java)
        val display = object : DisplayManager.DisplayListener {
            override fun onDisplayAdded(displayId: Int) = note("display $displayId added")
            override fun onDisplayRemoved(displayId: Int) = note("display $displayId removed")
            override fun onDisplayChanged(displayId: Int) {} // comes with every brightness step
        }
        displays?.registerDisplayListener(display, null)

        val memory = object : ComponentCallbacks2 {
            override fun onTrimMemory(level: Int) = event("MEMORY trim level $level")
            override fun onConfigurationChanged(newConfig: Configuration) {}

            @Deprecated("Deprecated in Java")
            override fun onLowMemory() = event("MEMORY low")
        }
        activity.registerComponentCallbacks(memory)

        activity.registerActivityLifecycleCallbacks(object : Application.ActivityLifecycleCallbacks {
            override fun onActivityCreated(a: Activity, state: Bundle?) = note("created")
            override fun onActivityStarted(a: Activity) = note("start")
            override fun onActivityResumed(a: Activity) = note("resume")
            override fun onActivityPaused(a: Activity) = note("pause")
            override fun onActivityStopped(a: Activity) = note("stop")
            override fun onActivitySaveInstanceState(a: Activity, out: Bundle) {}
            override fun onActivityDestroyed(a: Activity) {
                note("destroyed")
                power?.removeThermalStatusListener(thermal)
                displays?.unregisterDisplayListener(display)
                a.unregisterComponentCallbacks(memory)
                a.unregisterActivityLifecycleCallbacks(this)
            }
        })
    }

    /** The session's first lines: the device, the game and how it was started. No display names, they are their owner's. */
    fun header(activity: Activity, titleId: String, titleName: String, launch: String): String = buildString {
        append(LogExport.deviceLines(activity))
        append("game $titleId $titleName\n")
        append("launch $launch\n")
        for (d in activity.getSystemService(DisplayManager::class.java)?.displays.orEmpty()) {
            append("display ${d.displayId} ${d.mode.physicalWidth}x${d.mode.physicalHeight} at ${d.mode.refreshRate} Hz\n")
        }
    }
}
