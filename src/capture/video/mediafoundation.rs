use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Instant;

use anyhow::{Context, Result};
use windows::core::GUID;
use windows::Win32::Foundation::FALSE;
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFAttributes, IMFMediaSource, IMFMediaType, IMFSourceReader, MFCreateAttributes,
    MFCreateSourceReaderFromMediaSource, MFEnumDeviceSources, MFMediaType_Video, MFShutdown,
    MFStartup, MFSTARTUP_NOSOCKET, MF_API_VERSION, MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_READWRITE_DISABLE_CONVERTERS, MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::capture::decode::{
    decoded_channel, DecodePool, DecodedFrame, LatestFrameReceiver, TapSlot,
};
use crate::capture::format::{CaptureFormat, Frame, FramePixelFormat, PixelFormat};
use crate::capture::video::FrameTap;
use crate::stats::FrameStats;
use crossbeam_channel::Sender;

use super::VideoSource;

/// MFVideoFormat_MJPG GUID
const MF_VIDEO_FORMAT_MJPG: GUID = GUID::from_u128(0x47504a4d_0000_0010_8000_00aa00389b71);
/// MFVideoFormat_YUY2 GUID
const MF_VIDEO_FORMAT_YUY2: GUID = GUID::from_u128(0x32595559_0000_0010_8000_00aa00389b71);

/// Media Foundation capture backend for Windows.
///
/// `ReadSample` (blocking) runs on a dedicated capture thread, which hands each
/// raw sample to a pool of decoder threads (see `capture::decode`), so the
/// render loop never waits on the device or on CPU decode and several frames
/// decode at once — required for 4K60 and 1440p120. The render thread takes
/// the newest decoded RGBA frame (drain-to-latest).
pub struct MediaFoundationSource {
    reader: IMFSourceReader,
    current_format: Option<CaptureFormat>,
    stats: Arc<FrameStats>,
    worker: Option<WorkerHandle>,
    /// Optional per-frame tap, shared with the decoder threads.
    tap: TapSlot,
    // Must be dropped last: it calls MFShutdown. `Drop for MediaFoundationSource`
    // joins the worker before any field is dropped.
    _com_initialized: ComGuard,
}

struct WorkerHandle {
    thread: Option<JoinHandle<()>>,
    stop_flag: Arc<AtomicBool>,
    frames: LatestFrameReceiver,
}

/// Lets the source reader move to the worker thread.
///
/// SAFETY: Media Foundation source readers are free-threaded (they aggregate
/// the free-threaded marshaler), so the interface pointer may be used from any
/// thread that has COM initialized. The render thread never touches the reader
/// while the worker owns the stream: `set_format` refuses while running, and
/// `stop` only calls `Flush`, which is documented as callable concurrently.
struct SendReader(IMFSourceReader);
unsafe impl Send for SendReader {}

impl MediaFoundationSource {
    fn shutdown_worker(&mut self) {
        if let Some(mut worker) = self.worker.take() {
            worker.stop_flag.store(true, Ordering::SeqCst);
            // Unblock a pending ReadSample so the worker can see the stop flag.
            unsafe {
                self.reader
                    .Flush(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32)
                    .ok();
            }
            if let Some(t) = worker.thread.take() {
                let _ = t.join();
            }
        }
    }
}

impl Drop for MediaFoundationSource {
    fn drop(&mut self) {
        self.shutdown_worker();
    }
}

fn worker_loop(
    reader: SendReader,
    format: CaptureFormat,
    sender: Sender<DecodedFrame>,
    stop_flag: Arc<AtomicBool>,
    stats: Arc<FrameStats>,
    tap: TapSlot,
) {
    // Media Foundation calls need COM on this thread. MTA is correct for a
    // worker; S_OK/S_FALSE mean we own an init and must balance it.
    let owns_com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).0 } >= 0;

    match DecodePool::new(&format, sender, stats, tap) {
        Ok(mut pool) => read_loop(&reader.0, &mut pool, &stop_flag),
        Err(e) => log::error!("mediafoundation worker: {:#}", e),
    }
    // The pool is dropped above, joining its decoder threads; the render side
    // then sees the frame channel disconnect if capture ended on an error.

    // Release the reader reference before tearing down COM on this thread.
    drop(reader);
    if owns_com {
        unsafe { CoUninitialize() };
    }
}

fn read_loop(reader: &IMFSourceReader, pool: &mut DecodePool, stop_flag: &AtomicBool) {
    while !stop_flag.load(Ordering::Relaxed) {
        match read_one_sample(reader) {
            Ok(Some(bytes)) => pool.submit(bytes, Instant::now()),
            Ok(None) => continue, // stream tick / gap, no sample
            Err(e) => {
                if !stop_flag.load(Ordering::Relaxed) {
                    log::error!("mediafoundation worker: capture error: {:#}", e);
                }
                break;
            }
        }
    }
}

/// Blocks for the next sample and copies its bytes out. `Ok(None)` means the
/// reader returned without a sample (e.g. a stream tick or after a flush).
fn read_one_sample(reader: &IMFSourceReader) -> Result<Option<Vec<u8>>> {
    unsafe {
        let mut flags: u32 = 0;
        let mut sample = None;
        reader.ReadSample(
            MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
            0,
            None,
            Some(&mut flags),
            None,
            Some(&mut sample),
        )?;

        if flags & (MF_SOURCE_READERF_ERROR.0 as u32) != 0 {
            anyhow::bail!("source reader reported a stream error");
        }
        if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
            anyhow::bail!("source reader reached end of stream");
        }

        let Some(sample) = sample else {
            return Ok(None);
        };
        let buffer = sample.ConvertToContiguousBuffer()?;

        let mut buf_ptr: *mut u8 = std::ptr::null_mut();
        let mut cur_len: u32 = 0;
        buffer.Lock(&mut buf_ptr, None, Some(&mut cur_len))?;
        let bytes = std::slice::from_raw_parts(buf_ptr, cur_len as usize).to_vec();
        buffer.Unlock()?;

        Ok(Some(bytes))
    }
}

/// RAII guard for COM initialization/shutdown.
struct ComGuard {
    /// Whether we successfully called CoInitializeEx (and thus own the uninit).
    owns_com: bool,
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe {
            MFShutdown().ok();
            if self.owns_com {
                CoUninitialize();
            }
        }
    }
}

/// RPC_E_CHANGED_MODE — COM already initialized with a different threading model.
const RPC_E_CHANGED_MODE: i32 = 0x80010106u32 as i32;

fn init_com() -> Result<ComGuard> {
    let owns_com;
    unsafe {
        // CoInitializeEx returns S_OK on first init, S_FALSE if already initialized
        // with the same mode, or RPC_E_CHANGED_MODE if already initialized with a
        // different threading model (e.g. winit/wgpu use STA on the main thread).
        // All three cases are fine — we just need COM available on this thread.
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        match hr.0 {
            0 | 1 => owns_com = true, // S_OK or S_FALSE — we initialized it
            RPC_E_CHANGED_MODE => {
                // COM already initialized as STA by another library.
                // Don't uninitialize on drop since we don't own it.
                owns_com = false;
            }
            _ => {
                hr.ok().context("Failed to initialize COM")?;
                owns_com = false; // unreachable, but satisfies the compiler
            }
        }
        MFStartup(MF_API_VERSION, MFSTARTUP_NOSOCKET)
            .context("Failed to initialize Media Foundation")?;
    }
    Ok(ComGuard { owns_com })
}

impl MediaFoundationSource {
    /// Opens a video capture device by name or path.
    ///
    /// On Windows, `device_path` is matched as a substring against
    /// the friendly name of enumerated video capture devices.
    pub fn new(device_path: &str, stats: Arc<FrameStats>) -> Result<Self> {
        let com_guard = init_com()?;

        let source = find_device(device_path)?;

        let reader = unsafe {
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 1)?;
            let attrs = attrs.context("Failed to create attributes")?;

            // Disable automatic format conversion so we get native formats
            attrs.SetUINT32(&MF_READWRITE_DISABLE_CONVERTERS, FALSE.0 as u32)?;

            MFCreateSourceReaderFromMediaSource(&source, &attrs)?
        };

        Ok(Self {
            reader,
            current_format: None,
            stats,
            worker: None,
            tap: TapSlot::default(),
            _com_initialized: com_guard,
        })
    }
}

/// Enumerate video capture devices and find one matching the given name.
fn find_device(name: &str) -> Result<IMFMediaSource> {
    let search = name.to_lowercase();

    unsafe {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.context("Failed to create attributes for device enumeration")?;

        attrs.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )?;

        let mut devices_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count: u32 = 0;
        MFEnumDeviceSources(&attrs, &mut devices_ptr, &mut count)?;

        if count == 0 || devices_ptr.is_null() {
            anyhow::bail!("No video capture devices found");
        }

        // Wrap in a slice for safe iteration
        let devices = std::slice::from_raw_parts(devices_ptr, count as usize);

        let mut matched_device = None;

        for device_opt in devices {
            let Some(device) = device_opt else { continue };

            // Get the friendly name
            let mut name_pwstr = windows::core::PWSTR::null();
            let mut name_len: u32 = 0;
            if device
                .GetAllocatedString(
                    &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME,
                    &mut name_pwstr,
                    &mut name_len,
                )
                .is_ok()
            {
                let device_name = name_pwstr.to_string().unwrap_or_default();
                log::debug!("Found video device: '{}'", device_name);

                if device_name.to_lowercase().contains(&search) {
                    matched_device = Some(device.clone());
                    windows::Win32::System::Com::CoTaskMemFree(Some(
                        name_pwstr.as_ptr() as *const _
                    ));
                    break;
                }

                windows::Win32::System::Com::CoTaskMemFree(Some(name_pwstr.as_ptr() as *const _));
            }
        }

        // Free the device array
        windows::Win32::System::Com::CoTaskMemFree(Some(devices_ptr as *const _));

        let device =
            matched_device.context(format!("No video device found matching '{}'", name))?;

        // Activate the device to get the media source
        let source: IMFMediaSource = device.ActivateObject()?;
        Ok(source)
    }
}

/// Extract width and height from a packed MF_MT_FRAME_SIZE value.
fn unpack_frame_size(packed: u64) -> (u32, u32) {
    let width = (packed >> 32) as u32;
    let height = packed as u32;
    (width, height)
}

/// Extract fps from a packed MF_MT_FRAME_RATE value.
fn unpack_frame_rate(packed: u64) -> u32 {
    let numerator = (packed >> 32) as u32;
    let denominator = packed as u32;
    numerator.checked_div(denominator).unwrap_or(0)
}

/// Map a Media Foundation subtype GUID to our PixelFormat.
fn guid_to_pixel_format(guid: &GUID) -> Option<PixelFormat> {
    if *guid == MF_VIDEO_FORMAT_MJPG {
        Some(PixelFormat::Mjpeg)
    } else if *guid == MF_VIDEO_FORMAT_YUY2 {
        Some(PixelFormat::Yuyv)
    } else {
        None
    }
}

impl VideoSource for MediaFoundationSource {
    fn supported_formats(&self) -> Vec<CaptureFormat> {
        let mut formats = Vec::new();

        unsafe {
            let mut index: u32 = 0;
            loop {
                let media_type: Result<IMFMediaType, _> = self
                    .reader
                    .GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, index);

                let Ok(media_type) = media_type else { break };

                // Check this is a video type
                let Ok(major_type) = media_type.GetGUID(&MF_MT_MAJOR_TYPE) else {
                    index += 1;
                    continue;
                };
                if major_type != MFMediaType_Video {
                    index += 1;
                    continue;
                }

                // Get subtype (pixel format)
                let Ok(subtype) = media_type.GetGUID(&MF_MT_SUBTYPE) else {
                    index += 1;
                    continue;
                };
                let Some(pixel_format) = guid_to_pixel_format(&subtype) else {
                    index += 1;
                    continue;
                };

                // Get frame size
                let Ok(frame_size) = media_type.GetUINT64(&MF_MT_FRAME_SIZE) else {
                    index += 1;
                    continue;
                };
                let (width, height) = unpack_frame_size(frame_size);

                // Get frame rate
                let Ok(frame_rate) = media_type.GetUINT64(&MF_MT_FRAME_RATE) else {
                    index += 1;
                    continue;
                };
                let fps = unpack_frame_rate(frame_rate);

                if width > 0 && height > 0 && fps > 0 {
                    formats.push(CaptureFormat {
                        width,
                        height,
                        fps,
                        pixel_format,
                    });
                }

                index += 1;
            }
        }

        // Sort by resolution (highest first), then fps (highest first)
        formats.sort_by(|a, b| {
            let res_a = a.width * a.height;
            let res_b = b.width * b.height;
            res_b.cmp(&res_a).then(b.fps.cmp(&a.fps))
        });

        formats
    }

    fn set_format(&mut self, format: &CaptureFormat) -> Result<()> {
        if self.worker.is_some() {
            anyhow::bail!("Cannot set_format while capture is running; call stop() first");
        }

        unsafe {
            // Find the matching native media type
            let mut index: u32 = 0;
            loop {
                let media_type: Result<IMFMediaType, _> = self
                    .reader
                    .GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, index);

                let Ok(media_type) = media_type else {
                    anyhow::bail!(
                        "No matching format found for {}x{} @ {}fps",
                        format.width,
                        format.height,
                        format.fps
                    );
                };

                let Ok(subtype) = media_type.GetGUID(&MF_MT_SUBTYPE) else {
                    index += 1;
                    continue;
                };

                if guid_to_pixel_format(&subtype).as_ref() != Some(&format.pixel_format) {
                    index += 1;
                    continue;
                }

                let Ok(frame_size) = media_type.GetUINT64(&MF_MT_FRAME_SIZE) else {
                    index += 1;
                    continue;
                };
                let (width, height) = unpack_frame_size(frame_size);

                let Ok(frame_rate) = media_type.GetUINT64(&MF_MT_FRAME_RATE) else {
                    index += 1;
                    continue;
                };
                let fps = unpack_frame_rate(frame_rate);

                if width == format.width && height == format.height && fps == format.fps {
                    self.reader.SetCurrentMediaType(
                        MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                        None,
                        &media_type,
                    )?;
                    self.current_format = Some(format.clone());
                    return Ok(());
                }

                index += 1;
            }
        }
    }

    fn start(&mut self) -> Result<()> {
        if self.worker.is_some() {
            return Ok(());
        }

        let format = self
            .current_format
            .clone()
            .context("No format set; call set_format() before capturing")?;

        let (frame_tx, frames) = decoded_channel();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop_flag);
        let worker_stats = Arc::clone(&self.stats);
        let reader = SendReader(self.reader.clone());
        let tap = Arc::clone(&self.tap);

        let thread = std::thread::Builder::new()
            .name("mf-capture".into())
            .spawn(move || worker_loop(reader, format, frame_tx, worker_stop, worker_stats, tap))
            .context("Failed to spawn Media Foundation capture thread")?;

        self.worker = Some(WorkerHandle {
            thread: Some(thread),
            stop_flag,
            frames,
        });
        Ok(())
    }

    fn try_next_frame(&mut self) -> Result<Option<Frame>> {
        let Some(worker) = self.worker.as_mut() else {
            anyhow::bail!("Stream not started; call start() before capturing");
        };

        let latest = worker
            .frames
            .take_latest(&self.stats)
            .context("Media Foundation capture stopped")?;

        Ok(latest.map(|raw| Frame {
            width: raw.width,
            height: raw.height,
            data: raw.data,
            pixel_format: FramePixelFormat::Rgba8,
            timestamp: raw.timestamp,
        }))
    }

    fn stop(&mut self) -> Result<()> {
        self.shutdown_worker();
        Ok(())
    }

    fn set_frame_tap(&mut self, tap: Option<FrameTap>) -> bool {
        if let Ok(mut slot) = self.tap.lock() {
            *slot = tap;
        }
        true
    }
}
