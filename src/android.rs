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
