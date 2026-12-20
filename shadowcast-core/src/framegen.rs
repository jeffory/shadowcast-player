//! Frame-generation (interpolation) backends.
//!
//! A backend takes two consecutive captured frames and synthesises the
//! in-between frames that raise the displayed frame rate. The host owns
//! threading and presentation timing; a backend only does the maths, so the
//! same pacing logic is shared by every backend (a simple blend, NVIDIA
//! Maxine VFG, a future RIFE/ONNX backend, ...).
//!
//! All frames are tightly packed RGBA8: `width * height * 4` bytes, rows
//! top-to-bottom, no padding.

use std::error::Error;

/// Error type for backends: anything printable that can cross threads.
pub type FrameGenError = Box<dyn Error + Send + Sync>;

pub trait FrameInterpolator: Send {
    /// Short identifier, matching the `backend` value in the config file.
    fn name(&self) -> &str;

    /// Output-rate multipliers this backend can produce, e.g. `[2, 3, 4]`.
    /// A multiplier of `m` yields `m - 1` generated frames per source pair.
    fn supported_multipliers(&self) -> Vec<u32>;

    /// Prepares the backend for a frame size and multiplier. Called before the
    /// first `interpolate` and again whenever either value changes, so it is
    /// the place for expensive setup (model load, GPU allocation).
    fn configure(&mut self, width: u32, height: u32, multiplier: u32) -> Result<(), FrameGenError>;

    /// Generates the frames between `prev` and `next`.
    ///
    /// `out` holds exactly `multiplier - 1` buffers; `out[i]` must receive the
    /// frame at time `(i + 1) / multiplier` between `prev` (t = 0) and `next`
    /// (t = 1). Each buffer is resized by the host to `width * height * 4`
    /// before the call, so backends write into it rather than allocating.
    fn interpolate(
        &mut self,
        prev: &[u8],
        next: &[u8],
        out: &mut [Vec<u8>],
    ) -> Result<(), FrameGenError>;

    /// The stream was interrupted (reconnect, format change): forget any
    /// state carried between calls, such as a cached copy of the last frame.
    fn reset(&mut self) {}
}
