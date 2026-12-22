package org.calamansi.native3ds.ui;

import android.content.Context;
import android.graphics.Rect;
import android.view.View;
import android.widget.ScrollView;

/** What a page scrolls in: under the system's bars, with the row a pad goes to kept clear of them. Android's own leaves the row at the very edge. */
public class PageScroll extends ScrollView {
    public PageScroll(Context c) {
        super(c);
        setFillViewport(true);
        setFocusable(false);   // else a pad's first focus could be the whole page, framed; it still scrolls from the part that has the focus
        setClipToPadding(false);
        setScrollBarStyle(View.SCROLLBARS_OUTSIDE_OVERLAY);
    }

    @Override protected int computeScrollDeltaToGetChildRectOnScreen(Rect r) {
        if (getChildCount() == 0) return 0;
        return delta(getScrollY(), getHeight(), getPaddingTop(), getPaddingBottom(), getChildAt(0).getHeight(), r.top, r.bottom);
    }

    /** How far to scroll from y so that top to bottom shows between the paddings; of what is taller, its top. */
    static int delta(int y, int height, int above, int below, int content, int top, int bottom) {
        int to = Math.max(y, bottom + below - height);
        to = Math.min(to, top - above);
        return Math.max(0, Math.min(to, above + content + below - height)) - y;
    }
}
