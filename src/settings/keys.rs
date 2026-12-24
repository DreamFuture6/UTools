use super::SHORTCUTS;
use crate::Result;
use global_hotkey::{
    GlobalHotKeyManager,
    hotkey::{Code, HotKey, Modifiers},
};
use slint::winit_030::winit::{
    event::{ElementState, MouseButton, WindowEvent},
    keyboard::{KeyCode, ModifiersState, PhysicalKey},
};

const GLOBAL: usize = 4;
pub const PIN: usize = 6;
const FORMAT: usize = 9;
pub const SLOW: usize = 12;
pub const ZONE: usize = 13;
pub const AUDIO: usize = 14;
pub const HISTORY: usize = 15;
pub type Shortcuts = [String; SHORTCUTS.len()];

pub fn modifier_name(key: PhysicalKey) -> Option<&'static str> {
    match key {
        PhysicalKey::Code(KeyCode::AltLeft | KeyCode::AltRight) => Some("Alt"),
        PhysicalKey::Code(KeyCode::ControlLeft | KeyCode::ControlRight) => Some("Ctrl"),
        PhysicalKey::Code(KeyCode::ShiftLeft | KeyCode::ShiftRight) => Some("Shift"),
        _ => None,
    }
}

pub fn modifiers(state: ModifiersState) -> Modifiers {
    let mut mods = Modifiers::empty();
    mods.set(Modifiers::CONTROL, state.control_key());
    mods.set(Modifiers::SHIFT, state.shift_key());
    mods.set(Modifiers::ALT, state.alt_key());
    mods
}

pub fn prefix(mods: Modifiers) -> String {
    let mut text = String::new();
    if mods.contains(Modifiers::CONTROL) {
        text.push_str("Ctrl+");
    }
    if mods.contains(Modifiers::SHIFT) {
        text.push_str("Shift+");
    }
    if mods.contains(Modifiers::ALT) {
        text.push_str("Alt+");
    }
    text
}

fn label(key: HotKey) -> String {
    let mut text = prefix(key.mods);
    let code = key.key.to_string();
    text.push_str(match key.key {
        Code::Escape => "Esc",
        _ => code
            .strip_prefix("Key")
            .or_else(|| code.strip_prefix("Digit"))
            .unwrap_or(&code),
    });
    text
}

// 统一导入和手动输入的写法，避免 Ctrl+S 和 control+KeyS 被当成两个键。
fn normalize(name: &str) -> Result<String> {
    let key = name
        .parse::<HotKey>()
        .map_err(|_| format!("无效的快捷键「{name}」"))?;
    if key.mods.contains(Modifiers::SUPER) {
        return Err("组合键仅支持 Ctrl、Shift 和 Alt".into());
    }
    Ok(label(key))
}

impl super::Config {
    pub(super) fn validate_keys(&mut self) -> Result<()> {
        let mut missing = Vec::new();
        let mut used =
            std::collections::HashSet::with_capacity(SHORTCUTS.len() + self.hotkeys.len());
        let duplicate = |key: &str| format!("快捷键「{key}」已用于其他操作，请换一个组合。");
        for (i, key) in self.shortcuts.iter_mut().enumerate() {
            if i >= ZONE && key.is_empty() {
                missing.push((i, key));
                continue;
            }
            let special = matches!(i, PIN | FORMAT) && *key == SHORTCUTS[i]
                || i == SLOW
                    && matches!(key.as_str(), "Ctrl" | "Shift" | "Alt")
                    && !used.contains(key.as_str());
            if !special {
                *key = normalize(key)?;
            }
            if !used.insert(key.as_str()) && !special {
                return Err(duplicate(key).into());
            }
        }
        for a in &mut self.hotkeys {
            if a.name.trim().is_empty() {
                return Err("请填写热键名称".into());
            }
            if a.sign.is_empty() {
                return Err("请先录入热键".into());
            }
            a.sign = normalize(&a.sign)?;
            if !used.insert(a.sign.as_str()) {
                return Err(duplicate(&a.sign).into());
            }
            crate::mouse::validate_commands(&mut a.commands)?;
            if a.commands.iter().any(|row| {
                row[0] == "SendKeys" && normalize(&row[1]).is_ok_and(|key| key == a.sign)
            }) {
                return Err("热键不能发送自身的组合键".into());
            }
        }
        // 老配置中已有的软件快捷键和自定义热键优先。
        for (i, key) in missing {
            let alternatives = match i {
                ZONE => ["Shift+F4", "Ctrl+Shift+F4", "Shift+Alt+F4"],
                AUDIO => ["Ctrl+Shift+F3", "Shift+Alt+F3", "Ctrl+Shift+Alt+F3"],
                _ => ["Ctrl+Shift+F1", "Shift+Alt+F1", "Ctrl+Shift+Alt+F1"],
            };
            *key = std::iter::once(SHORTCUTS[i])
                .chain(alternatives)
                .find(|k| !used.contains(k))
                .ok_or_else(|| format!("快捷键 {} 及其组合已被占用", SHORTCUTS[i]))?
                .into();
        }
        Ok(())
    }
}

pub fn input(code: PhysicalKey, state: ModifiersState) -> Result<Option<String>> {
    let PhysicalKey::Code(code) = code else {
        return Err("无法识别这个按键".into());
    };
    if modifier_name(PhysicalKey::Code(code)).is_some()
        || matches!(code, KeyCode::SuperLeft | KeyCode::SuperRight)
    {
        return Ok(None);
    }
    if state.super_key() {
        return Err("组合键仅支持 Ctrl、Shift 和 Alt".into());
    }
    let key = format!("{code:?}")
        .parse::<HotKey>()
        .map_err(|_| "不支持这个按键，请换一个键。")?;
    Ok(Some(label(HotKey::new(Some(modifiers(state)), key.key))))
}

pub struct Bindings {
    manager: GlobalHotKeyManager,
    registered: Vec<(HotKey, usize, bool)>,
    pub conflicts: Vec<bool>,
}

#[cfg(windows)]
pub(super) fn kvm_exit() -> HotKey {
    HotKey::new(
        Some(Modifiers::CONTROL | Modifiers::SHIFT | Modifiers::ALT),
        Code::KeyQ,
    )
}

impl Bindings {
    #[cfg(windows)]
    pub(super) fn kvm_shortcut(&self, enabled: bool) -> Result<()> {
        if enabled {
            self.manager
                .register(kvm_exit())
                .map_err(|_| "退出快捷键 Shift+Ctrl+Alt+Q 已被占用")?;
        } else {
            self.manager.unregister(kvm_exit())?;
        }
        Ok(())
    }

    pub fn new() -> Result<Self> {
        Ok(Self {
            manager: GlobalHotKeyManager::new()?,
            registered: vec![],
            conflicts: vec![],
        })
    }

    pub fn suspend(&mut self) {
        for (key, _, _) in self.registered.drain(..) {
            let _ = self.manager.unregister(key);
        }
    }

    pub(super) fn register(&mut self, c: &super::Config, check_local: bool) {
        self.suspend();
        self.conflicts
            .resize(SHORTCUTS.len() + c.hotkeys.len(), false);
        self.conflicts.fill(false);
        let names = c.shortcuts.iter().map(Some).chain(
            c.hotkeys
                .iter()
                .map(|a| (cfg!(windows) && a.enabled).then_some(&a.sign)),
        );
        for (i, name) in names.enumerate() {
            if i == ZONE && !c.mouse.zone_enabled || i == AUDIO && !cfg!(windows) {
                continue;
            }
            let local = (GLOBAL..ZONE).contains(&i);
            if local && !check_local {
                continue;
            }
            let Some(name) = name else { continue };
            let Ok(key) = name.parse::<HotKey>() else {
                continue;
            };
            // 局部快捷键只探测占用情况，不能拦截其他应用的按键。
            match self.manager.register(key) {
                Ok(()) if !local => self.registered.push((key, i, false)),
                Ok(()) => {
                    let _ = self.manager.unregister(key);
                }
                Err(_) => self.conflicts[i] = true,
            }
        }
    }

    pub fn pressed(&mut self, id: u32, down: bool) -> Option<usize> {
        let (_, i, held) = self
            .registered
            .iter_mut()
            .find(|(key, _, _)| key.id() == id)?;
        let held = std::mem::replace(held, down);
        (down && !held).then_some(*i)
    }

    #[cfg(windows)]
    pub fn index(&self, id: u32) -> Option<usize> {
        self.registered
            .iter()
            .find(|(key, _, _)| key.id() == id)
            .map(|(_, i, _)| *i)
    }
}

#[derive(Default)]
pub struct CaptureKeys {
    mods: ModifiersState,
    shift_only: bool,
    slow: Option<PhysicalKey>,
    cursor: Option<(i32, i32)>,
    remainder: (i32, i32),
}

fn fifth(delta: i32, remainder: &mut i32) -> i32 {
    let total = delta + *remainder;
    *remainder = total % 5;
    total / 5
}

impl CaptureKeys {
    // 只在截图窗口内调整指针，保留不足一像素的位移，不改系统鼠标速度。
    pub fn precision_move(&mut self, window: &slint::Window, event: &WindowEvent) -> bool {
        use slint::winit_030::{WinitWindowAccessor, winit::dpi::PhysicalPosition};
        let WindowEvent::CursorMoved { position, .. } = event else {
            return false;
        };
        let pos = (position.x as i32, position.y as i32);
        let prev = self.cursor.replace(pos);
        if self.slow.is_none() {
            return false;
        }
        let Some((x, y)) = prev else { return false };
        if pos == (x, y) {
            return false;
        }
        let next = (
            x + fifth(pos.0 - x, &mut self.remainder.0),
            y + fifth(pos.1 - y, &mut self.remainder.1),
        );
        if window.with_winit_window(|w| {
            w.set_cursor_position(PhysicalPosition::new(next.0, next.1))
                .is_ok()
        }) != Some(true)
        {
            return false;
        }
        self.cursor = Some(next);
        true
    }

    pub fn action(&mut self, event: &WindowEvent, keys: &Shortcuts) -> Option<usize> {
        match event {
            WindowEvent::Focused(false) => *self = Self::default(),
            WindowEvent::CursorLeft { .. } => self.cursor = None,
            WindowEvent::ModifiersChanged(m) => {
                self.mods = m.state();
                if let Some(key) = self.slow
                    && modifier_name(key).is_none()
                    && input(key, self.mods).ok().flatten().as_ref() != Some(&keys[SLOW])
                {
                    self.slow = None;
                }
            }
            WindowEvent::MouseInput {
                button: MouseButton::Middle,
                state: ElementState::Pressed,
                ..
            } if keys[PIN] == SHORTCUTS[PIN] => return Some(PIN),
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } if !event.repeat => {
                let key = event.physical_key;
                if self.slow == Some(key) && !event.state.is_pressed() {
                    self.slow = None;
                    return None;
                }
                if event.state.is_pressed() && modifier_name(key) == Some(keys[SLOW].as_str()) {
                    self.slow = Some(key);
                    self.remainder = (0, 0);
                    return None;
                }
                // 保留原来的单独 Shift，组合键使用 Shift 时不切换颜色格式。
                if matches!(
                    event.physical_key,
                    PhysicalKey::Code(KeyCode::ShiftLeft | KeyCode::ShiftRight)
                ) {
                    if event.state.is_pressed() {
                        self.shift_only = !self.mods.control_key() && !self.mods.alt_key();
                    } else if std::mem::take(&mut self.shift_only)
                        && keys[FORMAT] == SHORTCUTS[FORMAT]
                    {
                        return Some(FORMAT);
                    }
                } else if event.state.is_pressed() {
                    self.shift_only = false;
                    let name = input(event.physical_key, self.mods).ok()??;
                    if keys[SLOW] == name {
                        self.slow = Some(key);
                        self.remainder = (0, 0);
                    } else {
                        return (GLOBAL..SLOW).find(|&i| keys[i] == name);
                    }
                }
            }
            _ => {}
        }
        None
    }
}

#[cfg(test)]
#[path = "tests/keys.rs"]
mod tests;
