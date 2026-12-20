use anyhow::Result;

use std::sync::Arc;

use super::format::{CaptureFormat, Frame};

/// Callback receiving every decoded frame as soon as it is ready, on the
/// backend's decode thread(s). Must not block. Frames from parallel decoders
/// can arrive slightly out of order.
pub type FrameTap = Arc<dyn Fn(Frame) + Send + Sync>;

/// Trait for video capture sources.
pub trait VideoSource {
    /// Returns all supported capture formats, sorted by resolution (highest first)
    /// then fps (highest first).
    fn supported_formats(&self) -> Vec<CaptureFormat>;

    /// Configures the device to use the given format.
    fn set_format(&mut self, format: &CaptureFormat) -> Result<()>;

    /// Starts the capture stream.
    fn start(&mut self) -> Result<()>;

    /// Returns the most recent frame available, draining any stale frames so
    /// the caller always sees the newest pixels. Returns `Ok(None)` if no new
    /// frame is available since the last call; callers should then re-use the
    /// previously uploaded frame rather than block.
    ///
    /// All backends capture and decode on their own thread, so this never
    /// blocks on the device.
    fn try_next_frame(&mut self) -> Result<Option<Frame>>;

    /// Stops the capture stream.
    fn stop(&mut self) -> Result<()>;

    /// Installs (or with `None`, removes) a [`FrameTap`] that sees each frame
    /// straight from the decoder, skipping the render loop's polling delay.
    /// Frames still arrive via `try_next_frame` as well. Returns `false` if
    /// the backend has no decode thread to tap; callers then forward frames
    /// from `try_next_frame` themselves. Persists across stop/start.
    fn set_frame_tap(&mut self, _tap: Option<FrameTap>) -> bool {
        false
    }
}

#[cfg(target_os = "linux")]
mod v4l2;
#[cfg(target_os = "linux")]
pub use v4l2::V4l2Source as PlatformVideoSource;

#[cfg(target_os = "macos")]
mod avfoundation;
#[cfg(target_os = "macos")]
pub use avfoundation::AvFoundationSource as PlatformVideoSource;

#[cfg(target_os = "windows")]
mod mediafoundation;
#[cfg(target_os = "windows")]
pub use mediafoundation::MediaFoundationSource as PlatformVideoSource;

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
mod uvc_ffi;
#[cfg(target_os = "android")]
pub use android::UvcSource as PlatformVideoSource;
