// SPDX-License-Identifier: GPL-3.0-or-later
package org.calamansi.native3ds;

import android.view.Surface;

/**
 * The 3DS backend. The other half is bridge.rs, and what the functions do is said there. Copy this into the app; the
 * library has to be loaded before the first call.
 */
public final class BackendBridge {
    private BackendBridge() {}

    public static native void nativeInit(Class<?> storage, String user, String cache, String files, String nativeLibraries, String packageName, int apiLevel);
    public static native void nativeSurface(boolean second, Surface surface);
    /** On a thread of its own: returns when the title is over. */
    public static native String nativeRun(String path, boolean expectsSecond);
    public static native boolean nativeButton(int code, boolean pressed, boolean controller);
    public static native boolean nativeAxis(int code, float x, float y, boolean controller);
    public static native void nativeControllerGone();
    public static native boolean nativeTouch(boolean second, int action, float x, float y);
    public static native boolean nativeGcReport(byte[] report);
    public static native void nativeStillPicture(int width, int height, byte[] rgba);
    public static native short[] nativeIcon(String path);
    /** The calls are the variants of Call in calls.rs. */
    public static native String nativeCall(String call);
}
