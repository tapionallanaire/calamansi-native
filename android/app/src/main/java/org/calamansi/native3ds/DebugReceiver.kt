package org.calamansi.native3ds

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import org.calamansi.native3ds.settings.SettingsStore
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.Locale

/**
 * Settings over adb for tools/device_test.py, applied at the game's next start:
 *   am broadcast -n org.calamansi.native3ds/.DebugReceiver --ez list true
 *   am broadcast -n ... --es title_id <ID> [--es set '{"KEY":"value","OTHER":null}']
 * Keys are the runtime's registered switches (kept in files/data/env/<ID>.txt, which gates.rs reads) and res_scale,
 * anti_aliasing and swap_screens. null takes a setting back to its default. The result data is JSON, the code 0 or 1.
 */
class DebugReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        try {
            setResult(0, answer(context, intent).toString(), null)
        } catch (e: Exception) { // whatever the caller sent wrong is the caller's to read
            setResult(1, JSONObject().put("error", e.message ?: e.toString()).toString(), null)
        }
    }

    private fun answer(context: Context, intent: Intent): Any {
        val titles = JSONArray(NativeBridge.nativeGetSupportedTitlesJson())
        val known = (0 until titles.length()).map { titles.getJSONObject(it) }
            .associate { it.getString("title_id_hex").uppercase(Locale.ROOT) to it.getString("name") }
        if (intent.getBooleanExtra("list", false)) {
            val built = known.filterKeys { File(context.filesDir, "builds/$it/manifest.json").isFile }
            return JSONObject(built as Map<*, *>)
        }
        val tid = intent.getStringExtra("title_id")?.uppercase(Locale.ROOT)
        require(tid != null && tid in known) { "title_id must be a supported game's" }
        val file = File(context.filesDir, "data/env/$tid.txt")
        val env = parseEnv(if (file.isFile) file.readText() else "")
        val prefs = appPrefs(context)
        val store = SettingsStore.of(context)
        intent.getStringExtra("set")?.let { text ->
            val changes = JSONObject(text)
            val edit = prefs.edit()
            for (key in changes.keys()) {
                val value = if (changes.isNull(key)) null else changes.get(key).toString()
                when (key) {
                    "res_scale" -> if (value == null) edit.remove("scale_$tid") else edit.putInt("scale_$tid", number(key, value, 1..8))
                    "anti_aliasing" -> if (value == null) edit.remove("aa_$tid").remove("upscaler_$tid") else store.setPictureMode(tid, false, number(key, value, MODES))
                    "swap_screens" -> if (value == null) edit.remove("swap_$tid") else edit.putBoolean("swap_$tid", value.toBooleanStrict())
                    else -> {
                        require(key in switches()) { "$key is not a registered switch" }
                        require(value == null || value.none { it == '\n' || it == '\r' }) { "$key: one line only" }
                        if (value == null) env.remove(key) else env[key] = value
                    }
                }
            }
            edit.commit()
            if (env.isEmpty()) file.delete() else replaceFile(file, env.entries.joinToString("\n", postfix = "\n") { "${it.key}=${it.value}" }.toByteArray())
        }
        return JSONObject(env as Map<*, *>).apply {
            if (prefs.contains("scale_$tid")) put("res_scale", prefs.getInt("scale_$tid", 1))
            if (prefs.contains("aa_$tid") || prefs.contains("upscaler_$tid")) put("anti_aliasing", store.pictureMode(tid))
            if (prefs.contains("swap_$tid")) put("swap_screens", prefs.getBoolean("swap_$tid", false))
        }
    }

    private fun number(key: String, value: String, range: Iterable<Int>): Int =
        requireNotNull(value.toIntOrNull()?.takeIf { it in range }) { "$key must be one of ${range.joinToString()}" }

    /** Every switch name in the registry, whatever shape its JSON has around them. */
    private fun switches(): Set<String> =
        Regex("\"((?:CALAMANSI|ZAKURO|ORAS|GEN7)_[A-Z0-9_]+)\"").findAll(NativeBridge.nativeGetEnvSwitchesJson()).map { it.groupValues[1] }.toSet()

    companion object {
        /** [SettingsStore.pictureMode]'s. */
        private val MODES = (0..4) + listOf(6, 7, 11, 12, 16, 17, 21, 22, 26, 27)

        fun parseEnv(text: String): LinkedHashMap<String, String> {
            val out = LinkedHashMap<String, String>()
            for (line in text.lines()) {
                val at = line.indexOf('=')
                if (at > 0 && !line.trimStart().startsWith("#")) out[line.take(at).trim()] = line.substring(at + 1).trim()
            }
            return out
        }
    }
}
