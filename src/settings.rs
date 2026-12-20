//! Settings changed from the toolbar that persist between runs (display
//! filter, picture adjustments and graphics backend).
//!
//! Stored in `display.toml` next to `shadowcast.toml`, written by the player:
//! the hand-edited config (and its comments) is never rewritten. Values saved
//! here take precedence over the config's `[display] filter` and `[adjust]`,
//! which act as the starting values until the first change.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::render::adjust::PictureAdjust;
use crate::render::backend::GpuBackend;
use crate::render::filter::FilterKind;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplaySettings {
    pub filter: FilterKind,
    pub adjust: PictureAdjust,
    /// `None` in files saved before the backend option existed; the
    /// config's `[display] backend` applies then.
    pub backend: Option<GpuBackend>,
}

impl DisplaySettings {
    pub fn default_path() -> PathBuf {
        crate::config::AppConfig::config_path().with_file_name("display.toml")
    }

    /// Reads saved settings; `None` if there are none (or they're unreadable).
    pub fn load(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let table: toml::Table = match text.parse() {
            Ok(t) => t,
            Err(e) => {
                log::warn!("ignoring {}: {}", path.display(), e);
                return None;
            }
        };
        let filter = table
            .get("filter")
            .and_then(|v| v.as_str())
            .and_then(FilterKind::parse)
            .unwrap_or(FilterKind::None);
        let adjust = PictureAdjust::from_table(table.get("adjust").and_then(|v| v.as_table()));
        let backend = table
            .get("backend")
            .and_then(|v| v.as_str())
            .and_then(GpuBackend::parse);
        Some(Self {
            filter,
            adjust,
            backend,
        })
    }

    pub fn to_toml(&self) -> String {
        let a = &self.adjust;
        let backend = self
            .backend
            .map(|b| format!("backend = \"{}\"\n", b.key()))
            .unwrap_or_default();
        format!(
            "# Written by shadowcast-player: toolbar display settings.\n\
             # Delete this file to fall back to shadowcast.toml's values.\n\
             filter = \"{}\"\n\
             {}\n\
             [adjust]\n\
             brightness = {:.3}\n\
             contrast = {:.3}\n\
             saturation = {:.3}\n\
             gamma = {:.3}\n\
             temperature = {:.3}\n\
             sharpen = {:.3}\n",
            self.filter.key(),
            backend,
            a.brightness,
            a.contrast,
            a.saturation,
            a.gamma,
            a.temperature,
            a.sharpen,
        )
    }

    /// Writes atomically (temp file + rename) so a crash mid-write can't
    /// leave a truncated file.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, self.to_toml())?;
        std::fs::rename(&tmp, path)
    }
}

/// Saves settings a short while after they stop changing, so dragging a
/// slider doesn't write the file every frame.
pub struct SettingsSaver {
    path: PathBuf,
    saved: Option<DisplaySettings>,
    pending: Option<(DisplaySettings, Instant)>,
}

impl SettingsSaver {
    const QUIET: Duration = Duration::from_millis(750);

    pub fn new(path: PathBuf, current: Option<DisplaySettings>) -> Self {
        Self {
            path,
            saved: current,
            pending: None,
        }
    }

    /// Records the latest settings; call whenever they may have changed.
    pub fn update(&mut self, settings: DisplaySettings, now: Instant) {
        if self.saved == Some(settings) {
            self.pending = None;
        } else if self.pending.map(|(s, _)| s) != Some(settings) {
            self.pending = Some((settings, now));
        }
    }

    /// Saves if the settings have been stable for a moment. Call regularly.
    pub fn tick(&mut self, now: Instant) {
        if let Some((_, since)) = self.pending {
            if now.duration_since(since) >= Self::QUIET {
                self.flush();
            }
        }
    }

    /// Saves any unsaved change now (e.g. on exit).
    pub fn flush(&mut self) {
        if let Some((settings, _)) = self.pending.take() {
            match settings.save(&self.path) {
                Ok(()) => {
                    log::debug!("saved display settings to {}", self.path.display());
                    self.saved = Some(settings);
                }
                Err(e) => log::warn!("could not save {}: {}", self.path.display(), e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir()
            .join(format!("shadowcast-settings-test-{}", std::process::id()))
            .join(name)
    }

    fn sample() -> DisplaySettings {
        DisplaySettings {
            filter: FilterKind::Crt,
            adjust: PictureAdjust {
                saturation: 0.25,
                sharpen: 0.5,
                gamma: 1.2,
                ..PictureAdjust::default()
            },
            backend: Some(GpuBackend::Dx12),
        }
    }

    #[test]
    fn round_trip() {
        let path = temp_path("round_trip.toml");
        sample().save(&path).unwrap();
        assert_eq!(DisplaySettings::load(&path), Some(sample()));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn missing_or_garbage_file_loads_none() {
        assert_eq!(DisplaySettings::load(&temp_path("missing.toml")), None);
        let path = temp_path("garbage.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "filter = = nope").unwrap();
        assert_eq!(DisplaySettings::load(&path), None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn saver_waits_for_changes_to_settle() {
        let path = temp_path("saver.toml");
        let _ = std::fs::remove_file(&path);
        let mut saver = SettingsSaver::new(path.clone(), None);
        let t0 = Instant::now();
        saver.update(sample(), t0);
        saver.tick(t0 + Duration::from_millis(100));
        assert!(!path.exists(), "saved while still changing");
        saver.tick(t0 + Duration::from_secs(1));
        assert_eq!(DisplaySettings::load(&path), Some(sample()));

        // Unchanged settings don't schedule another write.
        std::fs::remove_file(&path).unwrap();
        saver.update(sample(), t0 + Duration::from_secs(2));
        saver.tick(t0 + Duration::from_secs(5));
        assert!(!path.exists());
    }
}
