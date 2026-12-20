//! Display filters: CRT and scanline looks applied in the final draw.
//!
//! Configuration (`shadowcast.toml`):
//! ```toml
//! [display]
//! filter = "crt"            # none | scanlines | crt
//!
//! [display.crt]             # optional overrides of the preset values,
//!                           # applied to both the scanlines and CRT filters
//! virtual_lines = 0         # 0 = auto; e.g. 240 or 480 for a fixed count
//! scanline_strength = 0.65  # 0..1
//! mask_strength = 0.35      # 0..1 (phosphor mask, CRT only by default)
//! mask = "aperture"         # aperture | shadow
//! curvature = 0.04          # 0 = flat
//! vignette = 0.25           # 0 = none
//! glow = 0.15               # 0 = none
//! ```

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterKind {
    None,
    Scanlines,
    Crt,
}

impl FilterKind {
    pub const ALL: [FilterKind; 3] = [FilterKind::None, FilterKind::Scanlines, FilterKind::Crt];

    pub fn label(&self) -> &'static str {
        match self {
            FilterKind::None => "None",
            FilterKind::Scanlines => "Scanlines",
            FilterKind::Crt => "CRT",
        }
    }

    /// Name used in config and settings files.
    pub fn key(&self) -> &'static str {
        match self {
            FilterKind::None => "none",
            FilterKind::Scanlines => "scanlines",
            FilterKind::Crt => "crt",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "none" | "off" => Some(FilterKind::None),
            "scanlines" | "scanline" => Some(FilterKind::Scanlines),
            "crt" => Some(FilterKind::Crt),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaskType {
    /// Vertical RGB stripes (Trinitron-style).
    ApertureGrille,
    /// RGB triads staggered on alternate rows.
    ShadowMask,
}

/// Tunable look of a filter. Values are the shader's inputs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FilterParams {
    /// Scanlines across the picture; 0 picks automatically (see
    /// [`effective_lines`]).
    pub virtual_lines: u32,
    pub scanline_strength: f32,
    pub mask_strength: f32,
    pub mask: MaskType,
    pub curvature: f32,
    pub vignette: f32,
    pub glow: f32,
}

impl FilterParams {
    /// Built-in starting point for each filter.
    pub fn preset(kind: FilterKind) -> Self {
        match kind {
            FilterKind::None => FilterParams {
                virtual_lines: 0,
                scanline_strength: 0.0,
                mask_strength: 0.0,
                mask: MaskType::ApertureGrille,
                curvature: 0.0,
                vignette: 0.0,
                glow: 0.0,
            },
            FilterKind::Scanlines => FilterParams {
                virtual_lines: 0,
                scanline_strength: 0.55,
                mask_strength: 0.0,
                mask: MaskType::ApertureGrille,
                curvature: 0.0,
                vignette: 0.0,
                glow: 0.0,
            },
            FilterKind::Crt => FilterParams {
                virtual_lines: 0,
                scanline_strength: 0.65,
                mask_strength: 0.35,
                mask: MaskType::ApertureGrille,
                curvature: 0.04,
                vignette: 0.25,
                glow: 0.15,
            },
        }
    }
}

/// The `[display]` config section: initial filter plus overrides.
#[derive(Debug, Clone, Default)]
pub struct FilterConfig {
    pub initial: Option<FilterKind>,
    overrides: toml::Table,
}

impl FilterConfig {
    pub fn from_table(display: Option<&toml::Table>) -> Self {
        let Some(display) = display else {
            return Self::default();
        };
        let initial = display
            .get("filter")
            .and_then(|v| v.as_str())
            .and_then(|s| {
                let kind = FilterKind::parse(s);
                if kind.is_none() {
                    log::warn!("display.filter: unknown filter '{}', using none", s);
                }
                kind
            });
        // `[display.filter]` can't coexist with `filter = "..."` in TOML, so
        // overrides live under `[display.crt]`.
        let overrides = display
            .get("crt")
            .and_then(|v| v.as_table())
            .cloned()
            .unwrap_or_default();
        Self { initial, overrides }
    }

    /// Preset values for `kind`, with any configured overrides applied.
    pub fn params(&self, kind: FilterKind) -> FilterParams {
        let mut p = FilterParams::preset(kind);
        if kind == FilterKind::None {
            return p;
        }
        let num = |key: &str| {
            self.overrides.get(key).and_then(|v| {
                v.as_float()
                    .or_else(|| v.as_integer().map(|i| i as f64))
                    .map(|f| f as f32)
            })
        };
        if let Some(v) = num("virtual_lines") {
            p.virtual_lines = v.max(0.0) as u32;
        }
        if let Some(v) = num("scanline_strength") {
            p.scanline_strength = v.clamp(0.0, 1.0);
        }
        if let Some(v) = num("mask_strength") {
            p.mask_strength = v.clamp(0.0, 1.0);
        }
        if let Some(v) = num("curvature") {
            p.curvature = v.clamp(0.0, 0.5);
        }
        if let Some(v) = num("vignette") {
            p.vignette = v.clamp(0.0, 2.0);
        }
        if let Some(v) = num("glow") {
            p.glow = v.clamp(0.0, 1.0);
        }
        match self.overrides.get("mask").and_then(|v| v.as_str()) {
            Some(m) if m.eq_ignore_ascii_case("shadow") => p.mask = MaskType::ShadowMask,
            Some(m) if m.eq_ignore_ascii_case("aperture") => p.mask = MaskType::ApertureGrille,
            Some(m) => log::warn!("display.crt.mask: unknown mask '{}'", m),
            None => {}
        }
        p
    }
}

/// Number of scanlines to draw over a picture `source_h` lines tall shown
/// `display_h` screen pixels tall.
///
/// Real scanlines need several screen pixels per line; with fewer they turn
/// into moiré. So in auto mode a low-resolution source (e.g. 240p shown at
/// 1440p) gets one scanline per source line, while a high-resolution one
/// (e.g. 1080p on a 1440p screen) gets about one line per 3 screen pixels,
/// giving a 480-line look.
pub fn effective_lines(requested: u32, source_h: u32, display_h: f32) -> f32 {
    if requested > 0 {
        return requested as f32;
    }
    let source = source_h.max(1) as f32;
    if display_h >= source * 2.5 {
        source
    } else {
        (display_h / 3.0).round().max(120.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_lines_low_res_source_keeps_its_lines() {
        assert_eq!(effective_lines(0, 240, 1440.0), 240.0);
        assert_eq!(effective_lines(0, 480, 1440.0), 480.0);
    }

    #[test]
    fn auto_lines_high_res_source_uses_virtual_lines() {
        assert_eq!(effective_lines(0, 1080, 1440.0), 480.0);
        assert_eq!(effective_lines(0, 2160, 1440.0), 480.0);
    }

    #[test]
    fn explicit_lines_win() {
        assert_eq!(effective_lines(240, 1080, 1440.0), 240.0);
    }

    #[test]
    fn config_initial_filter_and_overrides() {
        let t: toml::Table = toml::from_str(
            r#"
            filter = "crt"
            [crt]
            virtual_lines = 240
            mask = "shadow"
            curvature = 0
            glow = 0.3
            "#,
        )
        .unwrap();
        let c = FilterConfig::from_table(Some(&t));
        assert_eq!(c.initial, Some(FilterKind::Crt));
        let p = c.params(FilterKind::Crt);
        assert_eq!(p.virtual_lines, 240);
        assert_eq!(p.mask, MaskType::ShadowMask);
        assert_eq!(p.curvature, 0.0);
        assert!((p.glow - 0.3).abs() < 1e-6);
        // Untouched values keep the preset.
        assert_eq!(
            p.mask_strength,
            FilterParams::preset(FilterKind::Crt).mask_strength
        );
        // "None" ignores overrides entirely.
        assert_eq!(
            c.params(FilterKind::None),
            FilterParams::preset(FilterKind::None)
        );
    }

    #[test]
    fn unknown_filter_is_ignored() {
        let t: toml::Table = toml::from_str(r#"filter = "vhs""#).unwrap();
        assert_eq!(FilterConfig::from_table(Some(&t)).initial, None);
    }
}
