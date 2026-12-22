// From Peanuts Native (GPL-3.0-or-later), app/src/main/java/dev/peanuts/ui/BackgroundFlow.java at 1cce6793b, with changes. See THIRD_PARTY_LICENSES.txt
package org.calamansi.native3ds.ui;

import android.util.DisplayMetrics;
import android.view.Display;
import android.view.View;
import android.view.animation.AnimationUtils;

/**
 * One background across both screens while the app shows on the second one: whoever puts a page there calls {@link #push} with both displays, and
 * {@link #pop} when it goes. Both displays sit in one field, the second centred right below the first.
 */
public final class BackgroundFlow {
    private static final float GAP_DP = 0;   // none: a fruit leaving the top screen comes in below where it left

    private static Display top, bottom;
    private static final int[] AT = new int[2];
    private static int topId = -1, bottomId = -1;
    private static float topW, topH, bottomW, bottomH;  // dp

    private BackgroundFlow() {}

    /** A Calamansi page on bottom, under top's */
    public static void field(Display t, Display b) { top = t; bottom = b; stale(); }
    public static void clear() { top = null; bottom = null; }

    /**
     * One field while a page with a half on the second screen shows, and the field from before back when it goes. Returns what was there, for {@link #pop}
     */
    public static Display[] push(Display t, Display b) { Display[] was = {top, bottom}; field(t, b); return was; }
    public static void pop(Display[] was) { if (was != null && was[0] != null && was[1] != null) field(was[0], was[1]); else clear(); }
    public static void stale() { topId = -1; bottomId = -1; }

    /**
     * The themes' backgrounds (Backdrop): this view's top-left corner in the field and the field's size, all in dp ({x, y, width, height}), or null
     * while there is no field for it (one screen: the view is the field). The fifth value is the first screen's height, topH (Horizon puts its horizon a little above that edge, Backdrop).
     */
    public static float[] place(View v) {
        Display t = top, b = bottom, d = v.getDisplay();
        if (t == null || b == null || d == null || !t.isValid() || !b.isValid()) return null;
        boolean onTop = d.getDisplayId() == t.getDisplayId();
        if (!onTop && d.getDisplayId() != b.getDisplayId()) return null;
        if (t.getDisplayId() != topId || b.getDisplayId() != bottomId) measure(t, b);
        float density = v.getResources().getDisplayMetrics().density;
        v.getLocationOnScreen(AT);
        return new float[] {AT[0] / density + (onTop ? 0 : (topW - bottomW) / 2f), AT[1] / density + (onTop ? 0 : topH + GAP_DP), topW, topH + GAP_DP + bottomH, topH};
    }

    /**
     * The time a background view draws at (ms): the animation clock, or for Home's backgrounds (Ambient) that clock less the time they stood still while
     * nobody used the app, so they go on where they stopped
     */
    public static long ms(View v) {
        long now = AnimationUtils.currentAnimationTimeMillis();
        return Ambient.gated(v) ? Ambient.clock(now) : now;
    }

    @SuppressWarnings("deprecation")   // getRealMetrics
    private static void measure(Display t, Display b) {
        DisplayMetrics m = new DisplayMetrics();
        t.getRealMetrics(m);
        topW = m.widthPixels / m.density; topH = m.heightPixels / m.density;
        b.getRealMetrics(m);
        bottomW = m.widthPixels / m.density; bottomH = m.heightPixels / m.density;
        topId = t.getDisplayId(); bottomId = b.getDisplayId();
    }
}
