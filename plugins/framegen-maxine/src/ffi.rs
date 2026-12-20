//! Minimal runtime-loaded bindings to the Maxine Video Effects SDK
//! (`nvVideoEffects.h`, `nvCVImage.h`, `nvCVStatus.h`, SDK 1.3.x), covering
//! only what VFG needs.

use std::ffi::{c_char, c_void, CStr};
use std::path::Path;

use libloading::os::windows::{Library, LOAD_WITH_ALTERED_SEARCH_PATH};

use shadowcast_core::framegen::FrameGenError;

pub type Status = i32;
pub type Handle = *mut c_void;
pub type CuStream = *mut c_void;

pub const NVCV_SUCCESS: Status = 0;

// NvCVImage_PixelFormat / ComponentType / layout / memory space.
pub const NVCV_RGBA: i32 = 6;
pub const NVCV_U8: i32 = 1;
pub const NVCV_CHUNKY: u32 = 0;
pub const NVCV_CPU: u32 = 0;
pub const NVCV_GPU: u32 = 1;

// Parameter and effect selectors (NUL-terminated for direct FFI use).
pub const FX_VIDEO_FRAME_GENERATION: &CStr = c"VideoFrameGeneration";
pub const INPUT_IMAGE_0: &CStr = c"SrcImage0";
pub const INPUT_IMAGE_1: &CStr = c"SrcImage1";
pub const OUTPUT_IMAGE_0: &CStr = c"DstImage0";
pub const MODEL_DIRECTORY: &CStr = c"ModelDir";
pub const CUDA_STREAM: &CStr = c"CudaStream";
pub const INPUT_WIDTH: &CStr = c"InputWidth";
pub const INPUT_HEIGHT: &CStr = c"InputHeight";
pub const VFG_MODE: &CStr = c"Mode";
pub const VFG_FRAME_MULTIPLIER: &CStr = c"FrameMultiplier";
pub const VFG_FRAME_INDEX: &CStr = c"FrameIndex";

/// Mirrors `struct NvCVImage` (C layout; the C++ members are methods only).
#[repr(C)]
pub struct NvCVImage {
    pub width: u32,
    pub height: u32,
    pub pitch: i32,
    pub pixel_format: i32,
    pub component_type: i32,
    pub pixel_bytes: u8,
    pub component_bytes: u8,
    pub num_components: u8,
    pub planar: u8,
    pub gpu_mem: u8,
    pub colorspace: u8,
    pub reserved: [u8; 2],
    pub pixels: *mut c_void,
    pub delete_ptr: *mut c_void,
    pub delete_proc: Option<unsafe extern "C" fn(*mut c_void)>,
    pub buffer_bytes: u64,
}

impl NvCVImage {
    /// All-zero image, equivalent to the C++ default constructor.
    pub fn empty() -> Box<Self> {
        Box::new(Self {
            width: 0,
            height: 0,
            pitch: 0,
            pixel_format: 0,
            component_type: 0,
            pixel_bytes: 0,
            component_bytes: 0,
            num_components: 0,
            planar: 0,
            gpu_mem: 0,
            colorspace: 0,
            reserved: [0; 2],
            pixels: std::ptr::null_mut(),
            delete_ptr: std::ptr::null_mut(),
            delete_proc: None,
            buffer_bytes: 0,
        })
    }
}

/// Function table resolved from `NVVideoEffects.dll` and `NVCVImage.dll`.
/// The libraries are kept loaded for as long as this struct lives.
pub struct Api {
    pub create_effect: unsafe extern "C" fn(*const c_char, *mut Handle) -> Status,
    pub destroy_effect: unsafe extern "C" fn(Handle),
    pub set_u32: unsafe extern "C" fn(Handle, *const c_char, u32) -> Status,
    pub set_string: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> Status,
    pub set_cuda_stream: unsafe extern "C" fn(Handle, *const c_char, CuStream) -> Status,
    pub set_image: unsafe extern "C" fn(Handle, *const c_char, *mut NvCVImage) -> Status,
    pub load: unsafe extern "C" fn(Handle) -> Status,
    pub run: unsafe extern "C" fn(Handle, i32) -> Status,
    pub stream_create: unsafe extern "C" fn(*mut CuStream) -> Status,
    pub stream_destroy: unsafe extern "C" fn(CuStream) -> Status,
    pub stream_synchronize: unsafe extern "C" fn(CuStream) -> Status,
    pub image_alloc:
        unsafe extern "C" fn(*mut NvCVImage, u32, u32, i32, i32, u32, u32, u32) -> Status,
    pub image_init: unsafe extern "C" fn(
        *mut NvCVImage,
        u32,
        u32,
        i32,
        *mut c_void,
        i32,
        i32,
        u32,
        u32,
    ) -> Status,
    pub image_dealloc: unsafe extern "C" fn(*mut NvCVImage),
    pub image_transfer: unsafe extern "C" fn(
        *const NvCVImage,
        *mut NvCVImage,
        f32,
        CuStream,
        *mut NvCVImage,
    ) -> Status,
    pub error_string: unsafe extern "C" fn(Status) -> *const c_char,
    _cv_image: Library,
    _video_effects: Library,
}

impl Api {
    /// Loads both SDK DLLs by full path. `LOAD_WITH_ALTERED_SEARCH_PATH`
    /// makes Windows resolve their dependencies (CUDA, TensorRT) from the
    /// SDK's own folder instead of the app's.
    pub fn load(sdk_dir: &Path) -> Result<Self, FrameGenError> {
        let open = |name: &str| {
            let path = sdk_dir.join(name);
            // SAFETY: loading a vendor DLL runs its initialisers; this is the
            // documented way to use the SDK.
            unsafe { Library::load_with_flags(&path, LOAD_WITH_ALTERED_SEARCH_PATH) }
                .map_err(|e| format!("could not load {}: {}", path.display(), e))
        };
        let cv_image = open("NVCVImage.dll")?;
        let video_effects = open("NVVideoEffects.dll")?;

        macro_rules! sym {
            ($lib:expr, $name:literal) => {
                // SAFETY: the field types above match the C prototypes in the
                // SDK headers; the libraries outlive the pointers (stored in
                // the same struct).
                *unsafe { $lib.get(concat!($name, "\0").as_bytes()) }
                    .map_err(|e| format!("{} missing from SDK: {}", $name, e))?
            };
        }

        Ok(Self {
            create_effect: sym!(video_effects, "NvVFX_CreateEffect"),
            destroy_effect: sym!(video_effects, "NvVFX_DestroyEffect"),
            set_u32: sym!(video_effects, "NvVFX_SetU32"),
            set_string: sym!(video_effects, "NvVFX_SetString"),
            set_cuda_stream: sym!(video_effects, "NvVFX_SetCudaStream"),
            set_image: sym!(video_effects, "NvVFX_SetImage"),
            load: sym!(video_effects, "NvVFX_Load"),
            run: sym!(video_effects, "NvVFX_Run"),
            stream_create: sym!(video_effects, "NvVFX_CudaStreamCreate"),
            stream_destroy: sym!(video_effects, "NvVFX_CudaStreamDestroy"),
            stream_synchronize: sym!(video_effects, "NvVFX_CudaStreamSynchronize"),
            image_alloc: sym!(cv_image, "NvCVImage_Alloc"),
            image_init: sym!(cv_image, "NvCVImage_Init"),
            image_dealloc: sym!(cv_image, "NvCVImage_Dealloc"),
            image_transfer: sym!(cv_image, "NvCVImage_Transfer"),
            error_string: sym!(cv_image, "NvCV_GetErrorStringFromCode"),
            _cv_image: cv_image,
            _video_effects: video_effects,
        })
    }

    /// Turns a status code into `Ok(())` or an error naming the failed call.
    pub fn check(&self, status: Status, what: &str) -> Result<(), FrameGenError> {
        if status == NVCV_SUCCESS {
            return Ok(());
        }
        // SAFETY: returns a static string (or null) for any code.
        let msg = unsafe {
            let p = (self.error_string)(status);
            if p.is_null() {
                "unknown error".to_string()
            } else {
                CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        };
        Err(format!("{} failed: {} ({})", what, msg, status).into())
    }
}
