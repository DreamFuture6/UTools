const BORDER: f32 = 3.0;
const GAP: f32 = 8.0;

use crate::scroll_native::{Source, configure_window};
use crate::utils::{
    capture_bounds, crop_image, focus_window, image_for_ui, save_image_dialog, screen_position,
};
use crate::{Capture, Result, ScrollOverlay, ScrollToolbar, ToolMenu};

use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Image, PhysicalPosition, Timer, TimerMode};

use std::{
    cell::RefCell,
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

#[derive(Default)]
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
    Limit,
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
    side: bool,
    preview: [f32; 3],
}

pub struct Manager {
    overlay: ScrollOverlay,
    bar: ScrollToolbar,
    menu: ToolMenu,

    pins: Rc<crate::pin::Manager>,
    clipboard: Rc<RefCell<arboard::Clipboard>>,

    session: RefCell<Option<Session>>,
    timer: Timer,
}

impl Manager {
    pub fn new(
        pins: Rc<crate::pin::Manager>,
        clipboard: Rc<RefCell<arboard::Clipboard>>,
    ) -> Result<Rc<Self>> {
        let m = Rc::new(Self {
            overlay: crate::settings::themed(ScrollOverlay::new()?),
            bar: crate::settings::themed(ScrollToolbar::new()?),
            menu: crate::settings::tool_menu()?,
            pins,
            clipboard,
            session: RefCell::new(None),
            timer: Timer::default(),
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
        let limit = (capture.get_scroll_limit() as u32 + 1) * 16_384;
        stitch::check_size(x1 - x0, y1 - y0, limit)?;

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

        // 本次采集期间固定工具栏尺寸，避免调整设置时遮住采集区域。
        let unit = capture.global::<crate::Theme>().get_unit();
        self.bar.global::<crate::Theme>().set_unit(unit);
        self.menu.global::<crate::Theme>().set_unit(unit);
        let bar_space = self.bar.global::<crate::Theme>().get_toolbar_height() + GAP;
        let vertical_space = area[1].max(sh - area[3]) - BORDER;
        let available_width = if vertical_space >= bar_space {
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
        let layout = place(sw, sh, area, self.bar.get_content_width(), bar_space)?;

        self.overlay
            .window()
            .set_position(capture.window().position());
        self.overlay.window().set_size(size);

        self.overlay.set_region_x(area[0]);
        self.overlay.set_region_y(area[1]);
        self.overlay.set_region_width(area[2] - area[0]);
        self.overlay.set_region_height(area[3] - area[1]);

        self.overlay.set_has_preview(false);
        self.set_status(true, false);

        self.bar.set_image_width((x1 - x0) as i32);
        self.bar.set_image_height((y1 - y0) as i32);
        self.bar.set_horizontal(false);
        self.bar.set_can_export(false);
        self.bar.set_busy(false);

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
        let fps = capture.get_scroll_preview_fps() as u8;
        let result = (|| -> Result<()> {
            capture.hide()?;
            self.show_windows()?;

            std::thread::Builder::new()
                .name("scroll-capture".into())
                .spawn(move || {
                    worker(
                        id,
                        screen,
                        crop,
                        first,
                        (level, limit, fps),
                        commands,
                        replies,
                    );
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

        #[cfg(windows)]
        for window in [self.overlay.window(), self.bar.window(), self.menu.window()] {
            window.with_winit_window(crate::utils::prepare_tool_window);
        }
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
        if self.bar.get_busy() {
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

        self.menu.set_model(self.bar.get_directions());
        let width = self.menu.get_menu_width();
        let height = self.menu.get_content_height();
        let mx = if s.layout.side {
            // 侧面工具栏布局
            if bx >= s.area[2] {
                (bx + x).clamp(s.area[2] + GAP, sw - width - GAP)
            } else {
                (bx + x).clamp(GAP, s.area[0] - width - GAP)
            }
        } else {
            (bx + x).clamp(0., (sw - width).max(0.))
        };

        let clear = |my: f32| {
            my >= 0.
                && my + height <= sh
                && (mx + width <= s.area[0]
                    || mx >= s.area[2]
                    || my + height <= s.area[1]
                    || my >= s.area[3])
        };

        // 向下或向上展开；不足时放入预留的工具栏外部区域
        let my = [by + y + 4., by - height - 4., by, sh - height, 0.]
            .into_iter()
            .find(|v| clear(*v))
            .ok_or("没有可用的下拉菜单位置")?;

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
            self.bar.set_busy(false);
        }
    }

    fn action(&self, action: i32) {
        if action == 0 {
            self.close();
            return;
        }

        if self.bar.get_busy() {
            return;
        }

        let _ = self.menu.hide();

        match action {
            5 => self.send(Command::Toggle),

            8 => self.send(Command::Reset),

            6 | 7 => self.send(Command::Crop(action == 6)),

            1 | 2 | 4 => {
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
                Some(Reply::Limit) => crate::utils::notify("长截图已暂停", stitch::LIMIT_REACHED),

                Some(Reply::Error) => {
                    self.bar.set_busy(false);
                    self.set_status(false, false);
                }

                Some(Reply::Export(action, image)) => {
                    self.bar.set_busy(false);
                    let _ = self.export(action, image);
                }

                None => break,
            }
        }
    }

    fn set_status(&self, running: bool, matched: bool) {
        self.bar.set_running(running);
        self.bar.set_can_crop(matched);
        self.overlay.set_matched(matched);
        self.overlay.set_running(running);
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
        self.set_status(v.running, v.matched);
        self.bar.set_can_export(has_image);
        self.overlay.set_has_preview(has_image);

        // 仅在长图发生变化时更新蓝框和缩略图
        if let Some(image) = v.preview {
            let [x, w, h] = s.layout.preview;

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

                if let Err(e) = save_image_dialog(&image) {
                    self.show_windows()?;
                    return Err(e);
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

        self.close();

        Ok(())
    }

    fn hide_windows(&self) {
        let _ = self.menu.hide();
        let _ = self.bar.hide();
        let _ = self.overlay.hide();
    }

    fn close(&self) {
        self.timer.stop();

        // 断开通道后，工作线程结束当前帧并退出
        // 不在 UI 线程 join，避免取消按钮被后台计算拖住
        self.session.borrow_mut().take();

        self.hide_windows();
        self.overlay.set_preview(Image::default());
        self.overlay.set_has_preview(false);
    }
}

#[test]
fn scaled_toolbar_stays_outside_capture() -> Result<()> {
    let area = [100., 60., 700., 580.];
    let normal = place(1000., 600., area, 240., 48.)?;
    assert!(!normal.side && normal.bar[1] + 40. < area[1]);
    let large = place(1000., 600., area, 240., 68.)?;
    assert!(large.side && large.bar[0] > area[2]);
    assert!(large.bar[1] + 60. < area[3] + BORDER - large.preview[2]);
    Ok(())
}

// 所有坐标均为当前显示器内部的逻辑坐标
fn place(sw: f32, sh: f32, area: [f32; 4], width: f32, bar_space: f32) -> Result<Layout> {
    let [left, top, right, bottom] = area;
    let left = left - BORDER;
    let top = top - BORDER;
    let right = right + BORDER;
    let bottom = bottom + BORDER;

    // 选区上下均无法容纳工具栏时，改为侧面布局
    if sh - bottom < bar_space && top < bar_space {
        let right_space = sw - right;
        let left_space = left;

        let use_right = right_space >= left_space;
        let side_width = right_space.max(left_space) - 16.;

        if side_width < 160. || width > side_width {
            return Err("选区侧面没有足够的工具栏空间".into());
        }

        let preview_width = side_width.min(200.);
        let preview_height = (bottom - bar_space - GAP).min(600.);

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
            side: true,
            preview: [px, preview_width, preview_height],
        });
    }

    if width > sw {
        return Err("屏幕宽度不足以显示工具栏".into());
    }

    let by = if bottom + bar_space <= sh {
        bottom + GAP
    } else {
        top - bar_space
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
        side: false,
        preview: [px, pw, ph],
    })
}

fn view(engine: &mut Option<Stitcher>, horizontal: bool, running: bool, matched: bool) -> View {
    let mut v = View {
        horizontal,
        running,
        matched,
        ..View::default()
    };
    if let Some(e) = engine {
        (v.width, v.height) = e.dimensions();
        v.position = e.position();
        v.span = e.viewport_len();
        v.preview = e.take_preview();
    }
    v
}

fn worker(
    id: u32,
    screen: (u32, u32),
    crop: [u32; 4],
    first: RgbaImage,
    (level, limit, fps): (u8, u32, u8),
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
        Stitcher::new(first, false, samples, limit),
    ) else {
        let _ = replies.send(Reply::Error);
        return;
    };
    let mut engine = Some(first);
    let mut horizontal = false;
    let mut running = true;
    let mut matched = true;
    let _ = replies.send(Reply::View(view(&mut engine, horizontal, running, matched)));

    let interval = Duration::from_millis(ms);
    let start = Instant::now();
    let mut deadline = start + Duration::from_millis(150);
    let mut preview_tick = 0;

    loop {
        let wait = if running {
            deadline.saturating_duration_since(Instant::now())
        } else {
            Duration::from_secs(60)
        };
        let command = commands.recv_timeout(wait);
        let started = Instant::now();
        let was_matched = matched;

        // 暂停时保留最后的匹配位置。切换方向先清空预览，下一周期再采集。
        let sample_now = match command {
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) if !running => continue,
            Ok(Command::Axis(axis)) => {
                if axis == horizontal {
                    continue;
                }
                engine = None;
                horizontal = axis;
                running = true;
                matched = false;
                false
            }
            Ok(Command::Reset) => {
                engine = None;
                running = true;
                true
            }
            Ok(Command::Toggle) => {
                running = !running;
                running
            }
            Err(mpsc::RecvTimeoutError::Timeout) | Ok(Command::Crop(_) | Command::Export(_)) => {
                running
            }
        };

        if sample_now {
            matched = source.capture().is_ok_and(|frame| {
                if let Some(e) = &mut engine {
                    match e.push(frame) {
                        Ok(()) => true,
                        Err(stitch::LIMIT_REACHED) => {
                            running = false;
                            let _ = replies.send(Reply::Limit);
                            false
                        }
                        Err(_) => false,
                    }
                } else {
                    engine = Stitcher::new(frame, horizontal, samples, limit).ok();
                    engine.is_some()
                }
            });
        }

        if let Ok(Command::Crop(before)) = command
            && matched
            && let Some(e) = &mut engine
        {
            e.crop(before);
        }
        // 已暂停（包括本帧触及上限）时可导出上一次成功拼接的图像。
        let can_export = !running || matched;
        if let Ok(Command::Export(_)) = command {
            running = false;
        }

        // 处理时间计入采集周期，导出前先通知界面已暂停。
        deadline = started + interval;
        // 按固定时间段合并预览，保留未绘制的变化。操作指令及匹配状态变化立即反馈。
        let tick = (started - start).as_millis() * u128::from(fps) / 1000;
        if command.is_err() && running && matched == was_matched && tick == preview_tick {
            continue;
        }
        preview_tick = tick;
        let state = view(&mut engine, horizontal, running, matched);
        if replies.send(Reply::View(state)).is_err() {
            break;
        }

        if let Ok(Command::Export(action)) = command {
            // 末帧失败时拒绝本次导出，暂停后重试可输出已拼接部分。
            let reply = match &engine {
                Some(e) if can_export => Reply::Export(action, e.image()),
                _ => Reply::Error,
            };
            if replies.send(reply).is_err() {
                break;
            }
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
        max_span: u32,

        horizontal: bool,
        position: u32,

        last_shift: i32,
        preview_dirty: bool,
    }

    impl Stitcher {
        pub fn new(
            first: RgbaImage,
            horizontal: bool,
            samples: u32,
            limit: u32,
        ) -> Result<Self, &'static str> {
            let (cross, span) = dimensions(&first, horizontal);

            if cross < 32 || span < 64 {
                return Err("选区太小，无法可靠匹配");
            }

            let max_span = check_size(cross, span, limit)?;

            let features = Features::new(&first, horizontal, samples);
            let line_hashes = features.lines.iter().map(|line| line.hash).collect();

            Ok(Self {
                strips: VecDeque::from([first.clone()]),
                line_hashes,
                last: first,
                features,
                max_span,
                horizontal,
                position: 0,
                last_shift: 0,
                preview_dirty: true,
            })
        }

        fn length(&self) -> u32 {
            self.line_hashes.len() as u32
        }

        fn size_for(&self, span: u32) -> (u32, u32) {
            let cross = self.features.cross as u32;
            if self.horizontal {
                (span, cross)
            } else {
                (cross, span)
            }
        }

        pub fn dimensions(&self) -> (u32, u32) {
            self.size_for(self.length())
        }

        pub fn position(&self) -> u32 {
            self.position
        }

        pub fn viewport_len(&self) -> u32 {
            self.features.span as u32
        }

        pub fn image(&self) -> RgbaImage {
            self.window_at(0, self.length())
        }

        // 导出和重定位共用条带合成。负偏移由 replace 裁切，无需复制临时条带。
        fn window_at(&self, start: u32, span: u32) -> RgbaImage {
            debug_assert!(start + span <= self.length());
            let (w, h) = self.size_for(span);
            let mut image = RgbaImage::new(w, h);
            let mut offset = -i64::from(start);

            for strip in &self.strips {
                if offset >= i64::from(span) {
                    break;
                }
                let next = offset + i64::from(dimensions(strip, self.horizontal).1);
                if next > 0 {
                    let (x, y) = if self.horizontal {
                        (offset, 0)
                    } else {
                        (0, offset)
                    };
                    imageops::replace(&mut image, strip, x, y);
                }
                offset = next;
            }
            image
        }

        // 在完整长图内搜索当前画面的绝对位置
        fn find_global(&self, current: &Features) -> Option<u32> {
            const MAX_GLOBAL_CANDIDATES: usize = 6;

            let span = current.span as u32;

            // 当前画面必须完整位于已有长图范围内
            let max_start = self.line_hashes.len().checked_sub(current.span)?;

            // 复用原有函数，提取当前画面中唯一的纹理行
            let unique = unique_lines(current);

            // 每个候选绝对位置对应的投票数量
            let mut votes = vec![0u32; max_start + 1];

            // 遍历完整长图的行哈希
            for (global_pos, hash) in self.line_hashes.iter().enumerate() {
                let Some(&(local_pos, 1)) = unique.get(hash) else {
                    continue;
                };

                let Some(start) = global_pos.checked_sub(local_pos) else {
                    continue;
                };

                if start <= max_start {
                    votes[start] += 1;
                }
            }

            // 达到票数门槛的候选过多时，重复内容会令定位不可靠。
            let min_votes = MIN_VOTES.max(votes.iter().max()? / 2);
            let starts: Vec<_> = votes
                .into_iter()
                .enumerate()
                .filter_map(|(i, n)| (n >= min_votes).then_some(i as u32))
                .take(MAX_GLOBAL_CANDIDATES + 1)
                .collect();
            if starts.len() > MAX_GLOBAL_CANDIDATES {
                return None;
            }

            best_match(starts.into_iter().map(|start| {
                let image = self.window_at(start, span);
                let reference = Features::new(&image, self.horizontal, current.samples);
                (start, verify(&reference, current, 0))
            }))
        }

        // ---------- 匹配与增量拼接 ----------

        pub fn push(&mut self, frame: RgbaImage) -> Result<(), &'static str> {
            if frame.dimensions() != self.last.dimensions() {
                return Err("选区像素尺寸已改变，请重新开始长截图");
            }

            // 静止画面直接跳过全部特征计算
            if frame == self.last {
                return Ok(());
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

            let back = (next + i64::from(span) - i64::from(self.length())).max(0) as u32;

            if front != 0 || back != 0 {
                if self.length() + front + back > self.max_span {
                    return Err(LIMIT_REACHED);
                }

                // 只提取超出已有长图的部分
                if front != 0 {
                    self.strips
                        .push_front(section(&frame, 0, front, self.horizontal));
                    // 向前扩展哈希索引
                    for line in features.lines[..front as usize].iter().rev() {
                        self.line_hashes.push_front(line.hash);
                    }
                } else {
                    self.strips
                        .push_back(section(&frame, span - back, back, self.horizontal));
                    // 向后扩展哈希索引
                    self.line_hashes.extend(
                        features.lines[(span - back) as usize..]
                            .iter()
                            .map(|line| line.hash),
                    );
                }

                self.preview_dirty = true;
            }

            self.position = (next + i64::from(front)) as u32;

            // 静止时保留预测，跨区域重定位时清零。
            if local_shift != Some(0) {
                self.last_shift = local_shift.unwrap_or(0);
            }

            self.last = frame;
            self.features = features;
            Ok(())
        }

        // ---------- 裁剪 ----------

        pub fn crop(&mut self, before: bool) {
            let end = self.position + self.viewport_len();
            let cut = if before {
                self.position
            } else {
                self.length() - end
            };
            if cut == 0 {
                return;
            }

            // 从指定端移除整条带，最多只有边界条带需要重裁。
            let mut remain = cut;
            while remain > 0 {
                let i = if before { 0 } else { self.strips.len() - 1 };
                let strip = &mut self.strips[i];
                let n = dimensions(strip, self.horizontal).1;
                if remain < n {
                    let start = if before { remain } else { 0 };
                    *strip = section(strip, start, n - remain, self.horizontal);
                    break;
                }
                self.strips.remove(i);
                remain -= n;
            }

            if before {
                self.line_hashes.drain(..cut as usize);
                self.position = 0;
            } else {
                self.line_hashes.truncate(end as usize);
            }
            self.preview_dirty = true;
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
                let src_v = (u64::from(v) * u64::from(self.length()) / u64::from(pspan)) as u32;

                while src_v >= end {
                    strip = strips.next().unwrap();

                    start = end;
                    end += dimensions(strip, self.horizontal).1;
                }

                let local = src_v - start;

                for u in 0..pcross {
                    let src_u =
                        (u64::from(u) * self.features.cross as u64 / u64::from(pcross)) as u32;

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

        for (hash, (new_pos, count)) in b {
            if count == 1
                && let Some(&(old_pos, 1)) = a.get(&hash)
            {
                let shift = old_pos as i32 - new_pos as i32;
                if shift.abs() <= reach {
                    votes[(shift + reach) as usize] += 1;
                }
            }
        }

        votes
    }

    // 粗匹配和像素复核都跳过重叠区域两端各两行。
    fn sample_rows(span: usize, shift: i32, limit: u32) -> impl Iterator<Item = (usize, usize)> {
        let inner = span as u32 - shift.unsigned_abs() - 4;
        let rows = inner.min(limit);
        let a0 = shift.max(0) as usize;
        let b0 = (-shift).max(0) as usize;
        (0..rows).map(move |j| {
            let v = (2 + j * inner / rows) as usize;
            (a0 + v, b0 + v)
        })
    }

    fn coarse_score(old: &Features, new: &Features, shift: i32) -> f32 {
        let mut error = 0u32;
        let mut count = 0u32;

        for (i, j) in sample_rows(old.span, shift, new.samples) {
            let a = &old.lines[i];
            let b = &new.lines[j];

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
        let cross = old.cross as u32;
        let cols = (cross - 4).min(new.samples * 2);

        let mut error = 0u32;
        let mut count = 0u32;

        for (a, b) in sample_rows(old.span, shift, new.samples * 3) {
            let arow = a * old.cross;
            let brow = b * new.cross;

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

        best_match(candidates.into_iter().map(|d| (d, verify(old, new, d))))
    }

    // 相邻帧位移和全局位置使用相同的误差与歧义阈值，只需保留最低的两个分数。
    fn best_match<T>(scores: impl Iterator<Item = (T, f32)>) -> Option<T> {
        let mut best = None;
        let (mut first, mut second) = (f32::INFINITY, f32::INFINITY);
        for (candidate, cost) in scores {
            if cost < first {
                second = first;
                first = cost;
                best = Some(candidate);
            } else {
                second = second.min(cost);
            }
        }
        if first > MAX_ERROR || second <= first * 1.5 + 0.8 {
            return None;
        }
        best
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

    pub(super) const LIMIT_REACHED: &str = "已达到长截图大小限制，请先复制、保存或贴图";

    // 垂直于滚动方向的边长固定，将总像素限制折算为可拼接的最大长度。
    pub(super) fn check_size(cross: u32, span: u32, limit: u32) -> Result<u32, &'static str> {
        let max_span = limit.min(limit * 1024 / cross);
        if cross > limit || span > max_span {
            Err(LIMIT_REACHED)
        } else {
            Ok(max_span)
        }
    }

    #[test]
    fn matching_requires_a_clear_winner() {
        let pick = |costs: &[f32]| best_match(costs.iter().copied().enumerate());
        assert_eq!(pick(&[f32::INFINITY, MAX_ERROR]), Some(1));
        assert_eq!(pick(&[MAX_ERROR + 0.1]), None);
        assert_eq!(pick(&[1., 1.]), None);
        assert_eq!(pick(&[1., 2.3]), None);
        assert_eq!(pick(&[2.4, 1., 3.]), Some(1));
    }

    #[test]
    fn scroll_size_limits() {
        for limit in [16_384, 32_768, 49_152] {
            assert_eq!(check_size(1024, limit, limit), Ok(limit));
            assert_eq!(check_size(2048, limit / 2, limit), Ok(limit / 2));
            assert_eq!(check_size(limit + 1, 1, limit), Err(LIMIT_REACHED));
            assert_eq!(check_size(1, limit + 1, limit), Err(LIMIT_REACHED));
            assert_eq!(check_size(limit, 1025, limit), Err(LIMIT_REACHED));
        }
    }

    #[test]
    fn scroll_relocate_and_crop_on_both_axes() {
        let page = RgbaImage::from_fn(240, 240, |x, y| {
            xcap::image::Rgba([(x * y) as u8, (17 * x + 13 * y) as u8, y as u8, 255])
        });
        for horizontal in [false, true] {
            let frame = |start| section(&page, start, 96, horizontal);
            let narrow = |start| section(&frame(start), 0, 96, !horizontal);
            let mut capped = Stitcher::new(narrow(48), horizontal, 32, 120).unwrap();
            assert_eq!(capped.push(narrow(96)), Err(LIMIT_REACHED));
            assert_eq!(capped.image(), narrow(48));

            let mut s = Stitcher::new(frame(48), horizontal, 32, 240).unwrap();
            // 从末尾跳回首帧时没有相邻重叠，必须依靠全局定位。
            for start in [96, 144, 48, 0] {
                s.push(frame(start)).unwrap();
            }
            assert_eq!(s.image(), page);
            assert_eq!(s.take_preview().unwrap(), page);

            s.push(frame(24)).unwrap();
            assert!(s.take_preview().is_none());
            s.crop(true);
            assert_eq!(s.position(), 0);
            assert_eq!(s.image(), section(&page, 24, 216, horizontal));
            s.crop(false);
            assert_eq!(s.image(), frame(24));
            assert_eq!(s.take_preview().unwrap(), frame(24));
            s.crop(true);
            s.crop(false);
            assert!(s.take_preview().is_none());
        }
    }
}
