package org.calamansi.native3ds

import android.content.Context
import android.content.Intent
import android.content.pm.ShortcutInfo
import android.content.pm.ShortcutManager
import android.graphics.Bitmap
import android.graphics.drawable.Icon
import android.net.Uri
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.io.IOException

/** Starting games from outside the launcher: icons on the home screen, and launch files for frontends (LaunchLink). */
object FrontendFiles {
    private const val ICON_PX = 192
    private const val COMPONENT = BuildConfig.APPLICATION_ID + "/org.calamansi.native3ds.MainActivity"
    private const val ARGUMENTS = "-n $COMPONENT\n-a android.intent.action.VIEW\n-d {file.uri}\n--grant-read-uri-permission\n"
    private const val HELP_HEAD = "Calamansi Native launch files\n\n"
    const val HELP = HELP_HEAD +
        "Point your frontend at the Games folder. Each .c3ds file starts a game that is already built in Calamansi " +
        "Native, with its settings and saves. They hold a title ID, no game data. Export again to add new games.\n\n" +
        "Cocoon: add the custom player in Cocoon-Calamansi-Native.json. It also accepts your own .3ds, .cci and .cxi files.\n\n" +
        "Other frontends (iiSU: use %ROM_URI% for the address):\n" +
        "am start -n $COMPONENT -a android.intent.action.VIEW -d <content:// address of the file> --grant-read-uri-permission\n" +
        "or, without a file: am start -a android.intent.action.VIEW -d ${LaunchLink.SCHEME}://game/<title ID>\n"

    /** Asks the home screen to pin an icon that starts the game. Says what happened. */
    fun pin(context: Context, titleId: String, name: String): String {
        val shortcuts = context.getSystemService(ShortcutManager::class.java)
        if (shortcuts == null || !shortcuts.isRequestPinShortcutSupported) return "This home screen can't add icons for apps."
        val art = SmdhIconExtractor.getCached(context, titleId)
        val icon = if (art != null) Icon.createWithBitmap(Bitmap.createScaledBitmap(art, ICON_PX, ICON_PX, true))
        else Icon.createWithResource(context, R.mipmap.ic_launcher)
        val info = ShortcutInfo.Builder(context, "game-$titleId").setShortLabel(name).setLongLabel(name).setIcon(icon)
            .setIntent(Intent(Intent.ACTION_VIEW, LaunchLink.uri(titleId)).setClass(context, MainActivity::class.java))
            .build()
        return try {
            if (shortcuts.pinnedShortcuts.any { it.id == info.id }) {
                shortcuts.updateShortcuts(listOf(info))
                "$name already has an icon on the home screen."
            } else if (shortcuts.requestPinShortcut(info, null)) "The home screen asks where to put the icon."
            else "The home screen didn't take the icon."
        } catch (e: IllegalStateException) {
            Log.w("CalamansiNative", "Pinning $titleId", e)
            "The home screen didn't take the icon."
        }
    }

    fun fileName(name: String, titleId: String): String {
        val safe = name.replace(Regex("[\\p{Cntrl}\\\\/:*?\"<>|]"), " ").replace(Regex("\\s+"), " ").trim().take(80).trim()
        return "${safe.ifEmpty { "Game" }} [$titleId].c3ds"
    }

    /** A custom player in the platform format Cocoon publishes. */
    fun cocoonConfig(): String {
        val platform = JSONObject()
            .put("name", "${BuildConfig.APP_NAME} (Nintendo 3DS)").put("uniqueId", if (BuildConfig.TEST_BUILD) "calamansi-native-test.n3ds" else "calamansi-native.n3ds").put("shortname", "n3ds")
            .put("description", "Starts games built in Calamansi Native")
            .put("acceptedFilenameRegex", "^(?!(?:\\._|\\.).*).*\\.(?:c3ds|3ds|cci|cxi)$")
            .put("scraperSourceList", JSONArray().put("LIBRETRO:Nintendo - Nintendo 3DS"))
            .put("boxArtAspectRatioId", 0).put("useCustomBoxArtAspectRatio", true).put("customBoxArtAspectRatio", "8:7")
            .put("screenAspectRatioId", 0).put("useCustomScreenAspectRatio", false).put("customScreenAspectRatio", JSONObject.NULL)
            .put("retroAchievementsConsoleIdList", JSONArray()).put("extra", "")
        val player = JSONObject()
            .put("name", BuildConfig.APP_NAME).put("uniqueId", "3ds." + BuildConfig.APPLICATION_ID)
            .put("description", "Starts a game built in Calamansi Native from its .c3ds launch file or your own dump.")
            .put("acceptedFilenameRegex", "(?i)^.*\\.(?:c3ds|3ds|cci|cxi)$").put("amStartArguments", ARGUMENTS)
            .put("killPackageProcesses", false).put("killPackageProcessesWarning", true).put("extra", "")
        return JSONObject().put("databaseVersion", 14).put("revisionNumber", 1).put("platform", platform)
            .put("playerList", JSONArray().put(player)).toString(2)
    }

    /** Writes a launch file per game ([titles]: title ID to name) under the folder the player picked. Blocking. */
    @Throws(IOException::class)
    fun export(context: Context, tree: Uri, titles: Map<String, String>) {
        val picked = DocumentsContract.buildDocumentUriUsingTree(tree, DocumentsContract.getTreeDocumentId(tree))
        val root = child(context, picked, "Calamansi Native", Document.MIME_TYPE_DIR)
        val games = child(context, root, "Games", Document.MIME_TYPE_DIR)
        for ((id, name) in titles) write(context, games, fileName(name, id), LaunchLink.fileFor(id), LaunchLink.FILE_MAGIC)
        write(context, root, "Cocoon-Calamansi-Native.json", cocoonConfig().toByteArray(), "{\n  \"databaseVersion\"")
        write(context, root, "README.txt", HELP.toByteArray(), HELP_HEAD)
    }

    private fun child(context: Context, parent: Uri, name: String, mime: String): Uri {
        val list = DocumentsContract.buildChildDocumentsUriUsingTree(parent, DocumentsContract.getDocumentId(parent))
        val columns = arrayOf(Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME, Document.COLUMN_MIME_TYPE)
        val cursor = context.contentResolver.query(list, columns, null, null, null) ?: throw IOException("Can't list the folder")
        cursor.use {
            while (it.moveToNext()) {
                if (it.getString(1) != name) continue
                if ((it.getString(2) == Document.MIME_TYPE_DIR) != (mime == Document.MIME_TYPE_DIR)) throw IOException("$name is in the way")
                return DocumentsContract.buildDocumentUriUsingTree(parent, it.getString(0))
            }
        }
        return DocumentsContract.createDocument(context.contentResolver, parent, mime, name) ?: throw IOException("Can't create $name")
    }

    /** Replaces only a file this export wrote before, known by how it starts ([head]). */
    private fun write(context: Context, parent: Uri, name: String, bytes: ByteArray, head: String) {
        val file = child(context, parent, name, "application/octet-stream")
        val start = context.contentResolver.openInputStream(file)?.use { input ->
            val buffer = ByteArray(head.length)
            var n = 0
            while (n < buffer.size) {
                val read = input.read(buffer, n, buffer.size - n)
                if (read < 0) break
                n += read
            }
            String(buffer, 0, n)
        } ?: throw IOException("Can't check $name")
        if (start.isNotEmpty() && start != head) throw IOException("$name is another file; choose an empty folder")
        context.contentResolver.openOutputStream(file, "wt")?.use { it.write(bytes) } ?: throw IOException("Can't write $name")
    }
}
