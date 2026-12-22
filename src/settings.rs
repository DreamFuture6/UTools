use crate::utils::{focus_window, notify};
use crate::{AppTray, Capture, Result, Settings, Theme};

use global_hotkey::{GlobalHotKeyEvent, HotKeyState};
use serde::{Deserialize, Serialize};
use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use slint::{ComponentHandle, Model, ModelRc};
use std::{
    cell::{Cell, RefCell},
    fs,
    path::{Path, PathBuf},
    rc::Rc,
};
#[cfg(windows)]
use winit::platform::windows::WindowExtWindows;
use winit::{
    event::{ElementState, MouseButton, WindowEvent},
    keyboard::{KeyCode, ModifiersState, PhysicalKey},
};

pub fn prompt(
    parent: Option<&(impl ComponentHandle + 'static)>,
    title: &str,
    message: &str,
    accept: &str,
    warning: bool,
    yes: impl FnOnce() + 'static,
) {
    let Ok(d) = crate::Prompt::new().map(themed) else {
        return;
    };
    d.set_heading(title.into());
    d.set_message(message.into());
    d.set_accept_label(accept.into());
    d.set_warning(warning);
    let yes = Cell::new(Some(yes));
    d.on_accepted(move || {
        if let Some(yes) = yes.take() {
            yes();
        }
    });
    if show_child(parent, d).is_err() {
        notify(title, message);
    }
}

fn enable(_ui: &impl ComponentHandle, _on: bool) {
    #[cfg(windows)]
    {
        _ui.window().with_winit_window(|w| w.set_enable(_on));
    }
}

// 导入、导出使用系统文件对话框。只在本线程弹出对话框时处理顶层窗口。
#[cfg(windows)]
fn settings_file_dialog(show: impl FnOnce() -> Option<PathBuf>) -> Option<PathBuf> {
    use std::ptr::null_mut;
    use windows_sys::Win32::{
        Foundation::*, System::Threading::GetCurrentThreadId, UI::WindowsAndMessaging::*,
    };
    unsafe extern "system" fn init(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        unsafe {
            if code == HC_ACTION as i32 {
                let msg = &*(lp as *const CWPSTRUCT);
                let h = msg.hwnd;
                if msg.message == WM_INITDIALOG && GetAncestor(h, GA_ROOT) == h {
                    crate::utils::exclude_global_mouse(windows::Win32::Foundation::HWND(h));
                    let style = GetWindowLongW(h, GWL_EXSTYLE) as u32;
                    SetWindowLongW(
                        h,
                        GWL_EXSTYLE,
                        ((style & !WS_EX_TOOLWINDOW) | WS_EX_APPWINDOW) as i32,
                    );
                }
            }
            CallNextHookEx(null_mut(), code, wp, lp)
        }
    }
    let hook =
        unsafe { SetWindowsHookExW(WH_CALLWNDPROC, Some(init), null_mut(), GetCurrentThreadId()) };
    let path = show();
    if !hook.is_null() {
        unsafe { UnhookWindowsHookEx(hook) };
    }
    path
}

// 以当前窗口中心和用户调整过的尺寸为基准，避开旧的最小、最大尺寸限制。
fn resize_settings(ui: &Settings, ratio: f32) {
    let window = ui.window();
    if window.is_maximized() || !window.is_visible() {
        return;
    }
    let size = window.size();
    let scaled = |n: u32| (n as f32 * ratio).round() as u32;
    let target = slint::PhysicalSize::new(scaled(size.width), scaled(size.height));
    let mut pos = window.position();
    pos.x += (size.width as i32 - target.width as i32) / 2;
    pos.y += (size.height as i32 - target.height as i32) / 2;
    let weak = ui.as_weak();
    // Slint 通过零延时任务更新原生窗口约束，同一时刻的任务不保证先后顺序。
    slint::Timer::single_shot(std::time::Duration::from_millis(1), move || {
        let Some(ui) = weak.upgrade() else { return };
        let window = ui.window();
        window.with_winit_window(|w| {
            if let Some(area) = crate::utils::work_area(w, window.position()) {
                window.set_position(crate::utils::fit_position(pos, target, area));
            }
        });
        window.set_size(target);
    });
}

pub(crate) async fn show_window(ui: &impl ComponentHandle) -> Result<()> {
    let window = ui.window();
    let w = window.winit_window().await?;
    crate::utils::center_window(window, &w);
    ui.show()?;
    #[cfg(windows)]
    w.set_skip_taskbar(false);
    Ok(())
}

fn show_child(
    parent: Option<&(impl ComponentHandle + 'static)>,
    d: impl ComponentHandle + 'static,
) -> Result<()> {
    #[cfg(windows)]
    let settings_dialog = parent.is_some_and(|p| {
        let owner = p as &dyn std::any::Any;
        owner.is::<Settings>() || owner.is::<crate::PinHistory>()
    });
    let owner = parent.map(ComponentHandle::as_weak);
    // 显示后只由 Slint 持有弹窗，关闭时释放窗口和所有回调。
    slint::spawn_local(async move {
        let window = d.window();
        let result = window.winit_window().await.and_then(|_native| {
            #[cfg(windows)]
            if settings_dialog {
                if let Ok(hwnd) = crate::utils::win32_handle(&_native) {
                    crate::utils::exclude_global_mouse(hwnd);
                }
            } else {
                crate::utils::prepare_tool_window(&_native);
            }
            let parent = owner.and_then(|w| w.upgrade());
            if let Some(ui) = &parent {
                let weak = ui.as_weak();
                window.on_close_requested(move || {
                    if let Some(ui) = weak.upgrade() {
                        enable(&ui, true);
                        focus_window(ui.window());
                    }
                    slint::CloseRequestResponse::HideWindow
                });
                let origin = ui.window().position();
                let size = ui.window().size();
                let child = window.size();
                let mut pos = slint::PhysicalPosition::new(
                    origin.x + (size.width as i32 - child.width as i32) / 2,
                    origin.y + (size.height as i32 - child.height as i32) / 2,
                );
                if let Some(area) = crate::utils::work_area(&_native, origin) {
                    pos = crate::utils::fit_position(pos, child, area);
                }
                window.set_position(pos);
            }
            d.show()?;
            #[cfg(windows)]
            if settings_dialog {
                _native.set_skip_taskbar(false);
            }
            if let Some(ui) = &parent {
                enable(ui, false);
            }
            focus_window(window);
            Ok(())
        });
        if let Err(e) = result {
            notify("打开弹窗失败", &e.to_string());
        }
    })?;
    Ok(())
}

mod gestures;
#[cfg(windows)]
pub mod input;
mod keys;
use keys::{Bindings, Shortcuts};

// Slint 的全局属性按窗口实例化，所有窗口绑定同一份外观数据。
thread_local! {
    static APPEARANCE: ModelRc<i32> = ModelRc::from([0, 0, 100]);
    #[cfg(target_os = "windows")]
    static EDITOR: RefCell<std::rc::Weak<Manager>> = RefCell::default();
}

pub fn themed<T: ComponentHandle>(ui: T) -> T
where
    for<'a> Theme<'a>: slint::Global<'a, T>,
{
    APPEARANCE.with(|model| ui.global::<Theme>().set_appearance(model.clone()));
    ui
}

// 录屏和长截图共用的独立下拉菜单，失焦时收起。
pub(crate) fn tool_menu() -> Result<crate::ToolMenu> {
    let menu = themed(crate::ToolMenu::new()?);
    let weak = menu.as_weak();
    menu.window().on_winit_window_event(move |_, event| {
        if matches!(event, WindowEvent::Focused(false))
            && let Some(menu) = weak.upgrade()
        {
            let _ = menu.hide();
        }
        EventResult::Propagate
    });
    Ok(menu)
}

const UI_SCALES: [u8; 6] = [80, 90, 100, 110, 125, 150];
const PREVIEW_FPS: [u8; 4] = [5, 10, 15, 30];

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Config {
    mode: u8,
    accent: u8,
    ui_scale: u8,
    autostart: bool,
    admin: bool,
    guides: bool,
    magnifier: bool,
    #[serde(default = "default_snap", deserialize_with = "read_snap")]
    snap: u8, // 0=元素，1=窗口，2=无
    #[serde(default = "default_ocr_unload", deserialize_with = "read_ocr_unload")]
    ocr_unload: u8, // 立即、空闲 1 分钟、空闲 5 分钟、关闭
    #[serde(
        default = "default_ocr_threads",
        alias = "ocr_low_cpu",
        deserialize_with = "read_threads"
    )]
    ocr_threads: u8,
    pin_history: u8,
    scroll_level: u8,
    scroll_limit: u8,
    scroll_preview_fps: u8,
    mouse: crate::mouse::Config,
    hotkeys: Vec<crate::mouse::Action>,
    #[serde(deserialize_with = "read_shortcuts")]
    shortcuts: Shortcuts,
}

// 保留截图快捷键原有下标，新增的全局快捷键追加到末尾。
const SHORTCUTS: [&str; 16] = [
    "F1",
    "F2",
    "Shift+F2",
    "F3",
    "Ctrl+C",
    "Ctrl+S",
    "MouseMiddle",
    "Ctrl+Z",
    "Esc",
    "Shift",
    "C",
    "Ctrl+Enter",
    "Alt",
    "F4",
    "Shift+F3",
    "Shift+F1",
];

fn default_snap() -> u8 {
    1
}

pub const fn default_ocr_unload() -> u8 {
    2
}

pub const fn default_ocr_threads() -> u8 {
    4
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: 0,
            accent: 0,
            ui_scale: 100,
            autostart: false,
            admin: true,
            guides: true,
            magnifier: true,
            snap: default_snap(),
            ocr_unload: default_ocr_unload(),
            ocr_threads: default_ocr_threads(),
            pin_history: 100,
            scroll_level: 1,
            scroll_limit: 1,
            scroll_preview_fps: 15,
            mouse: Default::default(),
            hotkeys: vec![],
            shortcuts: SHORTCUTS.map(str::to_owned),
        }
    }
}

pub fn default_action_enabled() -> bool {
    true
}

impl Default for crate::mouse::Config {
    fn default() -> Self {
        let trigger = |enabled, op: &str, args: &[&str]| crate::mouse::Trigger {
            enabled,
            actions: args
                .iter()
                .map(|&arg| {
                    if arg.is_empty() {
                        vec![]
                    } else {
                        vec![vec![op.into(), arg.into()]]
                    }
                })
                .collect(),
        };
        let global = [
            ("UP", "复制", "SendKeys", "Ctrl+C"),
            ("DOWN", "粘贴", "SendKeys", "Ctrl+V"),
            ("LEFT", "后退", "SendKeys", "Back"),
            ("RIGHT", "前进", "SendKeys", "Forward"),
            ("UP-DOWN", "转到顶部", "SendKeys", "Home"),
            ("DOWN-UP", "转到底部", "SendKeys", "End"),
            ("/ UP", "最大化 / 还原", "Window", "Maximize"),
            ("/ DOWN", "最小化", "Window", "Minimize"),
            ("\\ UP", "切换窗口", "Window", "Switch"),
            ("\\ DOWN", "任务视图", "Window", "TaskView"),
            ("C", "计算器", "Execute", "calc.exe"),
            ("O", "文字识别", "Internal", "OCR"),
            ("S", "保存", "SendKeys", "Ctrl+S"),
        ]
        .into_iter()
        .map(|(sign, name, cmd, param)| crate::mouse::Action {
            sign: sign.into(),
            name: name.into(),
            commands: vec![vec![cmd.into(), param.into()]],
            enabled: default_action_enabled(),
        })
        .collect();
        Self {
            enabled: true,
            arrow: true,
            width: 4,
            font: 26,
            offset: 160,
            timeout: 800,
            distance: 10,
            sensitivity: 50,
            global,
            groups: vec![],
            excluded: vec![],
            zone_enabled: true,
            zone_shake: false,
            zone_rows: 3,
            zone_columns: 3,
            triggers: [
                trigger(true, "System", &["BrightnessUp", "BrightnessDown", ""]),
                trigger(true, "System", &["VolumeUp", "VolumeDown", "Mute"]),
                trigger(false, "SendKeys", &["Ctrl+Shift+Tab", "Ctrl+Tab", ""]),
                trigger(false, "SendKeys", &["PageUp", "PageDown", ""]),
                trigger(false, "Window", &["TaskView"]),
                trigger(false, "Window", &["Switch"]),
                trigger(false, "Internal", &["Capture"]),
                trigger(false, "Internal", &["OCR"]),
            ],
        }
    }
}

// 兼容旧配置中使用开关的选项。
#[derive(Deserialize)]
#[serde(untagged)]
enum OptionValue {
    Number(u8),
    Switch(bool),
}

fn read_snap<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<u8, D::Error> {
    match OptionValue::deserialize(d)? {
        OptionValue::Number(n @ 0..=2) => Ok(n),
        OptionValue::Number(_) => Err(serde::de::Error::custom("智能吸附模式无效")),
        OptionValue::Switch(true) => Ok(default_snap()),
        OptionValue::Switch(false) => Ok(2),
    }
}

fn read_ocr_unload<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<u8, D::Error> {
    match OptionValue::deserialize(d)? {
        OptionValue::Number(n @ 0..=3) => Ok(n),
        OptionValue::Number(_) => Err(serde::de::Error::custom("OCR 模型卸载模式无效")),
        OptionValue::Switch(true) => Ok(default_ocr_unload()),
        OptionValue::Switch(false) => Ok(3),
    }
}

fn read_threads<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<u8, D::Error> {
    Ok(match OptionValue::deserialize(d)? {
        OptionValue::Number(n) => n,
        OptionValue::Switch(true) => 2,
        OptionValue::Switch(false) => default_ocr_threads(),
    })
}

fn read_shortcuts<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Shortcuts, D::Error> {
    let mut keys = Vec::<String>::deserialize(d)?;
    // 旧配置没有第 4 个全局快捷键，保留原有的局部按键顺序。
    if keys.len() == keys::SLOW - 1 {
        let quick = std::iter::once(SHORTCUTS[3])
            .chain(["Ctrl+F3", "Alt+F3", "Shift+F3"])
            .find(|key| !keys.iter().any(|k| k.eq_ignore_ascii_case(key)))
            .ok_or_else(|| serde::de::Error::custom("快捷键 F3 及其组合已被占用"))?;
        keys.insert(3, quick.into());
    }
    if keys.len() == keys::SLOW {
        keys.push(SHORTCUTS[keys::SLOW].into());
    }
    if (keys::ZONE..SHORTCUTS.len()).contains(&keys.len()) {
        keys.resize(SHORTCUTS.len(), String::new());
    }
    keys.try_into()
        .map_err(|_| serde::de::Error::custom("快捷键数量无效"))
}

impl Config {
    fn apply_appearance(&self) -> Option<f32> {
        APPEARANCE.with(|model| {
            let previous = model.row_data(2).unwrap();
            let scale = i32::from(self.ui_scale);
            model.set_row_data(0, self.mode.into());
            model.set_row_data(1, self.accent.into());
            (scale != previous).then(|| {
                model.set_row_data(2, scale);
                scale as f32 / previous as f32
            })
        })
    }

    fn read(path: &Path) -> Result<Self> {
        Self::validate(serde_json::from_reader(fs::File::open(path)?)?)
    }

    fn validate(mut config: Self) -> Result<Self> {
        if config.mode > 2 || config.accent > 6 {
            return Err("无效的主题配置".into());
        }
        if !UI_SCALES.contains(&config.ui_scale) {
            return Err("无效的 UI 大小".into());
        }
        if config.scroll_level > 2
            || config.scroll_limit > 2
            || !PREVIEW_FPS.contains(&config.scroll_preview_fps)
        {
            return Err("长截图档位无效".into());
        }
        if !(1..=6).contains(&config.ocr_threads)
            || !(10..=200).contains(&config.pin_history)
            || !config.pin_history.is_multiple_of(5)
        {
            return Err("OCR 线程数或贴图记录数量无效".into());
        }
        config.validate_keys()?;
        config.mouse.validate()?;
        Ok(config)
    }

    fn write(&self, path: &Path) -> Result<()> {
        write_json(path, self)
    }

    fn fields(&self) -> Result<Fields> {
        let serde_json::Value::Object(fields) = serde_json::to_value(self)? else {
            unreachable!()
        };
        Ok(fields)
    }
}

type Fields = serde_json::Map<String, serde_json::Value>;

// “其它功能”的拖拽区和屏幕边缘动作也存放在 mouse 下，迁移时归入软件配置。
fn select_fields(fields: &mut Fields, mut include: impl FnMut(usize) -> bool) {
    fields.retain(|name, value| match (name.as_str(), value) {
        ("shortcuts", _) => include(0),
        ("mouse", serde_json::Value::Object(mouse)) => {
            mouse.retain(|key, _| {
                include(if key == "triggers" || key.starts_with("zone_") {
                    3
                } else {
                    1
                })
            });
            !mouse.is_empty()
        }
        ("mouse", _) => include(1),
        ("hotkeys", _) => include(2),
        _ => include(3),
    });
}

fn merge_fields(mut current: Fields, mut incoming: Fields) -> Result<Config> {
    if let Some(legacy) = incoming.remove("ocr_low_cpu") {
        incoming.entry("ocr_threads").or_insert(legacy);
    }
    if let Some(serde_json::Value::Object(mouse)) = incoming.get_mut("mouse")
        && let Some(serde_json::Value::Object(base)) = current.get_mut("mouse")
    {
        base.append(mouse);
        incoming.remove("mouse");
    }
    current.append(&mut incoming);
    Config::validate(serde_json::from_value(current.into())?)
}

fn write_json(path: &Path, data: &impl Serialize) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().ok_or("无法获取配置目录")?)?;
    serde_json::to_writer_pretty(&mut temp, data)?;
    temp.persist(path)?;
    Ok(())
}

fn transfer_path(ui: &Settings, import: bool) -> Option<PathBuf> {
    let dialog = rfd::FileDialog::new().add_filter("UTools 配置", &["json"]);
    ui.window()
        .with_winit_window(|w| {
            let dialog = dialog.set_parent(w);
            let show = || {
                if import {
                    dialog.set_title("导入配置").pick_file()
                } else {
                    dialog
                        .set_title("导出配置")
                        .set_file_name("UTools.json")
                        .save_file()
                }
            };
            #[cfg(windows)]
            return settings_file_dialog(show);
            #[cfg(not(windows))]
            show()
        })
        .flatten()
}

pub(crate) struct Manager {
    #[cfg(windows)]
    helper: RefCell<Option<input::Helper>>,
    #[cfg(windows)]
    tray: slint::Weak<AppTray>,
    #[cfg(windows)]
    listener: RefCell<Option<crate::mouse::native::Listener>>,
    pins: Rc<crate::pin::Manager>,
    zone: Rc<crate::drop_zone::Zone>,
    path: PathBuf,
    config: RefCell<Config>,
    keys: RefCell<Bindings>,
    capture: slint::Weak<Capture>,
    window: RefCell<slint::Weak<Settings>>,
    recording: RefCell<slint::Weak<crate::GestureDialog>>,
    mods: Cell<ModifiersState>,
}

fn load() -> Result<(PathBuf, Config)> {
    let path = std::env::current_exe()?.with_file_name("settings.json");
    let save = !path.exists();
    let config = if save {
        Config::default()
    } else {
        Config::read(&path).unwrap_or_else(|e| {
            notify("读取配置失败，暂用默认设置", &e.to_string());
            Config::default()
        })
    };
    if save && let Err(e) = config.write(&path) {
        notify("保存配置失败", &e.to_string());
    }
    Ok((path, config))
}

pub fn init(
    tray: &AppTray,
    capture: &Capture,
    pins: Rc<crate::pin::Manager>,
) -> Result<Rc<Manager>> {
    let (path, config) = load()?;
    crate::ocr::set_threads(config.ocr_threads);
    pins.set_history_limit(config.pin_history.into())?;
    let manager = Rc::new(Manager {
        #[cfg(windows)]
        helper: RefCell::default(),
        #[cfg(windows)]
        tray: tray.as_weak(),
        #[cfg(windows)]
        listener: RefCell::default(),
        pins,
        zone: Default::default(),
        path,
        config: RefCell::new(config),
        keys: RefCell::new(Bindings::new()?),
        capture: capture.as_weak(),
        window: RefCell::default(),
        recording: RefCell::default(),
        mods: Cell::default(),
    });
    #[cfg(windows)]
    {
        let m = manager.clone();
        tray.on_input_stopped(move || {
            m.input_failed("辅助进程已退出");
            let ui = m.window.borrow().upgrade();
            let register = ui.as_ref().is_none_or(|w| w.get_editing() < 0);
            m.sync_input(ui.as_ref(), register);
        });
    }
    manager.apply(true);
    let conflicts = manager.conflicts(None);
    if !conflicts.is_empty() {
        notify("快捷键已被占用", &conflicts);
    }

    let m = manager.clone();
    crate::capture::init(tray, capture, manager.pins.clone(), move |ui| {
        let m = m.clone();
        let weak = ui.as_weak();
        let mut local = keys::CaptureKeys::default();
        #[cfg(windows)]
        let mut pointer_moved = false;
        ui.window().on_winit_window_event(move |window, event| {
            if matches!(event, WindowEvent::CursorEntered { .. }) {
                focus_window(window);
            }
            if local.precision_move(window, event) {
                return EventResult::PreventDefault;
            }
            #[cfg(windows)]
            match event {
                WindowEvent::CursorMoved { .. } | WindowEvent::CursorLeft { .. } => {
                    pointer_moved = true
                }
                WindowEvent::RedrawRequested if std::mem::take(&mut pointer_moved) => {
                    // Slint 按更新区逐块 BitBlt。横竖线和放大镜必须一次提交，避免桌面合成读到半帧。
                    if let Some(ui) = weak.upgrade()
                        && ui.get_active_tool() == 0
                        && (ui.get_show_guides() || (!ui.get_quick() && ui.get_show_magnifier()))
                        && let Some(Ok(hwnd)) = window.with_winit_window(crate::utils::win32_handle)
                    {
                        unsafe {
                            windows_sys::Win32::Graphics::Gdi::InvalidateRect(
                                hwnd.0,
                                std::ptr::null(),
                                0,
                            );
                        }
                    }
                }
                _ => {}
            }
            if let Some(i) = local.action(event, &m.config.borrow().shortcuts)
                && weak.upgrade().is_some_and(|c| c.invoke_shortcut(i as i32))
            {
                return EventResult::PreventDefault;
            }
            EventResult::Propagate
        });
    })?;

    let zone = manager.zone.clone();
    tray.on_show_zone(move || zone.show());
    let zone = manager.zone.clone();
    tray.on_toggle_zone(move || zone.toggle());
    let weak = tray.as_weak();
    GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
        let _ = weak.upgrade_in_event_loop(move |tray| {
            tray.invoke_hotkey(event.id as i32, event.state == HotKeyState::Pressed);
        });
    }));
    let m = manager.clone();
    let weak = tray.as_weak();
    tray.on_hotkey(move |id, down| {
        let Some(i) = m.keys.borrow_mut().pressed(id as u32, down) else {
            return;
        };
        #[cfg(windows)]
        if i >= SHORTCUTS.len() {
            let action = m.config.borrow().hotkeys[i - SHORTCUTS.len()].clone();
            return crate::mouse::native::hotkey(
                crate::mouse::native::Host::App(weak.clone()),
                action,
            );
        }
        if let Some(tray) = weak.upgrade() {
            builtin(&tray, i);
        }
    });
    let m = manager.clone();
    tray.on_settings_request(move || {
        if let Err(e) = m.open() {
            notify("打开设置失败", &e.to_string());
        }
    });
    Ok(manager)
}

fn builtin(tray: &AppTray, index: usize) {
    match index {
        0 => tray.invoke_capture(false),
        1 => tray.invoke_reopen_last_pin(),
        2 => tray.invoke_close_all_request(),
        3 => tray.invoke_capture(true),
        keys::ZONE => tray.invoke_toggle_zone(),
        keys::AUDIO => tray.invoke_open_audio(),
        keys::HISTORY => tray.invoke_show_history(),
        _ => {}
    }
}

impl Manager {
    fn sync_input(&self, ui: Option<&Settings>, register: bool) {
        #[cfg(windows)]
        if register {
            EDITOR.take();
        }
        #[cfg(windows)]
        let (remote, register) = match self.sync_helper(register, ui.is_some()) {
            Ok(remote) => (remote, register),
            Err(e) => {
                self.input_failed(&e.to_string());
                (false, true)
            }
        };
        #[cfg(not(windows))]
        let remote = false;
        if !remote {
            let c = self.config.borrow();
            #[cfg(windows)]
            self.apply_gestures(&c.mouse);
            if register {
                self.keys.borrow_mut().register(&c, ui.is_some());
            }
        }
        if register && let Some(ui) = ui {
            ui.set_conflicts(ModelRc::from(self.keys.borrow().conflicts.as_slice()));
        }
    }

    fn apply(&self, register: bool) {
        let ui = self.window.borrow().upgrade();
        let resize_ratio = self.config.borrow().apply_appearance();
        if register {
            self.sync_input(ui.as_ref(), true);
        }
        let c = self.config.borrow();
        let capture = self.capture.upgrade();
        if register {
            let labels = ModelRc::from(c.shortcuts.each_ref().map(|key| match key.as_str() {
                "MouseMiddle" => "鼠标中键".into(),
                name => name.into(),
            }));
            if let Some(capture) = &capture {
                capture.set_shortcuts(labels.clone());
            }
            if let Some(ui) = &ui {
                ui.set_shortcuts(labels);
            }
        }
        crate::ocr::set_auto_unload(c.ocr_unload);
        self.zone.configure(&c.mouse, resize_ratio.is_some());
        if let Some(capture) = capture {
            capture.set_show_guides(c.guides);
            capture.set_show_magnifier(c.magnifier);
            capture.set_snap_mode(if cfg!(windows) { c.snap.into() } else { 2 });
            capture.set_scroll_level(c.scroll_level.into());
            capture.set_scroll_limit(c.scroll_limit.into());
            capture.set_scroll_preview_fps(c.scroll_preview_fps.into());
        }
        if let Some(ui) = ui {
            if let Some(ratio) = resize_ratio {
                resize_settings(&ui, ratio);
            }
            gestures::refresh(&ui, &c);
            ui.set_ui_size(UI_SCALES.iter().position(|&n| n == c.ui_scale).unwrap() as i32);
            ui.set_autostart(c.autostart);
            ui.set_admin(c.admin);
            ui.set_guides(c.guides);
            ui.set_magnifier(c.magnifier);
            ui.set_snap(c.snap.into());
            ui.set_zone_enabled(c.mouse.zone_enabled);
            ui.set_zone_shake(c.mouse.zone_shake);
            ui.set_zone_rows(c.mouse.zone_rows.into());
            ui.set_zone_columns(c.mouse.zone_columns.into());
            ui.set_ocr_unload(c.ocr_unload.into());
            ui.set_ocr_threads(c.ocr_threads.into());
            ui.set_pin_history(c.pin_history.into());
            ui.set_scroll_level(c.scroll_level.into());
            ui.set_scroll_limit(c.scroll_limit.into());
            ui.set_scroll_preview_index(
                PREVIEW_FPS
                    .iter()
                    .position(|&n| n == c.scroll_preview_fps)
                    .unwrap() as i32,
            );
        }
    }

    fn conflicts(&self, edited: Option<usize>) -> String {
        let keys = self.keys.borrow();
        let c = self.config.borrow();
        c.shortcuts
            .iter()
            .chain(c.hotkeys.iter().map(|a| &a.sign))
            .enumerate()
            .filter(|(i, _)| keys.conflicts[*i] && edited.is_none_or(|index| *i == index))
            .map(|(_, key)| key.as_str())
            .collect::<Vec<_>>()
            .join("、")
    }

    fn message(&self, title: &str, text: &str) {
        if let Some(ui) = self.window.borrow().upgrade() {
            prompt(Some(&ui), title, text, "", true, || {});
        }
    }

    fn save(&self, mut next: Config, edited: Option<usize>) -> Result<()> {
        let old = self.config.borrow();
        let register = next.admin != old.admin
            || edited.is_some()
            || next.shortcuts != old.shortcuts
            || next.hotkeys != old.hotkeys
            || next.mouse.zone_enabled != old.mouse.zone_enabled;
        if register {
            next.validate_keys()?;
        }
        let startup = next.autostart != old.autostart;
        if startup {
            set_autostart(next.autostart)?;
        }
        if let Err(e) = next.write(&self.path) {
            if startup {
                let _ = set_autostart(old.autostart);
            }
            return Err(e);
        }
        let limit = next.pin_history;
        let enabling = next.admin && !old.admin;
        #[cfg(windows)]
        let mouse_changed =
            next.mouse != old.mouse || next.mode != old.mode || next.accent != old.accent;
        drop(old);
        self.config.replace(next);
        self.apply(register);
        #[cfg(windows)]
        if !register && mouse_changed {
            self.sync_input(None, false);
        }
        if enabling && !self.config.borrow().admin {
            self.config.borrow().write(&self.path)?;
        }
        self.pins.set_history_limit(limit.into())?;
        if register {
            let taken = self.conflicts(edited);
            if !taken.is_empty() {
                self.message(
                    "快捷键已被占用",
                    &format!("系统无法注册 {taken}。已保留设置，请解除占用或更换快捷键。"),
                );
            }
        }
        Ok(())
    }

    fn transfer(self: &Rc<Self>, import: bool) -> Result<()> {
        let Some(ui) = self.window.borrow().upgrade() else {
            return Ok(());
        };
        let mut current = self.config.borrow().fields()?;
        let mut fields = if import {
            let Some(path) = transfer_path(&ui, true) else {
                return Ok(());
            };
            let data: Fields = serde_json::from_reader(fs::File::open(path)?)?;
            if let Some(key) = data
                .keys()
                .find(|k| !current.contains_key(*k) && *k != "ocr_low_cpu")
            {
                return Err(format!("无法识别的配置项「{key}」").into());
            }
            data
        } else {
            std::mem::take(&mut current)
        };
        let mut available = [false; 4];
        select_fields(&mut fields, |i| {
            available[i] = true;
            true
        });
        if fields.is_empty() {
            return Err("文件中没有可导入的配置".into());
        }
        let dialog = themed(crate::Prompt::new()?);
        let action = if import { "导入" } else { "导出" };
        dialog.set_heading(format!("{action}配置").into());
        dialog.set_message(format!("选择要{action}的配置").into());
        dialog.set_accept_label(action.into());
        dialog.set_available(ModelRc::from(available));
        dialog.set_selected(ModelRc::from(available));
        let (weak, parent, m) = (dialog.as_weak(), ui.as_weak(), self.clone());
        dialog.on_accepted(move || {
            let (Some(d), Some(ui)) = (weak.upgrade(), parent.upgrade()) else {
                return;
            };
            let selected = d.get_selected();
            select_fields(&mut fields, |i| selected.row_data(i) == Some(true));
            let result = if import {
                merge_fields(std::mem::take(&mut current), std::mem::take(&mut fields))
                    .and_then(|c| m.save(c, None))
                    .map(|()| m.message("导入配置", "所选配置已导入并生效。"))
            } else if let Some(path) = transfer_path(&ui, false) {
                write_json(&path, &fields)
            } else {
                return;
            };
            if let Err(e) = result {
                m.message("配置操作失败", &e.to_string());
            }
        });
        show_child(Some(&ui), dialog)
    }

    fn open(self: &Rc<Self>) -> Result<()> {
        if let Some(ui) = self.window.borrow().upgrade() {
            ui.window().set_minimized(false);
            focus_window(ui.window());
            return Ok(());
        }

        // show 只在窗口可见期间持有强引用，关闭时连同控件、回调一起释放。
        let ui = themed(Settings::new()?);
        self.window.replace(ui.as_weak());
        ui.set_ui_sizes(ModelRc::from(UI_SCALES.map(|n| format!("{n}%").into())));
        ui.set_version(env!("CARGO_PKG_VERSION").into());
        ui.set_windows_features(cfg!(windows));
        let date = chrono::DateTime::from_timestamp(env!("BUILD_TIMESTAMP").parse()?, 0).unwrap();
        ui.set_build_date(
            date.with_timezone(&chrono::Local)
                .format("%Y-%m-%d")
                .to_string()
                .into(),
        );
        self.apply(true);

        let m = self.clone();
        ui.on_set_option(move |option, value| {
            let mut c = m.config.borrow().clone();
            match option {
                0 => c.mode = value as u8,
                1 => c.accent = value as u8,
                2 => c.autostart = value != 0,
                3 => c.guides = value != 0,
                4 => c.magnifier = value != 0,
                5 => c.ocr_unload = value as u8,
                6 => c.ocr_threads = value as u8,
                7 => c.pin_history = value as u8,
                8 => c.scroll_level = value as u8,
                9 => c.snap = value as u8,
                10 => c.mouse.zone_enabled = value != 0,
                11 => c.mouse.zone_shake = value != 0,
                12 => c.mouse.zone_rows = value as u8,
                13 => c.mouse.zone_columns = value as u8,
                14 => c.admin = value != 0,
                15 => c.scroll_limit = value as u8,
                16 => c.ui_scale = UI_SCALES[value as usize],
                17 => c.scroll_preview_fps = PREVIEW_FPS[value as usize],
                _ => return,
            }
            if let Err(e) = m.save(c, None) {
                m.apply(false);
                m.message("保存配置失败", &e.to_string());
            }
        });
        let m = self.clone();
        ui.on_transfer(move |import| {
            if let Err(e) = m.transfer(import) {
                m.message("配置操作失败", &e.to_string());
            }
        });
        let pins = self.pins.clone();
        let parent = ui.as_weak();
        ui.on_clear_history(move || pins.confirm_clear(parent.upgrade().as_ref()));
        let m = self.clone();
        let weak = ui.as_weak();
        ui.on_reset_keys(move || {
            let m = m.clone();
            prompt(
                weak.upgrade().as_ref(),
                "恢复快捷键",
                "确定恢复软件快捷键？自定义全局热键不受影响。",
                "恢复默认值",
                false,
                move || {
                    let mut c = m.config.borrow().clone();
                    c.shortcuts = SHORTCUTS.map(str::to_owned);
                    if let Err(e) = m.save(c, None) {
                        m.message("恢复默认值失败", &e.to_string());
                    }
                },
            );
        });

        #[cfg(windows)]
        crate::update::bind(&ui);
        self.bind_editor(&ui);
        crate::ocr::models::bind(&ui);
        self.bind_gestures(&ui);
        slint::spawn_local(async move {
            if let Err(e) = show_window(&ui).await {
                notify("打开设置失败", &e.to_string());
            }
        })?;
        Ok(())
    }

    fn cancel_edit(&self, ui: &Settings) {
        if let Some(d) = self.recording.take().upgrade() {
            d.set_pending("".into());
        }
        ui.set_editing(-1);
        self.sync_input(Some(ui), true);
        gestures::refresh(ui, &self.config.borrow());
    }

    fn edit_key(&self, ui: &Settings, key: PhysicalKey) {
        if key == PhysicalKey::Code(KeyCode::Escape) {
            self.cancel_edit(ui);
        } else {
            self.finish_edit(ui, keys::input(key, self.mods.get()));
        }
    }

    fn finish_edit(&self, ui: &Settings, input: Result<Option<String>>) {
        let Ok(index) = usize::try_from(ui.get_editing()) else {
            return;
        };
        let Some(key) = input.transpose() else { return };
        if index == SHORTCUTS.len() {
            if let Some(d) = self.recording.borrow().upgrade() {
                match key {
                    Ok(key) => {
                        d.set_hotkey(key.into());
                        d.invoke_validate();
                    }
                    Err(e) => d.set_problem(e.to_string().into()),
                }
            }
            return self.cancel_edit(ui);
        }
        ui.set_editing(-1);
        let result = key.and_then(|key| {
            let mut c = self.config.borrow().clone();
            c.shortcuts[index] = key;
            self.save(c, Some(index))
        });
        if let Err(e) = result {
            self.sync_input(Some(ui), true);
            self.message("无法设置快捷键", &e.to_string());
        }
    }

    fn bind_hotkey(self: &Rc<Self>, d: &crate::GestureDialog) {
        let m = self.clone();
        let weak = d.as_weak();
        d.on_record(move || {
            if let Some(ui) = m.window.borrow().upgrade() {
                m.recording.replace(weak.clone());
                ui.invoke_edit(SHORTCUTS.len() as i32);
            }
        });
        self.listen_for_keys(d.window(), true);
    }

    fn pending(&self, ui: &Settings) {
        let mut text = keys::prefix(keys::modifiers(self.mods.get()));
        if text.is_empty() {
            text = "请输入快捷键".into();
        }
        if let Some(d) = self.recording.borrow().upgrade() {
            d.set_pending(text.into());
        } else {
            ui.set_pending(text.into());
        }
    }

    fn bind_editor(self: &Rc<Self>, ui: &Settings) {
        self.mods.set(ModifiersState::empty());
        let m = self.clone();
        ui.on_edit(move |i| {
            if let Some(ui) = m.window.borrow().upgrade() {
                #[cfg(target_os = "windows")]
                EDITOR.with(|editor| editor.replace(Rc::downgrade(&m)));
                m.keys.borrow_mut().suspend();
                #[cfg(windows)]
                m.suspend_helper();
                ui.set_editing(i);
                m.pending(&ui);
            }
        });
        self.listen_for_keys(ui.window(), false);
        let m = self.clone();
        ui.window().on_close_requested(move || {
            let ui = m.window.take().upgrade();
            if ui.is_some_and(|w| w.get_editing() >= 0) {
                m.sync_input(None, true);
            }
            slint::CloseRequestResponse::HideWindow
        });
    }

    fn listen_for_keys(self: &Rc<Self>, window: &slint::Window, dialog: bool) {
        let m = self.clone();
        window.on_winit_window_event(move |_, event| {
            let Some(ui) = m.window.borrow().upgrade() else {
                return EventResult::Propagate;
            };
            if let WindowEvent::ModifiersChanged(value) = event {
                m.mods.set(value.state());
            }
            if matches!(event, WindowEvent::Focused(false)) {
                m.mods.set(ModifiersState::empty());
            }
            let index = ui.get_editing();
            if index < 0 || dialog != (index as usize == SHORTCUTS.len()) {
                return EventResult::Propagate;
            }
            match event {
                WindowEvent::ModifiersChanged(_) => {
                    m.pending(&ui);
                    return EventResult::Propagate;
                }
                WindowEvent::KeyboardInput {
                    event,
                    is_synthetic: false,
                    ..
                } => {
                    if !event.repeat && event.state.is_pressed() {
                        m.edit_key(&ui, event.physical_key);
                    } else if !event.state.is_pressed()
                        && index as usize == keys::SLOW
                        && let Some(name) = keys::modifier_name(event.physical_key)
                    {
                        m.finish_edit(&ui, Ok(Some(name.into())));
                    }
                }
                WindowEvent::MouseInput {
                    state: ElementState::Pressed,
                    button: MouseButton::Middle,
                    ..
                } if index as usize == keys::PIN => {
                    m.finish_edit(&ui, Ok(Some(SHORTCUTS[keys::PIN].to_owned())));
                }
                WindowEvent::MouseInput {
                    state: ElementState::Pressed,
                    ..
                }
                | WindowEvent::Focused(false)
                | WindowEvent::CloseRequested => {
                    m.cancel_edit(&ui);
                    return EventResult::Propagate;
                }
                _ => return EventResult::Propagate,
            };
            EventResult::PreventDefault
        });
    }
}

// Windows 截走已注册热键的按下事件，仅在设置框仍等待输入时补收松开事件。
#[cfg(target_os = "windows")]
pub fn editor_key(key: PhysicalKey) {
    let Some(m) = EDITOR.with(|editor| editor.borrow().upgrade()) else {
        return;
    };
    let Some(ui) = m.window.borrow().upgrade() else {
        return;
    };
    let dialog = m.recording.borrow().upgrade();
    let window = dialog.as_ref().map_or(ui.window(), ComponentHandle::window);
    if ui.get_editing() >= 0 && window.with_winit_window(|w| w.has_focus()) == Some(true) {
        m.edit_key(&ui, key);
    }
}

#[cfg(target_os = "windows")]
fn set_autostart(enabled: bool) -> Result<()> {
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};
    let (run, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run")?;
    if enabled {
        run.set_value(
            "UTools.Desktop",
            &format!("\"{}\"", std::env::current_exe()?.display()),
        )?;
    } else if let Err(e) = run.delete_value("UTools.Desktop")
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(e.into());
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn set_autostart(enabled: bool) -> Result<()> {
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("无法获取用户目录")?);
    let exe = std::env::current_exe()?.display().to_string();
    #[cfg(target_os = "linux")]
    let (file, content) = {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        let exe = exe
            .replace('\\', r"\\\\")
            .replace('"', r#"\\""#)
            .replace('%', "%%")
            .replace('$', r"\\$")
            .replace('`', r"\\`");
        (
            config.join("autostart/UTools.desktop"),
            format!("[Desktop Entry]\nType=Application\nName=UTools\nExec=\"{exe}\"\n"),
        )
    };
    #[cfg(target_os = "macos")]
    let (file, content) = {
        let exe = exe
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        (
            home.join("Library/LaunchAgents/UTools.Desktop.plist"),
            format!(
                r#"<plist version="1.0"><dict><key>Label</key><string>UTools.Desktop</string>
         <key>ProgramArguments</key><array><string>{exe}</string></array>
         <key>RunAtLoad</key><true/></dict></plist>"#
            ),
        )
    };
    if enabled {
        fs::create_dir_all(file.parent().ok_or("无法获取自启目录")?)?;
        fs::write(file, content)?;
    } else if let Err(e) = fs::remove_file(file)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(e.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_resize_only_on_scale_changes() {
        let mut c = Config::default();
        let mut previous = c.ui_scale;
        for scale in UI_SCALES.into_iter().chain([100]) {
            c.ui_scale = scale;
            assert_eq!(c.apply_appearance(), Some(scale as f32 / previous as f32));
            assert_eq!(c.apply_appearance(), None);
            previous = scale;
        }
    }

    #[cfg(windows)]
    #[test]
    fn settings_file_dialog_has_its_own_taskbar_entry() {
        use std::ptr::{null, null_mut};
        use windows_sys::{Win32::UI::WindowsAndMessaging::*, core::w};

        unsafe {
            // 隐藏的顶层窗口模拟系统对话框的初始化，不打开文件选择器。
            let h = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            );
            assert!(!h.is_null());
            settings_file_dialog(|| {
                SendMessageW(h, WM_INITDIALOG, 0, 0);
                None
            });
            let style = GetWindowLongW(h, GWL_EXSTYLE) as u32;
            let excluded = !GetPropW(h, crate::utils::IGNORE_MOUSE).is_null();
            DestroyWindow(h);
            assert!(excluded);
            assert_eq!(
                style & (WS_EX_APPWINDOW | WS_EX_TOOLWINDOW),
                WS_EX_APPWINDOW
            );
        }
    }

    #[test]
    fn round_trip_and_reject_invalid_import() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("settings.json");
        let mut c = Config {
            mode: 2,
            ui_scale: 125,
            admin: true,
            magnifier: false,
            snap: 2,
            ocr_unload: 3,
            ocr_threads: 3,
            pin_history: 65,
            scroll_level: 2,
            scroll_limit: 0,
            scroll_preview_fps: 5,
            ..Config::default()
        };
        c.mouse.enabled = false;
        c.mouse.triggers[6].enabled = true;
        let mut action = c.mouse.global[0].clone();
        action.sign = "shift+control+KeyK".into();
        c.hotkeys.push(action);
        c.mouse.excluded.push("Code.exe|设置".into());
        c.mouse.groups.push(crate::mouse::Group {
            name: "浏览器".into(),
            apps: vec!["msedge.exe".into()],
            actions: vec![c.mouse.global[0].clone()],
        });
        c.write(&path)?;
        let copy = Config::read(&path)?;
        assert!(copy.admin && copy.mouse.zone_enabled);
        c.hotkeys[0].sign = "Ctrl+Shift+K".into();
        assert_eq!(serde_json::to_value(copy)?, serde_json::to_value(&c)?);
        c.ui_scale = 0;
        c.write(&path)?;
        assert!(Config::read(&path).is_err());
        c.ui_scale = 100;
        c.scroll_limit = 3;
        c.write(&path)?;
        assert!(Config::read(&path).is_err());
        c.scroll_limit = 1;
        c.scroll_preview_fps = 0;
        assert!(Config::validate(c.clone()).is_err());
        c.scroll_preview_fps = 30;
        c.mouse.timeout = 550;
        c.write(&path)?;
        assert!(Config::read(&path).is_err());
        c.mouse.timeout = 600;
        c.accent = 99;
        c.write(&path)?;
        assert!(Config::read(&path).is_err());
        Ok(())
    }

    #[test]
    fn disabled_hotkeys_still_reserve_their_combinations() {
        let mut c = Config::default();
        c.hotkeys = vec![c.mouse.global[0].clone(); 2];
        c.hotkeys[0].sign = "Ctrl+Shift+K".into();
        c.hotkeys[1].enabled = false;
        for (input, key) in [("ctrl+shift+k", "Ctrl+Shift+K"), ("control+KeyS", "Ctrl+S")] {
            c.hotkeys[1].sign = input.into();
            assert_eq!(
                c.validate_keys().unwrap_err().to_string(),
                format!("快捷键「{key}」已用于其他操作，请换一个组合。")
            );
        }
    }

    #[test]
    fn option_modes_and_legacy_switches() {
        for (value, mode) in [("0", 0), ("1", 1), ("2", 2), ("true", 1), ("false", 2)] {
            assert_eq!(
                read_snap(&mut serde_json::Deserializer::from_str(value)).unwrap(),
                mode
            );
        }
        assert!(read_snap(&mut serde_json::Deserializer::from_str("3")).is_err());
        for (value, mode) in [
            ("true", 2),
            ("false", 3),
            ("0", 0),
            ("1", 1),
            ("2", 2),
            ("3", 3),
        ] {
            assert_eq!(
                read_ocr_unload(&mut serde_json::Deserializer::from_str(value)).unwrap(),
                mode
            );
        }
        assert!(read_ocr_unload(&mut serde_json::Deserializer::from_str("4")).is_err());
    }

    #[test]
    fn selective_config_transfer_preserves_other_fields() -> Result<()> {
        let base = Config::default();
        let mut source = base.clone();
        source.shortcuts[0] = "Ctrl+F1".into();
        source.mouse.enabled = !base.mouse.enabled;
        source.mouse.zone_enabled = !base.mouse.zone_enabled;
        source.mouse.triggers[0].enabled = !base.mouse.triggers[0].enabled;
        source.hotkeys.push(source.mouse.global[0].clone());
        source.hotkeys[0].sign = "Ctrl+Shift+K".into();
        source.ui_scale = 125;
        source.scroll_preview_fps = 10;
        source.validate_keys()?;
        for mask in 1..16 {
            let chosen = |n: usize| mask & (1 << n) != 0;
            let mut data = source.fields()?;
            select_fields(&mut data, chosen);
            let mut visible = [false; 4];
            select_fields(&mut data, |i| {
                visible[i] = true;
                true
            });
            assert_eq!(visible, std::array::from_fn(chosen));
            if mask == 15 {
                assert_eq!(data, source.fields()?);
            }
            let merged = merge_fields(base.fields()?, data)?;
            assert_eq!(merged.shortcuts == source.shortcuts, chosen(0));
            assert_eq!(merged.mouse.enabled == source.mouse.enabled, chosen(1));
            assert_eq!(merged.hotkeys == source.hotkeys, chosen(2));
            assert_eq!(
                merged.mouse.zone_enabled == source.mouse.zone_enabled,
                chosen(3)
            );
            assert_eq!(merged.mouse.triggers == source.mouse.triggers, chosen(3));
            assert_eq!(merged.ui_scale == source.ui_scale, chosen(3));
            assert_eq!(
                merged.scroll_preview_fps == source.scroll_preview_fps,
                chosen(3)
            );
        }
        let partial = serde_json::from_str(r#"{"ocr_low_cpu":true,"mouse":{"font":18}}"#)?;
        let merged = merge_fields(source.fields()?, partial)?;
        assert_eq!(merged.ocr_threads, 2);
        assert_eq!(merged.ui_scale, 125);
        assert_eq!(merged.mouse.font, 18);
        assert_eq!(merged.mouse.enabled, source.mouse.enabled);
        Ok(())
    }

    #[test]
    fn new_shortcuts_do_not_replace_legacy_bindings() -> Result<()> {
        let mut old = Config::default();
        old.shortcuts[0] = "Shift+F3".into();
        old.hotkeys.push(old.mouse.global[0].clone());
        old.hotkeys[0].sign = "Shift+F1".into();
        let mut data = old.fields()?;
        data["shortcuts"]
            .as_array_mut()
            .unwrap()
            .truncate(keys::AUDIO);
        let updated = merge_fields(Config::default().fields()?, data)?;
        assert_eq!(
            updated.shortcuts[..keys::AUDIO],
            old.shortcuts[..keys::AUDIO]
        );
        assert_eq!(updated.hotkeys[0].sign, "Shift+F1");
        assert_eq!(updated.shortcuts[keys::HISTORY], "Ctrl+Shift+F1");
        assert_eq!(updated.shortcuts[keys::AUDIO], "Ctrl+Shift+F3");
        Ok(())
    }

    #[test]
    fn legacy_shortcuts_keep_custom_bindings() -> Result<()> {
        let defaults = Config::default();
        let mut old = serde_json::json!({
            "mode": 0, "accent": 0, "autostart": false, "guides": true, "magnifier": true,
            "ocr_low_cpu": true, "shortcuts": &SHORTCUTS[..keys::SLOW]
        });
        let mut previous: Config = serde_json::from_value(old.clone())?;
        assert!(previous.admin);
        previous.validate_keys()?;
        assert_eq!(previous.snap, 1);
        assert_eq!(previous.ui_scale, 100);
        assert_eq!(previous.shortcuts, defaults.shortcuts);
        let mut f4 = old.clone();
        f4["shortcuts"][0] = "F4".into();
        let mut custom: Config = serde_json::from_value(f4)?;
        custom.validate_keys()?;
        assert_eq!(custom.shortcuts[0], "F4");
        assert_eq!(custom.shortcuts[keys::ZONE], "Shift+F4");
        let keys = old["shortcuts"].as_array_mut().unwrap();
        keys.remove(3);
        keys[0] = "F3".into();
        let mut config: Config = serde_json::from_value(old)?;
        assert_eq!(config.ocr_unload, 2);
        assert_eq!(config.scroll_limit, 1);
        assert_eq!(config.scroll_preview_fps, 15);
        assert!(config.hotkeys.is_empty());
        assert!(config.mouse == defaults.mouse);
        assert_eq!(config.ocr_threads, 2);
        assert_eq!(config.pin_history, defaults.pin_history);
        assert_eq!(config.scroll_level, 1);
        config.validate_keys()?;
        assert_eq!(config.shortcuts[0], "F3");
        assert_eq!(config.shortcuts[3], "Ctrl+F3");
        assert_eq!(config.shortcuts[4..], SHORTCUTS[4..]);
        Ok(())
    }

    #[test]
    fn shortcuts_require_one_key_and_are_unique_across_groups() {
        for (index, invalid) in [
            (0, "control+KeyS"),
            (0, "Ctrl+Shift"),
            (0, "Ctrl+A+B"),
            (0, "Super+X"),
            (0, "MouseMiddle"),
            (keys::SLOW, "Shift"),
        ] {
            let mut c = Config::default();
            c.shortcuts[index] = invalid.into();
            assert!(c.validate_keys().is_err());
        }
        let mut c = Config::default();
        c.shortcuts[0] = "alt+shift+control+KeyK".into();
        c.validate_keys().unwrap();
        assert_eq!(c.shortcuts[0], "Ctrl+Shift+Alt+K");
    }
}
