//! 增强权限进程接管输入和 KVM 会话。管道只接受预定义操作，不接受键鼠事件或任意命令。
use super::{Bindings, Config, Manager, SHORTCUTS, kvm};
use crate::{
    AppTray, Result, Theme,
    mouse::native::{self, Host, Input, Listener},
    utils::{notify, wide_path},
};
use serde::{Deserialize, Serialize};
use slint::ComponentHandle;
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    env,
    io::{self, BufReader, PipeReader, PipeWriter, Write},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::null_mut,
    rc::Rc,
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};
use windows_sys::{
    Win32::{
        Foundation::*,
        System::Threading::*,
        UI::{HiDpi::*, Shell::*, WindowsAndMessaging::*},
    },
    core::w,
};

#[derive(Serialize, Deserialize)]
enum Control {
    Kvm(kvm::Command),
    ScreenLock(bool),
    Selecting(bool),
    Refresh { color: u32, keys: Option<bool> },
    Suspend,
    Completed(bool),
}

#[derive(Serialize, Deserialize)]
enum Reply {
    Kvm(kvm::State),
    Keys(Vec<bool>),
    Builtin(usize),
    Zone,
    Command(isize, Vec<String>, bool),
}

fn send(mut pipe: &PipeWriter, value: impl Serialize) -> Result<()> {
    pipe.write_all(&serde_json::to_vec(&value)?)?;
    Ok(())
}

fn receive<T: serde::de::DeserializeOwned>(pipe: PipeReader) -> impl Iterator<Item = T> {
    serde_json::Deserializer::from_reader(BufReader::new(pipe))
        .into_iter()
        .map_while(std::result::Result::ok)
}

// 截图和 OCR 的生命周期有交叠。第一层在异步取图前暂停手势，最后一层退出时恢复。
thread_local! {
    static SELECTIONS: Cell<usize> = const { Cell::new(0) };
}

pub(crate) struct Selection {
    _lock: Option<kvm::ScreenLock>,
}

impl Selection {
    pub(crate) fn begin() -> Self {
        if SELECTIONS.replace(SELECTIONS.get() + 1) == 0 {
            Self::relay(true);
        }
        Self {
            _lock: kvm::ScreenLock::acquire(),
        }
    }

    pub(crate) fn active() -> bool {
        SELECTIONS.get() != 0
    }

    fn relay(active: bool) {
        if let Some(m) = super::OWNER.with_borrow(std::rc::Weak::upgrade) {
            if let Some(h) = m.helper.borrow().as_ref() {
                let _ = send(h.control.as_ref().unwrap(), Control::Selecting(active));
            } else if let Some(listener) = m.listener.borrow().as_ref() {
                listener.selecting(active);
            }
        }
    }
}

impl Drop for Selection {
    fn drop(&mut self) {
        if SELECTIONS.replace(SELECTIONS.get() - 1) == 1 {
            Self::relay(false);
        }
    }
}

pub(super) struct Helper {
    child: OwnedHandle,
    control: Option<Arc<PipeWriter>>,
    feedback: mpsc::Receiver<Vec<bool>>,
}

impl Helper {
    fn start(tray: slint::Weak<AppTray>) -> Result<Self> {
        let (input, control) = io::pipe()?;
        let (events, output) = io::pipe()?;
        let exe = wide_path(&env::current_exe()?);
        let args = format!(
            "--input-helper {} {} {}",
            std::process::id(),
            input.as_raw_handle() as usize,
            output.as_raw_handle() as usize
        );
        let params: Vec<_> = args.encode_utf16().chain([0]).collect();
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: w!("runas"),
            lpFile: exe.as_ptr(),
            lpParameters: params.as_ptr(),
            nShow: SW_HIDE,
            ..Default::default()
        };
        if unsafe { ShellExecuteExW(&mut info) } == 0 || info.hProcess.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let child = unsafe { OwnedHandle::from_raw_handle(info.hProcess) };
        let (tx, feedback) = mpsc::channel();
        let control = Arc::new(control);
        let channel = Arc::downgrade(&control);
        let helper = Self {
            child,
            control: Some(control),
            feedback,
        };
        thread::Builder::new().spawn(move || {
            for reply in receive(events) {
                match reply {
                    Reply::Kvm(state) => {
                        let active = channel.clone();
                        let _ = tray.upgrade_in_event_loop(move |_| {
                            if active.strong_count() != 0 {
                                kvm::apply_state(state);
                            }
                        });
                    }
                    Reply::Keys(v) => {
                        if tx.send(v).is_err() {
                            break;
                        }
                    }
                    Reply::Builtin(i) => {
                        let _ = tray.upgrade_in_event_loop(move |t| super::builtin(&t, i));
                    }
                    Reply::Zone => {
                        let _ = tray.upgrade_in_event_loop(|t| t.invoke_show_zone());
                    }
                    Reply::Command(monitor, row, wait) => {
                        let reply = channel.clone();
                        let _ = tray.upgrade_in_event_loop(move |t| {
                            let ok = native::app_command(&t, monitor, &row);
                            if wait && let Some(pipe) = reply.upgrade() {
                                let _ = send(&pipe, Control::Completed(ok));
                            }
                        });
                    }
                }
            }
            // 主动关闭或切换时旧通道已释放，忽略迟到的退出通知。
            let _ = tray.upgrade_in_event_loop(move |t| {
                if channel.strong_count() != 0 {
                    t.invoke_input_stopped();
                }
            });
        })?;
        helper.request(Control::Suspend)?;
        if Selection::active() {
            send(helper.control.as_ref().unwrap(), Control::Selecting(true))?;
        }
        // 确认辅助进程已复制两个管道端点，再释放本地副本。
        drop((input, output));
        Ok(helper)
    }

    fn request(&self, control: Control) -> Result<Vec<bool>> {
        send(self.control.as_ref().unwrap(), control)?;
        Ok(self.feedback.recv_timeout(Duration::from_secs(3))?)
    }

    pub(super) fn screen_lock(&self, locked: bool) {
        let _ = send(self.control.as_ref().unwrap(), Control::ScreenLock(locked));
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        self.control.take();
        // 等待辅助进程注销热键，再由主进程接管。
        unsafe {
            WaitForSingleObject(self.child.as_raw_handle(), 1000);
        }
    }
}

impl Manager {
    pub(super) fn send_kvm(&self, cmd: kvm::Command) -> Result<()> {
        if !self.config.borrow().admin {
            return Err("请先开启增强权限兼容".into());
        }
        let helper = self.helper.borrow();
        let pipe = helper
            .as_ref()
            .and_then(|h| h.control.as_ref())
            .ok_or("增强权限进程未启动")?;
        send(pipe, Control::Kvm(cmd))
    }

    pub(crate) fn stop_input(&self) {
        kvm::RECEIVING.set(false);
        let session = self.kvm.take();
        if let Some(s) = session {
            s.close();
        }
        self.helper.borrow_mut().take();
        self.listener.borrow_mut().take();
        self.keys.borrow_mut().suspend();
    }

    pub(super) fn input_failed(&self, reason: &str) {
        self.stop_input();
        self.config.borrow_mut().admin = false;
        if let Some(ui) = self.window.borrow().upgrade() {
            ui.set_admin(false);
        }
        notify("已恢复普通权限输入", reason);
    }

    pub(super) fn suspend_helper(&self) {
        let result = self
            .helper
            .borrow()
            .as_ref()
            .map(|h| h.request(Control::Suspend));
        if let Some(Err(e)) = result {
            self.input_failed(&e.to_string());
            self.apply_gestures(&self.config.borrow().mouse);
        }
    }

    pub(super) fn sync_helper(&self, register: bool, check_local: bool) -> Result<bool> {
        let color = self
            .capture
            .upgrade()
            .map(|ui| {
                let c = ui.global::<Theme>().get_region_border();
                u32::from_le_bytes([c.red(), c.green(), c.blue(), 0])
            })
            .unwrap_or_default();
        native::set_color(color);
        if !self.config.borrow().admin || unsafe { IsUserAnAdmin() != 0 } {
            self.helper.borrow_mut().take();
            return Ok(false);
        }
        let start = self.helper.borrow().is_none();
        if start {
            let started = Helper::start(self.tray.clone())?;
            self.listener.borrow_mut().take();
            self.keys.borrow_mut().suspend();
            self.helper.replace(Some(started));
        }
        let keys = (register || start).then_some(check_local);
        let conflicts = self
            .helper
            .borrow()
            .as_ref()
            .unwrap()
            .request(Control::Refresh { color, keys })?;
        if conflicts.len() != SHORTCUTS.len() + self.config.borrow().hotkeys.len() {
            return Err("辅助进程配置不同步".into());
        }
        self.keys.borrow_mut().conflicts = conflicts;
        Ok(true)
    }
}

#[derive(Clone)]
pub(crate) struct Output(Rc<PipeWriter>);

impl Output {
    pub(crate) fn show_zone(&self) {
        let _ = send(&self.0, Reply::Zone);
    }

    pub(crate) fn command(
        &self,
        monitor: isize,
        row: Vec<String>,
        wait: bool,
        resume: impl FnOnce() + 'static,
    ) {
        if send(&self.0, Reply::Command(monitor, row, wait)).is_ok() && wait {
            // 组合动作按顺序执行，主程序打开失败时不继续发送按键。
            PENDING.with_borrow_mut(|q| q.push_back(Box::new(resume)));
        }
    }
}

// 辅助进程不启动 Slint，沿用 Win32 消息循环处理组合键释放和指令延时。
thread_local! {
    static PENDING: RefCell<VecDeque<Box<dyn FnOnce()>>> = RefCell::default();
    static TIMERS: RefCell<HashMap<usize, Box<dyn FnOnce()>>> = RefCell::default();
}

pub(crate) fn after(ms: u32, task: impl FnOnce() + 'static) {
    let id = unsafe { SetTimer(null_mut(), 0, ms, None) };
    if id != 0 {
        TIMERS.with_borrow_mut(|t| t.insert(id, Box::new(task)));
    }
}

pub fn run(mut args: impl Iterator<Item = std::ffi::OsString>) -> Result<()> {
    if unsafe { IsUserAnAdmin() } == 0 {
        return Err("辅助进程需要管理员权限".into());
    }
    let mut next = || -> Result<usize> {
        Ok(args
            .next()
            .ok_or("缺少输入参数")?
            .to_string_lossy()
            .parse()?)
    };
    let pid = u32::try_from(next()?)?;
    let parent = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_DUP_HANDLE,
            0,
            pid,
        )
    };
    if parent.is_null() {
        return Err(io::Error::last_os_error().into());
    }
    let parent = unsafe { OwnedHandle::from_raw_handle(parent) };
    let exe = env::current_exe()?;
    if native::process_path(parent.as_raw_handle()).as_ref() != Some(&exe) {
        return Err("主程序路径不一致".into());
    }
    let mut endpoint = || -> Result<OwnedHandle> {
        let mut handle = null_mut();
        unsafe {
            if DuplicateHandle(
                parent.as_raw_handle(),
                next()? as HANDLE,
                GetCurrentProcess(),
                &mut handle,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            ) == 0
            {
                return Err(io::Error::last_os_error().into());
            }
            Ok(OwnedHandle::from_raw_handle(handle))
        }
    };
    let control = PipeReader::from(endpoint()?);
    let out = Output(Rc::new(PipeWriter::from(endpoint()?)));
    drop(parent);
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let host = Host::Helper(out.clone());
    let mut keys = Bindings::new()?;
    let mut listener: Option<Listener> = None;
    let mut current: Option<Config> = None;
    let id = unsafe { GetCurrentThreadId() };
    let mut kvm = None;
    let mut _app_lock = None;
    let mut suspended = false;
    let mut registered = None;
    let path = exe.with_file_name("settings.json");
    enum Event {
        Control(Control),
        Mouse(Input),
        Kvm(kvm::State),
    }
    let (tx, rx) = mpsc::channel();
    let post = move |event| {
        if tx.send(event).is_ok() {
            unsafe {
                PostThreadMessageW(id, WM_APP, 0, 0);
            }
        }
    };
    let report = post.clone();
    let report = move |state| report(Event::Kvm(state));
    let enqueue = post.clone();
    thread::Builder::new().spawn(move || {
        for cmd in receive(control) {
            enqueue(Event::Control(cmd));
        }
        // 管道在正常退出和主进程意外退出时都会关闭。
        unsafe {
            PostThreadMessageW(id, WM_QUIT, 0, 0);
        }
    })?;
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
        match msg.message {
            KVM_ACTIVE if msg.hwnd.is_null() => {
                suspended = msg.wParam != 0;
                if suspended {
                    keys.suspend();
                } else if let (Some(local), Some(config)) = (registered, current.as_ref()) {
                    keys.register(config, local);
                }
            }
            WM_APP if msg.hwnd.is_null() => match rx.try_recv() {
                Ok(Event::Kvm(state)) => {
                    kvm::RECEIVING.set(state.receiving);
                    send(&out.0, Reply::Kvm(state))?;
                }
                Ok(Event::Mouse(event)) => host.handle(event),
                Ok(Event::Control(cmd)) => {
                    match cmd {
                        Control::Selecting(active) => {
                            SELECTIONS.set(usize::from(active));
                            if let Some(listener) = &listener {
                                listener.selecting(active);
                            }
                            continue;
                        }
                        Control::ScreenLock(locked) => {
                            _app_lock = locked.then(kvm::ScreenLock::acquire).flatten();
                            continue;
                        }
                        Control::Completed(ok) => {
                            if let Some(resume) = PENDING.with_borrow_mut(|q| q.pop_front())
                                && ok
                            {
                                resume();
                            }
                            continue;
                        }
                        Control::Kvm(cmd) => {
                            if kvm.is_none() {
                                if matches!(cmd, kvm::Command::Closed) {
                                    continue;
                                }
                                let Some(config) = &current else { continue };
                                kvm = Some(kvm::Worker::start(id, config.clone(), report.clone())?);
                            }
                            kvm::post(cmd)?;
                            continue;
                        }
                        Control::Suspend => {
                            registered = None;
                            keys.suspend();
                        }
                        Control::Refresh {
                            color,
                            keys: register,
                        } => {
                            let config = Config::read(&path)?;
                            if !config.admin {
                                break;
                            }
                            if current.is_none()
                                && super::data::Data::load()
                                    .is_ok_and(|d| !d.kvm.sender && d.kvm.enabled)
                            {
                                kvm = Some(kvm::Worker::start(id, config.clone(), report.clone())?);
                            }
                            native::set_color(color);
                            let enqueue = post.clone();
                            Listener::sync(&mut listener, &config.mouse, move |e| {
                                enqueue(Event::Mouse(e))
                            })?;
                            if let Some(local) = register {
                                registered = Some(local);
                                if !suspended {
                                    keys.register(&config, local);
                                } else {
                                    keys.conflicts
                                        .resize(SHORTCUTS.len() + config.hotkeys.len(), false);
                                }
                            }
                            current = Some(config);
                        }
                    }
                    send(&out.0, Reply::Keys(keys.conflicts.clone()))?;
                }
                Err(_) => {}
            },
            WM_HOTKEY => {
                if let Some(i) = keys.index(msg.wParam as u32) {
                    if i < SHORTCUTS.len() {
                        send(&out.0, Reply::Builtin(i))?;
                    } else if let Some(action) = current
                        .as_ref()
                        .and_then(|c| c.hotkeys.get(i - SHORTCUTS.len()))
                    {
                        native::hotkey(host.clone(), action.clone());
                    }
                }
            }
            WM_TIMER if msg.hwnd.is_null() => {
                if let Some(task) = TIMERS.with_borrow_mut(|t| t.remove(&msg.wParam)) {
                    unsafe {
                        KillTimer(null_mut(), msg.wParam);
                    }
                    task();
                }
            }
            _ => unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            },
        }
    }
    Ok(())
}

pub(super) const KVM_ACTIVE: u32 = WM_APP + 12;

#[cfg(test)]
#[path = "tests/input.rs"]
mod tests;
