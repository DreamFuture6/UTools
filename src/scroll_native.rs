use crate::Result;
use slint::winit_030::WinitWindowAccessor;
use xcap::{Monitor, image::RgbaImage};

// 对已显示的原生窗口设置真正的鼠标穿透
pub(crate) fn configure_window(window: &slint::Window, through: bool) -> Result<()> {
    window
        .with_winit_window(|w| -> Result<()> {
            w.set_cursor_hittest(!through)?;

            #[cfg(target_os = "windows")]
            crate::utils::prepare_tool_window(w);

            #[cfg(target_os = "macos")]
            {
                use raw_window_handle::{HasWindowHandle, RawWindowHandle};

                if let RawWindowHandle::AppKit(h) = w.window_handle()?.as_raw() {
                    let view = unsafe { h.ns_view.cast::<objc2_app_kit::NSView>().as_ref() };

                    view.window()
                        .ok_or("长截图尚未关联 NSWindow")?
                        .setHasShadow(false);
                }
            }

            Ok(())
        })
        .ok_or("长截图原生窗口尚未就绪")?
}

// 显示器只在采集线程内获取和使用。
pub(crate) struct Source {
    #[cfg(windows)]
    hdr: Option<crate::record_native::hdr::HdrCapture>,
    monitor: Monitor,
    screen: (u32, u32),
    crop: [u32; 4],
}

impl Source {
    pub(crate) fn new(id: u32, screen: (u32, u32), crop: [u32; 4]) -> Result<Self> {
        let monitor = Monitor::all()?
            .into_iter()
            .find(|m| m.id().ok() == Some(id))
            .ok_or("找不到原截图显示器")?;

        Ok(Self {
            #[cfg(windows)]
            hdr: crate::record_native::hdr::HdrCapture::open(
                (monitor.x()?, monitor.y()?),
                screen,
                crop,
            ),
            monitor,
            screen,
            crop,
        })
    }

    pub(crate) fn capture(&self) -> Result<RgbaImage> {
        let [left, top, right, bottom] = self.crop;
        let (width, height) = (right - left, bottom - top);

        // Windows 直接读取选区。
        #[cfg(target_os = "windows")]
        let frame = {
            if let Some(source) = &self.hdr {
                return source.capture();
            }
            if (self.monitor.width()?, self.monitor.height()?) != self.screen {
                return Err("显示器尺寸已改变".into());
            }

            self.monitor.capture_region(left, top, width, height)?
        };

        // 其他平台先采集整屏再按物理像素裁剪，避免 Retina 和显示缩放影响坐标。
        #[cfg(not(target_os = "windows"))]
        let frame = {
            let image = self.monitor.capture_image()?;
            if image.dimensions() != self.screen {
                return Err("显示器尺寸已改变".into());
            }

            crate::utils::crop_image(&image, self.crop)
        };

        if frame.dimensions() != (width, height) {
            return Err("长截图选区尺寸已改变".into());
        }

        Ok(frame)
    }
}
