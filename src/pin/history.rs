use super::*;
use crate::{HistoryItem, PinHistory, settings, utils};
use slint::{Model, SharedString};
use std::{cmp::Reverse, sync::mpsc, thread};

fn timestamp(id: &str) -> i64 {
    id.split('-')
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or_default()
}

// 窗口只持有当前视口附近的缩略图。串行解码，每张图开始前丢弃过时的滚动请求。
fn bind_tiles(ui: &PinHistory, dir: PathBuf) -> Result<()> {
    let (send, receive) = mpsc::channel::<std::vec::IntoIter<SharedString>>();
    let target = ui.as_weak();
    thread::Builder::new()
        .name("pin-thumbnails".into())
        .spawn(move || {
            while let Ok(mut jobs) = receive.recv() {
                while let Some(id) = jobs.next() {
                    match receive.try_recv() {
                        Ok(new) => {
                            jobs = new;
                            continue;
                        }
                        Err(mpsc::TryRecvError::Disconnected) => return,
                        Err(mpsc::TryRecvError::Empty) => {}
                    }
                    let Ok(image) = load_image(&dir, &id) else {
                        continue;
                    };
                    let (w, h) = image.dimensions();
                    let scale = 320. / f64::from(w.max(h));
                    let fit = |n: u32| (f64::from(n) * scale).round().max(1.) as u32;
                    let thumb = image::imageops::thumbnail(&image, fit(w), fit(h));
                    let posted = target.upgrade_in_event_loop(move |ui| {
                        let tiles = ui.get_tiles();
                        let visible = tiles.iter().enumerate().find(|(_, t)| t.id == id);
                        if let Some((i, mut item)) = visible {
                            item.picture = image_for_ui(&thumb);
                            tiles.set_row_data(i, item);
                        }
                    });
                    if posted.is_err() {
                        return;
                    }
                }
            }
        })?;

    let weak = ui.as_weak();
    ui.on_refresh(move || {
        let Some(ui) = weak.upgrade() else { return };
        let ids = ui.get_ids();
        let old = ui.get_tiles();
        let range = ui.get_first()..ui.get_last();
        let mut jobs = Vec::new();
        let tiles = utils::model(range.filter_map(|i| {
            let id = ids.row_data(i as usize)?;
            let ready = old
                .iter()
                .find(|t| t.id == id && t.picture.size().width > 0);
            if let Some(tile) = ready {
                return Some(tile);
            }
            jobs.push(id.clone());
            let date = chrono::DateTime::from_timestamp_nanos(timestamp(&id))
                .with_timezone(&chrono::Local);
            Some(HistoryItem {
                id,
                taken: date.format("%Y-%m-%d %H:%M:%S").to_string().into(),
                picture: Image::default(),
            })
        }));
        ui.set_tiles(tiles);
        let _ = send.send(jobs.into_iter());
    });
    Ok(())
}

impl Manager {
    pub(super) fn refresh_history(&self) {
        let Some(ui) = self.history.borrow().upgrade() else {
            return;
        };
        let closed = self.closed.borrow();
        let active = self.active.borrow();
        let records = closed
            .iter()
            .chain(active.iter().filter_map(|p| p.remembered()));
        // 缩放、透明度、恢复或关闭贴图都不会改变总数，无需重新排序。
        if records.clone().count() == ui.get_ids().row_count() {
            return;
        }
        let mut ids: Vec<_> = records.map(|r| r.id.as_str()).collect();
        ids.sort_by_key(|id| Reverse(timestamp(id)));
        ui.set_ids(utils::model(ids.into_iter().map(SharedString::from)));
    }

    pub(super) fn show_history(self: &Rc<Self>) -> Result<()> {
        if let Some(ui) = self.history.borrow().upgrade() {
            ui.window().set_minimized(false);
            focus_window(ui.window());
            return Ok(());
        }
        let ui = settings::themed(PinHistory::new()?);
        bind_tiles(&ui, self.dir.clone())?;
        self.history.replace(ui.as_weak());
        self.refresh_history();
        let (pins, weak) = (self.clone(), ui.as_weak());
        ui.on_action(move |id, action| {
            let Some(ui) = weak.upgrade() else { return };
            if let Err(e) = pins.history_action(&ui, &id, action) {
                notify("贴图操作失败", &e.to_string());
            }
        });
        slint::spawn_local(async move {
            if let Err(e) = settings::show_window(&ui).await {
                notify("打开历史贴图失败", &e.to_string());
                return;
            }
            #[cfg(windows)]
            ui.window().with_winit_window(|w| {
                use winit::window::WindowButtons;
                w.set_enabled_buttons(WindowButtons::CLOSE | WindowButtons::MINIMIZE);
                if let Ok(hwnd) = utils::win32_handle(w) {
                    utils::mark_window(hwnd, utils::IGNORE_RESIZE);
                }
            });
        })?;
        Ok(())
    }

    fn closed_index(&self, id: &str) -> Option<usize> {
        self.closed.borrow().iter().position(|r| r.id == id)
    }

    fn active_pin(&self, id: &str) -> Option<Rc<Pin>> {
        let pins = self.active.borrow();
        pins.iter().find(|p| p.record.id == id).cloned()
    }

    fn history_action(self: &Rc<Self>, ui: &PinHistory, id: &str, action: i32) -> Result<()> {
        match action {
            0 => ui.set_preview(image_for_ui(&load_image(&self.dir, id)?)),
            1 => {
                if let Some(index) = self.closed_index(id) {
                    self.restore(index)?;
                } else if let Some(pin) = self.active_pin(id) {
                    pin.ui.window().set_minimized(false);
                    focus_window(pin.ui.window());
                }
            }
            2 => utils::save_image_dialog(&load_image(&self.dir, id)?)?,
            3 => {
                let (pins, id) = (self.clone(), id.to_owned());
                settings::prompt(
                    Some(ui),
                    "删除贴图",
                    "确定删除这条贴图记录？",
                    "删除",
                    true,
                    move || {
                        if let Err(e) = pins.delete_record(&id) {
                            notify("删除记录失败", &e.to_string());
                        }
                    },
                );
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn delete_record(&self, id: &str) -> Result<()> {
        if let Some(index) = self.closed_index(id) {
            let record = self.closed.borrow_mut().remove(index);
            self.save()
                .inspect_err(|_| self.closed.borrow_mut().insert(index, record))?;
        } else if let Some(pin) = self.active_pin(id).filter(|p| p.remember.get()) {
            pin.remember.set(false);
            self.save().inspect_err(|_| pin.remember.set(true))?;
        } else {
            return Ok(());
        }
        fs::remove_file(pin_path(&self.dir, id))?;
        Ok(())
    }
}

#[test]
fn history_loads_only_nearby_thumbnails() -> Result<()> {
    use slint::platform::{
        self, Platform, PlatformError, WindowAdapter, WindowEvent, software_renderer::*,
    };
    use slint::{EventLoopError, LogicalPosition};
    type Work = Box<dyn FnOnce() + Send>;
    #[derive(Clone)]
    struct Offscreen(mpsc::Sender<Work>);
    impl platform::EventLoopProxy for Offscreen {
        fn quit_event_loop(&self) -> std::result::Result<(), EventLoopError> {
            Ok(())
        }
        fn invoke_from_event_loop(&self, f: Work) -> std::result::Result<(), EventLoopError> {
            self.0
                .send(f)
                .map_err(|_| EventLoopError::EventLoopTerminated)
        }
    }
    impl Platform for Offscreen {
        fn create_window_adapter(
            &self,
        ) -> std::result::Result<Rc<dyn WindowAdapter>, PlatformError> {
            Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
        }
        fn new_event_loop_proxy(&self) -> Option<Box<dyn platform::EventLoopProxy>> {
            Some(Box::new(self.clone()))
        }
    }
    let (send, receive) = mpsc::channel();
    platform::set_platform(Box::new(Offscreen(send)))?;
    let tmp = tempfile::tempdir()?;
    let pins = Manager::load(tmp.path().into())?;
    let ui = PinHistory::new()?;
    pins.history.replace(ui.as_weak());
    bind_tiles(&ui, pins.dir.clone())?;
    let mut out = std::io::Cursor::new(vec![]);
    RgbaImage::from_pixel(160, 90, image::Rgba([10, 201, 56, 255]))
        .write_to(&mut out, ImageFormat::Png)?;
    for i in 0..200i64 {
        let id = format!("{}-123", 1797660000000000000i64 + i * 1000000000);
        fs::write(pin_path(&pins.dir, &id), out.get_ref())?;
        pins.closed.borrow_mut().push(Record {
            id,
            width: 160,
            height: 90,
            zoom: Cell::new(100),
            opacity: Cell::new(100),
        });
    }
    pins.closed.borrow_mut().swap(0, 199);
    pins.refresh_history();
    assert_eq!(
        pins.closed.borrow().last().unwrap().id,
        "1797660000000000000-123"
    );
    ui.show()?;
    let window = ui.window();
    const NEWEST: &str = "1797660199000000000-123";
    let first_id = || ui.get_tiles().row_data(0).unwrap().id;
    let render = || -> Result<()> {
        platform::update_timers_and_animations();
        let tiles = ui.get_tiles();
        while tiles.iter().any(|item| item.picture.size().width == 0) {
            receive.recv_timeout(Duration::from_secs(4))?();
            platform::update_timers_and_animations();
        }
        assert!(tiles.row_count() <= 21);
        assert!(tiles.iter().all(|item| item.picture.size().width <= 320));
        Ok(())
    };
    for rows in [2, 5, 3] {
        window.set_size(PhysicalSize::new(508, rows * 182 + 8));
        render()?;
        assert_eq!(ui.get_tiles().row_count(), (rows as usize + 1) * 3);
    }
    assert_eq!(first_id(), NEWEST);
    let clicks = Rc::new(RefCell::new(Vec::new()));
    let record = clicks.clone();
    ui.on_action(move |id, action| {
        assert_eq!(id, NEWEST);
        record.borrow_mut().push(action);
    });
    let position = LogicalPosition::new(88., 88.);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    let button = platform::PointerEventButton::Left;
    let click = |x, y| {
        let position = LogicalPosition::new(x, y);
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
    };
    for x in [36., 70., 104., 138.] {
        click(x, 86.);
    }
    assert_eq!(*clicks.borrow(), [0, 1, 2, 3]);
    pins.history_action(&ui, NEWEST, 0)?;
    let edges = || -> Result<(usize, usize)> {
        platform::update_timers_and_animations();
        let shot = window.take_snapshot()?;
        let row = &shot.as_slice()[277 * 508..278 * 508];
        let green = |p: &slint::Rgba8Pixel| p.g > 190 && p.r < 20;
        Ok((
            row.iter().position(green).unwrap(),
            row.iter().rposition(green).unwrap(),
        ))
    };
    assert_eq!(edges()?, (54, 453));
    click(440., 28.);
    assert_eq!(edges()?, (174, 333));
    let anchor = LogicalPosition::new(220., 277.);
    window.dispatch_event(WindowEvent::PointerMoved { position: anchor });
    let scroll = |position, delta_y| {
        window.dispatch_event(WindowEvent::PointerScrolled {
            position,
            delta_x: 0.,
            delta_y,
        });
    };
    for _ in 0..8 {
        scroll(anchor, 120.);
    }
    assert_eq!(edges()?, (105, 504));
    assert_eq!(ui.get_first(), 0);
    click(480., 28.);
    assert_eq!(ui.get_preview().size().width, 0);
    platform::update_timers_and_animations();
    pins.history_action(&ui, NEWEST, 0)?;
    assert_eq!(edges()?, (54, 453));
    window.dispatch_event(WindowEvent::KeyPressed {
        text: slint::platform::Key::Escape.into(),
    });
    assert_eq!(ui.get_preview().size().width, 0);
    // 删除首图时首尾位置都不变，列表仍须更新。
    pins.delete_record(NEWEST)?;
    render()?;
    assert_eq!(first_id(), "1797660198000000000-123");
    for delta_y in [-365., -622., -870., -1041., -759., -16000.] {
        scroll(position, delta_y);
        platform::update_timers_and_animations();
    }
    render()?;
    assert_eq!(ui.get_last(), 199);
    assert!(ui.get_tiles().row_count() > 0);
    for _ in 0..12 {
        let id = first_id();
        pins.delete_record(&id)?;
        platform::update_timers_and_animations();
        assert!(!pin_path(&pins.dir, &id).exists());
        assert!(!ui.get_tiles().iter().any(|item| item.id == id));
    }
    render()?;
    assert_eq!(ui.get_last(), 187);
    let pin = pins.prepare(RgbaImage::new(48, 32))?;
    let path = pin_path(&pins.dir, &pin.record.id);
    pins.active.borrow_mut().push(pin.clone());
    pins.clear_history()?;
    assert!(path.is_file());
    assert_eq!(ui.get_ids().row_count(), 1);
    pins.close(&pin, false)?;
    assert_eq!(
        Manager::load(tmp.path().into())?.closed.borrow()[0].id,
        pin.record.id
    );
    pins.clear_history()?;
    assert!(!path.exists());
    render()?;
    assert_eq!(ui.get_tiles().row_count(), 0);
    // 竖图的取整、颜色和透明度应与原来的通用缩略图算法一致。
    let image = RgbaImage::from_fn(53, 647, |x, y| {
        image::Rgba([x as u8, y as u8, 80, (x + y) as u8])
    });
    let pin = pins.prepare(image.clone())?;
    pins.active.borrow_mut().push(pin.clone());
    pins.save()?;
    render()?;
    let item = ui.get_tiles().row_data(0).unwrap();
    let thumb = item.picture.to_rgba8().unwrap();
    let expected = image::DynamicImage::from(image)
        .thumbnail(320, 320)
        .into_rgba8();
    assert_eq!((thumb.width(), thumb.height()), expected.dimensions());
    assert!(thumb.as_bytes() == expected.as_raw());
    // 单条删除只移除记录，仍打开的贴图在关闭时不会重新入栈。
    pins.delete_record(&pin.record.id)?;
    assert_eq!(pins.active.borrow().len(), 1);
    pins.close(&pin, false)?;
    assert!(pins.closed.borrow().is_empty());
    ui.hide()?;
    drop(ui);
    assert!(pins.history.borrow().upgrade().is_none());
    Ok(())
}
