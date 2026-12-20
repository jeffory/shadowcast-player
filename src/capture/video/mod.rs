use anyhow::Result;

use super::format::{CaptureFormat, Frame};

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
