# Android Support Phase 3+4 — No-Signal State & Polish Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Kill the no-signal reconnect churn (the "beeping"), make suspend/resume reconnect instant, fix the stuck-splash relaunch, and finish polish (icon, audio error message).

**Architecture:** A `signal_lost` state in `App` distinguishes "device present but HDMI silent" (keep the stream + audio alive, show a "No signal" overlay, release the wake lock) from real disconnects. Java gains lifecycle symmetry: `onStop` closes the USB connection, `onStart` re-opens it with a fresh fd (eliminates the ~25 s post-resume churn), and `onDestroy` exits the process when finishing (winit event loops can't be restarted in-process — the stuck-splash cause).

**Tech Stack:** existing app.rs state machine; plain Java; imagemagick for icons.

**Spec:** `docs/superpowers/specs/2026-07-09-android-support-design.md` (Phases 3–4) + Phase 2 on-device findings in `.superpowers/sdd/progress.md`.

**Phase 3 status:** audio passthrough + volume were already verified working on-device in Phase 2 — the only remaining audio item is the misleading Android error message (folded into Task 3).

## Global Constraints

- Desktop builds green: `cargo build --release && cargo test && cargo clippy -- -D warnings && cargo fmt --check`; root `Cargo.lock` unchanged. Known env-dependent baseline failure `config::tests::load_missing_file_returns_default` acceptable, nothing else.
- Task 1 changes shared desktop+android code (app.rs) — it must be behavior-improving on both, cfg-free where possible.
- Android build: `cd android && ./gradlew assembleDebug` (cargo-ndk `-P` uppercase; jniLibs gitignored).
- Test device: Galaxy Z Fold SM-F966B (Wi-Fi ADB), ShadowCast 3 attached. Foldable screencap: `adb shell screencap -p /data/local/tmp/s.png` + pull (exec-out broken).
- Commits on `feat/android-support`, messages end with `Co-Authored-By: Claude Fable 5 <noreply@anthropic.com>`.

---

### Task 1: No-signal state machine (desktop-neutral)

**Files:**
- Modify: `src/app.rs` (no-frame threshold branch ~line 822–845, error branch ~line 846, frame-received branch ~line 780, `should_inhibit_sleep` + tests, disconnected-overlay egui block, `suspended()`, struct + `new()`)

**Interfaces:**
- Produces: `App.signal_lost: bool`; overlay shows "No signal" when `source_connected && signal_lost`. Task 4 verifies on device.

Current bug: when the ShadowCast's HDMI input is down it delivers ZERO frames; after `NO_FRAME_DISCONNECT_THRESHOLD` (~2 s) the app tears down the source AND audio, then `try_reconnect` re-opens both every 2 s forever — audible audio pops each cycle, wasted USB/CPU. The device is still present; only the signal is gone.

- [ ] **Step 1: Add the state field**

Struct (after `source_connected: bool,`):

```rust
    /// Device is open and streaming but delivering no frames — the capture
    /// card's HDMI input has no signal (e.g. the console is asleep). Distinct
    /// from a disconnect: the source and audio stay alive, we just show a
    /// "No signal" overlay and allow the machine to sleep again.
    signal_lost: bool,
```

`new()` (after `source_connected: false,`): `signal_lost: false,`

- [ ] **Step 2: Rewrite the no-frame threshold branch (app.rs ~822–845)**

Replace the body of the `if self.no_frame_count >= NO_FRAME_DISCONNECT_THRESHOLD && self.source_connected` block with:

```rust
                                if !self.signal_lost {
                                    log::warn!(
                                        "Video source silent for {} redraws; no signal at the capture input",
                                        self.no_frame_count
                                    );
                                }
                                // The device is still attached and the stream
                                // is open — do NOT tear down video or audio
                                // (rebuilding them every 2s caused audible
                                // audio pops and USB churn). Just blank the
                                // display and flag the state.
                                self.signal_lost = true;
                                if let Some(renderer) = &mut self.renderer {
                                    renderer.clear_frame();
                                }
                                self.last_frame_data = None;
                                self.no_frame_count = 0;
```

(Note: `source_connected`, `audio_connected`, and `video_source` are deliberately left untouched. The `&& self.source_connected` condition stays — but since we no longer clear it, add `&& !self.signal_lost` is NOT wanted either: the count resets to 0 each trigger and the log is guarded, so re-triggering every ~2 s in the silent state is cheap and keeps the branch simple.)

- [ ] **Step 3: Clear the flag when frames flow or the source really dies**

In the `Ok(Some(frame))` branch, next to `self.no_frame_count = 0;` add:

```rust
                            if self.signal_lost {
                                self.signal_lost = false;
                                log::info!("Video signal restored");
                            }
```

In the `Err` disconnect branch (inside `if self.source_error_count >= DISCONNECT_THRESHOLD ...`), after `self.audio_connected = false;` add `self.signal_lost = false;` (a real disconnect supersedes the no-signal state). Also add `self.signal_lost = false;` to `suspended()` alongside `self.source_connected = false;`.

- [ ] **Step 4: Wake lock — allow sleep during no-signal**

Change `should_inhibit_sleep` and BOTH `update_wake_lock` bodies (desktop + android) to pass the new argument:

```rust
/// Whether the machine should be kept awake. True while a live source is
/// actually delivering frames (playback) or a recording is in progress.
/// A connected-but-signal-less source does NOT inhibit sleep — hours of
/// "No signal" shouldn't keep the display burning.
fn should_inhibit_sleep(source_connected: bool, signal_lost: bool, is_recording: bool) -> bool {
    (source_connected && !signal_lost) || is_recording
}
```

Call sites: `should_inhibit_sleep(self.source_connected, self.signal_lost, self.toolbar.is_recording)`.

Update the existing unit tests for the new arity (pass `false` for `signal_lost` in the three current tests) and add:

```rust
    #[test]
    fn no_signal_allows_sleep() {
        // Device attached but HDMI silent → let the machine sleep.
        assert!(!should_inhibit_sleep(true, true, false));
        // ...unless a recording is running.
        assert!(should_inhibit_sleep(true, true, true));
    }
```

- [ ] **Step 5: "No signal" overlay**

In the `RedrawRequested` egui section: change `needs_egui` to include the state — `!self.source_connected || self.signal_lost || self.toolbar.visible || self.stats_enabled`. Capture `let signal_lost = self.signal_lost;` next to the existing `let source_connected = ...;` and extend the overlay closure:

```rust
                        if !source_connected {
                            // existing "Source disconnected" Area unchanged
                        } else if signal_lost {
                            egui::Area::new(egui::Id::new("no_signal_overlay"))
                                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                                .order(egui::Order::Background)
                                .show(ctx, |ui| {
                                    ui.vertical_centered(|ui| {
                                        ui.add_space(4.0);
                                        ui.label(
                                            egui::RichText::new("No signal")
                                                .size(24.0)
                                                .color(egui::Color32::from_gray(160)),
                                        );
                                        ui.add_space(4.0);
                                        ui.label(
                                            egui::RichText::new(
                                                "Check the HDMI source connected to the capture device",
                                            )
                                            .size(14.0)
                                            .color(egui::Color32::from_gray(100)),
                                        );
                                        ui.add_space(4.0);
                                    });
                                });
                        }
```

- [ ] **Step 6: Verify desktop + commit**

`cargo build --release && cargo test && cargo clippy -- -D warnings && cargo fmt --check` (18 tests now; known baseline failure only).

```bash
git add src/app.rs
git commit -m "feat: no-signal state — keep source and audio alive when frames stop"
```

---

### Task 2: Android lifecycle symmetry + clean process exit

**Files:**
- Modify: `android/app/src/main/java/io/github/shadowcast/player/MainActivity.java`

**Interfaces:**
- Consumes: existing `closeShadowcast()` / `scanForShadowcast()` / `connection` field.
- Produces: fresh fd on every foreground transition; process death on finish.

Fixes two Phase-2 findings: (a) ~25 s reconnect churn after suspend/resume — Rust re-wraps a fd whose UVC interfaces were closed and the kernel state takes many retry cycles to settle; a FRESH `UsbDeviceConnection` on `onStart` makes reconnect deterministic; (b) stuck splash when Android relaunches the activity in the same process — winit's event loop cannot be re-created in-process, so exit the process when the activity is actually finishing.

- [ ] **Step 1: Close on onStop, reopen on onStart**

Add to MainActivity (Rust's `suspended()` has already stopped capture by the time `onStop` runs; on return, `onStart` precedes `resumed()`, so the fresh fd is registered before the reconnect loop looks):

```java
    @Override
    protected void onStart() {
        super.onStart();
        if (connection == null) {
            scanForShadowcast();
        }
    }

    @Override
    protected void onStop() {
        super.onStop();
        // Close the USB connection while backgrounded: Rust has already torn
        // down its capture source (winit suspended()), and re-wrapping a fd
        // whose interfaces were released proved flaky (~25s of retry churn).
        // A fresh UsbDeviceConnection on onStart makes resume deterministic.
        // Permission persists, so no dialog re-appears.
        closeShadowcast();
    }
```

(Keep the existing `onResume` scan — it's a harmless no-op when `onStart` already connected, and still covers the permission-dialog return path.)

- [ ] **Step 2: Exit the process when finishing**

At the END of the existing `onDestroy()` (after `super.onDestroy()`):

```java
        if (isFinishing()) {
            // winit's event loop cannot be re-created in the same process; a
            // relaunch into a cached process shows a stuck splash. Exit so
            // the next launch gets a fresh process (standard NativeActivity+
            // winit practice).
            System.exit(0);
        }
```

- [ ] **Step 3: Build + commit**

`cd android && ./gradlew assembleDebug && cd ..` → BUILD SUCCESSFUL.

```bash
git add android/app/src/main/java/io/github/shadowcast/player/MainActivity.java
git commit -m "fix(android): fresh USB fd per foreground session, exit process on finish"
```

---

### Task 3: Launcher icon + Android audio error message

**Files:**
- Create: `android/app/src/main/res/mipmap-{mdpi,hdpi,xhdpi,xxhdpi,xxxhdpi}/ic_launcher.png` (from `assets/shadowcast.png`)
- Modify: `android/app/src/main/AndroidManifest.xml` (`android:icon`), `src/capture/audio.rs` (error message)

- [ ] **Step 1: Generate icons**

```bash
cd /home/keith/Projects/Rust/shadowcast-player
for spec in mdpi:48 hdpi:72 xhdpi:96 xxhdpi:144 xxxhdpi:192; do
  d=${spec%%:*}; s=${spec##*:}
  mkdir -p android/app/src/main/res/mipmap-$d
  magick assets/shadowcast.png -resize ${s}x${s} android/app/src/main/res/mipmap-$d/ic_launcher.png
done
```

(`magick` or `convert`, whichever exists.)

- [ ] **Step 2: Reference it in the manifest**

`<application android:label="ShadowCast Player" android:icon="@mipmap/ic_launcher" android:hasCode="true">`

- [ ] **Step 3: Fix the misleading Android audio error**

In `src/capture/audio.rs`, the `matched.first().context(...)` currently interpolates the (always-empty on Android) name list. Make it platform-aware:

```rust
        #[cfg(target_os = "android")]
        let input_device = matched
            .first()
            .context("No default audio input device available (AAudio)")?;
        #[cfg(not(target_os = "android"))]
        let input_device = matched.first().context(format!(
            "No input device found matching any of: {:?}",
            self.device_names
        ))?;
```

- [ ] **Step 4: Verify + commit**

Desktop suite green; `./gradlew assembleDebug` green; `aapt dump badging .../app-debug.apk | grep application-icon` shows icons.

```bash
git add android/app/src/main/res android/app/src/main/AndroidManifest.xml src/capture/audio.rs
git commit -m "feat(android): launcher icon; clearer Android audio error"
```

---

### Task 4: On-device verification

**Files:** none expected (fixes only if checks fail)

- [ ] **Step 1: Install** — rebuild if needed, `adb install -r`, launch.
- [ ] **Step 2: No-signal behavior (the headline check)** — with the app streaming, ask the user to put the HDMI source to sleep (or pull the HDMI cable from the ShadowCast). Expected within ~2 s: "No signal" overlay; logcat shows ONE "no signal at the capture input" warning, then NO reconnect churn (no repeated "UVC stream started"/"Audio connected" lines), **no beeping**; `dumpsys window | grep -i keep` shows KEEP_SCREEN_ON cleared. Wake the source: video returns within ~2 s, "Video signal restored" logged, KEEP_SCREEN_ON re-set.
- [ ] **Step 3: Fast resume** — Home, 3 s, relaunch: logcat shows "ShadowCast closed" on background and a fresh "ShadowCast opened: ... fd=N" (new fd) on return; live video within ~3 s (NOT ~25 s).
- [ ] **Step 4: Clean relaunch** — Back to exit, immediately relaunch from the launcher: app starts fresh with video (no stuck splash). Check `adb shell pidof` differs pre/post (new process).
- [ ] **Step 5: Icon** — launcher shows the ShadowCast icon (screencap of launcher or `adb shell cmd package resolve-activity` sanity).
- [ ] **Step 6: Regression sweep** — toolbar, format switch, screenshot button, rotation still fine.
- [ ] **Step 7: Report** (each check: expected/observed/PASS-FAIL, screenshots) to `.superpowers/sdd/p34-task-4-report.md`; fix small issues in-task; commit fixes with trailer.

---

## Done criteria

1. HDMI-source-off produces a quiet, stable "No signal" screen (no churn, no beeping, screen allowed to sleep); recovery within ~2 s of signal return. Desktop behavior likewise improved (same code path).
2. Background→foreground resume shows live video in seconds; back-exit → relaunch works without a stuck splash.
3. Launcher icon present; desktop suite + Cargo.lock untouched.

**Next:** Phase 5 (CI android job with `submodules: true`, signed release APK, README) — final plan.
