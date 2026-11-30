//! Windows capability, monitor, GPU, codec and audio-source probing.

use std::collections::HashMap;

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, FreeLibrary, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory1,
};
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, EDataFlow, IAudioSessionControl2, IAudioSessionManager2,
    IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eConsole, eRender,
};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, MF_VERSION, MFMediaType_Video, MFSTARTUP_LITE, MFShutdown, MFStartup,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_REGISTER_TYPE_INFO, MFTEnumEx,
    MFVideoFormat_H264, MFVideoFormat_HEVC,
};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::core::{Interface, PWSTR, s, w};

use crate::gsr::{AudioInput, DisplayServer, GpuVendor, GsrInfo, GsrInfoExitStatus, GsrMonitor};

/// COM initialization that is balanced only when this call performed the
/// initialization. `RPC_E_CHANGED_MODE` means another component already chose
/// the apartment model; COM objects used here still work in that situation, so
/// it is deliberately not treated as fatal.
struct ComInit {
    must_uninitialize: bool,
}

impl ComInit {
    fn new() -> Option<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == RPC_E_CHANGED_MODE {
            return Some(Self {
                must_uninitialize: false,
            });
        }
        if hr.is_err() {
            return None;
        }
        Some(Self {
            // Every successful CoInitializeEx call (including S_FALSE, returned
            // when this thread was already initialized in the requested apartment)
            // must be balanced with CoUninitialize. RPC_E_CHANGED_MODE above is an
            // error and must not be balanced.
            must_uninitialize: hr.0 >= 0,
        })
    }
}

impl Drop for ComInit {
    fn drop(&mut self) {
        if self.must_uninitialize {
            unsafe { CoUninitialize() };
        }
    }
}

struct MfInit;

impl MfInit {
    fn new() -> Option<Self> {
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }
            .ok()
            .map(|_| Self)
    }
}

impl Drop for MfInit {
    fn drop(&mut self) {
        let _ = unsafe { MFShutdown() };
    }
}

/// A desktop output attached to a DXGI adapter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorDescriptor {
    pub name: String,
    pub adapter_index: u32,
    pub output_index: u32,
    pub width: u32,
    pub height: u32,
    pub left: i32,
    pub top: i32,
}

struct AdapterEntry {
    index: u32,
    adapter: IDXGIAdapter1,
    vendor_id: u32,
    software: bool,
}

fn enumerate_adapter_entries() -> Vec<AdapterEntry> {
    let mut entries = Vec::new();
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return entries;
        };

        for index in 0u32.. {
            let Ok(adapter) = factory.EnumAdapters1(index) else {
                break;
            };
            let Ok(desc) = adapter.GetDesc1() else {
                continue;
            };
            entries.push(AdapterEntry {
                index,
                adapter,
                vendor_id: desc.VendorId,
                software: (desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0,
            });
        }
    }
    entries
}

fn utf16_nts_to_string(chars: &[u16]) -> String {
    let end = chars.iter().position(|ch| *ch == 0).unwrap_or(chars.len());
    String::from_utf16_lossy(&chars[..end])
}

fn clean_monitor_name(device_name: &str) -> String {
    device_name
        .strip_prefix("\\\\.\\")
        .unwrap_or(device_name)
        .to_owned()
}

/// Enumerates attached desktop monitors through DXGI. Software adapters are
/// ignored whenever at least one hardware adapter is present.
pub fn enumerate_monitors() -> Vec<MonitorDescriptor> {
    let entries = enumerate_adapter_entries();
    let has_hardware = entries.iter().any(|entry| !entry.software);
    let mut monitors = Vec::new();

    for entry in &entries {
        if has_hardware && entry.software {
            continue;
        }

        for output_index in 0u32.. {
            let output = unsafe { entry.adapter.EnumOutputs(output_index) };
            let Ok(output) = output else {
                break;
            };
            let Ok(desc) = (unsafe { output.GetDesc() }) else {
                continue;
            };
            if !desc.AttachedToDesktop.as_bool() {
                continue;
            }

            let rect = desc.DesktopCoordinates;
            let device_name = utf16_nts_to_string(&desc.DeviceName);
            monitors.push(MonitorDescriptor {
                name: clean_monitor_name(&device_name),
                adapter_index: entry.index,
                output_index,
                width: (rect.right - rect.left).max(0) as u32,
                height: (rect.bottom - rect.top).max(0) as u32,
                left: rect.left,
                top: rect.top,
            });
        }
    }

    monitors
}

fn vendor_from_id(vendor_id: u32) -> GpuVendor {
    match vendor_id {
        0x10DE => GpuVendor::Nvidia,
        0x1002 => GpuVendor::Amd,
        0x8086 => GpuVendor::Intel,
        0x14E4 => GpuVendor::Broadcom,
        _ => GpuVendor::Unknown,
    }
}

fn gpu_vendor(monitors: &[MonitorDescriptor]) -> GpuVendor {
    let entries = enumerate_adapter_entries();
    if entries.is_empty() {
        return GpuVendor::Unknown;
    }

    let primary_adapter = monitors
        .iter()
        .find(|monitor| monitor.left == 0 && monitor.top == 0)
        .map(|monitor| monitor.adapter_index);
    if let Some(adapter_index) = primary_adapter
        && let Some(entry) = entries.iter().find(|entry| entry.index == adapter_index)
    {
        return vendor_from_id(entry.vendor_id);
    }

    entries
        .iter()
        .find(|entry| !entry.software)
        .or(entries.first())
        .map(|entry| vendor_from_id(entry.vendor_id))
        .unwrap_or(GpuVendor::Unknown)
}

/// Checks whether a Media Foundation encoder exists for an output subtype.
/// The activation objects and the containing array are COM/task-memory owned;
/// both are released before this function returns.
fn mft_encoder_exists(
    subtype: windows::core::GUID,
    flags: windows::Win32::Media::MediaFoundation::MFT_ENUM_FLAG,
) -> bool {
    let output_type = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    };
    let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;

    let result = unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            None,
            Some(&output_type),
            &mut activates,
            &mut count,
        )
    };

    if result.is_err() || activates.is_null() {
        return false;
    }

    unsafe {
        for index in 0..count as usize {
            // Moving the Option out drops the interface exactly once, balancing
            // the reference returned by MFTEnumEx.
            drop(std::ptr::read(activates.add(index)));
        }
        CoTaskMemFree(Some(activates.cast()));
    }
    count != 0
}

fn probe_video_codecs() -> crate::gsr::SupportedVideoCodecs {
    let mut codecs = crate::gsr::SupportedVideoCodecs::default();
    let hardware_flags =
        MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;
    let software_flags = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;

    if mft_encoder_exists(MFVideoFormat_H264, hardware_flags) {
        codecs.h264 = true;
    }
    if mft_encoder_exists(MFVideoFormat_H264, software_flags) {
        codecs.h264_software = true;
    }
    if mft_encoder_exists(MFVideoFormat_HEVC, hardware_flags) {
        codecs.hevc = true;
        codecs.hevc_10bit = true;
        codecs.hevc_hdr = false;
    }
    codecs
}

/// Native replacement for `gpu-screen-recorder --info`.
pub fn get_gpu_screen_recorder_info() -> (GsrInfo, GsrInfoExitStatus) {
    let _com = ComInit::new();
    let _mf = MfInit::new();

    let mut info = GsrInfo::default();
    info.system_info.display_server = DisplayServer::Windows;
    info.system_info.supports_app_audio = windows_build_number() >= 20348;
    info.system_info.is_steam_deck = false;
    info.supported_capture_options.portal = false;

    let monitors = enumerate_monitors();
    info.gpu_info.vendor = gpu_vendor(&monitors);
    info.supported_capture_options.monitors = monitors
        .iter()
        .map(|monitor| GsrMonitor {
            name: monitor.name.clone(),
            width: monitor.width as i32,
            height: monitor.height as i32,
        })
        .collect();
    info.supported_video_codecs = probe_video_codecs();

    (info, GsrInfoExitStatus::Ok)
}

fn friendly_device_name(device: &windows::Win32::Media::Audio::IMMDevice) -> Option<String> {
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ).ok()?;
        let mut value: PROPVARIANT = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
        let result = {
            let inner = &value.Anonymous.Anonymous;
            if inner.vt == VT_LPWSTR {
                let ptr = inner.Anonymous.pwszVal;
                if ptr.is_null() {
                    None
                } else {
                    ptr.to_string().ok()
                }
            } else {
                None
            }
        };
        let _ = PropVariantClear(&mut value);
        result
    }
}

fn collect_audio_endpoints(
    enumerator: &IMMDeviceEnumerator,
    flow: EDataFlow,
    prefix: &str,
    label: &str,
    output: &mut Vec<AudioInput>,
) {
    unsafe {
        let Ok(collection) = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) else {
            return;
        };
        let Ok(count) = collection.GetCount() else {
            return;
        };

        for index in 0..count {
            let Ok(device) = collection.Item(index) else {
                continue;
            };
            let Ok(id_ptr) = device.GetId() else {
                continue;
            };
            let id = id_ptr.to_string().unwrap_or_default();
            CoTaskMemFree(Some(id_ptr.as_ptr().cast()));
            if id.is_empty() {
                continue;
            }

            let friendly =
                friendly_device_name(&device).unwrap_or_else(|| "Unknown audio device".to_owned());
            output.push(AudioInput {
                name: format!("{prefix}:{id}"),
                description: format!("{label}: {friendly}"),
            });
        }
    }
}

/// Enumerates active Windows audio endpoints using the same logical names the
/// UI exposes on Linux (`Default output`, `Default input`, then concrete devices).
pub fn list_audio_devices() -> Vec<AudioInput> {
    let _com = ComInit::new();
    let mut result = vec![
        AudioInput {
            name: "Default output".into(),
            description: "Default output (System audio)".into(),
        },
        AudioInput {
            name: "Default input".into(),
            description: "Default input (Microphone)".into(),
        },
    ];

    unsafe {
        let Ok(enumerator) =
            CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return result;
        };
        collect_audio_endpoints(&enumerator, eRender, "output", "Output", &mut result);
        collect_audio_endpoints(&enumerator, eCapture, "input", "Input", &mut result);
    }

    result
}

fn process_image_file_name(pid: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = [0u16; 32_768];
        let mut length = buffer.len() as u32;
        let result = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR::from_raw(buffer.as_mut_ptr()),
            &mut length,
        );
        let _ = CloseHandle(handle);
        result.ok()?;

        let path = String::from_utf16_lossy(&buffer[..length as usize]);
        path.rsplit(['\\', '/']).next().map(str::to_owned)
    }
}

/// Returns executable names of processes with active audio sessions on the
/// default render endpoint, deduplicated case-insensitively and sorted.
pub fn list_application_audio() -> Vec<String> {
    let _com = ComInit::new();
    let mut applications: HashMap<String, String> = HashMap::new();

    unsafe {
        let Ok(enumerator) =
            CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return Vec::new();
        };
        let Ok(device) = enumerator.GetDefaultAudioEndpoint(eRender, eConsole) else {
            return Vec::new();
        };
        let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
            return Vec::new();
        };
        let Ok(sessions) = manager.GetSessionEnumerator() else {
            return Vec::new();
        };
        let Ok(count) = sessions.GetCount() else {
            return Vec::new();
        };

        let current_pid = GetCurrentProcessId();
        for index in 0..count {
            let Ok(control) = sessions.GetSession(index) else {
                continue;
            };
            let Ok(control2) = control.cast::<IAudioSessionControl2>() else {
                continue;
            };
            let Ok(pid) = control2.GetProcessId() else {
                continue;
            };
            if pid == 0 || pid == current_pid {
                continue;
            }
            let Some(name) = process_image_file_name(pid) else {
                continue;
            };
            if !name.is_empty() {
                applications.entry(name.to_lowercase()).or_insert(name);
            }
        }
    }

    let mut result: Vec<String> = applications.into_values().collect();
    result.sort_by_key(|name| name.to_lowercase());
    result
}

fn library_exists(name: &'static str) -> bool {
    // The names are fixed ASCII strings; converting once per call keeps this
    // independent of the exact windows-core macro/version surface.
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let Ok(module) = LoadLibraryW(windows::core::PCWSTR::from_raw(wide.as_ptr())) else {
            return false;
        };
        let _ = FreeLibrary(module);
    }
    true
}

pub fn is_cuda_installed() -> bool {
    library_exists("nvcuda.dll")
}

pub fn is_nvenc_installed() -> bool {
    library_exists("nvEncodeAPI64.dll")
}

#[repr(C)]
struct RtlOsVersionInfoExW {
    os_version_info_size: u32,
    major_version: u32,
    minor_version: u32,
    build_number: u32,
    platform_id: u32,
    csd_version: [u16; 128],
    service_pack_major: u16,
    service_pack_minor: u16,
    suite_mask: u16,
    product_type: u8,
    reserved: u8,
}

/// Returns the real Windows build number. `GetVersionExW` is manifest-lied on
/// modern Windows, so this goes through `RtlGetVersion` in the already-loaded
/// `ntdll.dll` instead.
pub fn windows_build_number() -> u32 {
    unsafe {
        let Ok(module) = GetModuleHandleW(w!("ntdll.dll")) else {
            return 0;
        };
        let Some(proc_address) = GetProcAddress(module, s!("RtlGetVersion")) else {
            return 0;
        };
        type RtlGetVersionFn = unsafe extern "system" fn(*mut RtlOsVersionInfoExW) -> i32;
        let rtl_get_version: RtlGetVersionFn = std::mem::transmute(proc_address);

        let mut version = RtlOsVersionInfoExW {
            os_version_info_size: std::mem::size_of::<RtlOsVersionInfoExW>() as u32,
            major_version: 0,
            minor_version: 0,
            build_number: 0,
            platform_id: 0,
            csd_version: [0; 128],
            service_pack_major: 0,
            service_pack_minor: 0,
            suite_mask: 0,
            product_type: 0,
            reserved: 0,
        };
        if rtl_get_version(&mut version) == 0 {
            version.build_number
        } else {
            0
        }
    }
}
