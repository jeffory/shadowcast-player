# Android Support — Phase 0+1 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Desktop-neutral refactors + a bootable Android APK (no USB capture yet) that shows the "Source disconnected" overlay, survives suspend/resume and rotation, and has keep-screen-on wired up.

**Architecture:** The root crate gains `cfg(target_os = "android")`-gated code paths (capture stubs, keep-awake via `KEEP_SCREEN_ON` window flags, storage paths) while ffmpeg-next/keepawake become non-Android target deps. A new standalone-workspace cdylib crate `shadowcast-android/` provides `android_main` + JNI exports. A minimal Gradle project in `android/` (one Java file, no Kotlin) packages the cdylib into an APK via cargo-ndk.

**Tech Stack:** winit 0.30 (`android-native-activity` feature), wgpu 24, egui 0.31, cpal 0.15 (oboe/AAudio), cargo-ndk, AGP 9, NDK 27.

**Spec:** `docs/superpowers/specs/2026-07-09-android-support-design.md`

**Deviation from spec (approved rationale):** The Java shim is plain Java, not Kotlin — identical size, but drops the Kotlin Gradle plugin and its AGP version matrix. Also, instead of an `android_app: AndroidApp` field on `App` + `App::new_android()` constructor, the `AndroidApp` handle lives in a `src/android.rs` module (`OnceLock`), so `App::new()` is shared unchanged across platforms.

## Global Constraints

- Desktop builds must be byte-for-byte unaffected: after Phase 0, `Cargo.lock` unchanged (`git diff --exit-code Cargo.lock`), `cargo build/test/clippy/fmt` all green.
- Android package/app ID: `io.github.shadowcast.player`; native lib name: `shadowcast_android` (from crate `shadowcast-android`).
- minSdk 29, targetSdk/compileSdk 36, abi `arm64-v8a`.
- No recording on Android: ffmpeg-next must never appear in the Android dep graph.
- ShadowCast USB IDs: vendor `0x345F`, product `0x2013`.
- Environment (verified present): `ANDROID_HOME=/home/keith/Android/Sdk`, NDK `27.1.12297006`, system Gradle 9.6.1, Java 25, adb.
- Every task ends with a commit on branch `feat/android-support`. Commit messages end with `Co-Authored-By: Claude Fable 5 <noreply@anthropic.com>`.

---

### Task 1: Rust Android toolchain setup

**Files:** none (environment only)

**Interfaces:**
- Produces: working `cargo ndk` command used by every later task.

- [ ] **Step 1: Install the Rust target and cargo-ndk**

```bash
rustup target add aarch64-linux-android
cargo install cargo-ndk
```

- [ ] **Step 2: Verify**

Run: `cargo ndk --version && rustup target list --installed | grep android`
Expected: a cargo-ndk version line and `aarch64-linux-android`.

No commit (no repo changes).

---

### Task 2: Target-gate ffmpeg-next and keepawake; add Android winit feature

**Files:**
- Modify: `Cargo.toml`

**Interfaces:**
- Produces: `winit::platform::android::*` available when compiling the root crate for android; `ffmpeg-next`/`keepawake` absent from android builds. Later tasks rely on both.

- [ ] **Step 1: Edit `Cargo.toml`**

Remove these two lines from `[dependencies]`:

```toml
ffmpeg-next = { version = "8", default-features = false, features = ["codec", "format", "software-scaling", "software-resampling"] }
keepawake = "0.6.0"
```

Add these sections after the `[features]` table (before the linux target block):

```toml
# Desktop-only: recording (FFmpeg) and the sleep inhibitor. Android has no
# recording (see docs/superpowers/specs/2026-07-09-android-support-design.md)
# and uses KEEP_SCREEN_ON window flags instead of keepawake.
[target.'cfg(not(target_os = "android"))'.dependencies]
ffmpeg-next = { version = "8", default-features = false, features = ["codec", "format", "software-scaling", "software-resampling"] }
keepawake = "0.6.0"

[target.'cfg(target_os = "android")'.dependencies]
winit = { version = "0.30", features = ["android-native-activity"] }
```

- [ ] **Step 2: Verify desktop build is unaffected**

Run: `cargo build --release 2>&1 | tail -3 && git diff --exit-code Cargo.lock && echo LOCK-UNCHANGED`
Expected: successful build, `LOCK-UNCHANGED`. (Target-gated deps stay in the lockfile; moving sections must not alter it. If the lock DOES change, stop and investigate before proceeding.)

- [ ] **Step 3: Run tests**

Run: `cargo test`
Expected: all pass (same as baseline).

- [ ] **Step 4: Commit**

```bash
git add Cargo.toml
git commit -m "build: target-gate ffmpeg-next/keepawake off Android, add winit android feature"
```

---

### Task 3: cfg-gate recording out of Android builds

**Files:**
- Modify: `src/record/mod.rs`
- Modify: `src/app.rs` (import at line 22, `encoder` field ~line 62, its init ~line 125, `start_recording`/`stop_recording` ~lines 192–266)
- Modify: `src/render/overlay.rs`

**Interfaces:**
- Consumes: nothing new.
- Produces: `App::start_recording()`/`App::stop_recording()` exist on all platforms (no-op on android), so all 7 existing call sites compile unchanged. `Toolbar.recording_enabled: bool` hides record UI at runtime.

- [ ] **Step 1: Gate the encoder module in `src/record/mod.rs`**

Replace the whole file with:

```rust
#[cfg(not(target_os = "android"))]
pub mod encoder;
pub mod screenshot;
```

- [ ] **Step 2: Gate the encoder import in `src/app.rs`**

Change line 22 from:

```rust
use crate::record::encoder::{Encoder, EncoderConfig, FfmpegEncoder};
```

to:

```rust
#[cfg(not(target_os = "android"))]
use crate::record::encoder::{Encoder, EncoderConfig, FfmpegEncoder};
```

- [ ] **Step 3: Gate the `encoder` field and its initializer**

In the `App` struct, change:

```rust
    encoder: Option<FfmpegEncoder>,
```

to:

```rust
    #[cfg(not(target_os = "android"))]
    encoder: Option<FfmpegEncoder>,
```

In `App::new()`, change `encoder: None,` to:

```rust
            #[cfg(not(target_os = "android"))]
            encoder: None,
```

Leave `video_frame_tx` fully ungated — it is a plain crossbeam `Sender` with no ffmpeg dependency and simply stays `None` forever on Android.

- [ ] **Step 4: Gate `start_recording`/`stop_recording` and add Android stubs**

Add `#[cfg(not(target_os = "android"))]` directly above both existing `fn start_recording(&mut self)` and `fn stop_recording(&mut self)`. Then add after `stop_recording`'s closing brace:

```rust
    /// Recording is not supported on Android (no FFmpeg in the build). The
    /// record button is hidden (`Toolbar::recording_enabled`), so this only
    /// fires if a plugin issues StartRecording.
    #[cfg(target_os = "android")]
    fn start_recording(&mut self) {
        log::warn!("Recording is not supported on Android");
    }

    #[cfg(target_os = "android")]
    fn stop_recording(&mut self) {}
```

- [ ] **Step 5: Hide record UI on Android in `src/render/overlay.rs`**

Add a field to `Toolbar` (after `pub is_recording: bool,`):

```rust
    /// Whether the record button/timer are shown. False on Android, where
    /// recording is unsupported (no FFmpeg in the build).
    pub recording_enabled: bool,
```

In `Toolbar::new()` add (after `is_recording: false,`):

```rust
            recording_enabled: cfg!(not(target_os = "android")),
```

In `ui()`, wrap the record button block (the `if self.is_recording { ... } else { ... }` pair that draws "⏹ Stop"/"⏺ Rec") in:

```rust
                                if self.recording_enabled {
                                    // Record button
                                    if self.is_recording {
                                        let rec_button = egui::Button::new("⏹ Stop")
                                            .fill(egui::Color32::from_rgb(180, 30, 30));
                                        if ui.add(rec_button).clicked() {
                                            self.toggle_recording();
                                        }
                                    } else {
                                        let rec_button = egui::Button::new("⏺ Rec")
                                            .fill(egui::Color32::from_rgb(80, 80, 80));
                                        if ui.add(rec_button).clicked() {
                                            self.toggle_recording();
                                        }
                                    }
                                }
```

And change the recording-timer condition from `if self.is_recording {` to `if self.recording_enabled && self.is_recording {`.

- [ ] **Step 6: Verify desktop unchanged**

Run: `cargo build --release && cargo test && cargo clippy -- -D warnings && cargo fmt --check`
Expected: all green. Manually run `cargo run --release` briefly: record button still present, toolbar behaves as before.

- [ ] **Step 7: Commit**

```bash
git add src/record/mod.rs src/app.rs src/render/overlay.rs
git commit -m "refactor: cfg-gate recording paths off Android with no-op stubs"
```

---

### Task 4: Split `resumed()` into graphics/session init; add `suspended()`

**Files:**
- Modify: `src/app.rs` (`resumed()` at line 425, `App` struct + `new()`, `RedrawRequested` arm)

**Interfaces:**
- Produces: `App` survives Android's suspend/resume cycle (window + wgpu surface recreated on every `resumed`, one-time session init guarded by `session_initialized: bool`). Desktop behavior identical (winit never calls `suspended` on desktop; `resumed` fires once).

- [ ] **Step 1: Add the flag to `App` struct and `new()`**

Struct (after `quit_requested: bool,`):

```rust
    /// One-time session init (device discovery, plugins) has run. Graphics
    /// init runs on every `resumed` (Android recreates the window each time),
    /// session init must not.
    session_initialized: bool,
```

`new()` (after `quit_requested: false,`):

```rust
            session_initialized: false,
```

- [ ] **Step 2: Extract `init_graphics` and `init_session` methods**

Add both inside `impl App` (e.g. after `try_reconnect`). `init_graphics` is the current `resumed` lines 426–465 plus the renderer/window storage from lines 551–554; `init_session` is the current lines 467–549 verbatim:

```rust
    /// Creates the window, wgpu renderer, and egui state. Runs on every
    /// `resumed` — on Android the OS destroys and recreates the native window
    /// across background/foreground transitions. Returns false on fatal error
    /// (event loop exit already requested).
    fn init_graphics(&mut self, event_loop: &ActiveEventLoop) -> bool {
        let attrs = Window::default_attributes()
            .with_title("shadowcast-player")
            .with_inner_size(LogicalSize::new(1920u32, 1080u32))
            .with_visible(false);

        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                log::error!("Failed to create window: {}", e);
                event_loop.exit();
                return false;
            }
        };

        let renderer = match pollster::block_on(DisplayRenderer::new(window.clone())) {
            Ok(r) => r,
            Err(e) => {
                log::error!("Failed to create renderer: {}", e);
                event_loop.exit();
                return false;
            }
        };

        let egui_state = egui_winit::State::new(
            self.egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            None,
            None,
            None,
        );

        let egui_renderer =
            egui_wgpu::Renderer::new(&renderer.device, renderer.surface_format(), None, 1, false);

        self.egui_state = Some(egui_state);
        self.egui_renderer = Some(egui_renderer);
        self.renderer = Some(renderer);
        window.set_visible(true);
        window.request_redraw();
        self.window = Some(window);
        true
    }

    /// One-time app session setup: device discovery, video/audio capture,
    /// plugin host, initial events. Reconnection after this is handled by the
    /// per-frame `try_reconnect` polling.
    fn init_session(&mut self) {
        // Discover the ShadowCast device
        let capture_device = device::find_shadowcast();
        // ... (lines 467-549 of the original resumed() body, moved verbatim:
        //      video init match block, audio_names + try_start_audio,
        //      plugin host setup, initial DeviceConnected event)
    }
```

(The `init_session` body is the existing code moved without edits — everything from `// Discover the ShadowCast device` through the `if self.source_connected { ... DeviceConnected ... }` block. Do NOT move the renderer/window storage lines; those are in `init_graphics` now.)

- [ ] **Step 3: Rewrite `resumed()` and add `suspended()`**

```rust
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if !self.init_graphics(event_loop) {
            return;
        }
        if !self.session_initialized {
            self.init_session();
            self.session_initialized = true;
        }
    }

    fn suspended(&mut self, _event_loop: &ActiveEventLoop) {
        // Android only (winit never calls this on desktop): the ANativeWindow
        // is about to be destroyed. Drop GPU/egui resources before the window,
        // mirroring the ordering in `Drop for App`. Also stop capture — the
        // USB device may vanish while backgrounded, and streaming into a dead
        // surface wastes battery.
        log::info!("Suspended: releasing window, GPU resources, and capture");
        self.egui_renderer = None;
        self.egui_state = None;
        self.renderer = None;
        self.window = None;
        if let Some(video) = &mut self.video_source {
            let _ = video.stop();
        }
        self.video_source = None;
        self.audio_source = None;
        self.source_connected = false;
        self.audio_connected = false;
        self.last_frame_data = None;
    }
```

- [ ] **Step 4: Guard `RedrawRequested` against missing window**

At the very top of the `WindowEvent::RedrawRequested => {` arm, before `let frame_start = Instant::now();`, add:

```rust
                // Between suspended() and the next resumed() there is no
                // window/surface; a stale RedrawRequested must not touch
                // capture or GPU state.
                if self.window.is_none() || self.renderer.is_none() {
                    return;
                }
```

- [ ] **Step 5: Verify desktop behavior unchanged**

Run: `cargo build --release && cargo test && cargo clippy -- -D warnings && cargo fmt --check`
Then `cargo run --release`: window opens, "Source disconnected" overlay (or live video if device attached), toolbar works, F11/F12 work, clean exit on Escape.

- [ ] **Step 6: Commit**

```bash
git add src/app.rs
git commit -m "refactor: split resumed() into graphics/session init, handle suspended()"
```

---

### Task 5: Android environment module + keep-awake + storage paths

**Files:**
- Create: `src/android.rs`
- Modify: `src/lib.rs`, `src/app.rs` (wake-lock fields + `update_wake_lock`), `src/config.rs` (`config_path`), `src/record/screenshot.rs` (`screenshot_path`)

**Interfaces:**
- Produces: `shadowcast_player::android::init(app: AndroidApp)` (must be called before `App::new()`), `android::set_keep_screen_on(bool)`, `android::pictures_dir() -> PathBuf`, `android::config_path() -> PathBuf`. Task 7's `android_main` consumes `init`.

- [ ] **Step 1: Create `src/android.rs`**

```rust
//! Android process-wide environment: the `AndroidApp` handle from
//! `android_main` plus paths and window-flag helpers derived from it.
//! Kept out of `App` so the shared `App::new()` constructor needs no
//! Android-specific parameters.

use std::path::PathBuf;
use std::sync::OnceLock;

use winit::platform::android::activity::AndroidApp;

static APP: OnceLock<AndroidApp> = OnceLock::new();

/// Stores the `AndroidApp` handle. Must be called from `android_main` before
/// constructing [`crate::app::App`] — config loading resolves paths from here.
pub fn init(app: AndroidApp) {
    let _ = APP.set(app);
}

fn app() -> &'static AndroidApp {
    APP.get()
        .expect("shadowcast_player::android::init must be called from android_main")
}

/// Sets or clears the KEEP_SCREEN_ON window flag — the Android equivalent of
/// the desktop `keepawake` inhibitor.
pub fn set_keep_screen_on(on: bool) {
    use winit::platform::android::activity::WindowManagerFlags as F;
    if on {
        app().set_window_flags(F::KEEP_SCREEN_ON, F::empty());
    } else {
        app().set_window_flags(F::empty(), F::KEEP_SCREEN_ON);
    }
}

/// App-specific external storage for screenshots
/// (`Android/data/io.github.shadowcast.player/files/Pictures`). Needs no
/// runtime permission on API 29+ and is user-visible over MTP.
pub fn pictures_dir() -> PathBuf {
    app()
        .external_data_path()
        .unwrap_or_else(|| PathBuf::from("/sdcard/Android/data/io.github.shadowcast.player/files"))
        .join("Pictures")
}

/// Config file in app-internal storage.
pub fn config_path() -> PathBuf {
    app()
        .internal_data_path()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("shadowcast.toml")
}
```

- [ ] **Step 2: Export from `src/lib.rs`**

Add after `pub mod app;`:

```rust
#[cfg(target_os = "android")]
pub mod android;
```

- [ ] **Step 3: cfg-split the wake lock in `src/app.rs`**

Gate the two existing fields (struct declaration AND their `new()` initializers) with `#[cfg(not(target_os = "android"))]`:

```rust
    #[cfg(not(target_os = "android"))]
    wake_lock: Option<keepawake::KeepAwake>,
    #[cfg(not(target_os = "android"))]
    wake_lock_failed: bool,
```

```rust
            #[cfg(not(target_os = "android"))]
            wake_lock: None,
            #[cfg(not(target_os = "android"))]
            wake_lock_failed: false,
```

Add an Android field + initializer:

```rust
    /// Android: whether KEEP_SCREEN_ON is currently set (the analogue of
    /// holding `wake_lock` on desktop).
    #[cfg(target_os = "android")]
    wake_lock_active: bool,
```

```rust
            #[cfg(target_os = "android")]
            wake_lock_active: false,
```

Add `#[cfg(not(target_os = "android"))]` above the existing `fn update_wake_lock`, then add the Android version after it:

```rust
    /// Android analogue of the keepawake inhibitor: toggles the
    /// KEEP_SCREEN_ON window flag on playback/recording state transitions.
    /// Same per-frame reconciliation contract as the desktop version.
    #[cfg(target_os = "android")]
    fn update_wake_lock(&mut self) {
        let want = should_inhibit_sleep(self.source_connected, self.toolbar.is_recording);
        if want != self.wake_lock_active {
            crate::android::set_keep_screen_on(want);
            self.wake_lock_active = want;
            log::debug!(
                "KEEP_SCREEN_ON {}",
                if want { "set" } else { "cleared" }
            );
        }
    }
```

`should_inhibit_sleep` and its tests stay untouched.

- [ ] **Step 4: Android branch in `src/config.rs`**

Replace `config_path()` with:

```rust
    fn config_path() -> PathBuf {
        #[cfg(target_os = "android")]
        {
            crate::android::config_path()
        }
        #[cfg(not(target_os = "android"))]
        {
            directories::ProjectDirs::from("", "", "shadowcast-player")
                .map(|d| d.config_dir().join("shadowcast.toml"))
                .unwrap_or_else(|| PathBuf::from("shadowcast.toml"))
        }
    }
```

- [ ] **Step 5: Android branch in `src/record/screenshot.rs`**

Change the import `use directories::UserDirs;` to:

```rust
#[cfg(not(target_os = "android"))]
use directories::UserDirs;
```

Replace `screenshot_path()` with:

```rust
/// Generate the output path for a screenshot.
pub fn screenshot_path() -> PathBuf {
    #[cfg(target_os = "android")]
    let base = crate::android::pictures_dir();
    #[cfg(not(target_os = "android"))]
    let base = UserDirs::new()
        .and_then(|d| d.picture_dir().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));

    let dir = base.join("shadowcast-player");
    let timestamp = Local::now().format("%Y-%m-%d_%H-%M-%S");
    dir.join(format!("screenshot-{}.png", timestamp))
}
```

- [ ] **Step 6: Verify desktop**

Run: `cargo build --release && cargo test && cargo clippy -- -D warnings && cargo fmt --check`
Expected: all green.

- [ ] **Step 7: Commit**

```bash
git add src/android.rs src/lib.rs src/app.rs src/config.rs src/record/screenshot.rs
git commit -m "feat(android): environment module, KEEP_SCREEN_ON wake lock, storage paths"
```

---

### Task 6: Android capture stubs + audio default-input + touch — root crate compiles for android

**Files:**
- Create: `src/capture/android_usb.rs`, `src/capture/video/android.rs`
- Modify: `src/capture/mod.rs`, `src/capture/device.rs`, `src/capture/video/mod.rs`, `src/capture/audio.rs`, `src/app.rs` (touch arm)

**Interfaces:**
- Consumes: `VideoSource` trait (`src/capture/video/mod.rs`), `CaptureDevice` struct.
- Produces: `capture::android_usb::{on_attached(fd: i32, vid: u16, pid: u16), on_detached(), current() -> Option<UsbAttachment>, SHADOWCAST_VID, SHADOWCAST_PID}` — consumed by Task 7's JNI exports and by the Phase-2 UVC backend. `PlatformVideoSource` alias exists on android (stub `UvcSource`).

- [ ] **Step 1: Create `src/capture/android_usb.rs`**

```rust
//! Registry for the USB device handle pushed from the Java side.
//!
//! Android has no device enumeration for us to poll: `MainActivity` obtains
//! USB permission, opens the device, and pushes the file descriptor here via
//! JNI (`shadowcast-android/src/lib.rs`). `device::find_shadowcast` then
//! reads it from the app's existing reconnect polling loop.

use std::sync::Mutex;

/// Genki ShadowCast USB IDs.
pub const SHADOWCAST_VID: u16 = 0x345f;
pub const SHADOWCAST_PID: u16 = 0x2013;

#[derive(Debug, Clone, Copy)]
pub struct UsbAttachment {
    /// Raw fd from Java's `UsbDeviceConnection`. Owned by the Java side —
    /// never close it from Rust.
    pub fd: i32,
    pub vid: u16,
    pub pid: u16,
}

static ATTACHED: Mutex<Option<UsbAttachment>> = Mutex::new(None);

/// Called (via JNI) when MainActivity has permission and an open device.
pub fn on_attached(fd: i32, vid: u16, pid: u16) {
    log::info!(
        "USB device attached: fd={} vid={:04x} pid={:04x}",
        fd,
        vid,
        pid
    );
    *ATTACHED.lock().unwrap() = Some(UsbAttachment { fd, vid, pid });
}

/// Called (via JNI) when the device detaches; the fd is about to be closed.
pub fn on_detached() {
    log::info!("USB device detached");
    *ATTACHED.lock().unwrap() = None;
}

/// Currently attached device, if any.
pub fn current() -> Option<UsbAttachment> {
    *ATTACHED.lock().unwrap()
}
```

- [ ] **Step 2: Register the module in `src/capture/mod.rs`**

Add:

```rust
#[cfg(target_os = "android")]
pub mod android_usb;
```

- [ ] **Step 3: Android arms in `src/capture/device.rs`**

In `find_shadowcast()` add after the windows arm:

```rust
    #[cfg(target_os = "android")]
    return find_shadowcast_android();
```

In `enumerate_devices()` add after the windows arm:

```rust
    #[cfg(target_os = "android")]
    return enumerate_devices_android();
```

Add at the end of the file:

```rust
// --- Android implementation ---

#[cfg(target_os = "android")]
fn find_shadowcast_android() -> Option<CaptureDevice> {
    use crate::capture::android_usb;
    android_usb::current()
        .filter(|a| a.vid == android_usb::SHADOWCAST_VID && a.pid == android_usb::SHADOWCAST_PID)
        .map(|a| CaptureDevice {
            name: "ShadowCast".to_string(),
            video_path: format!("fd:{}", a.fd),
            // Unused on Android: audio uses the system default input, which
            // Android routes to an attached USB Audio Class device.
            audio_matches: Vec::new(),
        })
}

#[cfg(target_os = "android")]
fn enumerate_devices_android() -> Vec<CaptureDevice> {
    find_shadowcast_android().into_iter().collect()
}
```

- [ ] **Step 4: Create stub `src/capture/video/android.rs`**

```rust
use std::sync::Arc;

use anyhow::{bail, Result};

use super::VideoSource;
use crate::capture::format::{CaptureFormat, Frame};
use crate::stats::FrameStats;

/// UVC-over-libusb capture source.
///
/// Phase-1 stub: `device::find_shadowcast` only returns a device once the
/// Java side pushes a USB fd, and the fd-consuming UVC implementation lands
/// with the Phase-2 backend (see
/// `docs/superpowers/specs/2026-07-09-android-support-design.md`). Until
/// then `new` fails cleanly and the app stays in the reconnect loop.
pub struct UvcSource;

impl UvcSource {
    pub fn new(_device_path: &str, _stats: Arc<FrameStats>) -> Result<Self> {
        bail!("UVC capture not yet implemented on Android")
    }
}

impl VideoSource for UvcSource {
    fn supported_formats(&self) -> Vec<CaptureFormat> {
        Vec::new()
    }

    fn set_format(&mut self, _format: &CaptureFormat) -> Result<()> {
        bail!("UVC capture not yet implemented on Android")
    }

    fn start(&mut self) -> Result<()> {
        bail!("UVC capture not yet implemented on Android")
    }

    fn try_next_frame(&mut self) -> Result<Option<Frame>> {
        bail!("UVC capture not yet implemented on Android")
    }

    fn stop(&mut self) -> Result<()> {
        Ok(())
    }
}
```

(Check the exact import path other backends use for `CaptureFormat`/`Frame` — `src/capture/video/v4l2.rs` — and match it.)

- [ ] **Step 5: Alias in `src/capture/video/mod.rs`**

Add after the windows block:

```rust
#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
pub use android::UvcSource as PlatformVideoSource;
```

- [ ] **Step 6: Default-input audio on Android in `src/capture/audio.rs`**

In `AudioSource::start` for `CpalAudioSource`, gate the desktop enumeration/matching and add the Android branch. Replace the existing code between `let host = cpal::default_host();` and `let input_device = matched.first()...` (exclusive) with the following. Note `input_devices` stays a separate binding (not inside the block) because `matched` borrows from it:

```rust
        #[cfg(not(target_os = "android"))]
        let input_devices: Vec<cpal::Device> = host
            .input_devices()
            .context("Failed to enumerate input devices")?
            .collect();
        #[cfg(not(target_os = "android"))]
        for d in &input_devices {
            log::debug!("Audio input device: '{}'", d.name().unwrap_or_default());
        }
        #[cfg(not(target_os = "android"))]
        let matched: Vec<&cpal::Device> = {
            let match_names: Vec<String> =
                self.device_names.iter().map(|s| s.to_lowercase()).collect();
            let mut matched: Vec<_> = match_names
                .iter()
                .flat_map(|pattern| {
                    input_devices.iter().filter(move |d| {
                        let name = d.name().unwrap_or_default().to_lowercase();
                        name.contains(pattern)
                    })
                })
                .collect();
            matched.sort_by_key(|d| {
                let name = d.name().unwrap_or_default().to_lowercase();
                if name.starts_with("front:") {
                    0
                } else if name.starts_with("hw:") {
                    1
                } else if name.starts_with("plughw:") {
                    2
                } else if name.starts_with("sysdefault:") {
                    3
                } else {
                    4
                }
            });
            matched.dedup_by(|a, b| a.name().unwrap_or_default() == b.name().unwrap_or_default());
            matched
        };

        #[cfg(target_os = "android")]
        let matched_owned: Vec<cpal::Device> =
            host.default_input_device().into_iter().collect();
        #[cfg(target_os = "android")]
        let matched: Vec<&cpal::Device> = matched_owned.iter().collect();
```

Everything from `let input_device = matched.first()...` onward stays unchanged.

- [ ] **Step 7: Touch reveals the toolbar in `src/app.rs`**

Add a match arm next to `WindowEvent::CursorMoved`:

```rust
            WindowEvent::Touch(_) => {
                // Reveal the toolbar on tap; egui-winit synthesizes pointer
                // events from touches for widget interaction.
                self.toolbar.on_mouse_move();
            }
```

- [ ] **Step 8: Verify — desktop AND first android compile**

Run: `cargo build --release && cargo test && cargo clippy -- -D warnings && cargo fmt --check`
Expected: all green.

Run: `cargo ndk -t arm64-v8a -p 29 check`
Expected: root crate type-checks for `aarch64-linux-android`. This is the step that flushes out cpal/oboe, egui-winit, and wgpu android-compile surprises — if a transitive dep fails, fix per its error (known contingency from the spec: `egui-winit` may need `default-features = false, features = ["links"]`; note any such change in the commit message).

- [ ] **Step 9: Commit**

```bash
git add src/capture/ src/app.rs
git commit -m "feat(android): capture stubs, USB registry, default-input audio, touch toolbar"
```

---

### Task 7: `shadowcast-android` cdylib crate

**Files:**
- Create: `shadowcast-android/Cargo.toml`, `shadowcast-android/src/lib.rs`
- Modify: `.gitignore`

**Interfaces:**
- Consumes: `shadowcast_player::android::init`, `shadowcast_player::app::App::new`, `shadowcast_player::capture::android_usb::{on_attached, on_detached}`.
- Produces: `libshadowcast_android.so` exporting `android_main`, `Java_io_github_shadowcast_player_MainActivity_nativeUsbAttached(fd, vid, pid)`, `Java_io_github_shadowcast_player_MainActivity_nativeUsbDetached()` — consumed by NativeActivity and Task 8's MainActivity.

- [ ] **Step 1: Create `shadowcast-android/Cargo.toml`**

```toml
[package]
name = "shadowcast-android"
version = "0.1.0"
edition = "2021"
publish = false

# Standalone workspace: intentionally NOT a member of the root workspace, so
# desktop `cargo build --workspace` never touches this crate and its
# Android-only dependencies never participate in desktop feature unification.
# Build with cargo-ndk, e.g.:
#   cargo ndk -t arm64-v8a -p 29 -o android/app/src/main/jniLibs \
#       build --release --manifest-path shadowcast-android/Cargo.toml
[workspace]

[lib]
crate-type = ["cdylib"]

[dependencies]
shadowcast-player = { path = "..", default-features = false }
winit = { version = "0.30", features = ["android-native-activity"] }
jni = "0.21"
log = "0.4"
android_logger = "0.14"
```

- [ ] **Step 2: Create `shadowcast-android/src/lib.rs`**

```rust
//! Android entry point and JNI surface for shadowcast-player.
//!
//! `NativeActivity` loads this cdylib (manifest meta-data
//! `android.app.lib_name = "shadowcast_android"`) and calls `android_main`
//! on a dedicated native thread. The `Java_*` exports are the bridge used by
//! `MainActivity` to hand over the USB device file descriptor.

#![cfg(target_os = "android")]

use jni::objects::JClass;
use jni::sys::jint;
use jni::JNIEnv;
use winit::event_loop::EventLoop;
use winit::platform::android::activity::AndroidApp;
use winit::platform::android::EventLoopBuilderExtAndroid;

#[no_mangle]
fn android_main(app: AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("shadowcast"),
    );
    log::info!("android_main starting");

    // Must run before App::new(): config loading resolves paths through the
    // android module.
    shadowcast_player::android::init(app.clone());

    let event_loop = EventLoop::builder()
        .with_android_app(app)
        .build()
        .expect("Failed to create event loop");
    let mut player = shadowcast_player::app::App::new();
    event_loop.run_app(&mut player).expect("Event loop error");
}

/// MainActivity granted USB permission and opened the device. The fd is owned
/// by the Java-side `UsbDeviceConnection`; Rust never closes it.
#[no_mangle]
pub extern "system" fn Java_io_github_shadowcast_player_MainActivity_nativeUsbAttached(
    _env: JNIEnv,
    _class: JClass,
    fd: jint,
    vid: jint,
    pid: jint,
) {
    shadowcast_player::capture::android_usb::on_attached(fd, vid as u16, pid as u16);
}

/// The USB device detached; the Java side is about to close the connection.
#[no_mangle]
pub extern "system" fn Java_io_github_shadowcast_player_MainActivity_nativeUsbDetached(
    _env: JNIEnv,
    _class: JClass,
) {
    shadowcast_player::capture::android_usb::on_detached();
}
```

- [ ] **Step 3: Extend `.gitignore`**

Append:

```
shadowcast-android/target/
shadowcast-android/Cargo.lock
android/.gradle/
android/build/
android/app/build/
android/local.properties
android/app/src/main/jniLibs/
```

(`shadowcast-android/Cargo.lock`: as a standalone-workspace lib consumed only through the APK build, its lock adds churn without reproducibility value while versions track the root; revisit when pinning for release CI in Phase 5.)

- [ ] **Step 4: Build the cdylib**

Run: `cargo ndk -t arm64-v8a -p 29 -o android/app/src/main/jniLibs build --release --manifest-path shadowcast-android/Cargo.toml`
Expected: success; `android/app/src/main/jniLibs/arm64-v8a/libshadowcast_android.so` exists.

Run: `llvm-nm -D --defined-only android/app/src/main/jniLibs/arm64-v8a/libshadowcast_android.so | grep -E "android_main|nativeUsb"` (use `$ANDROID_HOME/ndk/27.1.12297006/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-nm` if not on PATH)
Expected: `android_main`, `Java_io_github_shadowcast_player_MainActivity_nativeUsbAttached`, `..._nativeUsbDetached` all present.

- [ ] **Step 5: Verify desktop workspace still ignores the new crate**

Run: `cargo build --workspace 2>&1 | grep -c shadowcast-android || echo NOT-IN-WORKSPACE`
Expected: `NOT-IN-WORKSPACE` (or 0) — the crate is not built by desktop workspace commands. Also `git diff --exit-code Cargo.lock`.

- [ ] **Step 6: Commit**

```bash
git add shadowcast-android/ .gitignore
git commit -m "feat(android): cdylib crate with android_main and USB JNI bridge"
```

---

### Task 8: Android Gradle project

**Files:**
- Create: `android/settings.gradle.kts`, `android/build.gradle.kts`, `android/gradle.properties`, `android/app/build.gradle.kts`, `android/app/src/main/AndroidManifest.xml`, `android/app/src/main/java/io/github/shadowcast/player/MainActivity.java`
- Create (generated): `android/gradlew`, `android/gradlew.bat`, `android/gradle/wrapper/*`

**Interfaces:**
- Consumes: `libshadowcast_android.so` via the `cargoBuild` task; native lib name `shadowcast_android`.
- Produces: installable `android/app/build/outputs/apk/debug/app-debug.apk`.

- [ ] **Step 1: Create `android/settings.gradle.kts`**

```kotlin
pluginManagement {
    repositories {
        google()
        mavenCentral()
        gradlePluginPortal()
    }
}
dependencyResolutionManagement {
    repositories {
        google()
        mavenCentral()
    }
}
rootProject.name = "shadowcast-player"
include(":app")
```

- [ ] **Step 2: Create `android/build.gradle.kts`**

```kotlin
plugins {
    id("com.android.application") version "9.0.0" apply false
}
```

(Version note: the system runs Gradle 9.6/Java 25, which requires AGP 9.x. If `9.0.0` fails to resolve, use the latest available AGP 9 patch release — check with `curl -s https://maven.google.com/com/android/application/com.android.application.gradle.plugin/maven-metadata.xml | grep -oP '<version>9\.[^<]+' | tail -3`.)

- [ ] **Step 3: Create `android/gradle.properties`**

```properties
org.gradle.jvmargs=-Xmx2g
android.useAndroidX=true
```

- [ ] **Step 4: Create `android/app/build.gradle.kts`**

```kotlin
plugins {
    id("com.android.application")
}

android {
    namespace = "io.github.shadowcast.player"
    compileSdk = 36

    defaultConfig {
        applicationId = "io.github.shadowcast.player"
        minSdk = 29
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
        ndk {
            abiFilters += listOf("arm64-v8a")
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            // Release signing is wired up in the CI/release phase; local
            // release builds fall back to the debug key.
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

// Build the Rust cdylib into jniLibs before packaging. Plain Exec task — no
// third-party Gradle plugin needed.
val cargoBuild = tasks.register<Exec>("cargoBuild") {
    workingDir = rootDir.parentFile // repo root
    commandLine(
        "cargo", "ndk",
        "-t", "arm64-v8a",
        "-p", "29",
        "-o", file("src/main/jniLibs").absolutePath,
        "build", "--release",
        "--manifest-path", "shadowcast-android/Cargo.toml",
    )
}
tasks.named("preBuild") {
    dependsOn(cargoBuild)
}
```

- [ ] **Step 5: Create `android/app/src/main/AndroidManifest.xml`**

```xml
<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android">

    <uses-feature
        android:name="android.hardware.usb.host"
        android:required="true" />
    <uses-permission android:name="android.permission.RECORD_AUDIO" />

    <application
        android:label="ShadowCast Player"
        android:hasCode="true">
        <activity
            android:name=".MainActivity"
            android:exported="true"
            android:launchMode="singleTask"
            android:configChanges="orientation|screenSize|screenLayout|keyboardHidden|uiMode">
            <meta-data
                android:name="android.app.lib_name"
                android:value="shadowcast_android" />
            <intent-filter>
                <action android:name="android.intent.action.MAIN" />
                <category android:name="android.intent.category.LAUNCHER" />
            </intent-filter>
        </activity>
    </application>
</manifest>
```

(No app icon yet — Android falls back to the default; icon + `USB_DEVICE_ATTACHED` intent filter + `device_filter.xml` arrive with the Phase-2 USB flow.)

- [ ] **Step 6: Create `android/app/src/main/java/io/github/shadowcast/player/MainActivity.java`**

```java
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
```

- [ ] **Step 7: Generate the Gradle wrapper**

Run: `cd android && gradle wrapper --gradle-version 9.6.1 && cd ..`
Expected: `android/gradlew`, `android/gradle/wrapper/gradle-wrapper.jar` + `.properties` created.

- [ ] **Step 8: Build the APK**

Run: `cd android && ./gradlew assembleDebug && cd ..`
Expected: BUILD SUCCESSFUL; `android/app/build/outputs/apk/debug/app-debug.apk` exists. First run downloads AGP; if the AGP version fails to resolve, apply the version note from Step 2.

- [ ] **Step 9: Commit**

```bash
git add android/ && git status --short android/   # confirm build outputs are NOT staged (gitignore from Task 7)
git commit -m "feat(android): minimal Gradle project packaging the Rust cdylib"
```

---

### Task 9: On-device verification

**Files:** none (manual verification; fixes as needed)

- [ ] **Step 1: Install on a device**

Connect an Android 10+ arm64 phone with USB debugging enabled.
Run: `adb devices` (expect the device), then `adb install -r android/app/build/outputs/apk/debug/app-debug.apk`

- [ ] **Step 2: Launch and watch logs**

Run: `adb logcat -c && adb shell am start -n io.github.shadowcast.player/.MainActivity && adb logcat -s shadowcast RustStdoutStderr AndroidRuntime`
Expected:
- `android_main starting` in the log
- App shows a black screen with the "Source disconnected / Connect a capture device to begin" overlay
- Tapping the screen reveals the toolbar (volume slider, format dropdown showing "—", scale mode, 📸 button — **no** record button)
- No crashes in logcat

- [ ] **Step 3: Lifecycle checks**

- Press Home, reopen the app → `Suspended: releasing window...` in log, app comes back rendering (no crash, no black-forever screen)
- Rotate the device → app keeps rendering (configChanges handles it; expect a Resized event, no activity restart)
- Back button → app exits cleanly

- [ ] **Step 4: Record results**

If any check fails, fix within this task (lifecycle bugs belong to Task 4's code; rendering bugs to `init_graphics`). Document device model + Android version and any quirks in the commit message.

- [ ] **Step 5: Commit any fixes + report**

```bash
git add -A && git commit -m "fix(android): on-device lifecycle fixes from Phase 1 verification"
```

(Skip the commit if nothing needed fixing.)

---

## Done criteria (Phase 0+1)

1. Desktop: `cargo build --release && cargo test && cargo clippy -- -D warnings && cargo fmt --check` green; `Cargo.lock` untouched; manual desktop run behaves identically (record button present, keep-awake works).
2. Android: `./gradlew assembleDebug` produces an APK that boots on a real device, shows the disconnected overlay, reveals the toolbar on tap without a record button, and survives home/resume, rotation, and back-exit.
3. `git log` shows one commit per task on `feat/android-support`.

**Next plans:** Phase 2 (libusb/libuvc UVC backend + USB permission flow in MainActivity), Phase 3+4 (audio validation + polish), Phase 5 (CI + signed release APK) — each written after the previous phase is verified on hardware.
