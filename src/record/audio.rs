use super::{Recorder, save_dialog};
use crate::{
    AudioRecorder, Result,
    record_native::{CANCELLED, PAUSED, RUNNING, STOPPED, audio::Recording},
    utils::{center_window, fit_position, focus_window, notify, prepare_tool_window, work_area},
};
use slint::{ComponentHandle, Timer, TimerMode, winit_030::WinitWindowAccessor};
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
    sync::{Arc, atomic::Ordering::Relaxed},
    thread::{self, JoinHandle},
    time::Duration,
};
use tempfile::TempPath;

type AudioJob = JoinHandle<std::result::Result<Option<TempPath>, String>>;

pub(super) struct Manager {
    owner: Weak<Recorder>,
    ui: AudioRecorder,
    recording: Arc<Recording>,
    job: RefCell<Option<AudioJob>>,
    file: RefCell<Option<TempPath>>,
    timer: Timer,
}

impl Recorder {
    pub async fn open_audio(self: &Rc<Self>) -> Result<()> {
        if let Some(m) = self.audio.borrow().as_ref() {
            m.ui.window().set_minimized(false);
            focus_window(m.ui.window());
            return Ok(());
        }
        let ui = crate::settings::themed(AudioRecorder::new()?);
        let window = ui.window().winit_window().await?;
        prepare_tool_window(&window);
        crate::utils::exclude_global_mouse(crate::utils::win32_handle(&window)?);
        center_window(ui.window(), &window);
        let weak = ui.as_weak();
        ui.on_resize(move |width, height| {
            if let Some(ui) = weak.upgrade() {
                let w = ui.window();
                let size = slint::LogicalSize::new(width, height).to_physical(w.scale_factor());
                let pos = w.position();
                if let Some(Some(area)) = w.with_winit_window(|win| work_area(win, pos)) {
                    w.set_position(fit_position(pos, size, area));
                }
                w.set_size(size);
            }
        });
        let window = Arc::downgrade(&window);
        ui.on_move_window(move || {
            if let Some(window) = window.upgrade() {
                let _ = window.drag_window();
            }
        });
        let m = Rc::new(Manager {
            owner: Rc::downgrade(self),
            ui,
            recording: Arc::default(),
            job: RefCell::default(),
            file: RefCell::default(),
            timer: Timer::default(),
        });
        let weak = Rc::downgrade(&m);
        m.ui.on_action(move |action| {
            if let Some(m) = weak.upgrade()
                && let Err(e) = m.action(action)
            {
                notify("录音操作失败", &e.to_string());
            }
        });
        let weak = Rc::downgrade(&m);
        m.ui.window().on_close_requested(move || {
            if let Some(m) = weak.upgrade() {
                m.request_close();
            }
            slint::CloseRequestResponse::KeepWindowShown
        });
        m.ui.show()?;
        self.audio.replace(Some(m));
        Ok(())
    }
}

impl Manager {
    fn action(self: &Rc<Self>, action: i32) -> Result<()> {
        let phase = self.ui.get_phase();
        match (action, phase) {
            (0, 0) => {
                let system = self.ui.get_system_audio();
                let mic = self.ui.get_microphone();
                let recording = self.recording.clone();
                recording.mode.store(RUNNING, Relaxed);
                let job = thread::Builder::new()
                    .name("utools-audio".into())
                    .spawn(move || recording.record(system, mic).map_err(|e| e.to_string()))?;
                self.job.replace(Some(job));
                self.ui.set_phase(1);
                let weak = Rc::downgrade(self);
                self.timer
                    .start(TimerMode::Repeated, Duration::from_millis(80), move || {
                        if let Some(m) = weak.upgrade() {
                            m.poll();
                        }
                    });
            }
            (0, 1) => self.control(PAUSED, 2),
            (0, 2) => self.control(RUNNING, 1),
            (1, 1 | 2) => self.control(STOPPED, 3),
            (1, 4) => self.save()?,
            (3, 1 | 2) => self.control(CANCELLED, 3),
            (3, 4) => self.reset(),
            _ => {}
        }
        Ok(())
    }

    fn control(&self, mode: u8, phase: i32) {
        self.recording.mode.store(mode, Relaxed);
        if let Some(job) = self.job.borrow().as_ref() {
            job.thread().unpark();
        }
        self.ui.set_phase(phase);
    }

    fn poll(&self) {
        self.ui
            .set_seconds((self.recording.elapsed_ms.load(Relaxed) / 1000) as i32);
        let peak = self.recording.peak.swap(0, Relaxed);
        self.ui.set_level(if peak == 0 || self.ui.get_phase() != 1 {
            -96
        } else {
            (20. * (peak as f32 / 32768.).log10()).round() as i32
        });
        let Some(job) = self.job.borrow_mut().take_if(|job| job.is_finished()) else {
            return;
        };
        self.timer.stop();
        let result = job
            .join()
            .unwrap_or_else(|_| Err("录音线程异常退出".into()));
        match result {
            Ok(Some(file)) => {
                self.file.replace(Some(file));
                self.ui.set_phase(4);
                if let Err(e) = self.save() {
                    notify("保存录音失败", &e.to_string());
                }
            }
            Ok(None) => self.reset(),
            Err(e) => {
                self.reset();
                notify("录音失败", &e);
            }
        }
    }

    fn save(&self) -> Result<()> {
        let Some(path) = save_dialog(self.ui.window(), "保存录音", "M4A 音频", "m4a")? else {
            return Ok(());
        };
        if let Some(file) = self.file.borrow().as_ref() {
            std::fs::copy(file, path)?;
            self.close();
        }
        Ok(())
    }

    fn reset(&self) {
        self.file.take();
        self.recording.elapsed_ms.store(0, Relaxed);
        self.recording.peak.store(0, Relaxed);
        self.ui.set_seconds(0);
        self.ui.set_level(-96);
        self.ui.set_phase(0);
    }

    fn request_close(self: &Rc<Self>) {
        let message = match self.ui.get_phase() {
            0 => return self.close(),
            3 => return,
            4 => "录音尚未保存，确定放弃并关闭窗口吗？",
            _ => "关闭窗口将停止录音并丢弃本次内容，确定关闭吗？",
        };
        let weak = Rc::downgrade(self);
        crate::settings::prompt(
            Some(&self.ui),
            "关闭录音",
            message,
            "放弃并关闭",
            true,
            move || {
                if let Some(m) = weak.upgrade() {
                    m.close();
                }
            },
        );
    }

    fn close(&self) {
        self.timer.stop();
        let _ = self.ui.hide();
        if let Some(owner) = self.owner.upgrade() {
            owner.audio.take();
        }
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            self.recording.mode.store(CANCELLED, Relaxed);
            job.thread().unpark();
            let _ = job.join();
        }
    }
}
