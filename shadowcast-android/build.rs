use std::path::PathBuf;

fn main() {
    // Native UVC stack is Android-only; desktop builds of this crate's
    // dependents never run this (and this crate itself is Android-only).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("android") {
        return;
    }

    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let libusb = root.join("vendor/libusb");
    let libuvc = root.join("vendor/libuvc");
    let shim = root.join("vendor/shim");

    // libuvc (no jpeg: frame-mjpeg.c excluded, LIBUVC_HAS_JPEG undefined in
    // the hand-written libuvc_config.h) + the sc_ shim. Emitted before
    // libusb so the linker resolves uvc→usb symbols left to right.
    let uvc_sources = [
        "src/ctrl.c",
        "src/ctrl-gen.c",
        "src/device.c",
        "src/diag.c",
        "src/frame.c",
        "src/init.c",
        "src/misc.c",
        "src/stream.c",
    ];
    let mut uvc = cc::Build::new();
    for s in uvc_sources {
        uvc.file(libuvc.join(s));
    }
    uvc.file(shim.join("sc_uvc_shim.c"))
        .include(shim.join("include")) // hand-written libuvc/libuvc_config.h
        .include(libuvc.join("include"))
        .include(libusb.join("libusb"))
        .flag_if_supported("-Wno-unused-parameter")
        .flag_if_supported("-Wno-unused-variable")
        .flag_if_supported("-Wno-sign-compare")
        .compile("uvc");

    // libusb, using its shipped Android config header.
    let usb_sources = [
        "core.c",
        "descriptor.c",
        "hotplug.c",
        "io.c",
        "strerror.c",
        "sync.c",
        "os/linux_usbfs.c",
        "os/linux_netlink.c",
        "os/events_posix.c",
        "os/threads_posix.c",
    ];
    let mut usb = cc::Build::new();
    for s in usb_sources {
        usb.file(libusb.join("libusb").join(s));
    }
    usb.include(libusb.join("libusb"))
        .include(libusb.join("android")) // config.h
        .define("HAVE_CONFIG_H", None)
        .flag_if_supported("-Wno-unused-parameter")
        .compile("usb-1.0");

    // libusb's Android config routes logging through __android_log_print.
    println!("cargo:rustc-link-lib=log");

    // Covers the shim AND both submodules — emitting any rerun-if-changed
    // disables Cargo's default whole-package watching, so a submodule bump
    // must be watched explicitly or it silently relinks stale archives.
    println!("cargo:rerun-if-changed=vendor");
}
