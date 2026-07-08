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
