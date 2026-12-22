package org.calamansi.native3ds.settings

import android.content.SharedPreferences
import java.lang.reflect.Proxy

/** Preferences in memory. A write counts at once and `getInt` of a Boolean fails, as on Android. */
fun memoryPrefs(values: MutableMap<String, Any?> = HashMap()): SharedPreferences {
    val loader = SettingsStore::class.java.classLoader
    val edit = Proxy.newProxyInstance(loader, arrayOf(SharedPreferences.Editor::class.java)) { self, method, args ->
        when (method.name) {
            "putString", "putBoolean", "putInt", "putLong" -> if (args[1] == null) values.remove(args[0]) else values[args[0] as String] = args[1]
            "remove" -> values.remove(args[0])
            "apply" -> return@newProxyInstance null
            "commit" -> return@newProxyInstance true
            else -> error(method.name)
        }
        self
    }
    return Proxy.newProxyInstance(loader, arrayOf(SharedPreferences::class.java)) { _, method, args ->
        when (method.name) {
            "edit" -> edit
            "getAll" -> values.toMap()
            "contains" -> args[0] in values
            "getString" -> values[args[0]] as String? ?: args[1]
            "getBoolean" -> values[args[0]] as Boolean? ?: args[1]
            "getInt" -> values[args[0]] as Int? ?: args[1]
            "getLong" -> values[args[0]] as Long? ?: args[1]
            else -> error(method.name)
        }
    } as SharedPreferences
}
