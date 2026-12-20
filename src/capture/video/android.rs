use std::ffi::{c_int, c_void};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{bail, Context, Result};
use crossbeam_channel::{bounded, Receiver, Sender, TryRecvError, TrySendError};

use super::uvc_ffi as ffi;
use super::VideoSource;
use crate::capture::format::{
    mjpeg_to_rgba, yuyv_to_rgba, CaptureFormat, Frame, FramePixelFormat, PixelFormat,
};
use crate::stats::FrameStats;

/// Raw payload sent from the libuvc callback thread to the render thread.
/// Decode happens on the consumer side so the USB callback stays cheap and
/// the drain-to-latest logic drops stale frames *before* paying for decode.
struct RawFrame {
    data: Vec<u8>,
    width: u32,
    height: u32,
    is_mjpeg: bool,
    timestamp: Instant,
}

/// State shared with the libuvc callback. Boxed with a stable address for
/// the lifetime of a streaming session (created in `start`, freed in `stop`
/// after `uvc_stop_streaming` has joined the callback thread).
struct CallbackCtx {
    sender: Sender<RawFrame>,
    stats: Arc<FrameStats>,
}

/// UVC capture over a Java-owned USB file descriptor (libusb `wrap_sys_device`
/// via libuvc's `uvc_wrap`, reached through the C shim in
/// `shadowcast-android/vendor/shim/sc_uvc_shim.c`).
pub struct UvcSource {
    ctx: *mut ffi::UvcContext,
    devh: *mut ffi::UvcDeviceHandle,
    frame_tx: Sender<RawFrame>,
    frame_rx: Receiver<RawFrame>,
    cb_ctx: Option<Box<CallbackCtx>>,
    streaming: bool,
    current_format: Option<CaptureFormat>,
    stats: Arc<FrameStats>,
}

// The winit thread owns UvcSource; libuvc's internal stream/event threads
// only touch the context through libuvc's own locking. The raw pointers are
// not shared Rust-side.
unsafe impl Send for UvcSource {}

/// libuvc frame callback: copy the payload out and hand it to the channel.
/// Runs on libuvc's stream thread — must not panic (extern "C").
unsafe extern "C" fn frame_trampoline(frame: *mut ffi::UvcFrame, user: *mut c_void) {
    if frame.is_null() || user.is_null() {
        return;
    }
    let cb = &*(user as *const CallbackCtx);
    let data = ffi::sc_frame_data(frame);
    let len = ffi::sc_frame_bytes(frame);
    if data.is_null() || len == 0 {
        return;
    }
    let buf = std::slice::from_raw_parts(data, len).to_vec();
    cb.stats.inc_captured();
    match cb.sender.try_send(RawFrame {
        data: buf,
        width: ffi::sc_frame_width(frame),
        height: ffi::sc_frame_height(frame),
        is_mjpeg: ffi::sc_frame_is_mjpeg(frame) != 0,
        timestamp: Instant::now(),
    }) {
        Ok(()) => {}
        Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
            cb.stats.inc_dropped_at_capture();
        }
    }
}

/// Format-enumeration callback: append into the Vec behind `user`.
unsafe extern "C" fn format_trampoline(
    user: *mut c_void,
    is_mjpeg: c_int,
    width: u32,
    height: u32,
    fps: u32,
) {
    let out = &mut *(user as *mut Vec<CaptureFormat>);
    out.push(CaptureFormat {
        width,
        height,
        fps,
        pixel_format: if is_mjpeg != 0 {
            PixelFormat::Mjpeg
        } else {
            PixelFormat::Yuyv
        },
    });
}

impl UvcSource {
    /// Opens a UVC device over an Android USB fd. `device_path` is the
    /// `"fd:N"` string produced by `device::find_shadowcast` from the
    /// JNI-fed registry. The fd is owned by Java's `UsbDeviceConnection`;
    /// neither libusb nor this code ever closes it.
    pub fn new(device_path: &str, stats: Arc<FrameStats>) -> Result<Self> {
        let fd: i32 = device_path
            .strip_prefix("fd:")
            .and_then(|s| s.parse().ok())
            .with_context(|| {
                format!(
                    "Invalid Android device path '{}', expected 'fd:N'",
                    device_path
                )
            })?;

        let mut ctx = std::ptr::null_mut();
        let mut devh = std::ptr::null_mut();
        let res = unsafe { ffi::sc_open(fd, &mut ctx, &mut devh) };
        if res < 0 {
            bail!(
                "Failed to open UVC device over fd {}: {}",
                fd,
                ffi::strerror(res)
            );
        }

        // Depth 3 mirrors the other channel-based backend (avfoundation):
        // one frame of tolerance for render stalls without latency pile-up.
        let (frame_tx, frame_rx) = bounded(3);

        Ok(Self {
            ctx,
            devh,
            frame_tx,
            frame_rx,
            cb_ctx: None,
            streaming: false,
            current_format: None,
            stats,
        })
    }
}

impl VideoSource for UvcSource {
    fn supported_formats(&self) -> Vec<CaptureFormat> {
        let mut formats: Vec<CaptureFormat> = Vec::new();
        unsafe {
            ffi::sc_enum_formats(
                self.devh,
                format_trampoline,
                &mut formats as *mut Vec<CaptureFormat> as *mut c_void,
            );
        }
        // Sort by resolution (highest first), then fps (highest first),
        // per the trait contract; dedup identical entries.
        formats.sort_by(|a, b| {
            let res_a = a.width * a.height;
            let res_b = b.width * b.height;
            res_b.cmp(&res_a).then(b.fps.cmp(&a.fps))
        });
        formats.dedup();
        formats
    }

    fn set_format(&mut self, format: &CaptureFormat) -> Result<()> {
        // Probe/commit happens in start(); callers follow the
        // stop → set_format → start sequence (see app::handle_format_change).
        self.current_format = Some(format.clone());
        Ok(())
    }

    fn start(&mut self) -> Result<()> {
        if self.streaming {
            return Ok(());
        }
        let fmt = self
            .current_format
            .clone()
            .context("No format selected before start")?;

        let cb_ctx = Box::new(CallbackCtx {
            sender: self.frame_tx.clone(),
            stats: self.stats.clone(),
        });
        let user = &*cb_ctx as *const CallbackCtx as *mut c_void;

        let is_mjpeg = matches!(fmt.pixel_format, PixelFormat::Mjpeg);
        let res = unsafe {
            ffi::sc_start_stream(
                self.devh,
                is_mjpeg as c_int,
                fmt.width as c_int,
                fmt.height as c_int,
                fmt.fps as c_int,
                frame_trampoline,
                user,
            )
        };
        if res < 0 {
            bail!(
                "Failed to start UVC stream {}x{}@{}: {}",
                fmt.width,
                fmt.height,
                fmt.fps,
                ffi::strerror(res)
            );
        }
        // Keep the callback state alive for the duration of the stream.
        self.cb_ctx = Some(cb_ctx);
        self.streaming = true;
        log::info!(
            "UVC stream started: {}x{}@{} {:?}",
            fmt.width,
            fmt.height,
            fmt.fps,
            fmt.pixel_format
        );
        Ok(())
    }

    fn try_next_frame(&mut self) -> Result<Option<Frame>> {
        // Drain to the newest queued frame; decode only that one.
        let mut latest: Option<RawFrame> = None;
        let mut dropped = 0u64;
        loop {
            match self.frame_rx.try_recv() {
                Ok(raw) => {
                    if latest.is_some() {
                        dropped += 1;
                    }
                    latest = Some(raw);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => bail!("Video capture channel closed"),
            }
        }
        if dropped > 0 {
            self.stats.add_dropped_at_render(dropped);
        }
        let Some(raw) = latest else {
            return Ok(None);
        };

        let (rgba, width, height) = if raw.is_mjpeg {
            mjpeg_to_rgba(&raw.data).context("MJPEG decode failed")?
        } else {
            let expected = (raw.width as usize) * (raw.height as usize) * 2;
            if raw.data.len() < expected {
                bail!(
                    "Short YUYV frame: {} bytes < expected {}",
                    raw.data.len(),
                    expected
                );
            }
            (
                yuyv_to_rgba(&raw.data, raw.width, raw.height),
                raw.width,
                raw.height,
            )
        };

        Ok(Some(Frame {
            width,
            height,
            data: Arc::new(rgba),
            pixel_format: FramePixelFormat::Rgba8,
            timestamp: raw.timestamp,
        }))
    }

    fn stop(&mut self) -> Result<()> {
        if self.streaming {
            // Joins libuvc's stream thread; no callback runs after this
            // returns, so freeing cb_ctx afterwards is safe.
            unsafe { ffi::sc_stop_stream(self.devh) };
            self.streaming = false;
        }
        self.cb_ctx = None;
        Ok(())
    }
}

impl Drop for UvcSource {
    fn drop(&mut self) {
        let _ = self.stop();
        // Releases interfaces and the libusb handle. The wrapped fd itself
        // stays open — it belongs to Java's UsbDeviceConnection.
        unsafe { ffi::sc_close(self.ctx, self.devh) };
    }
}
