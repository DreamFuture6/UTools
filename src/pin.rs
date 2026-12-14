use crate::utils::{focus_window, image_for_ui, notify};
use crate::{PinnedImage, Result};

use serde::{Deserialize, Serialize};
use slint::winit_030::{CustomApplicationHandler, EventResult, WinitWindowAccessor, winit};
use slint::{
    ComponentHandle, Image, PhysicalPosition, PhysicalSize, Timer, TimerMode, WindowPosition,
};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
    rc::{Rc, Weak},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use winit::{
    event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent},
    keyboard::{Key, ModifiersState, NamedKey},
    window::WindowId,
};
use xcap::image::{ImageFormat, RgbaImage};
#[derive(Clone, Serialize, Deserialize)]
struct Record {
    id: String,
    width: u32,
    height: u32,
    zoom: i32,
    opacity: i32,
}

impl Record {
    fn minimum(&self) -> i32 {
        10.max(3000u32.div_ceil(self.width.min(self.height)) as i32)
    }

    fn size(&self) -> PhysicalSize {
        let pixels = |n: u32| ((n as u64 * self.zoom as u64 + 50) / 100) as u32;

        PhysicalSize::new(pixels(self.width).max(1), pixels(self.height).max(1))
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Index {
    closed: Vec<Record>, // 末尾为栈顶
    active: Vec<Record>, // 按打开顺序保存
}

#[derive(Default)]
struct Gate {
    target: Cell<Option<PhysicalSize>>,
    anchor: Cell<Option<PhysicalPosition>>,
    native_id: Cell<Option<WindowId>>,
}

type Gates = Rc<RefCell<HashMap<WindowId, Weak<Gate>>>>;

struct RenderHandler(Gates);

impl CustomApplicationHandler for RenderHandler {
    #[cfg(target_os = "windows")]
    fn device_event(
        &mut self,
        _: &winit::event_loop::ActiveEventLoop,
        _: winit::event::DeviceId,
        event: winit::event::DeviceEvent,
    ) -> EventResult {
        if let winit::event::DeviceEvent::Key(key) = event
            && key.state == ElementState::Released
        {
            crate::settings::editor_key(key.physical_key);
        }
        EventResult::Propagate
    }

    fn window_event(
        &mut self,
        event_loop: &winit::event_loop::ActiveEventLoop,
        id: WindowId,
        _: Option<&winit::window::Window>,
        window: Option<&slint::Window>,
        event: &WindowEvent,
    ) -> EventResult {
        if !matches!(event, WindowEvent::RedrawRequested) {
            return EventResult::Propagate;
        }

        let Some(window) = window else {
            return EventResult::Propagate;
        };

        let drawn_size = window.size();

        // 实际执行软件绘制及提交
        // 此调用不会递归进入 CustomApplicationHandler
        if let Err(_e) = window.dispatch_winit_window_event(event_loop, event) {
            debug_log!("贴图重绘失败：{_e}");
            return EventResult::PreventDefault;
        }

        // 首次绘制过程中，窗口可能刚登记自己的 gate
        let gate = self.0.borrow().get(&id).and_then(Weak::upgrade);

        if let Some(gate) = gate {
            if let Some(target) = gate.target.get() {
                if window.size() == target {
                    if drawn_size == target {
                        gate.target.set(None);
                        gate.anchor.set(None);
                    } else {
                        // 如果绘制内部修正了尺寸，再绘制一帧确认
                        window.request_redraw();
                    }
                }
            }
        }

        // 已经完成默认处理，避免重复绘制
        EventResult::PreventDefault
    }
}

pub struct Manager {
    dir: PathBuf,
    history_limit: Cell<usize>,
    closed: RefCell<Vec<Record>>,
    active: RefCell<Vec<Rc<Pin>>>,
    gates: Gates,
    save_timer: Timer,
}

pub struct Pin {
    ui: PinnedImage,
    record: RefCell<Record>,
    gate: Rc<Gate>,
    gates: Gates,
    modifiers: Cell<ModifiersState>,
    drag: Cell<Option<Drag>>,
    remember: Cell<bool>,
    hint_timer: Timer,
}

#[derive(Clone, Copy)]
struct Drag {
    cursor: (f64, f64),
    origin: (f64, f64),
    logical: bool,
}

fn cursor() -> Result<(f64, f64, bool)> {
    Ok(match pin_native::cursor_position()? {
        WindowPosition::Physical(p) => (p.x as f64, p.y as f64, false),
        WindowPosition::Logical(p) => (p.x as f64, p.y as f64, true),
    })
}

impl Manager {
    pub fn new() -> Result<Rc<Self>> {
        let dir = std::env::current_exe()?
            .parent()
            .ok_or("无法确定程序目录")?
            .join("cache");

        Self::load(dir)
    }

    fn load(dir: PathBuf) -> Result<Rc<Self>> {
        fs::create_dir_all(&dir)?;
        let file = dir.join("pins.json");

        let mut index: Index = if file.exists() {
            serde_json::from_slice(&fs::read(file)?)?
        } else {
            Index::default()
        };

        // 上次退出时仍打开的贴图进入恢复栈
        // 启动时只读取元数据，不解码全部图片
        index.closed.append(&mut index.active);

        let mut seen = HashSet::new();

        index.closed.retain(|r| {
            !r.id.is_empty()
                && r.id.bytes().all(|c| c.is_ascii_digit() || c == b'-')
                && r.width.min(r.height) >= 15
                && dir.join(format!("pin-{}.png", r.id)).is_file()
                && seen.insert(r.id.clone())
        });

        for r in &mut index.closed {
            r.zoom = r.zoom.clamp(r.minimum(), 200);
            r.opacity = r.opacity.clamp(10, 100);
        }

        Ok(Rc::new(Self {
            dir,
            history_limit: Cell::new(usize::MAX),
            closed: RefCell::new(index.closed),
            active: RefCell::new(Vec::new()),
            gates: Rc::new(RefCell::new(HashMap::new())),
            save_timer: Timer::default(),
        }))
    }

    // 必须在创建任何 Slint 窗口前调用
    pub fn install_backend(&self) -> Result<()> {
        let selector = slint::BackendSelector::new()
            .backend_name("winit".into())
            .renderer_name("software".into())
            .with_winit_custom_application_handler(RenderHandler(self.gates.clone()));

        #[cfg(target_os = "linux")]
        let selector = {
            use winit::platform::x11::EventLoopBuilderExtX11;

            let mut builder =
                winit::event_loop::EventLoop::<slint::winit_030::SlintEvent>::with_user_event();

            builder.with_x11();

            selector.with_winit_event_loop_builder(builder)
        };

        selector.select()?;

        Ok(())
    }

    fn path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("pin-{id}.png"))
    }

    pub fn set_history_limit(&self, limit: usize) -> Result<()> {
        let previous = self.history_limit.replace(limit);
        if previous != limit
            && let Err(e) = self.save()
        {
            self.history_limit.set(previous);
            return Err(e);
        }
        Ok(())
    }

    fn save(&self) -> Result<()> {
        self.save_timer.stop();
        let mut closed = self.closed.borrow_mut();
        let excess = closed.len().saturating_sub(self.history_limit.get());
        self.write_index(&Index {
            closed: closed[excess..].to_vec(),
            active: self
                .active
                .borrow()
                .iter()
                .filter(|p| p.remember.get())
                .map(|p| p.record.borrow().clone())
                .collect(),
        })?;
        // 索引写入成功后再移除最早关闭的贴图，保留原有保存失败时的回滚逻辑。
        for record in closed.drain(..excess) {
            if let Err(_e) = fs::remove_file(self.path(&record.id)) {
                debug_log!("删除过期贴图失败：{_e}");
            }
        }
        Ok(())
    }

    fn write_index(&self, index: &Index) -> Result<()> {
        let mut temp = tempfile::NamedTempFile::new_in(&self.dir)?;

        serde_json::to_writer(&mut temp, index)?;
        temp.as_file().sync_all()?;
        temp.persist(self.dir.join("pins.json"))?;

        Ok(())
    }

    fn save_later(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);

        // 连续滚轮只合并保存小型状态文件，不反复写 PNG
        self.save_timer.start(
            TimerMode::SingleShot,
            Duration::from_millis(200),
            move || {
                if let Some(m) = weak.upgrade() {
                    if let Err(_e) = m.save() {
                        debug_log!("保存贴图状态失败：{_e}");
                    }
                }
            },
        );
    }

    // 先准备缓存和隐藏窗口，成功后由 capture 调用 show_new
    pub fn prepare(self: &Rc<Self>, image: RgbaImage) -> Result<Rc<Pin>> {
        if image.width().min(image.height()) < 15 {
            return Err(
                "固定到屏幕要求原图最短边至少 15px，否则无法同时满足 30px 和 200% 限制".into(),
            );
        }

        let id = format!(
            "{}-{}",
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos(),
            std::process::id(),
        );

        let mut record = Record {
            id,
            width: image.width(),
            height: image.height(),
            zoom: 100,
            opacity: 100,
        };

        record.zoom = record.zoom.max(record.minimum());

        let path = self.path(&record.id);

        let mut temp = tempfile::NamedTempFile::new_in(&self.dir)?;

        image.write_to(&mut temp, ImageFormat::Png)?;
        temp.as_file().sync_all()?;
        temp.persist(&path)?;

        match Pin::new(self, record, image) {
            Ok(pin) => Ok(pin),
            Err(_e) => {
                let _ = fs::remove_file(path);
                Err(_e)
            }
        }
    }

    pub fn show_new(&self, pin: Rc<Pin>, position: WindowPosition) -> Result<()> {
        if let Err(_e) = self.show(&pin, position, false) {
            let _ = fs::remove_file(self.path(&pin.record.borrow().id));
            return Err(_e);
        }

        Ok(())
    }

    pub fn reopen(self: &Rc<Self>) -> Result<()> {
        let Some(mut record) = self.closed.borrow().last().cloned() else {
            notify("恢复贴图", "没有可恢复的截图");
            return Ok(());
        };

        let image = xcap::image::open(self.path(&record.id))?.to_rgba8();

        if image.width().min(image.height()) < 15 {
            return Err("缓存图片尺寸无效".into());
        }

        record.width = image.width();
        record.height = image.height();
        record.zoom = record.zoom.clamp(record.minimum(), 200);

        let position = pin_native::cursor_position()?;
        let pin = Pin::new(self, record, image)?;

        self.show(&pin, position, true)
    }

    fn show(&self, pin: &Rc<Pin>, position: WindowPosition, restoring: bool) -> Result<()> {
        if let Err(e) = pin.show(position) {
            pin.dispose();
            return Err(e);
        }
        // 恢复贴图时，窗口显示成功后才移出历史。
        let old = if restoring {
            self.closed.borrow_mut().pop()
        } else {
            None
        };
        self.active.borrow_mut().push(pin.clone());

        if let Err(_e) = self.save() {
            self.active.borrow_mut().pop();
            if let Some(record) = old {
                self.closed.borrow_mut().push(record);
            }
            pin.dispose();
            return Err(_e);
        }

        Ok(())
    }

    fn close(&self, id: &str) -> Result<()> {
        let index = self
            .active
            .borrow()
            .iter()
            .position(|p| p.record.borrow().id == id);

        let Some(index) = index else {
            return Ok(());
        };

        let pin = self.active.borrow_mut().remove(index);

        if pin.remember.get() {
            self.closed.borrow_mut().push(pin.record.borrow().clone());
        }

        if let Err(_e) = self.save() {
            if pin.remember.get() {
                self.closed.borrow_mut().pop();
            }
            self.active.borrow_mut().insert(index, pin);
            return Err(_e);
        }

        pin.dispose();

        Ok(())
    }

    pub fn close_all(&self) -> Result<()> {
        let pins = std::mem::take(&mut *self.active.borrow_mut());

        let old_len = self.closed.borrow().len();

        // 先打开的先关闭，最后打开的最后入栈
        for pin in &pins {
            if pin.remember.get() {
                self.closed.borrow_mut().push(pin.record.borrow().clone());
            }
        }

        if let Err(_e) = self.save() {
            self.closed.borrow_mut().truncate(old_len);
            *self.active.borrow_mut() = pins;
            return Err(_e);
        }

        for pin in pins {
            pin.dispose();
        }

        Ok(())
    }

    pub fn clear_history(&self) -> Result<()> {
        self.write_index(&Index::default())?;

        self.save_timer.stop();
        self.closed.borrow_mut().clear();

        // 当前贴图继续显示，但这些旧图以后关闭时不再进入历史
        for pin in self.active.borrow().iter() {
            pin.remember.set(false);
        }

        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();

            if name.starts_with("pin-") && name.ends_with(".png") && entry.file_type()?.is_file() {
                fs::remove_file(entry.path())?;
            }
        }

        Ok(())
    }

    pub fn bind_callbacks(self: &Rc<Self>, app: &crate::AppTray) {
        let p = self.clone();
        app.on_close_all_request(move || {
            if let Err(_e) = p.close_all() {
                debug_log!("关闭全部贴图失败：{_e}");
            }
        });

        let p = self.clone();
        app.on_reopen_last_pin(move || {
            if let Err(_e) = p.reopen() {
                debug_log!("恢复贴图失败：{_e}");
            }
        });

        let p = self.clone();
        app.on_clear_history_request(move || match p.clear_history() {
            Ok(()) => notify("清除记录", "已清除所有历史截图"),
            Err(_e) => notify("清除记录失败", &_e.to_string()),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_keeps_newest_records_and_images() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let pins = Manager::load(dir.path().into())?;
        for i in 0..16 {
            let id = i.to_string();
            fs::write(pins.path(&id), [])?;
            pins.closed.borrow_mut().push(Record {
                id,
                width: 20,
                height: 20,
                zoom: 100,
                opacity: 100,
            });
        }
        pins.set_history_limit(15)?;
        pins.set_history_limit(10)?;
        assert!(!pins.path("5").exists());
        assert!(pins.path("6").exists());
        let restored = Manager::load(dir.path().into())?;
        let records = restored.closed.borrow();
        assert_eq!(records.len(), 10);
        assert_eq!(records.last().unwrap().id, "15");
        Ok(())
    }
}

impl Pin {
    fn new(manager: &Rc<Manager>, record: Record, image: RgbaImage) -> Result<Rc<Self>> {
        let ui = crate::settings::themed(PinnedImage::new()?);
        ui.set_focused(false);

        ui.set_picture(image_for_ui(&image));

        let pin = Rc::new(Self {
            ui,
            record: RefCell::new(record),
            gate: Rc::new(Gate::default()),
            gates: manager.gates.clone(),
            modifiers: Cell::new(ModifiersState::empty()),
            drag: Cell::new(None),
            remember: Cell::new(true),
            hint_timer: Timer::default(),
        });

        let weak = Rc::downgrade(&pin);
        let owner = Rc::downgrade(manager);

        pin.ui.window().on_winit_window_event(move |window, event| {
            let (Some(pin), Some(manager)) = (weak.upgrade(), owner.upgrade()) else {
                return EventResult::Propagate;
            };

            if let Err(_e) = pin.init_native() {
                debug_log!("初始化贴图窗口失败：{_e}");
            }

            match event {
                WindowEvent::ModifiersChanged(m) => {
                    pin.modifiers.set(m.state());
                }

                WindowEvent::Focused(focused) => {
                    pin.ui.set_focused(*focused);
                    if !focused {
                        pin.modifiers.set(ModifiersState::empty());
                        pin.drag.set(None);
                    }
                }

                WindowEvent::KeyboardInput {
                    event,
                    is_synthetic,
                    ..
                } if event.logical_key == Key::Named(NamedKey::Escape) => {
                    let focused = window.with_winit_window(|w| w.has_focus()).unwrap_or(false);
                    if focused && !*is_synthetic && event.state == ElementState::Released {
                        let id = pin.record.borrow().id.clone();
                        if let Err(_e) = manager.close(&id) {
                            debug_log!("关闭贴图失败：{_e}");
                        }
                    }
                    return EventResult::PreventDefault;
                }

                WindowEvent::MouseWheel { delta, .. } => {
                    let (x, y) = match delta {
                        MouseScrollDelta::LineDelta(x, y) => (*x as f64, *y as f64),

                        MouseScrollDelta::PixelDelta(p) => (p.x, p.y),
                    };

                    let value = if y != 0.0 {
                        y
                    } else if pin.modifiers.get().shift_key() {
                        x
                    } else {
                        0.0
                    };

                    if value != 0.0 {
                        let direction = if value > 0.0 { 1 } else { -1 };

                        if let Err(_e) = pin.adjust(&manager, direction) {
                            debug_log!("调整贴图失败：{_e}");
                        }
                    }

                    return EventResult::PreventDefault;
                }

                WindowEvent::MouseInput {
                    state: ElementState::Pressed,
                    button: MouseButton::Left,
                    ..
                } => {
                    if pin.gate.target.get().is_none() {
                        if let Err(_e) = pin.start_drag() {
                            debug_log!("拖动贴图失败：{_e}");
                        }
                    }

                    return EventResult::PreventDefault;
                }

                WindowEvent::MouseInput {
                    state: ElementState::Released,
                    button: MouseButton::Left,
                    ..
                } => {
                    pin.drag.set(None);

                    return EventResult::PreventDefault;
                }

                WindowEvent::CursorMoved { .. } if pin.drag.get().is_some() => {
                    if let Err(_e) = pin.move_drag() {
                        debug_log!("拖动贴图失败：{_e}");
                    }

                    return EventResult::PreventDefault;
                }

                WindowEvent::ScaleFactorChanged {
                    inner_size_writer, ..
                } => {
                    // 跨不同 DPI 屏幕时保持实际像素尺寸，
                    // 避免 100% 被系统再放大一次
                    let size = pin.record.borrow().size();
                    let mut writer = inner_size_writer.clone();

                    let _ = writer
                        .request_inner_size(winit::dpi::PhysicalSize::new(size.width, size.height));
                }

                WindowEvent::Resized(_) => {
                    if let Some(anchor) = pin.gate.anchor.get() {
                        window.set_position(anchor);
                    }

                    window.request_redraw();
                }

                _ => {}
            }

            EventResult::Propagate
        });

        let weak = Rc::downgrade(&pin);
        let owner = Rc::downgrade(manager);

        pin.ui.window().on_close_requested(move || {
            if let (Some(pin), Some(manager)) = (weak.upgrade(), owner.upgrade()) {
                let id = pin.record.borrow().id.clone();

                if let Err(_e) = manager.close(&id) {
                    debug_log!("关闭贴图失败：{_e}");
                }
            }

            // 隐藏及释放由 manager.close() 完成
            slint::CloseRequestResponse::KeepWindowShown
        });

        Ok(pin)
    }

    fn init_native(&self) -> Result<()> {
        self.ui
            .window()
            .with_winit_window(|w| -> Result<()> {
                if self.gate.native_id.get() != Some(w.id()) {
                    pin_native::prepare(w)?;

                    pin_native::set_opacity(w, self.record.borrow().opacity)?;

                    self.gate.native_id.set(Some(w.id()));

                    self.gates
                        .borrow_mut()
                        .insert(w.id(), Rc::downgrade(&self.gate));
                }

                Ok(())
            })
            .unwrap_or(Ok(()))
    }

    fn show(&self, position: WindowPosition) -> Result<()> {
        let size = self.record.borrow().size();

        self.gate.target.set(Some(size));

        self.ui.window().set_size(size);
        self.ui.window().set_position(position);

        self.ui.show()?;
        self.ui.set_focused(true);
        self.init_native()?;

        // show() 可能更新原生窗口样式，因此显示后再应用一次透明度
        self.ui
            .window()
            .with_winit_window(|w| pin_native::set_opacity(w, self.record.borrow().opacity))
            .transpose()?;

        self.ui.window().request_redraw();

        Ok(())
    }

    fn hint(&self, text: String) {
        self.ui.set_hint(text.into());

        let weak = self.ui.as_weak();

        self.hint_timer.start(
            TimerMode::SingleShot,
            Duration::from_millis(700),
            move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_hint("".into());
                }
            },
        );
    }

    fn start_drag(&self) -> Result<()> {
        let (x, y, logical) = cursor()?;

        let window = self.ui.window();
        let p = window.position();

        let origin = if logical {
            let p = p.to_logical(window.scale_factor());
            (p.x as f64, p.y as f64)
        } else {
            (p.x as f64, p.y as f64)
        };

        self.drag.set(Some(Drag {
            cursor: (x, y),
            origin,
            logical,
        }));

        focus_window(window);

        Ok(())
    }

    fn move_drag(&self) -> Result<()> {
        let Some(drag) = self.drag.get() else {
            return Ok(());
        };

        let (x, y, _) = cursor()?;

        let x = drag.origin.0 + x - drag.cursor.0;
        let y = drag.origin.1 + y - drag.cursor.1;

        let position: WindowPosition = if drag.logical {
            slint::LogicalPosition::new(x as f32, y as f32).into()
        } else {
            PhysicalPosition::new(x.round() as i32, y.round() as i32).into()
        };

        let window = self.ui.window();

        // 不把位置限制在屏幕范围内
        if position.to_physical(window.scale_factor()) != window.position() {
            window.set_position(position);
        }

        Ok(())
    }

    fn adjust(&self, manager: &Rc<Manager>, direction: i32) -> Result<()> {
        // 绘制或拖动期间不响应调整
        if self.gate.target.get().is_some() || self.drag.get().is_some() {
            return Ok(());
        }

        let mods = self.modifiers.get();
        let step = direction * if mods.shift_key() { 1 } else { 5 };

        if mods.control_key() {
            // 调整不透明度
            let old = self.record.borrow().opacity;
            let next = (old + step).clamp(10, 100);

            // 已达到上限或下限，仅刷新提示
            if old == next {
                self.hint(format!("透明度：{next}%"));
                return Ok(());
            }

            // 原生窗口设置成功后再更新记录
            self.ui
                .window()
                .with_winit_window(|w| pin_native::set_opacity(w, next))
                .ok_or("贴图原生窗口尚未就绪")??;

            self.record.borrow_mut().opacity = next;
            self.hint(format!("透明度：{next}%"));
        } else {
            // 调整缩放比例
            let (old, next) = {
                let r = self.record.borrow();
                (r.zoom, (r.zoom + step).clamp(r.minimum(), 200))
            };

            // 已达到上限或下限，仅刷新提示
            if old == next {
                self.hint(format!("缩放：{next}%"));
                return Ok(());
            }

            let size = {
                let mut r = self.record.borrow_mut();
                r.zoom = next;
                r.size()
            };

            let window = self.ui.window();

            // 锁定下一次缩放，等待重绘完成
            self.gate.target.set(Some(size));
            self.hint(format!("缩放：{next}%"));

            // 只有物理像素尺寸发生变化时才调整窗口
            if window.size() != size {
                let anchor = window.position();
                self.gate.anchor.set(Some(anchor));
                window.set_size(size);
                window.set_position(anchor);
            }

            window.request_redraw();
        }

        // 只有百分比实际发生变化时才保存状态
        manager.save_later();

        Ok(())
    }

    fn dispose(&self) {
        self.hint_timer.stop();

        if let Some(id) = self.gate.native_id.take() {
            self.gates.borrow_mut().remove(&id);
        }

        let _ = self.ui.hide();

        // 清空图像，并在活动列表移除后释放整个窗口
        self.ui.set_picture(Image::default());
    }
}

// 原生窗口接口
mod pin_native {
    use crate::Result;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::winit_030::winit::window::Window;

    // ---------- Windows ----------

    #[cfg(target_os = "windows")]
    pub fn cursor_position() -> Result<slint::WindowPosition> {
        use windows_sys::Win32::{Foundation::POINT, UI::WindowsAndMessaging::GetCursorPos};
        let mut point = POINT { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut point) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(slint::PhysicalPosition::new(point.x, point.y).into())
    }

    #[cfg(target_os = "windows")]
    pub fn prepare(window: &Window) -> Result<()> {
        crate::utils::prepare_tool_window(window);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    pub fn set_opacity(window: &Window, percent: i32) -> Result<()> {
        use windows_sys::Win32::{
            Foundation::{GetLastError, SetLastError},
            UI::WindowsAndMessaging::{
                GWL_EXSTYLE, GetWindowLongPtrW, LWA_ALPHA, SetLayeredWindowAttributes,
                SetWindowLongPtrW, WS_EX_LAYERED,
            },
        };

        let hwnd = crate::utils::win32_handle(window)?.0;
        let alpha = ((percent.clamp(10, 100) * 255 + 50) / 100) as u8;

        unsafe {
            SetLastError(0);

            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as isize;

            if style == 0 && GetLastError() != 0 {
                return Err(std::io::Error::last_os_error().into());
            }

            if style & WS_EX_LAYERED as isize == 0 {
                SetLastError(0);

                if SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (style | WS_EX_LAYERED as isize) as _) == 0
                    && GetLastError() != 0
                {
                    return Err(std::io::Error::last_os_error().into());
                }
            }

            if SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA) == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        }

        Ok(())
    }

    // ---------- Linux / X11 ----------

    #[cfg(target_os = "linux")]
    mod x11 {
        use super::*;

        use std::cell::RefCell;

        use x11rb::{
            connection::Connection,
            protocol::xproto::{AtomEnum, ConnectionExt, PropMode},
            rust_connection::RustConnection,
            wrapper::ConnectionExt as _,
        };

        struct State {
            connection: RustConnection,
            opacity_atom: u32,
        }

        thread_local! {
            static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
        }

        fn with_connection<T>(f: impl FnOnce(&State) -> Result<T>) -> Result<T> {
            STATE.with(|cell| {
                let mut state = cell.borrow_mut();

                if state.is_none() {
                    let (connection, _) = x11rb::connect(None)?;

                    let opacity_atom = connection
                        .intern_atom(false, b"_NET_WM_WINDOW_OPACITY")?
                        .reply()?
                        .atom;

                    *state = Some(State {
                        connection,
                        opacity_atom,
                    });
                }

                f(state.as_ref().unwrap())
            })
        }

        pub fn cursor_position() -> Result<slint::WindowPosition> {
            with_connection(|state| {
                for screen in &state.connection.setup().roots {
                    let point = state.connection.query_pointer(screen.root)?.reply()?;

                    if point.same_screen {
                        return Ok(slint::PhysicalPosition::new(
                            point.root_x.into(),
                            point.root_y.into(),
                        )
                        .into());
                    }
                }

                Err("无法读取 X11 鼠标位置".into())
            })
        }

        pub fn set_opacity(window: &Window, percent: i32) -> Result<()> {
            let xid = match window.window_handle()?.as_raw() {
                RawWindowHandle::Xlib(handle) => u32::try_from(handle.window)?,
                RawWindowHandle::Xcb(handle) => handle.window.get(),
                _ => {
                    return Err(
                        "当前贴图功能需要 X11；Wayland 不提供任意窗口定位及此透明度接口".into(),
                    );
                }
            };

            with_connection(|state| {
                let alpha = ((percent.clamp(10, 100) as u64 * u32::MAX as u64 + 50) / 100) as u32;

                state
                    .connection
                    .change_property32(
                        PropMode::REPLACE,
                        xid,
                        state.opacity_atom,
                        AtomEnum::CARDINAL,
                        &[alpha],
                    )?
                    .check()?;

                state.connection.flush()?;

                Ok(())
            })
        }
    }

    #[cfg(target_os = "linux")]
    pub use x11::{cursor_position, set_opacity};

    #[cfg(target_os = "linux")]
    pub fn prepare(_: &Window) -> Result<()> {
        Ok(())
    }

    // ---------- macOS ----------

    #[cfg(target_os = "macos")]
    pub fn cursor_position() -> Result<slint::WindowPosition> {
        use std::ffi::c_void;

        #[repr(C)]
        struct Point {
            x: f64,
            y: f64,
        }

        #[link(name = "CoreGraphics", kind = "framework")]
        unsafe extern "C" {
            fn CGEventCreate(source: *const c_void) -> *const c_void;
            fn CGEventGetLocation(event: *const c_void) -> Point;
        }

        #[link(name = "CoreFoundation", kind = "framework")]
        unsafe extern "C" {
            fn CFRelease(value: *const c_void);
        }

        // Quartz 返回逻辑坐标，不能直接当成 Retina 物理像素
        let point = unsafe {
            let event = CGEventCreate(std::ptr::null());

            if event.is_null() {
                return Err("无法读取 macOS 鼠标位置".into());
            }

            let point = CGEventGetLocation(event);
            CFRelease(event);

            point
        };

        Ok(slint::LogicalPosition::new(point.x as f32, point.y as f32).into())
    }

    #[cfg(target_os = "macos")]
    pub fn prepare(window: &Window) -> Result<()> {
        let RawWindowHandle::AppKit(handle) = window.window_handle()?.as_raw() else {
            return Err("贴图没有 AppKit 窗口句柄".into());
        };

        // 从 Slint 主线程调用，原生窗口在调用期间保持存活
        let view = unsafe { handle.ns_view.cast::<objc2_app_kit::NSView>().as_ref() };

        let ns_window = view.window().ok_or("贴图尚未关联 NSWindow")?;

        ns_window.setHasShadow(false);

        Ok(())
    }

    #[cfg(target_os = "macos")]
    pub fn set_opacity(window: &Window, percent: i32) -> Result<()> {
        let RawWindowHandle::AppKit(handle) = window.window_handle()?.as_raw() else {
            return Err("贴图没有 AppKit 窗口句柄".into());
        };

        let view = unsafe { handle.ns_view.cast::<objc2_app_kit::NSView>().as_ref() };

        let ns_window = view.window().ok_or("贴图尚未关联 NSWindow")?;

        ns_window.setAlphaValue(percent.clamp(10, 100) as f64 / 100.0);

        Ok(())
    }

    // ---------- 其他平台 ----------

    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos",)))]
    pub fn cursor_position() -> Result<slint::WindowPosition> {
        Err("当前平台未实现贴图鼠标定位".into())
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos",)))]
    pub fn prepare(_: &Window) -> Result<()> {
        Err("当前平台未实现贴图窗口".into())
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos",)))]
    pub fn set_opacity(_: &Window, _: i32) -> Result<()> {
        Err("当前平台未实现贴图透明度".into())
    }
}
