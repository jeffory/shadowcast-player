use std::io::Cursor;
use std::sync::Arc;
use std::time::Instant;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

// Re-export shared types from shadowcast-core
pub use shadowcast_core::{CaptureFormat, PixelFormat};

/// Convert YUYV (4:2:2) buffer to RGBA (alpha = 255).
/// Uses BT.601 studio-range conversion.
pub fn yuyv_to_rgba(yuyv: &[u8], width: u32, height: u32) -> Vec<u8> {
    let pixel_count = (width * height) as usize;
    let mut rgba = Vec::with_capacity(pixel_count * 4);

    for chunk in yuyv.as_chunks::<4>().0 {
        let y0 = chunk[0] as f32;
        let u = chunk[1] as f32;
        let y1 = chunk[2] as f32;
        let v = chunk[3] as f32;

        for y in [y0, y1] {
            let c = y - 16.0;
            let d = u - 128.0;
            let e = v - 128.0;

            let r = (1.164 * c + 1.596 * e).clamp(0.0, 255.0) as u8;
            let g = (1.164 * c - 0.392 * d - 0.813 * e).clamp(0.0, 255.0) as u8;
            let b = (1.164 * c + 2.017 * d).clamp(0.0, 255.0) as u8;

            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }

    rgba
}

/// Layout of pixel data in `Frame.data`.
///
/// The native macOS path keeps BGRA end-to-end so the GPU can do the channel
/// swizzle via the texture format (wgpu's `Bgra8UnormSrgb`). Linux and Windows
/// decode MJPEG/YUYV on the CPU straight to RGBA, which uploads to the GPU
/// as-is (wgpu has no 24-bit format, so RGB would need a per-frame expansion).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FramePixelFormat {
    /// 4 bytes per pixel, order B, G, R, A. Produced by AVFoundation.
    Bgra8,
    /// 4 bytes per pixel, order R, G, B, A (A = 255). Produced by the v4l2
    /// and Media Foundation backends after MJPEG/YUYV decode.
    Rgba8,
}

impl FramePixelFormat {
    pub fn bytes_per_pixel(self) -> usize {
        match self {
            FramePixelFormat::Bgra8 => 4,
            FramePixelFormat::Rgba8 => 4,
        }
    }
}

pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// Pixel buffer shared via `Arc` so fan-out to the recorder / screenshot /
    /// last-frame slot is a cheap refcount bump instead of a full `Vec` clone
    /// (at 1080p60 BGRA that is ~475 MB/s of allocator traffic avoided).
    pub data: Arc<Vec<u8>>,
    pub pixel_format: FramePixelFormat,
    pub timestamp: Instant,
}

/// Decode an MJPEG frame (JPEG buffer) to RGBA (alpha = 255).
pub fn mjpeg_to_rgba(jpeg_data: &[u8]) -> anyhow::Result<(Vec<u8>, u32, u32)> {
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(Cursor::new(jpeg_data), options);
    decoder
        .decode_headers()
        .map_err(|e| anyhow::anyhow!("JPEG header error: {:?}", e))?;

    let info = decoder
        .info()
        .ok_or_else(|| anyhow::anyhow!("No dimensions in JPEG"))?;
    let width = info.width as u32;
    let height = info.height as u32;

    let pixels = decoder
        .decode()
        .map_err(|e| anyhow::anyhow!("JPEG decode error: {:?}", e))?;

    Ok((pixels, width, height))
}
