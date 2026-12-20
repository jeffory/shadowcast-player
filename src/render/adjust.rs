//! Picture adjustments (brightness, contrast, saturation, gamma, colour
//! temperature, sharpening), applied on the GPU in the final draw.
//!
//! Configuration (`shadowcast.toml`), all optional; values shown are neutral:
//! ```toml
//! [adjust]
//! brightness = 0.0    # -1..1
//! contrast = 0.0      # -1..1
//! saturation = 0.0    # -1..1 (-1 = greyscale)
//! gamma = 1.0         # 0.5..2 (>1 brightens shadows)
//! temperature = 0.0   # -1..1 (cool..warm)
//! sharpen = 0.0       # 0..1
//! ```

use std::ops::RangeInclusive;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PictureAdjust {
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub gamma: f32,
    pub temperature: f32,
    pub sharpen: f32,
}

impl Default for PictureAdjust {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 0.0,
            saturation: 0.0,
            gamma: 1.0,
            temperature: 0.0,
            sharpen: 0.0,
        }
    }
}

pub const BRIGHTNESS: RangeInclusive<f32> = -1.0..=1.0;
pub const CONTRAST: RangeInclusive<f32> = -1.0..=1.0;
pub const SATURATION: RangeInclusive<f32> = -1.0..=1.0;
pub const GAMMA: RangeInclusive<f32> = 0.5..=2.0;
pub const TEMPERATURE: RangeInclusive<f32> = -1.0..=1.0;
pub const SHARPEN: RangeInclusive<f32> = 0.0..=1.0;

fn clamp(v: f32, r: &RangeInclusive<f32>) -> f32 {
    v.clamp(*r.start(), *r.end())
}

impl PictureAdjust {
    /// True when every setting is at its neutral value, so the shader can
    /// skip the adjustment work entirely.
    pub fn is_neutral(&self) -> bool {
        *self == Self::default()
    }

    /// Reads the `[adjust]` config section; missing keys stay neutral and
    /// out-of-range values are clamped.
    pub fn from_table(table: Option<&toml::Table>) -> Self {
        let mut a = Self::default();
        let Some(t) = table else {
            return a;
        };
        let num = |key: &str| {
            t.get(key).and_then(|v| {
                v.as_float()
                    .or_else(|| v.as_integer().map(|i| i as f64))
                    .map(|f| f as f32)
            })
        };
        if let Some(v) = num("brightness") {
            a.brightness = clamp(v, &BRIGHTNESS);
        }
        if let Some(v) = num("contrast") {
            a.contrast = clamp(v, &CONTRAST);
        }
        if let Some(v) = num("saturation") {
            a.saturation = clamp(v, &SATURATION);
        }
        if let Some(v) = num("gamma") {
            a.gamma = clamp(v, &GAMMA);
        }
        if let Some(v) = num("temperature") {
            a.temperature = clamp(v, &TEMPERATURE);
        }
        if let Some(v) = num("sharpen") {
            a.sharpen = clamp(v, &SHARPEN);
        }
        a
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_neutral() {
        assert!(PictureAdjust::default().is_neutral());
        assert!(PictureAdjust::from_table(None).is_neutral());
    }

    #[test]
    fn config_values_are_read_and_clamped() {
        let t: toml::Table = toml::from_str(
            r#"
            saturation = 0.3
            contrast = 5
            gamma = 0.1
            sharpen = 0.5
            "#,
        )
        .unwrap();
        let a = PictureAdjust::from_table(Some(&t));
        assert!((a.saturation - 0.3).abs() < 1e-6);
        assert_eq!(a.contrast, 1.0);
        assert_eq!(a.gamma, 0.5);
        assert_eq!(a.sharpen, 0.5);
        assert_eq!(a.brightness, 0.0);
        assert!(!a.is_neutral());
    }
}
