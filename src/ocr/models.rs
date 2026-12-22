use super::{MODEL, OcrWindow, RgbaImage};
use crate::{Result, Settings, utils::notify};
use slint::ComponentHandle;
use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
};

const FILES: [(&str, u64); 4] = [
    ("dict.txt", 74947),
    ("cls.onnx", 1019454),
    ("small/det.onnx", 9880512),
    ("small/rec.onnx", 21159378),
];

pub(super) fn directory() -> Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name("assets/ocr"))
}

fn complete(path: &Path, size: u64) -> bool {
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.len() == size)
}

pub(super) fn installed(dir: &Path) -> bool {
    FILES
        .iter()
        .all(|&(name, size)| complete(&dir.join(name), size))
}

#[cfg(windows)]
fn download(dir: &Path, mut progress: impl FnMut(i32)) -> Result<()> {
    use std::io::Write;
    fs::create_dir_all(dir.join("small"))?;
    let total: u64 = FILES.iter().map(|f| f.1).sum();
    let mut done = 0;
    let mut last = 0;
    for (name, size) in FILES {
        let path = dir.join(name);
        if complete(&path, size) {
            done += size;
            continue;
        }
        let url = format!(
            "/DreamFuture6/UTools/dfcf9c85598d568d4257f840cfd84f5df5011b4e/assets/ocr/{name}"
        );
        let mut file = tempfile::Builder::new().suffix(".part").tempfile_in(dir)?;
        let received = crate::http::get("raw.githubusercontent.com", &url, size, |data, _, _| {
            file.write_all(data)?;
            done += data.len() as u64;
            let percent = (done * 100 / total).min(99) as i32;
            if percent > last {
                progress(percent);
                last = percent;
            }
            Ok(())
        })?;
        if received != size {
            return Err(format!("{name} 文件大小不符，请重新下载").into());
        }
        file.persist(path)?;
    }
    Ok(())
}

#[cfg(not(windows))]
fn download(dir: &Path, _: impl FnMut(i32)) -> Result<()> {
    Err(format!("请手动将模型放入 {}", dir.display()).into())
}

// 只有一个下载任务。关闭识别窗口时释放待识别图片，下载仍可继续。
#[derive(Default)]
struct Transfer {
    settings: slint::Weak<Settings>,
    percent: Option<i32>,
    waiting: Option<(slint::Weak<OcrWindow>, RgbaImage)>,
}

thread_local! {
    static TRANSFER: RefCell<Transfer> = RefCell::default();
}

fn refresh() {
    TRANSFER.with_borrow(|t| {
        if let Some(ui) = t.settings.upgrade() {
            ui.set_model_progress(t.percent.unwrap_or_else(|| if ready() { 100 } else { -1 }));
        }
        if let Some(p) = t.percent
            && let Some((weak, _)) = &t.waiting
            && let Some(ui) = weak.upgrade()
        {
            ui.set_status(format!("下载 {p}%").into());
        }
    });
}

pub(super) fn ready() -> bool {
    directory().is_ok_and(|dir| installed(&dir))
}

fn finish(result: std::result::Result<(), String>) {
    let waiting = TRANSFER.with_borrow_mut(|t| {
        t.percent = None;
        t.waiting.take()
    });
    refresh();
    if let Err(e) = &result {
        notify("下载 OCR 模型失败", e);
    }
    if let Some((weak, image)) = waiting
        && let Some(ui) = weak.upgrade()
    {
        if result.is_ok() {
            super::run(&ui, image);
        } else {
            ui.set_status("下载失败".into());
        }
    }
}

fn start() {
    let started = TRANSFER.with_borrow_mut(|t| {
        if t.percent.is_some() {
            return false;
        }
        t.percent = Some(0);
        true
    });
    refresh();
    if !started {
        return;
    }
    if let Err(e) = std::thread::Builder::new().spawn(|| {
        let result = directory()
            .and_then(|dir| {
                download(&dir, |p| {
                    let _ = slint::invoke_from_event_loop(move || {
                        TRANSFER.with_borrow_mut(|t| t.percent = Some(p));
                        refresh();
                    });
                })
            })
            .map_err(|e| e.to_string());
        let _ = slint::invoke_from_event_loop(move || finish(result));
    }) {
        finish(Err(e.to_string()));
    }
}

fn ask(parent: Option<&Settings>, action: impl FnOnce() + 'static) {
    crate::settings::prompt(
        parent,
        "OCR 识别模型",
        "下载约 30.65 MB 的模型后即可离线识别文字。现在下载吗？",
        "下载模型",
        false,
        action,
    );
}

pub(super) fn confirm(action: impl FnOnce() + 'static) {
    if ready() || TRANSFER.with_borrow(|t| t.percent.is_some()) {
        action();
    } else {
        ask(None, action);
    }
}

pub(super) fn submit(ui: &OcrWindow, image: RgbaImage) {
    if ready() {
        super::run(ui, image);
    } else {
        TRANSFER.with_borrow_mut(|t| t.waiting = Some((ui.as_weak(), image)));
        start();
    }
}

pub(super) fn cancel_wait() {
    TRANSFER.with_borrow_mut(|t| t.waiting = None);
}

fn remove(dir: &Path) -> Result<()> {
    MODEL.with_borrow_mut(|m| m.take());
    for (name, _) in FILES {
        let path = dir.join(name);
        if path.exists() {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

pub fn bind(ui: &Settings) {
    TRANSFER.with_borrow_mut(|t| t.settings = ui.as_weak());
    ui.on_refresh_model(refresh);
    let weak = ui.as_weak();
    ui.on_manage_model(move || {
        let ui = weak.upgrade();
        if !ready() {
            ask(ui.as_ref(), start);
        } else {
            crate::settings::prompt(
                ui.as_ref(),
                "OCR 识别模型",
                "删除本地 OCR 模型？下次使用文字识别时需要重新下载。",
                "删除模型",
                true,
                || {
                    if let Err(e) = directory().and_then(|dir| remove(&dir)) {
                        notify("删除 OCR 模型失败", &e.to_string());
                    }
                    refresh();
                },
            );
        }
    });
}

#[cfg(all(test, windows))]
#[test]
#[ignore = "从 GitHub 下载完整 OCR 模型"]
fn download_and_recognize() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    fs::write(dir.join("dict.txt"), "partial")?;
    download(dir, |p| {
        if p % 20 == 0 {
            println!("{p}%")
        }
    })?;
    assert!(installed(dir));
    for (name, _) in FILES {
        assert!(
            fs::read(dir.join(name))? == fs::read(Path::new("assets/ocr").join(name))?,
            "{name}"
        );
    }
    let image = xcap::image::open("assets/ocr-result.png")?.into_rgba8();
    let lines = super::recognize(image, &super::load(dir, 2)?)?;
    assert!(lines.iter().any(|(text, ..)| text.contains("UTools")));
    remove(dir)?;
    assert!(!installed(dir));
    Ok(())
}
