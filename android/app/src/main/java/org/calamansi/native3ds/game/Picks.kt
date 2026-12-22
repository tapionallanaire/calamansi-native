package org.calamansi.native3ds.game

import android.app.Activity
import android.content.ActivityNotFoundException
import android.net.Uri
import android.os.SystemClock
import android.provider.DocumentsContract
import androidx.activity.ComponentActivity
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import java.io.File

/** Android's file picker, from any screen and at any time. */
internal object Picks {
    fun fits(act: Activity) = act is ComponentActivity

    /** [types] only sort what is offered: file managers label game files in many ways. */
    fun file(act: Activity, vararg types: String = arrayOf("*/*"), done: (Uri) -> Unit) {
        val host = act as? ComponentActivity ?: return
        var launcher: ActivityResultLauncher<Array<String>>? = null
        // a new name each time: Android keeps an answer that came while the app was closed for the next one that asks by the same
        launcher = host.activityResultRegistry.register("game page ${SystemClock.elapsedRealtimeNanos()}", ActivityResultContracts.OpenDocument()) { uri ->
            launcher?.unregister()
            if (uri != null) done(uri)
        }
        try {
            launcher.launch(arrayOf(*types))
        } catch (_: ActivityNotFoundException) {
            launcher.unregister()
            toast(act, "This device has no file picker.")
        }
    }

    /** Where the picked file is on the storage; null when only its contents can be read. */
    fun pathOf(uri: Uri): String? {
        if (uri.scheme == "file") return uri.path
        val id = runCatching { DocumentsContract.getDocumentId(uri) }.getOrNull() ?: return null
        return path(id)?.takeIf { File(it).isFile }
    }

    /** The path a document ID of Android's own storage stands for. */
    fun path(id: String): String? {
        val (volume, path) = id.split(":", limit = 2).takeIf { it.size == 2 } ?: return null
        return when (volume.lowercase()) {
            "primary" -> "/storage/emulated/0/$path"
            "raw" -> path // a download
            else -> "/storage/$volume/$path"
        }
    }
}
