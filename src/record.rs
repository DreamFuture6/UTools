/* =================================
 * 导入及状态结构
 * ================================= */

use crate::record_native::{self, CANCELLED, PAUSED, RUNNING, STOPPED, Spec, player::Player};
use crate::utils::{
    capture_bounds, focus_window, local_timestamp, notify, prepare_tool_window, screen_position,
    win32_handle,
};
use crate::{Capture, RecordOverlay, RecordToolbar, Result, ToolMenu};
use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use slint::{ComponentHandle, LogicalSize, PhysicalPosition, Timer, TimerMode};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    sync::{
        Arc,
        atomic::{AtomicU8, AtomicU64, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    time::Duration,
};
use windows::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE};

enum Reply {
    Recorded(std::result::Result<Option<f64>, String>),
    Exported(std::result::Result<(), String>),
}

struct Session {
    spec: Spec,
    scale: f32,

    // 后台任务持有 Arc，防止任务运行时临时目录被删除
    cache: Arc<tempfile::TempDir>,

    control: Arc<AtomicU8>,
    elapsed_ms: Arc<AtomicU64>,

    job: Option<Receiver<Reply>>,
    join: Option<std::thread::JoinHandle<()>>,

    discard: bool,
}

#[derive(Default)]
pub struct Recorder {
    active: RefCell<Option<Rc<Manager>>>,
}

impl Recorder {
    pub fn is_active(&self) -> bool {
        self.active.borrow().is_some()
    }

    pub async fn start(self: &Rc<Self>, capture: &Capture, screen: (u32, u32)) -> Result<()> {
        if self.is_active() {
            return Err("录屏窗口已打开".into());
        }

        let manager = Manager::new(Rc::downgrade(self))?;
        self.active.replace(Some(manager.clone()));
        if let Err(e) = manager.start(capture, screen).await {
            manager.close();
            let _ = capture.show();
            return Err(e);
        }
        Ok(())
    }
}

struct Manager {
    owner: Weak<Recorder>,
    overlay: RecordOverlay,
    bar: RecordToolbar,
    menu: ToolMenu,

    session: RefCell<Option<Session>>,
    player: RefCell<Option<Player>>,

    timer: Timer,

    saving_dialog: Cell<bool>,

    // 最后释放，确保录制和导出线程、播放器都已退出。
    _platform: record_native::MfPlatform,
}

/* =================================
 * 管理器
 * ================================= */
impl Manager {
    fn new(owner: Weak<Recorder>) -> Result<Rc<Self>> {
        let m = Rc::new(Self {
            owner,
            overlay: crate::settings::themed(RecordOverlay::new()?),
            bar: crate::settings::themed(RecordToolbar::new()?),
            menu: crate::settings::themed(ToolMenu::new()?),

            session: RefCell::new(None),
            player: RefCell::new(None),

            timer: Timer::default(),

            saving_dialog: Cell::new(false),
            _platform: record_native::MfPlatform::new()?,
        });

        let weak = Rc::downgrade(&m);

        m.bar.on_action(move |action| {
            if let Some(m) = weak.upgrade() {
                if let Err(e) = m.action(action) {
                    notify("录屏操作失败", &e.to_string());
                }
            }
        });

        let weak = Rc::downgrade(&m);

        m.bar.on_menu_request(move |x, width, options, selected| {
            if let Some(m) = weak.upgrade() {
                m.menu.set_menu_width(width);
                m.menu.set_model(options);
                m.menu.set_current_index(selected);
                if let Err(e) = m.open_menu(x) {
                    notify("无法显示录屏选项", &e.to_string());
                }
            }
        });

        let weak = Rc::downgrade(&m);
        m.menu.on_selected(move |index| {
            if let Some(m) = weak.upgrade() {
                let _ = m.menu.hide();
                match m.bar.get_phase() {
                    0 => m.bar.set_fps_index(index),
                    4 => m.bar.set_quality(index),
                    _ => {}
                }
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

        let weak = Rc::downgrade(&m);
        m.bar.on_play_toggle(move || {
            if let Some(m) = weak.upgrade() {
                if let Err(e) = m.play_toggle() {
                    notify("播放失败", &e.to_string());
                }
            }
        });

        let weak = Rc::downgrade(&m);

        m.bar.on_seek(move |seconds| {
            if let Some(m) = weak.upgrade() {
                if let Some(player) = m.player.borrow().as_ref() {
                    if player.ready() {
                        let _ = player.pause();
                        let _ = player.seek(seconds as f64);
                    }
                }
            }
        });

        let weak = Rc::downgrade(&m);

        m.bar.on_save_request(move || {
            if let Some(m) = weak.upgrade() {
                if let Err(e) = m.save() {
                    notify("保存视频失败", &e.to_string());
                }
            }
        });

        let weak = Rc::downgrade(&m);

        m.bar.on_speed_changed(move |rate| {
            if let Some(m) = weak.upgrade() {
                if let Some(player) = m.player.borrow().as_ref() {
                    if let Err(e) = player.set_rate(rate as f64) {
                        m.bar.set_speed(10);
                        notify("设置播放倍速失败", &e.to_string());
                    }
                }
            }
        });

        for window in [m.overlay.window(), m.bar.window()] {
            let weak = Rc::downgrade(&m);

            window.on_close_requested(move || {
                if let Some(m) = weak.upgrade() {
                    m.cancel();
                }

                slint::CloseRequestResponse::KeepWindowShown
            });
        }

        Ok(m)
    }

    // 初始化录屏选区
    async fn start(self: &Rc<Self>, capture: &Capture, screen: (u32, u32)) -> Result<()> {
        let mut crop = capture_bounds(capture, screen);

        // NV12/H.264 通常要求宽、高均为偶数
        crop[2] -= (crop[2] - crop[0]) % 2;
        crop[3] -= (crop[3] - crop[1]) % 2;

        let origin = capture.window().position();
        let size = capture.window().size();
        let scale = capture.window().scale_factor();

        let spec = Spec {
            origin: (origin.x, origin.y),
            screen,
            crop,
            fps: self.bar.get_fps() as u32,
            system_audio: false,
            microphone: false,
        };

        if spec.width() < 64 || spec.height() < 64 {
            return Err("录屏区域宽、高至少为 64px".into());
        }

        self.overlay.set_region_x(crop[0] as f32 / scale);
        self.overlay.set_region_y(crop[1] as f32 / scale);
        self.overlay.set_region_width(spec.width() as f32 / scale);
        self.overlay.set_region_height(spec.height() as f32 / scale);

        let cache = Arc::new(
            tempfile::Builder::new()
                .prefix("utools-record-")
                .tempdir()?,
        );

        *self.session.borrow_mut() = Some(Session {
            spec,
            scale,
            cache,

            control: Arc::new(AtomicU8::new(RUNNING)),
            elapsed_ms: Arc::new(AtomicU64::new(0)),

            job: None,
            join: None,

            discard: false,
        });

        capture.hide()?;
        // 事件循环中按需创建的窗口要等原生句柄就绪后再定位、设置穿透。
        self.overlay.window().winit_window().await?;
        self.overlay.window().set_position(origin);
        self.overlay.window().set_size(size);
        self.bar.window().winit_window().await?;
        self.menu.window().winit_window().await?;
        self.prepare()?;
        self.overlay.show()?;
        configure_window(self.overlay.window(), true)?;
        self.bar.show()?;
        configure_window(self.bar.window(), false)?;

        let weak = Rc::downgrade(self);

        self.timer
            .start(TimerMode::Repeated, Duration::from_millis(100), move || {
                if let Some(m) = weak.upgrade() {
                    m.poll();
                }
            });

        Ok(())
    }

    // 初次进入和重新录制都停留在准备状态，保留选区、帧率和音频选项。
    fn prepare(&self) -> Result<()> {
        let state = self.session.borrow();
        let s = state.as_ref().ok_or("录屏会话已经关闭")?;

        s.elapsed_ms.store(0, Ordering::Relaxed);
        self.bar.set_elapsed("00:00".into());
        self.bar.set_phase(0);
        self.overlay.set_phase(0);
        self.place_bar(s.spec, s.scale)
    }

    // 单行录制栏与双行预览栏按同一选区定位。
    fn place_bar(&self, spec: Spec, scale: f32) -> Result<()> {
        const BORDER: f32 = 3.;
        const GAP: f32 = 8.;

        let sw = spec.screen.0 as f32 / scale;
        let sh = spec.screen.1 as f32 / scale;
        let [_, top, right, bottom] = spec.crop.map(|v| v as f32 / scale);
        let width = self.bar.get_content_width();
        let height = self.bar.get_content_height();

        if width > sw {
            return Err("屏幕宽度不足以显示录屏工具栏".into());
        }

        let x = (right + BORDER - width).clamp(0., sw - width);
        let y = if bottom + BORDER + GAP + height <= sh {
            bottom + BORDER + GAP
        } else if top >= BORDER + GAP + height {
            top - BORDER - GAP - height
        } else {
            // 全屏时工具栏放在选区内，由原生窗口排除接口避免录入。
            (bottom - height - GAP).clamp(0., (sh - height).max(0.))
        };

        self.bar.window().set_size(LogicalSize::new(width, height));
        self.bar.window().set_position(screen_position(
            PhysicalPosition::new(spec.origin.0, spec.origin.1),
            scale,
            x,
            y,
        ));

        Ok(())
    }

    fn open_menu(&self, x: f32) -> Result<()> {
        let state = self.session.borrow();
        let s = state.as_ref().ok_or("录屏会话已经关闭")?;
        let bar = self.bar.window().position();
        let gap = (4. * s.scale).round() as i32;
        let height = (self.menu.get_content_height() * s.scale).round() as i32;
        let below = bar.y + self.bar.window().size().height as i32 + gap;
        let y = if below + height <= s.spec.origin.1 + s.spec.screen.1 as i32 {
            below
        } else {
            bar.y - gap - height
        };

        self.menu.window().set_position(PhysicalPosition::new(
            bar.x + (x * s.scale).round() as i32,
            y,
        ));
        self.menu.show()?;
        configure_window(self.menu.window(), false)?;
        focus_window(self.menu.window());
        Ok(())
    }

    // 控制操作
    fn action(&self, action: i32) -> Result<()> {
        if self.bar.get_busy() || self.saving_dialog.get() {
            return Ok(());
        }

        let _ = self.menu.hide();

        let phase = self.bar.get_phase();
        if action == 2 {
            if matches!(phase, 0 | 2 | 4) {
                self.cancel();
            }
            return Ok(());
        }

        if action == 3 && matches!(phase, 0 | 4) {
            self.player.borrow_mut().take();
            self.timer.set_interval(Duration::from_millis(100));
            self.bar.set_ready(false);
            self.bar.set_playing(false);
            return self.prepare();
        }

        let mut state = self.session.borrow_mut();

        let Some(s) = state.as_mut() else {
            return Ok(());
        };

        match (action, phase) {
            // 开始录制
            (0, 0) => {
                s.control.store(RUNNING, Ordering::Relaxed);
                s.spec.fps = self.bar.get_fps() as u32;
                s.spec.system_audio = self.bar.get_system_audio();
                s.spec.microphone = self.bar.get_microphone();

                let spec = s.spec;
                let cache = s.cache.clone();
                let control = s.control.clone();
                let elapsed = s.elapsed_ms.clone();

                let (tx, rx) = mpsc::channel();

                let handle = std::thread::Builder::new()
                    .name("utools-record".into())
                    .spawn(move || {
                        let path = cache.path().join("record.mp4");
                        let result = record_native::record(spec, &path, &control, &elapsed)
                            .map_err(|e| e.to_string());

                        let _ = tx.send(Reply::Recorded(result));
                    })?;

                s.job = Some(rx);
                s.join = Some(handle);

                self.bar.set_phase(1);
                self.overlay.set_phase(1);
            }

            // 暂停
            (0, 1) => {
                s.control.store(PAUSED, Ordering::Relaxed);

                self.bar.set_phase(2);
                self.overlay.set_phase(2);
            }

            // 继续
            (0, 2) => {
                s.control.store(RUNNING, Ordering::Relaxed);

                self.bar.set_phase(1);
                self.overlay.set_phase(1);
            }

            // 暂停时重录也需等待后台释放文件，避免新旧录制同时写入。
            (1, 1 | 2) | (3, 2) => {
                let mode = if action == 3 { CANCELLED } else { STOPPED };
                s.control.store(mode, Ordering::Relaxed);

                self.bar.set_phase(3);
                self.overlay.set_phase(3);
            }

            _ => {}
        }

        Ok(())
    }

    // 刷新计时器及后台任务状态
    fn poll(&self) {
        let (seconds, reply, discard, join) = {
            let mut state = self.session.borrow_mut();

            let Some(s) = state.as_mut() else {
                return;
            };

            let seconds = s.elapsed_ms.load(Ordering::Relaxed) / 1000;

            let mut reply = None;

            if let Some(job) = s.job.as_ref() {
                match job.try_recv() {
                    Ok(value) => reply = Some(value),

                    Err(TryRecvError::Empty) => {}

                    Err(TryRecvError::Disconnected) => {
                        reply = Some(Reply::Recorded(Err("后台媒体任务异常结束".into())));
                    }
                }
            }

            let join = if reply.is_some() {
                s.job = None;
                s.join.take()
            } else {
                None
            };

            (seconds, reply, s.discard, join)
        };

        if self.bar.get_phase() != 4 {
            self.bar
                .set_elapsed(format!("{:02}:{:02}", seconds / 60, seconds % 60).into());
        }

        // 收到完成消息后，等待后台线程彻底退出
        if let Some(handle) = join {
            if handle.join().is_err() {
                self.close();
                notify("后台媒体任务异常", "视频任务线程异常退出");
                return;
            }
        }

        if discard && reply.is_some() {
            self.close();
            return;
        }

        match reply {
            Some(Reply::Recorded(Ok(Some(duration)))) => {
                if let Err(e) = self.open_preview(duration) {
                    notify("视频预览失败", &e.to_string());
                }
            }

            Some(Reply::Recorded(Ok(None))) => {
                // 取消退出已由 discard 处理，重录只返回准备状态。
                if let Err(e) = self.prepare() {
                    self.close();
                    notify("重新录制失败", &e.to_string());
                }
            }

            Some(Reply::Recorded(Err(e))) => {
                self.close();

                notify("录屏失败", &e);
            }

            Some(Reply::Exported(Ok(()))) => {
                self.close();
            }

            Some(Reply::Exported(Err(e))) => {
                self.bar.set_busy(false);

                notify("视频保存失败", &e);
            }

            None => {}
        }

        self.update_player();
    }

    // 在原选区内播放，保留选框和工具栏窗口。
    fn open_preview(&self, duration: f64) -> Result<()> {
        let state = self.session.borrow();
        let s = state.as_ref().ok_or("录屏会话已经关闭")?;
        let path = s.cache.path().join("record.mp4");

        self.bar.set_duration_seconds(duration as f32);
        self.bar.set_trim_start(0.);
        self.bar.set_trim_end(duration as f32);
        self.bar.set_position_seconds(0.);
        self.bar.set_speed(10);
        self.bar.set_phase(4);
        self.overlay.set_phase(4);
        self.place_bar(s.spec, s.scale)?;

        let player = self
            .overlay
            .window()
            .with_winit_window(|window| Player::new(win32_handle(window)?, &path, s.spec.crop))
            .ok_or("录屏选区窗口尚未就绪")??;

        *self.player.borrow_mut() = Some(player);
        // 倍速播放时更频繁地刷新进度，并及时在裁剪终点暂停。
        self.timer.set_interval(Duration::from_millis(25));
        Ok(())
    }

    fn play_toggle(&self) -> Result<()> {
        let state = self.player.borrow();

        let Some(player) = state.as_ref() else {
            return Ok(());
        };

        if !player.ready() {
            return Ok(());
        }

        if player.playing() {
            player.pause()?;
        } else {
            let start = self.bar.get_trim_start() as f64;
            let end = self.bar.get_trim_end() as f64;

            let position = player.position();

            if position < start || position >= end {
                player.seek(start)?;
            }

            player.play(self.bar.get_rate() as f64)?;
        }

        Ok(())
    }

    fn update_player(&self) {
        let mut state = self.player.borrow_mut();

        let Some(player) = state.as_mut() else {
            return;
        };

        if player.failed() {
            self.bar.set_ready(false);
            self.bar.set_playing(false);

            // 预览失败时仍保留视频文件和保存功能
            state.take();

            return;
        }

        self.bar.set_ready(player.ready());

        if !player.ready() || self.bar.get_dragging() {
            return;
        }

        let position = player.position();

        let end = self.bar.get_trim_end() as f64;
        if player.playing() && position >= end {
            let _ = player.pause();
            let _ = player.seek(end);
        }
        if position.is_finite() {
            self.bar.set_position_seconds(
                (position as f32).clamp(self.bar.get_trim_start(), self.bar.get_trim_end()),
            );
        }

        self.bar.set_playing(player.playing());
    }

    // 保存视频
    fn save(&self) -> Result<()> {
        if self.bar.get_busy() || self.saving_dialog.get() {
            return Ok(());
        }

        if let Some(player) = self.player.borrow().as_ref() {
            let _ = player.pause();
        }

        let cache = {
            let state = self.session.borrow();

            let s = state.as_ref().ok_or("录屏会话已经关闭")?;

            s.cache.clone()
        };

        let start = self.bar.get_trim_start() as f64;
        let end = self.bar.get_trim_end() as f64;

        if end <= start {
            return Err("裁剪范围无效".into());
        }

        let quality = self.bar.get_quality();
        let speed = self.bar.get_speed() as u32;
        let stamp = local_timestamp();

        self.saving_dialog.set(true);
        self.bar.set_busy(true);

        let selected = self
            .bar
            .window()
            .with_winit_window(|w| rfd::FileDialog::new().set_parent(w))
            .unwrap_or_default()
            .set_title("保存录屏")
            .add_filter("MP4 视频", &["mp4"])
            .set_file_name(format!("record_{stamp}.mp4"))
            .save_file();

        self.saving_dialog.set(false);

        let Some(mut destination) = selected else {
            self.bar.set_busy(false);
            return Ok(());
        };

        if destination.extension().is_none() {
            destination.set_extension("mp4");
        }

        if !destination
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("mp4"))
        {
            self.bar.set_busy(false);

            return Err("请使用 .mp4 扩展名".into());
        }

        let (tx, rx) = mpsc::channel();

        // 视频导出放在后台，避免阻塞 Slint
        let handle = std::thread::Builder::new()
            .name("utools-video-export".into())
            .spawn(move || {
                let source = cache.path().join("record.mp4");

                let result =
                    record_native::export_video(&source, &destination, start, end, quality, speed)
                        .map_err(|e| e.to_string());

                let _ = tx.send(Reply::Exported(result));
            });

        let handle = match handle {
            Ok(handle) => handle,

            Err(e) => {
                self.bar.set_busy(false);
                return Err(e.into());
            }
        };

        if let Some(s) = self.session.borrow_mut().as_mut() {
            s.job = Some(rx);
            s.join = Some(handle);
        }

        Ok(())
    }

    // 取消及释放资源
    fn cancel(&self) {
        // 正在导出时避免删除原始录屏文件
        if self.saving_dialog.get() || self.bar.get_busy() {
            return;
        }

        let waiting = {
            let mut state = self.session.borrow_mut();

            if let Some(s) = state.as_mut() {
                if s.job.is_some() {
                    s.discard = true;

                    s.control.store(CANCELLED, Ordering::Relaxed);

                    true
                } else {
                    false
                }
            } else {
                false
            }
        };

        if waiting {
            let _ = self.overlay.hide();
            let _ = self.bar.hide();
        } else {
            self.close();
        }
    }

    fn close(&self) {
        self.timer.stop();

        // 先通知后台线程退出
        let mut session = self.session.borrow_mut().take();

        if let Some(s) = session.as_mut() {
            s.control.store(CANCELLED, Ordering::SeqCst);

            // 等待后台线程完成资源释放
            if let Some(handle) = s.join.take() {
                if handle.join().is_err() {
                    debug_log!("[REC] Worker shutdown failed");
                }
            }
        }

        // 播放器关闭文件后才能删除临时目录。
        self.player.borrow_mut().take();
        drop(session);

        let _ = self.menu.hide();
        let _ = self.bar.hide();
        let _ = self.overlay.hide();

        // 回调只持有弱引用，当前回调返回后即销毁所有录屏窗口。
        if let Some(owner) = self.owner.upgrade() {
            owner.active.borrow_mut().take();
        }
    }
}

/* =================================
 * 设置窗口穿透及录屏排除
 * ================================= */

fn configure_window(window: &slint::Window, through: bool) -> Result<()> {
    window
        .with_winit_window(|w| -> Result<()> {
            w.set_cursor_hittest(!through)?;

            prepare_tool_window(w);
            let hwnd = win32_handle(w)?;

            unsafe {
                SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)?;
            }

            Ok(())
        })
        .ok_or("录屏窗口尚未就绪")?
}

/* =================================
 * 退出清理机制
 * ================================= */

impl Drop for Manager {
    fn drop(&mut self) {
        self.timer.stop();

        // 先通知后台线程停止
        if let Some(session) = self.session.get_mut().as_mut() {
            session.control.store(CANCELLED, Ordering::SeqCst);
            if let Some(handle) = session.join.take() {
                if handle.join().is_err() {
                    debug_log!("[REC] Background worker panicked");
                }
            }
        }

        // 最后关闭播放器，释放 Media Engine
        self.player.get_mut().take();
    }
}
