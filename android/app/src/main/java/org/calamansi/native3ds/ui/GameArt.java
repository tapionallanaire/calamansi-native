// From Peanuts Native (GPL-3.0-or-later), app/src/main/java/dev/peanuts/ui/GameArt.java at 1cce6793b, with changes. See THIRD_PARTY_LICENSES.txt
package org.calamansi.native3ds.ui;

import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.RectF;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.view.Choreographer;

import java.io.File;

/**
 * The Game art theme's background: the game in focus fills each screen, its icon softened and dimmed until quiet text reads on it. Without a focus (a phone used by touch, a game's own process) it is the game played
 * last. A focus change fades the picture over in 320 ms, or swaps it at once under reduced motion. A game without an icon shows the calm ground.
 */
public final class GameArt {
    private GameArt() {}

    public static final int FADE_MS = 320;
    /** Game art's ground and quiet text (CalamansiColors.GameArt) */
    private static final int GROUND = 0xFF0E0D0C, QUIET = 0xFFB8AFA3;

    private static final class Art {
        public final String id;
        public final Bitmap picture;   // dimmed already; null: the game has no picture
        public Art(String id, Bitmap picture) { this.id = id; this.picture = picture; }
    }

    private static final Handler UI = new Handler(Looper.getMainLooper());
    private static final Paint BITMAP = new Paint(Paint.FILTER_BITMAP_FLAG);
    private static volatile String focused, loading;
    private static Art now, was;
    private static long fadeAt;

    /** The library: a cover got focus (by the D-pad or a controller; a touch does not move the focus) */
    public static void focus(String titleId) {
        if (titleId == null || titleId.isEmpty()) return;
        focused = titleId.toUpperCase(java.util.Locale.ROOT);
        Context c = Themes.app;
        if (c != null && Themes.GAMEART.equals(Themes.current(c))) want(c, focused);
    }

    /** A game's icon was read or changed; its picture is made again if it shows */
    public static void pictureChanged(String titleId) {
        if (Looper.myLooper() != Looper.getMainLooper()) { UI.post(() -> pictureChanged(titleId)); return; }
        Art a = now;
        if (a == null || !a.id.equalsIgnoreCase(titleId) || Themes.app == null) return;
        now = null;
        want(Themes.app, a.id);
    }

    /** Backdrop.moves: whether a fade runs */
    public static boolean fading() { return was != null && SystemClock.uptimeMillis() - fadeAt < FADE_MS; }

    /** The view's part of the field (dp): the ground, then the whole picture over it (the one fading out under it while a fade runs), so both screens show the same */
    public static void paint(Canvas c, Context ctx, float ox, float oy, float vw, float vh) {
        c.drawColor(GROUND);
        Art a = now;
        if (a == null && loading == null) want(ctx.getApplicationContext(), focused);
        RectF field = new RectF(ox, oy, ox + vw, oy + vh);
        long t = SystemClock.uptimeMillis() - fadeAt;
        Art w = was;
        if (w != null && t < FADE_MS && w.picture != null) {
            BITMAP.setAlpha(255);
            Shade.cover(c, w.picture, field, BITMAP);
        }
        if (a != null && a.picture != null) {
            BITMAP.setAlpha(w == null || t >= FADE_MS ? 255 : (int) (255 * t / FADE_MS));
            Shade.cover(c, a.picture, field, BITMAP);
        }
        BITMAP.setAlpha(255);
        if (t >= FADE_MS) was = null;
    }

    /** Reads the game's picture off the main thread; the focused game, or the game played last when nothing has had the focus yet */
    private static void want(Context c, String id) {
        String key = id == null ? "" : id;
        if (key.equals(loading) || now != null && id != null && now.id.equalsIgnoreCase(id)) return;
        loading = key;
        new Thread(() -> {
            String tid = id != null ? id : UiPrefs.latestGame(c);
            Bitmap b = tid == null ? null : make(c, tid);
            UI.post(() -> {
                if (!key.equals(loading)) return;   // another focus came first
                loading = null;
                if (now != null && tid != null && now.id.equalsIgnoreCase(tid) && now.picture != null) return;
                was = now;
                now = new Art(tid == null ? "" : tid, b);
                fadeAt = Backdrop.reduced(c) || was == null ? 0 : SystemClock.uptimeMillis();
                if (fadeAt == 0) was = null;
                changed();
            });
        }, "calamansi-game-art").start();
    }

    /** A game's picture as a screen shows it: its icon (SmdhIconExtractor's file) softened, dimmed toward the ground; null without one */
    static Bitmap make(Context c, String titleId) {
        Bitmap src = Shade.read(new File(UiPrefs.iconsDir(c), titleId + ".png"), 256);
        if (src == null) return null;
        Bitmap b = Shade.blurred(src, 256, 2);
        if (b == null) return null;
        float dim = Shade.least(b, GROUND, QUIET);
        new Canvas(b).drawColor((Math.round(dim * 255) << 24) | (GROUND & 0xFFFFFF));
        return b;
    }

    /** Every view that shows the background draws again; a fade asks for frames until it is over */
    private static void changed() {
        Backdrop.redraw();
        if (was == null) return;
        Choreographer.getInstance().postFrameCallback(new Choreographer.FrameCallback() {
            @Override public void doFrame(long ns) {
                Backdrop.redraw();
                if (fading()) Choreographer.getInstance().postFrameCallback(this);
            }
        });
    }
}
