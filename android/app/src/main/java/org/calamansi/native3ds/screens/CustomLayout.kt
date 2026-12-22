package org.calamansi.native3ds.screens

import kotlin.math.roundToInt

/** A place on a display, in ten-thousandths of its width and height. */
data class Box(val x: Int, val y: Int, val width: Int, val height: Int) {
    fun moved(right: Int, down: Int) = copy(x = (x + right).coerceIn(0, FULL - width), y = (y + down).coerceIn(0, FULL - height))

    /** This wide and [shape] times as high, as far as the display and the smallest size allow; it stays on the display. */
    fun sized(width: Int, shape: Double): Box {
        val most = minOf(FULL.toDouble(), FULL / shape).toInt()
        val wide = width.coerceIn(maxOf(LEAST.toDouble(), LEAST / shape).roundToInt().coerceAtMost(most), most)
        val high = (wide * shape).roundToInt().coerceIn(LEAST, FULL)
        return Box(x.coerceAtMost(FULL - wide), y.coerceAtMost(FULL - high), wide, high)
    }

    /** Where a picture [shape] times as high as wide shows in it: as large as it fits, in the middle. */
    fun fitted(shape: Double): Box {
        val wide = minOf(width.toDouble(), height / shape).roundToInt()
        val high = minOf(height.toDouble(), width * shape).roundToInt()
        return Box(x + (width - wide) / 2, y + (height - high) / 2, wide, high).sized(wide, shape)
    }

    companion object {
        const val FULL = 10_000

        /** Smaller than a twentieth of the display nobody finds a screen again. */
        const val LEAST = 500
    }
}

/** The player's own places of the two screens, for a display that is wider than tall and for one that is taller than wide. */
data class CustomLayout(val sideways: List<Box>, val upright: List<Box>) {
    /** As `ctr_runtime::screens::CustomLayout` reads it, the top screen's place first. */
    fun encode(): String = listOf(sideways, upright).joinToString("|") { half -> half.joinToString(";") { "${it.x},${it.y},${it.width},${it.height}" } }

    companion object {
        /** The places of Large top, and of Stacked when upright. The native side starts from the same. */
        val START = CustomLayout(
            listOf(Box(0, 0, 7143, 10_000), Box(7143, 5000, 2857, 5000)),
            listOf(Box(0, 0, 10_000, 3300), Box(1000, 3300, 8000, 3300)),
        )

        /** [START] for anything that is no such layout. */
        fun read(text: String?): CustomLayout {
            val halves = text.orEmpty().split('|').map { half ->
                half.split(';').map { box ->
                    val (x, y, width, height) = box.split(',').map { it.trim().toIntOrNull() ?: return START }.takeIf { it.size == 4 } ?: return START
                    val wide = width.coerceIn(Box.LEAST, Box.FULL)
                    val high = height.coerceIn(Box.LEAST, Box.FULL)
                    Box(x.coerceIn(0, Box.FULL - wide), y.coerceIn(0, Box.FULL - high), wide, high)
                }
            }
            return if (halves.size == 2 && halves.all { it.size == 2 }) CustomLayout(halves[0], halves[1]) else START
        }
    }
}
