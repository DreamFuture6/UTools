use crate::{Result, Settings, http::get, settings::prompt, utils::notify};
use slint::ComponentHandle;
use std::{
    cell::{Cell, RefCell},
    fs,
    io::Write,
    path::Path,
    process::Command,
};
use tempfile::NamedTempFile;

const REPO: &str = "/DreamFuture6/UTools";
thread_local! {
    static BUSY: Cell<bool> = const { Cell::new(false) };
    static PROGRESS: Cell<i32> = const { Cell::new(-1) };
    static AVAILABLE: RefCell<String> = const { RefCell::new(String::new()) };
    static SETTINGS: RefCell<slint::Weak<Settings>> = Default::default();
    static PENDING: Cell<Option<NamedTempFile>> = const { Cell::new(None) };
}

fn version(tag: &str) -> Option<[u32; 3]> {
    let mut parts = tag.trim_start_matches('v').split('.');
    let v = [
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ];
    parts.next().is_none().then_some(v)
}

// 发布订阅包含预发布版本，不占用 GitHub API 的匿名请求额度。
fn latest(feed: &str) -> Result<String> {
    feed.split("<entry>")
        .skip(1)
        .filter_map(|entry| {
            let id = entry.split_once("<id>")?.1.split_once("</id>")?.0;
            let tag = id.rsplit_once('/')?.1;
            Some((version(tag)?, tag))
        })
        .max_by_key(|r| r.0)
        .map(|(_, tag)| tag.to_owned())
        .ok_or_else(|| "没有可用的发布版本".into())
}

fn release() -> Result<String> {
    let mut data = Vec::new();
    get(
        "github.com",
        &format!("{REPO}/releases.atom"),
        2 << 20,
        |chunk, _, _| {
            data.extend_from_slice(chunk);
            Ok(())
        },
    )?;
    latest(std::str::from_utf8(&data)?)
}

fn progress(percent: i32) {
    PROGRESS.set(percent);
    if let Some(ui) = SETTINGS.with_borrow(slint::Weak::upgrade) {
        ui.set_update_progress(percent);
    }
}

fn download(tag: &str) -> Result<NamedTempFile> {
    use std::io::{Read, Seek};
    let exe = std::env::current_exe()?;
    let mut file = NamedTempFile::new_in(exe.parent().unwrap())?;
    let path = format!("{REPO}/releases/download/{tag}/UTools.exe");
    let mut last = 0;
    get("github.com", &path, 128 << 20, |data, received, total| {
        file.write_all(data)?;
        if let Some(total) = total.filter(|&n| n > 0) {
            let percent = (received * 100 / total).min(99) as i32;
            if percent > last {
                last = percent;
                let _ = slint::invoke_from_event_loop(move || progress(percent));
            }
        }
        Ok(())
    })?;
    file.as_file().sync_all()?;
    file.rewind()?;
    let mut magic = [0; 2];
    file.read_exact(&mut magic)?;
    if &magic != b"MZ" {
        return Err("下载的程序格式无效".into());
    }
    Ok(file)
}

fn background<T: Send + 'static>(
    manual: bool,
    job: impl FnOnce() -> Result<T> + Send + 'static,
    done: impl FnOnce(T) + Send + 'static,
) {
    if BUSY.with(|b| b.replace(true)) {
        if manual {
            notify("UTools", "正在检查或下载更新");
        }
        return;
    }
    if let Err(e) = std::thread::Builder::new().spawn(move || {
        let result = job().map_err(|e| e.to_string());
        let _ = slint::invoke_from_event_loop(move || {
            BUSY.set(false);
            match result {
                Ok(data) => done(data),
                Err(e) if manual => {
                    progress(-1);
                    let ui = SETTINGS.with_borrow(slint::Weak::upgrade);
                    prompt(ui.as_ref(), "更新失败", &e, "", true, || {});
                }
                _ => {}
            }
        });
    }) {
        BUSY.set(false);
        if manual {
            progress(-1);
            notify("更新失败", &e.to_string());
        }
    }
}

pub fn bind(ui: &Settings) {
    SETTINGS.with_borrow_mut(|slot| *slot = ui.as_weak());
    ui.set_can_update(true);
    ui.set_update_progress(PROGRESS.get());
    ui.set_update_version(AVAILABLE.with_borrow(|tag| tag.as_str().into()));
    ui.on_check_update(|| {
        let tag = AVAILABLE.with_borrow(Clone::clone);
        if tag.is_empty() {
            check(true);
            return;
        }
        let ui = SETTINGS.with_borrow(slint::Weak::upgrade);
        prompt(
            ui.as_ref(),
            "确认更新",
            &format!("更新至 UTools {tag}？下载完成后程序将自动重启，请先保存当前工作。"),
            "确认更新",
            false,
            move || {
                progress(0);
                background(
                    true,
                    move || download(&tag),
                    |file| {
                        progress(100);
                        PENDING.set(Some(file));
                        let _ = slint::quit_event_loop();
                    },
                );
            },
        );
    });
}

fn check(manual: bool) {
    background(manual, release, move |tag| report(manual, tag));
}

fn report(manual: bool, tag: String) {
    let ui = SETTINGS.with_borrow(slint::Weak::upgrade);
    if version(&tag) > version(env!("CARGO_PKG_VERSION")) {
        if let Some(ui) = &ui {
            ui.set_update_version(tag.as_str().into());
        }
        let message = format!("UTools {tag} 已发布，可在「配置 → 关于」中点击「立即更新」。");
        AVAILABLE.with_borrow_mut(|v| *v = tag);
        if manual {
            prompt(ui.as_ref(), "发现新版本", &message, "", false, || {});
        } else {
            notify("发现新版本", &message);
        }
    } else if manual {
        prompt(
            ui.as_ref(),
            "检查更新",
            "当前已是最新版本。",
            "",
            false,
            || {},
        );
    }
}

fn updated_pid() -> Option<u32> {
    let mut args = std::env::args_os().skip(1);
    (args.next()? == "--updated").then_some(())?;
    args.next()?.to_str()?.parse().ok()
}

pub fn init() {
    if let Some(pid) = updated_pid() {
        if let Ok(exe) = std::env::current_exe() {
            slint::Timer::single_shot(std::time::Duration::from_secs(2), move || {
                let _ = fs::remove_file(exe.with_extension(format!("exe.{pid}.old")));
            });
        }
        notify(
            "更新完成",
            concat!("已更新至 UTools v", env!("CARGO_PKG_VERSION")),
        );
    } else {
        check(false);
    }
}

// Windows 允许运行中的 EXE 改名。启动失败时把原文件移回去。
fn install(exe: &Path, file: NamedTempFile) -> Result<()> {
    let pid = std::process::id();
    let old = exe.with_extension(format!("exe.{pid}.old"));
    if old.exists() {
        return Err("旧版备份已存在，请稍后重试".into());
    }
    fs::rename(exe, &old)?;
    let result = file
        .persist(exe)
        .map(drop)
        .map_err(|e| e.error)
        .and_then(|_| {
            Command::new(exe)
                .arg("--updated")
                .arg(pid.to_string())
                .spawn()
        });
    if let Err(e) = result {
        fs::rename(old, exe)?;
        return Err(e.into());
    }
    Ok(())
}

pub fn restart() -> Result<()> {
    if let Some(file) = PENDING.with(Cell::take) {
        install(&std::env::current_exe()?, file)?;
    }
    Ok(())
}

#[test]
fn release_selection() {
    let feed = "<entry><id>repo/v4.1.2</id></entry><entry><id>repo/v4.1.10</id></entry><entry><id>repo/bad</id></entry>";
    assert_eq!(latest(feed).unwrap(), "v4.1.10");
    assert!(version("v0.1.1") < version("0.1.2"));
    assert!(latest("<feed/>").is_err());
}
