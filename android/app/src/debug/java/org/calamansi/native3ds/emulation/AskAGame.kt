package org.calamansi.native3ds.emulation

import android.annotation.SuppressLint
import android.app.Activity
import android.app.Application
import android.content.BroadcastReceiver
import android.content.ContentProvider
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.net.Uri
import android.os.Build
import android.os.Bundle
import org.calamansi.native3ds.GameActivity
import org.calamansi.native3ds.GameKeyboard
import org.calamansi.native3ds.PhoneCapture
import org.calamansi.native3ds.settings.Way
import org.json.JSONObject

/**
 * Debug builds only: has the game that runs show what games rarely ask for. It is not told the answers.
 *
 *     am broadcast -a org.calamansi.native3ds.ASK -e ask '{"ask":"mii","cancel":true,"names":["Standard Mii","Cal"]}'
 *
 * "ask" is as in EmulationAsks, or "keyboard" with what `nativeGetKeyboardPromptJson` has, or "captures" for the permissions.
 */
class AskAGame : ContentProvider() {
    private var game: GameActivity? = null
    private var asks: Pair<GameActivity, EmulationAsks>? = null
    private val nobody = object : EmulationAsks.Host {
        override fun starting(says: String) {}
        override fun rate(rate: Float) {}
        override fun recorded() {}
    }

    @SuppressLint("UnspecifiedRegisterReceiverFlag") // before Android 13 there is none
    override fun onCreate(): Boolean {
        val app = requireNotNull(context).applicationContext as Application
        app.registerActivityLifecycleCallbacks(object : Application.ActivityLifecycleCallbacks {
            override fun onActivityResumed(activity: Activity) {
                if (activity is GameActivity) game = activity
            }

            override fun onActivityDestroyed(activity: Activity) {
                if (activity === game) game = null
                if (activity === asks?.first) asks = null
            }

            override fun onActivityCreated(activity: Activity, saved: Bundle?) {}
            override fun onActivityStarted(activity: Activity) {}
            override fun onActivityPaused(activity: Activity) {}
            override fun onActivityStopped(activity: Activity) {}
            override fun onActivitySaveInstanceState(activity: Activity, out: Bundle) {}
        })
        val asked = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                val act = game ?: return
                val ask = JSONObject(intent.getStringExtra("ask") ?: return)
                when (ask.getString("ask")) {
                    "keyboard" -> GameKeyboard(act).show(ask)
                    "captures" -> PhoneCapture(act, Way.EMULATION).poll(3)
                    else -> (asks?.takeIf { it.first === act } ?: (act to EmulationAsks(act, nobody)).also { asks = it }).second.show(ask)
                }
            }
        }
        val filter = IntentFilter("org.calamansi.native3ds.ASK")
        if (Build.VERSION.SDK_INT >= 33) app.registerReceiver(asked, filter, Context.RECEIVER_EXPORTED) else app.registerReceiver(asked, filter)
        return true
    }

    override fun query(uri: Uri, projection: Array<out String>?, selection: String?, args: Array<out String>?, order: String?) = null
    override fun getType(uri: Uri): String? = null
    override fun insert(uri: Uri, values: ContentValues?): Uri? = null
    override fun delete(uri: Uri, selection: String?, args: Array<out String>?) = 0
    override fun update(uri: Uri, values: ContentValues?, selection: String?, args: Array<out String>?) = 0
}
