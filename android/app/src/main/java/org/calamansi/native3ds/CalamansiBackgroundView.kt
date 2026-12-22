package org.calamansi.native3ds

import android.content.Context
import org.calamansi.native3ds.ui.BackdropView

/** The launcher's background: the chosen theme's (by default the Calamansi grove, whose fruit burst on a tap). */
class CalamansiBackgroundView(context: Context) : BackdropView(context) {
    var onPop: (() -> Unit)? = null
        set(value) {
            field = value
            setOnPop { value?.invoke() }
        }
}
