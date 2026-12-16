use crate::{Capture, Result};
use slint::winit_030::WinitWindowAccessor;
use slint::{Image, PhysicalPosition, Rgba8Pixel, SharedPixelBuffer};
use xcap::image::{RgbaImage, imageops};

#[cfg(target_os = "windows")]
use slint::winit_030::winit::window::Window;
#[cfg(target_os = "windows")]
use windows::Win32::{
    Foundation::{HWND, RPC_E_CHANGED_MODE},
    System::WinRT::{RO_INIT_TYPE, RoInitialize, RoUninitialize},
};

// 将 RGBA 图像转换为 Slint 图像
pub(crate) fn image_for_ui(image: &RgbaImage) -> Image {
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        image.as_raw(),
        image.width(),
        image.height(),
    ))
}

// 将归一化选区边界转换为物理像素边界
pub(crate) fn pixel_bounds(bounds: [f32; 4], width: u32, height: u32) -> [u32; 4] {
    let edge = |v: f32, n: u32| (v.clamp(0.0, 1.0) * n as f32).round() as u32;
    let [left, top, right, bottom] = bounds;

    [
        edge(left, width),
        edge(top, height),
        edge(right, width),
        edge(bottom, height),
    ]
}

// 读取截图窗口当前选区，标注、长截图和录屏共用相同的取整规则。
pub(crate) fn capture_bounds(capture: &Capture, (width, height): (u32, u32)) -> [u32; 4] {
    pixel_bounds(
        [
            capture.get_crop_left(),
            capture.get_crop_top(),
            capture.get_crop_right(),
            capture.get_crop_bottom(),
        ],
        width,
        height,
    )
}

pub(crate) fn crop_image(image: &RgbaImage, [left, top, right, bottom]: [u32; 4]) -> RgbaImage {
    imageops::crop_imm(image, left, top, right - left, bottom - top).to_image()
}

// 获取系统本地时间
pub(crate) fn local_timestamp() -> String {
    chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string()
}

// 弹出系统保存对话框，返回是否成功保存
pub(crate) fn save_image_dialog(image: &RgbaImage) -> Result<bool> {
    use xcap::image::ImageFormat;

    let stamp = local_timestamp();

    let Some(mut path) = rfd::FileDialog::new()
        .set_title("保存截图")
        .add_filter("PNG 图片", &["png"])
        .set_file_name(format!("screenshot_{stamp}.png"))
        .save_file()
    else {
        // 用户取消保存，属于正常操作
        return Ok(false);
    };

    // 部分平台不会自动添加扩展名
    if path.extension().is_none() {
        path.set_extension("png");
    }

    // 避免扩展名与实际文件格式不一致
    if !path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("png"))
    {
        return Err("请使用 .png 扩展名保存截图".into());
    }

    image.save_with_format(&path, ImageFormat::Png)?;

    Ok(true)
}

// 将显示器内的逻辑坐标转换为桌面物理坐标。
pub(crate) fn screen_position(
    origin: PhysicalPosition,
    scale: f32,
    x: f32,
    y: f32,
) -> PhysicalPosition {
    PhysicalPosition::new(
        origin.x + (x * scale).round() as i32,
        origin.y + (y * scale).round() as i32,
    )
}

pub(crate) fn focus_window(window: &slint::Window) {
    window.with_winit_window(|w| w.focus_window());
}

// 工具窗口不显示任务栏图标和系统阴影。
#[cfg(target_os = "windows")]
pub(crate) fn prepare_tool_window(window: &Window) {
    use slint::winit_030::winit::platform::windows::WindowExtWindows;

    disable_animation(window);
    window.set_skip_taskbar(true);
    window.set_undecorated_shadow(false);
}

#[cfg(windows)]
pub fn disable_animation(window: &Window) {
    use windows_sys::Win32::Graphics::Dwm::*;
    if let Ok(hwnd) = win32_handle(window) {
        unsafe {
            DwmSetWindowAttribute(
                hwnd.0,
                DWMWA_TRANSITIONS_FORCEDISABLED as u32,
                (&1i32 as *const i32).cast(),
                4,
            );
        }
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn win32_handle(window: &Window) -> Result<HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let RawWindowHandle::Win32(handle) = window.window_handle()?.as_raw() else {
        return Err("无法获取 Win32 窗口句柄".into());
    };
    Ok(HWND(handle.hwnd.get() as *mut _))
}

// 只在当前线程成功初始化 WinRT 时配对释放，兼容已有的 COM 线程模型。
#[cfg(target_os = "windows")]
pub(crate) struct WinRt(bool);

#[cfg(target_os = "windows")]
impl WinRt {
    pub(crate) fn new(mode: RO_INIT_TYPE) -> Result<Self> {
        match unsafe { RoInitialize(mode) } {
            Ok(()) => Ok(Self(true)),
            Err(e) if e.code() == RPC_E_CHANGED_MODE => Ok(Self(false)),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for WinRt {
    fn drop(&mut self) {
        if self.0 {
            unsafe { RoUninitialize() };
        }
    }
}

// 发送系统级桌面通知
pub(crate) fn notify(title: &str, body: &str) {
    #[cfg(target_os = "windows")]
    {
        if let Err(_e) = notify_windows(title, body) {
            debug_log!("系统通知发送失败：{_e}");
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Err(_e) = notify_rust::Notification::new()
            .appname("UTools")
            .summary(title)
            .body(body)
            .timeout(5000)
            .show()
        {
            debug_log!("系统通知发送失败：{_e}");
        }
    }
}

#[cfg(target_os = "windows")]
fn notify_windows(title: &str, body: &str) -> Result<()> {
    use windows::{
        Data::Xml::Dom::XmlDocument,
        UI::Notifications::{ToastNotification, ToastNotificationManager},
        core::HSTRING,
    };

    let app_id = HSTRING::from("UTools.Desktop");
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&app_id)?;

    // 清除本应用的历史通知
    if let Ok(history) = ToastNotificationManager::History() {
        let _ = history.ClearWithId(&app_id);
    }

    // 转义 XML 特殊字符
    let escape = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };

    let xml = XmlDocument::new()?;

    xml.LoadXml(&HSTRING::from(format!(
        r#"<toast duration="short">
            <visual>
                <binding template="ToastGeneric">
                    <text>{}</text>
                    <text>{}</text>
                </binding>
            </visual>
        </toast>"#,
        escape(title),
        escape(body),
    )))?;

    let toast = ToastNotification::CreateToastNotification(&xml)?;

    // 用固定标识替换旧通知，确保通知对象在本次 WinRT 作用域内释放。
    toast.SetTag(&HSTRING::from("notification"))?;
    toast.SetGroup(&HSTRING::from("UTools"))?;
    toast.SetSuppressPopup(false)?;
    notifier.Show(&toast)?;

    Ok(())
}
