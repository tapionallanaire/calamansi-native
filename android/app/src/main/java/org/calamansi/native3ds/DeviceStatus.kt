package org.calamansi.native3ds

import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.BatteryManager
import java.io.File
import java.text.DateFormat
import java.util.Date
import java.util.Locale
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import kotlin.math.abs
import kotlin.math.roundToInt

/** Battery, power and temperatures for the performance display, read off the UI thread. */
class DeviceStatus(private val context: Context) {
    companion object {
        /** BATTERY_PROPERTY_CURRENT_NOW is in microamps, which some devices report as milliamps. */
        fun readsMicroamps(current: Int) = current != Int.MIN_VALUE && abs(current) >= 20_000

        enum class Zone { CPU, GPU }

        /** What a thermal zone measures; the names differ by chip maker. */
        fun zone(type: String): Zone? = type.trim().lowercase(Locale.ROOT).let { t ->
            when {
                "gpu" in t || "g3d" in t || "mali" in t -> Zone.GPU
                t.startsWith("cpu") || "cluster" in t || t == "big" || t == "mid" || t == "little" -> Zone.CPU
                else -> null
            }
        }

        /** A zone's reading in degrees: most give thousandths. Null for one that makes no sense. */
        fun degrees(raw: String): Int? =
            raw.trim().toLongOrNull()?.let { if (it >= 1000) it / 1000 else it }?.takeIf { it in 1..149 }?.toInt()
    }

    /** "82% charging 31.4°C 4.2 W", what the device doesn't say left out. */
    @Volatile var battery = ""
        private set
    /** "CPU 61° GPU 55°", empty where the zones can't be read. */
    @Volatile var temperatures = ""
        private set

    private val worker: ExecutorService = Executors.newSingleThreadExecutor()
    private var microamps = false
    private val zones: Map<Zone, List<File>> by lazy {
        (File("/sys/class/thermal").listFiles { f -> f.name.startsWith("thermal_zone") } ?: emptyArray())
            .mapNotNull { dir -> read(File(dir, "type"))?.let(::zone)?.let { it to File(dir, "temp") } }
            .groupBy({ it.first }, { it.second })
    }

    fun refresh() {
        if (worker.isShutdown) return
        worker.execute {
            battery = readBattery()
            temperatures = Zone.entries.mapNotNull { zone ->
                zones[zone]?.mapNotNull { file -> read(file)?.let(::degrees) }?.maxOrNull()?.let { "$zone $it°" }
            }.joinToString(" ")
        }
    }

    /** The device bar's line. */
    fun line(): String =
        listOf(DateFormat.getTimeInstance(DateFormat.SHORT).format(Date()), battery).filter { it.isNotEmpty() }.joinToString(" • ")

    fun close() = worker.shutdownNow()

    private fun readBattery(): String {
        // the last broadcast, without staying registered for the next
        val status = context.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED)) ?: return ""
        val level = status.getIntExtra(BatteryManager.EXTRA_LEVEL, -1)
        val scale = status.getIntExtra(BatteryManager.EXTRA_SCALE, -1)
        val tenths = status.getIntExtra(BatteryManager.EXTRA_TEMPERATURE, Int.MIN_VALUE)
        val volts = status.getIntExtra(BatteryManager.EXTRA_VOLTAGE, 0) / 1000f
        val current = context.getSystemService(BatteryManager::class.java)
            ?.getIntProperty(BatteryManager.BATTERY_PROPERTY_CURRENT_NOW) ?: Int.MIN_VALUE
        // ponytail: a device that reports milliamps never shows watts, ask for its unit if one matters
        if (readsMicroamps(current)) microamps = true
        return listOfNotNull(
            if (level >= 0 && scale > 0) "${(level * 100f / scale).roundToInt()}%" else null,
            when (status.getIntExtra(BatteryManager.EXTRA_STATUS, -1)) {
                BatteryManager.BATTERY_STATUS_CHARGING, BatteryManager.BATTERY_STATUS_FULL -> "charging"
                else -> null
            },
            if (tenths != Int.MIN_VALUE) String.format(Locale.ROOT, "%.1f°C", tenths / 10f) else null,
            if (microamps && volts > 0 && current != Int.MIN_VALUE) {
                String.format(Locale.ROOT, "%.1f W", abs(current.toLong()) / 1e6f * volts)
            } else {
                null
            },
        ).joinToString(" ")
    }

    private fun read(file: File): String? = try {
        file.readText()
    } catch (_: java.io.IOException) {
        null
    }
}
