package org.calamansi.native3ds

import android.app.Service
import android.content.Context
import android.content.Intent
import android.os.Binder
import android.os.IBinder
import android.util.Log

/**
 * Starts the game's process and loads the runtime into it while the launcher still syncs saves, so the game's window
 * opens into a process that is ready. Runs in ":game" (AndroidManifest.xml).
 */
class GameWarmup : Service() {
    override fun onCreate() {
        super.onCreate()
        Thread({ System.loadLibrary("calamansi_native") }, "game warm-up").start()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        stopSelf(startId)
        return START_NOT_STICKY
    }

    override fun onBind(intent: Intent?): IBinder? = null

    companion object {
        fun start(context: Context) {
            try {
                context.startService(Intent(context, GameWarmup::class.java))
            } catch (e: IllegalStateException) {
                Log.w("CalamansiNative", "No warm-up from the background", e) // the game's window then starts the process
            }
        }
    }
}

/** In the launcher's process; the game binds to it while a build runs or a wireless room is open there, so the system keeps
 * that process too. */
class KeepAlive : Service() {
    override fun onBind(intent: Intent?): IBinder = Binder()
}
