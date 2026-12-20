//! Parallel MJPEG/YUYV decode for the CPU-decoding capture backends.
//!
//! A single core decodes a 4K MJPEG frame in roughly 25–30 ms, too slow for
//! 4K60 (16.7 ms) or 1440p120 (8.3 ms). The capture thread hands each raw
//! sample to a small pool of decoder threads, so several frames decode at
//! once. Frames can finish out of order; the receiving side only ever shows
//! the newest, so [`LatestFrameReceiver`] simply discards anything older than
//! what it last returned instead of reordering.

use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use anyhow::{Context, Result};
use crossbeam_channel::{bounded, Receiver, Sender, TryRecvError, TrySendError};

use crate::capture::format::{
    mjpeg_to_rgba, yuyv_to_rgba, CaptureFormat, Frame, FramePixelFormat, PixelFormat,
};
use crate::capture::video::FrameTap;

/// Shared, swappable tap: the owner can install or clear it while decoders run.
pub type TapSlot = Arc<Mutex<Option<FrameTap>>>;
use crate::stats::FrameStats;

/// Most decoder threads to run. Four covers 4K60 with headroom on the
/// measured ~27 ms/frame decode cost.
const MAX_DECODER_THREADS: usize = 4;

/// An RGBA frame produced by the decoder pool.
pub struct DecodedFrame {
    /// Capture order; higher is newer.
    pub seq: u64,
    pub data: Arc<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    /// When the raw sample came off the device (before decode).
    pub timestamp: Instant,
}

struct Job {
    seq: u64,
    bytes: Vec<u8>,
    timestamp: Instant,
}

/// Decoder threads fed by the capture thread. Dropping the pool stops and
/// joins every decoder thread.
pub struct DecodePool {
    job_tx: Option<Sender<Job>>,
    threads: Vec<JoinHandle<()>>,
    next_seq: u64,
    stats: Arc<FrameStats>,
}

/// Leave a core for the capture thread and one for the render thread.
fn decoder_thread_count() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get().saturating_sub(2))
        .unwrap_or(1)
        .clamp(1, MAX_DECODER_THREADS)
}

impl DecodePool {
    /// Starts the decoder threads. Decoded frames go to `out`; once the pool
    /// is dropped every sender is gone and the receiver sees a disconnect.
    /// Each decoded frame is also handed to the tap in `tap`, if one is set.
    pub fn new(
        format: &CaptureFormat,
        out: Sender<DecodedFrame>,
        stats: Arc<FrameStats>,
        tap: TapSlot,
    ) -> Result<Self> {
        let count = decoder_thread_count();
        // One waiting job per thread: enough to absorb arrival jitter, small
        // enough that an overloaded pool drops frames instead of adding lag.
        let (job_tx, job_rx) = bounded::<Job>(count);

        let mut threads = Vec::with_capacity(count);
        for i in 0..count {
            let rx = job_rx.clone();
            let out = out.clone();
            let format = format.clone();
            let stats = Arc::clone(&stats);
            let tap = Arc::clone(&tap);
            let thread = std::thread::Builder::new()
                .name(format!("frame-decode-{i}"))
                .spawn(move || decode_loop(rx, out, format, stats, tap))
                .context("Failed to spawn frame decode thread")?;
            threads.push(thread);
        }
        log::info!("Decoding {} with {} threads", format, count);

        Ok(Self {
            job_tx: Some(job_tx),
            threads,
            next_seq: 0,
            stats,
        })
    }

    /// Hands a raw sample to the decoders. If every decoder is busy and the
    /// queue is full the sample is dropped: a skipped frame is better than a
    /// growing backlog of stale ones.
    pub fn submit(&mut self, bytes: Vec<u8>, timestamp: Instant) {
        let seq = self.next_seq;
        self.next_seq += 1;
        let Some(tx) = &self.job_tx else { return };
        match tx.try_send(Job {
            seq,
            bytes,
            timestamp,
        }) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => self.stats.inc_dropped_at_capture(),
            Err(TrySendError::Disconnected(_)) => {}
        }
    }
}

impl Drop for DecodePool {
    fn drop(&mut self) {
        // Closing the job channel ends each decoder's `recv` loop.
        self.job_tx.take();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

fn decode_loop(
    jobs: Receiver<Job>,
    out: Sender<DecodedFrame>,
    format: CaptureFormat,
    stats: Arc<FrameStats>,
    tap: TapSlot,
) {
    for job in jobs.iter() {
        let (data, width, height) = match format.pixel_format {
            PixelFormat::Mjpeg => match mjpeg_to_rgba(&job.bytes) {
                Ok(decoded) => decoded,
                Err(e) => {
                    log::warn!("JPEG decode failed: {}", e);
                    continue;
                }
            },
            PixelFormat::Yuyv => (
                yuyv_to_rgba(&job.bytes, format.width, format.height),
                format.width,
                format.height,
            ),
        };

        stats.inc_captured();
        let data = Arc::new(data);

        // Clone the callback out of the lock so a slow tap can't stall the
        // owner swapping it.
        let tap_fn = tap.lock().ok().and_then(|t| t.clone());
        if let Some(tap_fn) = tap_fn {
            tap_fn(Frame {
                width,
                height,
                data: Arc::clone(&data),
                pixel_format: FramePixelFormat::Rgba8,
                timestamp: job.timestamp,
            });
        }

        match out.try_send(DecodedFrame {
            seq: job.seq,
            data,
            width,
            height,
            timestamp: job.timestamp,
        }) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => stats.inc_dropped_at_capture(),
            Err(TrySendError::Disconnected(_)) => return,
        }
    }
}

/// Render-side end of the decoder pool's output channel.
pub struct LatestFrameReceiver {
    rx: Receiver<DecodedFrame>,
    last_seq: Option<u64>,
}

/// Capacity of the decoded-frame channel: room for every decoder to finish
/// one frame plus one waiting, before decoders start dropping.
pub fn decoded_channel() -> (Sender<DecodedFrame>, LatestFrameReceiver) {
    let (tx, rx) = bounded(MAX_DECODER_THREADS + 1);
    (tx, LatestFrameReceiver { rx, last_seq: None })
}

impl LatestFrameReceiver {
    /// Returns the newest frame decoded since the last call, or `None` if
    /// nothing newer than the last returned frame is ready. Older and
    /// out-of-order frames are discarded and counted as dropped at render.
    pub fn take_latest(&mut self, stats: &FrameStats) -> Result<Option<DecodedFrame>> {
        let mut latest: Option<DecodedFrame> = None;
        let mut dropped = 0u64;
        loop {
            match self.rx.try_recv() {
                Ok(frame) => {
                    let newer = latest.as_ref().is_none_or(|l| frame.seq > l.seq);
                    if newer {
                        if latest.replace(frame).is_some() {
                            dropped += 1;
                        }
                    } else {
                        dropped += 1;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => anyhow::bail!("capture channel closed"),
            }
        }

        // A frame that finished decoding after a newer one was already shown.
        if let (Some(frame), Some(last)) = (&latest, self.last_seq) {
            if frame.seq <= last {
                latest = None;
                dropped += 1;
            }
        }

        if dropped > 0 {
            stats.add_dropped_at_render(dropped);
        }
        if let Some(frame) = &latest {
            self.last_seq = Some(frame.seq);
        }
        Ok(latest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(seq: u64) -> DecodedFrame {
        DecodedFrame {
            seq,
            data: Arc::new(Vec::new()),
            width: 1,
            height: 1,
            timestamp: Instant::now(),
        }
    }

    #[test]
    fn take_latest_returns_newest_and_skips_stale() {
        let stats = FrameStats::default();
        let (tx, mut rx) = decoded_channel();

        assert!(rx.take_latest(&stats).unwrap().is_none());

        // Finished out of order: newest wins regardless of arrival order.
        tx.send(frame(2)).unwrap();
        tx.send(frame(0)).unwrap();
        tx.send(frame(1)).unwrap();
        assert_eq!(rx.take_latest(&stats).unwrap().unwrap().seq, 2);

        // A straggler older than what was already shown is discarded.
        tx.send(frame(1)).unwrap();
        assert!(rx.take_latest(&stats).unwrap().is_none());

        tx.send(frame(3)).unwrap();
        assert_eq!(rx.take_latest(&stats).unwrap().unwrap().seq, 3);

        drop(tx);
        assert!(rx.take_latest(&stats).is_err());
    }
}
