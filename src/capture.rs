use crate::annotation::{self, Editor};
use crate::utils::{capture_bounds, crop_image, image_for_ui, model, notify, save_image_dialog};
use crate::{AppTray, Capture, Result};

use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use xcap::Monitor;

mod qr;
#[cfg(windows)]
mod snap;

struct Screen {
    ui: Capture,
    editor: Rc<RefCell<Option<Editor>>>,
    id: Cell<u32>,
}

struct Session {
    screens: RefCell<Vec<Rc<Screen>>>,
    pins: Rc<crate::pin::Manager>,
    clipboard: Rc<RefCell<arboard::Clipboard>>,
    scroll: Rc<crate::scroll::Active>,
    #[cfg(windows)]
    recorder: Rc<crate::record::Recorder>,
    ocr: Rc<RefCell<Option<crate::OcrWindow>>>,
    busy: Cell<bool>,
    #[cfg(windows)]
    selection: Cell<Option<crate::settings::input::Selection>>,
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
        scroll: Rc::default(),
        pins,
        clipboard,
        #[cfg(windows)]
        recorder: Rc::default(),
        ocr: Rc::default(),
        busy: Cell::default(),
        #[cfg(windows)]
        selection: Cell::default(),
    });
    bind(primary);
    session
        .screens
        .borrow_mut()
        .push(Screen::new(primary.clone_strong(), &session));
    let bind = Rc::new(bind);
    #[cfg(windows)]
    {
        let recorder = session.recorder.clone();
        app.set_audio_supported(true);
        app.on_open_audio(move || {
            let recorder = recorder.clone();
            if let Err(e) = slint::spawn_local(async move {
                if let Err(e) = recorder.open_audio().await {
                    notify("无法打开录音窗口", &e.to_string());
                }
            }) {
                notify("无法打开录音窗口", &e.to_string());
            }
        });
    }
    app.on_capture(move |quick| {
        if session.busy.get()
            || session
                .screens
                .borrow()
                .iter()
                .any(|s| s.ui.window().is_visible())
            || session.scroll.borrow().is_some()
            || session.ocr.borrow().is_some()
        {
            return;
        }
        #[cfg(windows)]
        if session.recorder.is_active() {
            return;
        }

        session.busy.set(true);
        #[cfg(windows)]
        let selection = crate::settings::input::Selection::begin();
        let (s, bind) = (session.clone(), bind.clone());
        if let Err(e) = slint::spawn_local(async move {
            #[cfg(windows)]
            s.selection.set(Some(selection));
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
                ui.set_show_guides(primary.ui.get_show_guides());
                ui.set_show_magnifier(primary.ui.get_show_magnifier());
                ui.set_snap_mode(primary.ui.get_snap_mode());
                ui.set_shortcuts(primary.ui.get_shortcuts());
                ui.set_scroll_level(primary.ui.get_scroll_level());
                ui.set_scroll_limit(primary.ui.get_scroll_limit());
                ui.set_scroll_preview_fps(primary.ui.get_scroll_preview_fps());
                let screen = Screen::new(ui, self);
                self.screens.borrow_mut().push(screen.clone());
                screen
            };
            let overlay = &screen.ui;
            let window = overlay.window();
            window.winit_window().await?;
            let (x, y) = (monitor.x()?, monitor.y()?);
            let (width, height) = (monitor.width()?, monitor.height()?);
            #[cfg(windows)]
            {
                use windows_sys::Win32::{Foundation::POINT, Graphics::Gdi::*};
                window.with_winit_window(crate::utils::prepare_tool_window);
                let pt = POINT { x, y };
                if let Some(picker) = &picker {
                    picker.bind(overlay, x, y, width, height);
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
            // macOS 的 Monitor 坐标以点表示，其余平台使用物理像素。
            #[cfg(target_os = "macos")]
            {
                window.set_position(slint::LogicalPosition::new(x as f32, y as f32));
                window.set_size(slint::LogicalSize::new(width as f32, height as f32));
            }
            #[cfg(not(target_os = "macos"))]
            {
                window.set_position(slint::PhysicalPosition::new(x, y));
                window.set_size(slint::PhysicalSize::new(width, height));
            }

            screen.id.set(monitor.id()?);
            overlay.set_quick(quick);
            overlay.invoke_reset();
            #[cfg(windows)]
            let image = match crate::record_native::hdr::HdrCapture::open(
                (x, y),
                (width, height),
                [0, 0, width, height],
            ) {
                Some(source) => source.current_frame()?,
                None => monitor.capture_image()?,
            };
            #[cfg(not(windows))]
            let image = monitor.capture_image()?;
            overlay.set_snapshot(image_for_ui(&image));
            screen.editor.replace(Some(Editor::new(image)));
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
            s.ui.set_magnifier_image(Image::default());
            s.editor.take();
            s.ui.invoke_reset_edit();
            true
        });
        #[cfg(windows)]
        if keep.is_none() {
            self.selection.take();
        }
    }
}

impl Screen {
    fn new(ui: Capture, session: &Rc<Session>) -> Rc<Self> {
        let screen = Rc::new(Self {
            editor: annotation::install(&ui),
            ui,
            id: Cell::default(),
        });
        let overlay = &screen.ui;
        overlay.on_fonts(|| {
            let mut fonts: Vec<_> = slint::fontique_012::shared_collection()
                .family_names()
                .map(str::to_owned)
                .collect();
            fonts.sort_by_key(|name| name.to_lowercase());
            fonts.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
            fonts.insert(0, "默认字体".into());
            model(fonts.into_iter().map(Into::into))
        });
        let (owner, weak) = (Rc::downgrade(session), Rc::downgrade(&screen));
        overlay.on_selected_screen(move || {
            if let (Some(session), Some(s)) = (owner.upgrade(), weak.upgrade()) {
                session.close_others(Some(&s));
            }
        });
        let (owner, weak) = (Rc::downgrade(session), Rc::downgrade(&screen));
        // 长截图和录制均在窗口就绪后才交接选区，启动失败时保留截图和标注。
        let launch = move |record: Option<bool>| {
            let (Some(session), Some(s)) = (owner.upgrade(), weak.upgrade()) else {
                return;
            };
            let Some(original) = s.editor.borrow().as_ref().map(|e| e.original.clone()) else {
                return;
            };
            let title = match record {
                None => "无法开始长截图",
                Some(true) => "无法打开录音窗口",
                Some(false) => "无法开始录屏",
            };
            if session.busy.replace(true) {
                return;
            }
            let active = session.clone();
            if let Err(e) = slint::spawn_local(async move {
                let result = match record {
                    #[cfg(windows)]
                    Some(true) => session.recorder.open_audio().await,
                    #[cfg(windows)]
                    Some(false) => session.recorder.start(&s.ui, original.dimensions()).await,
                    _ => {
                        crate::scroll::Manager::start(
                            &session.scroll,
                            session.pins.clone(),
                            session.clipboard.clone(),
                            &s.ui,
                            s.id.get(),
                            &original,
                        )
                        .await
                    }
                };
                session.busy.set(false);
                match result {
                    Ok(()) => session.close_others(None),
                    Err(e) => notify(title, &e.to_string()),
                }
            }) {
                active.busy.set(false);
                notify(title, &e.to_string());
            }
        };
        #[cfg(windows)]
        {
            overlay.set_record_supported(true);
            let launch = launch.clone();
            overlay.on_record_request(move |audio| launch(Some(audio)));
        }
        overlay.on_scroll_request(move || launch(None));
        // 放大镜：从冻结截图中读取局部像素
        let weak = Rc::downgrade(&screen);
        overlay.on_sample_pixel(move |u, v| {
            let Some(s) = weak.upgrade() else { return };
            let overlay = &s.ui;
            let editor = s.editor.borrow();
            let Some(editor) = editor.as_ref() else {
                return;
            };
            let image = &editor.frame;
            let (w, h) = image.dimensions();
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

            // 直接把可见行复制到放大镜缓冲区，屏幕外保留深灰色。
            const SIZE: u32 = 15;
            const HALF: u32 = SIZE / 2;
            let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(SIZE, SIZE);
            buffer
                .make_mut_slice()
                .fill(Rgba8Pixel::new(35, 35, 35, 255));
            let left = px.saturating_sub(HALF);
            let top = py.saturating_sub(HALF);
            let width = ((px + HALF + 1).min(w) - left) as usize * 4;
            let offset = HALF.saturating_sub(py) * SIZE + HALF.saturating_sub(px);
            let dst = &mut buffer.make_mut_bytes()[offset as usize * 4..];
            for (row, y) in dst.chunks_mut(SIZE as usize * 4).zip(top..h) {
                let start = (y as usize * w as usize + left as usize) * 4;
                row[..width].copy_from_slice(&image.as_raw()[start..start + width]);
            }
            overlay.set_magnifier_image(Image::from_rgba8(buffer));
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
        overlay.on_done(move |action| {
            if let (Some(session), Some(s)) = (owner.upgrade(), weak.upgrade()) {
                s.done(&session, action);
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

    fn done(&self, session: &Session, action: i32) {
        if session.busy.get() {
            return;
        }
        if action != 0
            && action != 3
            && let Err(e) = self.export(session, action)
        {
            match action {
                2 => notify("保存截图失败", &e.to_string()),
                5 => notify("打开文字识别失败", &e.to_string()),
                6 => notify("二维码识别失败", &e.to_string()),
                _ => debug_log!("操作失败：{e}"),
            }
            // 保存或贴图失败时保留原选区和标注。
            if !self.ui.get_quick() && !matches!(action, 1 | 6) {
                if !self.ui.window().is_visible() {
                    let _ = self.ui.show();
                }
                return;
            }
        }
        session.close_others(None);
    }

    fn export(&self, session: &Session, action: i32) -> Result<()> {
        let editor = self.editor.borrow();
        let image = &editor.as_ref().ok_or("没有截图")?.frame;
        let [x, y, right, bottom] = capture_bounds(&self.ui, image.dimensions());
        if right <= x || bottom <= y {
            return Err("选区太小".into());
        }
        let cut = crop_image(image, [x, y, right, bottom]);
        drop(editor);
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
        Ok(())
    }
}

#[cfg(test)]
#[path = "capture/tests/capture.rs"]
mod tests;
