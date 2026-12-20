//! Which graphics API draws the picture.
//!
//! wgpu picks Vulkan on Windows when left to itself. DirectX 12 presents
//! through a DXGI flip-model swapchain, which Windows can hand straight to
//! the display in borderless fullscreen; Vulkan windows on Windows may go
//! through the desktop compositor instead. Which is quicker depends on the
//! driver, so the choice is exposed for side-by-side comparison.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GpuBackend {
    /// wgpu's own choice (Vulkan first on Windows and Linux, Metal on macOS).
    #[default]
    Auto,
    Vulkan,
    Dx12,
}

impl GpuBackend {
    /// Choices offered on this platform.
    #[cfg(target_os = "windows")]
    pub const ALL: &'static [GpuBackend] =
        &[GpuBackend::Auto, GpuBackend::Vulkan, GpuBackend::Dx12];
    #[cfg(not(target_os = "windows"))]
    pub const ALL: &'static [GpuBackend] = &[GpuBackend::Auto];

    pub fn label(self) -> &'static str {
        match self {
            GpuBackend::Auto => "Auto",
            GpuBackend::Vulkan => "Vulkan",
            GpuBackend::Dx12 => "DirectX 12",
        }
    }

    /// Value used in config files.
    pub fn key(self) -> &'static str {
        match self {
            GpuBackend::Auto => "auto",
            GpuBackend::Vulkan => "vulkan",
            GpuBackend::Dx12 => "dx12",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(GpuBackend::Auto),
            "vulkan" | "vk" => Some(GpuBackend::Vulkan),
            "dx12" | "d3d12" | "directx12" | "directx 12" => Some(GpuBackend::Dx12),
            _ => None,
        }
    }

    /// The `[display] backend` config value; `None` if unset or unknown.
    pub fn from_table(display: Option<&toml::Table>) -> Option<Self> {
        let value = display?.get("backend")?.as_str()?;
        let parsed = Self::parse(value);
        if parsed.is_none() {
            log::warn!("unknown [display] backend {:?}; using auto", value);
        }
        parsed
    }

    pub fn backends(self) -> wgpu::Backends {
        match self {
            GpuBackend::Auto => wgpu::Backends::all(),
            GpuBackend::Vulkan => wgpu::Backends::VULKAN,
            GpuBackend::Dx12 => wgpu::Backends::DX12,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_round_trips_keys() {
        for b in [GpuBackend::Auto, GpuBackend::Vulkan, GpuBackend::Dx12] {
            assert_eq!(GpuBackend::parse(b.key()), Some(b));
        }
        assert_eq!(GpuBackend::parse("D3D12"), Some(GpuBackend::Dx12));
        assert_eq!(GpuBackend::parse("metal"), None);
    }

    #[test]
    fn from_table_reads_display_backend() {
        let t: toml::Table = "backend = \"dx12\"".parse().unwrap();
        assert_eq!(GpuBackend::from_table(Some(&t)), Some(GpuBackend::Dx12));
        assert_eq!(GpuBackend::from_table(None), None);
    }
}
