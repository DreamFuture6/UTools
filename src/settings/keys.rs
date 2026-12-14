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
pub type Shortcuts = [String; SHORTCUTS.len()];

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
pub fn validate(keys: &mut Shortcuts) -> Result<()> {
    for i in 0..keys.len() {
        if matches!(i, PIN | FORMAT) && keys[i] == SHORTCUTS[i] {
            continue;
        }
        let key = keys[i]
            .parse::<HotKey>()
            .map_err(|_| format!("无效的快捷键「{}」", keys[i]))?;
        if key.mods.contains(Modifiers::SUPER) {
            return Err("组合键仅支持 Ctrl、Shift 和 Alt".into());
        }
        keys[i] = label(key);
        if keys[..i].contains(&keys[i]) {
            return Err(format!("快捷键「{}」已用于其他操作，请换一个组合。", keys[i]).into());
        }
    }
    Ok(())
}

pub fn input(code: PhysicalKey, state: ModifiersState) -> Result<Option<String>> {
    let PhysicalKey::Code(code) = code else {
        return Err("无法识别这个按键".into());
    };
    if matches!(
        code,
        KeyCode::ControlLeft
            | KeyCode::ControlRight
            | KeyCode::ShiftLeft
            | KeyCode::ShiftRight
            | KeyCode::AltLeft
            | KeyCode::AltRight
            | KeyCode::SuperLeft
            | KeyCode::SuperRight
    ) {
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
    registered: [Option<HotKey>; GLOBAL],
    held: [bool; GLOBAL],
    pub conflicts: [bool; SHORTCUTS.len()],
}

impl Bindings {
    pub fn new() -> Result<Self> {
        Ok(Self {
            manager: GlobalHotKeyManager::new()?,
            registered: [None; GLOBAL],
            held: [false; GLOBAL],
            conflicts: [false; SHORTCUTS.len()],
        })
    }

    pub fn suspend(&mut self) {
        for slot in &mut self.registered {
            if let Some(key) = slot.take() {
                let _ = self.manager.unregister(key);
            }
        }
        self.held.fill(false);
    }

    pub fn register(&mut self, keys: &Shortcuts, check_local: bool) {
        self.suspend();
        self.conflicts.fill(false);
        let count = if check_local { keys.len() } else { GLOBAL };
        for (i, name) in keys[..count].iter().enumerate() {
            let Ok(key) = name.parse::<HotKey>() else {
                continue;
            };
            // 局部快捷键只探测占用情况，不能拦截其他应用的按键。
            match self.manager.register(key) {
                Ok(()) if i < GLOBAL => self.registered[i] = Some(key),
                Ok(()) => {
                    let _ = self.manager.unregister(key);
                }
                Err(_) => self.conflicts[i] = true,
            }
        }
    }

    pub fn pressed(&mut self, id: u32, down: bool) -> Option<usize> {
        let i = self
            .registered
            .iter()
            .position(|k| k.is_some_and(|k| k.id() == id))?;
        let held = std::mem::replace(&mut self.held[i], down);
        (down && !held).then_some(i)
    }
}

#[derive(Default)]
pub struct CaptureKeys {
    mods: ModifiersState,
    shift_only: bool,
}

impl CaptureKeys {
    pub fn action(&mut self, event: &WindowEvent, keys: &Shortcuts) -> Option<usize> {
        match event {
            WindowEvent::Focused(false) => *self = Self::default(),
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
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
                    return (GLOBAL..keys.len()).find(|&i| keys[i] == name);
                }
            }
            _ => {}
        }
        None
    }
}
