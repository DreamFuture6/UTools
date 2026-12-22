/* =================================
 * 系统接口及运行环境
 * ================================= */

use crate::Result;
use crate::utils::WinRt;

pub mod audio;
mod color;
pub(crate) mod hdr;

use std::{
    mem::ManuallyDrop,
    path::Path,
    sync::atomic::{AtomicU8, AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

use windows::{
    Graphics::{
        Capture::{
            Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureAccess,
            GraphicsCaptureAccessKind, GraphicsCaptureItem, GraphicsCaptureSession,
        },
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::{
        Foundation::{HMODULE, POINT, RECT},
        Graphics::{
            Direct3D::*,
            Direct3D11::*,
            Dxgi::{Common::*, IDXGIDevice},
            Gdi::{MONITOR_DEFAULTTONULL, MonitorFromPoint},
        },
        Media::MediaFoundation::*,
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
            RO_INIT_MULTITHREADED,
        },
    },
    core::{GUID, HSTRING, Interface, PCWSTR, factory},
};

pub const RUNNING: u8 = 0;
pub const PAUSED: u8 = 1;
pub const STOPPED: u8 = 2;
pub const CANCELLED: u8 = 3;

#[derive(Clone, Copy)]
pub struct Spec {
    // 显示器左上角的物理坐标
    pub origin: (i32, i32),

    // 原始显示器物理像素尺寸
    pub screen: (u32, u32),

    // 相对于显示器的物理像素选区
    pub crop: [u32; 4],

    pub fps: u32,
    pub system_audio: bool,
    pub microphone: bool,
}

impl Spec {
    pub fn width(&self) -> u32 {
        self.crop[2] - self.crop[0]
    }

    pub fn height(&self) -> u32 {
        self.crop[3] - self.crop[1]
    }
}

// 由本次录屏持有，采集、预览和导出全部结束后关闭。
pub struct MfPlatform;

impl MfPlatform {
    pub fn new() -> Result<Self> {
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        }

        Ok(Self)
    }
}

impl Drop for MfPlatform {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

/* =================================
 * 创建 D3D11 GPU 设备
 * ================================= */

fn create_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    unsafe {
        let mut device = None;
        let mut context = None;

        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;

        let device = device.ok_or("无法创建 D3D11 设备")?;
        let context = context.ok_or("无法创建 D3D11 Context")?;

        // Media Foundation 也会访问该 D3D 设备
        let multithread: ID3D11Multithread = context.cast()?;
        let _ = multithread.SetMultithreadProtected(true);

        Ok((device, context))
    }
}

/* =================================
 * 使用 WGC 获取 GPU 帧
 * ================================= */

struct Desktop {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    _item: GraphicsCaptureItem,
    screen: (u32, u32),
    region: D3D11_BOX,
}

impl Desktop {
    fn new(
        device: &ID3D11Device,
        origin: (i32, i32),
        screen: (u32, u32),
        [left, top, right, bottom]: [u32; 4],
        format: DirectXPixelFormat,
        cursor: bool,
    ) -> Result<Self> {
        if !GraphicsCaptureSession::IsSupported()? {
            return Err("当前系统不支持 Windows Graphics Capture".into());
        }

        let dxgi: IDXGIDevice = device.cast()?;
        let winrt_device: IDirect3DDevice =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()? };

        // 选择与普通截图相同的显示器
        let point = POINT {
            x: origin.0 + left as i32,
            y: origin.1 + top as i32,
        };

        let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONULL) };
        if monitor.0.is_null() {
            return Err("找不到采集显示器".into());
        }

        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(monitor)? };
        let size = item.Size()?;

        if (size.Width as u32, size.Height as u32) != screen {
            return Err("显示器尺寸已改变，请重新选择区域".into());
        }

        // 系统 GPU 帧池只保留两个缓冲区
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt_device, format, 2, size)?;

        let session = pool.CreateCaptureSession(&item)?;

        // 让系统仅在允许无边框采集时移除显示器外框，保留应用自己的选区边框。
        if session.IsBorderRequired().unwrap_or(false) {
            let _ =
                GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless)
                    .and_then(|request| request.join());
            let _ = session.SetIsBorderRequired(false);
        }

        session.SetIsCursorCaptureEnabled(cursor)?;
        session.StartCapture()?;

        Ok(Self {
            pool,
            session,
            _item: item,
            screen,
            region: D3D11_BOX {
                left,
                top,
                front: 0,
                right,
                bottom,
                back: 1,
            },
        })
    }

    fn copy_latest(&self, context: &ID3D11DeviceContext, dest: &ID3D11Texture2D) -> Result<bool> {
        let mut latest: Option<Direct3D11CaptureFrame> = None;

        // 丢弃较旧的帧，只保留最新画面
        for _ in 0..2 {
            match self.pool.TryGetNextFrame() {
                Ok(frame) => {
                    // 只保留最新帧，释放较旧帧
                    if let Some(old) = latest.replace(frame) {
                        old.Close()?;
                    }
                }

                // HRESULT = S_OK，但没有可用帧，这是正常情况，等待下一次采集
                Err(e) if e.code().0 == 0 => {
                    break;
                }
                // 真正的 WGC 错误向上返回
                Err(e) => return Err(e.into()),
            }
        }

        let Some(frame) = latest else {
            return Ok(false);
        };
        let size = frame.ContentSize()?;
        if (size.Width as u32, size.Height as u32) != self.screen {
            let _ = frame.Close();
            return Err("采集期间显示器尺寸发生变化".into());
        }
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        unsafe {
            let source: ID3D11Texture2D = access.GetInterface()?;
            context.CopySubresourceRegion(dest, 0, 0, 0, 0, &source, 0, Some(&self.region));
        }
        frame.Close()?;
        Ok(true)
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/* =================================
 * GPU 裁剪及 NV12 转换
 * ================================= */

fn texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    bind_flags: u32,
) -> Result<ID3D11Texture2D> {
    // 无 GPU 绑定的纹理仅用于将截图读回 CPU。
    let (usage, access) = if bind_flags == 0 {
        (D3D11_USAGE_STAGING, D3D11_CPU_ACCESS_READ.0 as u32)
    } else {
        (D3D11_USAGE_DEFAULT, 0)
    };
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
        CPUAccessFlags: access,
        MiscFlags: 0,
    };

    let mut result = None;

    unsafe {
        device.CreateTexture2D(&desc, None, Some(&mut result))?;
    }

    Ok(result.ok_or("创建 GPU 纹理失败")?)
}

struct Converter {
    device: ID3D11Device,
    context: ID3D11DeviceContext,

    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,

    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,

    bgra: ID3D11Texture2D,
    input_view: ID3D11VideoProcessorInputView,

    spec: Spec,
}

impl Converter {
    fn new(device: &ID3D11Device, context: &ID3D11DeviceContext, spec: Spec) -> Result<Self> {
        unsafe {
            let video_device: ID3D11VideoDevice = device.cast()?;
            let video_context: ID3D11VideoContext = context.cast()?;

            let w = spec.width();
            let h = spec.height();

            let rate = DXGI_RATIONAL {
                Numerator: spec.fps,
                Denominator: 1,
            };

            let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,

                InputFrameRate: rate,
                InputWidth: w,
                InputHeight: h,

                OutputFrameRate: rate,
                OutputWidth: w,
                OutputHeight: h,

                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };

            let enumerator = video_device.CreateVideoProcessorEnumerator(&desc)?;

            let processor = video_device.CreateVideoProcessor(&enumerator, 0)?;

            // 可重复使用的选区 BGRA 纹理
            let bgra = texture(
                device,
                w,
                h,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                D3D11_BIND_RENDER_TARGET.0 as u32,
            )?;

            let input_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };

            let mut input_view = None;

            video_device.CreateVideoProcessorInputView(
                &bgra,
                &enumerator,
                &input_desc,
                Some(&mut input_view),
            )?;

            let input_view = input_view.ok_or("创建视频处理输入失败")?;

            let rect = RECT {
                left: 0,
                top: 0,
                right: w as i32,
                bottom: h as i32,
            };

            video_context.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );

            video_context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);

            video_context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&rect));

            video_context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&rect));

            video_context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&rect));

            // 明确指定 RGB 输入及 BT.709 YUV 输出
            if let Ok(vc1) = video_context.cast::<ID3D11VideoContext1>() {
                vc1.VideoProcessorSetStreamColorSpace1(
                    &processor,
                    0,
                    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                );

                vc1.VideoProcessorSetOutputColorSpace1(
                    &processor,
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
                );
            }

            Ok(Self {
                device: device.clone(),
                context: context.clone(),
                video_device,
                video_context,
                enumerator,
                processor,
                bgra,
                input_view,
                spec,
            })
        }
    }

    fn convert(&self) -> Result<ID3D11Texture2D> {
        unsafe {
            // 输出纹理独立，防止编码器仍在读取时被覆盖
            let output = texture(
                &self.device,
                self.spec.width(),
                self.spec.height(),
                DXGI_FORMAT_NV12,
                (D3D11_BIND_RENDER_TARGET | D3D11_BIND_VIDEO_ENCODER).0 as u32,
            )?;

            let output_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };

            let mut output_view = None;

            self.video_device.CreateVideoProcessorOutputView(
                &output,
                &self.enumerator,
                &output_desc,
                Some(&mut output_view),
            )?;

            let output_view = output_view.ok_or("创建 NV12 输出视图失败")?;

            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(Some(self.input_view.clone())),
                ..Default::default()
            };

            let result = self.video_context.VideoProcessorBlt(
                &self.processor,
                &output_view,
                0,
                std::slice::from_ref(&stream),
            );

            ManuallyDrop::drop(&mut stream.pInputSurface);

            result?;

            // 提交 GPU 命令，不进行 CPU 回读
            self.context.Flush();

            Ok(output)
        }
    }
}

/* =================================
 * Media Foundation 编码器
 * ================================= */

struct Encoder {
    writer: IMFSinkWriter,
    stream: u32,
    audio: Option<audio::Track>,

    // 保持 DXGI 设备管理器的生命周期
    _manager: IMFDXGIDeviceManager,
}

fn packed(a: u32, b: u32) -> u64 {
    (u64::from(a) << 32) | u64::from(b)
}

// 以 1080p 24 FPS 的 4 Mbps 为基准，小选区至少保留一半的每帧预算。
fn original_bitrate(w: u32, h: u32, fps: f64) -> u32 {
    let area = f64::from(w) * f64::from(h) / (1920. * 1080.);
    (4_000_000. * area.max(0.5) * fps / 24.).clamp(1_000_000., 30_000_000.) as u32
}

#[test]
fn original_bitrate_scales_with_frame_rate_and_limits() {
    assert_eq!(original_bitrate(64, 64, 5.), 1_000_000);
    assert_eq!(original_bitrate(640, 360, 24.), 2_000_000);
    assert_eq!(original_bitrate(640, 360, 48.), 4_000_000);
    assert_eq!(original_bitrate(1920, 1080, 24.), 4_000_000);
    assert_eq!(original_bitrate(3840, 2160, 60.), 30_000_000);
}

fn video_type(subtype: &GUID, w: u32, h: u32, rate: u64) -> Result<IMFMediaType> {
    unsafe {
        let media = MFCreateMediaType()?;
        media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        media.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        media.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        media.SetUINT64(&MF_MT_FRAME_SIZE, packed(w, h))?;
        media.SetUINT64(&MF_MT_FRAME_RATE, rate)?;
        media.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, packed(1, 1))?;
        // 与 GPU 输出的有限范围 BT.709 一致，避免按画面尺寸猜测色彩矩阵。
        media.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        media.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        media.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        media.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        Ok(media)
    }
}

fn add_video_stream(
    writer: &IMFSinkWriter,
    w: u32,
    h: u32,
    rate: u64,
    bitrate: u32,
) -> Result<u32> {
    unsafe {
        let output = video_type(&MFVideoFormat_H264, w, h, rate)?;
        output.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
        let stream = writer.AddStream(&output)?;
        let input = video_type(&MFVideoFormat_NV12, w, h, rate)?;
        writer.SetInputMediaType(stream, &input, None)?;
        Ok(stream)
    }
}

impl Encoder {
    fn new(device: &ID3D11Device, spec: Spec, path: &Path) -> Result<Self> {
        unsafe {
            let mut token = 0;
            let mut manager = None;

            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;

            let manager = manager.ok_or("无法创建 DXGI Device Manager")?;

            manager.ResetDevice(device, token)?;

            let mut attrs = None;

            MFCreateAttributes(&mut attrs, 4)?;

            let attrs = attrs.ok_or("无法创建编码属性")?;

            // 允许 Media Foundation 选择硬件编码器
            attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;

            attrs.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &manager)?;

            attrs.SetUINT32(&MF_LOW_LATENCY, 1)?;

            // 不禁用 SinkWriter 默认节流机制，
            // 避免编码速度不足时数据无限积压

            let filename = HSTRING::from(path.as_os_str());

            let writer = MFCreateSinkWriterFromURL(PCWSTR(filename.as_ptr()), None, &attrs)?;

            let w = spec.width();
            let h = spec.height();

            let bitrate = original_bitrate(w, h, spec.fps.into());
            let stream = add_video_stream(&writer, w, h, packed(spec.fps, 1), bitrate)?;
            let audio = audio::Track::new(&writer, spec.system_audio, spec.microphone)?;
            writer.BeginWriting()?;

            Ok(Self {
                writer,
                stream,
                audio,
                _manager: manager,
            })
        }
    }

    fn write(&self, texture: &ID3D11Texture2D, timestamp: i64, duration: i64) -> Result<()> {
        unsafe {
            // 将 GPU 纹理直接封装为 MF 媒体缓冲区
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false)?;

            let buffer_length = buffer.GetMaxLength()?;
            buffer.SetCurrentLength(buffer_length)?;

            let sample = MFCreateSample()?;

            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(timestamp)?;
            sample.SetSampleDuration(duration.max(1))?;

            self.writer.WriteSample(self.stream, &sample)?;
        }

        Ok(())
    }

    fn sync_audio(&mut self, pts: i64, running: bool) -> Result<()> {
        if let Some(audio) = &mut self.audio {
            audio.sync(&self.writer, pts, running, None)?;
        }
        Ok(())
    }

    fn finish(self) -> Result<()> {
        unsafe {
            self.writer.Finalize()?;
        }

        Ok(())
    }
}

/* =================================
 * 录屏主循环
 * ================================= */

pub fn record(
    spec: Spec,
    path: &Path,
    control: &AtomicU8,
    elapsed_ms: &AtomicU64,
) -> Result<Option<f64>> {
    let _runtime = WinRt::new(RO_INIT_MULTITHREADED)?;

    let (device, context) = create_device()?;
    let converter = Converter::new(&device, &context, spec)?;
    let mut encoder = Encoder::new(&device, spec, path)?;
    let desktop = Desktop::new(
        &device,
        spec.origin,
        spec.screen,
        spec.crop,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        true,
    )?;
    let interval = Duration::from_secs_f64(1.0 / spec.fps as f64);
    let nominal_duration = 10_000_000i64 / i64::from(spec.fps);
    let waiting_since = Instant::now();

    let mut elapsed = Duration::ZERO;
    let mut last_tick = Instant::now();
    let mut previous_mode = RUNNING;

    let mut current: Option<ID3D11Texture2D> = None;

    // 延迟一帧提交，便于根据下一帧时间戳确定实际时长
    let mut pending: Option<(ID3D11Texture2D, i64)> = None;

    loop {
        let now = Instant::now();

        if current.is_some() && previous_mode == RUNNING {
            elapsed += now.duration_since(last_tick);
        }

        last_tick = now;

        let mode = control.load(Ordering::Relaxed);
        // Media Foundation 时间单位为 100ns
        let pts = (elapsed.as_nanos() / 100) as i64;
        if mode == PAUSED && previous_mode == RUNNING {
            encoder.sync_audio(pts, false)?;
        }
        previous_mode = mode;

        match mode {
            CANCELLED => {
                drop(desktop);
                // 在工作线程中释放媒体文件
                let _ = encoder.finish();
                return Ok(None);
            }

            STOPPED => break,
            PAUSED => {
                thread::sleep(Duration::from_millis(40));
                continue;
            }

            _ => {}
        }

        // 获取最新 GPU 帧
        if desktop.copy_latest(&context, &converter.bgra)? {
            current = Some(converter.convert()?);
        }

        let Some(texture) = current.as_ref() else {
            if waiting_since.elapsed() > Duration::from_secs(5) {
                return Err("无法获取录屏首帧".into());
            }

            thread::sleep(Duration::from_millis(10));
            continue;
        };

        encoder.sync_audio(pts, true)?;

        if let Some((old_texture, old_pts)) = pending.take() {
            if pts > old_pts {
                encoder.write(&old_texture, old_pts, pts - old_pts)?;
                pending = Some((texture.clone(), pts));
            } else {
                pending = Some((old_texture, old_pts));
            }
        } else {
            pending = Some((texture.clone(), 0));
        }

        elapsed_ms.store(elapsed.as_millis() as u64, Ordering::Relaxed);

        // 采集、转换、编码时间包含在目标周期内
        let wait = interval.saturating_sub(now.elapsed());

        if !wait.is_zero() {
            thread::sleep(wait);
        }
    }

    // 先结束桌面采集，再完成 MP4 文件
    drop(desktop);

    let Some((texture, pts)) = pending else {
        let _ = encoder.finish();
        return Err("没有有效录屏画面".into());
    };

    let end = ((elapsed.as_nanos() / 100) as i64).max(pts + nominal_duration);

    encoder.write(&texture, pts, end - pts)?;
    encoder.sync_audio(end, false)?;
    encoder.finish()?;
    color::tag_bt709(path)?;

    // Finalize 后读取视频真实时长
    let (_, duration) = open_video(path)?;
    Ok(Some(duration as f64 / 10_000_000.0))
}

/* =================================
 * 视频裁剪和导出
 * ================================= */

fn open_video(path: &Path) -> Result<(IMFSourceReader, i64)> {
    let filename = HSTRING::from(path.as_os_str());
    unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.ok_or("无法创建解码属性")?;
        attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
        let reader = MFCreateSourceReaderFromURL(PCWSTR(filename.as_ptr()), &attrs)?;
        let duration = reader
            .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)?;
        Ok((reader, u64::try_from(&duration)? as i64))
    }
}

pub fn export_video(
    source: &Path,
    destination: &Path,
    start: f64,
    end: f64,
    quality: i32,
    speed: u32,
) -> Result<()> {
    let _runtime = WinRt::new(RO_INIT_MULTITHREADED)?;

    let (reader, total) = open_video(source)?;
    let start = ((start * 10_000_000.0).round() as i64).clamp(0, total);
    let end = ((end * 10_000_000.0).round() as i64).clamp(start, total);

    if end <= start {
        return Err("裁剪后的视频时长无效".into());
    }
    if !(2..=40).contains(&speed) {
        return Err("导出倍速无效".into());
    }

    // 在目标目录内创建临时输出文件
    // 导出失败时不会破坏原有目标文件
    let parent = destination.parent().ok_or("无法获取保存目录")?;

    let temporary = tempfile::Builder::new()
        .prefix(".utools-")
        .suffix(".mp4")
        .tempfile_in(parent)?
        .into_temp_path();

    // 原速、原画质且未裁剪时直接复制，无需编解码。
    if speed == 10 && quality == 0 && start <= 10_000 && total - end <= 10_000 {
        std::fs::copy(source, &temporary)?;
    } else {
        transcode(&reader, &temporary, start, end, quality, speed)?;
        color::tag_bt709(&temporary)?;
    }

    temporary.persist(destination)?;

    Ok(())
}

// 同一次解码中完成缩放和变速，按原片时间裁剪，再换算音视频的时间戳。
fn transcode(
    reader: &IMFSourceReader,
    destination: &Path,
    start: i64,
    end: i64,
    quality: i32,
    speed: u32,
) -> Result<()> {
    const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
    const ANY: u32 = MF_SOURCE_READER_ANY_STREAM.0 as u32;

    let output = HSTRING::from(destination.as_os_str());
    unsafe {
        let writer = MFCreateSinkWriterFromURL(PCWSTR(output.as_ptr()), None, None)?;

        let native = reader.GetNativeMediaType(VIDEO, 0)?;
        let size = native.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let (w, h) = ((size >> 32) as u32, size as u32);
        let fps = native.GetUINT64(&MF_MT_FRAME_RATE)?;
        let frames = (fps >> 32) as f64 / (fps as u32) as f64;
        let bitrate = native.GetUINT32(&MF_MT_AVG_BITRATE).unwrap_or(4_000_000);

        // 缩放比例、短边上限、码率百分比、输出帧率上限。
        let (scale, limit, percent, max_fps) = match quality {
            1 => (100, 1080, 65, 60),
            2 => (90, 720, 40, 30),
            3 => (75, 540, 24, 24),
            4 => (60, 360, 13, 20),
            5 => (45, 240, 6, 15),
            _ => (100, w.min(h), 100, 60),
        };
        let short = w.min(h);
        let target = (short * scale / 100).min(limit).max(64).min(short);
        let (w, h) = (w * target / short / 2 * 2, h * target / short / 2 * 2);

        // speed 和输出帧率均以十分之一为单位，超限时在解码阶段抽帧。
        let rate = (frames * speed as f64).round() as u32;
        let decode_rate = if rate > max_fps * 10 {
            packed(max_fps * 10, speed)
        } else {
            fps
        };
        let rate = rate.clamp(10, max_fps * 10);
        // 原画质裁剪、变速时按输出帧率保留预算，避免静态片段拉低全片平均码率。
        let bitrate = if quality == 0 {
            bitrate.max(original_bitrate(w, h, f64::from(rate) / 10.))
        } else {
            (bitrate.min(5_000_000) / 100 * percent).max(64_000)
        };
        reader.SetCurrentMediaType(
            VIDEO,
            None,
            &video_type(&MFVideoFormat_NV12, w, h, decode_rate)?,
        )?;
        let video = add_video_stream(&writer, w, h, packed(rate, 10), bitrate)?;
        let video_index = u32::from(
            reader
                .GetNativeMediaType(0, 0)?
                .GetGUID(&MF_MT_MAJOR_TYPE)?
                != MFMediaType_Video,
        );
        let audio = if reader.GetNativeMediaType(AUDIO, 0).is_ok() {
            // 用系统重采样器调整样本数，编码时仍按 48 kHz 写入。
            let pcm = audio::pcm_type((audio::RATE * 10 + speed / 2) / speed)?;
            reader.SetCurrentMediaType(AUDIO, None, &pcm)?;
            Some(audio::add_stream(
                &writer,
                if quality >= 3 { 12_000 } else { 16_000 },
            )?)
        } else {
            None
        };

        if start > 0 {
            reader.SetCurrentPosition(&GUID::zeroed(), &start.into())?;
        }
        writer.BeginWriting()?;

        let mut track = if audio.is_some() { ANY } else { VIDEO };
        let retime = |pts: i64| (pts - start) * 10 / i64::from(speed);
        loop {
            let (mut index, mut flags, mut pts, mut sample) = (0, 0, 0, None);
            reader.ReadSample(
                track,
                0,
                Some(&mut index),
                Some(&mut flags),
                Some(&mut pts),
                Some(&mut sample),
            )?;
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 || pts >= end {
                if track != ANY {
                    break;
                }
                // 一路结束后只读取另一路，避免切换流选择时丢弃待解码的尾帧。
                track = if index == video_index { AUDIO } else { VIDEO };
                continue;
            }
            let Some(sample) = sample else { continue };
            let duration = sample.GetSampleDuration()?;
            let until = (pts + duration).min(end);
            if until <= start {
                continue;
            }
            // 两端的 PCM 包可能横跨裁剪点，只交给编码器保留区间内的完整采样帧。
            if index != video_index && (pts < start || pts + duration > end) {
                let data = sample.ConvertToContiguousBuffer()?;
                let frames = i64::from(data.GetCurrentLength()? / 4);
                let first = (start - pts).max(0) * frames / duration;
                let last = (until - pts) * frames / duration;
                if first >= last {
                    continue;
                }
                let part =
                    MFCreateMediaBufferWrapper(&data, first as u32 * 4, (last - first) as u32 * 4)?;
                sample.RemoveAllBuffers()?;
                sample.AddBuffer(&part)?;
            }
            let time = retime(pts.max(start));
            sample.SetSampleTime(time)?;
            sample.SetSampleDuration((retime(until) - time).max(1))?;
            let stream = if index == video_index {
                video
            } else {
                audio.ok_or("缺少音频轨道")?
            };
            writer.WriteSample(stream, &sample)?;
        }

        writer.Finalize()?;
    }
    Ok(())
}

/* =================================
 * 播放器模块
 * ================================= */

pub mod player {
    use crate::Result;
    use crate::utils::WinRt;

    use std::{
        path::Path,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };

    use windows::{
        Win32::{
            Foundation::{HWND, RECT},
            Media::MediaFoundation::*,
            System::{
                Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
                WinRT::RO_INIT_SINGLETHREADED,
            },
            UI::WindowsAndMessaging::*,
        },
        core::{BSTR, Interface, implement, w},
    };

    // Media Engine 事件只记录状态，不直接操作 Slint
    #[implement(IMFMediaEngineNotify)]
    struct Events {
        failed: Arc<AtomicBool>,
    }

    impl IMFMediaEngineNotify_Impl for Events_Impl {
        fn EventNotify(
            &self,
            event: u32,
            _param1: usize,
            _param2: u32,
        ) -> windows::core::Result<()> {
            if event == MF_MEDIA_ENGINE_EVENT_ERROR.0 as u32 {
                self.failed.store(true, Ordering::Relaxed);
            }

            Ok(())
        }
    }

    struct Child(HWND);

    impl Drop for Child {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }

    pub struct Player {
        engine: IMFMediaEngine,
        _child: Child,
        failed: Arc<AtomicBool>,
        _runtime: WinRt,
    }

    impl Player {
        pub fn new(parent: HWND, path: &Path, crop: [u32; 4]) -> Result<Self> {
            let runtime = WinRt::new(RO_INIT_SINGLETHREADED)?;
            let [left, top, right, bottom] = crop;
            let width = (right - left) as i32;
            let height = (bottom - top) as i32;

            let failed = Arc::new(AtomicBool::new(false));

            unsafe {
                // 避免父窗口绘制覆盖原生视频子窗口
                let style = GetWindowLongPtrW(parent, GWL_STYLE);

                SetWindowLongPtrW(parent, GWL_STYLE, style | WS_CLIPCHILDREN.0 as isize);

                let child = Child(CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!(""),
                    WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
                    left as i32,
                    top as i32,
                    width,
                    height,
                    Some(parent),
                    None,
                    None,
                    None,
                )?);

                let events: IMFMediaEngineNotify = Events {
                    failed: failed.clone(),
                }
                .into();

                let mut attributes = None;

                MFCreateAttributes(&mut attributes, 3)?;

                let attributes = attributes.ok_or("无法创建播放器属性")?;

                attributes.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &events)?;

                attributes.SetUINT64(&MF_MEDIA_ENGINE_PLAYBACK_HWND, child.0.0 as usize as u64)?;

                let factory: IMFMediaEngineClassFactory =
                    CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;

                let engine = factory.CreateInstance(0, &attributes)?;

                let player = Self {
                    engine,
                    _child: child,
                    failed,
                    _runtime: runtime,
                };

                player.engine.SetAutoPlay(false)?;

                player
                    .engine
                    .SetPreload(MF_MEDIA_ENGINE_PRELOAD_AUTOMATIC)?;

                player
                    .engine
                    .SetSource(&BSTR::from(path.to_string_lossy().as_ref()))?;

                // 子窗口和视频使用相同的物理像素尺寸，不再二次缩放。
                let rect = RECT {
                    left: 0,
                    top: 0,
                    right: width,
                    bottom: height,
                };
                let engine: IMFMediaEngineEx = player.engine.cast()?;
                let _ = engine.UpdateVideoStream(None, Some(&rect), None);

                Ok(player)
            }
        }

        pub fn ready(&self) -> bool {
            unsafe { self.engine.GetReadyState() >= 1 }
        }

        pub fn failed(&self) -> bool {
            self.failed.load(Ordering::Relaxed)
        }

        pub fn playing(&self) -> bool {
            unsafe { !self.engine.IsPaused().as_bool() && !self.engine.IsEnded().as_bool() }
        }

        pub fn position(&self) -> f64 {
            unsafe { self.engine.GetCurrentTime() }
        }

        pub fn play(&self, rate: f64) -> Result<()> {
            unsafe {
                self.engine.Play()?;
            }

            self.set_rate(rate)
        }

        pub fn pause(&self) -> Result<()> {
            unsafe {
                self.engine.Pause()?;
            }

            Ok(())
        }

        pub fn seek(&self, seconds: f64) -> Result<()> {
            unsafe {
                self.engine.SetCurrentTime(seconds)?;
            }

            Ok(())
        }

        pub fn set_rate(&self, rate: f64) -> Result<()> {
            unsafe {
                self.engine.SetDefaultPlaybackRate(rate)?;
                self.engine.SetPlaybackRate(rate)?;
            }
            Ok(())
        }
    }

    impl Drop for Player {
        fn drop(&mut self) {
            unsafe {
                let _ = self.engine.Shutdown();
            }
        }
    }
}
