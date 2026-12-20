//! Optional frame generation: raises the displayed frame rate by inserting
//! interpolated frames between captured ones, at the cost of added latency.
//!
//! Backends implement [`shadowcast_core::framegen::FrameInterpolator`] and are
//! picked by name from the `[framegen]` config section. This module owns the
//! worker thread and presentation timing, shared by every backend.

pub mod blend;
mod pacing;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, Receiver, RecvTimeoutError, Sender, TrySendError};
use shadowcast_core::framegen::{FrameGenError, FrameInterpolator};

use crate::capture::format::{Frame, FramePixelFormat};
use crate::capture::video::FrameTap;
use pacing::Pacer;

/// Multipliers offered in the UI. Backends may support a subset.
pub const MULTIPLIERS: [u32; 3] = [2, 3, 4];

/// Backend names usable in this build; the first is the default. Maxine is
/// Windows-only, so elsewhere it is left out and blend is the default.
pub fn available_backends() -> &'static [&'static str] {
    #[cfg(all(feature = "framegen-maxine", windows))]
    {
        &["maxine", "blend"]
    }
    #[cfg(not(all(feature = "framegen-maxine", windows)))]
    {
        &["blend"]
    }
}

fn create_backend(
    name: &str,
    settings: &toml::Table,
) -> Result<Box<dyn FrameInterpolator>, FrameGenError> {
    match name {
        "blend" => Ok(Box::new(blend::Blend::default())),
        #[cfg(feature = "framegen-maxine")]
        "maxine" => shadowcast_framegen_maxine::create(
            &shadowcast_framegen_maxine::MaxineSettings::from_toml(settings),
        ),
        other => {
            let _ = settings;
            Err(format!(
                "unknown frame generation backend '{}' (available: {})",
                other,
                available_backends().join(", ")
            )
            .into())
        }
    }
}

/// The `[framegen]` config section.
///
/// ```toml
/// [framegen]
/// enabled = true        # start with frame generation on
/// backend = "maxine"    # or "blend"
/// multiplier = 2        # 2, 3 or 4
///
/// [framegen.maxine]     # backend-specific settings
/// sdk_dir = 'C:\path\to\VideoFX\bin'
/// mode = "medium"       # low | medium | high
/// ```
#[derive(Debug, Clone)]
pub struct FrameGenConfig {
    pub enabled: bool,
    pub backend: String,
    pub multiplier: u32,
    /// The `[framegen.<backend>]` table, passed to the backend.
    pub backend_settings: toml::Table,
}

impl FrameGenConfig {
    pub fn from_table(table: Option<&toml::Table>) -> Self {
        let empty = toml::Table::new();
        let table = table.unwrap_or(&empty);
        let backend = table
            .get("backend")
            .and_then(|v| v.as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| available_backends()[0].to_owned());
        let multiplier = table
            .get("multiplier")
            .and_then(|v| v.as_integer())
            .and_then(|m| u32::try_from(m).ok())
            .filter(|m| MULTIPLIERS.contains(m))
            .unwrap_or(2);
        let backend_settings = table
            .get(&backend)
            .and_then(|v| v.as_table())
            .cloned()
            .unwrap_or_default();
        Self {
            enabled: table
                .get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            backend,
            multiplier,
            backend_settings,
        }
    }
}

/// A frame ready to be shown.
pub struct ShownFrame {
    /// True for interpolated frames, false for captured ones.
    pub generated: bool,
    pub data: Arc<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    pub pixel_format: FramePixelFormat,
}

struct Input {
    data: Arc<Vec<u8>>,
    width: u32,
    height: u32,
    pixel_format: FramePixelFormat,
    captured: Instant,
}

struct Scheduled {
    frame: ShownFrame,
    present_at: Instant,
}

/// Counters and timings shared with the UI.
#[derive(Default)]
struct Shared {
    work_us: AtomicU64,
    delay_us: AtomicU64,
    generated: AtomicU64,
    /// Generated frames that were ready only after their display time.
    late: AtomicU64,
    /// Source pairs passed through without interpolation because the
    /// backend was behind.
    skipped: AtomicU64,
    /// Frames skipped at display time because more were due than redraws
    /// could show (the screen refreshes slower than the output rate).
    display_dropped: AtomicU64,
    error: Mutex<Option<String>>,
    /// Tells the worker to exit. The input channel can't signal that by
    /// closing, because a capture tap may still hold a sender.
    stop: AtomicBool,
}

/// Snapshot for the stats overlay.
#[derive(Clone)]
pub struct FrameGenStats {
    pub backend: String,
    pub multiplier: u32,
    pub work: Duration,
    pub delay: Duration,
    pub generated: u64,
    pub late: u64,
    pub skipped: u64,
    pub display_dropped: u64,
}

pub struct FrameGenStage {
    backend: String,
    multiplier: u32,
    input_tx: Option<Sender<Input>>,
    output_rx: Receiver<Scheduled>,
    pending: VecDeque<Scheduled>,
    thread: Option<JoinHandle<()>>,
    shared: Arc<Shared>,
}

impl FrameGenStage {
    /// Starts the worker thread. The backend is created on that thread, so a
    /// failure (e.g. SDK missing) shows up later via [`Self::error`].
    pub fn start(config: &FrameGenConfig, multiplier: u32) -> std::io::Result<Self> {
        // Two waiting inputs: enough to ride out jitter; more just adds lag.
        let (input_tx, input_rx) = bounded::<Input>(2);
        let (output_tx, output_rx) = bounded::<Scheduled>(16);
        let shared = Arc::new(Shared::default());

        let backend = config.backend.clone();
        let settings = config.backend_settings.clone();
        let worker_shared = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("framegen".into())
            .spawn(move || {
                worker(
                    &backend,
                    &settings,
                    multiplier,
                    input_rx,
                    output_tx,
                    &worker_shared,
                )
            })?;
        log::info!("Frame generation on: {} {}x", config.backend, multiplier);

        Ok(Self {
            backend: config.backend.clone(),
            multiplier,
            input_tx: Some(input_tx),
            output_rx,
            pending: VecDeque::new(),
            thread: Some(thread),
            shared,
        })
    }

    /// A callback for [`crate::capture::video::VideoSource::set_frame_tap`],
    /// so decoded frames reach the worker directly instead of waiting for the
    /// render loop to poll. Same drop-if-busy behaviour as [`Self::push`].
    pub fn tap(&self) -> Option<FrameTap> {
        let tx = self.input_tx.clone()?;
        let shared = Arc::clone(&self.shared);
        Some(Arc::new(move |frame: Frame| {
            let input = Input {
                data: frame.data,
                width: frame.width,
                height: frame.height,
                pixel_format: frame.pixel_format,
                captured: frame.timestamp,
            };
            if let Err(TrySendError::Full(_)) = tx.try_send(input) {
                shared.skipped.fetch_add(1, Ordering::Relaxed);
            }
        }))
    }

    /// Hands a captured frame to the worker. Never blocks: if the worker is
    /// still busy with two queued frames, this one is dropped.
    pub fn push(
        &self,
        data: Arc<Vec<u8>>,
        width: u32,
        height: u32,
        pixel_format: FramePixelFormat,
        captured: Instant,
    ) {
        let Some(tx) = &self.input_tx else { return };
        let input = Input {
            data,
            width,
            height,
            pixel_format,
            captured,
        };
        if let Err(TrySendError::Full(_)) = tx.try_send(input) {
            self.shared.skipped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Returns the next frame to show, if one has fallen due. Called once
    /// per redraw.
    ///
    /// Frames are shown one per redraw, oldest first: timestamp jitter often
    /// makes two frames fall due within one refresh interval, and showing
    /// only the newer would silently discard the other (at 2x on a 155 Hz
    /// screen that lost ~30% of frames). One frame of backlog is allowed;
    /// beyond that the oldest are skipped so latency stays bounded.
    pub fn poll(&mut self, now: Instant) -> Option<ShownFrame> {
        while let Ok(s) = self.output_rx.try_recv() {
            self.pending.push_back(s);
        }
        let due = self
            .pending
            .iter()
            .take_while(|s| s.present_at <= now)
            .count();
        let skip = due.saturating_sub(2);
        if skip > 0 {
            self.pending.drain(..skip);
            self.shared
                .display_dropped
                .fetch_add(skip as u64, Ordering::Relaxed);
        }
        if due == 0 {
            return None;
        }
        self.pending.pop_front().map(|s| s.frame)
    }

    /// Set if the backend failed to load or run; the stage then stops.
    pub fn error(&self) -> Option<String> {
        self.shared.error.lock().ok().and_then(|e| e.clone())
    }

    pub fn stats(&self) -> FrameGenStats {
        let s = &self.shared;
        FrameGenStats {
            backend: self.backend.clone(),
            multiplier: self.multiplier,
            work: Duration::from_micros(s.work_us.load(Ordering::Relaxed)),
            delay: Duration::from_micros(s.delay_us.load(Ordering::Relaxed)),
            generated: s.generated.load(Ordering::Relaxed),
            late: s.late.load(Ordering::Relaxed),
            skipped: s.skipped.load(Ordering::Relaxed),
            display_dropped: s.display_dropped.load(Ordering::Relaxed),
        }
    }
}

impl Drop for FrameGenStage {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.input_tx.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn fail(shared: &Shared, msg: String) {
    log::error!("Frame generation disabled: {}", msg);
    if let Ok(mut e) = shared.error.lock() {
        *e = Some(msg);
    }
}

fn worker(
    backend_name: &str,
    settings: &toml::Table,
    multiplier: u32,
    input_rx: Receiver<Input>,
    output_tx: Sender<Scheduled>,
    shared: &Shared,
) {
    let mut backend = match create_backend(backend_name, settings) {
        Ok(b) => b,
        Err(e) => return fail(shared, e.to_string()),
    };
    if !backend.supported_multipliers().contains(&multiplier) {
        return fail(
            shared,
            format!(
                "backend '{}' does not support {}x",
                backend_name, multiplier
            ),
        );
    }

    let mut pacer = Pacer::default();
    let mut prev: Option<Input> = None;
    let mut size: Option<(u32, u32)> = None;
    let mut last_log = Instant::now();

    let send = |frame: ShownFrame, present_at: Instant| {
        // If the render side stopped polling, dropping is the right call.
        let _ = output_tx.try_send(Scheduled { frame, present_at });
    };

    loop {
        if shared.stop.load(Ordering::Relaxed) {
            break;
        }
        let input = match input_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(input) => input,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        // Parallel decoders can finish slightly out of order; a frame older
        // than the last one used is stale, so drop it.
        if prev.as_ref().is_some_and(|p| input.captured <= p.captured) {
            continue;
        }
        if size != Some((input.width, input.height)) {
            if let Err(e) = backend.configure(input.width, input.height, multiplier) {
                return fail(shared, format!("{} setup failed: {}", backend_name, e));
            }
            backend.reset();
            // A new size is a new stream: its rate and per-frame cost differ,
            // so start the timing estimates over.
            pacer = Pacer::default();
            prev = None;
            size = Some((input.width, input.height));
        }
        if let Some(p) = &prev {
            pacer.observe_period(input.captured.saturating_duration_since(p.captured));
        }

        // If another frame is already waiting we are behind: show this one
        // without interpolating rather than fall further back.
        let behind = !input_rx.is_empty();
        let schedule = pacer.schedule(multiplier);

        match (&prev, schedule) {
            (Some(p), Some(schedule)) if !behind => {
                let len = input.data.len();
                let mut out: Vec<Vec<u8>> = (1..multiplier).map(|_| vec![0u8; len]).collect();
                if let Err(e) = backend.interpolate(&p.data, &input.data, &mut out) {
                    return fail(shared, format!("{} failed: {}", backend_name, e));
                }
                let ready = Instant::now();
                pacer.observe_work(ready.saturating_duration_since(input.captured));

                for (buf, offset) in out.into_iter().zip(&schedule) {
                    let present_at = input.captured + *offset;
                    if present_at < ready {
                        shared.late.fetch_add(1, Ordering::Relaxed);
                    }
                    shared.generated.fetch_add(1, Ordering::Relaxed);
                    send(
                        ShownFrame {
                            generated: true,
                            data: Arc::new(buf),
                            width: input.width,
                            height: input.height,
                            pixel_format: input.pixel_format,
                        },
                        present_at,
                    );
                }
                let real_at = input.captured + *schedule.last().expect("schedule has real slot");
                send(real_frame(&input), real_at);
            }
            _ => {
                if prev.is_some() && behind {
                    shared.skipped.fetch_add(1, Ordering::Relaxed);
                }
                // Keep the same latency as interpolated frames so the
                // picture doesn't jump when interpolation resumes.
                let delay = pacer.delay(multiplier).unwrap_or_default();
                send(real_frame(&input), input.captured + delay);
            }
        }

        if let Some(w) = pacer.work() {
            shared
                .work_us
                .store(w.as_micros() as u64, Ordering::Relaxed);
        }
        if let Some(d) = pacer.delay(multiplier) {
            shared
                .delay_us
                .store(d.as_micros() as u64, Ordering::Relaxed);
        }
        prev = Some(input);

        if last_log.elapsed() >= Duration::from_secs(5) {
            last_log = Instant::now();
            log::debug!(
                "framegen {} {}x: capture->ready {:.1} ms, delay {:.1} ms, generated {}, late {}, skipped {}",
                backend_name,
                multiplier,
                pacer.work().unwrap_or_default().as_secs_f64() * 1000.0,
                pacer.delay(multiplier).unwrap_or_default().as_secs_f64() * 1000.0,
                shared.generated.load(Ordering::Relaxed),
                shared.late.load(Ordering::Relaxed),
                shared.skipped.load(Ordering::Relaxed),
            );
        }
    }
}

fn real_frame(input: &Input) -> ShownFrame {
    ShownFrame {
        generated: false,
        data: Arc::clone(&input.data),
        width: input.width,
        height: input.height,
        pixel_format: input.pixel_format,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_backend_runs_on_this_platform() {
        let config = FrameGenConfig::from_table(None);
        if cfg!(windows) {
            assert_eq!(config.backend, available_backends()[0]);
        } else {
            // Maxine is Windows-only; defaulting to it elsewhere fails on enable.
            assert_eq!(config.backend, "blend");
            assert!(!available_backends().contains(&"maxine"));
        }
    }

    #[test]
    fn config_defaults_and_backend_table() {
        let table: toml::Table = toml::from_str(
            r#"
            enabled = true
            backend = "blend"
            multiplier = 3
            [blend]
            foo = 1
            "#,
        )
        .unwrap();
        let c = FrameGenConfig::from_table(Some(&table));
        assert!(c.enabled);
        assert_eq!(c.backend, "blend");
        assert_eq!(c.multiplier, 3);
        assert!(c.backend_settings.contains_key("foo"));

        let c = FrameGenConfig::from_table(None);
        assert!(!c.enabled);
        assert_eq!(c.multiplier, 2);
    }

    #[test]
    fn invalid_multiplier_falls_back_to_2x() {
        let table: toml::Table = toml::from_str("multiplier = 7").unwrap();
        assert_eq!(FrameGenConfig::from_table(Some(&table)).multiplier, 2);
    }

    /// Two frames due in the same redraw are shown on consecutive redraws,
    /// not collapsed into one; a deeper backlog is trimmed to one extra.
    #[test]
    fn poll_shows_due_frames_one_per_redraw() {
        let config = FrameGenConfig {
            enabled: true,
            backend: "blend".into(),
            multiplier: 2,
            backend_settings: toml::Table::new(),
        };
        let mut stage = FrameGenStage::start(&config, 2).unwrap();
        let now = Instant::now();
        let frame = |v: u8, at: Instant| Scheduled {
            frame: ShownFrame {
                generated: false,
                data: Arc::new(vec![v]),
                width: 1,
                height: 1,
                pixel_format: FramePixelFormat::Rgba8,
            },
            present_at: at,
        };
        let past = now - Duration::from_millis(5);
        stage.pending.push_back(frame(1, past));
        stage.pending.push_back(frame(2, past));
        stage
            .pending
            .push_back(frame(3, now + Duration::from_secs(1)));
        assert_eq!(stage.poll(now).unwrap().data[0], 1);
        assert_eq!(stage.poll(now).unwrap().data[0], 2);
        assert!(stage.poll(now).is_none());

        // Four due at once: the two oldest are skipped.
        stage.pending.clear();
        for v in 1..=4 {
            stage.pending.push_back(frame(v, past));
        }
        assert_eq!(stage.poll(now).unwrap().data[0], 3);
        assert_eq!(stage.poll(now).unwrap().data[0], 4);
        assert_eq!(stage.stats().display_dropped, 2);
    }

    /// A live tap keeps a sender to the worker's input; dropping the stage
    /// must still stop and join the worker rather than hang.
    #[test]
    fn drop_with_live_tap_does_not_hang() {
        let config = FrameGenConfig {
            enabled: true,
            backend: "blend".into(),
            multiplier: 2,
            backend_settings: toml::Table::new(),
        };
        let stage = FrameGenStage::start(&config, 2).unwrap();
        let tap = stage.tap().expect("tap");
        tap(Frame {
            width: 1,
            height: 1,
            data: Arc::new(vec![0; 4]),
            pixel_format: FramePixelFormat::Rgba8,
            timestamp: Instant::now(),
        });
        let started = Instant::now();
        drop(stage);
        assert!(started.elapsed() < Duration::from_secs(2));
        // The orphaned tap is still safe to call.
        tap(Frame {
            width: 1,
            height: 1,
            data: Arc::new(vec![0; 4]),
            pixel_format: FramePixelFormat::Rgba8,
            timestamp: Instant::now(),
        });
    }

    /// Feeds frames at 60 fps through the blend backend and checks that
    /// generated and real frames come out, in order, at increasing times.
    #[test]
    fn blend_stage_produces_interleaved_frames() {
        let config = FrameGenConfig {
            enabled: true,
            backend: "blend".into(),
            multiplier: 2,
            backend_settings: toml::Table::new(),
        };
        let mut stage = FrameGenStage::start(&config, 2).unwrap();
        let t0 = Instant::now();
        let period = Duration::from_micros(16_667);
        let mut shown = Vec::new();
        for i in 0..10u8 {
            let captured = t0 + period * i as u32;
            while Instant::now() < captured {
                std::thread::sleep(Duration::from_millis(1));
                if let Some(f) = stage.poll(Instant::now()) {
                    shown.push(f.data[0]);
                }
            }
            stage.push(
                Arc::new(vec![i * 20; 16]),
                2,
                2,
                FramePixelFormat::Rgba8,
                captured,
            );
        }
        let end = Instant::now() + Duration::from_millis(100);
        while Instant::now() < end {
            if let Some(f) = stage.poll(Instant::now()) {
                shown.push(f.data[0]);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(stage.error().is_none());
        assert!(stage.stats().generated > 0, "no frames generated");
        // Values only ever increase: no frame shown out of order.
        assert!(shown.windows(2).all(|w| w[0] <= w[1]), "{shown:?}");
        // Some shown values are blends (odd multiples of 10), not real frames.
        assert!(shown.iter().any(|v| v % 20 == 10), "{shown:?}");
    }
}
