const BORDER: f32 = 3.0;
const GAP: f32 = 8.0;
const TOOLBAR_HEIGHT: f32 = 40.0;
const TOOLBAR_SPACE: f32 = TOOLBAR_HEIGHT + GAP;

use crate::scroll_native::{Source, configure_window};
use crate::utils::{
    capture_bounds, crop_image, focus_window, image_for_ui, save_image_dialog, screen_position,
};
use crate::{Capture, Result, ScrollOverlay, ScrollToolbar, ToolMenu};

use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use slint::{ComponentHandle, Image, PhysicalPosition, Timer, TimerMode};

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::mpsc::{self, Receiver, Sender, SyncSender},
    time::{Duration, Instant},
};

use xcap::image::RgbaImage;

use self::stitch::Stitcher;

enum Command {
    Toggle,
    Axis(bool),
    Crop(bool),
    Export(i32),
    Reset,
}

struct View {
    preview: Option<RgbaImage>,
    width: u32,
    height: u32,
    position: u32,
    span: u32,
    horizontal: bool,
    running: bool,
    matched: bool,
}

enum Reply {
    View(View),
    Export(i32, RgbaImage),
    Error,
}

struct Session {
    tx: Sender<Command>,
    rx: Receiver<Reply>,
    origin: PhysicalPosition,
    scale: f32,
    area: [f32; 4],
    layout: Layout,
}

#[derive(Clone, Copy)]
struct Layout {
    bar: [f32; 2],
    preview: [f32; 4],
}

pub struct Manager {
    overlay: ScrollOverlay,
    bar: ScrollToolbar,
    menu: ToolMenu,

    pins: Rc<crate::pin::Manager>,
    clipboard: Rc<RefCell<arboard::Clipboard>>,

    session: RefCell<Option<Session>>,
    timer: Timer,
    busy: Cell<bool>,
}

impl Manager {
    pub fn new(
        pins: Rc<crate::pin::Manager>,
        clipboard: Rc<RefCell<arboard::Clipboard>>,
    ) -> Result<Rc<Self>> {
        let m = Rc::new(Self {
            overlay: crate::settings::themed(ScrollOverlay::new()?),
            bar: crate::settings::themed(ScrollToolbar::new()?),
            menu: crate::settings::themed(ToolMenu::new()?),
            pins,
            clipboard,
            session: RefCell::new(None),
            timer: Timer::default(),
            busy: Cell::new(false),
        });

        let weak = Rc::downgrade(&m);
        m.bar.on_action(move |action| {
            if let Some(m) = weak.upgrade() {
                m.action(action);
            }
        });

        let weak = Rc::downgrade(&m);
        m.bar.on_direction_request(move |x, y| {
            if let Some(m) = weak.upgrade() {
                let _ = m.open_menu(x, y);
            }
        });

        let weak = Rc::downgrade(&m);
        m.menu.on_selected(move |index| {
            if let Some(m) = weak.upgrade() {
                let _ = m.menu.hide();
                m.send(Command::Axis(index == 1));
            }
        });

        let weak = Rc::downgrade(&m);
        m.menu.window().on_winit_window_event(move |_, event| {
            if matches!(event, winit::event::WindowEvent::Focused(false)) {
                if let Some(m) = weak.upgrade() {
                    let _ = m.menu.hide();
                }
            }

            EventResult::Propagate
        });

        for window in [m.overlay.window(), m.bar.window()] {
            let weak = Rc::downgrade(&m);

            window.on_close_requested(move || {
                if let Some(m) = weak.upgrade() {
                    m.close();
                }

                slint::CloseRequestResponse::HideWindow
            });
        }

        Ok(m)
    }

    pub fn is_active(&self) -> bool {
        self.session.borrow().is_some()
    }

    pub fn start(self: &Rc<Self>, capture: &Capture, id: u32, original: &RgbaImage) -> Result<()> {
        if self.is_active() {
            return Ok(());
        }

        let screen = original.dimensions();
        let crop = capture_bounds(capture, screen);

        let [x0, y0, x1, y1] = crop;

        if x1.saturating_sub(x0) < 64 || y1.saturating_sub(y0) < 64 {
            return Err("长截图选区的宽、高都至少需要 64 个像素".into());
        }

        let scale = capture.window().scale_factor();
        let size = capture.window().size();

        let sw = size.width as f32 / scale;
        let sh = size.height as f32 / scale;

        // 从取整后的图像边界反算透明孔，避免 DPI 舍入采入遮罩或边框
        let area = [
            x0 as f32 / screen.0 as f32 * sw,
            y0 as f32 / screen.1 as f32 * sh,
            x1 as f32 / screen.0 as f32 * sw,
            y1 as f32 / screen.1 as f32 * sh,
        ];

        // 判断选区上方和下方是否有足够的工具栏空间
        let vertical_space = area[1].max(sh - area[3]) - BORDER;
        let available_width = if vertical_space >= TOOLBAR_SPACE {
            sw
        } else {
            // 全高度选区：使用左右两侧较宽的一侧
            let side_width = area[0].max(sw - area[2]) - BORDER - 2.0 * GAP;
            if side_width < 160. {
                return Err("选区周围没有足够的长截图工具栏空间".into());
            }
            side_width
        };

        self.bar.set_available_width(available_width);
        let layout = place(sw, sh, area, self.bar.get_content_width())?;

        self.overlay
            .window()
            .set_position(capture.window().position());
        self.overlay.window().set_size(size);

        self.overlay.set_region_x(area[0]);
        self.overlay.set_region_y(area[1]);
        self.overlay.set_region_width(area[2] - area[0]);
        self.overlay.set_region_height(area[3] - area[1]);

        self.overlay.set_has_preview(false);
        self.overlay.set_matched(false);
        self.overlay.set_running(true);

        self.bar.set_image_width((x1 - x0) as i32);
        self.bar.set_image_height((y1 - y0) as i32);
        self.bar.set_horizontal(false);
        self.bar.set_running(true);
        self.bar.set_can_crop(false);
        self.bar.set_can_export(false);
        self.bar.set_busy(false);

        self.busy.set(false);

        let (tx, commands) = mpsc::channel();
        let (replies, rx) = mpsc::sync_channel(2);

        *self.session.borrow_mut() = Some(Session {
            tx,
            rx,
            origin: capture.window().position(),
            scale,
            area,
            layout,
        });

        // 用未标注的冻结原图作为拼接基准，避免窗口切换动画混入首帧。
        let first = crop_image(original, crop);
        let level = capture.get_scroll_level() as u8;
        let result = (|| -> Result<()> {
            capture.hide()?;
            self.show_windows()?;

            std::thread::Builder::new()
                .name("scroll-capture".into())
                .spawn(move || {
                    worker(id, screen, crop, first, level, commands, replies);
                })?;

            Ok(())
        })();

        if let Err(_e) = result {
            self.close();
            let _ = capture.show();
            return Err(_e);
        }

        let weak = Rc::downgrade(self);

        self.timer
            .start(TimerMode::Repeated, Duration::from_millis(33), move || {
                if let Some(m) = weak.upgrade() {
                    m.poll();
                }
            });

        Ok(())
    }

    fn show_windows(&self) -> Result<()> {
        let session = self.session.borrow();
        let s = session.as_ref().ok_or("长截图已经关闭")?;

        self.overlay.show()?;
        configure_window(self.overlay.window(), true)?;

        self.bar.window().set_position(screen_position(
            s.origin,
            s.scale,
            s.layout.bar[0],
            s.layout.bar[1],
        ));

        self.bar.show()?;
        configure_window(self.bar.window(), false)?;

        Ok(())
    }

    fn open_menu(&self, x: f32, y: f32) -> Result<()> {
        if self.busy.get() {
            return Ok(());
        }

        if self.menu.window().is_visible() {
            self.menu.hide()?;
            return Ok(());
        }

        let session = self.session.borrow();
        let s = session.as_ref().ok_or("长截图已经关闭")?;

        let [bx, by] = s.layout.bar;

        let sw = self.overlay.window().size().width as f32 / s.scale;
        let sh = self.overlay.window().size().height as f32 / s.scale;

        let mx = if s.area[1] - BORDER < TOOLBAR_SPACE && sh - s.area[3] - BORDER < TOOLBAR_SPACE {
            // 侧面工具栏布局
            if bx >= s.area[2] {
                (bx + x).clamp(s.area[2] + 8., sw - 118.) // 右侧
            } else {
                (bx + x).clamp(8., s.area[0] - 118.) // 左侧
            }
        } else {
            (bx + x).clamp(0., (sw - 110.).max(0.)) // 原有工具栏布局
        };

        let clear = |my: f32| {
            my >= 0.
                && my + 64. <= sh
                && (mx + 110. <= s.area[0]
                    || mx >= s.area[2]
                    || my + 64. <= s.area[1]
                    || my >= s.area[3])
        };

        // 向下或向上展开；不足时放入预留的工具栏外部区域
        let my = [by + y + 4., by - 68., by, sh - 64., 0.]
            .into_iter()
            .find(|v| clear(*v))
            .ok_or("没有可用的下拉菜单位置")?;

        self.menu.set_model(self.bar.get_directions());
        self.menu
            .set_current_index(self.bar.get_horizontal() as i32);

        self.menu
            .window()
            .set_position(screen_position(s.origin, s.scale, mx, my));

        self.menu.show()?;
        configure_window(self.menu.window(), false)?;

        focus_window(self.menu.window());

        Ok(())
    }

    fn send(&self, command: Command) {
        let failed = self
            .session
            .borrow()
            .as_ref()
            .is_some_and(|s| s.tx.send(command).is_err());

        if failed {
            self.busy.set(false);
            self.bar.set_busy(false);
        }
    }

    fn action(&self, action: i32) {
        if action == 0 {
            self.close();
            return;
        }

        if self.busy.get() {
            return;
        }

        let _ = self.menu.hide();

        match action {
            5 => self.send(Command::Toggle),

            8 => self.send(Command::Reset),

            6 | 7 => self.send(Command::Crop(action == 6)),

            1 | 2 | 4 => {
                self.busy.set(true);
                self.bar.set_busy(true);
                self.send(Command::Export(action));
            }

            _ => {}
        }
    }

    fn poll(&self) {
        loop {
            // 取出消息后立即释放 RefCell 借用，再执行窗口操作
            let reply = self
                .session
                .borrow()
                .as_ref()
                .and_then(|s| s.rx.try_recv().ok());

            match reply {
                Some(Reply::View(v)) => self.update(v),

                Some(Reply::Error) => {
                    self.busy.set(false);
                    self.bar.set_busy(false);
                    self.bar.set_running(false);
                    self.overlay.set_matched(false);
                    self.overlay.set_running(false);
                    self.bar.set_can_crop(false);
                }

                Some(Reply::Export(action, image)) => {
                    self.busy.set(false);
                    self.bar.set_busy(false);
                    let _ = self.export(action, image);
                }

                None => break,
            }
        }
    }

    fn update(&self, v: View) {
        let session = self.session.borrow();

        let Some(s) = session.as_ref() else {
            return;
        };

        let has_image = v.width != 0 && v.height != 0;

        self.bar.set_image_width(v.width as i32);
        self.bar.set_image_height(v.height as i32);
        self.bar.set_horizontal(v.horizontal);
        self.bar.set_running(v.running);
        self.bar.set_can_crop(v.matched);
        self.bar.set_can_export(has_image);

        self.overlay.set_matched(v.matched);
        self.overlay.set_running(v.running);
        self.overlay.set_has_preview(has_image);

        // 仅在长图发生变化时更新蓝框和缩略图
        if let Some(image) = v.preview {
            let [x, _, w, h] = s.layout.preview;

            let ratio =
                ((w - 2.0 * BORDER) / v.width as f32).min((h - 2.0 * BORDER) / v.height as f32);

            let pw = v.width as f32 * ratio;
            let ph = v.height as f32 * ratio;

            self.overlay.set_preview_x(x);

            // 底部固定，随着长图增长向上移动
            self.overlay.set_preview_width(pw);
            self.overlay.set_preview_height(ph);

            self.overlay.set_preview(image_for_ui(&image));
        }

        // 无论缩略图是否发生变化，都允许独立更新绿框位置
        if has_image {
            let length = if v.horizontal { v.width } else { v.height } as f32;

            let p = v.position as f32 / length;
            let span = v.span as f32 / length;

            self.overlay.set_view_x(if v.horizontal { p } else { 0. });
            self.overlay.set_view_y(if v.horizontal { 0. } else { p });

            self.overlay
                .set_view_width(if v.horizontal { span } else { 1. });
            self.overlay
                .set_view_height(if v.horizontal { 1. } else { span });
        } else {
            self.overlay.set_preview(Image::default());
        }
    }

    fn export(&self, action: i32, image: RgbaImage) -> Result<()> {
        match action {
            1 => {
                self.clipboard.borrow_mut().set_image(arboard::ImageData {
                    width: image.width() as usize,
                    height: image.height() as usize,
                    bytes: image.as_raw().as_slice().into(),
                })?;
            }

            2 => {
                // 隐藏长截图遮罩、工具栏及预览窗口
                self.hide_windows();

                match save_image_dialog(&image) {
                    Ok(true) => {
                        // 保存成功，继续执行后面的 self.close()
                    }

                    Ok(false) => {
                        // 取消保存，恢复长截图界面
                        self.show_windows()?;
                        return Ok(());
                    }

                    Err(e) => {
                        // 保存失败，恢复长截图界面
                        self.show_windows()?;
                        return Err(e);
                    }
                }
            }

            4 => {
                let position = {
                    let session = self.session.borrow();
                    let s = session.as_ref().ok_or("长截图已经关闭")?;

                    screen_position(s.origin, s.scale, s.area[0], s.area[1])
                };

                let pin = self.pins.prepare(image)?;

                self.hide_windows();

                if let Err(_e) = self.pins.show_new(pin, position.into()) {
                    self.show_windows()?;
                    return Err(_e);
                }
            }

            _ => return Ok(()),
        }

        // 输出成功后才释放整个长截图会话
        self.close();

        Ok(())
    }

    fn hide_windows(&self) {
        let _ = self.menu.hide();
        let _ = self.bar.hide();
        let _ = self.overlay.hide();
    }

    pub fn close(&self) {
        self.timer.stop();

        // 断开通道后，工作线程结束当前帧并退出
        // 不在 UI 线程 join，避免取消按钮被后台计算拖住
        self.session.borrow_mut().take();

        self.hide_windows();
        self.overlay.set_preview(Image::default());
        self.overlay.set_has_preview(false);
    }
}

// 所有坐标均为当前显示器内部的逻辑坐标
fn place(sw: f32, sh: f32, area: [f32; 4], width: f32) -> Result<Layout> {
    let [left, top, right, bottom] = area;
    let left = left - BORDER;
    let top = top - BORDER;
    let right = right + BORDER;
    let bottom = bottom + BORDER;

    // 选区上下均无法容纳工具栏时，改为侧面布局
    if sh - bottom < TOOLBAR_SPACE && top < TOOLBAR_SPACE {
        let right_space = sw - right;
        let left_space = left;

        let use_right = right_space >= left_space;
        let side_width = right_space.max(left_space) - 16.;

        if side_width < 160. || width > side_width {
            return Err("选区侧面没有足够的工具栏空间".into());
        }

        let preview_width = side_width.min(200.);
        let preview_height = (bottom - 56.).min(600.);

        if preview_height < 72. {
            return Err("屏幕高度不足以显示长截图预览".into());
        }

        let bx = if use_right {
            right + 8.
        } else {
            left - 8. - width
        };

        let px = if use_right {
            right + 8.
        } else {
            left - 8. - preview_width
        };

        return Ok(Layout {
            bar: [bx, 8.],
            preview: [px, bottom, preview_width, preview_height],
        });
    }

    if width > sw {
        return Err("屏幕宽度不足以显示工具栏".into());
    }

    let by = if bottom + TOOLBAR_SPACE <= sh {
        bottom + GAP
    } else if top >= TOOLBAR_SPACE {
        top - TOOLBAR_SPACE
    } else {
        return Err("请在选区上方或下方留出约 86px 的工具栏空间".into());
    };

    let (px, pw) = if sw - right - 16. >= 72. {
        (right + 8., (sw - right - 16.).min(200.))
    } else if left - 16. >= 72. {
        let w = (left - 16.).min(200.);
        (left - 8. - w, w)
    } else {
        return Err("请在选区右侧或左侧留出至少 88px 的预览空间".into());
    };

    let ph = (bottom - GAP).min(600.); // 预览底部固定，限制预览区域的最大高度为 600px
    if ph < 72. {
        return Err("屏幕高度不足以显示长截图预览".into());
    }

    Ok(Layout {
        bar: [(right - width).clamp(0., sw - width), by],
        preview: [px, bottom, pw, ph],
    })
}

fn sample(
    source: &Source,
    samples: u32,
    engine: &mut Option<Stitcher>,
    horizontal: bool,
) -> std::result::Result<(), ()> {
    let frame = source.capture().map_err(|_| ())?;

    if let Some(engine) = engine {
        engine.push(frame).map_err(|_| ())?;
    } else {
        *engine = Some(Stitcher::new(frame, horizontal, samples).map_err(|_| ())?);
    }

    Ok(())
}

fn view(
    engine: &mut Option<Stitcher>,
    horizontal: bool,
    running: bool,
    error: &Option<()>,
) -> View {
    let mut v = View {
        preview: None,
        width: 0,
        height: 0,
        position: 0,
        span: 0,
        horizontal,
        running,
        matched: false,
    };

    if let Some(e) = engine.as_mut() {
        v.horizontal = e.horizontal();
        (v.width, v.height) = e.dimensions();
        v.position = e.position();
        v.span = e.viewport_len();
        v.matched = error.is_none() && e.matched();

        // 仅在长图内容发生变化时生成缩略图
        v.preview = e.take_preview();
    }

    v
}

fn worker(
    id: u32,
    screen: (u32, u32),
    crop: [u32; 4],
    first: RgbaImage,
    level: u8,
    commands: Receiver<Command>,
    replies: SyncSender<Reply>,
) {
    // 只调整采集周期和匹配采样密度，原图和拼接结果均保留原始分辨率。
    let (ms, samples) = match level {
        0 => (67, 32),
        2 => (25, 64),
        _ => (40, 48),
    };
    let (Ok(source), Ok(first)) = (
        Source::new(id, screen, crop),
        Stitcher::new(first, false, samples),
    ) else {
        let _ = replies.send(Reply::Error);
        return;
    };
    let (mut engine, mut horizontal, mut running) = (Some(first), false, true);
    let mut error = None;
    let _ = replies.send(Reply::View(view(&mut engine, horizontal, running, &error)));

    let interval = Duration::from_millis(ms);
    let sample = |engine: &mut Option<Stitcher>, axis| sample(&source, samples, engine, axis);
    let mut deadline = Instant::now() + Duration::from_millis(150);

    loop {
        let wait = if running {
            deadline.saturating_duration_since(Instant::now())
        } else {
            Duration::from_secs(60)
        };

        let command = commands.recv_timeout(wait);
        let started = Instant::now();

        error = match command {
            Err(mpsc::RecvTimeoutError::Disconnected) => break,

            Err(mpsc::RecvTimeoutError::Timeout) if !running => continue,

            Err(mpsc::RecvTimeoutError::Timeout) => sample(&mut engine, horizontal).err(),

            Ok(Command::Toggle) => {
                running = !running;
                if running {
                    sample(&mut engine, horizontal).err() // 恢复采集，重新尝试匹配当前画面
                } else {
                    error // 停止采集，保留最后一次匹配状态及位置
                }
            }

            Ok(Command::Axis(axis)) => {
                if axis == horizontal {
                    continue;
                }

                engine = None;
                horizontal = axis;
                running = true;
                None
            }

            // 清空已拼接长图，并从当前画面重新开始采集
            Ok(Command::Reset) => {
                engine = None;
                running = true;
                sample(&mut engine, horizontal).err()
            }

            Ok(Command::Crop(before)) => {
                let capture_error = if running {
                    sample(&mut engine, horizontal).err()
                } else {
                    error // 停止时使用已经冻结的位置
                };

                match capture_error {
                    Some(e) => Some(e),
                    None => engine.as_mut().and_then(|e| {
                        if before {
                            e.crop_before()
                        } else {
                            e.crop_after()
                        }
                        .err()
                        .map(|_| ())
                    }),
                }
            }

            Ok(Command::Export(action)) => {
                let final_failed = if running {
                    error = sample(&mut engine, horizontal).err();

                    error.is_some()
                } else {
                    false
                };

                running = false;

                if replies
                    .send(Reply::View(view(&mut engine, horizontal, running, &error)))
                    .is_err()
                {
                    break;
                }

                // 避免无提示地导出缺少末帧的结果
                // 停止后再次输出，则明确输出已经拼接成功的部分
                if final_failed {
                    if replies.send(Reply::Error).is_err() {
                        break;
                    }

                    continue;
                }

                let reply = engine
                    .as_ref()
                    .map(|e| Reply::Export(action, e.image()))
                    .unwrap_or_else(|| Reply::Error);

                if replies.send(reply).is_err() {
                    break;
                }

                continue;
            }
        };

        // 将已经消耗的处理时间计入采集周期
        deadline = started + interval;

        if replies
            .send(Reply::View(view(&mut engine, horizontal, running, &error)))
            .is_err()
        {
            break;
        }
    }
}

mod stitch {
    use std::{
        collections::{HashMap, VecDeque},
        hash::{DefaultHasher, Hasher},
    };

    use xcap::image::{RgbaImage, imageops};

    // ---------- 算法参数 ----------

    const BANDS: usize = 8;
    const FEATURE_SIZE: usize = BANDS * 4;

    const MIN_OVERLAP: u32 = 32;
    const MIN_TEXTURE: u8 = 12;

    const MAX_ERROR: f32 = 3.5;
    const MIN_VOTES: u32 = 12;

    const MAX_CANDIDATES: usize = 12;

    const PREVIEW_WIDTH: u32 = 320;
    const PREVIEW_HEIGHT: u32 = 900;

    // ---------- 每行/列的预计算特征 ----------

    struct LineFeature {
        hash: u64,
        values: [u8; FEATURE_SIZE],
        textured: bool,
    }

    struct Features {
        samples: u32,
        cross: usize,
        span: usize,
        gray: Vec<u8>,
        edge: Vec<u8>,
        lines: Vec<LineFeature>,
    }

    impl Features {
        fn new(image: &RgbaImage, horizontal: bool, samples: u32) -> Self {
            let (cross, span) = dimensions(image, horizontal);
            let (cross, span) = (cross as usize, span as usize);

            let mut gray = vec![0u8; cross * span];
            let mut edge = vec![0u8; cross * span];

            // 每帧仅执行一次灰度转换
            // 水平模式转置存储，使后续匹配始终沿连续内存进行
            for (x, y, pixel) in image.enumerate_pixels() {
                let p = pixel.0;

                let value =
                    (u32::from(p[0]) * 77 + u32::from(p[1]) * 150 + u32::from(p[2]) * 29) >> 8;

                let index = if horizontal {
                    x as usize * cross + y as usize
                } else {
                    y as usize * cross + x as usize
                };

                gray[index] = value as u8;
            }

            // 预计算局部梯度，避免在每次匹配中重复计算
            for v in 0..span {
                for u in 0..cross {
                    let i = v * cross + u;
                    let a = gray[i];

                    let dx = if u + 1 < cross {
                        a.abs_diff(gray[i + 1])
                    } else {
                        0
                    };

                    let dy = if v + 1 < span {
                        a.abs_diff(gray[i + cross])
                    } else {
                        0
                    };

                    edge[i] = dx.max(dy);
                }
            }

            let mut lines = Vec::with_capacity(span);

            // 每行划分为 8 个区域
            // 每个区域记录平均灰度、最小灰度、
            // 最大灰度、平均梯度
            for v in 0..span {
                let start = v * cross;
                let row = &gray[start..start + cross];
                let gradients = &edge[start..start + cross];

                let mut hasher = DefaultHasher::new();
                hasher.write(row);

                let mut values = [0u8; FEATURE_SIZE];

                for b in 0..BANDS {
                    let lo = b * cross / BANDS;
                    let hi = (b + 1) * cross / BANDS;

                    let mut sum = 0u32;
                    let mut sum_edge = 0u32;
                    let mut min = 255u8;
                    let mut max = 0u8;

                    for u in lo..hi {
                        let value = row[u];

                        sum += u32::from(value);
                        sum_edge += u32::from(gradients[u]);

                        min = min.min(value);
                        max = max.max(value);
                    }

                    let n = (hi - lo) as u32;

                    values[b * 4] = (sum / n) as u8;
                    values[b * 4 + 1] = min;
                    values[b * 4 + 2] = max;
                    values[b * 4 + 3] = (sum_edge / n) as u8;
                }

                lines.push(LineFeature {
                    hash: hasher.finish(),
                    values,
                    textured: gradients.iter().any(|&v| v >= MIN_TEXTURE),
                });
            }

            Self {
                samples,
                cross,
                span,
                gray,
                edge,
                lines,
            }
        }
    }

    // ---------- 长截图状态 ----------

    pub struct Stitcher {
        strips: VecDeque<RgbaImage>, // 只保存新增条带，不再反复创建完整长图
        line_hashes: VecDeque<u64>,  // 完整长图的行/列哈希索引，用于全局重定位

        last: RgbaImage,
        features: Features,

        horizontal: bool,
        cross: u32,
        length: u32,
        position: u32,

        last_shift: i32,
        matched: bool,
        preview_dirty: bool,
    }

    impl Stitcher {
        pub fn new(first: RgbaImage, horizontal: bool, samples: u32) -> Result<Self, &'static str> {
            let (cross, span) = dimensions(&first, horizontal);

            if cross < 32 || span < 64 {
                return Err("选区太小，无法可靠匹配");
            }

            check_size(first.width(), first.height())?;

            let features = Features::new(&first, horizontal, samples);
            let line_hashes = features.lines.iter().map(|line| line.hash).collect();

            let mut strips = VecDeque::new();
            strips.push_back(first.clone());

            Ok(Self {
                strips,
                line_hashes,
                last: first,
                features,
                horizontal,
                cross,
                length: span,
                position: 0,
                last_shift: 0,
                matched: true,
                preview_dirty: true,
            })
        }

        pub fn dimensions(&self) -> (u32, u32) {
            if self.horizontal {
                (self.length, self.cross)
            } else {
                (self.cross, self.length)
            }
        }

        pub fn position(&self) -> u32 {
            self.position
        }

        pub fn viewport_len(&self) -> u32 {
            dimensions(&self.last, self.horizontal).1
        }

        pub fn horizontal(&self) -> bool {
            self.horizontal
        }

        pub fn matched(&self) -> bool {
            self.matched
        }

        // 仅在复制、保存或贴图时合成完整原始图像
        pub fn image(&self) -> RgbaImage {
            let (w, h) = self.dimensions();
            let mut image = RgbaImage::new(w, h);

            let mut offset = 0;

            for strip in &self.strips {
                let (x, y) = if self.horizontal {
                    (offset, 0)
                } else {
                    (0, offset)
                };

                imageops::replace(&mut image, strip, i64::from(x), i64::from(y));

                offset += dimensions(strip, self.horizontal).1;
            }

            image
        }

        // 从已有长图中提取指定范围，不合成完整长图
        fn window_at(&self, start: u32, span: u32) -> RgbaImage {
            debug_assert!(start + span <= self.length);

            let (w, h) = if self.horizontal {
                (span, self.cross)
            } else {
                (self.cross, span)
            };

            let mut result = RgbaImage::new(w, h);

            let end = start + span;
            let mut offset = 0u32;

            for strip in &self.strips {
                let len = dimensions(strip, self.horizontal).1;

                let strip_start = offset;
                let strip_end = offset + len;

                offset = strip_end;

                // 跳过不相交的条带
                if strip_end <= start {
                    continue;
                }

                if strip_start >= end {
                    break;
                }

                let lo = start.max(strip_start);
                let hi = end.min(strip_end);

                let part = section(strip, lo - strip_start, hi - lo, self.horizontal);

                let pos = lo - start;

                let (x, y) = if self.horizontal { (pos, 0) } else { (0, pos) };

                imageops::replace(&mut result, &part, i64::from(x), i64::from(y));
            }

            result
        }

        // 在完整长图内搜索当前画面的绝对位置
        fn find_global(&self, current: &Features) -> Option<u32> {
            const MAX_GLOBAL_CANDIDATES: usize = 6;

            let span = current.span as u32;

            if self.length < span {
                return None;
            }

            // 当前画面必须完整位于已有长图范围内
            let max_start = (self.length - span) as usize;

            // 复用原有函数，提取当前画面中唯一的纹理行
            let unique = unique_lines(current);

            // 每个候选绝对位置对应的投票数量
            let mut votes = vec![0u32; max_start + 1];

            // 遍历完整长图的行哈希
            for (global_pos, hash) in self.line_hashes.iter().enumerate() {
                let Some(&(local_pos, count)) = unique.get(hash) else {
                    continue;
                };

                // 重复行容易产生错误匹配，不参与投票
                if count != 1 {
                    continue;
                }

                let Some(start) = global_pos.checked_sub(local_pos) else {
                    continue;
                };

                if start <= max_start {
                    votes[start] += 1;
                }
            }

            // 保留拥有足够投票数的位置
            let mut ranked: Vec<(usize, u32)> = votes
                .into_iter()
                .enumerate()
                .filter(|&(_, n)| n >= MIN_VOTES)
                .collect();

            ranked.sort_unstable_by(|a, b| b.1.cmp(&a.1));

            let &(_, best_votes) = ranked.first()?;

            // 排除明显较弱的候选
            let min_votes = MIN_VOTES.max(best_votes / 2);

            ranked.retain(|&(_, n)| n >= min_votes);

            // 大量相似位置意味着内容存在重复，
            // 此时不应随意猜测一个位置
            if ranked.len() > MAX_GLOBAL_CANDIDATES {
                return None;
            }

            let mut verified = Vec::with_capacity(ranked.len());

            // 仅对少数候选进行像素级验证
            for (start, _) in ranked {
                let image = self.window_at(start as u32, span);

                let reference = Features::new(&image, self.horizontal, current.samples);

                let cost = verify(&reference, current, 0);

                if cost.is_finite() {
                    verified.push((start as u32, cost));
                }
            }

            verified.sort_unstable_by(|a, b| a.1.total_cmp(&b.1));

            let &(best, cost) = verified.first()?;

            if cost > MAX_ERROR {
                return None;
            }

            // 拒绝存在明显歧义的匹配
            if let Some(&(_, second)) = verified.get(1) {
                if second <= cost * 1.5 + 0.8 {
                    return None;
                }
            }

            Some(best)
        }

        // ---------- 匹配与增量拼接 ----------

        pub fn push(&mut self, frame: RgbaImage) -> Result<bool, &'static str> {
            self.matched = false;

            if frame.dimensions() != self.last.dimensions() {
                return Err("选区像素尺寸已改变，请重新开始长截图");
            }

            // 静止画面直接跳过全部特征计算
            if frame == self.last {
                self.matched = true;
                return Ok(false);
            }

            let features = Features::new(&frame, self.horizontal, self.features.samples);

            // 一级匹配：优先尝试相邻帧匹配
            let local_shift = find_shift(&self.features, &features, self.last_shift);

            // 二级匹配：相邻帧匹配失败后，在完整长图中重定位
            let next = if let Some(shift) = local_shift {
                i64::from(self.position) + i64::from(shift)
            } else if let Some(position) = self.find_global(&features) {
                i64::from(position)
            } else {
                return Err("暂时无法定位，请滚动至已捕获区域");
            };

            let span = self.viewport_len();

            let front = (-next).max(0) as u32;

            let back = (next + i64::from(span) - i64::from(self.length)).max(0) as u32;

            let changed = front != 0 || back != 0;

            if changed {
                let new_length = self
                    .length
                    .checked_add(front)
                    .and_then(|n| n.checked_add(back))
                    .ok_or("长截图尺寸超出限制")?;

                let (w, h) = if self.horizontal {
                    (new_length, self.cross)
                } else {
                    (self.cross, new_length)
                };

                check_size(w, h)?;

                // 只提取超出已有长图的部分
                if front != 0 {
                    self.strips
                        .push_front(section(&frame, 0, front, self.horizontal));
                    // 向前扩展哈希索引
                    for line in features.lines[..front as usize].iter().rev() {
                        self.line_hashes.push_front(line.hash);
                    }
                }
                if back != 0 {
                    self.strips
                        .push_back(section(&frame, span - back, back, self.horizontal));
                    // 向后扩展哈希索引
                    self.line_hashes.extend(
                        features.lines[(span - back) as usize..]
                            .iter()
                            .map(|line| line.hash),
                    );
                }

                self.length = new_length;
                self.preview_dirty = true;
            }

            self.position = (next + i64::from(front)) as u32;

            // 保留最近一次有效滚动距离用于预测
            if let Some(shift) = local_shift {
                if shift != 0 {
                    self.last_shift = shift;
                }
            } else {
                // 全局重定位后的跳跃距离不用于预测下一次滚动
                self.last_shift = 0;
            }

            self.last = frame;
            self.features = features;
            self.matched = true;

            Ok(changed)
        }

        // ---------- 裁剪 ----------

        pub fn crop_before(&mut self) -> Result<bool, &'static str> {
            if !self.matched {
                return Err("当前画面尚未匹配，不能确定裁剪位置");
            }

            let cut = self.position;

            if cut == 0 {
                return Ok(false);
            }

            let mut remain = cut;

            while remain != 0 {
                let strip = self.strips.pop_front().unwrap();
                let n = dimensions(&strip, self.horizontal).1;

                if remain >= n {
                    remain -= n;
                } else {
                    self.strips
                        .push_front(section(&strip, remain, n - remain, self.horizontal));

                    remain = 0;
                }
            }

            drop(self.line_hashes.drain(..cut as usize));

            self.length -= cut;
            self.position = 0;
            self.preview_dirty = true;

            Ok(true)
        }

        pub fn crop_after(&mut self) -> Result<bool, &'static str> {
            if !self.matched {
                return Err("当前画面尚未匹配，不能确定裁剪位置");
            }

            let end = self.position + self.viewport_len();
            let cut = self.length - end;

            if cut == 0 {
                return Ok(false);
            }

            let mut remain = cut;

            while remain != 0 {
                let strip = self.strips.pop_back().unwrap();
                let n = dimensions(&strip, self.horizontal).1;

                if remain >= n {
                    remain -= n;
                } else {
                    self.strips
                        .push_back(section(&strip, 0, n - remain, self.horizontal));

                    remain = 0;
                }
            }

            self.line_hashes.truncate(end as usize);

            self.length = end;
            self.preview_dirty = true;

            Ok(true)
        }

        // ---------- 缩略图 ----------

        pub fn take_preview(&mut self) -> Option<RgbaImage> {
            if !self.preview_dirty {
                return None;
            }

            self.preview_dirty = false;

            let (w, h) = self.dimensions();

            let ratio = (PREVIEW_WIDTH as f64 / w as f64)
                .min(PREVIEW_HEIGHT as f64 / h as f64)
                .min(1.0);

            let pw = (w as f64 * ratio).round().max(1.) as u32;
            let ph = (h as f64 * ratio).round().max(1.) as u32;

            let mut preview = RgbaImage::new(pw, ph);

            let (pcross, pspan) = if self.horizontal { (ph, pw) } else { (pw, ph) };

            let mut strips = self.strips.iter();
            let mut strip = strips.next().unwrap();

            let mut start = 0;
            let mut end = dimensions(strip, self.horizontal).1;

            // 直接从原始条带采样缩略图
            // 不需要先合成完整长图再执行 resize
            for v in 0..pspan {
                let src_v = (u64::from(v) * u64::from(self.length) / u64::from(pspan)) as u32;

                while src_v >= end {
                    strip = strips.next().unwrap();

                    start = end;
                    end += dimensions(strip, self.horizontal).1;
                }

                let local = src_v - start;

                for u in 0..pcross {
                    let src_u = (u64::from(u) * u64::from(self.cross) / u64::from(pcross)) as u32;

                    if self.horizontal {
                        preview.put_pixel(v, u, *strip.get_pixel(local, src_u));
                    } else {
                        preview.put_pixel(u, v, *strip.get_pixel(src_u, local));
                    }
                }
            }

            Some(preview)
        }
    }

    // ---------- 快速位移投票 ----------

    // 记录每个有纹理的行哈希及出现次数
    // 重复行不参与精确投票，防止空白或重复内容干扰
    fn unique_lines(features: &Features) -> HashMap<u64, (usize, u32)> {
        let mut map = HashMap::with_capacity(features.span);

        for (i, line) in features.lines.iter().enumerate() {
            if !line.textured {
                continue;
            }

            map.entry(line.hash)
                .and_modify(|v: &mut (usize, u32)| v.1 += 1)
                .or_insert((i, 1));
        }

        map
    }

    fn exact_votes(old: &Features, new: &Features, reach: i32) -> Vec<u32> {
        let a = unique_lines(old);
        let b = unique_lines(new);

        let mut votes = vec![0u32; (reach * 2 + 1) as usize];

        for (hash, &(new_pos, new_count)) in &b {
            if new_count != 1 {
                continue;
            }

            let Some(&(old_pos, old_count)) = a.get(hash) else {
                continue;
            };

            if old_count != 1 {
                continue;
            }

            let shift = old_pos as i32 - new_pos as i32;

            if shift.abs() <= reach {
                votes[(shift + reach) as usize] += 1;
            }
        }

        votes
    }

    // ---------- 一维特征粗匹配 ----------

    fn coarse_score(old: &Features, new: &Features, shift: i32) -> f32 {
        let overlap = old.span as u32 - shift.unsigned_abs();

        let a0 = shift.max(0) as usize;
        let b0 = (-shift).max(0) as usize;

        let rows = (overlap - 4).min(new.samples);

        let mut error = 0u32;
        let mut count = 0u32;

        for j in 0..rows {
            let v = (2 + j * (overlap - 4) / rows) as usize;

            let a = &old.lines[a0 + v];
            let b = &new.lines[b0 + v];

            if !a.textured && !b.textured {
                continue;
            }

            for (&x, &y) in a.values.iter().zip(&b.values) {
                error += u32::from(x.abs_diff(y));
                count += 1;
            }
        }

        if count < (FEATURE_SIZE * 4) as u32 {
            return f32::INFINITY;
        }

        error as f32 / count as f32
    }

    // ---------- 像素级复核 ----------

    fn verify(old: &Features, new: &Features, shift: i32) -> f32 {
        let overlap = old.span as u32 - shift.unsigned_abs();
        let cross = old.cross as u32;

        let a0 = shift.max(0) as usize;
        let b0 = (-shift).max(0) as usize;

        let rows = (overlap - 4).min(new.samples * 3);
        let cols = (cross - 4).min(new.samples * 2);

        let mut error = 0u32;
        let mut count = 0u32;

        for j in 0..rows {
            let v = (2 + j * (overlap - 4) / rows) as usize;

            let arow = (a0 + v) * old.cross;
            let brow = (b0 + v) * new.cross;

            for i in 0..cols {
                let u = (2 + i * (cross - 4) / cols) as usize;

                let ai = arow + u;
                let bi = brow + u;

                if old.edge[ai].max(new.edge[bi]) < MIN_TEXTURE {
                    continue;
                }

                error += u32::from(old.gray[ai].abs_diff(new.gray[bi]).min(64));

                count += 1;
            }
        }

        if count < 24 {
            return f32::INFINITY;
        }

        error as f32 / count as f32
    }

    // ---------- 位移搜索入口 ----------

    fn find_shift(old: &Features, new: &Features, predicted: i32) -> Option<i32> {
        let span = old.span as u32;

        let reach = (span - (span / 4).max(MIN_OVERLAP)) as i32;

        let predicted = predicted.clamp(-reach, reach);

        // 第一阶段：
        // 利用相同像素行的哈希直接投票
        // 常规静态网页或文档优先走这条路径
        let votes = exact_votes(old, new, reach);

        let (best_index, best_votes) =
            votes.iter().copied().enumerate().max_by_key(|&(i, n)| {
                let d = i as i32 - reach;

                (n, -(d - predicted).abs())
            })?;

        let best_shift = best_index as i32 - reach;

        let second_votes = votes
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != best_index)
            .map(|(_, &n)| n)
            .max()
            .unwrap_or(0);

        // 最佳候选必须具备明显优势，
        // 然后只需要进行一次像素级验证
        if best_votes >= MIN_VOTES
            && best_votes >= second_votes * 2 + 4
            && verify(old, new, best_shift) <= MAX_ERROR
        {
            return Some(best_shift);
        }

        // 第二阶段：
        // 精确匹配失败时，使用预计算的一维特征
        // 兼顾动态内容、轻微渲染变化和反向滚动
        let mut ranked: Vec<(i32, f32)> = (-reach..=reach)
            .map(|d| (d, coarse_score(old, new, d)))
            .filter(|(_, cost)| cost.is_finite())
            .collect();

        ranked.sort_unstable_by(|a, b| {
            a.1.total_cmp(&b.1)
                .then_with(|| (a.0 - predicted).abs().cmp(&(b.0 - predicted).abs()))
        });

        // 第三阶段：
        // 只对少量候选执行原始像素复核
        let mut candidates: Vec<i32> = ranked
            .iter()
            .take(MAX_CANDIDATES)
            .map(|&(d, _)| d)
            .collect();

        // 保留哈希投票候选及历史位移附近的候选
        candidates.push(best_shift);

        for center in [0, predicted, -predicted] {
            for delta in -2..=2 {
                let d = center + delta;

                if d.abs() <= reach {
                    candidates.push(d);
                }
            }
        }

        candidates.sort_unstable();
        candidates.dedup();

        let mut verified: Vec<(i32, f32)> = candidates
            .into_iter()
            .map(|d| (d, verify(old, new, d)))
            .filter(|(_, cost)| cost.is_finite())
            .collect();

        verified.sort_unstable_by(|a, b| {
            a.1.total_cmp(&b.1)
                .then_with(|| (a.0 - predicted).abs().cmp(&(b.0 - predicted).abs()))
        });

        let &(best, cost) = verified.first()?;

        if cost > MAX_ERROR {
            return None;
        }

        // 候选存在明显歧义时拒绝拼接
        if let Some(&(_, second)) = verified.get(1) {
            if second <= cost * 1.5 + 0.8 {
                return None;
            }
        }

        Some(best)
    }

    // ---------- 通用图像操作 ----------

    fn dimensions(image: &RgbaImage, horizontal: bool) -> (u32, u32) {
        if horizontal {
            (image.height(), image.width())
        } else {
            image.dimensions()
        }
    }

    fn section(image: &RgbaImage, start: u32, length: u32, horizontal: bool) -> RgbaImage {
        if horizontal {
            imageops::crop_imm(image, start, 0, length, image.height()).to_image()
        } else {
            imageops::crop_imm(image, 0, start, image.width(), length).to_image()
        }
    }

    fn check_size(w: u32, h: u32) -> Result<(), &'static str> {
        if w > 32_768 || h > 32_768 || u64::from(w) * u64::from(h) > 32 * 1024 * 1024 {
            Err("已达到长截图大小限制，请先复制、保存或贴图")
        } else {
            Ok(())
        }
    }
}
