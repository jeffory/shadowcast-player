//! Android process-wide environment: the `AndroidApp` handle from
//! `android_main` plus paths and window-flag helpers derived from it.
//! Kept out of `App` so the shared `App::new()` constructor needs no
//! Android-specific parameters.

use std::path::PathBuf;
use std::sync::{mpsc, OnceLock};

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

static KEEP_SCREEN_ON_TX: OnceLock<mpsc::Sender<bool>> = OnceLock::new();

/// Sets or clears the KEEP_SCREEN_ON window flag — the Android equivalent of
/// the desktop `keepawake` inhibitor.
///
/// DEADLOCK HAZARD: this is called from inside the winit event handler, which
/// runs within `AndroidApp::poll_events` while android-activity holds its
/// inner `RwLock` for reading. `AndroidApp::set_window_flags` takes the same
/// lock for writing, so calling it directly from the handler deadlocks the
/// event loop (and then the Java main thread, which waits on lifecycle
/// acknowledgements → ANR). Marshal the call onto a dedicated worker thread:
/// it blocks only until the current `poll_events` iteration returns, and the
/// channel preserves set/clear ordering.
pub fn set_keep_screen_on(on: bool) {
    let tx = KEEP_SCREEN_ON_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<bool>();
        std::thread::Builder::new()
            .name("keep-screen-on".into())
            .spawn(move || {
                use winit::platform::android::activity::WindowManagerFlags as F;
                while let Ok(on) = rx.recv() {
                    if on {
                        app().set_window_flags(F::KEEP_SCREEN_ON, F::empty());
                    } else {
                        app().set_window_flags(F::empty(), F::KEEP_SCREEN_ON);
                    }
                }
            })
            .expect("spawn keep-screen-on worker");
        tx
    });
    let _ = tx.send(on);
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
