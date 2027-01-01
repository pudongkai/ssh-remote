//! Media Foundation functions, loaded from `mfplat.dll` at run time: Windows
//! editions without the media features lack the DLL, and a static import would
//! keep the whole program from starting there.

use std::ffi::c_void;
use std::mem::transmute;
use std::sync::OnceLock;

use anyhow::{anyhow, Context, Result};
use windows::core::{s, w, Interface, BOOL, GUID, HRESULT, PCSTR};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFAttributes, IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaType, IMFSample, IMFTrackedSample,
    MFSTARTUP_LITE, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG, MFT_REGISTER_TYPE_INFO, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

type CreateObject = unsafe extern "system" fn(*mut *mut c_void) -> HRESULT;
type EnumTransforms = unsafe extern "system" fn(
    GUID,
    u32,
    *const MFT_REGISTER_TYPE_INFO,
    *const MFT_REGISTER_TYPE_INFO,
    *mut c_void,
    *mut *mut Option<IMFActivate>,
    *mut u32,
) -> HRESULT;

/// Entry points of `mfplat.dll`.
struct Functions {
    startup: unsafe extern "system" fn(u32, u32) -> HRESULT,
    shutdown: unsafe extern "system" fn() -> HRESULT,
    enum_transforms: EnumTransforms,
    create_attributes: unsafe extern "system" fn(*mut *mut c_void, u32) -> HRESULT,
    create_media_type: CreateObject,
    create_sample: CreateObject,
    create_tracked_sample: CreateObject,
    create_memory_buffer: unsafe extern "system" fn(u32, *mut *mut c_void) -> HRESULT,
    create_device_manager: unsafe extern "system" fn(*mut u32, *mut *mut c_void) -> HRESULT,
    create_surface_buffer: unsafe extern "system" fn(*const GUID, *mut c_void, u32, BOOL, *mut *mut c_void) -> HRESULT,
}

type Proc = unsafe extern "system" fn() -> isize;

impl Functions {
    #[allow(clippy::missing_transmute_annotations, reason = "the fields give the target types")]
    fn load() -> Result<Self> {
        // SAFETY: a system DLL, never unloaded.
        let dll = unsafe { LoadLibraryExW(w!("mfplat.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.context("load mfplat.dll")?;
        // SAFETY: every field has the documented signature of the function named.
        unsafe {
            Ok(Functions {
                startup: transmute::<Proc, _>(proc(dll, s!("MFStartup"))?),
                shutdown: transmute::<Proc, _>(proc(dll, s!("MFShutdown"))?),
                enum_transforms: transmute::<Proc, _>(proc(dll, s!("MFTEnum2"))?),
                create_attributes: transmute::<Proc, _>(proc(dll, s!("MFCreateAttributes"))?),
                create_media_type: transmute::<Proc, _>(proc(dll, s!("MFCreateMediaType"))?),
                create_sample: transmute::<Proc, _>(proc(dll, s!("MFCreateSample"))?),
                create_tracked_sample: transmute::<Proc, _>(proc(dll, s!("MFCreateTrackedSample"))?),
                create_memory_buffer: transmute::<Proc, _>(proc(dll, s!("MFCreateMemoryBuffer"))?),
                create_device_manager: transmute::<Proc, _>(proc(dll, s!("MFCreateDXGIDeviceManager"))?),
                create_surface_buffer: transmute::<Proc, _>(proc(dll, s!("MFCreateDXGISurfaceBuffer"))?),
            })
        }
    }
}

fn proc(dll: HMODULE, name: PCSTR) -> Result<Proc> {
    // SAFETY: valid module and null-terminated name.
    unsafe { GetProcAddress(dll, name) }.with_context(|| {
        // SAFETY: `name` is a literal.
        format!("mfplat.dll has no {}", unsafe { name.display() })
    })
}

fn functions() -> Result<&'static Functions> {
    static FUNCTIONS: OnceLock<Result<Functions, String>> = OnceLock::new();
    FUNCTIONS.get_or_init(|| Functions::load().map_err(|e| format!("{e:#}"))).as_ref().map_err(|e| anyhow!("{e}"))
}

/// Takes over the object `create` stores.
fn object<T: Interface>(create: impl FnOnce(*mut *mut c_void) -> HRESULT) -> Result<T> {
    let mut raw = std::ptr::null_mut();
    create(&mut raw).ok()?;
    anyhow::ensure!(!raw.is_null(), "no object returned");
    // SAFETY: on success `raw` is a `T` whose reference is now ours.
    Ok(unsafe { T::from_raw(raw) })
}

/// COM on the current thread.
struct Com;

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: matches the successful `CoInitializeEx`.
        unsafe { CoUninitialize() };
    }
}

/// Media Foundation, started on the current thread. Objects made with it have
/// to be released before it is dropped, on the same thread.
pub struct MediaFoundation {
    functions: &'static Functions,
    /// Released after `drop` has shut Media Foundation down.
    _com: Option<Com>,
}

impl MediaFoundation {
    pub fn start() -> Result<Self> {
        let functions = functions()?;
        // SAFETY: plain call, undone by `Com`. It fails harmlessly when the
        // thread already uses another threading model.
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok().then_some(Com);
        // SAFETY: documented arguments; undone in `drop`.
        unsafe { (functions.startup)(MF_VERSION, MFSTARTUP_LITE) }.ok().context("MFStartup")?;
        Ok(MediaFoundation { functions, _com: com })
    }

    pub fn attributes(&self, size: u32) -> Result<IMFAttributes> {
        // SAFETY: valid out-pointer.
        object(|out| unsafe { (self.functions.create_attributes)(out, size) }).context("MFCreateAttributes")
    }

    pub fn media_type(&self) -> Result<IMFMediaType> {
        // SAFETY: valid out-pointer.
        object(|out| unsafe { (self.functions.create_media_type)(out) }).context("MFCreateMediaType")
    }

    pub fn tracked_sample(&self) -> Result<IMFTrackedSample> {
        // SAFETY: valid out-pointer.
        object(|out| unsafe { (self.functions.create_tracked_sample)(out) }).context("MFCreateTrackedSample")
    }

    /// A sample with an empty memory buffer of `size` bytes.
    pub fn memory_sample(&self, size: u32) -> Result<IMFSample> {
        // SAFETY: valid out-pointer.
        let sample: IMFSample = object(|out| unsafe { (self.functions.create_sample)(out) }).context("MFCreateSample")?;
        let buffer: IMFMediaBuffer =
            // SAFETY: valid out-pointer.
            object(|out| unsafe { (self.functions.create_memory_buffer)(size, out) }).context("MFCreateMemoryBuffer")?;
        // SAFETY: valid objects.
        unsafe { sample.AddBuffer(&buffer) }?;
        Ok(sample)
    }

    /// A device manager and its reset token.
    pub fn device_manager(&self) -> Result<(IMFDXGIDeviceManager, u32)> {
        let mut token = 0;
        // SAFETY: valid out-pointers.
        let manager = object(|out| unsafe { (self.functions.create_device_manager)(&mut token, out) })
            .context("MFCreateDXGIDeviceManager")?;
        Ok((manager, token))
    }

    pub fn surface_buffer(&self, texture: &ID3D11Texture2D) -> Result<IMFMediaBuffer> {
        let raw = texture.as_raw();
        // SAFETY: the texture outlives the call, which takes its own reference.
        object(|out| unsafe { (self.functions.create_surface_buffer)(&ID3D11Texture2D::IID, raw, 0, false.into(), out) })
            .context("MFCreateDXGISurfaceBuffer")
    }

    /// Video encoders matching the arguments, best first.
    pub fn video_encoders(
        &self,
        flags: MFT_ENUM_FLAG,
        input: &MFT_REGISTER_TYPE_INFO,
        output: &MFT_REGISTER_TYPE_INFO,
        attributes: &IMFAttributes,
    ) -> Result<Vec<IMFActivate>> {
        let (mut list, mut count) = (std::ptr::null_mut(), 0);
        let (category, flags) = (MFT_CATEGORY_VIDEO_ENCODER, flags.0 as u32);
        // SAFETY: every pointer is valid for the duration of the call.
        unsafe { (self.functions.enum_transforms)(category, flags, input, output, attributes.as_raw(), &mut list, &mut count) }
            .ok()
            .context("MFTEnum2")?;
        if list.is_null() {
            return Ok(Vec::new());
        }
        // SAFETY: `list` holds `count` references, taken over here, in memory
        // the caller has to free.
        unsafe {
            let found = (0..count as usize).filter_map(|i| list.add(i).read()).collect();
            CoTaskMemFree(Some(list as *const c_void));
            Ok(found)
        }
    }
}

impl Drop for MediaFoundation {
    fn drop(&mut self) {
        // SAFETY: matches the successful `MFStartup`.
        if let Err(e) = unsafe { (self.functions.shutdown)() }.ok() {
            tracing::debug!(error = %e, "MFShutdown failed");
        }
    }
}
