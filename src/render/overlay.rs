use crate::capture::format::CaptureFormat;
use crate::render::adjust::{self, PictureAdjust};
use crate::render::backend::GpuBackend;
use crate::render::display::ScaleMode;
use crate::render::filter::FilterKind;
use std::time::{Duration, Instant};

pub struct Toolbar {
    pub visible: bool,
    pub volume: f32,
    pub selected_format_index: usize,
    pub is_recording: bool,
    /// Whether the record button/timer are shown. False on Android, where
    /// recording is unsupported (no FFmpeg in the build).
    pub recording_enabled: bool,
    pub recording_start: Option<Instant>,
    last_mouse_over: Option<Instant>,
    auto_hide_delay: Duration,

    // Action flags — read and cleared by the app each frame
    pub screenshot_requested: bool,
    pub recording_toggled: bool,
    pub format_changed: bool,
    pub scale_mode: ScaleMode,
    pub scale_mode_changed: bool,
    pub filter: FilterKind,
    pub filter_changed: bool,
    pub adjust: PictureAdjust,
    pub adjust_changed: bool,
    /// Graphics API drawing the picture; switching rebuilds the renderer.
    pub backend: GpuBackend,
    pub backend_changed: bool,
    /// Whether the picture-adjustment panel is open.
    picture_open: bool,
    /// Frame generation multiplier; 0 means off.
    pub framegen_multiplier: u32,
    pub framegen_changed: bool,
    /// Why frame generation stopped, shown as a hover tooltip.
    pub framegen_error: Option<String>,
}

impl Default for Toolbar {
    fn default() -> Self {
        Self::new()
    }
}

impl Toolbar {
    pub fn new() -> Self {
        Self {
            visible: false,
            volume: 1.0,
            selected_format_index: 0,
            is_recording: false,
            recording_enabled: cfg!(not(target_os = "android")),
            recording_start: None,
            last_mouse_over: None,
            auto_hide_delay: Duration::from_secs(3),
            screenshot_requested: false,
            recording_toggled: false,
            format_changed: false,
            scale_mode: ScaleMode::Fit,
            scale_mode_changed: false,
            filter: FilterKind::None,
            filter_changed: false,
            adjust: PictureAdjust::default(),
            adjust_changed: false,
            backend: GpuBackend::Auto,
            backend_changed: false,
            picture_open: false,
            framegen_multiplier: 0,
            framegen_changed: false,
            framegen_error: None,
        }
    }

    pub fn on_mouse_move(&mut self) {
        self.visible = true;
        self.last_mouse_over = Some(Instant::now());
    }

    pub fn toggle_recording(&mut self) {
        self.is_recording = !self.is_recording;
        if self.is_recording {
            self.recording_start = Some(Instant::now());
        } else {
            self.recording_start = None;
        }
        self.recording_toggled = true;
    }

    pub fn recording_elapsed(&self) -> Duration {
        self.recording_start
            .map(|start| start.elapsed())
            .unwrap_or(Duration::ZERO)
    }

    /// Per-frame bookkeeping that doesn't need an `egui::Context`. Split out
    /// from `ui()` so the render loop can skip the egui pass entirely when
    /// nothing is being drawn.
    pub fn tick(&mut self) {
        // Keep the toolbar up while the picture panel is open.
        if self.picture_open {
            self.last_mouse_over = Some(Instant::now());
        }
        if self.visible {
            if let Some(last) = self.last_mouse_over {
                if last.elapsed() > self.auto_hide_delay {
                    self.visible = false;
                }
            }
        }
    }

    /// Slider panel for the picture adjustments, floating above the toolbar.
    fn picture_panel(&mut self, ctx: &egui::Context) {
        let before = self.adjust;
        egui::Area::new(egui::Id::new("picture_panel"))
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -70.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(egui::Color32::from_rgba_unmultiplied(0, 0, 0, 210))
                    .inner_margin(egui::Margin::same(12))
                    .corner_radius(8.0)
                    .show(ui, |ui| {
                        egui::Grid::new("picture_grid")
                            .num_columns(2)
                            .spacing([12.0, 6.0])
                            .show(ui, |ui| {
                                let a = &mut self.adjust;
                                let row = |ui: &mut egui::Ui,
                                               name: &str,
                                               v: &mut f32,
                                               range: std::ops::RangeInclusive<f32>| {
                                    ui.label(name);
                                    ui.add(egui::Slider::new(v, range).fixed_decimals(2));
                                    ui.end_row();
                                };
                                row(ui, "Brightness", &mut a.brightness, adjust::BRIGHTNESS);
                                row(ui, "Contrast", &mut a.contrast, adjust::CONTRAST);
                                row(ui, "Saturation", &mut a.saturation, adjust::SATURATION);
                                row(ui, "Gamma", &mut a.gamma, adjust::GAMMA);
                                row(ui, "Temperature", &mut a.temperature, adjust::TEMPERATURE);
                                row(ui, "Sharpen", &mut a.sharpen, adjust::SHARPEN);
                            });
                        ui.horizontal(|ui| {
                            if ui.button("Reset").clicked() {
                                self.adjust = PictureAdjust::default();
                            }
                            if ui.button("Close").clicked() {
                                self.picture_open = false;
                            }
                        });
                    });
            });
        if self.adjust != before {
            self.adjust_changed = true;
        }
    }

    pub fn ui(&mut self, ctx: &egui::Context, formats: &[CaptureFormat]) {
        self.tick();

        // Toolbar — only when visible, floating centered at bottom with padding
        if self.visible {
            egui::Area::new(egui::Id::new("toolbar_panel"))
                .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -16.0))
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(egui::Color32::from_rgba_unmultiplied(0, 0, 0, 190))
                        .inner_margin(egui::Margin::symmetric(16, 8))
                        .corner_radius(8.0)
                        .show(ui, |ui| {
                            // Reset auto-hide when pointer is over toolbar
                            if ui.rect_contains_pointer(ui.max_rect()) {
                                self.last_mouse_over = Some(Instant::now());
                            }

                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 16.0;

                                // Volume
                                ui.label("🔊");
                                let old_volume = self.volume;
                                ui.add(
                                    egui::Slider::new(&mut self.volume, 0.0..=1.0)
                                        .show_value(false),
                                );
                                if (self.volume - old_volume).abs() > f32::EPSILON {
                                    self.last_mouse_over = Some(Instant::now());
                                }

                                ui.separator();

                                // Resolution dropdown
                                let current_label = formats
                                    .get(self.selected_format_index)
                                    .map(|f| f.to_string())
                                    .unwrap_or_else(|| "—".to_string());
                                let old_index = self.selected_format_index;
                                egui::ComboBox::from_id_salt("format_selector")
                                    .selected_text(&current_label)
                                    .show_ui(ui, |ui| {
                                        for (i, fmt) in formats.iter().enumerate() {
                                            ui.selectable_value(
                                                &mut self.selected_format_index,
                                                i,
                                                fmt.to_string(),
                                            );
                                        }
                                    });
                                if self.selected_format_index != old_index {
                                    self.format_changed = true;
                                    self.last_mouse_over = Some(Instant::now());
                                }

                                ui.separator();

                                // Scale mode
                                let old_mode = self.scale_mode;
                                egui::ComboBox::from_id_salt("scale_mode")
                                    .selected_text(self.scale_mode.label())
                                    .show_ui(ui, |ui| {
                                        for mode in ScaleMode::ALL {
                                            ui.selectable_value(
                                                &mut self.scale_mode,
                                                mode,
                                                mode.label(),
                                            );
                                        }
                                    });
                                if self.scale_mode != old_mode {
                                    self.scale_mode_changed = true;
                                    self.last_mouse_over = Some(Instant::now());
                                }

                                ui.separator();

                                // Display filter
                                let old_filter = self.filter;
                                egui::ComboBox::from_id_salt("display_filter")
                                    .selected_text(format!("Filter: {}", self.filter.label()))
                                    .show_ui(ui, |ui| {
                                        for kind in FilterKind::ALL {
                                            ui.selectable_value(
                                                &mut self.filter,
                                                kind,
                                                kind.label(),
                                            );
                                        }
                                    });
                                if self.filter != old_filter {
                                    self.filter_changed = true;
                                    self.last_mouse_over = Some(Instant::now());
                                }

                                // Graphics backend (only where there's a choice)
                                if GpuBackend::ALL.len() > 1 {
                                    let old_backend = self.backend;
                                    egui::ComboBox::from_id_salt("gpu_backend")
                                        .selected_text(format!("GPU: {}", self.backend.label()))
                                        .show_ui(ui, |ui| {
                                            for &b in GpuBackend::ALL {
                                                ui.selectable_value(
                                                    &mut self.backend,
                                                    b,
                                                    b.label(),
                                                );
                                            }
                                        })
                                        .response
                                        .on_hover_text(
                                            "Graphics API used to draw the picture. Switch to \
                                             compare latency; F12 shows which is active.",
                                        );
                                    if self.backend != old_backend {
                                        self.backend_changed = true;
                                        self.last_mouse_over = Some(Instant::now());
                                    }
                                }

                                // Picture adjustments panel toggle
                                let label = if self.adjust.is_neutral() {
                                    "Picture"
                                } else {
                                    "Picture •"
                                };
                                if ui
                                    .selectable_label(self.picture_open, label)
                                    .on_hover_text(
                                        "Brightness, contrast, saturation, gamma, \
                                         colour temperature and sharpening",
                                    )
                                    .clicked()
                                {
                                    self.picture_open = !self.picture_open;
                                }

                                ui.separator();

                                // Frame generation
                                let fg_label = |m: u32| {
                                    if m == 0 {
                                        "Frame gen: Off".to_string()
                                    } else {
                                        format!("Frame gen: {}×", m)
                                    }
                                };
                                let old_fg = self.framegen_multiplier;
                                let combo = egui::ComboBox::from_id_salt("framegen")
                                    .selected_text(fg_label(self.framegen_multiplier))
                                    .show_ui(ui, |ui| {
                                        for m in
                                            std::iter::once(0).chain(crate::framegen::MULTIPLIERS)
                                        {
                                            ui.selectable_value(
                                                &mut self.framegen_multiplier,
                                                m,
                                                fg_label(m),
                                            );
                                        }
                                    });
                                let tooltip = match &self.framegen_error {
                                    Some(e) => format!("Frame generation stopped: {}", e),
                                    None => "Inserts generated frames between captured ones. \
                                             Adds latency."
                                        .to_string(),
                                };
                                combo.response.on_hover_text(tooltip);
                                if self.framegen_multiplier != old_fg {
                                    self.framegen_changed = true;
                                    self.framegen_error = None;
                                    self.last_mouse_over = Some(Instant::now());
                                }

                                ui.separator();

                                if self.recording_enabled {
                                    // Record button
                                    if self.is_recording {
                                        let rec_button = egui::Button::new("⏹ Stop")
                                            .fill(egui::Color32::from_rgb(180, 30, 30));
                                        if ui.add(rec_button).clicked() {
                                            self.toggle_recording();
                                        }
                                    } else {
                                        let rec_button = egui::Button::new("⏺ Rec")
                                            .fill(egui::Color32::from_rgb(80, 80, 80));
                                        if ui.add(rec_button).clicked() {
                                            self.toggle_recording();
                                        }
                                    }
                                }

                                // Screenshot button
                                if ui.button("📸").clicked() {
                                    self.screenshot_requested = true;
                                }

                                // Recording timer
                                if self.recording_enabled && self.is_recording {
                                    let elapsed = self.recording_elapsed();
                                    let total_secs = elapsed.as_secs();
                                    let h = total_secs / 3600;
                                    let m = (total_secs % 3600) / 60;
                                    let s = total_secs % 60;
                                    let timer_text = format!("{:02}:{:02}:{:02}", h, m, s);
                                    ui.label(
                                        egui::RichText::new(timer_text)
                                            .small()
                                            .color(egui::Color32::GRAY),
                                    );
                                }
                            });
                        });
                });
        }

        if self.visible && self.picture_open {
            self.picture_panel(ctx);
        }

        // Request repaint for continuous timer updates
        ctx.request_repaint();
    }
}
