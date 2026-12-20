//! NVIDIA Maxine Video Frame Generation (VFG) backend.
//!
//! The Maxine Video Effects SDK is not bundled: it is downloaded separately
//! (free NVIDIA Developer Program account) and its DLLs are loaded at runtime
//! from the SDK's `bin` folder, so the player builds and runs without it.
//! Requires an RTX 40 (Ada) or RTX 50 (Blackwell) GPU on Windows.
//!
//! Configuration (`[framegen.maxine]` in shadowcast.toml):
//! - `sdk_dir`: folder containing `NVVideoEffects.dll`. Defaults to
//!   `%NV_VIDEO_EFFECTS_PATH%`, then
//!   `%ProgramFiles%\NVIDIA Corporation\NVIDIA Video Effects`.
//! - `model_dir`: defaults to `<sdk_dir>\models`.
//! - `mode`: `"low"`, `"medium"` (default) or `"high"` quality.

use std::path::PathBuf;

use shadowcast_core::framegen::{FrameGenError, FrameInterpolator};

#[cfg(target_os = "windows")]
mod ffi;
#[cfg(target_os = "windows")]
mod vfg;

/// Quality mode passed to the VFG model. Lower is faster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Low = 0,
    Medium = 1,
    High = 2,
}

#[derive(Debug, Clone)]
pub struct MaxineSettings {
    pub sdk_dir: Option<PathBuf>,
    pub model_dir: Option<PathBuf>,
    pub mode: Mode,
}

impl Default for MaxineSettings {
    fn default() -> Self {
        Self {
            sdk_dir: None,
            model_dir: None,
            mode: Mode::Medium,
        }
    }
}

impl MaxineSettings {
    /// Reads `sdk_dir`, `model_dir` and `mode` from a config table, keeping
    /// defaults for anything missing or unrecognised.
    pub fn from_toml(table: &toml::Table) -> Self {
        let path = |key: &str| table.get(key).and_then(|v| v.as_str()).map(PathBuf::from);
        let mode = match table.get("mode").and_then(|v| v.as_str()) {
            Some(m) if m.eq_ignore_ascii_case("low") => Mode::Low,
            Some(m) if m.eq_ignore_ascii_case("high") => Mode::High,
            Some(m) if !m.eq_ignore_ascii_case("medium") => {
                log::warn!("framegen.maxine: unknown mode '{}', using medium", m);
                Mode::Medium
            }
            _ => Mode::Medium,
        };
        Self {
            sdk_dir: path("sdk_dir"),
            model_dir: path("model_dir"),
            mode,
        }
    }

    /// The SDK folder to load from, following the same search order as
    /// NVIDIA's own loader (explicit setting, env var, Program Files).
    pub fn resolved_sdk_dir(&self) -> PathBuf {
        if let Some(dir) = &self.sdk_dir {
            return dir.clone();
        }
        if let Some(dir) = std::env::var_os("NV_VIDEO_EFFECTS_PATH") {
            return PathBuf::from(dir);
        }
        let program_files =
            std::env::var_os("ProgramFiles").unwrap_or_else(|| "C:\\Program Files".into());
        PathBuf::from(program_files)
            .join("NVIDIA Corporation")
            .join("NVIDIA Video Effects")
    }
}

/// Loads the Maxine SDK and returns a VFG interpolator. Fails with a
/// readable message if the SDK, the VFG feature or a suitable GPU is missing.
/// GPU resources are only allocated on the first `configure` call, which
/// must happen on the thread that will call `interpolate`.
pub fn create(settings: &MaxineSettings) -> Result<Box<dyn FrameInterpolator>, FrameGenError> {
    #[cfg(target_os = "windows")]
    {
        Ok(Box::new(vfg::MaxineVfg::load(settings)?))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = settings;
        Err("NVIDIA Maxine frame generation is only available on Windows".into())
    }
}
