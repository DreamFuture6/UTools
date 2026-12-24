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
fn only_import_has_its_own_taskbar_entry() {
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
        file_dialog(true, || {
            SendMessageW(h, WM_INITDIALOG, 0, 0);
            None
        });
        let style = GetWindowLongW(h, GWL_EXSTYLE) as u32;
        let excluded = !GetPropW(h, crate::utils::IGNORE_MOUSE).is_null();
        file_dialog(false, || {
            SendMessageW(h, WM_INITDIALOG, 0, 0);
            None
        });
        let save = GetWindowLongW(h, GWL_EXSTYLE) as u32;
        DestroyWindow(h);
        assert_eq!(
            save & (WS_EX_APPWINDOW | WS_EX_TOOLWINDOW),
            WS_EX_TOOLWINDOW
        );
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
    assert!(!base.fields()?.contains_key("kvm"));
    let kvm = serde_json::from_str(r#"{"kvm":{"peer":"192.168.1.2","role":1}}"#)?;
    assert!(merge_fields(base.fields()?, kvm).is_err());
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
