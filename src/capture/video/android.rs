use std::sync::Arc;

use anyhow::{bail, Result};

use super::VideoSource;
use crate::capture::format::{CaptureFormat, Frame};
use crate::stats::FrameStats;

/// UVC-over-libusb capture source.
///
/// Phase-1 stub: `device::find_shadowcast` only returns a device once the
/// Java side pushes a USB fd, and the fd-consuming UVC implementation lands
/// with the Phase-2 backend (see
/// `docs/superpowers/specs/2026-07-09-android-support-design.md`). Until
/// then `new` fails cleanly and the app stays in the reconnect loop.
pub struct UvcSource;

impl UvcSource {
    pub fn new(_device_path: &str, _stats: Arc<FrameStats>) -> Result<Self> {
        bail!("UVC capture not yet implemented on Android")
    }
}

impl VideoSource for UvcSource {
    fn supported_formats(&self) -> Vec<CaptureFormat> {
        Vec::new()
    }

    fn set_format(&mut self, _format: &CaptureFormat) -> Result<()> {
        bail!("UVC capture not yet implemented on Android")
    }

    fn start(&mut self) -> Result<()> {
        bail!("UVC capture not yet implemented on Android")
    }

    fn try_next_frame(&mut self) -> Result<Option<Frame>> {
        bail!("UVC capture not yet implemented on Android")
    }

    fn stop(&mut self) -> Result<()> {
        Ok(())
    }
}
