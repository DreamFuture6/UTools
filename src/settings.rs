use crate::utils::{focus_window, notify};
use crate::{AppTray, Capture, Result, Settings, Theme};

use global_hotkey::{GlobalHotKeyEvent, HotKeyState};
use serde::{Deserialize, Serialize};
use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use slint::{ComponentHandle, Model, ModelRc, SharedString};
use std::{
    cell::{Cell, RefCell},
    fs,
    path::{Path, PathBuf},
    rc::Rc,
};
use winit::{
    event::{ElementState, MouseButton, WindowEvent},
    keyboard::{KeyCode, ModifiersState, PhysicalKey},
};

pub fn prompt(
    parent: Option<&Settings>,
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
    let owner = parent.map(ComponentHandle::as_weak);
    let weak = d.as_weak();
    let yes = Cell::new(Some(yes));
    d.on_answer(move |ok| {
        let Some(yes) = yes.take() else { return };
        if let Some(ui) = owner.as_ref().and_then(slint::Weak::upgrade) {
            enable(&ui, true);
            focus_window(ui.window());
        }
        if let Some(d) = weak.upgrade() {
            let _ = d.hide();
        }
        if ok {
            yes();
        }
    });
    let weak = d.as_weak();
    d.window().on_close_requested(move || {
        if let Some(d) = weak.upgrade() {
            d.invoke_answer(false);
        }
        slint::CloseRequestResponse::HideWindow
    });
    if show_child(parent, &d).is_err() {
        notify(title, message);
    }
}

fn enable(_ui: &Settings, _on: bool) {
    #[cfg(windows)]
    {
        use winit::platform::windows::WindowExtWindows;
        _ui.window().with_winit_window(|w| w.set_enable(_on));
    }
}

fn show_child(parent: Option<&Settings>, d: &(impl ComponentHandle + 'static)) -> Result<()> {
    let owner = parent.map(ComponentHandle::as_weak);
    let d = d.clone_strong();
    slint::spawn_local(async move {
        let window = d.window();
        let result = window.winit_window().await.and_then(|_native| {
            #[cfg(windows)]
            crate::utils::disable_animation(&_native);
            let parent = owner.and_then(|w| w.upgrade());
            if let Some(ui) = &parent {
                let origin = ui.window().position();
                let size = ui.window().size();
                let child = window.size();
                window.set_position(slint::PhysicalPosition::new(
                    origin.x + (size.width as i32 - child.width as i32) / 2,
                    origin.y + (size.height as i32 - child.height as i32) / 2,
                ));
            }
            d.show()?;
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
mod keys;
use keys::{Bindings, Shortcuts};

// Slint 的全局属性按窗口实例化，所有窗口绑定同一份外观数据。
thread_local! {
    static APPEARANCE: ModelRc<i32> = ModelRc::from([0, 0]);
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

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    mode: u8,
    accent: u8,
    autostart: bool,
    guides: bool,
    magnifier: bool,
    #[serde(default = "default_ocr_unload")]
    ocr_unload: bool,
    #[serde(
        default = "default_ocr_threads",
        alias = "ocr_low_cpu",
        deserialize_with = "read_threads"
    )]
    ocr_threads: u8,
    #[serde(default = "default_pin_history")]
    pin_history: u8,
    #[serde(default = "default_scroll_level")]
    scroll_level: u8,
    #[serde(default)]
    mouse: crate::mouse::Config,
    #[serde(deserialize_with = "read_shortcuts")]
    shortcuts: Shortcuts,
}

// 前四项为全局快捷键，其余只在截图窗口中生效
const SHORTCUTS: [&str; 13] = [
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
];

pub const fn default_ocr_unload() -> bool {
    true
}

pub const fn default_ocr_threads() -> u8 {
    4
}

fn default_pin_history() -> u8 {
    100
}

fn default_scroll_level() -> u8 {
    1
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: 0,
            accent: 0,
            autostart: false,
            guides: true,
            magnifier: true,
            ocr_unload: default_ocr_unload(),
            ocr_threads: default_ocr_threads(),
            pin_history: default_pin_history(),
            scroll_level: default_scroll_level(),
            mouse: Default::default(),
            shortcuts: SHORTCUTS.map(str::to_owned),
        }
    }
}

pub fn default_action_enabled() -> bool {
    true
}

impl Default for crate::mouse::Config {
    fn default() -> Self {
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
        }
    }
}

// 兼容旧配置中的“降低 OCR CPU 占用”开关。
fn read_threads<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<u8, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Threads {
        Count(u8),
        LowCpu(bool),
    }
    Ok(match Threads::deserialize(d)? {
        Threads::Count(n) => n,
        Threads::LowCpu(true) => 2,
        Threads::LowCpu(false) => default_ocr_threads(),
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
    keys.try_into()
        .map_err(|_| serde::de::Error::custom("快捷键数量无效"))
}

impl Config {
    fn read(path: &Path) -> Result<Self> {
        let mut config: Self = serde_json::from_reader(fs::File::open(path)?)?;
        if config.mode > 2 || config.accent > 6 {
            return Err("无效的主题配置".into());
        }
        if config.scroll_level > 2 {
            return Err("长截图性能档位无效".into());
        }
        if !(1..=6).contains(&config.ocr_threads)
            || !(10..=200).contains(&config.pin_history)
            || config.pin_history % 5 != 0
        {
            return Err("OCR 线程数或贴图记录数量无效".into());
        }
        keys::validate(&mut config.shortcuts)?;
        config.mouse.validate()?;
        Ok(config)
    }

    fn write(&self, path: &Path) -> Result<()> {
        let mut temp = tempfile::NamedTempFile::new_in(path.parent().ok_or("无法获取配置目录")?)?;
        serde_json::to_writer_pretty(&mut temp, self)?;
        temp.persist(path)?;
        Ok(())
    }

    fn labels(&self) -> ModelRc<SharedString> {
        self.shortcuts
            .each_ref()
            .map(|key| match key.as_str() {
                "MouseMiddle" => "鼠标中键".into(),
                name => name.into(),
            })
            .into()
    }
}

struct Manager {
    #[cfg(windows)]
    tray: slint::Weak<AppTray>,
    #[cfg(windows)]
    listener: RefCell<Option<crate::mouse::native::Listener>>,
    pins: Rc<crate::pin::Manager>,
    path: PathBuf,
    config: RefCell<Config>,
    keys: RefCell<Bindings>,
    capture: slint::Weak<Capture>,
    window: RefCell<slint::Weak<Settings>>,
    mods: Cell<ModifiersState>,
}

pub fn init(tray: &AppTray, capture: &Capture, pins: Rc<crate::pin::Manager>) -> Result<()> {
    let path = std::env::current_exe()?.with_file_name("settings.json");
    let config = if path.exists() {
        Config::read(&path).unwrap_or_else(|e| {
            notify("读取配置失败，暂用默认设置", &e.to_string());
            Config::default()
        })
    } else {
        let config = Config::default();
        if let Err(e) = config.write(&path) {
            notify("保存配置失败", &e.to_string());
        }
        config
    };
    crate::ocr::set_threads(config.ocr_threads.into());
    pins.set_history_limit(config.pin_history.into())?;
    let manager = Rc::new(Manager {
        #[cfg(windows)]
        tray: tray.as_weak(),
        #[cfg(windows)]
        listener: RefCell::default(),
        pins,
        path,
        config: RefCell::new(config),
        keys: RefCell::new(Bindings::new()?),
        capture: capture.as_weak(),
        window: RefCell::default(),
        mods: Cell::default(),
    });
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
        ui.window().on_winit_window_event(move |window, event| {
            if matches!(event, WindowEvent::CursorEntered { .. }) {
                focus_window(window);
            }
            if local.precision_move(window, event) {
                return EventResult::PreventDefault;
            }
            if let Some(i) = local.action(event, &m.config.borrow().shortcuts)
                && weak.upgrade().is_some_and(|c| c.invoke_shortcut(i as i32))
            {
                return EventResult::PreventDefault;
            }
            EventResult::Propagate
        });
    })?;

    let weak = tray.as_weak();
    GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
        let _ = weak.upgrade_in_event_loop(move |tray| {
            tray.invoke_hotkey(event.id as i32, event.state == HotKeyState::Pressed);
        });
    }));
    let m = manager.clone();
    let weak = tray.as_weak();
    tray.on_hotkey(move |id, down| {
        let action = m.keys.borrow_mut().pressed(id as u32, down);
        if let Some(tray) = weak.upgrade() {
            match action {
                Some(0) => tray.invoke_capture(false),
                Some(1) => tray.invoke_reopen_last_pin(),
                Some(2) => tray.invoke_close_all_request(),
                Some(3) => tray.invoke_capture(true),
                _ => {}
            }
        }
    });
    tray.on_settings_request(move || {
        if let Err(e) = manager.open() {
            notify("打开设置失败", &e.to_string());
        }
    });
    Ok(())
}

impl Manager {
    fn apply(&self, register: bool) {
        let c = self.config.borrow();
        if register {
            #[cfg(target_os = "windows")]
            EDITOR.with(|editor| editor.take());
            self.keys
                .borrow_mut()
                .register(&c.shortcuts, self.window.borrow().upgrade().is_some());
        }
        APPEARANCE.with(|model| {
            model.set_row_data(0, c.mode.into());
            model.set_row_data(1, c.accent.into());
        });
        crate::ocr::set_auto_unload(c.ocr_unload);
        #[cfg(windows)]
        self.apply_gestures(&c.mouse);
        let labels = c.labels();
        if let Some(capture) = self.capture.upgrade() {
            capture.set_show_guides(c.guides);
            capture.set_show_magnifier(c.magnifier);
            capture.set_scroll_level(c.scroll_level.into());
            capture.set_shortcuts(labels.clone());
        }
        if let Some(ui) = self.window.borrow().upgrade() {
            gestures::refresh(&ui, &c.mouse);
            ui.set_autostart(c.autostart);
            ui.set_guides(c.guides);
            ui.set_magnifier(c.magnifier);
            ui.set_ocr_unload(c.ocr_unload);
            ui.set_ocr_threads(c.ocr_threads.into());
            ui.set_pin_history(c.pin_history.into());
            ui.set_scroll_level(c.scroll_level.into());
            ui.set_shortcuts(labels);
            ui.set_conflicts(ModelRc::from(self.keys.borrow().conflicts));
        }
    }

    fn conflicts(&self, edited: Option<usize>) -> String {
        let keys = self.keys.borrow();
        self.config
            .borrow()
            .shortcuts
            .iter()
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

    fn save(&self, next: Config, edited: Option<usize>) -> Result<()> {
        let old = self.config.borrow();
        let register = edited.is_some() || next.shortcuts != old.shortcuts;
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
        drop(old);
        self.config.replace(next);
        self.apply(register);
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

    fn transfer(&self, import: bool) -> Result<()> {
        let Some(ui) = self.window.borrow().upgrade() else {
            return Ok(());
        };
        let dialog = rfd::FileDialog::new().add_filter("UTools 配置", &["json"]);
        let path = ui
            .window()
            .with_winit_window(|w| {
                let dialog = dialog.set_parent(w);
                if import {
                    dialog.set_title("导入配置").pick_file()
                } else {
                    dialog
                        .set_title("导出配置")
                        .set_file_name("UTools.json")
                        .save_file()
                }
            })
            .flatten();
        if let Some(path) = path {
            if import {
                self.save(Config::read(&path)?, None)?;
                self.message("导入配置", "配置已导入并生效。");
            } else {
                self.config.borrow().write(&path)?;
            }
        }
        Ok(())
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
        ui.set_version(env!("CARGO_PKG_VERSION").into());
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
                5 => c.ocr_unload = value != 0,
                6 => c.ocr_threads = value as u8,
                7 => c.pin_history = value as u8,
                8 => c.scroll_level = value as u8,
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
        let m = self.clone();
        let weak = ui.as_weak();
        ui.on_reset_keys(move || {
            let m = m.clone();
            prompt(
                weak.upgrade().as_ref(),
                "恢复快捷键",
                "确定将所有快捷键恢复为默认值吗？",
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
        ui.show()?;
        Ok(())
    }

    fn cancel_edit(&self, ui: &Settings) {
        ui.set_editing(-1);
        self.apply(true);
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
        ui.set_editing(-1);
        let result = key.and_then(|key| {
            let mut c = self.config.borrow().clone();
            c.shortcuts[index] = key;
            keys::validate(&mut c.shortcuts)?;
            self.save(c, Some(index))
        });
        if let Err(e) = result {
            self.apply(true);
            self.message("无法设置快捷键", &e.to_string());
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
                ui.set_editing(i);
                ui.set_pending("请输入快捷键".into());
            }
        });
        let m = self.clone();
        ui.window().on_winit_window_event(move |_, event| {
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
            if index < 0 {
                return EventResult::Propagate;
            }
            match event {
                WindowEvent::ModifiersChanged(_) => {
                    let prefix = keys::prefix(keys::modifiers(m.mods.get()));
                    ui.set_pending(if prefix.is_empty() {
                        "请输入快捷键".into()
                    } else {
                        prefix.into()
                    });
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
                | WindowEvent::Focused(false) => {
                    m.cancel_edit(&ui);
                    return EventResult::Propagate;
                }
                _ => return EventResult::Propagate,
            };
            EventResult::PreventDefault
        });

        let m = self.clone();
        ui.window().on_close_requested(move || {
            if m.window
                .take()
                .upgrade()
                .is_some_and(|w| w.get_editing() >= 0)
            {
                m.apply(true);
            }
            slint::CloseRequestResponse::HideWindow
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
    if ui.get_editing() >= 0 && ui.window().with_winit_window(|w| w.has_focus()) == Some(true) {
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
    fn round_trip_and_reject_invalid_import() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("settings.json");
        let mut c = Config {
            mode: 2,
            magnifier: false,
            ocr_unload: false,
            ocr_threads: 3,
            pin_history: 65,
            scroll_level: 2,
            ..Config::default()
        };
        c.mouse.enabled = false;
        c.mouse.excluded.push("Code.exe|设置".into());
        c.mouse.groups.push(crate::mouse::Group {
            name: "浏览器".into(),
            apps: vec!["msedge.exe".into()],
            actions: vec![c.mouse.global[0].clone()],
        });
        c.write(&path)?;
        let copy = Config::read(&path)?;
        assert!(copy.mouse == c.mouse);
        assert_eq!(copy.shortcuts, c.shortcuts);
        assert_eq!(copy.mode, 2);
        assert!(!copy.magnifier);
        assert!(!copy.ocr_unload);
        assert_eq!((copy.ocr_threads, copy.pin_history), (3, 65));
        assert_eq!(copy.scroll_level, 2);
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
    fn legacy_shortcuts_keep_custom_bindings() -> Result<()> {
        let defaults = Config::default();
        let mut old = serde_json::to_value(&defaults)?;
        for field in [
            "ocr_unload",
            "ocr_threads",
            "pin_history",
            "scroll_level",
            "mouse",
        ] {
            old.as_object_mut().unwrap().remove(field);
        }
        old["ocr_low_cpu"] = true.into();
        old["shortcuts"].as_array_mut().unwrap().pop();
        let previous: Config = serde_json::from_value(old.clone())?;
        assert_eq!(previous.shortcuts, defaults.shortcuts);
        let keys = old["shortcuts"].as_array_mut().unwrap();
        keys.remove(3);
        keys[0] = "F3".into();
        let mut config: Config = serde_json::from_value(old)?;
        assert_eq!(config.ocr_unload, defaults.ocr_unload);
        assert!(config.mouse == defaults.mouse);
        assert_eq!(config.ocr_threads, 2);
        assert_eq!(config.pin_history, defaults.pin_history);
        assert_eq!(config.scroll_level, 1);
        keys::validate(&mut config.shortcuts)?;
        assert_eq!(config.shortcuts[0], "F3");
        assert_eq!(config.shortcuts[3], "Ctrl+F3");
        assert_eq!(config.shortcuts[4..], SHORTCUTS[4..]);
        Ok(())
    }

    #[test]
    fn shortcuts_require_one_key_and_are_unique_across_groups() {
        let mut keys = Config::default().shortcuts;
        for invalid in [
            "control+KeyS",
            "Ctrl+Shift",
            "Ctrl+A+B",
            "Super+X",
            "MouseMiddle",
        ] {
            keys[0] = invalid.into();
            assert!(keys::validate(&mut keys).is_err());
        }
        keys[0] = "alt+shift+control+KeyK".into();
        keys::validate(&mut keys).unwrap();
        assert_eq!(keys[0], "Ctrl+Shift+Alt+K");
    }
}
