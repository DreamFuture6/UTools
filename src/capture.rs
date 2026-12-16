use crate::utils::{crop_image, image_for_ui, notify, pixel_bounds, save_image_dialog};
use crate::{AppTray, Capture, Result};

use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use xcap::{Monitor, image::RgbaImage};

mod qr;
#[cfg(windows)]
mod snap;

struct Screen {
    ui: Capture,
    frame: Rc<RefCell<Option<RgbaImage>>>,
    editor: Rc<RefCell<crate::annotation::Editor>>,
    id: Cell<u32>,
}

struct Session {
    screens: RefCell<Vec<Rc<Screen>>>,
    pins: Rc<crate::pin::Manager>,
    clipboard: Rc<RefCell<arboard::Clipboard>>,
    scroll: Rc<crate::scroll::Manager>,
    #[cfg(windows)]
    recorder: Rc<crate::record::Recorder>,
    ocr: Rc<RefCell<Option<crate::OcrWindow>>>,
    busy: Cell<bool>,
}

pub fn init(
    app: &AppTray,
    primary: &Capture,
    pins: Rc<crate::pin::Manager>,
    bind: impl Fn(&Capture) + 'static,
) -> Result<()> {
    let clipboard = Rc::new(RefCell::new(arboard::Clipboard::new()?));
    let session = Rc::new(Session {
        screens: RefCell::default(),
        scroll: crate::scroll::Manager::new(pins.clone(), clipboard.clone())?,
        pins,
        clipboard,
        #[cfg(windows)]
        recorder: Rc::default(),
        ocr: Rc::default(),
        busy: Cell::default(),
    });
    // 获取字体列表
    let mut collection = slint::fontique_012::shared_collection(); // 加载系统字体
    let mut fonts: Vec<String> = collection.family_names().map(str::to_owned).collect(); // 提取字体族名称
    fonts.sort_by_key(|name| name.to_lowercase()); // 排序并去重
    fonts.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    fonts.insert(0, "默认字体".to_string()); // 添加默认字体选项
    primary.set_font_list(
        // 将字体列表传递给 Slint
        Rc::new(slint::VecModel::from(
            fonts
                .into_iter()
                .map(slint::SharedString::from)
                .collect::<Vec<_>>(),
        ))
        .into(),
    );

    bind(primary);
    session
        .screens
        .borrow_mut()
        .push(Screen::new(primary.clone_strong(), &session));
    let bind = Rc::new(bind);
    app.on_capture(move |quick| {
        if session.busy.get()
            || session
                .screens
                .borrow()
                .iter()
                .any(|s| s.ui.window().is_visible())
            || session.scroll.is_active()
            || session.ocr.borrow().is_some()
        {
            return;
        }
        #[cfg(windows)]
        if session.recorder.is_active() {
            return;
        }

        session.busy.set(true);
        let (s, bind) = (session.clone(), bind.clone());
        if let Err(e) = slint::spawn_local(async move {
            if let Err(e) = s.open(quick, &*bind).await {
                s.close_others(None);
                notify("截图失败", &e.to_string());
            }
            s.busy.set(false);
        }) {
            session.busy.set(false);
            notify("截图失败", &e.to_string());
        }
    });
    Ok(())
}

impl Session {
    async fn open(self: &Rc<Self>, quick: bool, bind: &impl Fn(&Capture)) -> Result<()> {
        let monitors = Monitor::all()?;
        if monitors.is_empty() {
            return Err("未找到显示器".into());
        }
        let primary = self.screens.borrow()[0].clone();
        #[cfg(windows)]
        let picker = match primary.ui.get_snap_mode() {
            mode @ 0..=1 if !quick => Some(snap::Picker::new(mode == 0)),
            _ => None,
        };
        // 复用原窗口，其余屏幕只在本次框选期间创建窗口。
        for (i, monitor) in monitors.iter().enumerate() {
            let screen = if i == 0 {
                primary.clone()
            } else {
                let ui = crate::settings::themed(Capture::new()?);
                bind(&ui);
                ui.set_font_list(primary.ui.get_font_list());
                ui.set_show_guides(primary.ui.get_show_guides());
                ui.set_show_magnifier(primary.ui.get_show_magnifier());
                ui.set_snap_mode(primary.ui.get_snap_mode());
                ui.set_shortcuts(primary.ui.get_shortcuts());
                ui.set_scroll_level(primary.ui.get_scroll_level());
                let screen = Screen::new(ui, self);
                self.screens.borrow_mut().push(screen.clone());
                screen
            };
            let overlay = &screen.ui;
            let window = overlay.window();
            window.winit_window().await?;
            #[cfg(windows)]
            {
                use windows_sys::Win32::{Foundation::POINT, Graphics::Gdi::*};
                window.with_winit_window(crate::utils::prepare_tool_window);
                let pt = POINT {
                    x: monitor.x()?,
                    y: monitor.y()?,
                };
                if let Some(picker) = &picker {
                    picker.bind(overlay, pt.x, pt.y, monitor.width()?, monitor.height()?);
                }
                let mut info = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if unsafe {
                    GetMonitorInfoW(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST), &mut info)
                } != 0
                {
                    let (s, w) = (info.rcMonitor, info.rcWork);
                    let scale = monitor.scale_factor()?;
                    overlay.set_work_left((w.left - s.left) as f32 / scale);
                    overlay.set_work_top((w.top - s.top) as f32 / scale);
                    overlay.set_work_right((s.right - w.right) as f32 / scale);
                    overlay.set_work_bottom((s.bottom - w.bottom) as f32 / scale);
                }
            }
            // 设置窗口位置和尺寸
            // macOS 的 Monitor 坐标以点表示，其余平台使用物理像素。
            #[cfg(target_os = "macos")]
            {
                window.set_position(slint::LogicalPosition::new(
                    monitor.x()? as f32,
                    monitor.y()? as f32,
                ));

                window.set_size(slint::LogicalSize::new(
                    monitor.width()? as f32,
                    monitor.height()? as f32,
                ));
            }

            #[cfg(not(target_os = "macos"))]
            {
                window.set_position(slint::PhysicalPosition::new(monitor.x()?, monitor.y()?));

                window.set_size(slint::PhysicalSize::new(
                    monitor.width()?,
                    monitor.height()?,
                ));
            }

            screen.id.set(monitor.id()?);
            overlay.set_quick(quick);
            overlay.invoke_reset();
            let image = monitor.capture_image()?;
            overlay.set_snapshot(image_for_ui(&image));
            screen.frame.replace(Some(image));
        }
        // 所有快照就绪后再显示，避免把其它截图窗口拍进去。
        for screen in self.screens.borrow().iter() {
            screen.ui.show()?;
        }
        Ok(())
    }

    fn close_others(&self, keep: Option<&Rc<Screen>>) {
        let mut screens = self.screens.borrow_mut();
        let primary = screens[0].clone();
        screens.retain(|s| {
            if keep.is_some_and(|k| Rc::ptr_eq(k, s)) {
                return true;
            }
            #[cfg(windows)]
            s.ui.on_probe(|_, _| {});
            if s.ui.window().is_visible() {
                let _ = s.ui.hide();
            }
            if !Rc::ptr_eq(s, &primary) {
                return false;
            }
            s.ui.set_snapshot(Image::default());
            s.ui.set_magnifier_ready(false);
            s.ui.set_magnifier_image(Image::default());
            s.frame.borrow_mut().take();
            s.editor.borrow_mut().clear();
            true
        });
    }
}

impl Screen {
    fn new(ui: Capture, session: &Rc<Session>) -> Rc<Self> {
        let frame = Rc::new(RefCell::new(None));
        let screen = Rc::new(Self {
            editor: crate::annotation::install(&ui, frame.clone()),
            ui,
            frame: frame.clone(),
            id: Cell::default(),
        });
        let overlay = &screen.ui;
        let (owner, weak) = (Rc::downgrade(session), Rc::downgrade(&screen));
        overlay.on_selected_screen(move || {
            if let (Some(session), Some(s)) = (owner.upgrade(), weak.upgrade()) {
                session.close_others(Some(&s));
                if !s.ui.get_quick()
                    && let Some(image) = s.frame.borrow().as_ref()
                {
                    s.editor.borrow_mut().start(image);
                }
            }
        });
        let (owner, weak) = (Rc::downgrade(session), Rc::downgrade(&screen));
        overlay.on_scroll_request(move || {
            let (Some(session), Some(s)) = (owner.upgrade(), weak.upgrade()) else {
                return;
            };
            let result = {
                let editor = s.editor.borrow();
                let Some(original) = editor.original() else {
                    return;
                };
                session.scroll.start(&s.ui, s.id.get(), original)
            };
            match result {
                Ok(()) => session.close_others(None),
                Err(e) => notify("无法开始长截图", &e.to_string()),
            }
        });
        #[cfg(windows)]
        {
            overlay.set_record_supported(true);
            let (owner, weak) = (Rc::downgrade(session), Rc::downgrade(&screen));
            overlay.on_record_request(move || {
                let (Some(session), Some(s)) = (owner.upgrade(), weak.upgrade()) else {
                    return;
                };
                let Some(size) = s.frame.borrow().as_ref().map(RgbaImage::dimensions) else {
                    return;
                };
                if let Err(e) = slint::spawn_local(async move {
                    match session.recorder.start(&s.ui, size).await {
                        Ok(()) => session.close_others(None),
                        Err(e) => notify("无法开始录屏", &e.to_string()),
                    }
                }) {
                    notify("无法开始录屏", &e.to_string());
                }
            });
        }
        // 放大镜：从冻结截图中读取局部像素
        let sample_overlay = overlay.as_weak();

        overlay.on_sample_pixel(move |u, v| {
            let Some(overlay) = sample_overlay.upgrade() else {
                return;
            };

            let frame = frame.borrow();

            let Some(image) = frame.as_ref() else {
                return;
            };

            let (w, h) = (image.width(), image.height());

            if w == 0 || h == 0 {
                return;
            }

            // 逻辑坐标映射到原始图像像素
            let px = ((u.clamp(0.0, 1.0) * w as f32) as u32).min(w - 1);
            let py = ((v.clamp(0.0, 1.0) * h as f32) as u32).min(h - 1);

            // 获取中心像素颜色
            let [r, g, b, _] = image.get_pixel(px, py).0;
            overlay.set_pixel_color(slint::Color::from_rgb_u8(r, g, b));
            overlay.set_pixel_hex(format!("#{:02X}{:02X}{:02X}", r, g, b).into());
            overlay.set_pixel_rgb(format!("rgb({}, {}, {})", r, g, b).into());

            // 提取以鼠标为中心的15×15像素区域
            const SIZE: u32 = 15;
            const HALF: i32 = 7;

            let mut pixels = Vec::with_capacity((SIZE * SIZE * 4) as usize);
            for dy in -HALF..=HALF {
                for dx in -HALF..=HALF {
                    let x = px as i32 + dx;
                    let y = py as i32 + dy;
                    if x >= 0 && x < w as i32 && y >= 0 && y < h as i32 {
                        pixels.extend_from_slice(&image.get_pixel(x as u32, y as u32).0);
                    } else {
                        pixels.extend_from_slice(&[35, 35, 35, 255]); // 超出屏幕的像素使用深灰色填充
                    }
                }
            }

            let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&pixels, SIZE, SIZE);
            overlay.set_magnifier_image(Image::from_rgba8(buffer));
            overlay.set_magnifier_ready(true);
        });

        // 复制颜色值
        let color_clipboard = session.clipboard.clone();
        let color_overlay = overlay.as_weak();
        overlay.on_copy_color(move |value| {
            let result = color_clipboard.borrow_mut().set_text(value.to_string());
            match result {
                Ok(()) => {
                    if let Some(overlay) = color_overlay.upgrade() {
                        overlay.invoke_finish(3);
                    }
                }
                Err(_e) => debug_log!("复制颜色失败：{_e}"),
            }
        });

        let (owner, weak) = (Rc::downgrade(session), Rc::downgrade(&screen));
        overlay.on_done(move |action, left, top, right, bottom| {
            if let (Some(session), Some(s)) = (owner.upgrade(), weak.upgrade()) {
                s.done(&session, action, [left, top, right, bottom]);
            }
        });
        let o = overlay.as_weak();
        overlay.window().on_close_requested(move || {
            if let Some(overlay) = o.upgrade() {
                overlay.invoke_finish(0);
            }
            slint::CloseRequestResponse::HideWindow
        });
        screen
    }

    fn done(&self, session: &Session, action: i32, bounds: [f32; 4]) {
        if session.busy.get() {
            return;
        }
        if action != 0 && action != 3 {
            match self.export(session, action, bounds) {
                Ok(true) => {}
                Ok(false) => {
                    let _ = self.ui.show();
                    return;
                }
                Err(e) => {
                    match action {
                        2 => notify("保存截图失败", &e.to_string()),
                        5 => notify("打开文字识别失败", &e.to_string()),
                        6 => notify("二维码识别失败", &e.to_string()),
                        _ => debug_log!("操作失败：{e}"),
                    }
                    // 保存或贴图失败时保留原选区和标注。
                    if !matches!(action, 1 | 6) {
                        if !self.ui.window().is_visible() {
                            let _ = self.ui.show();
                        }
                        return;
                    }
                }
            }
        }
        session.close_others(None);
    }

    fn export(&self, session: &Session, action: i32, bounds: [f32; 4]) -> Result<bool> {
        let frame = self.frame.borrow();
        let image = frame.as_ref().ok_or("没有截图")?;
        let [x, y, right, bottom] = pixel_bounds(bounds, image.width(), image.height());
        if right <= x || bottom <= y {
            return Err("选区太小".into());
        }
        let cut = crop_image(image, [x, y, right, bottom]);
        drop(frame);
        match action {
            1 => session
                .clipboard
                .borrow_mut()
                .set_image(arboard::ImageData {
                    width: cut.width() as usize,
                    height: cut.height() as usize,
                    bytes: cut.as_raw().as_slice().into(),
                })?,
            2 => {
                self.ui.hide()?;
                session.busy.set(true);
                let saved = save_image_dialog(&cut);
                session.busy.set(false);
                return saved;
            }
            4 => {
                let origin = self.ui.window().position();
                let pos = slint::PhysicalPosition::new(origin.x + x as i32, origin.y + y as i32);
                let pin = session.pins.prepare(cut)?;
                self.ui.hide()?;
                session.pins.show_new(pin, pos.into())?;
            }
            5 => crate::ocr::open(
                &session.ocr,
                &self.ui,
                [x, y],
                cut,
                session.clipboard.clone(),
            )?,
            6 => qr::copy(cut)?,
            _ => {}
        }
        Ok(true)
    }
}
