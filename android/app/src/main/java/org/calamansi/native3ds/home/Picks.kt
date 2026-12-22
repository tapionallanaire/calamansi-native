package org.calamansi.native3ds.home

import android.Manifest
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.DocumentsContract
import android.provider.Settings
import androidx.activity.ComponentActivity
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContract
import androidx.activity.result.contract.ActivityResultContracts
import org.calamansi.native3ds.ui.Toasts
import java.io.File
import java.util.UUID

/** The system's file and folder pickers, from any screen and at any time, and the access to files that reading games by their path needs. */
object Picks {
    fun fits(act: Activity) = act is ComponentActivity

    /** [types] only sort what is offered: file managers label game files in many ways. */
    fun file(act: Activity, vararg types: String = arrayOf("*/*"), done: (Uri) -> Unit) =
        pick(act, ActivityResultContracts.OpenDocument(), arrayOf(*types)) { if (it != null) done(it) }

    fun folder(act: Activity, done: (Uri) -> Unit) = pick(act, ActivityResultContracts.OpenDocumentTree(), null) { if (it != null) done(it) }

    fun <I, O> pick(act: Activity, contract: ActivityResultContract<I, O>, input: I, done: (O) -> Unit) {
        if (act !is ComponentActivity) return
        var launcher: ActivityResultLauncher<I>? = null
        // a name of its own: under a fixed one, what was picked just before Android ended the app would be handed to the next question
        launcher = act.activityResultRegistry.register("pick_${UUID.randomUUID()}", contract) {
            launcher?.unregister()
            done(it)
        }
        try {
            launcher.launch(input)
        } catch (_: ActivityNotFoundException) {
            launcher.unregister()
            Toasts.makeText(act, "This device has no file picker.", 1).show()
        }
    }

    /** The path of a file or folder that was picked, null when it isn't on this device or one of its cards. */
    fun path(context: Context, uri: Uri): File? {
        if (uri.scheme == "file") return uri.path?.let(::File)?.takeIf { it.exists() }
        val id = runCatching {
            if (DocumentsContract.isTreeUri(uri)) DocumentsContract.getTreeDocumentId(uri) else DocumentsContract.getDocumentId(uri)
        }.getOrNull() ?: return null
        val file = pathOf(id) ?: runCatching {   // the picker's Recent and Downloads name a file by a number
            context.contentResolver.query(uri, arrayOf("_data"), null, null, null)?.use { c -> if (c.moveToFirst()) c.getString(0)?.let(::File) else null }
        }.getOrNull()
        return file?.takeIf { it.exists() }
    }

    /** "primary:Roms/3ds" and "1A2B-3C4D:Roms/3ds" as paths, null for an ID of another kind. */
    fun pathOf(id: String): File? {
        val at = id.substringBefore(':', "")
        val rest = id.substringAfter(':')
        return when {
            at == "raw" -> File(rest)
            at.equals("primary", ignoreCase = true) -> File("/storage/emulated/0", rest)
            Regex("[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}|[0-9A-Fa-f]{16}|[0-9a-f-]{36}").matches(at) -> File("/storage/$at", rest)
            else -> null
        }
    }

    // ---- access to files ----

    fun canRead(context: Context): Boolean =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) Environment.isExternalStorageManager()
        else context.checkSelfPermission(Manifest.permission.READ_EXTERNAL_STORAGE) == PackageManager.PERMISSION_GRANTED

    /** Asks for it. The answer is there when the activity is resumed. */
    fun askToRead(act: Activity) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
            // refused for good: Android shows no question any more, only its page of the app can change it
            val refused = asked && !act.shouldShowRequestPermissionRationale(Manifest.permission.READ_EXTERNAL_STORAGE)
            asked = true
            if (refused) act.startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.parse("package:${act.packageName}")))
            else act.requestPermissions(arrayOf(Manifest.permission.READ_EXTERNAL_STORAGE, Manifest.permission.WRITE_EXTERNAL_STORAGE), 1)
            return
        }
        try {
            act.startActivity(Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION, Uri.parse("package:${act.packageName}")))
        } catch (_: ActivityNotFoundException) {
            act.startActivity(Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION))
        }
    }

    private var asked = false
}
