// From Peanuts Native (GPL-3.0-or-later), app/src/main/java/dev/peanuts/ui/Icons.java at 1cce6793b, with changes. See THIRD_PARTY_LICENSES.txt
package org.calamansi.native3ds.ui;

import android.content.Context;
import android.content.res.Resources;
import android.graphics.drawable.Drawable;
import android.graphics.drawable.InsetDrawable;
import android.widget.TextView;

import java.util.HashMap;
import java.util.Map;

/**
 * The app's icons (an outline with one filled part; res drawable/pi_*.xml, written by Peanuts Native's scripts/icons.py). Their two
 * colours are theme attributes, ?attr/pnIconInk for the outline and ?attr/pnIconAccent for the filled part, set by a style per use (res values/calamansi_icons.xml):
 * the text colour with that part in the accent, the quieter text colour for a sidebar entry, and the ink of text on the primary colour for a selected one.
 * Both are found by name; an unknown name gives null, and a row keeps its emoji.
 */
public final class Icons {
    private Icons() {}

    /** The two colours: NORMAL (a row's tile), QUIET (a sidebar entry) and ON_PRIMARY (the selected one) */
    public enum Ink {
        NORMAL("CalamansiIcon"), QUIET("CalamansiIconQuiet"), ON_PRIMARY("CalamansiIconOnPrimary");
        final String style;
        Ink(String style) { this.style = style; }
    }

    private static final Map<String, Integer> IDS = new HashMap<>();
    private static final Map<Ink, Resources.Theme> THEMES = new HashMap<>();
    private static int night = -1;
    private static String theme;

    private static int id(Context c, String name, String type) {
        String key = type + "/" + name;
        Integer v = IDS.get(key);
        if (v == null) { v = c.getResources().getIdentifier(name, type, c.getPackageName()); IDS.put(key, v); }
        return v;
    }

    /** The icon named (library, key, …: pi_<name>) in these colours, at its own 24 dp; null when this build has none */
    public static Drawable get(Context c, String name, Ink ink) {
        if (name == null) return null;
        int d = id(c, "pi_" + name.replace('-', '_'), "drawable");
        if (d == 0) return null;
        int mode = c.getResources().getConfiguration().uiMode & android.content.res.Configuration.UI_MODE_NIGHT_MASK;
        String look = Themes.current(c);
        if (mode != night || !look.equals(theme)) { THEMES.clear(); night = mode; theme = look; }   // dark mode or the app's theme changed: the colours resolve again
        Resources.Theme t = THEMES.get(ink);
        if (t == null) {
            int s = id(c, ink.style, "style");
            if (s == 0) return null;
            t = c.getResources().newTheme();
            t.setTo(c.getTheme());
            t.applyStyle(s, true);
            THEMES.put(ink, t);
        }
        try { return c.getResources().getDrawable(d, t); } catch (Resources.NotFoundException e) { return null; }
    }

    /** A row's tile (Ui.Setting: an emoji on the tint, 36 dp) with the icon instead of its emoji, 22 dp in its middle; false when there is no such icon */
    public static boolean tile(TextView tile, String name) {
        Context c = tile.getContext();
        Drawable d = get(c, name, Ink.NORMAL);
        if (d == null) return false;
        int size = tile.getLayoutParams() != null && tile.getLayoutParams().width > 0 ? tile.getLayoutParams().width : PUi.dp(c, 36);
        int inset = Math.max(0, (size - PUi.dp(c, size >= PUi.dp(c, 32) ? 22 : 18)) / 2);
        tile.setText("");
        tile.setForeground(new InsetDrawable(d, inset));
        return true;
    }
}
