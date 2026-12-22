// From Peanuts Native (GPL-3.0-or-later), app/src/main/java/dev/peanuts/app/Ui.java at 1cce6793b, with changes. See THIRD_PARTY_LICENSES.txt
package org.calamansi.native3ds.ui;

import org.calamansi.native3ds.R;
import android.app.Activity;
import android.app.AlertDialog;
import android.content.Context;
import android.content.res.ColorStateList;
import android.graphics.Color;
import androidx.core.graphics.Insets;
import androidx.core.view.WindowCompat;
import androidx.core.view.WindowInsetsCompat;
import android.graphics.Typeface;
import android.graphics.drawable.Drawable;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.RippleDrawable;
import android.text.TextUtils;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.ScrollView;
import android.widget.Switch;
import android.widget.TextView;


/**
 * The launcher's building blocks, in code like the rest of the launcher (no layouts, no AndroidX), in the theme's colours (res/values/colors.xml, values-night for dark
 * mode; themes.xml's Theme.Calamansi). One small design system so every screen looks the same:
 * <ul>
 * <li>Type: page title 24 sp heavy, heading 18 sp bold, body 15 sp, small 13 sp, section label 12 sp caps; buttons 15 sp semibold, one line.</li>
 * <li>Shapes: cards 20 dp corners with a hairline edge; buttons and icon buttons 14 dp corners (a card's big action 16 dp).</li>
 * <li>Spacing: every page has the same gutter (20 dp, 16 dp on a narrow screen), the same header (Ui.header: 56 dp, 8 dp under the status bar); cards 18 dp inside,
 * 12 dp between cards, 24 dp before a section label.</li>
 * <li>Button and header icons are vector drawables (res/drawable/ic_*.xml) tinted from the palette, so they look the same on every phone; list rows keep their
 * emoji tiles.</li>
 * </ul>
 */
public final class Ui {
    private Ui() {}

    public enum Kind { PRIMARY, TONAL, SOFT, DANGER, QUIET }   // SOFT: an outlined button for use on a tinted surface

    public static final int GAP = 12, SECTION_GAP = 24;

    public static int dp(Context c, float v) { return Math.round(v * c.getResources().getDisplayMetrics().density); }
    public static int col(Context c, int res) { return c.getColor(res); }

    public static GradientDrawable round(int fill, float radiusPx, int stroke, int strokePx) {
        GradientDrawable g = new GradientDrawable();
        g.setColor(fill);
        g.setCornerRadius(radiusPx);
        if (strokePx > 0) g.setStroke(strokePx, stroke);
        return g;
    }

    /** A touch ripple in peel brown over a shape (the shape is its mask) */
    public static Drawable ripple(Context c, GradientDrawable shape) {
        GradientDrawable mask = new GradientDrawable();   // an opaque copy of the shape: a transparent button (QUIET) still shows its ripple
        mask.setColor(Color.BLACK);
        mask.setCornerRadius(shape.getCornerRadius());
        return new RippleDrawable(ColorStateList.valueOf(0x335B7A4A), shape, mask);
    }

    public static Typeface face(int weight) { return Typeface.create(Typeface.SANS_SERIF, weight, false); }

    /** A vector icon (res/drawable/ic_*.xml) tinted with a palette color */
    public static Drawable icon(Context c, int drawable, int colorRes) {
        Drawable d = c.getDrawable(drawable).mutate();
        d.setTint(col(c, colorRes));
        return d;
    }

    // ---- Text ----

    public static TextView text(Context c, CharSequence s, float sp, int colorRes, int weight) {
        TextView t = new TextView(c);
        t.setText(s);
        t.setTextSize(sp);
        t.setTextColor(col(c, colorRes));
        t.setTypeface(face(weight));
        t.setLineSpacing(0, 1.1f);
        return t;
    }

    public static TextView title(Context c, CharSequence s) {
        TextView t = text(c, s, 24, R.color.pn_text, 800);
        t.setLetterSpacing(-0.01f);
        t.setMaxLines(2);   // a long title wraps (two lines) rather than ends in an ellipsis
        t.setEllipsize(TextUtils.TruncateAt.END);
        return t;
    }
    public static TextView heading(Context c, CharSequence s) { return text(c, s, 18, R.color.pn_text, 700); }
    public static TextView body(Context c, CharSequence s) { return text(c, s, 15, R.color.pn_text, 400); }
    public static TextView small(Context c, CharSequence s) { return text(c, s, 13, R.color.pn_text_2, 400); }

    /** A rounded little label (the build tag, a step) */
    public static TextView chip(Context c, CharSequence s) {
        TextView t = text(c, s, 12, R.color.pn_text_2, 600);
        t.setBackground(ThemeParts.surface(c, ThemeParts.Part.PILL, col(c, R.color.pn_tint), dp(c, 999), 0, 0));
        t.setPadding(dp(c, 10), dp(c, 5), dp(c, 10), dp(c, 5));
        return t;
    }

    /** A group's label above its card (the settings page, a sheet) */
    public static TextView section(Context c, CharSequence s) {
        TextView t = text(c, s, 12, R.color.pn_text_2, 700);
        t.setAllCaps(true);
        t.setLetterSpacing(0.08f);
        t.setPadding(dp(c, 4), 0, 0, 0);
        t.setAccessibilityHeading(true);
        return t;
    }

    /** A short state: a colored dot and a word (Ready, Shaders needed, …) */
    public static TextView status(Context c, CharSequence s, int colorRes) {
        TextView t = text(c, "", 13, colorRes, 600);
        status(t, s, colorRes);
        return t;
    }

    public static void status(TextView t, CharSequence s, int colorRes) {
        t.setText("●  " + s);
        t.setContentDescription(s);   // the dot is decoration: a screen reader says the state only
        t.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);   // the state changes while the screen shows (Checking… → Ready): said when it does
        t.setTextColor(col(t.getContext(), colorRes));
    }

    /**
     * Details, closed by default: a "Details" text button that opens the technical part of a message (file paths, a tool's last error line, build IDs, the logs'
     * folder) as selectable text with Copy, so the main text stays short and plain and the rest can still be read, copied and sent with a report. set("") hides it all
     */
    public static final class Details extends LinearLayout {
        public final Button toggle;
        public final TextView text;
        public final Button copy;

        public Details(Context c) {
            super(c);
            setOrientation(VERTICAL);
            toggle = button(c, "Details", Kind.QUIET, v -> open(!isOpen()));
            toggle.setPadding(dp(c, 4), 0, dp(c, 4), 0);
            addView(toggle, wrap());
            text = small(c, "");
            text.setTextIsSelectable(true);
            text.setVisibility(GONE);
            addView(text, fill());
            copy = button(c, "Copy details", Kind.QUIET, v -> {
                android.content.ClipboardManager cm = c.getSystemService(android.content.ClipboardManager.class);
                if (cm != null) cm.setPrimaryClip(android.content.ClipData.newPlainText("Calamansi Native details", text.getText()));
                android.widget.Toast.makeText(c, "Details copied", android.widget.Toast.LENGTH_SHORT).show();
            });
            copy.setPadding(dp(c, 4), 0, dp(c, 4), 0);
            copy.setVisibility(GONE);
            addView(copy, wrap());
            open(false);
        }

        public boolean isOpen() { return text.getVisibility() == VISIBLE; }

        public void open(boolean on) {
            text.setVisibility(on ? VISIBLE : GONE);
            copy.setVisibility(on ? VISIBLE : GONE);
            toggle.setText(on ? "Hide details" : "Details");
            toggle.setContentDescription(on ? "Hide details" : "Show details");
        }

        /** The details to show (the view hides when there are none); an open view stays open */
        public Details set(CharSequence s) {
            boolean none = s == null || s.length() == 0;
            if (!none && !s.toString().contentEquals(text.getText())) text.setText(s);
            setVisibility(none ? GONE : VISIBLE);
            return this;
        }
    }

    public static Details details(Context c, CharSequence s) { return new Details(c).set(s); }

    /**
     * A message with its details apart: the plain text (what happened, what to do) and Details below it (closed). The caller adds the buttons; with none it gets OK
     */
    public static Sheet explain(Activity a, CharSequence title, CharSequence message, CharSequence detail) {
        Sheet.Body box = new Sheet.Body(a);
        box.text(message);
        if (detail != null && detail.length() > 0) box.add(details(a, detail), Sheet.LABEL);
        return new Sheet(a).setTitle(title).setView(box);
    }

    /** A small warning chip ("! Pack from other tools") whose tap shows the whole sentence in a small dialog */
    public static TextView warnChip(Activity a, CharSequence s, CharSequence title, CharSequence message) {
        TextView t = text(a, "!  " + s, 12, R.color.pn_text, 600);
        t.setBackground(ThemeParts.pressable(a, ThemeParts.Part.PILL, col(a, R.color.pn_warn_tint), dp(a, 999), 0, 0));
        t.setPadding(dp(a, 10), dp(a, 5), dp(a, 12), dp(a, 5));
        t.setSingleLine(true);
        t.setEllipsize(TextUtils.TruncateAt.END);
        t.setContentDescription(s + ": tap for details");
        t.setOnClickListener(v -> new Sheet(a).setTitle(title).setMessage(message).setPositiveButton("OK", null).show());
        return t;
    }

    /** A game's tile: the first letter of its name on the primary colour, rounded */
    public static TextView tile(Context c, String name, int sizeDp) {
        String n = name == null ? "" : name.trim();
        TextView t = text(c, n.isEmpty() ? "?" : n.substring(0, n.offsetByCodePoints(0, 1)).toUpperCase(java.util.Locale.ROOT), sizeDp * 0.4f, R.color.pn_on_primary, 800);
        t.setGravity(Gravity.CENTER);
        t.setIncludeFontPadding(false);
        t.setBackground(ThemeParts.cover(c, round(col(c, R.color.pn_primary), ThemeParts.radius(c, ThemeParts.Part.COVER, dp(c, 16)), 0, 0), dp(c, 16)));
        t.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
        t.setLayoutParams(new LinearLayout.LayoutParams(dp(c, sizeDp), dp(c, sizeDp)));
        return t;
    }

    /** Shows a picture (the game's icon) in a tile made by tile(), in place of its letter and with the same rounded corners. Pass null to get the letter back */
    public static void tileIcon(TextView t, android.graphics.Bitmap b) {
        Context c = t.getContext();
        if (b == null) { t.setTextColor(col(c, R.color.pn_on_primary)); t.setBackground(ThemeParts.cover(c, round(col(c, R.color.pn_primary), ThemeParts.radius(c, ThemeParts.Part.COVER, dp(c, 16)), 0, 0), dp(c, 16))); return; }
        android.graphics.drawable.Drawable d = new android.graphics.drawable.BitmapDrawable(c.getResources(), b);
        t.setBackground(ThemeParts.cover(c, d, dp(c, 16)));
        t.setTextColor(android.graphics.Color.TRANSPARENT);   // only hidden, so the letter is still there if the tile is reused for another game
        t.setOutlineProvider(new android.view.ViewOutlineProvider() {
            @Override public void getOutline(View v, android.graphics.Outline o) { o.setRoundRect(0, 0, v.getWidth(), v.getHeight(), ThemeParts.radius(c, ThemeParts.Part.COVER, dp(c, 16))); }
        });
        t.setClipToOutline(true);
    }

    // ---- Containers ----

    /** A card: rounded, a hairline peel edge, vertical, 18 dp inside */
    public static LinearLayout card(Context c) {
        LinearLayout l = new LinearLayout(c);
        l.setOrientation(LinearLayout.VERTICAL);
        l.setBackground(ThemeParts.surface(c, ThemeParts.Part.CARD, col(c, R.color.pn_card), dp(c, 20), col(c, R.color.pn_card_stroke), dp(c, 1)));
        int p = dp(c, 18);
        l.setPadding(p, p, p, p);
        return l;
    }

    /** A card for list rows (settings, the Readiness check): the rows reach close to its edges */
    public static LinearLayout listCard(Context c) {
        LinearLayout l = card(c);
        l.setPadding(dp(c, 6), dp(c, 6), dp(c, 6), dp(c, 6));
        return l;
    }

    /** A card inside a card: the tint color, no edge */
    public static LinearLayout inner(Context c, int fillRes) {
        LinearLayout l = new LinearLayout(c);
        l.setOrientation(LinearLayout.VERTICAL);
        l.setBackground(ThemeParts.surface(c, ThemeParts.Part.INNER, col(c, fillRes), dp(c, 16), 0, 0));
        int p = dp(c, 14);
        l.setPadding(p, p, p, p);
        return l;
    }

    public static LinearLayout row(Context c) {
        LinearLayout r = new LinearLayout(c);
        r.setOrientation(LinearLayout.HORIZONTAL);
        r.setGravity(Gravity.CENTER_VERTICAL);
        return r;
    }

    public static LinearLayout.LayoutParams fill() { return new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT); }
    public static LinearLayout.LayoutParams wrap() { return new LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT); }
    public static LinearLayout.LayoutParams weight() { return new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1); }

    /** Adds v to a vertical parent with a gap above it (none for the first child) */
    public static <V extends View> V add(LinearLayout parent, V v, int gapDp) { return add(parent, v, gapDp, fill()); }
    public static <V extends View> V add(LinearLayout parent, V v, int gapDp, LinearLayout.LayoutParams lp) {
        if (parent.getChildCount() > 0) lp.topMargin = dp(parent.getContext(), gapDp);
        parent.addView(v, lp);
        return v;
    }

    public static View spacer(Context c) { View v = new View(c); v.setLayoutParams(new LinearLayout.LayoutParams(0, 1, 1)); return v; }

    /** A thin line between a sheet's groups */
    public static View divider(Context c) {
        View v = new View(c);
        v.setBackgroundColor(col(c, R.color.pn_card_stroke));
        v.setLayoutParams(new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(c, 1)));
        return v;
    }

    // ---- Pages ----

    /**
     * A page's scrolling column, added to a frame: the same gutter and top spacing on every screen, clear of the status bar, the navigation bar and a cutout (edge
     * to edge, targetSdk 35), at a readable width centered on a wide window, with a cream scrim under the status bar so scrolled cards never run under the clock.
     * Returns the column to fill.
     */
    public static LinearLayout page(Activity a, FrameLayout frame, int maxWidthDp) { return page(a, frame, maxWidthDp, false); }

    /** The same; with a bar below the page (ReleasePage's Update / Later), which takes the navigation bar's inset itself: the page keeps a plain 16 dp under its last row */
    public static LinearLayout page(Activity a, FrameLayout frame, int maxWidthDp, boolean barBelow) {
        // Edge to edge on every Android: from Android 15 targetSdk 35 makes it so, but before it the window keeps its content clear of the bars itself and
        // consumes the insets, so the listener below never ran and the column had no gutter and no width limit (cards from edge to edge on Android 13)
        WindowCompat.setDecorFitsSystemWindows(a.getWindow(), false);
        View scrim = new View(a);
        ThemeParts.paint(scrim, ThemeParts.Part.TOPBAR, (col(a, R.color.pn_bg) & 0x00FFFFFF) | 0xEE000000);
        ScrollView scroll = new ScrollView(a);
        scroll.setFillViewport(true);
        scroll.setFocusable(false);   // else a pad's first focus could be the whole page, framed; it still scrolls from the part that has the focus
        scroll.setClipToPadding(false);
        scroll.setScrollBarStyle(View.SCROLLBARS_OUTSIDE_OVERLAY);
        LinearLayout content = new LinearLayout(a);
        content.setOrientation(LinearLayout.VERTICAL);
        scroll.addView(content, new FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        frame.addView(scroll, new FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));
        frame.addView(scrim, new FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0));
        scrim.setAlpha(0f);   // only with something under the clock: at the page's top it would cut through the backdrop
        scroll.setOnScrollChangeListener((v, x, y, ox, oy) -> scrim.setAlpha(Math.min(1f, y / (float) dp(a, 16))));
        // set fallback centered padding immediately and re-request insets on attach so recreate/theme switch never leaves zero margins
        int w0 = a.getResources().getDisplayMetrics().widthPixels;
        int gutter0 = dp(a, a.getResources().getConfiguration().screenWidthDp < 360 ? 16 : 20);
        int side0 = Math.max(gutter0, (w0 - dp(a, maxWidthDp)) / 2);
        scroll.setPadding(side0, dp(a, 8), side0, barBelow ? dp(a, 16) : dp(a, 24));
        scroll.setOnApplyWindowInsetsListener((v, in) -> {
            Insets i = WindowInsetsCompat.toWindowInsetsCompat(in, v).getInsets(WindowInsetsCompat.Type.systemBars() | WindowInsetsCompat.Type.displayCutout());   // androidx: Android 10 too
            int w = a.getResources().getDisplayMetrics().widthPixels;
            int gutter = dp(a, a.getResources().getConfiguration().screenWidthDp < 360 ? 16 : 20);
            int side = Math.max(gutter, (w - i.left - i.right - dp(a, maxWidthDp)) / 2);
            v.setPadding(side + i.left, i.top + dp(a, 8), side + i.right, barBelow ? dp(a, 16) : i.bottom + dp(a, 24));
            scrim.getLayoutParams().height = i.top;
            scrim.requestLayout();
            return in;
        });
        if (frame.isAttachedToWindow()) frame.requestApplyInsets();   // a page built after the first layout gets the insets again (else it starts under the status bar)
        else frame.addOnAttachStateChangeListener(new View.OnAttachStateChangeListener() {
            @Override public void onViewAttachedToWindow(View v) { v.removeOnAttachStateChangeListener(this); v.requestApplyInsets(); }
            @Override public void onViewDetachedFromWindow(View v) {}
        });
        return content;
    }

    /** A page's header, the same on every screen: 56 dp high; a leading view (the app's mark, or a back button), the title, and an optional trailing button */
    public static LinearLayout header(Context c, View leading, CharSequence title, View trailing) { return header(c, leading, title, null, trailing); }

    /** The same, with a small line under the title in the accent yellow (Home: the build identifier, Prefs.buildId), or none when null */
    public static LinearLayout header(Context c, View leading, CharSequence title, CharSequence subtitle, View trailing) {
        LinearLayout h = row(c);
        h.setMinimumHeight(dp(c, 56));
        if (leading != null) h.addView(leading);
        TextView t = title(c, title);
        t.setAccessibilityHeading(true);
        int pad = dp(c, leading != null ? 14 : 4);
        if (subtitle == null) {
            t.setPadding(pad, 0, dp(c, 8), 0);
            h.addView(t, weight());
        } else {
            LinearLayout col = new LinearLayout(c);
            col.setOrientation(LinearLayout.VERTICAL);
            col.setPadding(pad, 0, dp(c, 8), 0);
            col.addView(t);
            TextView s = text(c, subtitle, 11, R.color.pn_accent, 600);
            s.setMaxLines(3);   // the build tag and its commit wrap rather than end in an ellipsis
            s.setEllipsize(TextUtils.TruncateAt.END);
            s.setTextIsSelectable(true);
            col.addView(s);
            h.addView(col, weight());
        }
        if (trailing != null) h.addView(trailing);
        return h;
    }

    /** The back button of a page's header */
    public static ImageView back(Context c, View.OnClickListener l) { return iconButton(c, R.drawable.ic_back, "Back", Kind.TONAL, l); }

    /**
     * Makes a card one touch target that a D-pad or controller can reach: focusable, with an accent ring while focused (the ring replaces the edge, so nothing moves),
     * and l on a tap or the controller's confirm button. The card's own buttons stay separate stops
     */
    public static void focusCard(Context c, LinearLayout card, View.OnClickListener l) {
        android.graphics.drawable.StateListDrawable s = new android.graphics.drawable.StateListDrawable();
        s.addState(new int[]{android.R.attr.state_focused}, ThemeParts.surface(c, ThemeParts.Part.CARD, col(c, R.color.pn_card), dp(c, 20), col(c, R.color.pn_accent), dp(c, 2.5f)));
        s.addState(new int[]{}, card.getBackground());
        card.setBackground(s);
        card.setFocusable(true);
        card.setClickable(true);
        card.setOnClickListener(l);
    }

    /** A state line as a pill (the tint, a hairline edge), like the state chip of the settings pages; the words and their color are set by status() */
    public static TextView pill(TextView t) {
        Context c = t.getContext();
        t.setBackground(ThemeParts.surface(c, ThemeParts.Part.PILL, col(c, R.color.pn_tint), dp(c, 999), col(c, R.color.pn_card_stroke), dp(c, 1)));
        t.setPadding(dp(c, 10), dp(c, 4), dp(c, 12), dp(c, 4));
        return t;
    }

    /** A group's label with an action at its right ("Your games" and Add game) */
    public static LinearLayout sectionHeader(Context c, CharSequence label, View action) {
        LinearLayout top = row(c);
        top.addView(section(c, label), weight());
        top.addView(action);
        return top;
    }

    // ---- Buttons ----

    private static void style(Context c, View b, Kind k, float radiusDp) {
        int fill, stroke = 0;
        switch (k) {
            case PRIMARY: fill = col(c, R.color.pn_primary); break;
            case TONAL: fill = col(c, R.color.pn_tint); break;
            case SOFT: fill = Color.TRANSPARENT; stroke = col(c, R.color.pn_card_stroke); break;
            case DANGER: fill = col(c, R.color.pn_danger_tint); break;
            default: fill = Color.TRANSPARENT; break;
        }
        b.setBackground(ThemeParts.pressable(c, k == Kind.PRIMARY ? ThemeParts.Part.PRIMARY : ThemeParts.Part.BUTTON, fill, dp(c, radiusDp), stroke, stroke != 0 ? dp(c, 1.5f) : 0));
    }

    private static int textColor(Kind k) {
        switch (k) {
            case PRIMARY: return R.color.pn_on_primary;
            case DANGER: return R.color.pn_danger;
            case QUIET: return R.color.pn_accent;
            default: return R.color.pn_text;
        }
    }

    /**
     * A button: 48 dp high, 14 dp corners, one line (labels are kept short; the button grows to fit its label, and a half-width one ellipsizes rather than wraps).
     * PRIMARY the primary colour, TONAL the soft tint, SOFT an outline, DANGER red-orange on its tint, QUIET text only in the accent. Disabled ones fade
     */
    public static Button button(Context c, CharSequence s, Kind k, View.OnClickListener l) {
        Button b = new Button(c) {
            @Override public void setEnabled(boolean on) { super.setEnabled(on); setAlpha(on ? 1f : 0.42f); }
        };
        b.setText(s);
        b.setAllCaps(false);
        b.setTextSize(15);
        b.setTypeface(face(k == Kind.PRIMARY ? 700 : 600));
        b.setLetterSpacing(0f);
        b.setStateListAnimator(null);
        b.setMinWidth(dp(c, 64));
        b.setMinimumWidth(dp(c, 64));
        b.setMinHeight(dp(c, 48));
        b.setMinimumHeight(dp(c, 48));
        int h = dp(c, k == Kind.QUIET ? 12 : 18);
        b.setPadding(h, 0, h, 0);
        b.setSingleLine(true);
        b.setEllipsize(TextUtils.TruncateAt.END);
        b.setGravity(Gravity.CENTER);
        b.setIncludeFontPadding(false);
        b.setTextColor(col(c, textColor(k)));
        style(c, b, k, 14);
        b.setOnClickListener(Feel.button(l));   // a button's tap clicks and dips (Feel; null stays null)
        return b;
    }

    /** A card's big action (Play, Prepare, Add game): an icon and a label centered, 56 dp high; setText changes the label, setIcon the icon */
    public static final class Action extends LinearLayout {
        public final ImageView icon;
        public final TextView label;
        public final Kind kind;

        public Action(Context c, int drawable, CharSequence s, Kind k, View.OnClickListener l) {
            super(c);
            kind = k;
            setOrientation(HORIZONTAL);
            setGravity(Gravity.CENTER);
            setMinimumHeight(dp(c, 56));
            setPadding(dp(c, 20), 0, dp(c, 20), 0);
            style(c, this, k, 16);
            setClickable(true);
            setFocusable(true);
            icon = new ImageView(c);
            icon.setImportantForAccessibility(IMPORTANT_FOR_ACCESSIBILITY_NO);
            addView(icon, new LinearLayout.LayoutParams(dp(c, 22), dp(c, 22)));
            label = text(c, s, 17, textColor(k), 700);
            label.setSingleLine(true);
            label.setIncludeFontPadding(false);
            LinearLayout.LayoutParams lp = wrap();
            lp.leftMargin = dp(c, 10);
            addView(label, lp);
            setIcon(drawable);
            setContentDescription(s);
            setOnClickListener(l);
        }

        public void setText(CharSequence s) { label.setText(s); setContentDescription(s); }

        public void setIcon(int drawable) {
            icon.setImageDrawable(drawable == 0 ? null : Ui.icon(getContext(), drawable, textColor(kind)));
            icon.setVisibility(drawable == 0 ? GONE : VISIBLE);
        }

        @Override public void setEnabled(boolean on) { super.setEnabled(on); setAlpha(on ? 1f : 0.42f); }
        @Override public CharSequence getAccessibilityClassName() { return Button.class.getName(); }
    }

    public static Action action(Context c, int drawable, CharSequence s, Kind k, View.OnClickListener l) { return new Action(c, drawable, s, k, l); }

    /** A square icon button, 44 dp, 14 dp corners (a page's back and settings buttons, a card's ⋯) */
    public static ImageView iconButton(Context c, int drawable, String description, Kind k, View.OnClickListener l) {
        ImageView v = new ImageView(c);
        v.setImageDrawable(icon(c, drawable, R.color.pn_text));
        v.setScaleType(ImageView.ScaleType.CENTER);
        style(c, v, k, 14);
        v.setContentDescription(description);
        v.setClickable(true);
        v.setFocusable(true);
        v.setOnClickListener(l);
        v.setLayoutParams(new LinearLayout.LayoutParams(dp(c, 44), dp(c, 44)));
        return v;
    }

    /** A card's ⋯ (Manage): borderless */
    public static ImageView more(Context c, String description, View.OnClickListener l) { return iconButton(c, R.drawable.ic_more, description, Kind.QUIET, l); }

    /** Two buttons side by side, each half the width */
    public static LinearLayout pair(Context c, View a, View b) {
        LinearLayout r = row(c);
        r.addView(a, weight());
        if (b != null) {
            LinearLayout.LayoutParams lp = weight();
            lp.leftMargin = dp(c, 10);
            r.addView(b, lp);
        }
        return r;
    }

    /** The app's mark in the chosen theme (Home's header) */
    public static ImageView badge(Context c, int sizeDp) { return Themes.badge(c, sizeDp); }

    public static ProgressBar progress(Context c) {
        ProgressBar bar = new ProgressBar(c, null, android.R.attr.progressBarStyleHorizontal);
        bar.setProgressTintList(ColorStateList.valueOf(col(c, R.color.pn_primary_deep)));
        bar.setProgressBackgroundTintList(ColorStateList.valueOf(col(c, R.color.pn_card_stroke)));
        bar.setScaleY(1.6f);
        return bar;
    }

    // ---- List rows ----

    /**
     * One row of a list card or a sheet: an emoji tile, a one-line title over its value across the whole width (up to three lines: the value, or for a switch what its
     * state does, says(…)), a short status line when the setting needs something (status(…): "Needs Prepare again: …"), its tags on a line of their own (so they never
     * squeeze the text), a muted note, and a chevron (or a switch); the whole row is the touch target (a switch row's tap flips the switch). Compact: 52 dp high, 36 dp tiles
     */
    public static final class Setting {
        public final LinearLayout view;
        public final TextView title, value, status, tag, badge, note;   // tag: Recommended / Changed (Ui.tag); badge: a fixed label such as Experimental; note: a muted line under them
        public final TextView tile;
        private final LinearLayout tags;   // the line of the badge and the tag
        public Switch toggle;

        public Setting(Context c, String emoji, String title, View.OnClickListener l) {
            view = row(c);
            view.setPadding(dp(c, 10), dp(c, 7), dp(c, 10), dp(c, 7));
            view.setMinimumHeight(dp(c, 52));
            view.setBackground(ThemeParts.pressable(c, ThemeParts.Part.ROW, Color.TRANSPARENT, dp(c, 12), 0, 0));
            view.setOnClickListener(Feel.row(l));   // a row's tap ticks and dips (Feel; null stays null)
            tile = text(c, emoji, 17, R.color.pn_text, 400);
            tile.setGravity(Gravity.CENTER);
            tile.setIncludeFontPadding(false);
            tile.setBackground(ThemeParts.surface(c, ThemeParts.Part.TILE, col(c, R.color.pn_tint), dp(c, 11), 0, 0));
            tile.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
            view.addView(tile, new LinearLayout.LayoutParams(dp(c, 36), dp(c, 36)));
            LinearLayout col = new LinearLayout(c);
            col.setOrientation(LinearLayout.VERTICAL);
            col.setPadding(dp(c, 12), 0, dp(c, 8), 0);
            this.title = text(c, title, 15, R.color.pn_text, 600);
            this.title.setMaxLines(3);   // one line at the normal font scale (titles are kept short); a large font scale wraps it rather than cut it
            this.title.setEllipsize(TextUtils.TruncateAt.END);
            col.addView(this.title);
            value = small(c, "");
            value.setMaxLines(8);
            value.setEllipsize(TextUtils.TruncateAt.END);
            value.setVisibility(View.GONE);   // shown by value(…) when there is one
            LinearLayout.LayoutParams vp = fill();
            vp.topMargin = dp(c, 1);
            col.addView(value, vp);
            status = text(c, "", 12, R.color.pn_danger, 600);
            status.setMaxLines(2);
            status.setVisibility(View.GONE);   // shown by status(…)
            LinearLayout.LayoutParams sp = fill();
            sp.topMargin = dp(c, 2);
            col.addView(status, sp);
            tags = row(c);
            badge = Ui.tag(c, "", true);
            badge.setVisibility(View.GONE);
            LinearLayout.LayoutParams bp = wrap();
            bp.setMarginEnd(dp(c, 6));
            tags.addView(badge, bp);
            tag = Ui.tag(c, "", false);
            tag.setVisibility(View.GONE);
            tags.addView(tag, wrap());
            tags.setVisibility(View.GONE);
            LinearLayout.LayoutParams lp = wrap();
            lp.topMargin = dp(c, 3);
            col.addView(tags, lp);
            note = small(c, "");
            note.setMaxLines(8);
            note.setEllipsize(TextUtils.TruncateAt.END);
            note.setVisibility(View.GONE);   // shown by note(…)
            col.addView(note);
            view.addView(col, weight());
        }

        private void line() {
            tags.setVisibility(tag.getVisibility() == View.VISIBLE || badge.getVisibility() == View.VISIBLE ? View.VISIBLE : View.GONE);
        }

        public Setting chevron(Context c) {
            ImageView ch = new ImageView(c);
            ch.setImageDrawable(icon(c, R.drawable.ic_chevron, R.color.pn_text_2));
            ch.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
            view.addView(ch, new LinearLayout.LayoutParams(dp(c, 20), dp(c, 20)));
            return this;
        }

        /** A switch at the end; a tap anywhere on a row without its own action flips it (when it is enabled) */
        public Setting toggle(Context c, boolean on, android.widget.CompoundButton.OnCheckedChangeListener l) {
            toggle = new Switch(c);
            toggle.setChecked(on);
            toggle.setOnCheckedChangeListener((b, x) -> { Feel.toggled(b, x); if (l != null) l.onCheckedChanged(b, x); says(); });   // the value line follows the switch (says)   // Feel.toggled, a switch's haptic
            view.addView(toggle);
            if (!view.hasOnClickListeners()) view.setOnClickListener(v -> { if (toggle.isEnabled()) toggle.toggle(); });
            return this;
        }

        public Setting value(CharSequence s) { value.setText(s); value.setVisibility(s == null || s.length() == 0 ? View.GONE : View.VISIBLE); return this; }
        /** What the setting needs before it works, in a short line of its own under the value (null: none), so the value still says what the setting does */
        public Setting status(CharSequence s) { status.setText(s); status.setVisibility(s == null || s.length() == 0 ? View.GONE : View.VISIBLE); return this; }
        /** The tag on the tags' line (null: none); warn picks the warning tint (Ui.tag) */
        public Setting tag(Context c, CharSequence s, boolean warn) {
            if (s == null || s.length() == 0) { tag.setVisibility(View.GONE); line(); return this; }
            tag.setText(s); styleTag(c, tag, warn); tag.setVisibility(View.VISIBLE);
            line();
            return this;
        }
        /** A fixed label before the tag (Experimental), in the warning tint (null: none) */
        public Setting badge(CharSequence s) {
            badge.setText(s == null ? "" : s);
            badge.setVisibility(s == null || s.length() == 0 ? View.GONE : View.VISIBLE);
            line();
            return this;
        }
        /** The muted line under the value (null: none) */
        public Setting note(CharSequence s) { note.setText(s); note.setVisibility(s == null || s.length() == 0 ? View.GONE : View.VISIBLE); return this; }

        private CharSequence onText, offText;
        /** A switch row's value line in words for each state (what On does, what Off does): it follows the switch, so it never contradicts it */
        public Setting says(CharSequence on, CharSequence off) { onText = on; offText = off; says(); return this; }
        private void says() { if (toggle != null && (onText != null || offText != null)) value(toggle.isChecked() ? onText : offText); }

        /** A row that belongs to the row above it (Resolution's Window, the Upscaler's sharpness): set in, with a smaller tile */
        public Setting sub() {
            Context c = view.getContext();
            view.setPaddingRelative(dp(c, 30), dp(c, 4), dp(c, 10), dp(c, 4));
            view.setMinimumHeight(dp(c, 46));
            LinearLayout.LayoutParams lp = (LinearLayout.LayoutParams) tile.getLayoutParams();
            lp.width = lp.height = dp(c, 28);
            tile.setLayoutParams(lp);
            tile.setTextSize(14);
            title.setTextSize(14);
            return this;
        }
    }

    /** A choice of a few words side by side in one rounded track (Recommended | Custom): the picked one on the primary colour. pick gets the index when the player picks another */
    public static final class Segmented extends LinearLayout {
        private final TextView[] items;
        private int selected;

        public Segmented(Context c, String[] labels, int sel, java.util.function.IntConsumer pick) {
            super(c);
            setOrientation(HORIZONTAL);
            setBackground(ThemeParts.surface(c, ThemeParts.Part.PILL, col(c, R.color.pn_tint), dp(c, 14), col(c, R.color.pn_card_stroke), dp(c, 1)));
            int p = dp(c, 3);
            setPadding(p, p, p, p);
            items = new TextView[labels.length];
            for (int k = 0; k < labels.length; k++) {
                int i = k;
                TextView t = text(c, labels[k], 14, R.color.pn_text, 700);
                t.setGravity(Gravity.CENTER);
                t.setSingleLine(true);
                t.setEllipsize(TextUtils.TruncateAt.END);
                t.setMinHeight(dp(c, 40));
                t.setPadding(dp(c, 10), 0, dp(c, 10), 0);
                t.setClickable(true);
                t.setFocusable(true);
                t.setOnClickListener(v -> { if (i != selected) { Feel.picked(v); select(i); ThemeParts.picked(v); pick.accept(i); } });   // Feel.picked, the choice's haptic
                items[k] = t;
                addView(t, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
            }
            select(sel);
        }

        public void select(int k) {
            selected = k;
            Context c = getContext();
            for (int i = 0; i < items.length; i++) {
                boolean on = i == k;
                items[i].setBackground(on && !ThemeParts.slides(c) ? ThemeParts.surface(c, ThemeParts.Part.PRIMARY, col(c, R.color.pn_primary), dp(c, 11), 0, 0) : ThemeParts.pressable(c, ThemeParts.Part.ROW, Color.TRANSPARENT, dp(c, 11), 0, 0));
                items[i].setTextColor(col(c, on ? R.color.pn_on_primary : R.color.pn_text_2));
                items[i].setSelected(on);
            }
            ThemeParts.slide(this, items[k], ThemeParts.Part.PRIMARY, col(c, R.color.pn_primary), dp(c, 11));
        }
    }

    /**
     * A page's tabs under its header (a game's page: Performance, Saves, Storage): the words in a row that scrolls sideways when they do not fit, the current
     * one in the accent over a short bar, a hairline under them all. pick gets the index when the player picks another
     */
    public static LinearLayout tabs(Context c, String[] labels, int sel, java.util.function.IntConsumer pick) {
        LinearLayout out = new LinearLayout(c);
        out.setOrientation(LinearLayout.VERTICAL);
        android.widget.HorizontalScrollView hs = new android.widget.HorizontalScrollView(c);
        hs.setHorizontalScrollBarEnabled(false);
        hs.setOverScrollMode(View.OVER_SCROLL_NEVER);
        LinearLayout row = row(c);
        for (int k = 0; k < labels.length; k++) {
            int i = k;
            boolean on = k == sel;
            LinearLayout tab = new LinearLayout(c);
            tab.setOrientation(LinearLayout.VERTICAL);
            TextView t = text(c, labels[k], 15, on ? R.color.pn_accent : R.color.pn_text_2, on ? 700 : 600);
            t.setSingleLine(true);
            t.setGravity(Gravity.CENTER);
            t.setPadding(dp(c, 12), dp(c, 10), dp(c, 12), dp(c, 8));
            tab.addView(t);
            View bar = new View(c);
            bar.setBackground(ThemeParts.surface(c, ThemeParts.Part.TAB, col(c, R.color.pn_accent), dp(c, 2), 0, 0));
            bar.setVisibility(on ? View.VISIBLE : View.INVISIBLE);
            LinearLayout.LayoutParams bl = new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(c, 3));
            bl.leftMargin = bl.rightMargin = dp(c, 8);
            tab.addView(bar, bl);
            tab.setBackground(ThemeParts.pressable(c, ThemeParts.Part.ROW, on ? ThemeParts.selected(c, col(c, R.color.pn_tint)) : Color.TRANSPARENT, dp(c, 10), 0, 0));
            tab.setClickable(true);
            tab.setFocusable(true);
            tab.setSelected(on);
            tab.setContentDescription(labels[k] + (on ? ", tab, selected" : ", tab"));
            tab.setOnClickListener(v -> { if (i != sel) pick.accept(i); });
            row.addView(tab, wrap());
        }
        hs.addView(row);
        out.addView(hs, fill());
        out.addView(divider(c));
        return out;
    }

    /** One entry of a page's side rail (wide screens: the sections of Game settings): an emoji and a label, the current one on the tint in the accent */
    public static TextView navItem(Context c, String emoji, CharSequence label, boolean selected, View.OnClickListener l) {
        TextView t = text(c, emoji + "   " + label, 15, selected ? R.color.pn_accent : R.color.pn_text, selected ? 700 : 600);
        t.setSingleLine(true);
        t.setEllipsize(TextUtils.TruncateAt.END);
        t.setGravity(Gravity.CENTER_VERTICAL);
        t.setMinHeight(dp(c, 46));
        t.setPadding(dp(c, 14), 0, dp(c, 12), 0);
        t.setBackground(ThemeParts.pressable(c, ThemeParts.Part.ROW, selected ? col(c, R.color.pn_tint) : Color.TRANSPARENT, dp(c, 12), 0, 0));
        t.setClickable(true);
        t.setFocusable(true);
        t.setSelected(selected);
        t.setContentDescription(label);
        t.setOnClickListener(Feel.nav(l));   // a rail entry clicks, and its section's pane enters (Feel)
        return t;
    }

    /** A page's state chip under its header ("Adreno 840 · Qualcomm 842.44"): a leaf dot and the words, on the tint */
    public static TextView statusChip(Context c, CharSequence s) {
        TextView t = text(c, "", 12, R.color.pn_text, 600);
        t.setSingleLine(true);
        t.setEllipsize(TextUtils.TruncateAt.END);
        t.setBackground(ThemeParts.surface(c, ThemeParts.Part.PILL, col(c, R.color.pn_tint), dp(c, 999), col(c, R.color.pn_card_stroke), dp(c, 1)));
        t.setPadding(dp(c, 10), dp(c, 5), dp(c, 12), dp(c, 5));
        statusChip(t, s);
        return t;
    }

    /** A state chip's words again (they become known later) */
    public static void statusChip(TextView t, CharSequence s) {
        android.text.SpannableString sp = new android.text.SpannableString("●  " + s);
        sp.setSpan(new android.text.style.ForegroundColorSpan(col(t.getContext(), R.color.pn_leaf)), 0, 1, 0);
        t.setText(sp);
        t.setContentDescription(s);
    }

    /** A small rounded tag (a row's "Recommended" or "Changed"): the accent on the tint, or with warn the danger colour on the warning tint; both read in light and dark */
    public static TextView tag(Context c, CharSequence s, boolean warn) {
        TextView t = text(c, s, 11, R.color.pn_accent, 700);
        t.setSingleLine(true);
        t.setPadding(dp(c, 8), dp(c, 2), dp(c, 8), dp(c, 2));
        styleTag(c, t, warn);
        return t;
    }
    private static void styleTag(Context c, TextView t, boolean warn) {
        t.setTextColor(col(c, warn ? R.color.pn_danger : R.color.pn_accent));
        t.setBackground(ThemeParts.surface(c, ThemeParts.Part.PILL, col(c, warn ? R.color.pn_warn_tint : R.color.pn_tint), dp(c, 999), 0, 0));
    }

    // ---- Dialogs ----

    /** A dialog with this view as its column (Sheet: it scrolls, on the panel's edges, with its spacing): every custom dialog view goes through here */
    public static Sheet sheet(Activity a, CharSequence title, View content) {
        if (content instanceof ViewGroup) content.setPadding(0, 0, 0, 0);   // the column's room is the sheet's (a lone field keeps its own inner room)
        return new Sheet(a).setTitle(title).setView(content);
    }

    /**
     * Asks before something is deleted or forgotten: what goes and what stays, in the message; the yes button in the danger color, Cancel the default.
     */
    public static void confirmDanger(Activity a, String title, CharSequence message, String yes, Runnable r) {
        AlertDialog d = new Sheet(a).setTitle(title).setMessage(message)
                .setPositiveButton(yes, (x, w) -> r.run()).setNegativeButton("Cancel", null).create();
        d.setOnShowListener(x -> {
            Button b = d.getButton(AlertDialog.BUTTON_POSITIVE);
            if (b != null) b.setTextColor(col(a, R.color.pn_danger));
            Button n = d.getButton(AlertDialog.BUTTON_NEGATIVE);
            PadFocus.watch(d.getWindow());   // the frame shows on Cancel from the start
            if (n != null) n.requestFocus();
        });
        d.show();
    }
}
