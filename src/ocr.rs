use crate::{Capture, OcrLine, OcrWindow, Result, settings, utils::notify};
use qppocr_core::pipeline::{Dictionary, Engine, PipelineConfig, image::Image};
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{
    cell::RefCell,
    io::{self, Read, Write},
    process::{Command, Stdio},
    rc::Rc,
    sync::Mutex,
};
use xcap::image::RgbaImage;

pub mod models;

struct ModelCache {
    unload: bool,
    threads: usize,
    engine: Option<Engine>,
}

static MODEL: Mutex<ModelCache> = Mutex::new(ModelCache {
    unload: settings::default_ocr_unload(),
    threads: settings::default_ocr_threads() as usize,
    engine: None,
});

// qppocr 的全局线程池只初始化一次，启动时读取此项。
pub fn set_threads(threads: usize) {
    MODEL.lock().unwrap().threads = threads;
}

pub fn set_auto_unload(unload: bool) {
    let mut model = MODEL.lock().unwrap();
    model.unload = unload;
    if unload {
        model.engine = None;
    }
}

fn load(dir: &std::path::Path, threads: usize) -> Result<Engine> {
    let dict = std::fs::read_to_string(dir.join("dict.txt"))
        .map_err(|e| format!("无法读取 {} 中的 dict.txt：{e}", dir.display()))?;
    Ok(Engine::open(
        &dir.join("small/det.onnx"),
        &dir.join("small/rec.onnx"),
        Some(&dir.join("cls.onnx")),
        Dictionary::Text(dict),
        PipelineConfig {
            cls_height: 80,
            cls_width: 160,
            // 直接使用核心库时需指定分片数，单张截图共用一个线程池。
            rec_shards: 0,
            threads,
            ..Default::default()
        },
    )?)
}

fn recognize(image: RgbaImage, dir: &std::path::Path) -> Result<Vec<OcrLine>> {
    use xcap::image::DynamicImage;

    // 加载和推理期间不持锁，避免阻塞配置界面。
    let (cached, threads) = {
        let mut model = MODEL.lock().unwrap();
        (model.engine.take(), model.threads)
    };
    let engine = cached.map_or_else(|| load(dir, threads), Ok)?;
    let (w, h) = (image.width() as i32, image.height() as i32);
    let result = engine.run(&Image {
        w,
        h,
        c: 3,
        orig_w: w,
        orig_h: h,
        data: DynamicImage::ImageRgba8(image).into_rgb8().into_raw(),
    })?;
    let mut model = MODEL.lock().unwrap();
    if !model.unload && models::installed(dir) {
        model.engine = Some(engine);
    }
    drop(model);
    Ok(result
        .lines
        .into_iter()
        .filter_map(|line| text_line(line.text, line.pts, w as f32, h as f32))
        .collect())
}

// 模型返回的是选区内的原始像素坐标，按四角取包围框后映射到选区。
fn text_line(text: String, points: [[f32; 2]; 4], width: f32, height: f32) -> Option<OcrLine> {
    if text.trim().is_empty() {
        return None;
    }
    let bounds = |axis: usize, size: f32| {
        let (mut lo, mut hi) = (size, 0.0_f32);
        for p in points {
            lo = lo.min(p[axis]);
            hi = hi.max(p[axis]);
        }
        let start = lo.max(0.);
        (start / size, (hi.min(size) - start) / size)
    };
    let (x, width) = bounds(0, width);
    let (y, height) = bounds(1, height);
    (width > 0. && height > 0.).then(|| OcrLine {
        x,
        y,
        width,
        height,
        text: text.into(),
    })
}

pub fn open(
    window: &Rc<RefCell<Option<OcrWindow>>>,
    capture: &Capture,
    [left, top]: [u32; 2],
    image: RgbaImage,
    clipboard: Rc<RefCell<arboard::Clipboard>>,
) -> Result<()> {
    let ui = crate::settings::themed(OcrWindow::new()?);
    let capture = capture.window();
    let scale = capture.scale_factor();
    let mut origin = capture.position();
    let screen = capture.size();
    let (w, h) = image.dimensions();
    // 窗口紧贴选区，窄选区向左扩展，屏幕下方空间不足时工具栏置顶。
    let width = w.max((ui.get_toolbar_width() * scale).ceil() as u32);
    let space = (ui.get_toolbar_space() * scale).ceil() as u32;
    let x = (left + w).saturating_sub(width);
    let y = if top + h + space <= screen.height {
        top
    } else {
        top.saturating_sub(space)
    };
    let size = slint::PhysicalSize::new(width, (h + space).min(screen.height - y));
    origin.x += x as i32;
    origin.y += y as i32;
    ui.set_region_x((left - x) as f32 / scale);
    ui.set_region_y((top - y) as f32 / scale);
    ui.set_region_width(w as f32 / scale);
    ui.set_region_height(h as f32 / scale);

    ui.on_copy_text(move |lines, left, top, right, bottom| {
        let text = lines
            .iter()
            .filter(|line| {
                line.x < right
                    && line.x + line.width > left
                    && line.y < bottom
                    && line.y + line.height > top
            })
            .map(|line| line.text)
            .collect::<Vec<_>>();
        if text.is_empty() {
            return false;
        }
        let result = clipboard.borrow_mut().set_text(text.join("\n"));
        result
            .inspect_err(|e| notify("复制文字失败", &e.to_string()))
            .is_ok()
    });

    // 只在显示期间保留窗口，关闭回调不持有窗口自身。
    let owner = Rc::downgrade(window);
    ui.window().on_close_requested(move || {
        models::cancel_wait();
        if let Some(window) = owner.upgrade() {
            window.take();
        }
        slint::CloseRequestResponse::HideWindow
    });

    // 等待原生窗口创建，截图回调返回时原选区已经隐藏。
    let window = window.clone();
    models::confirm(move || {
        let _ = slint::spawn_local(async move {
            let ready = ui.window().winit_window().await.and_then(|window| {
                ui.window().set_position(origin);
                ui.window().set_size(size);
                #[cfg(target_os = "windows")]
                crate::utils::prepare_tool_window(&window);
                ui.show()?;
                window.focus_window();
                Ok(())
            });
            if let Err(e) = ready {
                notify("打开文字识别失败", &e.to_string());
                return;
            }

            models::submit(&ui, image);
            window.replace(Some(ui));
        });
    });
    Ok(())
}

// qppocr 会在进程内保留最多 256 MiB 的空闲张量。自动卸载时由同一 EXE
// 单次推理，进程退出后连同缓冲池一起回收，选区像素只走管道。
type WorkerLine = (String, f32, f32, f32, f32);

pub fn worker() -> Result<()> {
    let mut input = io::stdin().lock();
    let mut header = [0; 9];
    input.read_exact(&mut header)?;
    let w = u32::from_le_bytes(header[..4].try_into()?);
    let h = u32::from_le_bytes(header[4..8].try_into()?);
    set_threads(header[8].into());
    let mut pixels = Vec::new();
    input.read_to_end(&mut pixels)?;
    let image = RgbaImage::from_raw(w, h, pixels).ok_or("选区数据不完整")?;
    let lines = recognize(image, &models::directory()?)?;
    let output: Vec<WorkerLine> = lines
        .into_iter()
        .map(|l| (l.text.into(), l.x, l.y, l.width, l.height))
        .collect();
    serde_json::to_writer(io::stdout().lock(), &output)?;
    Ok(())
}

fn recognize_selection(image: RgbaImage) -> Result<Vec<OcrLine>> {
    let threads = {
        let model = MODEL.lock().unwrap();
        model.unload.then_some(model.threads)
    };
    let Some(threads) = threads else {
        return recognize(image, &models::directory()?);
    };
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--ocr-worker")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    let sent = input
        .write_all(&image.width().to_le_bytes())
        .and_then(|_| input.write_all(&image.height().to_le_bytes()))
        .and_then(|_| input.write_all(&[threads as u8]))
        .and_then(|_| input.write_all(&image));
    drop(input);
    drop(image);
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(format!(
            "OCR 进程退出（{}）{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    sent?;
    let lines: Vec<WorkerLine> = serde_json::from_slice(&output.stdout)?;
    Ok(lines
        .into_iter()
        .map(|(text, x, y, width, height)| OcrLine {
            text: text.into(),
            x,
            y,
            width,
            height,
        })
        .collect())
}

fn run(ui: &OcrWindow, image: RgbaImage) {
    ui.set_status("正在识别…".into());
    let weak = ui.as_weak();
    if let Err(e) = std::thread::Builder::new().spawn(move || {
        let result = recognize_selection(image).map_err(|e| e.to_string());
        let _ = weak.upgrade_in_event_loop(move |ui| match result {
            Ok(lines) if lines.is_empty() => ui.set_status("未识别到文字".into()),
            Ok(lines) => ui.set_lines(ModelRc::new(VecModel::from(lines))),
            Err(e) => {
                ui.set_status("识别失败".into());
                notify("文字识别失败", &e);
            }
        });
    }) {
        ui.set_status("识别失败".into());
        notify("启动文字识别失败", &e.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_unload_releases_the_cached_engine() -> Result<()> {
        let recognize = |image| super::recognize(image, std::path::Path::new("assets/ocr"));
        let image = xcap::image::open("assets/settings.png")?.into_rgba8();
        set_threads(2);
        set_auto_unload(false);
        let first = recognize(image.clone())?;
        assert!(first.iter().any(|line| line.text.contains("UTools")));
        assert!(MODEL.lock().unwrap().engine.is_some());
        assert_eq!(recognize(image.clone())?.len(), first.len());
        set_auto_unload(true);
        assert!(MODEL.lock().unwrap().engine.is_none());
        assert_eq!(recognize(image)?.len(), first.len());
        assert!(MODEL.lock().unwrap().engine.is_none());
        Ok(())
    }

    #[test]
    fn line_bounds_use_all_corners_and_clip_to_selection() {
        let points = [[20., 10.], [110., 5.], [90., 40.], [10., 55.]];
        let line = text_line("文字".into(), points, 100., 50.).unwrap();
        assert_eq!(
            (line.x, line.y, line.width, line.height),
            (0.1, 0.1, 0.9, 0.9)
        );
        assert!(text_line(" ".into(), points, 100., 50.).is_none());
        assert!(text_line("文字".into(), points, 8., 50.).is_none());
    }
}
