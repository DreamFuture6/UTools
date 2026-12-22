//! Windows 全局右键手势。钩子线程只收集鼠标点，按帧识别和绘制。
use super::{
    Action, Config,
    recognizer::{self, Point},
};
use crate::{AppTray, Result, settings::input, utils::notify};
use std::{
    cell::RefCell,
    ptr::{null, null_mut},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{LibraryLoader::GetModuleHandleW, Threading::*},
        UI::{Input::KeyboardAndMouse::*, Shell::ShellExecuteW, WindowsAndMessaging::*},
    },
    core::w,
};

#[path = "overlay.rs"]
mod overlay;

pub fn set_color(color: u32) {
    overlay::COLOR.store(color, std::sync::atomic::Ordering::Relaxed);
}

pub enum Input {
    Run(Target, super::Commands, usize),
    Zone,
}

#[derive(Clone)]
pub enum Host {
    App(slint::Weak<AppTray>),
    Helper(input::Output),
}

impl Host {
    fn after(self, ms: u32, task: impl FnOnce(Self) + 'static) {
        match &self {
            Self::App(_) => {
                slint::Timer::single_shot(Duration::from_millis(ms.into()), move || task(self))
            }
            Self::Helper(_) => input::after(ms, move || task(self)),
        }
    }

    pub fn handle(&self, event: Input) {
        match event {
            Input::Zone => match self {
                Self::App(w) => {
                    if let Some(t) = w.upgrade() {
                        t.invoke_show_zone();
                    }
                }
                Self::Helper(out) => out.show_zone(),
            },
            Input::Run(target, commands, count) => {
                for _ in 1..count {
                    execute(self.clone(), target, commands.clone().into_iter());
                }
                execute(self.clone(), target, commands.into_iter());
            }
        }
    }
}

type Dispatch = Arc<dyn Fn(Input) + Send + Sync>;
type Shared = Arc<Mutex<Arc<Config>>>;
pub struct Listener {
    config: Shared,
    id: u32,
    worker: Option<thread::JoinHandle<()>>,
}

impl Listener {
    pub fn sync(
        slot: &mut Option<Self>,
        c: &Config,
        dispatch: impl Fn(Input) + Send + Sync + 'static,
    ) -> Result<()> {
        if !c.enabled && !c.shake_enabled() && !c.triggers.iter().any(|t| t.enabled) {
            slot.take();
        } else if let Some(active) = slot {
            active.update(c);
        } else {
            *slot = Some(Self::start(c, dispatch)?);
        }
        Ok(())
    }

    fn start(config: &Config, dispatch: impl Fn(Input) + Send + Sync + 'static) -> Result<Self> {
        let dispatch: Dispatch = Arc::new(dispatch);
        let config = Arc::new(Mutex::new(Arc::new(config.clone())));
        let shared = config.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("mouse-gesture".into())
            .spawn(move || unsafe {
                let mut msg = MSG::default();
                PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
                let hook =
                    SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), GetModuleHandleW(null()), 0);
                if hook.is_null() {
                    let _ = tx.send(Err(std::io::Error::last_os_error()));
                    return;
                }
                STATE.set(Some(State {
                    config: shared.lock().unwrap().clone(),
                    dispatch: dispatch.clone(),
                    zones: Zones::default(),
                    stroke: None,
                    timer: 0,
                    cancelled: false,
                }));
                let _ = tx.send(Ok(GetCurrentThreadId()));
                let mut overlay = None;
                while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                    if msg.hwnd.is_null() && msg.message == WM_APP + 1 {
                        STATE.with_borrow_mut(|s| {
                            s.as_mut().unwrap().config = shared.lock().unwrap().clone()
                        });
                        continue;
                    }
                    if msg.hwnd.is_null() && (msg.message == WM_TIMER || msg.message == WM_APP) {
                        let event = STATE.with_borrow_mut(|cell| cell.as_mut().unwrap().tick());
                        match event {
                            Event::Draw(frame) => {
                                let view =
                                    overlay.get_or_insert_with(|| overlay::Overlay::new(&frame));
                                view.paint(&frame);
                            }
                            Event::Idle => {}
                            Event::Click(released) => right_click(released),
                            Event::End(action) => {
                                overlay = None;
                                if let Some((target, action)) = action {
                                    dispatch(Input::Run(target, action.commands, 1));
                                }
                            }
                        }
                    } else {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                UnhookWindowsHookEx(hook);
                STATE.take();
            })?;
        let id = rx.recv()??;
        Ok(Self {
            config,
            id,
            worker: Some(worker),
        })
    }

    fn update(&self, c: &Config) {
        let mut stored = self.config.lock().unwrap();
        if stored.as_ref() != c {
            *stored = Arc::new(c.clone());
            unsafe {
                PostThreadMessageW(self.id, WM_APP + 1, 0, 0);
            }
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        unsafe {
            PostThreadMessageW(self.id, WM_QUIT, 0, 0);
        }
        // 等待钩子卸载，不在应用退出后留下消息循环。
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn program(hwnd: HWND) -> Option<String> {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let path = process_path(handle);
        CloseHandle(handle);
        Some(path?.file_name()?.to_string_lossy().into_owned())
    }
}

pub fn process_path(handle: HANDLE) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut buf = [0u16; 1024];
    let mut n = buf.len() as u32;
    (unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut n) } != 0)
        .then(|| std::ffi::OsString::from_wide(&buf[..n as usize]).into())
}

fn title(hwnd: HWND) -> String {
    let mut buf = [0; 512];
    // 钩子也处理本进程的窗口，直接读标题，避免同步等待 UI 线程处理 WM_GETTEXT。
    let n = unsafe { InternalGetWindowText(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..n as usize])
}

pub fn windows() -> Vec<(String, String)> {
    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> i32 {
        unsafe {
            if !ignores_mouse(hwnd)
                && IsWindowVisible(hwnd) != 0
                && GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW == 0
                && let Some(exe) = program(hwnd)
            {
                let caption = title(hwnd);
                if !caption.is_empty() {
                    (*(data as *mut Vec<(String, String)>)).push((exe, caption));
                }
            }
        }
        1
    }
    let mut rows: Vec<(String, String)> = vec![];
    unsafe {
        EnumWindows(Some(collect), &mut rows as *mut _ as isize);
    }
    rows.sort_unstable();
    rows.dedup();
    rows
}

fn window_class(hwnd: HWND) -> String {
    let mut class = [0; 64];
    let n = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
    String::from_utf16_lossy(&class[..n as usize])
}

fn fullscreen(hwnd: HWND, screen: RECT) -> bool {
    unsafe {
        if hwnd.is_null()
            || hwnd == GetShellWindow()
            || hwnd == GetDesktopWindow()
            || matches!(window_class(hwnd).as_str(), "WorkerW" | "Progman")
        {
            return false;
        }
        let mut bounds = RECT::default();
        let mut origin = POINT::default();
        GetClientRect(hwnd, &mut bounds) != 0
            && ClientToScreen(hwnd, &mut origin) != 0
            && origin.x <= screen.left
            && origin.y <= screen.top
            && origin.x + bounds.right >= screen.right
            && origin.y + bounds.bottom >= screen.bottom
    }
}

// 按实际移动的弧长采样，屏幕绘制和手势识别共用同一条轨迹。
const SAMPLE_STEP: f32 = 4.;
const MAX_LENGTH: f32 = 4096.;

// 窗口指令作用于目标窗口，亮度指令始终使用触发时的屏幕。
#[derive(Clone, Copy, Default)]
pub struct Target {
    window: isize,
    monitor: isize,
}

struct Stroke {
    config: Arc<Config>,
    target: Target,
    group: Option<usize>,
    screen: RECT,
    points: Vec<Point>,
    cursor: Point,
    length: f32,
    last: Instant,
    dirty: bool,
    released: Option<Instant>,
}

fn monitor(pt: POINT) -> Option<(isize, RECT)> {
    let handle = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    Some((handle as isize, monitor_rect(handle)?))
}

fn monitor_rect(handle: HMONITOR) -> Option<RECT> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    (unsafe { GetMonitorInfoW(handle, &mut info) } != 0).then_some(info.rcMonitor)
}

fn allowed(config: &Config, target: HWND, exe: &str) -> bool {
    if config.excluded.iter().any(|r| r.contains('|')) {
        config.allows(exe, &title(target))
    } else {
        config.allows(exe, "")
    }
}

fn ignores_mouse(hwnd: HWND) -> bool {
    unsafe {
        !GetPropW(hwnd, w!("UTools.Pin")).is_null()
            || !GetPropW(hwnd, crate::utils::IGNORE_MOUSE).is_null()
    }
}

impl Stroke {
    fn begin(pt: POINT, config: Arc<Config>) -> Option<Self> {
        unsafe {
            let target = GetAncestor(WindowFromPoint(pt), GA_ROOT);
            if ignores_mouse(target) {
                return None;
            }
            let exe = program(target)?;
            if !allowed(&config, target, &exe) {
                return None;
            }
            let (monitor, screen) = monitor(pt)?;
            let foreground = GetForegroundWindow();
            if fullscreen(target, screen) || foreground != target && fullscreen(foreground, screen)
            {
                return None;
            }
            let cursor = (pt.x as f32, pt.y as f32);
            Some(Self {
                target: Target {
                    window: target as isize,
                    monitor,
                },
                group: config.group(&exe),
                config,
                screen,
                points: vec![cursor],
                cursor,
                length: 0.,
                last: Instant::now(),
                dirty: false,
                released: None,
            })
        }
    }

    fn move_to(&mut self, p: Point) {
        if p == self.cursor || self.released.is_some() || self.expired() {
            return;
        }
        let from = self.cursor;
        let distance = recognizer::distance(from, p);
        if self.length == 0. && distance < self.config.distance as f32 {
            return;
        }
        self.cursor = p;
        self.last = Instant::now();
        if self.length >= MAX_LENGTH {
            return;
        }

        // 保留不足一步的余量，快速移动跨过多个采样位置时沿线补点。
        let end = (self.length + distance).min(MAX_LENGTH);
        let next_sample = |length: f32| ((length / SAMPLE_STEP).floor() + 1.) * SAMPLE_STEP;
        // 触发距离可以小于采样间距，短手势也要能起笔。
        let mut next = if self.length == 0. {
            SAMPLE_STEP.min(self.config.distance as f32)
        } else {
            next_sample(self.length)
        };
        while next <= end {
            let t = (next - self.length) / distance;
            let sample = (from.0 + (p.0 - from.0) * t, from.1 + (p.1 - from.1) * t);
            if self.points.last() != Some(&sample) {
                self.points.push(sample);
                self.dirty = true;
            }
            next = next_sample(next);
        }
        self.length = end;
    }

    fn expired(&self) -> bool {
        // 按实际松键时间判断，避免上一帧绘制或消息排队造成误取消。
        self.released
            .unwrap_or_else(Instant::now)
            .duration_since(self.last)
            >= Duration::from_millis(self.config.timeout as u64)
    }

    fn action(&self) -> Option<&Action> {
        let sign = recognizer::recognize(&self.points, self.config.sensitivity)?;
        self.config.find(self.group, sign)
    }
}

struct Shake {
    anchor: POINT,
    direction: i32,
    turns: u8,
    start: Instant,
}

impl Shake {
    fn begin(pt: POINT) -> Option<Self> {
        // 只跟踪从资源管理器或桌面的文件视图开始的左键拖动。
        let mut hwnd = unsafe { WindowFromPoint(pt) };
        while !hwnd.is_null() {
            if window_class(hwnd) == "SHELLDLL_DefView" {
                return Some(Self {
                    anchor: pt,
                    direction: 0,
                    turns: 0,
                    start: Instant::now(),
                });
            }
            hwnd = unsafe { GetAncestor(hwnd, GA_PARENT) };
        }
        None
    }

    fn moved(&mut self, pt: POINT) -> bool {
        let (x, y) = (pt.x - self.anchor.x, pt.y - self.anchor.y);
        if x.abs().max(y.abs()) < 32 {
            return false;
        }
        let dir = if x.abs() >= y.abs() {
            x.signum()
        } else {
            2 * y.signum()
        };
        self.anchor = pt;
        if self.direction == -dir && self.start.elapsed() <= Duration::from_millis(800) {
            self.turns += 1;
        } else if self.direction != dir || self.turns == 0 {
            self.start = Instant::now();
            self.turns = 0;
        }
        self.direction = dir;
        self.turns >= 3
    }
}

#[derive(Default)]
struct Zones {
    shake: Option<Shake>,
    corner: Option<(i32, i32, usize)>, // 屏幕原点和角落编号
    middle: bool,
    wheel: Option<(usize, i32)>,
}

impl Zones {
    // 左右上下、左上右上左下右下。角落只在进入时触发，离开后重新生效。
    fn hit(&mut self, screen: RECT, pt: POINT, msg: u32, delta: i16) -> Option<(usize, usize)> {
        // 角落放宽到 3×3 像素，滚轮和中键仍需贴边。
        let size = if msg == WM_MOUSEMOVE { 3 } else { 1 };
        let side = |p, min, max| {
            if p < min + size {
                Some(0)
            } else if p >= max - size {
                Some(1)
            } else {
                None
            }
        };
        let x = side(pt.x, screen.left, screen.right);
        let y = side(pt.y, screen.top, screen.bottom);
        if msg == WM_MOUSEMOVE {
            let corner = x
                .zip(y)
                .map(|(x, y)| (screen.left, screen.top, 4 + y * 2 + x));
            if std::mem::replace(&mut self.corner, corner) == corner {
                return None;
            }
            return corner.map(|(_, _, i)| (i, 0));
        }
        let edge = x.or_else(|| y.map(|i| i + 2))?;
        let direction = if msg == WM_MBUTTONDOWN {
            2
        } else {
            usize::from(delta < 0)
        };
        Some((edge, direction))
    }

    fn ticks(&mut self, edge: usize, delta: i16) -> u32 {
        let mut n = i32::from(delta);
        if let Some((last, rest)) = self.wheel
            && last == edge
            && rest.signum() == n.signum()
        {
            n += rest;
        }
        self.wheel = Some((edge, n % WHEEL_DELTA as i32));
        n.unsigned_abs() / WHEEL_DELTA
    }
}

struct State {
    config: Arc<Config>,
    dispatch: Dispatch,
    zones: Zones,
    stroke: Option<Stroke>,
    timer: usize,
    cancelled: bool,
}

thread_local! {
    static STATE:RefCell<Option<State>>=const{RefCell::new(None)};
}

enum Event {
    Idle,
    Click(bool),
    Draw(overlay::Frame),
    End(Option<(Target, Action)>),
}

impl State {
    fn tick(&mut self) -> Event {
        let Some(s) = self.stroke.as_mut() else {
            return Event::Idle;
        };
        if s.released.is_some() || s.expired() {
            let s = self.stroke.take().unwrap();
            unsafe {
                KillTimer(null_mut(), self.timer);
            }
            if s.points.len() == 1 {
                // 普通点击补回按下、抬起。长按未移动时先补按下，之后放行抬起。
                return Event::Click(s.released.is_some());
            } else if s.released.is_none() {
                self.cancelled = true;
            } else if !s.expired()
                && let Some(a) = s.action()
            {
                return Event::End(Some((s.target, a.clone())));
            }
            return Event::End(None);
        }
        if s.dirty {
            s.dirty = false;
            return Event::Draw(overlay::Frame::new(s));
        }
        Event::Idle
    }

    fn trigger(&mut self, msg: u32, pt: POINT, delta: i16) -> bool {
        let c = &self.config;
        let range = if msg == WM_MOUSEMOVE { 4..8 } else { 0..4 };
        if !c.triggers[range].iter().any(|t| t.enabled) {
            return false;
        }
        let Some((monitor, screen)) = monitor(pt) else {
            return false;
        };
        let Some((i, dir)) = self.zones.hit(screen, pt, msg, delta) else {
            return false;
        };
        let trigger = &c.triggers[i];
        if !trigger.enabled || trigger.actions[dir].is_empty() {
            return false;
        }
        let target = unsafe { GetForegroundWindow() };
        // 置顶的工具窗口可能位于鼠标下方，但没有前台焦点。
        let hovered = unsafe { GetAncestor(WindowFromPoint(pt), GA_ROOT) };
        if fullscreen(target, screen)
            || ignores_mouse(target)
            || hovered != target && ignores_mouse(hovered)
            || !c.excluded.is_empty()
                && program(target).is_some_and(|exe| !allowed(c, target, &exe))
        {
            return false;
        }
        let count = if msg == WM_MOUSEWHEEL {
            self.zones.ticks(i, delta)
        } else {
            1
        };
        if count > 0 {
            let target = Target {
                window: target as isize,
                monitor,
            };
            (self.dispatch)(Input::Run(
                target,
                trigger.actions[dir].clone(),
                count as usize,
            ));
        }
        if msg == WM_MBUTTONDOWN {
            self.zones.middle = true;
        }
        msg != WM_MOUSEMOVE
    }

    fn input(&mut self, msg: u32, pt: POINT, delta: i16) -> bool {
        match msg {
            WM_LBUTTONDOWN if self.config.shake_enabled() => self.zones.shake = Shake::begin(pt),
            WM_LBUTTONUP => self.zones.shake = None,
            WM_MOUSEMOVE if self.zones.shake.as_mut().is_some_and(|s| s.moved(pt)) => {
                self.zones.shake = None;
                // 文件拖放由 OLE 捕获鼠标，排除文件视图本身的框选操作。
                let mut info = GUITHREADINFO {
                    cbSize: size_of::<GUITHREADINFO>() as u32,
                    ..Default::default()
                };
                if self.config.shake_enabled()
                    && unsafe { GetGUIThreadInfo(0, &mut info) } != 0
                    && !info.hwndCapture.is_null()
                    && !matches!(
                        window_class(info.hwndCapture).as_str(),
                        "SysListView32" | "DirectUIHWND" | "SHELLDLL_DefView"
                    )
                {
                    (self.dispatch)(Input::Zone);
                }
            }
            WM_MBUTTONUP => return std::mem::take(&mut self.zones.middle),
            WM_MOUSEMOVE | WM_MOUSEWHEEL | WM_MBUTTONDOWN
                if self.stroke.is_none() && !self.cancelled =>
            {
                return self.trigger(msg, pt, delta);
            }
            WM_RBUTTONDOWN => {
                if !self.config.enabled || self.stroke.is_some() {
                    return false;
                }
                self.cancelled = false;
                if let Some(s) = Stroke::begin(pt, self.config.clone()) {
                    self.timer = unsafe { SetTimer(null_mut(), 0, 16, None) };
                    if self.timer != 0 {
                        self.stroke = Some(s);
                        return true;
                    }
                }
            }
            WM_MOUSEMOVE | WM_RBUTTONUP => {
                if msg == WM_RBUTTONUP && std::mem::take(&mut self.cancelled) {
                    return true;
                }
                if let Some(s) = self.stroke.as_mut() {
                    s.move_to((pt.x as f32, pt.y as f32));
                    if msg == WM_RBUTTONUP {
                        s.released = Some(Instant::now());
                        unsafe {
                            PostThreadMessageW(GetCurrentThreadId(), WM_APP, 0, 0);
                        }
                        return true;
                    }
                }
            }
            _ => {}
        }
        false
    }
}

unsafe extern "system" fn mouse_proc(code: i32, msg: WPARAM, data: LPARAM) -> LRESULT {
    unsafe {
        if code == HC_ACTION as i32
            && matches!(
                msg as u32,
                WM_MOUSEMOVE
                    | WM_LBUTTONDOWN
                    | WM_LBUTTONUP
                    | WM_RBUTTONDOWN
                    | WM_RBUTTONUP
                    | WM_MOUSEWHEEL
                    | WM_MBUTTONDOWN
                    | WM_MBUTTONUP
            )
        {
            let event = &*(data as *const MSLLHOOKSTRUCT);
            if event.flags & LLMHF_INJECTED == 0
                && STATE.with(|s| {
                    s.try_borrow_mut().ok().is_some_and(|mut state| {
                        state.as_mut().is_some_and(|s| {
                            s.input(msg as u32, event.pt, (event.mouseData >> 16) as i16)
                        })
                    })
                })
            {
                return 1;
            }
        }
        CallNextHookEx(null_mut(), code, msg, data)
    }
}

fn right_click(released: bool) {
    let mouse = |flags| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    let input = [mouse(MOUSEEVENTF_RIGHTDOWN), mouse(MOUSEEVENTF_RIGHTUP)];
    unsafe {
        SendInput(
            if released { 2 } else { 1 },
            input.as_ptr(),
            size_of::<INPUT>() as i32,
        );
    }
}

fn keyboard(key: u16, flags: u32) -> INPUT {
    let unicode = flags & KEYEVENTF_UNICODE != 0;
    let flags = if !unicode && matches!(key,33..=40|44..=46|91|166..=179) {
        flags | KEYEVENTF_EXTENDEDKEY
    } else {
        flags
    };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: if unicode { 0 } else { key },
                wScan: if unicode { key } else { 0 },
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

fn send(arg: &str, text: bool) -> bool {
    let mut events = vec![];
    if text {
        for unit in arg.encode_utf16() {
            events.push(keyboard(unit, KEYEVENTF_UNICODE));
            events.push(keyboard(unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
        }
    } else if let Some(keys) = super::keys(arg) {
        let pressed: Vec<_> = keys
            .into_iter()
            .filter(|key| unsafe { GetAsyncKeyState(*key as i32) >= 0 })
            .collect();
        for &k in &pressed {
            events.push(keyboard(k, 0));
        }
        for &k in pressed.iter().rev() {
            events.push(keyboard(k, KEYEVENTF_KEYUP));
        }
    }
    let n = events.len() as u32;
    n != 0 && unsafe { SendInput(n, events.as_ptr(), size_of::<INPUT>() as i32) == n }
}

fn sleep_pc() -> Result<()> {
    use windows_sys::Win32::{Security::*, System::Power::SetSuspendState};
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        ) == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        let mut privilege = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            ..Default::default()
        };
        let mut previous = TOKEN_PRIVILEGES::default();
        privilege.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
        let mut len = 0;
        let ready =
            LookupPrivilegeValueW(null(), SE_SHUTDOWN_NAME, &mut privilege.Privileges[0].Luid) != 0
                && AdjustTokenPrivileges(
                    token,
                    0,
                    &privilege,
                    size_of::<TOKEN_PRIVILEGES>() as u32,
                    &mut previous,
                    &mut len,
                ) != 0
                && GetLastError() == ERROR_SUCCESS;
        let ok = ready && SetSuspendState(false, false, false);
        let error = std::io::Error::last_os_error();
        if ready {
            AdjustTokenPrivileges(token, 0, &previous, 0, null_mut(), null_mut());
        }
        CloseHandle(token);
        if !ok {
            return Err(error.into());
        }
    }
    Ok(())
}

fn system(arg: &str, monitor: isize) -> Result<()> {
    use std::{os::windows::process::CommandExt, process::Command};
    use windows_sys::Win32::System::Shutdown::LockWorkStation;
    let key = match arg {
        "VolumeUp" => VK_VOLUME_UP,
        "VolumeDown" => VK_VOLUME_DOWN,
        "Mute" => VK_VOLUME_MUTE,
        "Sleep" => return sleep_pc(),
        "Lock" => {
            return if unsafe { LockWorkStation() } != 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error().into())
            };
        }
        "BrightnessUp" | "BrightnessDown" => {
            let up = arg == "BrightnessUp";
            thread::Builder::new().spawn(move || {
                if !brightness(monitor as HMONITOR, up) {
                    notify("亮度调节失败", "请检查显示器是否支持亮度控制及 DDC/CI");
                }
            })?;
            return Ok(());
        }
        _ => {
            let args: &[&str] = match arg {
                "Shutdown" => &["/s", "/t", "0"],
                "Restart" => &["/r", "/t", "0"],
                _ => return Err("未知系统操作".into()),
            };
            let status = Command::new("shutdown.exe")
                .args(args)
                .creation_flags(CREATE_NO_WINDOW)
                .status()?;
            return if status.success() {
                Ok(())
            } else {
                Err("无法执行电源操作".into())
            };
        }
    };
    let events = [
        keyboard(key, KEYEVENTF_EXTENDEDKEY),
        keyboard(key, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
    ];
    if unsafe { SendInput(2, events.as_ptr(), size_of::<INPUT>() as i32) } != 2 {
        return Err("无法调整音量".into());
    }
    Ok(())
}

fn monitor_instance(monitor: HMONITOR) -> Option<String> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let mut device = DISPLAY_DEVICEW {
        cb: size_of::<DISPLAY_DEVICEW>() as u32,
        ..Default::default()
    };
    unsafe {
        if GetMonitorInfoW(monitor, &mut info.monitorInfo) == 0 {
            return None;
        }
        for i in 0.. {
            if EnumDisplayDevicesW(
                info.szDevice.as_ptr(),
                i,
                &mut device,
                EDD_GET_DEVICE_INTERFACE_NAME,
            ) == 0
            {
                break;
            }
            if device.StateFlags & DISPLAY_DEVICE_ACTIVE != 0 {
                let path = String::from_utf16_lossy(&device.DeviceID);
                let (id, _) = path.strip_prefix(r"\\?\")?.split_once("#{")?;
                return Some(id.replace('#', "\\"));
            }
        }
    }
    None
}

fn brightness(monitor: HMONITOR, up: bool) -> bool {
    use std::{os::windows::process::CommandExt, process::Command};
    use windows_sys::Win32::Devices::Display::*;
    unsafe {
        let mut count = 0;
        if GetNumberOfPhysicalMonitorsFromHMONITOR(monitor, &mut count) != 0 && count > 0 {
            let mut list = vec![PHYSICAL_MONITOR::default(); count as usize];
            if GetPhysicalMonitorsFromHMONITOR(monitor, count, list.as_mut_ptr()) != 0 {
                let ok = list.iter().any(|m| {
                    let (mut min, mut cur, mut max) = (0, 0, 0);
                    let h = m.hPhysicalMonitor;
                    if GetMonitorBrightness(h, &mut min, &mut cur, &mut max) == 0 || max <= min {
                        return false;
                    }
                    let step = (max - min).div_ceil(10);
                    SetMonitorBrightness(
                        h,
                        if up {
                            cur.saturating_add(step).min(max)
                        } else {
                            cur.saturating_sub(step).max(min)
                        },
                    ) != 0
                });
                DestroyPhysicalMonitors(count, list.as_ptr());
                if ok {
                    return true;
                }
            }
        }
    }
    // WMI 只匹配目标实例，外接屏不支持 DDC/CI 时不能误调内置屏。
    let id = monitor_instance(monitor);
    if id.is_none() && unsafe { GetSystemMetrics(SM_CMONITORS) } > 1 {
        return false;
    }
    let delta = if up { 10 } else { -10 };
    Command::new("powershell.exe").creation_flags(CREATE_NO_WINDOW)
        .env("UTOOLS_MONITOR", id.unwrap_or_default())
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg(format!(r#"$ErrorActionPreference='Stop'
$b=@(Get-WmiObject -Namespace root\wmi -Class WmiMonitorBrightness -Filter 'Active=true' |
    Where-Object {{ !$env:UTOOLS_MONITOR -or ($_.InstanceName -replace '_\d+$','') -eq $env:UTOOLS_MONITOR }})
if ($b.Count -ne 1) {{exit 1}}
$m=Get-WmiObject -Namespace root\wmi -Class WmiMonitorBrightnessMethods -Filter 'Active=true' |
    Where-Object InstanceName -eq $b[0].InstanceName
exit $m.WmiSetBrightness(0,[Math]::Min(100,[Math]::Max(0,[int]$b[0].CurrentBrightness+({delta})))).ReturnValue"#))
        .status().is_ok_and(|s| s.success())
}

fn is_app_window(exe: &str, class: &str) -> bool {
    // 资源管理器也承载桌面、任务栏和托盘弹层，只允许操作文件夹窗口。
    if exe.eq_ignore_ascii_case("explorer.exe") {
        return matches!(class, "CabinetWClass" | "ExploreWClass");
    }
    if matches!(
        class,
        "#32768" | "tooltips_class32" | "Xaml_WindowedPopupClass"
    ) {
        return false;
    }
    ![
        "StartMenuExperienceHost.exe",
        "ShellExperienceHost.exe",
        "ShellHost.exe",
        "SearchHost.exe",
        "SearchApp.exe",
        "SearchUI.exe",
        "TextInputHost.exe",
        "Widgets.exe",
    ]
    .iter()
    .any(|name| exe.eq_ignore_ascii_case(name))
}

fn can_manage_window(hwnd: HWND) -> bool {
    unsafe {
        IsWindowVisible(hwnd) != 0
            && !ignores_mouse(hwnd)
            && hwnd != GetShellWindow()
            && hwnd != GetDesktopWindow()
            && program(hwnd).is_some_and(|exe| is_app_window(&exe, &window_class(hwnd)))
    }
}

pub fn hotkey(host: Host, action: Action) {
    let hwnd = unsafe { GetForegroundWindow() };
    let mut pt = POINT::default();
    let monitor = unsafe {
        if GetCursorPos(&mut pt) != 0 {
            MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST)
        } else {
            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)
        }
    };
    run_hotkey(
        host,
        action,
        Target {
            window: hwnd as isize,
            monitor: monitor as isize,
        },
    );
}

fn run_hotkey(host: Host, action: Action, target: Target) {
    let hwnd = target.window as HWND;
    let screen = monitor_rect(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) });
    if screen.is_some_and(|screen| fullscreen(hwnd, screen)) {
        return;
    }

    // 转发按键前等待触发键松开，避免把原组合键的 Ctrl、Alt、Shift 一并发送出去。
    if action.commands.iter().any(|row| {
        matches!(row[0].as_str(), "SendKeys" | "Text")
            || row[0] == "Window" && matches!(row[1].as_str(), "Switch" | "TaskView")
    }) {
        let keys = super::keys(&action.sign).unwrap_or_else(|| vec![VK_CONTROL, VK_SHIFT, VK_MENU]);
        if keys
            .iter()
            .any(|&k| unsafe { GetAsyncKeyState(k as i32) < 0 })
        {
            host.after(20, move |host| {
                if unsafe { GetForegroundWindow() } as isize == target.window {
                    run_hotkey(host, action, target);
                }
            });
            return;
        }
    }
    execute(host, target, action.commands.into_iter());
}

fn execute(host: Host, target: Target, mut commands: std::vec::IntoIter<Vec<String>>) {
    let hwnd = target.window as HWND;
    if unsafe { !GetPropW(hwnd, w!("UTools.Pin")).is_null() } {
        return;
    }
    while let Some(row) = commands.next() {
        let arg = row[1].as_str();
        unsafe {
            match row[0].as_str() {
                "Delay" => {
                    host.after(arg.parse().unwrap(), move |host| {
                        execute(host, target, commands)
                    });
                    return;
                }
                "Window" if matches!(arg, "TaskView" | "Switch") => {
                    let keys = if arg == "Switch" {
                        "Alt+Tab"
                    } else {
                        "Win+Tab"
                    };
                    if !send(keys, false) {
                        notify("指令执行失败", &format!("无法发送 {keys}"));
                        return;
                    }
                }
                "Window" if can_manage_window(hwnd) => match arg {
                    "Pin" | "Top" => {
                        let top = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST != 0;
                        SetWindowPos(
                            hwnd,
                            if top && arg == "Top" {
                                HWND_NOTOPMOST
                            } else {
                                HWND_TOPMOST
                            },
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                    }
                    "Close" => {
                        PostMessageW(hwnd, WM_CLOSE, 0, 0);
                    }
                    _ if !GetPropW(hwnd, crate::utils::IGNORE_RESIZE).is_null() => {}
                    _ => {
                        let mode = if arg == "Minimize" {
                            SW_MINIMIZE
                        } else if arg == "Restore" || IsZoomed(hwnd) != 0 {
                            SW_RESTORE
                        } else {
                            SW_MAXIMIZE
                        };
                        ShowWindowAsync(hwnd, mode);
                    }
                },
                "SendKeys" | "Text" => {
                    if (GetForegroundWindow() != hwnd && SetForegroundWindow(hwnd) == 0)
                        || !send(arg, row[0] == "Text")
                    {
                        notify("指令执行失败", "无法向目标窗口发送按键");
                        return;
                    }
                }
                "System" if matches!(arg, "VolumeUp" | "VolumeDown" | "Mute") => {
                    if let Err(e) = system(arg, target.monitor) {
                        notify("系统操作失败", &e.to_string());
                        return;
                    }
                }
                "Execute" | "OpenUrl" | "Internal" | "System" => match &host {
                    Host::Helper(out) => {
                        let more = commands.len() != 0 && !(row[0] == "Internal" && arg == "Exit");
                        let next = host.clone();
                        out.command(target.monitor, row, more, move || {
                            execute(next, target, commands)
                        });
                        return;
                    }
                    Host::App(weak) => {
                        let Some(tray) = weak.upgrade() else { return };
                        if !app_command(&tray, target.monitor, &row) {
                            return;
                        }
                    }
                },
                _ => {}
            }
        }
    }
}

// 只有普通权限主程序负责启动外部程序、系统命令和应用内功能。
pub fn app_command(tray: &AppTray, monitor: isize, row: &[String]) -> bool {
    let arg = row[1].as_str();
    unsafe {
        match row[0].as_str() {
            "Execute" | "OpenUrl" => {
                let file: Vec<_> = arg.encode_utf16().chain([0]).collect();
                let params: Vec<_> = row
                    .get(2)
                    .map_or("", String::as_str)
                    .encode_utf16()
                    .chain([0])
                    .collect();
                if ShellExecuteW(
                    null_mut(),
                    null(),
                    file.as_ptr(),
                    params.as_ptr(),
                    null(),
                    SW_SHOWNORMAL,
                ) as isize
                    <= 32
                {
                    notify("打开失败", arg);
                    return false;
                }
            }
            "System" => {
                if let Err(e) = system(arg, monitor) {
                    notify("系统操作失败", &e.to_string());
                    return false;
                }
            }
            "Internal" => match arg {
                "Capture" | "OCR" => tray.invoke_capture(arg == "OCR"),
                "Settings" => tray.invoke_settings_request(),
                "Reopen" => tray.invoke_reopen_last_pin(),
                "CloseAll" => tray.invoke_close_all_request(),
                "Exit" => {
                    tray.invoke_exit_request();
                    return false;
                }
                _ => {}
            },
            _ => {}
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke() -> Stroke {
        Stroke {
            config: Arc::default(),
            target: Target::default(),
            group: None,
            screen: RECT::default(),
            points: vec![(100., 100.)],
            cursor: (100., 100.),
            length: 0.,
            last: Instant::now(),
            dirty: false,
            released: None,
        }
    }

    #[test]
    fn shake_needs_quick_reversals() {
        let mut shake = Shake {
            anchor: POINT::default(),
            direction: 0,
            turns: 0,
            start: Instant::now(),
        };
        for x in [3, -2, 32, 64, 96, 64, 96] {
            assert!(!shake.moved(POINT { x, y: 0 }));
        }
        shake.start -= Duration::from_secs(1);
        for x in [64, 96, 64] {
            assert!(!shake.moved(POINT { x, y: 0 }));
        }
        assert!(shake.moved(POINT { x: 96, y: 0 }));
    }

    #[test]
    fn edge_directions_and_corner_reentry() {
        let screen = RECT {
            left: -1920,
            top: -240,
            right: 0,
            bottom: 840,
        };
        let mut zones = Zones::default();
        for (edge, (x, y)) in [(-1920, 0), (-1, 0), (-50, -240), (-50, 839)]
            .into_iter()
            .enumerate()
        {
            let p = POINT { x, y };
            assert_eq!(zones.hit(screen, p, WM_MOUSEWHEEL, 120), Some((edge, 0)));
            assert_eq!(zones.hit(screen, p, WM_MOUSEWHEEL, -120), Some((edge, 1)));
            assert_eq!(zones.hit(screen, p, WM_MBUTTONDOWN, 0), Some((edge, 2)));
            assert_eq!(zones.hit(screen, p, WM_MOUSEMOVE, 0), None);
        }
        let inside = POINT { x: -6, y: -235 };
        assert_eq!(zones.hit(screen, inside, WM_MOUSEWHEEL, 120), None);
        for (i, (x, y)) in [(-1920, -240), (-1, -240), (-1920, 839), (-1, 839)]
            .into_iter()
            .enumerate()
        {
            let p = POINT { x, y };
            let near = POINT {
                x: x + if i % 2 == 0 { 2 } else { -2 },
                y: y + if i < 2 { 2 } else { -2 },
            };
            assert_eq!(zones.hit(screen, near, WM_MOUSEWHEEL, 120), None);
            let mut moved = |p| zones.hit(screen, p, WM_MOUSEMOVE, 0);
            assert_eq!(moved(near), Some((i + 4, 0)));
            assert_eq!(moved(p), None);
            assert_eq!(moved(near), None);
            assert_eq!(moved(inside), None);
            assert_eq!(moved(p), Some((i + 4, 0)));
        }
        assert_eq!(zones.ticks(0, 60), 0);
        assert_eq!(zones.ticks(1, 60), 0);
        assert_eq!(zones.ticks(1, 60), 1);
        assert_eq!(zones.ticks(1, -240), 2);
    }

    #[test]
    fn window_commands_skip_shell_surfaces() {
        for class in [
            "Progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "NotifyIconOverflowWindow",
            "TopLevelWindowForOverflowXamlIsland",
        ] {
            assert!(!is_app_window("Explorer.EXE", class), "{class}");
        }
        let core = "Windows.UI.Core.CoreWindow";
        assert!(!is_app_window("StartMenuExperienceHost.exe", core));
        assert!(!is_app_window("SearchHost.exe", core));
        assert!(!is_app_window("app.exe", "#32768"));
        assert!(is_app_window("explorer.exe", "CabinetWClass"));
        assert!(is_app_window("app.exe", core));
    }

    #[test]
    fn own_window_uses_normal_program_rules() {
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                w!("STATIC"),
                w!("UTools"),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            )
        };
        assert!(!hwnd.is_null());
        let exe = program(hwnd);
        assert!(!ignores_mouse(hwnd));
        crate::utils::mark_window(
            windows::Win32::Foundation::HWND(hwnd),
            crate::utils::IGNORE_RESIZE,
        );
        assert!(!unsafe { GetPropW(hwnd, crate::utils::IGNORE_RESIZE) }.is_null());
        assert!(!ignores_mouse(hwnd));
        crate::utils::exclude_global_mouse(windows::Win32::Foundation::HWND(hwnd));
        assert!(ignores_mouse(hwnd));
        unsafe {
            DestroyWindow(hwnd);
        }
        let exe = exe.unwrap();
        let mut config = Config::default();
        assert!(config.allows(&exe, "UTools"));
        config.excluded.push(exe.clone());
        assert!(!config.allows(&exe, "UTools"));
    }

    #[test]
    fn sampling_depends_on_distance_not_event_rate() {
        let mut a = stroke();
        let mut b = stroke();
        for x in 101..=142 {
            a.move_to((x as f32, 100.));
        }
        b.move_to((142., 100.));
        assert_eq!(a.points, b.points);
        assert_eq!(a.points.len(), 11);
        assert_eq!(a.action().unwrap().sign, "RIGHT");

        a.dirty = false;
        let last = a.last;
        a.move_to((142., 100.));
        assert_eq!(a.last, last);
        assert!(!a.dirty);
        a.move_to((142., 101.));
        assert!(!a.dirty);
        a.move_to((142., 102.));
        assert_eq!(a.points.last(), Some(&(142., 102.)));
        assert!(a.dirty);
    }

    #[test]
    fn short_trigger_keeps_the_same_grid() {
        let mut s = stroke();
        Arc::make_mut(&mut s.config).distance = 1;
        s.move_to((101., 100.));
        assert_eq!(s.points.last(), Some(&(101., 100.)));
        s.move_to((109., 100.));
        assert_eq!(&s.points[2..], &[(104., 100.), (108., 100.)]);
    }

    #[test]
    fn long_strokes_keep_their_prefix_and_stop_at_the_limit() {
        let mut s = stroke();
        s.move_to((1100., 100.));
        let prefix = s.points.clone();
        for _ in 0..2 {
            s.move_to((100., 100.));
            s.move_to((1100., 100.));
        }
        assert_eq!(s.length, MAX_LENGTH);
        assert!(s.points.starts_with(&prefix));
        assert_eq!(s.points.last(), Some(&(196., 100.)));
        assert_eq!(s.points.len(), (MAX_LENGTH / SAMPLE_STEP) as usize + 1);
        s.dirty = false;
        s.move_to((1500., 400.));
        assert!(!s.dirty);
        assert_eq!(s.points.last(), Some(&(196., 100.)));
    }

    #[test]
    fn click_drag_and_timeout_are_distinct() {
        let state = || {
            let s = stroke();
            State {
                config: s.config.clone(),
                dispatch: Arc::new(|_| {}),
                zones: Default::default(),
                stroke: Some(s),
                timer: 0,
                cancelled: false,
            }
        };
        let mut click = state();
        let s = click.stroke.as_mut().unwrap();
        s.move_to((106., 103.));
        s.released = Some(Instant::now());
        assert!(matches!(click.tick(), Event::Click(true)));

        let mut drag = state();
        drag.input(WM_MOUSEMOVE, POINT { x: 100, y: 20 }, 0);
        assert!(matches!(drag.tick(), Event::Draw(_)));
        let s = drag.stroke.as_mut().unwrap();
        let timeout = Duration::from_millis(s.config.timeout as u64);
        s.last -= timeout * 2;
        s.released = Some(s.last + timeout - Duration::from_millis(1));
        assert!(matches!(drag.tick(),Event::End(Some((_,a))) if a.sign=="UP"));

        let mut paused = state();
        paused.input(WM_MOUSEMOVE, POINT { x: 125, y: 100 }, 0);
        paused.stroke.as_mut().unwrap().last -= timeout;
        assert!(matches!(paused.tick(), Event::End(None)));
        assert!(paused.input(WM_RBUTTONUP, POINT { x: 125, y: 100 }, 0));
        assert!(matches!(paused.tick(), Event::Idle));
    }
}
