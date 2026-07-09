//! FFI declarations for the C shim (`shadowcast-android/vendor/shim/
//! sc_uvc_shim.c`). All libuvc types are opaque here — field access happens
//! in C, compiled against the vendored headers, so no struct layout can
//! drift between the two languages. The symbols are statically linked into
//! the `shadowcast-android` cdylib by its build.rs.

use std::ffi::{c_char, c_int, c_void, CStr};

#[repr(C)]
pub struct UvcContext {
    _opaque: [u8; 0],
}
#[repr(C)]
pub struct UvcDeviceHandle {
    _opaque: [u8; 0],
}
#[repr(C)]
pub struct UvcFrame {
    _opaque: [u8; 0],
}

pub type ScFormatCb =
    unsafe extern "C" fn(user: *mut c_void, is_mjpeg: c_int, width: u32, height: u32, fps: u32);
pub type ScFrameCb = unsafe extern "C" fn(frame: *mut UvcFrame, user: *mut c_void);

extern "C" {
    pub fn sc_open(
        fd: c_int,
        out_ctx: *mut *mut UvcContext,
        out_devh: *mut *mut UvcDeviceHandle,
    ) -> c_int;
    pub fn sc_close(ctx: *mut UvcContext, devh: *mut UvcDeviceHandle);
    pub fn sc_strerror(err: c_int) -> *const c_char;
    pub fn sc_enum_formats(devh: *mut UvcDeviceHandle, cb: ScFormatCb, user: *mut c_void);
    pub fn sc_start_stream(
        devh: *mut UvcDeviceHandle,
        is_mjpeg: c_int,
        width: c_int,
        height: c_int,
        fps: c_int,
        cb: ScFrameCb,
        user: *mut c_void,
    ) -> c_int;
    pub fn sc_stop_stream(devh: *mut UvcDeviceHandle);
    pub fn sc_frame_data(f: *const UvcFrame) -> *const u8;
    pub fn sc_frame_bytes(f: *const UvcFrame) -> usize;
    pub fn sc_frame_width(f: *const UvcFrame) -> u32;
    pub fn sc_frame_height(f: *const UvcFrame) -> u32;
    pub fn sc_frame_is_mjpeg(f: *const UvcFrame) -> c_int;
}

/// Human-readable message for a negative uvc_error_t.
pub fn strerror(err: c_int) -> String {
    unsafe { CStr::from_ptr(sc_strerror(err)) }
        .to_string_lossy()
        .into_owned()
}
