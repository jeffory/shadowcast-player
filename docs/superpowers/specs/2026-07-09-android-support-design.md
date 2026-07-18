# SDD: Android Support for shadowcast-player

## Context

shadowcast-player is a desktop USB capture-card viewer (Genki ShadowCast UVC dongle) built on winit 0.30 + wgpu 24 + egui 0.31, cpal for audio, ffmpeg-next for recording. The goal is to run it on Android phones/tablets — plugging the ShadowCast into a phone's USB-C port is a natural use case Genki themselves market. Keep-screen-on during playback must work (mirroring the just-merged desktop keep-awake feature), and the Android/Java build portion must be fully optional so desktop builds and contributors are unaffected.

**Decisions made with the user:**
- **Scope**: Viewer + screenshots. No recording on Android (excludes ffmpeg-next from the Android build entirely — screenshots use the `image` crate + zune-jpeg, both of which cross-compile cleanly).
- **Build tooling**: Minimal Gradle project in `android/` + cargo-ndk cdylib. Desktop `cargo build` is 100% untouched.
- **Min API 29** (Android 10), arm64-v8a primary.
- **Distribution**: signed APK on GitHub Releases (same pattern as the AppImage).
- **UVC backend**: vendored libusb + libuvc (C, NDK-compiled) with thin hand-written FFI. Kotlin obtains the USB permission/fd; Rust speaks UVC over the wrapped fd.

**Why libuvc, not pure Rust or uvc-rs crate**: `uvc-rs` is unmaintained (2020) and doesn't expose `uvc_wrap()` (the fd-wrapping entry point libuvc added specifically for Android). Pure-Rust UVC over `nusb` means reimplementing probe/commit negotiation and payload reassembly from scratch. libuvc needs only ~12 FFI functions.

## Architecture

```
Kotlin MainActivity : NativeActivity  (android/ Gradle project)
  ├─ USB permission flow (UsbManager, vid 0x345F / pid 0x2013)
  ├─ RECORD_AUDIO runtime permission
  └─ nativeUsbAttached(fd, vid, pid) ──JNI──▶ shadowcast-android cdylib
                                                │ registry: capture::android_usb
android_main(AndroidApp) → EventLoop::builder().with_android_app() → existing App
  ├─ video: UvcSource (libuvc over wrapped fd) → existing mjpeg_to_rgb / yuyv_to_rgb
  ├─ audio: cpal default input (AAudio; Android auto-routes UAC devices)
  ├─ render: existing wgpu + egui path (unchanged)
  └─ keep-awake: AndroidApp::set_window_flags(KEEP_SCREEN_ON)
```

**Optionality guarantee (the "Java question")**: three structural mechanisms, no cargo feature needed —
1. `shadowcast-android/` is a **standalone-workspace** cdylib crate (own `[workspace]` table, NOT in root `members`) — desktop `cargo build --workspace` never sees it, its `cc` build-dep and winit android feature never unify into desktop builds.
2. ffmpeg-next and keepawake move from `[dependencies]` to `[target.'cfg(not(target_os = "android"))'.dependencies]` — resolves identically on desktop (verify `Cargo.lock` unchanged).
3. `android/` Gradle + Kotlin only build when explicitly running `./gradlew`; the whole Kotlin surface is ~100 lines in one file.

## File-level changes

### Root crate — desktop-neutral refactors (Phase 0)
- **`Cargo.toml`**: move `ffmpeg-next`, `keepawake` into `cfg(not(target_os = "android"))` target block; add `cfg(target_os = "android")` block with `winit = { version = "0.30", features = ["android-native-activity"] }`.
- **`src/app.rs`**:
  - Split `resumed()` (line 425): `init_graphics()` (window + DisplayRenderer + egui, runs every resume) vs `init_session()` (device discovery, capture, plugins — guarded by new `session_initialized: bool`, runs once). Android fires `resumed` on every foreground transition.
  - Add `suspended()`: drop egui renderer/state → renderer → window in that order (mirrors existing `Drop for App` ordering, app.rs:98-107); stop video source, `source_connected = false`. winit never calls this on desktop.
  - Early-return in `RedrawRequested` when `self.window.is_none()`.
  - Recording: cfg-gate `encoder`/`video_frame_tx` fields + `start_recording`/`stop_recording` to `not(android)`; add empty `#[cfg(target_os = "android")]` stubs so all ~7 call sites compile unchanged.
  - Keep-awake: `update_wake_lock()` (line 159) gets a cfg(android) body using `winit::platform::android::activity` `set_window_flags(KEEP_SCREEN_ON)` on transitions, tracked by new `wake_lock_active: bool`; existing `keepawake` fields become cfg(not(android)). `should_inhibit_sleep()` (line 1029) and its tests unchanged.
  - Touch: add `WindowEvent::Touch(_) => self.toolbar.on_mouse_move()` arm so a tap reveals the toolbar (egui-winit synthesizes pointer events from touch for widget interaction).
  - New `#[cfg(target_os = "android")] android_app: AndroidApp` field + `App::new_android()` constructor.
- **`src/render/overlay.rs`**: add `recording_enabled: bool` on `Toolbar` (set from `cfg!(not(target_os = "android"))`), wrap record button + timer UI in it. Runtime bool avoids cfg in UI code.
- **`src/record/mod.rs`**: `#[cfg(not(target_os = "android"))] pub mod encoder;` — `screenshot.rs` stays universal (uses `image` crate, no ffmpeg).
- **`src/record/screenshot.rs`**: `screenshot_path()` cfg split — android uses new `android_paths::pictures_dir()` (`external_data_path().join("Pictures")`, no permission needed on API 29+); desktop unchanged.
- **`src/config.rs`**: `config_path()` android branch → `internal_data_path()`.
- **New `src/android_paths.rs`** (cfg android): `OnceLock<PathBuf>` paths, `init(&AndroidApp)`.

### Root crate — capture backend (Phase 2)
- **New `src/capture/android_usb.rs`**: push registry fed by JNI — `on_attached(fd, vid, pid)` / `on_detached()` / `current()`.
- **`src/capture/device.rs`**: android arms for `find_shadowcast()` / `enumerate_devices()` (currently no android branch = compile error) reading the registry; `video_path: "fd:{N}"`. The existing 2s reconnect poll (app.rs:349) then handles attach/detach with zero app-loop changes.
- **New `src/capture/video/android.rs`**: `UvcSource` implementing `VideoSource` (same `new(path, stats)` signature as `V4l2Source`): `uvc_init` (with `NO_DEVICE_DISCOVERY`) → `uvc_wrap(fd)` → format enumeration → probe/commit → `uvc_start_streaming` callback copying raw MJPEG/YUY2 into a `bounded(2)` channel (drop-oldest, stats counter) → `try_next_frame()` drains and decodes via existing `format::mjpeg_to_rgb`/`yuyv_to_rgb`. Modeled on `avfoundation.rs` channel structure. **fd is owned by Kotlin's `UsbDeviceConnection` — Rust must not close it.**
- **New `src/capture/video/uvc_ffi.rs`** (cfg android): ~12 hand-written `extern "C"` declarations + struct layouts, size-checked by an android-only unit test.
- **`src/capture/video/mod.rs`**: android module + `pub use android::UvcSource as PlatformVideoSource` (mirrors lines 31-44).
- **`src/capture/audio.rs`**: cfg(android) device selection = `host.default_input_device()` (cpal/AAudio can't enumerate by name; Android auto-routes UAC input devices). Existing `try_start_audio` retry/backoff (app.rs:306-345) makes audio failure gracefully degrade to video-only.

### New `shadowcast-android/` crate (standalone workspace)
- `Cargo.toml`: `crate-type = ["cdylib"]`, own `[workspace]`; deps: `shadowcast-player = { path = "..", default-features = false }`, winit (android-native-activity), jni 0.21, android_logger; build-dep `cc`.
- `src/lib.rs`: `android_main(AndroidApp)` (logger init, `android_paths::init`, event loop via `with_android_app`, `App::new_android`) + JNI exports `Java_io_github_shadowcast_player_MainActivity_nativeUsbAttached/Detached` forwarding to the registry. Keeps `jni` out of the root crate.
- `build.rs`: when `CARGO_CFG_TARGET_OS == "android"`, `cc::Build` compiles vendored libusb 1.0.27 (core/descriptor/io/sync + linux_usbfs/events_posix/threads_posix, android config.h) and libuvc (pinned post-`uvc_wrap` commit; exclude `frame-mjpeg.c`, `LIBUVC_HAS_JPEG` off — we decode with zune-jpeg). Vendored as **git submodules** under `shadowcast-android/vendor/`.

### New `android/` Gradle project
```
android/app/src/main/
  AndroidManifest.xml     # usb.host feature, RECORD_AUDIO, NativeActivity w/ lib_name,
                          # configChanges, singleTask, LAUNCHER + USB_DEVICE_ATTACHED intents
  kotlin/.../MainActivity.kt   # ~100 lines: permission request→open device→pass fd; detach handling;
                               # holds UsbDeviceConnection field (fd lifetime)
  res/xml/device_filter.xml    # vendor-id 13407 (0x345F), product-id 8211 (0x2013)
```
- minSdk 29, targetSdk 35, abiFilters arm64-v8a (+x86_64 debug for emulator UI checks).
- cargo-ndk via plain Gradle `Exec` task (no third-party plugin): `cargo ndk -t arm64-v8a -p 29 -o app/src/main/jniLibs build --release --manifest-path ../shadowcast-android/Cargo.toml`; `preBuild.dependsOn`. `jniLibs/` gitignored.
- Release signing from `ANDROID_KEYSTORE_*` env vars, debug signing locally.

### CI (Phase 5)
- **`ci.yml`**: new `android-check` job (ubuntu): checkout w/ submodules, rust + `aarch64-linux-android` target, cargo-ndk, NDK r27, `cargo ndk ... build --release` + clippy. No Gradle/emulator (fast).
- **`release.yml`**: new `android` job: + Java 17, decode `secrets.ANDROID_KEYSTORE_BASE64`, `./gradlew assembleRelease`, upload `shadowcast-player-android-arm64.apk` via `gh release upload`. Document keystore generation in README.

## Phasing (each independently verifiable)

| Phase | Work | Verify by |
|---|---|---|
| 0 | Desktop-neutral refactors (lifecycle split, suspended(), recording gates, toolbar flag, Cargo target-gating) | Desktop build + `cargo test` + manual run identical; `Cargo.lock` unchanged |
| 1 | `shadowcast-android` crate, `android/` Gradle, stub capture arms, keep-awake cfg, touch reveal | APK boots on device/emulator, shows "Source disconnected", survives home/resume/rotation |
| 2 | libusb/libuvc vendoring + build.rs, uvc_ffi, UvcSource, android_usb registry, JNI, Kotlin USB flow | Live video from ShadowCast on phone; test attach-before-launch, intent-launch, detach mid-stream, re-attach |
| 3 | cpal default-input + RECORD_AUDIO runtime request | Game audio through phone speaker; volume slider works (ship video-only if OEM routing fails — graceful) |
| 4 | Screenshots path, config path, keep-awake on-device validation, back button, touch ergonomics | Screenshot in app Pictures dir; screen stays on during playback, dims when idle |
| 5 | CI check job + release APK job + README docs | CI green; release produces installable signed APK |


## Key risks & mitigations

- **Isochronous UVC over Android usbfs**: ShadowCast (MS213x-class) likely streams over **bulk** endpoints, sidestepping iso bandwidth negotiation; if iso, libusb's usbfs iso path works but may need URB tuning in vendored stream.c (we own the copy). Test at 720p first in Phase 2.
- **cpal/AAudio USB routing**: default-input auto-routing to UAC devices is OS policy, OEM-dependent. Graceful fallback already exists (retry/backoff → video-only). Document caveat.
- **wgpu surface lifecycle**: strict drop ordering in `suspended()`; Phase 1 exists precisely to flush out lifecycle/compile surprises before USB work.
- **fd lifetime**: `UsbDeviceConnection` held as Activity field, closed only after `nativeUsbDetached()`.
- **libuvc version sensitivity (`uvc_wrap`)**: pin submodule commit; struct-size unit test.

## Verification (end-to-end)

1. Desktop regression: `cargo build --release && cargo test && cargo clippy -- -D warnings && cargo fmt --check` on Linux — behavior and `Cargo.lock` identical after Phase 0.
2. Android build: `cd android && ./gradlew assembleDebug`, install on an API 29+ arm64 device with USB-C OTG.
3. Functional: plug ShadowCast → permission prompt → live video ≤ a few frames latency; audio passthrough; screenshot saved; screen never dims during playback and dims normally when unplugged; unplug/replug recovers via existing reconnect loop; home/resume and rotation don't crash.
4. CI: android-check job green on PR; tagged release attaches signed APK.

## Implementation notes (post-Phase 0+1)

Deviations from this spec made during implementation (the plan and code are authoritative):
- The `AndroidApp` handle lives in a `src/android.rs` module (`OnceLock`, initialized from `android_main`) instead of an `android_app` field on `App` + `App::new_android()`; storage-path helpers live there too (no separate `android_paths.rs`).
- The Java shim is plain Java, not Kotlin — drops the Kotlin Gradle plugin entirely.
- targetSdk/compileSdk are 36 (not 35); debug builds also package x86_64 for emulator testing.
