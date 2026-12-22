package org.calamansi.native3ds

import android.app.Activity
import android.view.ViewGroup

/** The Performance tab's rows for speed, fast forward and interpolation. [capturing]: a key is awaited for the button. */
internal fun addPaceRows(
    body: ViewGroup,
    act: Activity,
    pace: PaceControls,
    capturing: Boolean,
    capture: () -> Unit,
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
        "Fast Forward Button",
        if (capturing) "Press a button to bind, or the bound one to clear it • Back cancels"
        else "Works in place of the button's 3DS one",
        if (capturing) "PRESS" else pace.fastForwardKey?.let(Controls::keyLabel)?.uppercase() ?: "NONE",
    ) { capture() }
    row(
        "Fast Forward Mode",
        if (pace.fastForwardHold) "Top speed while the button is held" else "Each press steps through the speeds",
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
