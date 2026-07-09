//! Android process-wide environment: the `AndroidApp` handle from
//! `android_main` plus paths and window-flag helpers derived from it.
//! Kept out of `App` so the shared `App::new()` constructor needs no
//! Android-specific parameters.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

use winit::platform::android::activity::AndroidApp;

static APP: OnceLock<AndroidApp> = OnceLock::new();

/// Raw `JavaVM*` / activity `jobject` (global ref) captured at init. Used for
/// direct JNI calls that must not touch android-activity's inner `RwLock`
/// (see [`set_keep_screen_on`]). The global ref stays valid as long as the
/// `AndroidApp` clone in [`APP`] is alive, i.e. for the process lifetime.
static VM_PTR: AtomicUsize = AtomicUsize::new(0);
static ACTIVITY_PTR: AtomicUsize = AtomicUsize::new(0);

/// Stores the `AndroidApp` handle. Must be called from `android_main` before
/// constructing [`crate::app::App`] — config loading resolves paths from here.
pub fn init(app: AndroidApp) {
    VM_PTR.store(app.vm_as_ptr() as usize, Ordering::Release);
    ACTIVITY_PTR.store(app.activity_as_ptr() as usize, Ordering::Release);
    let _ = APP.set(app);
}

fn app() -> &'static AndroidApp {
    APP.get()
        .expect("shadowcast_player::android::init must be called from android_main")
}

/// Sets or clears the KEEP_SCREEN_ON window flag — the Android equivalent of
/// the desktop `keepawake` inhibitor.
///
/// DEADLOCK HAZARD — do NOT use `AndroidApp::set_window_flags` here. It takes
/// android-activity's inner `RwLock` for writing, while the winit event loop
/// holds (and recursively re-takes) that lock for reading inside
/// `poll_events`. std's RwLock is writer-preferring, so a queued write makes
/// the loop's recursive read block behind it: writer waits for the loop's
/// outer read, the loop waits for the writer → deadlock → ANR (observed on
/// device; ANR traces show `write_contended` under `set_window_flags` against
/// `read_contended` in `input_events_iter`).
///
/// Instead call `MainActivity.setKeepScreenOn` over JNI using raw pointers
/// captured at init — no android-activity lock involved. The Java side posts
/// to the UI thread, so this never blocks.
pub fn set_keep_screen_on(on: bool) {
    let vm_ptr = VM_PTR.load(Ordering::Acquire);
    let activity_ptr = ACTIVITY_PTR.load(Ordering::Acquire);
    if vm_ptr == 0 || activity_ptr == 0 {
        log::warn!("set_keep_screen_on before android::init; ignoring");
        return;
    }
    let result = (|| -> jni::errors::Result<()> {
        let vm = unsafe { jni::JavaVM::from_raw(vm_ptr as *mut jni::sys::JavaVM) }?;
        let mut env = vm.attach_current_thread()?;
        // Non-owning view of android-activity's global ref; never deleted here.
        let activity =
            unsafe { jni::objects::JObject::from_raw(activity_ptr as jni::sys::jobject) };
        env.call_method(
            &activity,
            "setKeepScreenOn",
            "(Z)V",
            &[jni::objects::JValue::Bool(on as u8)],
        )?;
        Ok(())
    })();
    if let Err(e) = result {
        log::warn!("set_keep_screen_on JNI call failed: {e}");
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
