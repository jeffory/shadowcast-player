package io.github.shadowcast.player;

import android.app.NativeActivity;

/**
 * Thin shim over NativeActivity. The whole app is Rust
 * (libshadowcast_android.so, loaded via the android.app.lib_name meta-data).
 * This class exists as the Java-side home for the USB permission flow, which
 * lands with the UVC capture backend
 * (docs/superpowers/specs/2026-07-09-android-support-design.md, Phase 2).
 */
public class MainActivity extends NativeActivity {
}
