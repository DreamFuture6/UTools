#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

macro_rules! debug_log {
    ($($arg:tt)*) => {{
        #[cfg(debug_assertions)]
        {
            eprintln!($($arg)*);
        }
    }};
}

use utils::notify;

mod annotation;
mod capture;
mod drop_zone;
#[cfg(windows)]
mod http;
mod mouse;
mod ocr;
mod pin;
mod scroll;
mod scroll_native;
mod settings;
#[cfg(windows)]
mod update;
mod utils;

#[cfg(target_os = "windows")]
mod record;
#[cfg(target_os = "windows")]
mod record_native;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

slint::include_modules!();

fn main() -> Result<()> {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--ocr-worker")
    {
        return ocr::worker();
    }

    // Windows 通知会复用缓存的 WinRT 工厂，主线程在退出时再统一释放。
    #[cfg(target_os = "windows")]
    let _runtime = utils::WinRt::new(windows::Win32::System::WinRT::RO_INIT_SINGLETHREADED)?;

    // 单实例检查，整个运行期间保持文件锁
    let Some(_instance_lock) = single_instance()? else {
        notify("UTools", "程序已在运行，请通过系统托盘访问");
        return Ok(());
    };
    let pins = pin::Manager::new()?;
    pins.install_backend()?;
    let startup = settings::load()?;
    #[cfg(windows)]
    let _instance_lock = if startup.1.admin && !is_admin() {
        drop(_instance_lock);
        if request_admin()? {
            return Ok(());
        }
        let Some(lock) = single_instance()? else {
            return Ok(());
        };
        lock
    } else {
        _instance_lock
    };

    // 注册 Windows 系统通知的应用标识
    #[cfg(target_os = "windows")]
    if let Err(_e) = init_notification() {
        debug_log!("通知注册失败：{_e}");
    }

    let tray = AppTray::new()?;
    pins.bind_callbacks(&tray);
    let capture = settings::themed(Capture::new()?);
    settings::init(&tray, &capture, pins.clone(), startup)?;

    // 等待托盘菜单关闭后再截图。
    let weak = tray.as_weak();
    tray.on_capture_request(move |quick| {
        let weak = weak.clone();
        slint::Timer::single_shot(std::time::Duration::from_millis(100), move || {
            if let Some(tray) = weak.upgrade() {
                tray.invoke_capture(quick);
            }
        });
    });
    tray.on_exit_request(|| {
        let _ = slint::quit_event_loop();
    });
    tray.show()?;
    #[cfg(windows)]
    slint::Timer::single_shot(std::time::Duration::ZERO, update::init);

    let result = slint::run_event_loop_until_quit();

    drop(tray);
    drop(capture); // 释放截图窗口及其回调，等待仍在运行的录屏任务结束

    pins.close_all()?; // 正常退出时把当前贴图依次关闭并保存

    result?;
    #[cfg(windows)]
    {
        drop(_instance_lock);
        if let Err(e) = update::restart() {
            notify("更新失败", &e.to_string());
            return Err(e);
        }
    }
    Ok(())
}

#[cfg(windows)]
fn is_admin() -> bool {
    unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
}

#[cfg(windows)]
fn request_admin() -> Result<bool> {
    use std::ptr::{null, null_mut};
    use windows_sys::{
        Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
        core::w,
    };

    let exe = utils::wide_path(&std::env::current_exe()?);
    let args = update::updated_pid()
        .map(|pid| format!("--updated {pid}"))
        .unwrap_or_default();
    let args: Vec<_> = args.encode_utf16().chain([0]).collect();
    Ok(unsafe {
        ShellExecuteW(
            null_mut(),
            w!("runas"),
            exe.as_ptr(),
            args.as_ptr(),
            null(),
            SW_SHOWNORMAL,
        )
    } as isize
        > 32)
}

#[cfg(target_os = "windows")]
fn init_notification() -> Result<()> {
    use winreg::{RegKey, RegValue, enums::*};

    // 将内嵌图标释放到程序缓存目录
    let dir = std::env::current_exe()?
        .parent()
        .ok_or("无法获取程序目录")?
        .join("cache");
    std::fs::create_dir_all(&dir)?;
    let icon = dir.join("notification-icon.png");
    std::fs::write(&icon, include_bytes!("../assets/icon.png"))?;

    // 注册通知应用身份
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(r"Software\Classes\AppUserModelId\UTools.Desktop")?;

    // 使用 REG_EXPAND_SZ 而不是 REG_SZ
    for (name, value) in [
        ("DisplayName", "UTools".to_string()),
        ("IconUri", icon.to_string_lossy().into_owned()),
    ] {
        key.set_raw_value(
            name,
            &RegValue {
                vtype: REG_EXPAND_SZ,
                bytes: value
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .flat_map(u16::to_le_bytes)
                    .collect::<Vec<u8>>()
                    .into(),
            },
        )?;
    }

    key.set_value("ShowInSettings", &1u32)?;

    Ok(())
}

// 确保同一用户只能运行一个 UTools 实例
fn single_instance() -> Result<Option<std::fs::File>> {
    use std::fs::{OpenOptions, TryLockError};
    use std::path::PathBuf;

    #[cfg(target_os = "windows")]
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("无法获取 LOCALAPPDATA")?)
        .join("UTools");

    #[cfg(target_os = "macos")]
    let dir = PathBuf::from(std::env::var_os("HOME").ok_or("无法获取 HOME")?)
        .join("Library/Application Support/UTools");

    #[cfg(target_os = "linux")]
    let dir =
        PathBuf::from(std::env::var_os("HOME").ok_or("无法获取 HOME")?).join(".local/share/UTools");

    std::fs::create_dir_all(&dir)?;

    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("instance.lock"))?;

    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}
