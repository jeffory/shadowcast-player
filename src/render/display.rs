use std::sync::Arc;

use anyhow::Result;
use winit::window::Window;

use crate::capture::format::FramePixelFormat;
use crate::render::adjust::PictureAdjust;
use crate::render::backend::GpuBackend;
use crate::render::filter::{effective_lines, FilterKind, FilterParams, MaskType};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScaleMode {
    Fit,
    Fill,
    Stretch,
    NoScale,
}

impl ScaleMode {
    pub fn label(&self) -> &'static str {
        match self {
            ScaleMode::Fit => "Fit",
            ScaleMode::Fill => "Fill",
            ScaleMode::Stretch => "Stretch",
            ScaleMode::NoScale => "100%",
        }
    }

    pub const ALL: [ScaleMode; 4] = [
        ScaleMode::Fit,
        ScaleMode::Fill,
        ScaleMode::Stretch,
        ScaleMode::NoScale,
    ];
}

/// Mirrors `QuadUniforms` in shader.wgsl (96 bytes, same field order).
#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct QuadUniforms {
    scale: [f32; 2],
    offset: [f32; 2],
    lines: f32,
    scanline_strength: f32,
    mask_strength: f32,
    curvature: f32,
    vignette: f32,
    glow: f32,
    mode: u32,
    mask_type: u32,
    source_size: [f32; 2],
    line_px: f32,
    _pad: f32,
    brightness: f32,
    contrast: f32,
    saturation: f32,
    gamma: f32,
    temperature: f32,
    sharpen: f32,
    adjust: u32,
    _pad2: f32,
}

const _: () = assert!(std::mem::size_of::<QuadUniforms>() == 96);

impl QuadUniforms {
    fn quad(scale: [f32; 2]) -> Self {
        Self {
            scale,
            offset: [0.0, 0.0],
            lines: 0.0,
            scanline_strength: 0.0,
            mask_strength: 0.0,
            curvature: 0.0,
            vignette: 0.0,
            glow: 0.0,
            mode: 0,
            mask_type: 0,
            source_size: [1.0, 1.0],
            line_px: 0.0,
            _pad: 0.0,
            brightness: 0.0,
            contrast: 0.0,
            saturation: 0.0,
            gamma: 1.0,
            temperature: 0.0,
            sharpen: 0.0,
            adjust: 0,
            _pad2: 0.0,
        }
    }
}

pub struct DisplayRenderer {
    pub device: Arc<wgpu::Device>,
    pub queue: Arc<wgpu::Queue>,
    pub surface: wgpu::Surface<'static>,
    pub surface_config: wgpu::SurfaceConfiguration,
    pub render_pipeline: wgpu::RenderPipeline,
    pub bind_group_layout: wgpu::BindGroupLayout,
    pub sampler: wgpu::Sampler,
    pub texture: Option<wgpu::Texture>,
    pub texture_view: Option<wgpu::TextureView>,
    pub bind_group: Option<wgpu::BindGroup>,
    pub texture_width: u32,
    pub texture_height: u32,
    texture_format: wgpu::TextureFormat,
    pub uniform_buffer: wgpu::Buffer,
    pub uniform_bind_group: wgpu::BindGroup,
    _uniform_bind_group_layout: wgpu::BindGroupLayout,
    filter: FilterKind,
    filter_params: FilterParams,
    adjust: PictureAdjust,
    /// What is drawing the picture, e.g. "DirectX 12 · NVIDIA GeForce RTX
    /// 4080", for the stats overlay.
    pub backend_info: String,
}

impl DisplayRenderer {
    pub async fn new(window: Arc<Window>, backend: GpuBackend) -> Result<Self> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: backend.backends(),
            ..Default::default()
        });

        let surface = instance.create_surface(window.clone())?;

        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
            })
            .await
            .ok_or_else(|| anyhow::anyhow!("No {} GPU adapter for this window", backend.label()))?;

        let (device, queue) = adapter
            .request_device(
                &wgpu::DeviceDescriptor {
                    label: Some("shadowcast-player device"),
                    required_features: wgpu::Features::empty(),
                    required_limits: wgpu::Limits::default(),
                    ..Default::default()
                },
                None,
            )
            .await?;

        let device = Arc::new(device);
        let queue = Arc::new(queue);

        let surface_caps = surface.get_capabilities(&adapter);
        // egui does its own gamma handling and warns if we hand it an sRGB
        // surface, so prefer a linear `Rgba8Unorm` / `Bgra8Unorm`. The sample
        // quad shader outputs in the same color space as its input (the
        // capture device gives us already-gamma-encoded pixels), so a linear
        // surface is visually correct for the video path too.
        let surface_format = surface_caps
            .formats
            .iter()
            .find(|f| !f.is_srgb())
            .copied()
            .unwrap_or(surface_caps.formats[0]);

        let size = window.inner_size();
        let surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: surface_format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            alpha_mode: surface_caps.alpha_modes[0],
            view_formats: vec![],
            // One frame in flight instead of two: removes ~one vsync interval
            // (~16 ms at 60 Hz) of added end-to-end display latency. The extra
            // pipelining headroom isn't needed for a single fullscreen textured
            // quad + egui overlay on modern GPUs.
            desired_maximum_frame_latency: 1,
        };
        surface.configure(&device, &surface_config);

        let info = adapter.get_info();
        let backend_info = format!(
            "{} · {}",
            match info.backend {
                wgpu::Backend::Dx12 => "DirectX 12",
                wgpu::Backend::Vulkan => "Vulkan",
                wgpu::Backend::Metal => "Metal",
                wgpu::Backend::Gl => "OpenGL",
                other => other.to_str(),
            },
            info.name,
        );
        log::info!("Renderer: {} ({:?})", backend_info, surface_config.format);

        // Catch shader/pipeline errors instead of letting wgpu treat them as
        // fatal, so a backend that can't build them falls back (see
        // `App::create_renderer`) rather than crashing the player.
        device.push_error_scope(wgpu::ErrorFilter::Validation);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("fullscreen quad shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("video bind group layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let uniform_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("uniform bind group layout"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    // Fragment too: the display filter reads its settings here.
                    visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                }],
            });

        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("quad uniform buffer"),
            size: std::mem::size_of::<QuadUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("uniform bind group"),
            layout: &uniform_bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            }],
        });

        // Initialize with identity (stretch) uniforms
        queue.write_buffer(
            &uniform_buffer,
            0,
            bytemuck::cast_slice(&[QuadUniforms::quad([1.0, 1.0])]),
        );

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("video pipeline layout"),
            bind_group_layouts: &[&bind_group_layout, &uniform_bind_group_layout],
            push_constant_ranges: &[],
        });

        let render_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("video render pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        if let Some(e) = device.pop_error_scope().await {
            anyhow::bail!(
                "{} could not build the video pipeline: {}",
                backend.label(),
                e
            );
        }

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("video sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        Ok(Self {
            device,
            queue,
            surface,
            surface_config,
            render_pipeline,
            bind_group_layout,
            sampler,
            texture: None,
            texture_view: None,
            bind_group: None,
            texture_width: 0,
            texture_height: 0,
            texture_format: wgpu::TextureFormat::Bgra8Unorm,
            uniform_buffer,
            uniform_bind_group,
            _uniform_bind_group_layout: uniform_bind_group_layout,
            filter: FilterKind::None,
            filter_params: FilterParams::preset(FilterKind::None),
            adjust: PictureAdjust::default(),
            backend_info,
        })
    }

    /// Clears the displayed frame, causing the render pass to show black.
    pub fn clear_frame(&mut self) {
        self.bind_group = None;
        self.texture = None;
        self.texture_view = None;
    }

    pub fn upload_frame(&mut self, data: &[u8], width: u32, height: u32, format: FramePixelFormat) {
        // Both the texture and the surface are non-sRGB (`*Unorm`), so the
        // already-gamma-encoded bytes from the capture device pass through
        // unchanged: no automatic sRGB decode on sample, no re-encode on
        // surface write. This matches what egui wants (it does its own
        // gamma) and produces a visually correct video image.
        let target_format = match format {
            FramePixelFormat::Bgra8 => wgpu::TextureFormat::Bgra8Unorm,
            FramePixelFormat::Rgba8 => wgpu::TextureFormat::Rgba8Unorm,
        };

        if self.texture.is_none()
            || self.texture_width != width
            || self.texture_height != height
            || self.texture_format != target_format
        {
            self.create_texture(width, height, target_format);
        }

        let Some(texture) = &self.texture else {
            return;
        };

        let copy = wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        };
        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };

        // Both formats are 4 bytes per pixel and match their texture format,
        // so the frame uploads as-is with no CPU conversion.
        self.queue.write_texture(
            copy,
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * width),
                rows_per_image: Some(height),
            },
            extent,
        );
    }

    fn create_texture(&mut self, width: u32, height: u32, format: wgpu::TextureFormat) {
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("video texture"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });

        let texture_view = texture.create_view(&wgpu::TextureViewDescriptor::default());

        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("video bind group"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&texture_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });

        self.texture = Some(texture);
        self.texture_view = Some(texture_view);
        self.bind_group = Some(bind_group);
        self.texture_width = width;
        self.texture_height = height;
        self.texture_format = format;
    }

    /// Selects the display filter applied in the final draw.
    pub fn set_filter(&mut self, kind: FilterKind, params: FilterParams) {
        self.filter = kind;
        self.filter_params = params;
    }

    /// Sets the picture adjustments applied in the final draw.
    pub fn set_adjust(&mut self, adjust: PictureAdjust) {
        self.adjust = adjust;
    }

    /// Updates the quad placement (and the filter settings, which depend on
    /// the on-screen size). Cheap; called every frame.
    pub fn set_scale_mode(&self, mode: ScaleMode, video_w: u32, video_h: u32) {
        let surface_w = self.surface_config.width as f32;
        let surface_h = self.surface_config.height as f32;
        let vw = video_w.max(1) as f32;
        let vh = video_h.max(1) as f32;

        // Fraction of the surface the quad covers on each axis.
        let scale = match mode {
            ScaleMode::Stretch => [1.0, 1.0],
            ScaleMode::Fit | ScaleMode::Fill => {
                let sx = surface_w / vw;
                let sy = surface_h / vh;
                let s = if mode == ScaleMode::Fit {
                    sx.min(sy)
                } else {
                    sx.max(sy)
                };
                [(vw * s) / surface_w, (vh * s) / surface_h]
            }
            ScaleMode::NoScale => [vw / surface_w, vh / surface_h],
        };

        let mut u = QuadUniforms::quad(scale);
        u.source_size = [vw, vh];
        let a = &self.adjust;
        if !a.is_neutral() {
            u.adjust = 1;
            u.brightness = a.brightness;
            u.contrast = a.contrast;
            u.saturation = a.saturation;
            u.gamma = a.gamma;
            u.temperature = a.temperature;
            u.sharpen = a.sharpen;
        }
        if self.filter != FilterKind::None {
            let p = &self.filter_params;
            let display_h = scale[1] * surface_h;
            let lines = effective_lines(p.virtual_lines, video_h, display_h);
            u.mode = 1;
            u.lines = lines;
            u.line_px = display_h / lines;
            u.scanline_strength = p.scanline_strength;
            u.mask_strength = p.mask_strength;
            u.mask_type = match p.mask {
                MaskType::ApertureGrille => 0,
                MaskType::ShadowMask => 1,
            };
            u.curvature = p.curvature;
            u.vignette = p.vignette;
            u.glow = p.glow;
        }

        self.queue
            .write_buffer(&self.uniform_buffer, 0, bytemuck::cast_slice(&[u]));
    }

    /// Waits for the next swapchain image. With vsync this is where a redraw
    /// blocks until the display is ready, so take the newest video frame
    /// *after* this returns: a frame fetched before the wait would be up to
    /// one refresh old by the time it is drawn. Reconfigures and retries once
    /// if the surface went stale (e.g. after a mode change).
    pub fn acquire(&self) -> Result<wgpu::SurfaceTexture> {
        let output = match self.surface.get_current_texture() {
            Err(wgpu::SurfaceError::Outdated | wgpu::SurfaceError::Lost) => {
                self.surface.configure(&self.device, &self.surface_config);
                self.surface.get_current_texture()
            }
            r => r,
        };
        Ok(output?)
    }

    /// Records the video pass into `output` (from [`Self::acquire`]).
    pub fn render_frame(&self, output: &wgpu::SurfaceTexture) -> wgpu::CommandEncoder {
        let view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("render encoder"),
            });

        {
            let mut render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("video render pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });

            if let Some(bind_group) = &self.bind_group {
                render_pass.set_pipeline(&self.render_pipeline);
                render_pass.set_bind_group(0, bind_group, &[]);
                render_pass.set_bind_group(1, &self.uniform_bind_group, &[]);
                render_pass.draw(0..6, 0..1);
            }
        }

        encoder
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.surface_config.width = width;
            self.surface_config.height = height;
            self.surface.configure(&self.device, &self.surface_config);
        }
    }

    pub fn surface_format(&self) -> wgpu::TextureFormat {
        self.surface_config.format
    }
}
