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
