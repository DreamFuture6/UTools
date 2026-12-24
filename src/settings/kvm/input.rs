//! 仅接收固定的键鼠事件。按会话记录需要补发的抬起事件。
use super::{
    Packet,
    link::{Link, Live},
};
use crate::{
    Result,
    mouse::native::{inject, keyboard, mouse},
};
use std::{
    cell::{Cell, OnceCell},
    sync::{
        Arc, Mutex,
        atomic::Ordering,
        mpsc::{self, SyncSender},
    },
    thread,
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    System::{StationsAndDesktops::*, Threading::GetCurrentThreadId},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

pub fn desktop_active() -> bool {
    let mut active = 0i32;
    unsafe {
        GetUserObjectInformationW(
            GetThreadDesktop(GetCurrentThreadId()),
            UOI_IO,
            (&raw mut active).cast(),
            size_of::<i32>() as u32,
            std::ptr::null_mut(),
        ) != 0
            && active != 0
    }
}

pub fn desktop() -> (i32, i32, i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

pub fn dragging() -> bool {
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2]
        .into_iter()
        .any(|k| unsafe { GetAsyncKeyState(k.into()) < 0 })
}

pub fn busy() -> bool {
    dragging()
        || [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN]
            .into_iter()
            .any(|k| unsafe { GetAsyncKeyState(k.into()) < 0 })
}

// 两端共享虚拟键与扫描码映射。前八项是左右修饰键，对应退出组合键的八位状态。
const SHORTCUT_KEYS: [(u16, u16); 11] = [
    (VK_LSHIFT, 0x2a),
    (VK_RSHIFT, 0x36),
    (VK_LCONTROL, 0x1d),
    (VK_RCONTROL, 0xe01d),
    (VK_LMENU, 0x38),
    (VK_RMENU, 0xe038),
    (VK_LWIN, 0xe05b),
    (VK_RWIN, 0xe05c),
    (VK_ESCAPE, 0x01),
    (VK_TAB, 0x0f),
    (VK_SPACE, 0x39),
];

fn exit_chord(held: u8) -> bool {
    held & 0b11 != 0 && held & 0b1100 != 0 && held & 0b11_0000 != 0 && held & 0b1100_0000 == 0
}

fn modifiers(held: u8, scan: u16, down: bool) -> u8 {
    let Some(i) = SHORTCUT_KEYS[..8].iter().position(|&(_, k)| k == scan) else {
        return held;
    };
    if down {
        held | (1 << i)
    } else {
        held & !(1 << i)
    }
}

// 修饰键、Tab、空格必须走同一条同步路径，避免窗口消息排在按键释放之后。
fn system_scan(vk: u16) -> Option<u16> {
    Some(match vk {
        VK_MENU => 0x38,
        VK_CONTROL => 0x1d,
        VK_SHIFT => 0x2a,
        VK_F1..=VK_F10 => 0x3b + vk - VK_F1,
        VK_F11..=VK_F12 => 0x57 + vk - VK_F11,
        VK_F13..=VK_F23 => 0x64 + vk - VK_F13,
        VK_F24 => 0x76,
        _ => SHORTCUT_KEYS.iter().find(|&&(v, _)| v == vk)?.1,
    })
}

// 系统组合键依赖虚拟键语义，普通输入仍沿用物理扫描码。
fn shortcut_key(scan: u16) -> Option<u16> {
    SHORTCUT_KEYS
        .iter()
        .find(|&&(_, k)| k == scan)
        .map(|&(vk, _)| vk)
}

// 单独的修饰键不会触发全局快捷键，交接屏幕时仍由 Leave 补发抬起。
pub(super) fn shortcut_press(p: Packet) -> bool {
    matches!(p, Packet::Key(k, true) if !SHORTCUT_KEYS[..8].iter().any(|&(_, scan)| scan == k))
}

pub struct Keyboard {
    id: u32,
    route: Arc<Mutex<Route>>,
    worker: Option<thread::JoinHandle<()>>,
}

// 仅在已配对会话穿屏后安装，鼠标归还前卸载。组合键和普通键共用同一有序队列。
struct Route {
    bar: usize,
    tx: SyncSender<Packet>,
    live: Arc<Live>,
    held: Cell<u8>,
}

impl Route {
    // 钩子安装完成后、处理第一条键盘消息前，先把穿屏和初始坐标放入同一队列。
    fn start(&self, position: Packet) -> std::io::Result<()> {
        self.tx
            .try_send(Packet::Enter)
            .and_then(|_| self.tx.try_send(position))
            .map_err(|_| std::io::Error::other("无法交接键鼠输入"))
    }

    // 与钩子按键共用这把锁。两台被控端间交接时无需解除本机光标限制或重装钩子。
    fn switch(&mut self, link: &Link, position: Packet) -> Result<bool> {
        if self.live.locked() {
            return Ok(false);
        }
        if self.tx.try_send(Packet::Leave).is_err() {
            self.live.shutdown();
        }
        self.tx = link.tx.clone();
        self.live = link.live.clone();
        self.start(position)?;
        Ok(true)
    }

    fn handle(&self, e: &KBDLLHOOKSTRUCT) {
        if e.flags & LLKHF_INJECTED != 0 {
            return;
        }
        let vk = e.vkCode as u16;
        let down = e.flags & LLKHF_UP == 0;
        let held = self.held.get();
        let failed = if vk == VK_Q && down && exit_chord(held) {
            unsafe { PostMessageW(self.bar as HWND, WM_CLOSE, 0, 0) == 0 }
        } else {
            let scan = system_scan(vk).unwrap_or_else(|| {
                let code = e.scanCode as u16 & 0xff;
                if e.flags & LLKHF_EXTENDED != 0 {
                    code | 0xe000
                } else {
                    code
                }
            });
            if !supported(scan) {
                return;
            }
            self.held.set(modifiers(held, scan, down));
            let p = Packet::Key(scan, down);
            if shortcut_press(p) {
                self.live.pending.fetch_add(1, Ordering::Relaxed);
            }
            self.tx.try_send(p).is_err()
        };
        if failed {
            unsafe { PostQuitMessage(1) };
        }
    }
}

impl Keyboard {
    pub fn install(bar: HWND, link: &Link, position: Packet) -> Result<Self> {
        thread_local! { static ROUTE: OnceCell<Arc<Mutex<Route>>> = const { OnceCell::new() }; }
        unsafe extern "system" fn route(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            if code == HC_ACTION as i32 && desktop_active() {
                let event = unsafe { &*(lp as *const KBDLLHOOKSTRUCT) };
                if ROUTE
                    .with(|r| r.get().map(|r| r.lock().unwrap().handle(event)))
                    .is_some()
                {
                    return 1;
                }
            }
            unsafe { CallNextHookEx(std::ptr::null_mut(), code, wp, lp) }
        }

        let state = Arc::new(Mutex::new(Route {
            bar: bar as usize,
            tx: link.tx.clone(),
            live: link.live.clone(),
            held: Cell::new(0),
        }));
        let shared = state.clone();
        let (ready, rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("kvm-keys".into())
            .spawn(move || unsafe {
                let mut msg = MSG::default();
                PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
                let module =
                    windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null());
                // 注册前就准备好路由。进入消息循环前先排入 Enter 和初始位置。
                ROUTE.with(|r| {
                    let _ = r.set(shared.clone());
                });
                let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(route), module, 0);
                if hook.is_null() {
                    let _ = ready.send(Err(std::io::Error::last_os_error()));
                    return;
                }
                let result = shared.lock().unwrap().start(position);
                if let Err(e) = result {
                    let _ = ready.send(Err(e));
                } else if ready.send(Ok(GetCurrentThreadId())).is_ok() {
                    while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {}
                }
                UnhookWindowsHookEx(hook);
            })?;
        Ok(Self {
            id: rx.recv()??,
            route: state,
            worker: Some(worker),
        })
    }

    pub fn switch(&self, link: &Link, position: Packet) -> Result<bool> {
        self.route.lock().unwrap().switch(link, position)
    }

    pub fn stopped(&self) -> bool {
        self.worker
            .as_ref()
            .is_none_or(thread::JoinHandle::is_finished)
    }
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        unsafe {
            PostThreadMessageW(self.id, WM_QUIT, 0, 0);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn supported(key: u16) -> bool {
    matches!(key, 1..=0x58 | 0x64..=0x6e | 0x76 | 0xe01c | 0xe01d | 0xe035 | 0xe038 | 0xe047..=0xe053 | 0xe05b..=0xe05d)
}

fn event(p: Packet) -> Option<INPUT> {
    use Packet::*;
    Some(mouse(match p {
        Move(x, y) => MOUSEINPUT {
            dx: x.into(),
            dy: y.into(),
            dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            ..Default::default()
        },
        Wheel(delta, horizontal) => MOUSEINPUT {
            mouseData: delta as u32,
            dwFlags: if horizontal {
                MOUSEEVENTF_HWHEEL
            } else {
                MOUSEEVENTF_WHEEL
            },
            ..Default::default()
        },
        Button(n, down) => {
            let (press, release, data) = match n {
                0 => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
                1 => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
                2 => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
                3 | 4 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, u32::from(n - 2)),
                _ => return None,
            };
            MOUSEINPUT {
                mouseData: data,
                dwFlags: if down { press } else { release },
                ..Default::default()
            }
        }
        Key(key, down) if supported(key) => {
            let mut flags = 0;
            if key > 255 {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            if !down {
                flags |= KEYEVENTF_KEYUP;
            }
            if let Some(vk) = shortcut_key(key) {
                let mut input = keyboard(vk, flags);
                input.Anonymous.ki.wScan = key & 255;
                return Some(input);
            }
            return Some(keyboard(key & 255, flags | KEYEVENTF_SCANCODE));
        }
        _ => return None,
    }))
}

#[derive(Default)]
pub struct Held {
    active: bool,
    releases: Vec<Packet>,
    releasing: bool,
    blocked: bool,
}

impl Held {
    pub fn heartbeat(&self, grade: u8, screen_lock: bool) -> Packet {
        if self.active && (self.blocked || self.releasing) {
            Packet::Leave
        } else if self.active && screen_lock && super::screen_locked() {
            Packet::Hold
        } else {
            Packet::Ping(grade)
        }
    }

    pub fn apply(&mut self, p: Packet) -> Result<()> {
        self.handle(p, |e| inject(&[e]))
    }

    fn handle(&mut self, p: Packet, mut send: impl FnMut(INPUT) -> bool) -> Result<()> {
        use Packet::*;
        // 系统切换窗口时可能暂时拒绝输入。只补发已按下的释放事件，绝不重放按下或移动。
        if self.releasing || p == Leave {
            while let Some(&up) = self.releases.last()
                && send(event(up).unwrap())
            {
                self.releases.pop();
            }
            self.releasing = !self.releases.is_empty();
        }
        match p {
            Ping(0..=6) => return Ok(()),
            Enter if !self.active => {
                self.active = true;
                return Ok(());
            }
            Leave => {
                self.active = false;
                self.blocked = false;
                return Ok(());
            }
            _ if !self.active => return Err("尚未进入控制状态".into()),
            _ => {}
        }
        let input = event(p).ok_or("收到无效的键鼠事件")?;
        let release = match p {
            Key(k, true) => Some(Key(k, false)),
            Button(b, true) => Some(Button(b, false)),
            Key(_, false) | Button(_, false) if !self.releases.contains(&p) => return Ok(()),
            _ => None,
        };
        if self.blocked || self.releasing {
            return Ok(());
        }
        if !send(input) {
            // 不在旧坐标执行后续点击。已按下的键仍须释放，允许短暂失败的抬起在心跳时重试。
            self.blocked = !matches!(p, Key(_, false) | Button(_, false));
            self.releasing = !self.releases.is_empty();
            return Ok(());
        }
        if let Some(up) = release {
            if !self.releases.contains(&up) {
                self.releases.push(up);
            }
        } else if matches!(p, Key(..) | Button(..)) {
            self.releases.retain(|up| *up != p);
        }
        Ok(())
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.apply(Packet::Leave);
    }
}

#[cfg(test)]
#[path = "tests/input.rs"]
mod tests;
