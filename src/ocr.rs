use crate::{Capture, OcrLine, OcrWindow, Result, settings, utils::notify};
use qppocr_core::pipeline::{Dictionary, Engine, PipelineConfig, image::Image};
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{
    cell::RefCell,
    io::{self, BufRead, BufReader, Read, Write},
    process::{Child, Command, Stdio},
    rc::Rc,
    time::Duration,
};
use xcap::image::RgbaImage;

pub mod models;

struct ModelCache {
    unload: u8,
    threads: u8,
    worker: Option<Worker>,
    timer: slint::Timer,
}

thread_local! {
    static MODEL: RefCell<ModelCache> = RefCell::new(ModelCache {
        unload: settings::default_ocr_unload(),
        threads: settings::default_ocr_threads(),
        worker: None,
        timer: slint::Timer::default(),
    });
}

pub fn set_threads(threads: u8) {
    MODEL.with_borrow_mut(|m| m.threads = threads);
}

pub fn set_auto_unload(mode: u8) {
    MODEL.with_borrow_mut(|m| {
        if m.unload != mode {
            m.unload = mode;
            m.schedule();
        }
    });
}

impl ModelCache {
    fn take(&mut self) -> Option<Worker> {
        self.timer.stop();
        self.worker.take()
    }

    fn schedule(&mut self) {
        self.timer.stop();
        match self.unload {
            0 => self.worker = None,
            1 | 2 if self.worker.is_some() => self.timer.start(
                slint::TimerMode::SingleShot,
                Duration::from_secs(if self.unload == 1 { 60 } else { 300 }),
                || MODEL.with_borrow_mut(|m| m.worker = None),
            ),
            _ => {}
        }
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

// 识别进程保留原始 String，主进程收到结果后再转成 Slint 的 OcrLine。
type WorkerLine = (String, f32, f32, f32, f32);

fn recognize(image: RgbaImage, engine: &Engine) -> Result<Vec<WorkerLine>> {
    use xcap::image::DynamicImage;

    let (w, h) = (image.width() as i32, image.height() as i32);
    let result = engine.run(&Image {
        w,
        h,
        c: 3,
        orig_w: w,
        orig_h: h,
        data: DynamicImage::ImageRgba8(image).into_rgb8().into_raw(),
    })?;
    Ok(result
        .lines
        .into_iter()
        .filter_map(|line| text_line(line.text, line.pts, w as f32, h as f32))
        .collect())
}

// 模型返回的是选区内的原始像素坐标，按四角取包围框后映射到选区。
fn text_line(text: String, points: [[f32; 2]; 4], width: f32, height: f32) -> Option<WorkerLine> {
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
    (width > 0. && height > 0.).then_some((text, x, y, width, height))
}

pub fn open(
    window: &Rc<RefCell<Option<OcrWindow>>>,
    capture: &Capture,
    [left, top]: [u32; 2],
    image: RgbaImage,
    clipboard: Rc<RefCell<arboard::Clipboard>>,
) -> Result<()> {
    let ui = crate::settings::themed(OcrWindow::new()?);
    ui.global::<crate::Theme>()
        .set_unit(capture.global::<crate::Theme>().get_unit());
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
        // 在异步创建原生窗口前占用本次会话，防止快速重复触发截图。
        window.replace(Some(ui.clone_strong()));
        let owner = window.clone();
        if let Err(e) = slint::spawn_local(async move {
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
                owner.take();
                notify("打开文字识别失败", &e.to_string());
                return;
            }

            models::submit(&ui, image);
        }) {
            window.take();
            notify("打开文字识别失败", &e.to_string());
        }
    });
    Ok(())
}

// 同一进程可连续识别多张图。关闭管道时进程退出，连同 qppocr 的张量池一起释放。
pub fn worker() -> Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut engine = None;
    while !input.fill_buf()?.is_empty() {
        let mut header = [0; 9];
        input.read_exact(&mut header)?;
        let w = u32::from_le_bytes(header[..4].try_into()?);
        let h = u32::from_le_bytes(header[4..8].try_into()?);
        let mut image = RgbaImage::new(w, h);
        input.read_exact(&mut image)?;
        let engine = match &engine {
            Some(engine) => engine,
            None => engine.insert(load(&models::directory()?, header[8].into())?),
        };
        serde_json::to_writer(&mut output, &recognize(image, engine)?)?;
        writeln!(output)?;
    }
    Ok(())
}

struct Worker(Child);

impl Drop for Worker {
    fn drop(&mut self) {
        // wait 会先关闭标准输入，唤醒等待下一帧的识别进程。
        self.0.stdout.take();
        let _ = self.0.wait();
    }
}

impl Worker {
    fn new() -> Result<Self> {
        Ok(Self(
            Command::new(std::env::current_exe()?)
                .arg("--ocr-worker")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?,
        ))
    }

    fn recognize(mut self, image: RgbaImage, threads: u8) -> Result<(Self, Vec<OcrLine>)> {
        let input = self.0.stdin.as_mut().unwrap();
        input.write_all(&image.width().to_le_bytes())?;
        input.write_all(&image.height().to_le_bytes())?;
        input.write_all(&[threads])?;
        input.write_all(&image)?;
        drop(image);
        let mut line = String::new();
        if BufReader::new(self.0.stdout.as_mut().unwrap()).read_line(&mut line)? == 0 {
            let mut error = String::new();
            self.0.stderr.as_mut().unwrap().read_to_string(&mut error)?;
            return Err(format!("OCR 进程退出：{error}").into());
        }
        let lines = serde_json::from_str::<Vec<WorkerLine>>(&line)?
            .into_iter()
            .map(|(text, x, y, width, height)| OcrLine {
                text: text.into(),
                x,
                y,
                width,
                height,
            })
            .collect();
        Ok((self, lines))
    }
}

fn run(ui: &OcrWindow, image: RgbaImage) {
    ui.set_status("正在识别…".into());
    let weak = ui.as_weak();
    let (worker, threads) = MODEL.with_borrow_mut(|m| (m.take(), m.threads));
    if let Err(e) = std::thread::Builder::new().spawn(move || {
        let result = worker
            .map_or_else(Worker::new, Ok)
            .and_then(|w| w.recognize(image, threads))
            .map_err(|e| e.to_string());
        // 即使用户已关闭识别窗口，也从本次推理结束时重新计时。
        let _ = slint::invoke_from_event_loop(move || {
            let result = result.map(|(worker, lines)| {
                MODEL.with_borrow_mut(|m| {
                    if m.unload != 0 && models::ready() {
                        m.worker = Some(worker);
                        m.schedule();
                    }
                });
                lines
            });
            let Some(ui) = weak.upgrade() else { return };
            match result {
                Ok(lines) if lines.is_empty() => ui.set_status("未识别到文字".into()),
                Ok(lines) => ui.set_lines(ModelRc::new(VecModel::from(lines))),
                Err(e) => {
                    ui.set_status("识别失败".into());
                    notify("文字识别失败", &e);
                }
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
    fn recognize_with_cached_engine() -> Result<()> {
        let engine = load(std::path::Path::new("assets/ocr"), 2)?;
        let image = xcap::image::open("assets/ocr-result.png")?.into_rgba8();
        let first = recognize(image.clone(), &engine)?;
        assert!(first.iter().any(|(text, ..)| text.contains("UTools")));
        assert_eq!(recognize(image, &engine)?.len(), first.len());
        Ok(())
    }

    #[test]
    fn line_bounds_use_all_corners_and_clip_to_selection() {
        let points = [[20., 10.], [110., 5.], [90., 40.], [10., 55.]];
        let line = text_line("文字".into(), points, 100., 50.).unwrap();
        assert_eq!(line, ("文字".into(), 0.1, 0.1, 0.9, 0.9));
        assert!(text_line(" ".into(), points, 100., 50.).is_none());
        assert!(text_line("文字".into(), points, 8., 50.).is_none());
    }
}
