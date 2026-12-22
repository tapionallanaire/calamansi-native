package org.calamansi.native3ds

import android.app.Activity
import android.view.ViewGroup

/** The Performance tab's rows for speed, fast forward and interpolation. */
internal fun addPaceRows(
    body: ViewGroup,
    act: Activity,
    pace: PaceControls,
    rebuild: () -> Unit,
) {
    fun row(title: String, note: String, badge: String, onClick: () -> Unit) = body.addView(
        CalamansiTheme.settingRow(act, title, note, badge) {
            onClick()
            rebuild()
        },
    )
    fun onOff(on: Boolean) = if (on) "ON" else "OFF"

    if (!pace.fastForwardHold) {
        row(
            "Fast Forward",
            "Goes one speed up, and from the top one back to normal",
            if (pace.fastForwardLevel > 1) "${pace.fastForwardLevel}×" else "OFF",
        ) { pace.press() }
    }
    row(
        "Fast Forward Mode",
        if (pace.fastForwardHold) "Top speed while the button is held (Controls, Shortcuts)" else "Each press steps through the speeds (Controls, Shortcuts)",
        if (pace.fastForwardHold) "HOLD" else "TOGGLE",
    ) { pace.fastForwardHold = !pace.fastForwardHold }
    row("Fast Forward Top Speed", "Leaves out pictures when the device can't draw them all", "${pace.fastForwardMax}×") {
        pace.fastForwardMax = if (pace.fastForwardMax == 3) 2 else 3
    }
    row("Speed Limit", "How fast this game runs outside fast forward", PaceControls.speedLabel(pace.speedLimit)) {
        pace.speedLimit = PaceControls.next(PaceControls.SPEEDS, pace.speedLimit)
    }
    row("Frame Cap", "Shows fewer pictures to save power; the game keeps its speed", "${pace.frameCap} FPS") {
        pace.frameCap = PaceControls.next(PaceControls.FRAME_CAPS, pace.frameCap)
    }
    row(
        "Frame Interpolation",
        "Smooths 30 fps games at normal speed; costs GPU time and can show artefacts",
        onOff(pace.interpolate),
    ) { pace.interpolate = !pace.interpolate }
    row("Device Bar", "Time, battery, temperature and power", onOff(pace.deviceBar)) { pace.deviceBar = !pace.deviceBar }
}
