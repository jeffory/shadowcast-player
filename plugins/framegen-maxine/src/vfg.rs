//! The VFG interpolator: owns an effect instance, a CUDA stream and three
//! GPU images (two inputs, one output).

use std::ffi::{c_void, CString};
use std::path::PathBuf;

use shadowcast_core::framegen::{FrameGenError, FrameInterpolator};

use crate::ffi::{self, Api, CuStream, Handle, NvCVImage};
use crate::MaxineSettings;

/// VFG accepts multipliers 2..=8; beyond 4x the source pair is too far apart
/// for a capture-card use case, so only offer the useful ones.
const MULTIPLIERS: [u32; 3] = [2, 3, 4];

pub struct MaxineVfg {
    api: Api,
    model_dir: CString,
    mode: u32,
    session: Option<Session>,
}

// SAFETY: the SDK handles and CUDA stream are plain pointers with no thread
// affinity in the SDK's API; the host uses the interpolator from one thread
// at a time (it is moved to the frame-generation thread before `configure`).
unsafe impl Send for MaxineVfg {}

struct Session {
    effect: Handle,
    stream: CuStream,
    width: u32,
    height: u32,
    multiplier: u32,
    /// Bound as SrcImage0 / SrcImage1 / DstImage0. Boxed so the addresses
    /// handed to the SDK stay valid.
    src0: Box<NvCVImage>,
    src1: Box<NvCVImage>,
    dst: Box<NvCVImage>,
    /// Staging buffer reused by `NvCVImage_Transfer` for CPU<->GPU copies.
    tmp: Box<NvCVImage>,
    /// Address of the CPU frame last uploaded into `src1`. If the next call's
    /// `prev` is that same buffer, src1 is copied GPU-side into src0 instead
    /// of uploading it again.
    last_next: Option<*const u8>,
}

impl MaxineVfg {
    pub fn load(settings: &MaxineSettings) -> Result<Self, FrameGenError> {
        let sdk_dir = settings.resolved_sdk_dir();
        let api = Api::load(&sdk_dir).map_err(|e| {
            format!(
                "NVIDIA Maxine SDK not usable from '{}': {}. Set framegen.maxine.sdk_dir \
                 to the folder containing NVVideoEffects.dll.",
                sdk_dir.display(),
                e
            )
        })?;
        let model_dir: PathBuf = settings
            .model_dir
            .clone()
            .unwrap_or_else(|| sdk_dir.join("models"));
        let model_dir = CString::new(model_dir.to_string_lossy().into_owned())
            .map_err(|_| "model_dir contains a NUL byte")?;
        Ok(Self {
            api,
            model_dir,
            mode: settings.mode as u32,
            session: None,
        })
    }

    fn open_session(
        &self,
        width: u32,
        height: u32,
        multiplier: u32,
    ) -> Result<Session, FrameGenError> {
        let api = &self.api;
        let mut effect: Handle = std::ptr::null_mut();
        // SAFETY (whole block): FFI calls with pointers to live, boxed data;
        // every handle created here is released by `Session::close` on error
        // via the partially built session's drop path below.
        unsafe {
            api.check(
                (api.create_effect)(ffi::FX_VIDEO_FRAME_GENERATION.as_ptr(), &mut effect),
                "NvVFX_CreateEffect(VideoFrameGeneration) — is the VFG feature installed?",
            )?;
            let mut session = Session {
                effect,
                stream: std::ptr::null_mut(),
                width,
                height,
                multiplier,
                src0: NvCVImage::empty(),
                src1: NvCVImage::empty(),
                dst: NvCVImage::empty(),
                tmp: NvCVImage::empty(),
                last_next: None,
            };
            // From here on, dropping `session` on `?` frees what was created.
            let result = (|| -> Result<(), FrameGenError> {
                // VFG 1.3 embeds its model in the feature DLL and rejects
                // ModelDir; keep setting it for builds that still use one.
                if let Err(e) = api.check(
                    (api.set_string)(
                        effect,
                        ffi::MODEL_DIRECTORY.as_ptr(),
                        self.model_dir.as_ptr(),
                    ),
                    "set ModelDir",
                ) {
                    log::debug!("maxine: {}", e);
                }
                api.check(
                    (api.stream_create)(&mut session.stream),
                    "NvVFX_CudaStreamCreate",
                )?;
                api.check(
                    (api.set_cuda_stream)(effect, ffi::CUDA_STREAM.as_ptr(), session.stream),
                    "set CudaStream",
                )?;
                // Not every SDK build requires the exact input size; the
                // allocations below are authoritative, so only log failures.
                for (sel, val) in [(ffi::INPUT_WIDTH, width), (ffi::INPUT_HEIGHT, height)] {
                    if let Err(e) =
                        api.check((api.set_u32)(effect, sel.as_ptr(), val), "set input size")
                    {
                        log::debug!("maxine: {}", e);
                    }
                }
                api.check(
                    (api.set_u32)(effect, ffi::VFG_MODE.as_ptr(), self.mode),
                    "set Mode",
                )?;

                for (img, what) in [
                    (&mut session.src0, "alloc SrcImage0"),
                    (&mut session.src1, "alloc SrcImage1"),
                    (&mut session.dst, "alloc DstImage0"),
                ] {
                    api.check(
                        (api.image_alloc)(
                            &mut **img,
                            width,
                            height,
                            ffi::NVCV_RGBA,
                            ffi::NVCV_U8,
                            ffi::NVCV_CHUNKY,
                            ffi::NVCV_GPU,
                            1,
                        ),
                        what,
                    )?;
                }
                api.check(
                    (api.set_image)(effect, ffi::INPUT_IMAGE_0.as_ptr(), &mut *session.src0),
                    "bind SrcImage0",
                )?;
                api.check(
                    (api.set_image)(effect, ffi::INPUT_IMAGE_1.as_ptr(), &mut *session.src1),
                    "bind SrcImage1",
                )?;
                api.check(
                    (api.set_image)(effect, ffi::OUTPUT_IMAGE_0.as_ptr(), &mut *session.dst),
                    "bind DstImage0",
                )?;

                // First load on a machine builds the TensorRT engine for this
                // GPU and caches it under the model folder; this can take a while.
                let started = std::time::Instant::now();
                api.check((api.load)(effect), "NvVFX_Load")?;
                log::info!(
                    "maxine: VFG loaded for {}x{} in {:.1}s",
                    width,
                    height,
                    started.elapsed().as_secs_f32()
                );

                // Multiplier mode: t = FrameIndex / FrameMultiplier.
                api.check(
                    (api.set_u32)(effect, ffi::VFG_FRAME_MULTIPLIER.as_ptr(), multiplier),
                    "set FrameMultiplier",
                )?;
                Ok(())
            })();
            match result {
                Ok(()) => Ok(session),
                Err(e) => {
                    session.close(api);
                    Err(e)
                }
            }
        }
    }

    /// Copies a tightly packed CPU RGBA frame into a bound GPU image.
    fn upload(api: &Api, s: &mut Session, src: &[u8], to_src1: bool) -> Result<(), FrameGenError> {
        let mut cpu = NvCVImage::empty();
        // SAFETY: `src` outlives the synchronous-on-stream transfer, which the
        // caller completes with a stream synchronize before returning.
        unsafe {
            api.check(
                (api.image_init)(
                    &mut *cpu,
                    s.width,
                    s.height,
                    (s.width * 4) as i32,
                    src.as_ptr() as *mut c_void,
                    ffi::NVCV_RGBA,
                    ffi::NVCV_U8,
                    ffi::NVCV_CHUNKY,
                    ffi::NVCV_CPU,
                ),
                "wrap CPU frame",
            )?;
            let dst: *mut NvCVImage = if to_src1 { &mut *s.src1 } else { &mut *s.src0 };
            api.check(
                (api.image_transfer)(&*cpu, dst, 1.0, s.stream, &mut *s.tmp),
                "upload frame",
            )
        }
    }

    fn download(api: &Api, s: &mut Session, out: &mut [u8]) -> Result<(), FrameGenError> {
        let mut cpu = NvCVImage::empty();
        // SAFETY: as in `upload`; `out` is exactly width*height*4 bytes.
        unsafe {
            api.check(
                (api.image_init)(
                    &mut *cpu,
                    s.width,
                    s.height,
                    (s.width * 4) as i32,
                    out.as_mut_ptr() as *mut c_void,
                    ffi::NVCV_RGBA,
                    ffi::NVCV_U8,
                    ffi::NVCV_CHUNKY,
                    ffi::NVCV_CPU,
                ),
                "wrap output frame",
            )?;
            api.check(
                (api.image_transfer)(&*s.dst, &mut *cpu, 1.0, s.stream, &mut *s.tmp),
                "download frame",
            )
        }
    }
}

impl Session {
    /// Releases GPU images, the CUDA stream and the effect.
    fn close(&mut self, api: &Api) {
        // SAFETY: each call tolerates an empty image / null handle check below.
        unsafe {
            for img in [&mut self.src0, &mut self.src1, &mut self.dst, &mut self.tmp] {
                if !img.pixels.is_null() || !img.delete_ptr.is_null() {
                    (api.image_dealloc)(&mut **img);
                }
            }
            if !self.stream.is_null() {
                (api.stream_destroy)(self.stream);
                self.stream = std::ptr::null_mut();
            }
            if !self.effect.is_null() {
                (api.destroy_effect)(self.effect);
                self.effect = std::ptr::null_mut();
            }
        }
    }
}

impl FrameInterpolator for MaxineVfg {
    fn name(&self) -> &str {
        "maxine"
    }

    fn supported_multipliers(&self) -> Vec<u32> {
        MULTIPLIERS.to_vec()
    }

    fn configure(&mut self, width: u32, height: u32, multiplier: u32) -> Result<(), FrameGenError> {
        if !MULTIPLIERS.contains(&multiplier) {
            return Err(format!("unsupported multiplier {}x", multiplier).into());
        }
        if let Some(s) = &self.session {
            if s.width == width && s.height == height && s.multiplier == multiplier {
                return Ok(());
            }
        }
        if let Some(mut old) = self.session.take() {
            old.close(&self.api);
        }
        self.session = Some(self.open_session(width, height, multiplier)?);
        Ok(())
    }

    fn interpolate(
        &mut self,
        prev: &[u8],
        next: &[u8],
        out: &mut [Vec<u8>],
    ) -> Result<(), FrameGenError> {
        let api = &self.api;
        let s = self.session.as_mut().ok_or("configure() was not called")?;
        let frame_bytes = (s.width * s.height * 4) as usize;
        if prev.len() != frame_bytes || next.len() != frame_bytes {
            return Err("frame size does not match configured size".into());
        }
        if out.len() != (s.multiplier - 1) as usize {
            return Err("wrong number of output buffers".into());
        }

        // src0 <- prev: reuse last call's `next` (already on the GPU) if possible.
        if s.last_next == Some(prev.as_ptr()) {
            // SAFETY: GPU->GPU copy between two live images of equal shape.
            unsafe {
                api.check(
                    (api.image_transfer)(&*s.src1, &mut *s.src0, 1.0, s.stream, &mut *s.tmp),
                    "reuse previous frame",
                )?;
            }
        } else {
            Self::upload(api, s, prev, false)?;
        }
        Self::upload(api, s, next, true)?;
        s.last_next = Some(next.as_ptr());

        for (i, buf) in out.iter_mut().enumerate() {
            // SAFETY: effect is loaded; images bound in open_session.
            unsafe {
                api.check(
                    (api.set_u32)(s.effect, ffi::VFG_FRAME_INDEX.as_ptr(), i as u32 + 1),
                    "set FrameIndex",
                )?;
                api.check((api.run)(s.effect, 1), "NvVFX_Run")?;
            }
            // Same stream, so this download is ordered after the run.
            Self::download(api, s, buf)?;
        }
        // SAFETY: waits for all queued work on our stream.
        unsafe { api.check((api.stream_synchronize)(s.stream), "synchronize")? };
        Ok(())
    }

    fn reset(&mut self) {
        if let Some(s) = &mut self.session {
            s.last_next = None;
        }
    }
}

impl Drop for MaxineVfg {
    fn drop(&mut self) {
        if let Some(mut s) = self.session.take() {
            s.close(&self.api);
        }
    }
}
