// From Peanuts Native (GPL-3.0-or-later), app/src/main/java/dev/peanuts/ui/HomeBar.java at 1cce6793b, with changes. See THIRD_PARTY_LICENSES.txt
package org.calamansi.native3ds.ui;

import android.content.Context;
import android.graphics.Color;
import android.graphics.drawable.Drawable;
import android.graphics.drawable.GradientDrawable;
import android.text.TextUtils;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.widget.FrameLayout;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.TextView;

import org.calamansi.native3ds.R;

/**
 * One bar for all of Home's buttons (Find, Sort, View, Build all, Settings), at the top right or, on an upright phone, at the bottom: a capsule. Every button is an icon in a cell of one size, a thin line between two; a button with nothing to do is gone and leaves
 * neither a gap nor a line, as the bar draws its lines only between buttons that show . Each button is a focus stop of its own: a controller moves along the bar one
 * button at a time, and the one it reaches says its name under the bar for a moment (a finger's long press does the same). A button can carry a word beside
 * its icon: Find's words while it filters.
 */
public final class HomeBar extends LinearLayout {
    /** A button's cell, the box its icon or face sits in, the line between two buttons and how far it stays from the bar's top and bottom, the bar's edge (dp) */
    public static final int CELL = 44, ICON = 32, LINE = 1, LINE_INSET = 12, EDGE = 4;

    public HomeBar(Context c) {
        super(c);
        setOrientation(HORIZONTAL);
        setGravity(Gravity.CENTER_VERTICAL);
        int e = PUi.dp(c, EDGE);
        setPadding(e, e, e, e);
        setBackground(ThemeParts.surface(c, ThemeParts.Part.PILL, PUi.col(c, R.color.pn_tint), PUi.dp(c, 999), 0, 0));
        lines(this, LINE_INSET - EDGE);
    }

    /** A thin line between every two buttons of row that show, inset from its top and bottom (dp); LinearLayout draws none at a gone child */
    static void lines(LinearLayout row, int insetDp) {
        Context c = row.getContext();
        GradientDrawable line = new GradientDrawable();   // the text's colour, faint: seen on the dark themes and on Paper alike
        line.setColor((PUi.col(c, R.color.pn_text) & 0x00FFFFFF) | 0x33000000);
        line.setSize(Math.max(1, PUi.dp(c, LINE)), 1);
        row.setDividerDrawable(line);
        row.setDividerPadding(PUi.dp(c, insetDp));
        row.setShowDividers(SHOW_DIVIDER_MIDDLE);
    }

    /** Every button's keys, also of one added later (the D-pad's tick and edge) */
    public View.OnKeyListener keys;

    @Override public void onViewAdded(View child) {
        super.onViewAdded(child);
        if (keys != null) child.setOnKeyListener(keys);
    }

    /**
     * Left and right stay in the bar, one button at a time (a hidden one is skipped); at its ends the focus stays, as at Home's other ends (Haptics.focusKey's
     * edge). Up and down leave it as anywhere else
     */
    @Override public View focusSearch(View focused, int direction) {
        if ((direction == FOCUS_LEFT || direction == FOCUS_RIGHT) && focused != null && focused.getParent() == this) {
            int step = (direction == FOCUS_LEFT) == (getLayoutDirection() == LAYOUT_DIRECTION_LTR) ? -1 : 1;
            for (int i = indexOfChild(focused) + step; i >= 0 && i < getChildCount(); i += step) {
                View b = getChildAt(i);
                if (b.getVisibility() == VISIBLE && b.isFocusable()) return b;
            }
            return focused;
        }
        return super.focusSearch(focused, direction);
    }

    /** One of the bar's buttons: its icon or face (child 0) and a word beside it (child 1, gone until it has one) */
    public static final class Item extends LinearLayout {
        public final TextView word;
        /** What it is called, said under it for a moment when a controller reaches it or a finger holds it */
        public CharSequence name;
        private Runnable pendingSay;

        Item(Context c, View content, CharSequence name, CharSequence description, View.OnClickListener l) {
            super(c);
            this.name = name;
            setOrientation(HORIZONTAL);
            setGravity(Gravity.CENTER);
            int side = PUi.dp(c, (CELL - ICON) / 2f);
            setPadding(side, 0, side, 0);
            setMinimumWidth(PUi.dp(c, CELL));
            setMinimumHeight(PUi.dp(c, CELL));
            setBackground(ThemeParts.pressable(c, ThemeParts.Part.BUTTON, Color.TRANSPARENT, PUi.dp(c, 14), 0, 0));
            setFocusable(true);
            setClickable(true);
            setContentDescription(description);
            setOnClickListener(l);
            setOnLongClickListener(v -> { showName(v); return true; });   // View's own long press (choose a view) replaces this
            setOnFocusChangeListener((v, has) -> { if (has && !v.isInTouchMode()) say(v); else cancelSay(v); });
            put(content);
            word = PUi.text(c, "", 13, R.color.pn_accent, 700);
            word.setSingleLine(true);
            word.setEllipsize(TextUtils.TruncateAt.END);
            word.setMaxWidth(PUi.dp(c, 120));
            word.setIncludeFontPadding(false);
            word.setImportantForAccessibility(IMPORTANT_FOR_ACCESSIBILITY_NO);
            word.setVisibility(GONE);
            LayoutParams wl = new LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            wl.setMarginStart(PUi.dp(c, 2));
            wl.setMarginEnd(PUi.dp(c, 6));
            addView(word, wl);
        }

        /** Its icon or face: v takes the place of the one before */
        public void content(View v) {
            removeViewAt(0);
            put(v);
        }

        private void put(View v) {
            v.setImportantForAccessibility(IMPORTANT_FOR_ACCESSIBILITY_NO);
            addView(v, 0, new LayoutParams(PUi.dp(getContext(), ICON), PUi.dp(getContext(), ICON)));
        }
    }

    /** One of the bar's buttons around its icon */
    public static Item item(Context c, View content, CharSequence name, CharSequence description, View.OnClickListener l) {
        return new Item(c, content, name, description, l);
    }

    /** Focus-triggered name tooltip: wait briefly and cancel on blur so transient focus bounces during Home rebuilds never flash a pill */
    private static void say(View v) {
        if (!(v instanceof Item)) return;
        Item it = (Item) v;
        cancelSay(v);
        it.pendingSay = () -> { it.pendingSay = null; if (v.isFocused() && !v.isInTouchMode()) showName(v); };
        v.postDelayed(it.pendingSay, 150);
    }

    private static void cancelSay(View v) {
        if (!(v instanceof Item)) return;
        Item it = (Item) v;
        if (it.pendingSay != null) { v.removeCallbacks(it.pendingSay); it.pendingSay = null; }
    }

    /** The button's name under it for a moment, over the whole window's content (TalkBack reads the button's own description) */
    private static void showName(View v) {
        if (v instanceof Item) toast(v.getRootView().findViewById(android.R.id.content), v, ((Item) v).name);
    }

    /** A word fades in under anchor, or above it when the bar is at the bottom, and out again after a little more than a second (from HomeDock) */
    private static void toast(FrameLayout frame, View anchor, CharSequence text) {
        if (frame == null || anchor == null || !anchor.isAttachedToWindow()) return;
        Context c = frame.getContext();
        View old = frame.findViewWithTag("home.name");
        if (old != null) frame.removeView(old);
        TextView t = PUi.text(c, text, 15, R.color.pn_on_primary, 700);
        t.setTag("home.name");
        t.setBackground(PUi.round(PUi.col(c, R.color.pn_primary), PUi.dp(c, 999), 0, 0));
        t.setPadding(PUi.dp(c, 16), PUi.dp(c, 8), PUi.dp(c, 16), PUi.dp(c, 8));
        t.setElevation(PUi.dp(c, 4));
        t.setImportantForAccessibility(IMPORTANT_FOR_ACCESSIBILITY_NO);
        frame.addView(t, new FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.TOP | Gravity.START));
        int[] fa = new int[2], aa = new int[2];
        t.setVisibility(INVISIBLE);
        t.post(() -> {
            if (!anchor.isAttachedToWindow()) { frame.removeView(t); return; }
            frame.getLocationInWindow(fa);
            anchor.getLocationInWindow(aa);
            float x = aa[0] - fa[0] + anchor.getWidth() / 2f - t.getWidth() / 2f;
            x = Math.max(PUi.dp(c, 8), Math.min(frame.getWidth() - t.getWidth() - PUi.dp(c, 8), x));
            float y = aa[1] - fa[1] > frame.getHeight() / 2 ? aa[1] - fa[1] - t.getHeight() - PUi.dp(c, 18) : aa[1] - fa[1] + anchor.getHeight() + PUi.dp(c, 6);
            t.setX(x); t.setY(y);
            t.setVisibility(VISIBLE);
            t.setAlpha(0f);
            t.animate().alpha(1f).setDuration(Motion.ENTER).setInterpolator(Motion.OUT).withEndAction(() ->
                    t.animate().alpha(0f).setStartDelay(1100).setDuration(260).setInterpolator(Motion.IN).withEndAction(() -> frame.removeView(t)));
        });
    }
}
