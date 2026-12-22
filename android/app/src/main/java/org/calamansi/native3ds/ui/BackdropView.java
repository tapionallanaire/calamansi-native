// From Peanuts Native (GPL-3.0-or-later), app/src/main/java/dev/peanuts/app/PeanutBackgroundView.java at 1cce6793b, with changes. See THIRD_PARTY_LICENSES.txt
package org.calamansi.native3ds.ui;

import android.animation.ValueAnimator;
import android.content.Context;
import android.graphics.Canvas;
import android.os.SystemClock;
import android.view.Choreographer;
import android.view.View;

/**
 * A screen's background: the chosen theme's field ({@link Backdrop}). It animates only between {@link #setRunning} true and false (the activity's
 * onResume / onPause, so never while a game runs over it) and only while the system's animations are on; otherwise it is a still picture. Home's
 * two ({@link #stopWhenIdle}) also stand still 15 s after the last input and move again on the next (Ambient; Home's activity calls Ambient.poke).
 */
public class BackdropView extends View implements Choreographer.FrameCallback, Ambient.Sleeper {
    private static final long MIN_FRAME_NS = 15_000_000L;          // at most ~60 redraws a second on 90 / 120 Hz panels

    private boolean wanted, attached, posted, idleStops;
    private long lastNs;
    private Runnable onPop;

    public BackdropView(Context c) {
        super(c);
        setImportantForAccessibility(IMPORTANT_FOR_ACCESSIBILITY_NO);
    }

    /** Animates while true and the system's animations are on (Settings: remove animations / animator duration scale 0 = still). */
    public void setRunning(boolean on) {
        wanted = on;
        update();
    }

    /** Home's backgrounds: stand still a while after the last input and move again on the next (Ambient) */
    public void stopWhenIdle() {
        idleStops = true;
        Ambient.gate(this, SystemClock.uptimeMillis());
        update();
    }

    @Override public void wake() { update(); }

    private boolean running() { return wanted && attached && ValueAnimator.areAnimatorsEnabled() && Backdrop.moves(this) && (!idleStops || Ambient.awake(SystemClock.uptimeMillis())); }

    private void update() {
        boolean running = running();
        if (running && !posted) {
            lastNs = 0;
            posted = true;
            Choreographer.getInstance().postFrameCallback(this);
        } else if (!running && posted) {
            posted = false;
            Choreographer.getInstance().removeFrameCallback(this);
        }
    }

    @Override public void doFrame(long nowNs) {
        posted = false;
        if (!running()) return;
        if (lastNs == 0) lastNs = nowNs;
        if (nowNs - lastNs >= Backdrop.frameNs(this, MIN_FRAME_NS)) {   // a slow theme's background draws less often (Backdrop)
            lastNs = nowNs;
            invalidate();
        }
        posted = true;
        Choreographer.getInstance().postFrameCallback(this);
    }

    @Override protected void onAttachedToWindow() {
        super.onAttachedToWindow();
        attached = true;
        update();
    }

    @Override protected void onDetachedFromWindow() {
        attached = false;
        update();
        super.onDetachedFromWindow();
    }

    /** Called once for each fruit popped (the launcher gives a light tick) */
    public void setOnPop(Runnable r) { onPop = r; }

    /** A tap at (x, y) in this view's coordinates: Calamansi's fruit under it bursts into drops and grows back a few seconds later. True when there was one */
    public boolean popAt(float x, float y) {
        if (!Backdrop.tap(this, x, y)) return false;
        invalidate();
        if (!running()) postInvalidateDelayed(CalamansiGrove.AWAY_MS + CalamansiGrove.GROW_MS);   // a still picture: the fruit comes back without an animation
        if (onPop != null) onPop.run();
        return true;
    }

    @Override protected void onDraw(Canvas canvas) { Backdrop.draw(this, canvas); }
}
