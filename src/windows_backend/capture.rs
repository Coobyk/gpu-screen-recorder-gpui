//! DXGI Desktop Duplication capture with GPU accelerated BGRA->NV12 conversion.
//!
//! The capturer is intentionally self-contained: the pipeline can ask for a
//! frame at encoder pace and this module hides desktop duplication timeouts,
//! access-loss recreation, scaling, color conversion and hardware cursor
//! compositing behind one frame-oriented API.

use std::mem::ManuallyDrop;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEX2D_VPIV,
    D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11Multithread, ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_MODE_ROTATION,
    DXGI_MODE_ROTATION_IDENTITY, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_ACCESS_LOST,
    DXGI_ERROR_INVALID_CALL, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    DXGI_OUTDUPL_POINTER_SHAPE_INFO, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME,
    IDXGIAdapter, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::core::Interface;

use crate::windows_backend::probe::{MonitorDescriptor, enumerate_monitors};
use crate::windows_backend::types::CapturedVideoFrame;

struct VideoPipeline {
    video_context: ID3D11VideoContext,
    _enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    input_texture: ID3D11Texture2D,
    input_view: ID3D11VideoProcessorInputView,
    output_texture: ID3D11Texture2D,
    output_view: ID3D11VideoProcessorOutputView,
}

struct CursorShape {
    info: DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    data: Vec<u8>,
}

#[derive(Clone, Copy)]
struct CursorPosition {
    x: i32,
    y: i32,
    visible: bool,
}

/// Stateful screen capturer for one monitor/output.
pub struct ScreenCapturer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    output: IDXGIOutput1,
    duplication: Option<IDXGIOutputDuplication>,
    capture_width: u32,
    capture_height: u32,
    output_width: u32,
    output_height: u32,
    full_range: bool,
    record_cursor: bool,
    video_pipeline: Option<VideoPipeline>,
    bgra_staging: ID3D11Texture2D,
    nv12_staging: ID3D11Texture2D,
    bgra_working: Vec<u8>,
    last_frame: Option<Vec<u8>>,
    cursor_shape: Option<CursorShape>,
    cursor_position: CursorPosition,
}

impl ScreenCapturer {
    /// Creates a capturer for `target` (`DISPLAY1`-style monitor name, or
    /// `screen`/empty for the first enumerated output). Unknown explicit names
    /// are errors rather than silently selecting a different monitor.
    pub fn new(
        target: &str,
        scale_size: Option<(u32, u32)>,
        full_range: bool,
        record_cursor: bool,
    ) -> Result<Self, String> {
        let monitors = enumerate_monitors();
        if monitors.is_empty() {
            return Err("no attached DXGI monitor was found".to_owned());
        }
        let monitor = resolve_monitor(target, &monitors)?;

        unsafe {
            let factory = CreateDXGIFactory1::<IDXGIFactory1>()
                .map_err(|err| format!("CreateDXGIFactory1 failed: {err}"))?;
            let adapter1 = factory
                .EnumAdapters1(monitor.adapter_index)
                .map_err(|err| {
                    format!(
                        "failed to open DXGI adapter {}: {err}",
                        monitor.adapter_index
                    )
                })?;
            let adapter_desc = adapter1
                .GetDesc1()
                .map_err(|err| format!("failed to read DXGI adapter description: {err}"))?;
            let hardware_exists = enumerate_hardware_adapter_exists(&factory);
            if hardware_exists && (adapter_desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0
            {
                return Err("selected monitor is on a software DXGI adapter".to_owned());
            }

            let output = adapter1.EnumOutputs(monitor.output_index).map_err(|err| {
                format!("failed to open DXGI output {}: {err}", monitor.output_index)
            })?;
            let output1 = output
                .cast::<IDXGIOutput1>()
                .map_err(|err| format!("IDXGIOutput1 is unavailable: {err}"))?;
            let output_desc = output1
                .GetDesc()
                .map_err(|err| format!("failed to read DXGI output description: {err}"))?;
            if !output_desc.AttachedToDesktop.as_bool() {
                return Err(format!("{} is not attached to the desktop", monitor.name));
            }
            ensure_unrotated_output(output_desc.Rotation, &monitor.name)?;

            let capture_width = (output_desc.DesktopCoordinates.right
                - output_desc.DesktopCoordinates.left)
                .max(0) as u32;
            let capture_height = (output_desc.DesktopCoordinates.bottom
                - output_desc.DesktopCoordinates.top)
                .max(0) as u32;
            if capture_width < 2 || capture_height < 2 {
                return Err(format!(
                    "invalid monitor size {capture_width}x{capture_height}"
                ));
            }
            let (output_width, output_height) =
                scaled_output_size(capture_width, capture_height, scale_size);

            let adapter: IDXGIAdapter = adapter1
                .cast()
                .map_err(|err| format!("failed to cast DXGI adapter: {err}"))?;
            let (device, context) = create_device(&adapter)?;
            if let Ok(multithread) = device.cast::<ID3D11Multithread>() {
                let _ = multithread.SetMultithreadProtected(true);
            }

            let duplication = output1
                .DuplicateOutput(&device)
                .map_err(|err| format!("DuplicateOutput failed for {}: {err}", monitor.name))?;
            // Desktop-duplication surfaces are always unrotated while
            // DesktopCoordinates are rotated. Correct rotation would require a
            // full frame rotation plus cursor-coordinate transform before scaling;
            // until that exists, fail initialization rather than copying a texture
            // with mismatched dimensions or recording a sideways/upside-down image.
            ensure_unrotated_output(duplication.GetDesc().Rotation, &monitor.name)?;

            let bgra_staging = create_texture(
                &device,
                capture_width,
                capture_height,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                D3D11_USAGE_STAGING,
                0,
                D3D11_CPU_ACCESS_READ.0 as u32,
            )?;
            let nv12_staging = create_texture(
                &device,
                output_width,
                output_height,
                DXGI_FORMAT_NV12,
                D3D11_USAGE_STAGING,
                0,
                D3D11_CPU_ACCESS_READ.0 as u32,
            )?;

            let video_pipeline = match create_video_pipeline(
                &device,
                &context,
                capture_width,
                capture_height,
                output_width,
                output_height,
                full_range,
            ) {
                Ok(pipeline) => Some(pipeline),
                Err(err) => {
                    eprintln!(
                        "warning: GPU color conversion unavailable, using CPU fallback: {err}"
                    );
                    None
                }
            };

            Ok(Self {
                device,
                context,
                output: output1,
                duplication: Some(duplication),
                capture_width,
                capture_height,
                output_width,
                output_height,
                full_range,
                record_cursor,
                video_pipeline,
                bgra_staging,
                nv12_staging,
                bgra_working: vec![0; capture_width as usize * capture_height as usize * 4],
                last_frame: None,
                cursor_shape: None,
                cursor_position: CursorPosition {
                    x: 0,
                    y: 0,
                    visible: false,
                },
            })
        }
    }

    /// NV12 output dimensions; always even and never smaller than 2x2.
    pub fn output_size(&self) -> (u32, u32) {
        (self.output_width, self.output_height)
    }

    /// Captures or reuses one frame. `pts_100ns` and `duration_100ns` are
    /// assigned by the caller so timeout/repeated frames remain monotonic in
    /// the encoder pipeline.
    pub fn capture_frame(
        &mut self,
        pts_100ns: i64,
        duration_100ns: i64,
        timeout_ms: u32,
    ) -> Result<CapturedVideoFrame, String> {
        if self.duplication.is_none() {
            self.recreate_duplication();
        }
        let Some(duplication) = self.duplication.clone() else {
            return Ok(self.reused_or_black_frame(pts_100ns, duration_100ns));
        };

        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        let acquire_result =
            unsafe { duplication.AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource) };

        if let Err(err) = acquire_result {
            if err.code() == DXGI_ERROR_WAIT_TIMEOUT {
                return Ok(self.reused_or_black_frame(pts_100ns, duration_100ns));
            }
            if err.code() == DXGI_ERROR_ACCESS_LOST || err.code() == DXGI_ERROR_INVALID_CALL {
                self.recreate_duplication();
                return Ok(self.reused_or_black_frame(pts_100ns, duration_100ns));
            }
            return Err(format!("AcquireNextFrame failed: {err}"));
        }

        // ReleaseFrame must be balanced even if metadata parsing or conversion
        // fails. This guard is the single owner of that responsibility.
        let _release_guard = ReleaseFrameGuard {
            duplication: &duplication,
        };

        self.update_cursor_state(&duplication, &frame_info);

        let Some(resource) = resource else {
            return Ok(self.reused_or_black_frame(pts_100ns, duration_100ns));
        };
        let texture = resource
            .cast::<ID3D11Texture2D>()
            .map_err(|err| format!("desktop resource is not a D3D11 texture: {err}"))?;

        let nv12 = self.produce_nv12(&texture)?;
        self.last_frame = Some(nv12.clone());
        Ok(CapturedVideoFrame {
            width: self.output_width,
            height: self.output_height,
            pts_100ns,
            duration_100ns,
            nv12,
        })
    }

    fn reused_or_black_frame(&self, pts_100ns: i64, duration_100ns: i64) -> CapturedVideoFrame {
        let nv12 = self
            .last_frame
            .clone()
            .unwrap_or_else(|| black_nv12(self.output_width, self.output_height, self.full_range));
        CapturedVideoFrame {
            width: self.output_width,
            height: self.output_height,
            pts_100ns,
            duration_100ns,
            nv12,
        }
    }

    fn recreate_duplication(&mut self) {
        self.duplication = None;
        let result = unsafe { self.output.DuplicateOutput(&self.device) };
        if let Ok(duplication) = result {
            self.duplication = Some(duplication);
            self.cursor_shape = None;
            self.cursor_position.visible = false;
        }
    }

    fn update_cursor_state(
        &mut self,
        duplication: &IDXGIOutputDuplication,
        frame_info: &DXGI_OUTDUPL_FRAME_INFO,
    ) {
        if frame_info.LastMouseUpdateTime != 0 {
            self.cursor_position = CursorPosition {
                x: frame_info.PointerPosition.Position.x,
                y: frame_info.PointerPosition.Position.y,
                visible: frame_info.PointerPosition.Visible.as_bool(),
            };
        }

        if !self.record_cursor || frame_info.PointerShapeBufferSize == 0 {
            return;
        }

        let size = frame_info.PointerShapeBufferSize as usize;
        if size == 0 || size > 1024 * 1024 {
            return;
        }
        let mut data = vec![0u8; size];
        let mut required = 0u32;
        let mut info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
        let result = unsafe {
            duplication.GetFramePointerShape(
                frame_info.PointerShapeBufferSize,
                data.as_mut_ptr().cast(),
                &mut required,
                &mut info,
            )
        };
        if result.is_ok()
            && required as usize <= data.len()
            && cursor_shape_has_safe_extent(&info, required as usize)
        {
            data.truncate(required as usize);
            self.cursor_shape = Some(CursorShape { info, data });
        }
    }

    fn cursor_needs_cpu_composite(&self) -> bool {
        self.record_cursor && self.cursor_position.visible && self.cursor_shape.is_some()
    }

    fn produce_nv12(&mut self, texture: &ID3D11Texture2D) -> Result<Vec<u8>, String> {
        if self.cursor_needs_cpu_composite() {
            return self.produce_nv12_cpu(texture, true);
        }

        if self.video_pipeline.is_some() {
            match self.produce_nv12_gpu(texture) {
                Ok(frame) => return Ok(frame),
                Err(err) => {
                    eprintln!("warning: GPU color conversion failed, using CPU fallback: {err}");
                    self.video_pipeline = None;
                }
            }
        }
        self.produce_nv12_cpu(texture, false)
    }

    fn produce_nv12_gpu(&mut self, texture: &ID3D11Texture2D) -> Result<Vec<u8>, String> {
        let Some(pipeline) = &self.video_pipeline else {
            return Err("video processor pipeline is unavailable".to_owned());
        };

        unsafe {
            self.context.CopyResource(&pipeline.input_texture, texture);

            // The input view lives in `pipeline` for the whole call. This bitcopy
            // is placed in ManuallyDrop (the ABI field type), so it is a borrowed
            // rather than owning reference and no COM reference is leaked.
            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(Some(std::mem::transmute_copy(
                    &pipeline.input_view,
                ))),
                ..Default::default()
            };

            pipeline
                .video_context
                .VideoProcessorBlt(
                    &pipeline.processor,
                    &pipeline.output_view,
                    0,
                    std::slice::from_ref(&stream),
                )
                .map_err(|err| format!("VideoProcessorBlt failed: {err}"))?;

            self.context
                .CopyResource(&self.nv12_staging, &pipeline.output_texture);
            copy_nv12_staging(
                &self.context,
                &self.nv12_staging,
                self.output_width,
                self.output_height,
            )
        }
    }

    fn produce_nv12_cpu(
        &mut self,
        texture: &ID3D11Texture2D,
        composite_cursor: bool,
    ) -> Result<Vec<u8>, String> {
        unsafe {
            self.context.CopyResource(&self.bgra_staging, texture);
        }
        copy_bgra_staging(
            &self.context,
            &self.bgra_staging,
            self.capture_width,
            self.capture_height,
            &mut self.bgra_working,
        )?;

        if composite_cursor
            && let (Some(shape), position) = (&self.cursor_shape, self.cursor_position)
        {
            composite_cursor_bgra(
                &mut self.bgra_working,
                self.capture_width,
                self.capture_height,
                shape,
                position,
            );
        }

        Ok(bgra_to_nv12(
            &self.bgra_working,
            self.capture_width,
            self.capture_height,
            self.output_width,
            self.output_height,
            self.full_range,
        ))
    }
}

struct ReleaseFrameGuard<'a> {
    duplication: &'a IDXGIOutputDuplication,
}

impl Drop for ReleaseFrameGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.duplication.ReleaseFrame();
        }
    }
}

fn resolve_monitor<'a>(
    target: &str,
    monitors: &'a [MonitorDescriptor],
) -> Result<&'a MonitorDescriptor, String> {
    let target = target.trim();
    if target.is_empty() || target.eq_ignore_ascii_case("screen") {
        return monitors
            .first()
            .ok_or_else(|| "no attached DXGI monitor was found".to_owned());
    }
    monitors
        .iter()
        .find(|monitor| monitor.name.eq_ignore_ascii_case(target))
        .ok_or_else(|| {
            let available = monitors
                .iter()
                .map(|monitor| monitor.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            format!("unknown monitor target '{target}' (available: {available})")
        })
}

fn ensure_unrotated_output(rotation: DXGI_MODE_ROTATION, monitor_name: &str) -> Result<(), String> {
    if rotation == DXGI_MODE_ROTATION_IDENTITY {
        return Ok(());
    }
    Err(format!(
        "rotated displays are not supported yet: {monitor_name} uses DXGI rotation {}",
        rotation.0
    ))
}

unsafe fn enumerate_hardware_adapter_exists(factory: &IDXGIFactory1) -> bool {
    unsafe {
        for index in 0u32.. {
            let Ok(adapter) = factory.EnumAdapters1(index) else {
                break;
            };
            if let Ok(desc) = adapter.GetDesc1()
                && (desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) == 0
            {
                return true;
            }
        }
    }
    false
}

unsafe fn create_device(
    adapter: &IDXGIAdapter,
) -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
    let feature_levels = [
        D3D_FEATURE_LEVEL_11_1,
        D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_10_0,
    ];
    let primary_flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
    let fallback_flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;

    unsafe {
        for flags in [primary_flags, fallback_flags] {
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            let result = D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                Default::default(),
                flags,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            );
            if result.is_ok()
                && let (Some(device), Some(context)) = (device, context)
            {
                return Ok((device, context));
            }
        }
    }
    Err("D3D11CreateDevice failed on the selected adapter".to_owned())
}

#[allow(clippy::too_many_arguments)]
fn create_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    usage: windows::Win32::Graphics::Direct3D11::D3D11_USAGE,
    bind_flags: u32,
    cpu_access_flags: u32,
) -> Result<ID3D11Texture2D, String> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: usage,
        BindFlags: bind_flags,
        CPUAccessFlags: cpu_access_flags,
        MiscFlags: 0,
    };
    let mut texture: Option<ID3D11Texture2D> = None;
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut texture))
            .map_err(|err| format!("CreateTexture2D {width}x{height} failed: {err}"))?;
    }
    texture.ok_or_else(|| "CreateTexture2D returned no texture".to_owned())
}

fn video_color_space(
    rgb_limited: bool,
    bt709: bool,
    nominal_range: u32,
) -> D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
    // Bit layout from d3d11.h: Usage:1, RGB_Range:1, YCbCr_Matrix:1,
    // YCbCr_xvYCC:1, Nominal_Range:2. Usage zero means playback.
    D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
        _bitfield: ((rgb_limited as u32) << 1)
            | ((bt709 as u32) << 2)
            | ((nominal_range & 0x3) << 4),
    }
}

fn create_video_pipeline(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    capture_width: u32,
    capture_height: u32,
    output_width: u32,
    output_height: u32,
    full_range: bool,
) -> Result<VideoPipeline, String> {
    unsafe {
        let video_device = device
            .cast::<ID3D11VideoDevice>()
            .map_err(|err| format!("ID3D11VideoDevice unavailable: {err}"))?;
        let video_context = context
            .cast::<ID3D11VideoContext>()
            .map_err(|err| format!("ID3D11VideoContext unavailable: {err}"))?;

        let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            InputWidth: capture_width,
            InputHeight: capture_height,
            OutputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            OutputWidth: output_width,
            OutputHeight: output_height,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        let enumerator = video_device
            .CreateVideoProcessorEnumerator(&content_desc)
            .map_err(|err| format!("CreateVideoProcessorEnumerator failed: {err}"))?;
        let processor = video_device
            .CreateVideoProcessor(&enumerator, 0)
            .map_err(|err| format!("CreateVideoProcessor failed: {err}"))?;

        let input_texture = create_texture(
            device,
            capture_width,
            capture_height,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            D3D11_USAGE_DEFAULT,
            D3D11_BIND_RENDER_TARGET.0 as u32,
            0,
        )?;
        let output_texture = create_texture(
            device,
            output_width,
            output_height,
            DXGI_FORMAT_NV12,
            D3D11_USAGE_DEFAULT,
            D3D11_BIND_RENDER_TARGET.0 as u32,
            0,
        )?;

        let input_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: 0,
                },
            },
            ..Default::default()
        };
        let mut input_view: Option<ID3D11VideoProcessorInputView> = None;
        video_device
            .CreateVideoProcessorInputView(
                &input_texture,
                &enumerator,
                &input_desc,
                Some(&mut input_view),
            )
            .map_err(|err| format!("CreateVideoProcessorInputView failed: {err}"))?;
        let input_view =
            input_view.ok_or_else(|| "video processor input view was not created".to_owned())?;

        let output_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let mut output_view: Option<ID3D11VideoProcessorOutputView> = None;
        video_device
            .CreateVideoProcessorOutputView(
                &output_texture,
                &enumerator,
                &output_desc,
                Some(&mut output_view),
            )
            .map_err(|err| format!("CreateVideoProcessorOutputView failed: {err}"))?;
        let output_view =
            output_view.ok_or_else(|| "video processor output view was not created".to_owned())?;

        let source_rect = RECT {
            left: 0,
            top: 0,
            right: capture_width as i32,
            bottom: capture_height as i32,
        };
        let dest_rect = RECT {
            left: 0,
            top: 0,
            right: output_width as i32,
            bottom: output_height as i32,
        };
        video_context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&dest_rect));
        video_context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&source_rect));
        video_context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dest_rect));
        video_context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);

        // Desktop duplication output is full-range RGB. Output NV12 is BT.709,
        // with nominal range selected by the recorder configuration.
        let input_color_space = video_color_space(false, true, 0);
        let output_color_space = video_color_space(false, true, if full_range { 2 } else { 1 });
        video_context.VideoProcessorSetStreamColorSpace(&processor, 0, &input_color_space);
        video_context.VideoProcessorSetOutputColorSpace(&processor, &output_color_space);

        Ok(VideoPipeline {
            video_context,
            _enumerator: enumerator,
            processor,
            input_texture,
            input_view,
            output_texture,
            output_view,
        })
    }
}

fn copy_nv12_staging(
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, String> {
    let width = width as usize;
    let height = height as usize;
    let mut output = vec![0u8; width * height * 3 / 2];

    unsafe {
        let mut mapped = Default::default();
        context
            .Map(texture, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .map_err(|err| format!("failed to map NV12 staging texture: {err}"))?;

        struct UnmapGuard<'a> {
            context: &'a ID3D11DeviceContext,
            texture: &'a ID3D11Texture2D,
        }
        impl Drop for UnmapGuard<'_> {
            fn drop(&mut self) {
                unsafe { self.context.Unmap(self.texture, 0) };
            }
        }
        let _unmap = UnmapGuard { context, texture };

        let pitch = mapped.RowPitch as usize;
        if mapped.pData.is_null() || pitch < width {
            return Err(format!("invalid NV12 staging row pitch {pitch}"));
        }
        let base = mapped.pData.cast::<u8>();
        for y in 0..height {
            let src = base.add(y * pitch);
            let dst = output.as_mut_ptr().add(y * width);
            std::ptr::copy_nonoverlapping(src, dst, width);
        }

        let uv_src_base = base.add(height * pitch);
        let uv_dst_base = output.as_mut_ptr().add(width * height);
        for y in 0..height / 2 {
            let src = uv_src_base.add(y * pitch);
            let dst = uv_dst_base.add(y * width);
            std::ptr::copy_nonoverlapping(src, dst, width);
        }
    }

    Ok(output)
}

fn copy_bgra_staging(
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    width: u32,
    height: u32,
    output: &mut [u8],
) -> Result<(), String> {
    let width = width as usize;
    let height = height as usize;
    let row_bytes = width * 4;
    if output.len() != row_bytes * height {
        return Err("BGRA working buffer has the wrong size".to_owned());
    }

    unsafe {
        let mut mapped = Default::default();
        context
            .Map(texture, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .map_err(|err| format!("failed to map BGRA staging texture: {err}"))?;

        struct UnmapGuard<'a> {
            context: &'a ID3D11DeviceContext,
            texture: &'a ID3D11Texture2D,
        }
        impl Drop for UnmapGuard<'_> {
            fn drop(&mut self) {
                unsafe { self.context.Unmap(self.texture, 0) };
            }
        }
        let _unmap = UnmapGuard { context, texture };

        let pitch = mapped.RowPitch as usize;
        if mapped.pData.is_null() || pitch < row_bytes {
            return Err(format!("invalid BGRA staging row pitch {pitch}"));
        }
        let base = mapped.pData.cast::<u8>();
        for y in 0..height {
            let src = base.add(y * pitch);
            let dst = output.as_mut_ptr().add(y * row_bytes);
            std::ptr::copy_nonoverlapping(src, dst, row_bytes);
        }
    }
    Ok(())
}

fn even_at_least_two(value: u32) -> u32 {
    (value & !1).max(2)
}

fn scaled_output_size(
    capture_width: u32,
    capture_height: u32,
    scale_size: Option<(u32, u32)>,
) -> (u32, u32) {
    let Some((requested_width, requested_height)) = scale_size else {
        return (
            even_at_least_two(capture_width),
            even_at_least_two(capture_height),
        );
    };

    let max_width = even_at_least_two(requested_width);
    let max_height = even_at_least_two(requested_height);
    let scale = (max_width as f64 / capture_width.max(1) as f64)
        .min(max_height as f64 / capture_height.max(1) as f64);
    let mut width = even_at_least_two((capture_width as f64 * scale + 0.000_001).floor() as u32);
    let mut height = even_at_least_two((capture_height as f64 * scale + 0.000_001).floor() as u32);
    width = width.min(max_width).max(2);
    height = height.min(max_height).max(2);
    (width, height)
}

fn black_nv12(width: u32, height: u32, full_range: bool) -> Vec<u8> {
    let width = width as usize;
    let height = height as usize;
    let mut output = vec![if full_range { 0 } else { 16 }; width * height * 3 / 2];
    output[width * height..].fill(128);
    output
}

fn rgb_to_yuv_bt709(red: f32, green: f32, blue: f32, full_range: bool) -> (u8, u8, u8) {
    let (y, u, v) = if full_range {
        (
            0.2126 * red + 0.7152 * green + 0.0722 * blue,
            128.0 - 0.114_572_1 * red - 0.385_427_9 * green + 0.5 * blue,
            128.0 + 0.5 * red - 0.454_153 * green - 0.045_847 * blue,
        )
    } else {
        (
            16.0 + 0.256_788_24 * red + 0.504_129_4 * green + 0.097_905_88 * blue,
            128.0 - 0.148_222_9 * red - 0.290_992_8 * green + 0.439_215_7 * blue,
            128.0 + 0.439_215_7 * red - 0.367_788_3 * green - 0.071_427_4 * blue,
        )
    };
    (
        y.round().clamp(0.0, 255.0) as u8,
        u.round().clamp(0.0, 255.0) as u8,
        v.round().clamp(0.0, 255.0) as u8,
    )
}

fn bgra_to_nv12(
    bgra: &[u8],
    input_width: u32,
    input_height: u32,
    output_width: u32,
    output_height: u32,
    full_range: bool,
) -> Vec<u8> {
    let input_width = input_width as usize;
    let input_height = input_height as usize;
    let output_width = output_width as usize;
    let output_height = output_height as usize;
    let mut output = vec![0u8; output_width * output_height * 3 / 2];

    if input_width == 0 || input_height == 0 || output_width == 0 || output_height == 0 {
        return output;
    }

    let mut scaled_rgb = vec![0u8; output_width * output_height * 3];
    for y in 0..output_height {
        let source_y = (y * input_height / output_height).min(input_height - 1);
        for x in 0..output_width {
            let source_x = (x * input_width / output_width).min(input_width - 1);
            let source = (source_y * input_width + source_x) * 4;
            let dest = (y * output_width + x) * 3;
            scaled_rgb[dest] = bgra[source + 2]; // R
            scaled_rgb[dest + 1] = bgra[source + 1]; // G
            scaled_rgb[dest + 2] = bgra[source]; // B
        }
    }

    for y in 0..output_height {
        for x in 0..output_width {
            let rgb = (y * output_width + x) * 3;
            let (luma, _, _) = rgb_to_yuv_bt709(
                scaled_rgb[rgb] as f32,
                scaled_rgb[rgb + 1] as f32,
                scaled_rgb[rgb + 2] as f32,
                full_range,
            );
            output[y * output_width + x] = luma;
        }
    }

    let uv_base = output_width * output_height;
    for y in (0..output_height).step_by(2) {
        for x in (0..output_width).step_by(2) {
            let mut red = 0u32;
            let mut green = 0u32;
            let mut blue = 0u32;
            let mut count = 0u32;
            for dy in 0..2usize {
                for dx in 0..2usize {
                    let xx = x + dx;
                    let yy = y + dy;
                    if xx < output_width && yy < output_height {
                        let rgb = (yy * output_width + xx) * 3;
                        red += scaled_rgb[rgb] as u32;
                        green += scaled_rgb[rgb + 1] as u32;
                        blue += scaled_rgb[rgb + 2] as u32;
                        count += 1;
                    }
                }
            }
            let count = count.max(1) as f32;
            let (_, u, v) = rgb_to_yuv_bt709(
                red as f32 / count,
                green as f32 / count,
                blue as f32 / count,
                full_range,
            );
            let uv = uv_base + (y / 2) * output_width + x;
            output[uv] = u;
            output[uv + 1] = v;
        }
    }

    output
}

fn cursor_shape_has_safe_extent(info: &DXGI_OUTDUPL_POINTER_SHAPE_INFO, len: usize) -> bool {
    if info.Width == 0 || info.Height == 0 || info.Pitch == 0 {
        return false;
    }
    let pitch = info.Pitch as usize;
    let width = info.Width as usize;
    let height = info.Height as usize;
    match info.Type {
        t if t == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32
            || t == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32 =>
        {
            pitch >= width.saturating_mul(4) && len >= pitch.saturating_mul(height)
        }
        t if t == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 => {
            if !height.is_multiple_of(2) {
                return false;
            }
            let half_height = height / 2;
            pitch >= width.div_ceil(8) && len >= pitch.saturating_mul(height) && half_height > 0
        }
        _ => false,
    }
}

fn blend_pixel(destination: &mut [u8], b: u8, g: u8, r: u8, a: u8) {
    if a == 0 {
        return;
    }
    if a == 255 {
        destination[0] = b;
        destination[1] = g;
        destination[2] = r;
        destination[3] = 255;
        return;
    }
    let alpha = a as u32;
    let inverse = 255 - alpha;
    destination[0] = ((b as u32 * alpha + destination[0] as u32 * inverse + 127) / 255) as u8;
    destination[1] = ((g as u32 * alpha + destination[1] as u32 * inverse + 127) / 255) as u8;
    destination[2] = ((r as u32 * alpha + destination[2] as u32 * inverse + 127) / 255) as u8;
    destination[3] = 255;
}

fn composite_cursor_bgra(
    frame: &mut [u8],
    frame_width: u32,
    frame_height: u32,
    shape: &CursorShape,
    position: CursorPosition,
) {
    let info = &shape.info;
    if !cursor_shape_has_safe_extent(info, shape.data.len()) {
        return;
    }

    let frame_width = frame_width as usize;
    let frame_height = frame_height as usize;
    if frame.len() != frame_width * frame_height * 4 {
        return;
    }

    let shape_width = info.Width as usize;
    let shape_height = info.Height as usize;
    let pitch = info.Pitch as usize;
    let visible_height = if info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 {
        shape_height / 2
    } else {
        shape_height
    };

    let left = position.x as i64;
    let top = position.y as i64;
    let right = left + shape_width as i64;
    let bottom = top + visible_height as i64;
    let clipped_left = left.max(0);
    let clipped_top = top.max(0);
    let clipped_right = right.min(frame_width as i64);
    let clipped_bottom = bottom.min(frame_height as i64);
    if clipped_left >= clipped_right || clipped_top >= clipped_bottom {
        return;
    }

    for dest_y in clipped_top..clipped_bottom {
        for dest_x in clipped_left..clipped_right {
            let source_x = (dest_x - left) as usize;
            let source_y = (dest_y - top) as usize;
            let frame_index = (dest_y as usize * frame_width + dest_x as usize) * 4;
            let Some(pixel) = frame.get_mut(frame_index..frame_index + 4) else {
                continue;
            };

            match info.Type {
                t if t == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32 => {
                    let byte_index = source_y * pitch + source_x * 4;
                    if byte_index + 3 >= shape.data.len() {
                        continue;
                    }
                    blend_pixel(
                        pixel,
                        shape.data[byte_index],
                        shape.data[byte_index + 1],
                        shape.data[byte_index + 2],
                        shape.data[byte_index + 3],
                    );
                }
                t if t == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32 => {
                    let byte_index = source_y * pitch + source_x * 4;
                    if byte_index + 3 >= shape.data.len() {
                        continue;
                    }
                    let b = shape.data[byte_index];
                    let g = shape.data[byte_index + 1];
                    let r = shape.data[byte_index + 2];
                    let mask = shape.data[byte_index + 3];
                    if mask == 0 {
                        pixel[0] = b;
                        pixel[1] = g;
                        pixel[2] = r;
                        pixel[3] = 255;
                    } else if mask == 0xFF {
                        pixel[0] ^= b;
                        pixel[1] ^= g;
                        pixel[2] ^= r;
                        pixel[3] = 255;
                    } else {
                        blend_pixel(pixel, b, g, r, mask);
                    }
                }
                t if t == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 => {
                    let byte_in_row = source_x / 8;
                    let bit = 7 - (source_x % 8);
                    let and_index = source_y * pitch + byte_in_row;
                    let xor_index = and_index + visible_height * pitch;
                    if xor_index >= shape.data.len() || and_index >= shape.data.len() {
                        continue;
                    }
                    let and = (shape.data[and_index] >> bit) & 1;
                    let xor = (shape.data[xor_index] >> bit) & 1;
                    match (and, xor) {
                        (0, 0) => {
                            pixel[0] = 0;
                            pixel[1] = 0;
                            pixel[2] = 0;
                            pixel[3] = 255;
                        }
                        (0, 1) => {
                            pixel[0] = 255;
                            pixel[1] = 255;
                            pixel[2] = 255;
                            pixel[3] = 255;
                        }
                        (1, 0) => {}
                        (1, 1) => {
                            pixel[0] ^= 0xFF;
                            pixel[1] ^= 0xFF;
                            pixel[2] ^= 0xFF;
                            pixel[3] = 255;
                        }
                        _ => {}
                    }
                }
                _ => return,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_bgra(width: usize, height: usize, b: u8, g: u8, r: u8) -> Vec<u8> {
        let mut data = vec![0u8; width * height * 4];
        for pixel in data.as_chunks_mut::<4>().0 {
            pixel[0] = b;
            pixel[1] = g;
            pixel[2] = r;
            pixel[3] = 255;
        }
        data
    }

    fn assert_close(actual: u8, expected: u8) {
        let delta = actual.abs_diff(expected);
        assert!(delta <= 2, "actual {actual}, expected {expected}");
    }

    fn check_solid(color: (u8, u8, u8), expected_yuv: (u8, u8, u8), full_range: bool) {
        let (b, g, r) = color;
        let input = solid_bgra(4, 4, b, g, r);
        let nv12 = bgra_to_nv12(&input, 4, 4, 4, 4, full_range);
        assert_close(nv12[0], expected_yuv.0);
        assert_close(nv12[16], expected_yuv.1);
        assert_close(nv12[17], expected_yuv.2);
    }

    #[test]
    fn converts_black_limited_and_full_range() {
        check_solid((0, 0, 0), (16, 128, 128), false);
        check_solid((0, 0, 0), (0, 128, 128), true);
    }

    #[test]
    fn converts_white_limited_and_full_range() {
        check_solid((255, 255, 255), (235, 128, 128), false);
        check_solid((255, 255, 255), (255, 128, 128), true);
    }

    #[test]
    fn converts_bt709_primaries_limited_range() {
        check_solid((0, 0, 255), (81, 90, 240), false); // red
        check_solid((0, 255, 0), (145, 54, 34), false); // green
        check_solid((255, 0, 0), (41, 240, 110), false); // blue
    }

    #[test]
    fn converts_bt709_primaries_full_range() {
        check_solid((0, 0, 255), (54, 99, 255), true); // red
        check_solid((0, 255, 0), (182, 30, 12), true); // green
        check_solid((255, 0, 0), (18, 255, 116), true); // blue
    }

    #[test]
    fn rounds_odd_dimensions_down_to_even_and_clamps_to_two() {
        assert_eq!(scaled_output_size(1919, 1079, None), (1918, 1078));
        assert_eq!(scaled_output_size(1, 1, None), (2, 2));
        assert_eq!(
            scaled_output_size(1920, 1080, Some((1280, 720))),
            (1280, 720)
        );
        assert_eq!(
            scaled_output_size(1920, 1080, Some((1281, 721))),
            (1280, 720)
        );
        assert_eq!(scaled_output_size(1000, 1000, Some((3, 3))), (2, 2));
    }

    #[test]
    fn explicit_unknown_monitor_errors_and_screen_selects_first() {
        let monitors = vec![
            MonitorDescriptor {
                name: "DISPLAY1".to_owned(),
                adapter_index: 0,
                output_index: 0,
                width: 1920,
                height: 1080,
                left: 0,
                top: 0,
            },
            MonitorDescriptor {
                name: "DISPLAY2".to_owned(),
                adapter_index: 0,
                output_index: 1,
                width: 1280,
                height: 720,
                left: 1920,
                top: 0,
            },
        ];
        assert_eq!(
            resolve_monitor("screen", &monitors).unwrap().name,
            "DISPLAY1"
        );
        assert_eq!(resolve_monitor("", &monitors).unwrap().name, "DISPLAY1");
        assert_eq!(
            resolve_monitor("display2", &monitors).unwrap().name,
            "DISPLAY2"
        );
        let err = resolve_monitor("DOES_NOT_EXIST", &monitors).unwrap_err();
        assert!(err.contains("unknown monitor target"), "{err}");
        assert!(err.contains("DISPLAY1"), "{err}");
    }

    #[test]
    fn non_identity_rotation_fails_clearly() {
        assert!(ensure_unrotated_output(DXGI_MODE_ROTATION_IDENTITY, "DISPLAY1").is_ok());
        for rotation in [
            windows::Win32::Graphics::Dxgi::Common::DXGI_MODE_ROTATION_UNSPECIFIED,
            windows::Win32::Graphics::Dxgi::Common::DXGI_MODE_ROTATION_ROTATE90,
            windows::Win32::Graphics::Dxgi::Common::DXGI_MODE_ROTATION_ROTATE180,
            windows::Win32::Graphics::Dxgi::Common::DXGI_MODE_ROTATION_ROTATE270,
        ] {
            let err = ensure_unrotated_output(rotation, "DISPLAY1").unwrap_err();
            assert!(
                err.contains("rotated displays are not supported yet"),
                "rotation {}: {err}",
                rotation.0
            );
        }
    }

    #[test]
    fn black_frame_uses_correct_nv12_levels() {
        let limited = black_nv12(4, 4, false);
        assert_eq!(&limited[..16], &[16; 16]);
        assert_eq!(&limited[16..], &[128; 8]);
        let full = black_nv12(4, 4, true);
        assert_eq!(&full[..16], &[0; 16]);
        assert_eq!(&full[16..], &[128; 8]);
    }

    #[test]
    fn color_cursor_blending_is_bounded_at_screen_edges() {
        let mut frame = solid_bgra(4, 4, 0, 0, 0);
        let info = DXGI_OUTDUPL_POINTER_SHAPE_INFO {
            Type: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32,
            Width: 4,
            Height: 4,
            Pitch: 16,
            HotSpot: windows::Win32::Foundation::POINT { x: 0, y: 0 },
        };
        let data = solid_bgra(4, 4, 0, 0, 255);
        let shape = CursorShape { info, data };
        composite_cursor_bgra(
            &mut frame,
            4,
            4,
            &shape,
            CursorPosition {
                x: -2,
                y: -2,
                visible: true,
            },
        );
        assert_eq!(&frame[..4], &[0, 0, 255, 255]);
    }
}
