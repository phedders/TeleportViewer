package org.teleportviewer;

import android.content.Context;

/** Persistent playback settings. */
public final class Settings {
    private static final String PREFS = "teleport-viewer";
    private static final String LOW_LATENCY = "low_latency";

    private Settings() {
    }

    /**
     * Low latency drops frames that are no longer current. Turning it off
     * decodes every frame in order, which can increase latency if the device
     * cannot keep up, but never skips video.
     */
    public static boolean lowLatency(Context context) {
        return context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
                .getBoolean(LOW_LATENCY, true);
    }

    public static void setLowLatency(Context context, boolean enabled) {
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
                .edit()
                .putBoolean(LOW_LATENCY, enabled)
                .apply();
    }
}
